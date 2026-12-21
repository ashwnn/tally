use crate::analytics::anomalies::{detect_anomalies, AnomalyKind};
use crate::analytics::burn::median_i64;
use crate::analytics::recurring::{detect_recurring, RecurringClass};
use crate::analytics::spending::{
    aggregate_cats_and_merchants, query_filtered_window_rows, EffectiveSpendRow, MerchantKey,
    SpendingFilter,
};
use crate::db::{Database, TransactionFilter};
use crate::error::Result;
use crate::models::format_cents;
use chrono::{Datelike, Duration, NaiveDate};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const MAX_BASELINE_MONTHS: usize = 6;
const MIN_BASELINE_MONTHS: usize = 2;
const DUPLICATE_LOOKBACK_DAYS: i64 = 60;
const NEW_SUBSCRIPTION_LOOKBACK_DAYS: i64 = 60;
const CATEGORY_EXCESS_MIN_CENTS: i64 = 5_000;
const CATEGORY_EXCESS_MIN_PCT: f64 = 25.0;
const MERCHANT_EXTRA_VISITS: i64 = 3;
const MERCHANT_EXCESS_MIN_CENTS: i64 = 2_500;
const PRICE_INCREASE_MIN_CENTS: i64 = 100;
const PRICE_INCREASE_MIN_PCT: f64 = 2.0;
const MAX_INSIGHTS: usize = 8;

/// How the current (possibly partial) month is tracking against typical full months.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonthPace {
    /// "YYYY-MM" of `as_of`.
    pub month: String,
    /// Ledger "today" = latest txn date (caller passes it).
    pub as_of: NaiveDate,
    pub day_of_month: u32,
    pub days_in_month: u32,
    /// `as_of` is before the last day of its month.
    pub is_partial: bool,
    /// Spend in the month from day 1 through `as_of`.
    pub spent_to_date_cents: i64,
    /// Number of full prior months used (0..=6).
    pub baseline_months: usize,
    /// Median over baseline months of spend in days 1..=min(day_of_month, that month's length).
    pub typical_to_date_cents: Option<i64>,
    /// Median full-month spend over baseline months.
    pub typical_month_cents: Option<i64>,
    /// spent_to_date + max(0, typical_month - typical_to_date); None without baseline.
    pub projected_month_end_cents: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InsightKind {
    PossibleDuplicate,
    CategoryAboveUsual,
    MerchantMoreOften,
    LargeOneOff,
    NewSubscription,
    PriceIncrease,
    UnreviewedTransactions,
    BudgetOver,
    BudgetAtRisk,
}

/// Where an insight row should navigate when clicked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InsightDrill {
    Transaction(i64),
    Category {
        category_id: Option<i64>,
        start: NaiveDate,
        end: NaiveDate,
    },
    Merchant {
        merchant_id: i64,
        start: NaiveDate,
        end: NaiveDate,
    },
    ReviewQueue,
    Subscriptions,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Insight {
    pub kind: InsightKind,
    pub title: String,
    pub detail: String,
    pub impact_cents: i64,
    pub drill: InsightDrill,
}

/// Per-month spend aggregates computed with the same refund-netting rules as
/// `compute_detailed_spending_analysis` (category-month totals floored at 0).
struct BaselineMonthAgg {
    month: String,
    /// Total spend across the whole month.
    full_cents: i64,
    /// Spend on days 1..=min(current day_of_month, month length).
    to_date_cents: i64,
    /// Per-category to-date spend (refund-netted, > 0).
    cats_to_date: HashMap<Option<i64>, i64>,
    /// Per-category full-month spend (refund-netted, > 0).
    cats_full: HashMap<Option<i64>, i64>,
    /// Per-merchant (merchant_id only) to-date visit count and spend.
    merchants_to_date: HashMap<i64, (usize, i64, String)>,
}

struct PaceBaseline {
    months: Vec<BaselineMonthAgg>,
    current: BaselineMonthAgg,
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let Some(first) = NaiveDate::from_ymd_opt(year, month, 1) else {
        return 30;
    };
    first
        .checked_add_months(chrono::Months::new(1))
        .and_then(|d| d.pred_opt())
        .map(|d| d.day())
        .unwrap_or(30)
}

fn agg_rows(rows: &[EffectiveSpendRow]) -> BaselineMonthAgg {
    let (cats, merchants, total) = aggregate_cats_and_merchants(rows);
    BaselineMonthAgg {
        month: String::new(),
        full_cents: total,
        to_date_cents: total,
        cats_to_date: cats.into_iter().map(|(k, v)| (k, v.spend_cents)).collect(),
        cats_full: HashMap::new(),
        merchants_to_date: merchants
            .into_iter()
            .filter_map(|(k, v)| match k {
                MerchantKey::Id(id) => {
                    Some((id, (v.txn_ids.len(), v.spend_cents, v.merchant_name)))
                }
                MerchantKey::Description(_) => None,
            })
            .collect(),
    }
}

/// Compute baseline month aggregates and current-month-to-date aggregates using the exact
/// spending definition of `compute_detailed_spending_analysis` (same row query, same refund
/// netting, same filters).
fn gather_pace_data(
    db: &Database,
    as_of: NaiveDate,
    account_id: Option<i64>,
    exclude_one_offs: bool,
) -> Result<PaceBaseline> {
    let current_key = as_of.format("%Y-%m").to_string();

    // Months strictly before as_of's month that contain any transaction data.
    let mut stmt = db.conn().prepare(
        "SELECT DISTINCT substr(txn_date, 1, 7) AS m
         FROM transactions
         WHERE substr(txn_date, 1, 7) < ?1
           AND (?2 IS NULL OR account_id = ?2)
         ORDER BY m DESC",
    )?;
    let baseline_keys: Vec<String> = stmt
        .query_map(rusqlite::params![current_key, account_id], |r| {
            r.get::<_, String>(0)
        })?
        .filter_map(|r| r.ok())
        .take(MAX_BASELINE_MONTHS)
        .collect();

    // One shared row query from the earliest baseline month through as_of.
    let query_start = baseline_keys
        .iter()
        .filter_map(|k| NaiveDate::parse_from_str(&format!("{}-01", k), "%Y-%m-%d").ok())
        .min()
        .unwrap_or_else(|| as_of.with_day(1).unwrap_or(as_of));
    let filter = SpendingFilter {
        start_date: query_start,
        end_date: as_of,
        account_id,
        kind_filter: None,
        exclude_one_offs,
    };
    let rows = query_filtered_window_rows(db, query_start, as_of, &filter)?;

    let dom = as_of.day();
    let mut months: Vec<BaselineMonthAgg> = Vec::new();
    for key in &baseline_keys {
        let Some(first) = NaiveDate::parse_from_str(&format!("{}-01", key), "%Y-%m-%d").ok() else {
            continue;
        };
        let to_date_cutoff = dom.min(days_in_month(first.year(), first.month()));

        let full_rows: Vec<EffectiveSpendRow> =
            rows.iter().filter(|r| r.month == *key).cloned().collect();
        let (cats_full, _, full_total) = aggregate_cats_and_merchants(&full_rows);

        let to_date_rows: Vec<EffectiveSpendRow> = rows
            .iter()
            .filter(|r| r.month == *key && r.txn_date.day() <= to_date_cutoff)
            .cloned()
            .collect();
        let mut agg = agg_rows(&to_date_rows);
        agg.month = key.clone();
        agg.full_cents = full_total;
        agg.cats_full = cats_full
            .into_iter()
            .map(|(k, v)| (k, v.spend_cents))
            .collect();
        months.push(agg);
    }

    let current_rows: Vec<EffectiveSpendRow> = rows
        .iter()
        .filter(|r| r.month == current_key && r.txn_date.day() <= dom)
        .cloned()
        .collect();
    let mut current = agg_rows(&current_rows);
    current.month = current_key;
    current.full_cents = current.to_date_cents;
    current.cats_full = current.cats_to_date.clone();

    Ok(PaceBaseline { months, current })
}

/// Compute this month's spending pace versus the median of up to 6 prior full months.
pub fn compute_month_pace(
    db: &Database,
    as_of: NaiveDate,
    account_id: Option<i64>,
    exclude_one_offs: bool,
) -> Result<MonthPace> {
    let pace = gather_pace_data(db, as_of, account_id, exclude_one_offs)?;

    let dim = days_in_month(as_of.year(), as_of.month());
    let baseline_months = pace.months.len();
    let (typical_to_date, typical_month, projected) = if baseline_months >= MIN_BASELINE_MONTHS {
        let to_dates: Vec<i64> = pace.months.iter().map(|m| m.to_date_cents).collect();
        let fulls: Vec<i64> = pace.months.iter().map(|m| m.full_cents).collect();
        let ttd = median_i64(&to_dates);
        let tm = median_i64(&fulls);
        let projected = pace.current.to_date_cents + (tm - ttd).max(0);
        (Some(ttd), Some(tm), Some(projected))
    } else {
        (None, None, None)
    };

    Ok(MonthPace {
        month: pace.current.month,
        as_of,
        day_of_month: as_of.day(),
        days_in_month: dim,
        is_partial: as_of.day() < dim,
        spent_to_date_cents: pace.current.to_date_cents,
        baseline_months,
        typical_to_date_cents: typical_to_date,
        typical_month_cents: typical_month,
        projected_month_end_cents: projected,
    })
}

fn short_cat_label(full: &str) -> &str {
    full.split('>').next_back().unwrap_or(full).trim()
}

/// Budget health for the current month.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetState {
    OnTrack,
    AtRisk,
    Over,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetStatus {
    pub category_id: i64,
    /// Display path, e.g. `"Food > Groceries"`.
    pub category_name: String,
    pub budget_cents: i64,
    /// Month-to-date spend (includes child categories for parent budgets).
    pub spent_cents: i64,
    /// Expected month-end spend (median-based, or linear without enough history).
    pub projected_cents: i64,
    /// `spent / budget * 100`.
    pub pct_used: f64,
    pub state: BudgetState,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BudgetSuggestion {
    pub category_id: i64,
    pub category_name: String,
    pub suggested_cents: i64,
}

/// Category ids covered by `root` — the category itself plus all descendants.
fn category_with_descendants(root: i64, children: &HashMap<i64, Vec<i64>>) -> Vec<i64> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        out.push(id);
        if let Some(kids) = children.get(&id) {
            stack.extend(kids.iter().copied());
        }
    }
    out
}

fn spend_for_ids(map: &HashMap<Option<i64>, i64>, ids: &[i64]) -> i64 {
    map.iter()
        .filter(|(k, _)| k.is_some_and(|id| ids.contains(&id)))
        .map(|(_, v)| *v)
        .sum()
}

fn budget_statuses(
    pace: &PaceBaseline,
    budgets: &[crate::models::Budget],
    children: &HashMap<i64, Vec<i64>>,
    as_of: NaiveDate,
) -> Vec<BudgetStatus> {
    let dim = days_in_month(as_of.year(), as_of.month());
    let dom = as_of.day();
    let has_baseline = pace.months.len() >= MIN_BASELINE_MONTHS;

    let mut out: Vec<BudgetStatus> = budgets
        .iter()
        .map(|b| {
            let ids = category_with_descendants(b.category_id, children);
            let spent = spend_for_ids(&pace.current.cats_to_date, &ids);
            let projected = if has_baseline {
                let typ_td = median_i64(
                    &pace
                        .months
                        .iter()
                        .map(|m| spend_for_ids(&m.cats_to_date, &ids))
                        .collect::<Vec<_>>(),
                );
                let typ_full = median_i64(
                    &pace
                        .months
                        .iter()
                        .map(|m| spend_for_ids(&m.cats_full, &ids))
                        .collect::<Vec<_>>(),
                );
                spent + (typ_full - typ_td).max(0)
            } else {
                (spent as f64 * dim as f64 / dom.max(1) as f64).round() as i64
            };
            let state = if spent > b.monthly_cents {
                BudgetState::Over
            } else if projected > b.monthly_cents {
                BudgetState::AtRisk
            } else {
                BudgetState::OnTrack
            };
            BudgetStatus {
                category_id: b.category_id,
                category_name: b.category_name.clone(),
                budget_cents: b.monthly_cents,
                spent_cents: spent,
                projected_cents: projected,
                pct_used: spent as f64 / b.monthly_cents as f64 * 100.0,
                state,
            }
        })
        .collect();

    let rank = |s: BudgetState| match s {
        BudgetState::Over => 0,
        BudgetState::AtRisk => 1,
        BudgetState::OnTrack => 2,
    };
    out.sort_by(|a, b| {
        rank(a.state)
            .cmp(&rank(b.state))
            .then_with(|| {
                b.pct_used
                    .partial_cmp(&a.pct_used)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.category_name.cmp(&b.category_name))
    });
    out
}

/// Month-to-date status of every configured budget (parent budgets roll up children).
pub fn compute_budget_status(
    db: &Database,
    as_of: NaiveDate,
    account_id: Option<i64>,
    exclude_one_offs: bool,
) -> Result<Vec<BudgetStatus>> {
    let budgets = db.list_budgets()?;
    if budgets.is_empty() {
        return Ok(Vec::new());
    }
    let pace = gather_pace_data(db, as_of, account_id, exclude_one_offs)?;
    let cats = db.list_categories()?;
    let children = children_map(&cats);
    Ok(budget_statuses(&pace, &budgets, &children, as_of))
}

fn children_map(cats: &[crate::models::Category]) -> HashMap<i64, Vec<i64>> {
    let mut children: HashMap<i64, Vec<i64>> = HashMap::new();
    for c in cats {
        if let Some(p) = c.parent_id {
            children.entry(p).or_default().push(c.id);
        }
    }
    children
}

/// Suggest a monthly budget for essential/discretionary categories that have a
/// measurable typical month (>= 2 full baseline months) and no budget yet.
pub fn suggest_budgets(
    db: &Database,
    as_of: NaiveDate,
    limit: usize,
) -> Result<Vec<BudgetSuggestion>> {
    let pace = gather_pace_data(db, as_of, None, false)?;
    if pace.months.len() < MIN_BASELINE_MONTHS {
        return Ok(Vec::new());
    }
    let budgeted: std::collections::HashSet<i64> =
        db.list_budgets()?.iter().map(|b| b.category_id).collect();
    let cats = db.list_categories()?;
    let cat_labels = db.category_display_map()?;
    let children = children_map(&cats);

    let mut out: Vec<BudgetSuggestion> = cats
        .iter()
        .filter(|c| {
            !budgeted.contains(&c.id)
                && matches!(
                    c.kind,
                    crate::models::CategoryKind::Essential
                        | crate::models::CategoryKind::Discretionary
                )
        })
        .filter_map(|c| {
            let ids = category_with_descendants(c.id, &children);
            let typical = median_i64(
                &pace
                    .months
                    .iter()
                    .map(|m| spend_for_ids(&m.cats_full, &ids))
                    .collect::<Vec<_>>(),
            );
            if typical <= 0 {
                return None;
            }
            // Round UP to the nearest $10.
            let suggested = (typical + 999) / 1_000 * 1_000;
            Some(BudgetSuggestion {
                category_id: c.id,
                category_name: cat_labels
                    .get(&c.id)
                    .cloned()
                    .unwrap_or_else(|| c.name.clone()),
                suggested_cents: suggested,
            })
        })
        .collect();
    out.sort_by_key(|a| std::cmp::Reverse(a.suggested_cents));
    out.truncate(limit);
    Ok(out)
}

/// Ranked, actionable insights for the month containing `as_of` (plus lookbacks where noted).
/// Sorted by impact descending, capped at [`MAX_INSIGHTS`].
pub fn compute_insights(
    db: &Database,
    as_of: NaiveDate,
    account_id: Option<i64>,
    exclude_one_offs: bool,
    large_new_merchant_cents: i64,
) -> Result<Vec<Insight>> {
    let mut insights = Vec::new();
    let month_start = as_of.with_day(1).unwrap_or(as_of);
    let pace = gather_pace_data(db, as_of, account_id, exclude_one_offs)?;
    let cat_labels = db.category_display_map()?;
    let mut oneoff_txn_ids: Vec<i64> = Vec::new();

    // 1 & 2. Anomaly-derived insights
    let anomalies = detect_anomalies(db, large_new_merchant_cents).unwrap_or_default();
    let dup_cutoff = as_of - Duration::days(DUPLICATE_LOOKBACK_DAYS);
    for a in &anomalies {
        match a.kind {
            AnomalyKind::PossibleDuplicate => {
                if a.txn_date >= dup_cutoff && a.txn_date <= as_of {
                    insights.push(Insight {
                        kind: InsightKind::PossibleDuplicate,
                        title: format!(
                            "Possible duplicate: {} charged {}",
                            a.merchant_name,
                            format_cents(a.amount_cents.abs())
                        ),
                        detail: a.explanation.clone(),
                        impact_cents: a.amount_cents.abs(),
                        drill: InsightDrill::Transaction(a.transaction_id),
                    });
                }
            }
            AnomalyKind::MerchantSpike | AnomalyKind::LargeNewMerchant => {
                if a.txn_date >= month_start && a.txn_date <= as_of {
                    let title = if a.kind == AnomalyKind::MerchantSpike {
                        format!("Unusually large {} charge", a.merchant_name)
                    } else {
                        format!("First big purchase at {}", a.merchant_name)
                    };
                    oneoff_txn_ids.push(a.transaction_id);
                    insights.push(Insight {
                        kind: InsightKind::LargeOneOff,
                        title,
                        detail: a.explanation.clone(),
                        impact_cents: a.amount_cents.abs(),
                        drill: InsightDrill::Transaction(a.transaction_id),
                    });
                }
            }
        }
    }

    // Amounts behind LargeOneOff insights are excluded from the category/merchant
    // excess below so a single big purchase doesn't count twice.
    let mut oneoff_spend_by_cat: HashMap<Option<i64>, i64> = HashMap::new();
    let mut oneoff_spend_by_merchant: HashMap<i64, i64> = HashMap::new();
    if !oneoff_txn_ids.is_empty() {
        let mut stmt = db.conn().prepare(
            "SELECT category_id, merchant_id, amount_cents, is_one_off
             FROM transactions WHERE id = ?1",
        )?;
        for &tid in &oneoff_txn_ids {
            let row = stmt
                .query_row(rusqlite::params![tid], |r| {
                    Ok((
                        r.get::<_, Option<i64>>(0)?,
                        r.get::<_, Option<i64>>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })
                .optional()?;
            if let Some((cat_id, mid, amt, flag)) = row {
                // A flagged one-off is already absent from the pace aggregates
                // when exclude_one_offs is on; subtracting again would over-correct.
                if exclude_one_offs && flag != 0 {
                    continue;
                }
                *oneoff_spend_by_cat.entry(cat_id).or_default() += amt.abs();
                if let Some(mid) = mid {
                    *oneoff_spend_by_merchant.entry(mid).or_default() += amt.abs();
                }
            }
        }
    }

    // Budget insights — computed up front so a category with an active budget
    // alert doesn't also surface as CategoryAboveUsual for the same money.
    let budgets = db.list_budgets().unwrap_or_default();
    let mut budget_alert_cats: std::collections::HashSet<i64> = std::collections::HashSet::new();
    if !budgets.is_empty() {
        let cats = db.list_categories().unwrap_or_default();
        let children = children_map(&cats);
        for st in budget_statuses(&pace, &budgets, &children, as_of) {
            let drill = InsightDrill::Category {
                category_id: Some(st.category_id),
                start: month_start,
                end: as_of,
            };
            match st.state {
                BudgetState::Over => {
                    budget_alert_cats.insert(st.category_id);
                    insights.push(Insight {
                        kind: InsightKind::BudgetOver,
                        title: format!(
                            "{} is {} over budget",
                            short_cat_label(&st.category_name),
                            format_cents(st.spent_cents - st.budget_cents)
                        ),
                        detail: format!(
                            "Spent {} of a {} monthly budget so far.",
                            format_cents(st.spent_cents),
                            format_cents(st.budget_cents)
                        ),
                        impact_cents: st.spent_cents - st.budget_cents,
                        drill,
                    });
                }
                BudgetState::AtRisk => {
                    budget_alert_cats.insert(st.category_id);
                    insights.push(Insight {
                        kind: InsightKind::BudgetAtRisk,
                        title: format!(
                            "{} is on pace to go {} over budget",
                            short_cat_label(&st.category_name),
                            format_cents(st.projected_cents - st.budget_cents)
                        ),
                        detail: format!(
                            "Spent {} of {} so far; projected ~{} by month-end.",
                            format_cents(st.spent_cents),
                            format_cents(st.budget_cents),
                            format_cents(st.projected_cents)
                        ),
                        impact_cents: st.projected_cents - st.budget_cents,
                        drill,
                    });
                }
                BudgetState::OnTrack => {}
            }
        }
    }

    // 3 & 4. Baseline-relative insights (need >= 2 prior full months)
    if pace.months.len() >= MIN_BASELINE_MONTHS {
        // CategoryAboveUsual
        for (cat_id, &curr) in &pace.current.cats_to_date {
            let typical_vals: Vec<i64> = pace
                .months
                .iter()
                .map(|m| m.cats_to_date.get(cat_id).copied().unwrap_or(0))
                .collect();
            let typical = median_i64(&typical_vals);
            let oneoff = oneoff_spend_by_cat.get(cat_id).copied().unwrap_or(0);
            let excess = curr - typical - oneoff;
            let threshold = CATEGORY_EXCESS_MIN_CENTS
                .max((typical as f64 * CATEGORY_EXCESS_MIN_PCT / 100.0).round() as i64);
            if excess >= threshold && !cat_id.is_some_and(|id| budget_alert_cats.contains(&id)) {
                let name = cat_id
                    .and_then(|id| cat_labels.get(&id).cloned())
                    .unwrap_or_else(|| "Uncategorized".to_string());
                insights.push(Insight {
                    kind: InsightKind::CategoryAboveUsual,
                    title: format!(
                        "{} is running {} above your usual",
                        short_cat_label(&name),
                        format_cents(excess)
                    ),
                    detail: format!(
                        "Usually {} by day {} of the month; this month {} so far.",
                        format_cents(typical),
                        as_of.day(),
                        format_cents(curr)
                    ),
                    impact_cents: excess,
                    drill: InsightDrill::Category {
                        category_id: *cat_id,
                        start: month_start,
                        end: as_of,
                    },
                });
            }
        }

        // MerchantMoreOften
        for (mid, &(visits, spend, ref name)) in &pace.current.merchants_to_date {
            let med_visits: Vec<i64> = pace
                .months
                .iter()
                .map(|m| {
                    m.merchants_to_date
                        .get(mid)
                        .map(|&(v, _, _)| v as i64)
                        .unwrap_or(0)
                })
                .collect();
            let med_spend: Vec<i64> = pace
                .months
                .iter()
                .map(|m| {
                    m.merchants_to_date
                        .get(mid)
                        .map(|&(_, s, _)| s)
                        .unwrap_or(0)
                })
                .collect();
            let typical_visits = median_i64(&med_visits);
            let typical_spend = median_i64(&med_spend);
            let oneoff = oneoff_spend_by_merchant.get(mid).copied().unwrap_or(0);
            let spend_excess = spend - typical_spend - oneoff;
            if (visits as i64) >= typical_visits + MERCHANT_EXTRA_VISITS
                && spend_excess >= MERCHANT_EXCESS_MIN_CENTS
            {
                insights.push(Insight {
                    kind: InsightKind::MerchantMoreOften,
                    title: format!(
                        "{}: {} visits this month (usually {})",
                        name, visits, typical_visits
                    ),
                    detail: format!(
                        "{} more spent there than usual by this point.",
                        format_cents(spend_excess)
                    ),
                    impact_cents: spend_excess,
                    drill: InsightDrill::Merchant {
                        merchant_id: *mid,
                        start: month_start,
                        end: as_of,
                    },
                });
            }
        }
    }

    // 5 & 6. Subscription lifecycle insights — fixed-price subscriptions only;
    // variable bills and regular-cadence spending are not subscription events.
    let recurring = detect_recurring(db).unwrap_or_default();
    let new_sub_cutoff = as_of - Duration::days(NEW_SUBSCRIPTION_LOOKBACK_DAYS);
    for r in &recurring {
        if r.classification != RecurringClass::FixedSubscription {
            continue;
        }
        if r.first_seen >= new_sub_cutoff && r.first_seen <= as_of {
            insights.push(Insight {
                kind: InsightKind::NewSubscription,
                title: format!("New recurring charge: {}", r.merchant_name),
                detail: format!(
                    "{} {} — about {} per year.",
                    r.cadence_label,
                    format_cents(r.latest_amount_cents),
                    format_cents(r.estimated_annual_cents)
                ),
                impact_cents: r.estimated_annual_cents,
                drill: InsightDrill::Subscriptions,
            });
        }
        if let Some(prev) = r.previous_amount_cents {
            let delta = r.latest_amount_cents - prev;
            let threshold = PRICE_INCREASE_MIN_CENTS
                .max((prev as f64 * PRICE_INCREASE_MIN_PCT / 100.0).round() as i64);
            if delta >= threshold && r.latest_amount_cents > 0 {
                let annual_delta = ((r.estimated_annual_cents as i128 * delta as i128)
                    / r.latest_amount_cents as i128) as i64;
                insights.push(Insight {
                    kind: InsightKind::PriceIncrease,
                    title: format!("{} went up in price", r.merchant_name),
                    detail: format!(
                        "Was {}, now {} per charge (about {} more per year).",
                        format_cents(prev),
                        format_cents(r.latest_amount_cents),
                        format_cents(annual_delta)
                    ),
                    impact_cents: annual_delta,
                    drill: InsightDrill::Subscriptions,
                });
            }
        }
    }

    // 7. Unreviewed transactions
    let review = db.query_transactions(&TransactionFilter {
        only_needs_review: true,
        ..Default::default()
    })?;
    let review_count = review.len();
    if review_count > 0 {
        let impact: i64 = review.iter().map(|t| t.txn.amount_cents.abs()).sum();
        insights.push(Insight {
            kind: InsightKind::UnreviewedTransactions,
            title: format!("{} transactions need review", review_count),
            detail: "Confirm or recategorize them in the Review Queue.".to_string(),
            impact_cents: impact,
            drill: InsightDrill::ReviewQueue,
        });
    }

    insights.sort_by_key(|a| std::cmp::Reverse(a.impact_cents));
    insights.truncate(MAX_INSIGHTS);
    Ok(insights)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analytics::spending::compute_detailed_spending_analysis;
    use crate::db::NewTransaction;
    use crate::models::{AccountType, CategorySource};

    struct Fx {
        db: Database,
        acc_id: i64,
        groceries: i64,
        dining: i64,
        shopping: i64,
        subs: i64,
        m_grocer: i64,
        m_cafe: i64,
        m_shop: i64,
        m_fig: i64,
        m_cloud: i64,
    }

    fn setup() -> Fx {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap()
            .id;
        let dining = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap()
            .id;
        let shopping = db
            .find_category_by_path("Shopping > General Shopping")
            .unwrap()
            .unwrap()
            .id;
        let subs = db
            .find_category_by_path("Entertainment > Subscriptions")
            .unwrap()
            .unwrap()
            .id;
        let m_grocer = db.upsert_merchant("Costco", None).unwrap().id;
        let m_cafe = db.upsert_merchant("Local Cafe", None).unwrap().id;
        let m_shop = db.upsert_merchant("Mall Store", None).unwrap().id;
        let m_fig = db.upsert_merchant("Figma", None).unwrap().id;
        let m_cloud = db.upsert_merchant("Cloud Storage", None).unwrap().id;
        Fx {
            db,
            acc_id: acc.id,
            groceries,
            dining,
            shopping,
            subs,
            m_grocer,
            m_cafe,
            m_shop,
            m_fig,
            m_cloud,
        }
    }

    fn add(
        fx: &Fx,
        date: &str,
        amt: i64,
        mid: Option<i64>,
        cid: Option<i64>,
        desc: &str,
        fp: &str,
    ) -> i64 {
        fx.db
            .insert_transaction_dedup(&NewTransaction {
                account_id: fx.acc_id,
                statement_id: None,
                txn_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
                post_date: None,
                amount_cents: amt,
                raw_description: desc.to_string(),
                clean_description: desc.to_string(),
                merchant_id: mid,
                category_id: cid,
                category_source: CategorySource::User,
                confidence: 1.0,
                transfer_group_id: None,
                fingerprint: fp.to_string(),
                reference: None,
                fx_amount: None,
                fx_currency: None,
                source_page: None,
                source_line: None,
                merchant_city: None,
                merchant_province: None,
                merchant_country: None,
            })
            .unwrap()
            .unwrap()
    }

    #[test]
    fn month_pace_computes_medians_and_projection() {
        let fx = setup();
        for m in ["2025-07", "2025-08", "2025-09"] {
            add(
                &fx,
                &format!("{m}-05"),
                -10_000,
                Some(fx.m_grocer),
                Some(fx.groceries),
                "costco",
                &format!("g-{m}"),
            );
            add(
                &fx,
                &format!("{m}-20"),
                -5_000,
                Some(fx.m_cafe),
                Some(fx.dining),
                "local cafe",
                &format!("d-{m}"),
            );
        }
        add(
            &fx,
            "2025-10-05",
            -11_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "g-oct",
        );

        let as_of = NaiveDate::from_ymd_opt(2025, 10, 15).unwrap();
        let pace = compute_month_pace(&fx.db, as_of, None, false).unwrap();
        assert_eq!(pace.month, "2025-10");
        assert!(pace.is_partial);
        assert_eq!(pace.day_of_month, 15);
        assert_eq!(pace.days_in_month, 31);
        assert_eq!(pace.spent_to_date_cents, 11_000);
        assert_eq!(pace.baseline_months, 3);
        // Days 1..=15 of each baseline month contain only the day-5 $100 grocery trip.
        assert_eq!(pace.typical_to_date_cents, Some(10_000));
        assert_eq!(pace.typical_month_cents, Some(15_000));
        // 11,000 + max(0, 15,000 - 10,000) = 16,000
        assert_eq!(pace.projected_month_end_cents, Some(16_000));
    }

    #[test]
    fn pace_with_fewer_than_two_baseline_months_returns_none_fields() {
        let fx = setup();
        add(
            &fx,
            "2025-09-05",
            -10_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "g-sep",
        );
        add(
            &fx,
            "2025-10-05",
            -11_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "g-oct",
        );

        let as_of = NaiveDate::from_ymd_opt(2025, 10, 15).unwrap();
        let pace = compute_month_pace(&fx.db, as_of, None, false).unwrap();
        assert_eq!(pace.baseline_months, 1);
        assert_eq!(pace.spent_to_date_cents, 11_000);
        assert_eq!(pace.typical_to_date_cents, None);
        assert_eq!(pace.typical_month_cents, None);
        assert_eq!(pace.projected_month_end_cents, None);
    }

    #[test]
    fn pace_nets_refunds_same_as_detailed_analysis() {
        let fx = setup();
        for m in ["2025-07", "2025-08", "2025-09"] {
            add(
                &fx,
                &format!("{m}-05"),
                -10_000,
                Some(fx.m_grocer),
                Some(fx.groceries),
                "costco",
                &format!("g-{m}"),
            );
        }
        add(
            &fx,
            "2025-10-05",
            -11_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "g-oct",
        );
        // Refund in the same category nets against it.
        add(
            &fx,
            "2025-10-10",
            3_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco refund",
            "r-oct",
        );

        let as_of = NaiveDate::from_ymd_opt(2025, 10, 15).unwrap();
        let pace = compute_month_pace(&fx.db, as_of, None, false).unwrap();
        assert_eq!(pace.spent_to_date_cents, 8_000);

        let analysis = compute_detailed_spending_analysis(
            &fx.db,
            &SpendingFilter::new(NaiveDate::from_ymd_opt(2025, 10, 1).unwrap(), as_of),
        )
        .unwrap();
        assert_eq!(
            pace.spent_to_date_cents,
            analysis.breakdown.total_spend_cents
        );
    }

    #[test]
    fn each_insight_rule_fires_on_crafted_data_sorted_and_capped() {
        let fx = setup();
        for m in ["2025-07", "2025-08", "2025-09"] {
            add(
                &fx,
                &format!("{m}-05"),
                -10_000,
                Some(fx.m_grocer),
                Some(fx.groceries),
                "costco",
                &format!("bg-{m}"),
            );
            add(
                &fx,
                &format!("{m}-07"),
                -1_000,
                Some(fx.m_cafe),
                Some(fx.dining),
                "local cafe",
                &format!("bc-{m}"),
            );
            add(
                &fx,
                &format!("{m}-10"),
                -5_000,
                Some(fx.m_shop),
                Some(fx.shopping),
                "mall store",
                &format!("bs-{m}"),
            );
        }
        // CategoryAboveUsual + MerchantSpike: shopping jumps to $300 vs usual $50.
        add(
            &fx,
            "2025-10-03",
            -30_000,
            Some(fx.m_shop),
            Some(fx.shopping),
            "mall store",
            "os-1",
        );
        // MerchantMoreOften: cafe 4 visits vs usual 1 (needs >= median + 3).
        for (i, d) in ["02", "08", "10", "12"].iter().enumerate() {
            add(
                &fx,
                &format!("2025-10-{d}"),
                -2_000,
                Some(fx.m_cafe),
                Some(fx.dining),
                "local cafe",
                &format!("oc-{i}"),
            );
        }
        // PossibleDuplicate: same day/amount/description, no distinct references.
        add(
            &fx,
            "2025-10-09",
            -4_500,
            Some(fx.m_cafe),
            Some(fx.dining),
            "dup charge",
            "dup-1",
        );
        add(
            &fx,
            "2025-10-09",
            -4_500,
            Some(fx.m_cafe),
            Some(fx.dining),
            "dup charge",
            "dup-2",
        );
        // NewSubscription: first charge Sep 10 (< 60d before Oct 15).
        add(
            &fx,
            "2025-09-10",
            -1_500,
            Some(fx.m_fig),
            Some(fx.subs),
            "figma",
            "fig-1",
        );
        add(
            &fx,
            "2025-10-10",
            -1_500,
            Some(fx.m_fig),
            Some(fx.subs),
            "figma",
            "fig-2",
        );
        // PriceIncrease: monthly cloud storage $10 -> $12.
        add(
            &fx,
            "2025-07-12",
            -1_000,
            Some(fx.m_cloud),
            Some(fx.subs),
            "cloud",
            "cl-1",
        );
        add(
            &fx,
            "2025-08-12",
            -1_000,
            Some(fx.m_cloud),
            Some(fx.subs),
            "cloud",
            "cl-2",
        );
        add(
            &fx,
            "2025-09-12",
            -1_000,
            Some(fx.m_cloud),
            Some(fx.subs),
            "cloud",
            "cl-3",
        );
        add(
            &fx,
            "2025-10-12",
            -1_200,
            Some(fx.m_cloud),
            Some(fx.subs),
            "cloud",
            "cl-4",
        );
        // UnreviewedTransactions.
        let rid = add(
            &fx,
            "2025-10-11",
            -3_300,
            None,
            None,
            "mystery pos",
            "rev-1",
        );
        fx.db
            .update_transaction_category(
                rid,
                None,
                CategorySource::Llm,
                0.4,
                true,
                Some("Low confidence"),
            )
            .unwrap();

        let as_of = NaiveDate::from_ymd_opt(2025, 10, 15).unwrap();
        let insights = compute_insights(&fx.db, as_of, None, false, 90_000).unwrap();
        let kinds: Vec<InsightKind> = insights.iter().map(|i| i.kind).collect();
        let titles: Vec<_> = insights.iter().map(|i| (i.kind, i.title.clone())).collect();
        for k in [
            InsightKind::PossibleDuplicate,
            InsightKind::LargeOneOff,
            InsightKind::CategoryAboveUsual,
            InsightKind::MerchantMoreOften,
            InsightKind::NewSubscription,
            InsightKind::PriceIncrease,
            InsightKind::UnreviewedTransactions,
        ] {
            assert!(kinds.contains(&k), "missing {:?} in {:?}", k, titles);
        }
        assert!(insights.len() <= MAX_INSIGHTS);
        let impacts: Vec<i64> = insights.iter().map(|i| i.impact_cents).collect();
        let mut sorted = impacts.clone();
        sorted.sort_unstable_by(|a, b| b.cmp(a));
        assert_eq!(impacts, sorted);

        // Drill targets are wired up.
        let dup = insights
            .iter()
            .find(|i| i.kind == InsightKind::PossibleDuplicate)
            .unwrap();
        assert!(matches!(dup.drill, InsightDrill::Transaction(_)));
        let cat = insights
            .iter()
            .find(|i| i.kind == InsightKind::CategoryAboveUsual)
            .unwrap();
        assert!(matches!(cat.drill, InsightDrill::Category { .. }));
        let rev = insights
            .iter()
            .find(|i| i.kind == InsightKind::UnreviewedTransactions)
            .unwrap();
        assert_eq!(rev.drill, InsightDrill::ReviewQueue);
    }

    #[test]
    fn insights_do_not_fire_below_thresholds() {
        let fx = setup();
        for m in ["2025-07", "2025-08", "2025-09"] {
            add(
                &fx,
                &format!("{m}-05"),
                -10_000,
                Some(fx.m_grocer),
                Some(fx.groceries),
                "costco",
                &format!("bg-{m}"),
            );
            add(
                &fx,
                &format!("{m}-07"),
                -2_000,
                Some(fx.m_cafe),
                Some(fx.dining),
                "local cafe",
                &format!("bc-{m}"),
            );
        }
        // Category excess $40 < $50 minimum.
        add(
            &fx,
            "2025-10-05",
            -14_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "g-oct",
        );
        // Merchant visits = median + 2 (needs + 3), and dining excess $40 < $50.
        for (i, d) in ["02", "08", "12"].iter().enumerate() {
            add(
                &fx,
                &format!("2025-10-{d}"),
                -2_000,
                Some(fx.m_cafe),
                Some(fx.dining),
                "local cafe",
                &format!("oc-{i}"),
            );
        }

        let as_of = NaiveDate::from_ymd_opt(2025, 10, 15).unwrap();
        let insights = compute_insights(&fx.db, as_of, None, false, 20_000).unwrap();
        assert!(
            insights.is_empty(),
            "unexpected insights: {:?}",
            insights.iter().map(|i| i.title.clone()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn one_off_purchase_is_not_double_counted_in_category_excess() {
        let fx = setup();
        for m in ["2025-07", "2025-08", "2025-09"] {
            add(
                &fx,
                &format!("{m}-05"),
                -5_000,
                Some(fx.m_grocer),
                Some(fx.groceries),
                "costco",
                &format!("bg-{m}"),
            );
        }
        // Brand-new merchant with a single large October purchase.
        let m_gadget = fx.db.upsert_merchant("Fancy Gadgets", None).unwrap().id;
        add(
            &fx,
            "2025-10-06",
            -200_000,
            Some(m_gadget),
            Some(fx.shopping),
            "fancy gadgets",
            "fg-1",
        );

        let as_of = NaiveDate::from_ymd_opt(2025, 10, 15).unwrap();
        let insights = compute_insights(&fx.db, as_of, None, false, 50_000).unwrap();
        let kinds: Vec<InsightKind> = insights.iter().map(|i| i.kind).collect();
        assert!(kinds.contains(&InsightKind::LargeOneOff));
        assert!(
            !kinds.contains(&InsightKind::CategoryAboveUsual),
            "one-off should not inflate the category: {:?}",
            insights.iter().map(|i| i.title.clone()).collect::<Vec<_>>()
        );

        // The same category also has genuine extra spend beyond the one-off.
        add(
            &fx,
            "2025-10-08",
            -15_000,
            Some(fx.m_shop),
            Some(fx.shopping),
            "mall store",
            "ms-extra",
        );
        let insights = compute_insights(&fx.db, as_of, None, false, 50_000).unwrap();
        let cat = insights
            .iter()
            .find(|i| i.kind == InsightKind::CategoryAboveUsual)
            .expect("adjusted excess should still surface");
        assert_eq!(cat.impact_cents, 15_000);
        assert!(cat.title.contains("$150.00"), "title: {}", cat.title);
    }

    #[test]
    fn price_increase_requires_stable_prior_amounts() {
        let fx = setup();
        // Varying monthly grocery run: recurring cadence but no stable price point.
        for (i, m) in ["2025-06", "2025-07", "2025-08", "2025-09"]
            .iter()
            .enumerate()
        {
            add(
                &fx,
                &format!("{m}-10"),
                -(9_000 + i as i64 * 700),
                Some(fx.m_grocer),
                Some(fx.groceries),
                "costco",
                &format!("vg-{i}"),
            );
        }
        add(
            &fx,
            "2025-10-10",
            -12_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "vg-4",
        );

        // Stable $28.00/mo, then $31.99.
        for (i, m) in ["2025-07", "2025-08", "2025-09"].iter().enumerate() {
            add(
                &fx,
                &format!("{m}-15"),
                -2_800,
                Some(fx.m_cloud),
                Some(fx.subs),
                "cloud",
                &format!("sc-{i}"),
            );
        }
        add(
            &fx,
            "2025-10-15",
            -3_199,
            Some(fx.m_cloud),
            Some(fx.subs),
            "cloud",
            "sc-3",
        );

        let as_of = NaiveDate::from_ymd_opt(2025, 10, 20).unwrap();
        let insights = compute_insights(&fx.db, as_of, None, false, 90_000).unwrap();
        let increases: Vec<_> = insights
            .iter()
            .filter(|i| i.kind == InsightKind::PriceIncrease)
            .collect();
        assert_eq!(
            increases.len(),
            1,
            "{:?}",
            insights.iter().map(|i| i.title.clone()).collect::<Vec<_>>()
        );
        assert_eq!(increases[0].title, "Cloud Storage went up in price");
    }

    #[test]
    fn new_subscription_and_price_increase_skip_regular_spending() {
        let fx = setup();
        // Monthly cadence at a grocery merchant with a "price bump": amounts vary
        // too much to be a subscription, so neither insight may fire for it.
        for (i, (m, amt)) in [
            ("2025-06", 8_600),
            ("2025-07", 9_700),
            ("2025-08", 9_100),
            ("2025-09", 9_300),
        ]
        .iter()
        .enumerate()
        {
            add(
                &fx,
                &format!("{m}-12"),
                -*amt,
                Some(fx.m_grocer),
                Some(fx.groceries),
                "costco",
                &format!("gr-{i}"),
            );
        }
        add(
            &fx,
            "2025-10-12",
            -10_500,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "gr-4",
        );

        let as_of = NaiveDate::from_ymd_opt(2025, 10, 20).unwrap();
        let insights = compute_insights(&fx.db, as_of, None, false, 90_000).unwrap();
        let kinds: Vec<InsightKind> = insights.iter().map(|i| i.kind).collect();
        assert!(!kinds.contains(&InsightKind::NewSubscription));
        assert!(!kinds.contains(&InsightKind::PriceIncrease));
    }

    #[test]
    fn budget_status_rolls_up_children_projects_and_orders_states() {
        let fx = setup();
        let food_parent = fx.db.find_category_by_path("Food").unwrap().unwrap().id;
        // Baseline: groceries $100 + dining $50 monthly at Food children.
        for m in ["2025-07", "2025-08", "2025-09"] {
            add(
                &fx,
                &format!("{m}-05"),
                -10_000,
                Some(fx.m_grocer),
                Some(fx.groceries),
                "costco",
                &format!("g-{m}"),
            );
            add(
                &fx,
                &format!("{m}-07"),
                -5_000,
                Some(fx.m_cafe),
                Some(fx.dining),
                "local cafe",
                &format!("d-{m}"),
            );
        }
        // October so far (day 15): dining $60 (ahead of usual $50), shopping $30.
        add(
            &fx,
            "2025-10-05",
            -10_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "g-oct",
        );
        add(
            &fx,
            "2025-10-07",
            -6_000,
            Some(fx.m_cafe),
            Some(fx.dining),
            "local cafe",
            "d-oct",
        );
        add(
            &fx,
            "2025-10-09",
            -3_000,
            Some(fx.m_shop),
            Some(fx.shopping),
            "mall store",
            "s-oct",
        );

        // Budget on the PARENT Food category rolls up groceries + dining.
        fx.db.upsert_budget(food_parent, 16_000).unwrap();
        // Dining alone is nearly at budget and projected over.
        fx.db.upsert_budget(fx.dining, 5_500).unwrap();
        // Shopping has plenty of headroom.
        fx.db.upsert_budget(fx.shopping, 10_000).unwrap();

        let as_of = NaiveDate::from_ymd_opt(2025, 10, 15).unwrap();
        let statuses = compute_budget_status(&fx.db, as_of, None, false).unwrap();
        assert_eq!(statuses.len(), 3);

        let food = statuses
            .iter()
            .find(|s| s.category_id == food_parent)
            .unwrap();
        // $100 groceries + $60 dining month-to-date.
        assert_eq!(food.spent_cents, 16_000);
        assert_eq!(food.budget_cents, 16_000);
        // typical to-date: both baseline charges land on/before day 15 -> $150/mo.
        // projected = 160 + max(0, 150 - 150) = 160 <= 160 budget -> OnTrack (not over).
        assert_eq!(food.state, BudgetState::OnTrack);

        let dining = statuses
            .iter()
            .find(|s| s.category_id == fx.dining)
            .unwrap();
        assert_eq!(dining.spent_cents, 6_000);
        // spent $60 > $55 budget -> Over.
        assert_eq!(dining.state, BudgetState::Over);

        let shopping = statuses
            .iter()
            .find(|s| s.category_id == fx.shopping)
            .unwrap();
        assert_eq!(shopping.state, BudgetState::OnTrack);
        assert!((shopping.pct_used - 30.0).abs() < 0.01);

        // Ordering: Over first, then AtRisk, then OnTrack.
        let ranks: Vec<u8> = statuses
            .iter()
            .map(|s| match s.state {
                BudgetState::Over => 0,
                BudgetState::AtRisk => 1,
                BudgetState::OnTrack => 2,
            })
            .collect();
        let mut sorted = ranks.clone();
        sorted.sort_unstable();
        assert_eq!(ranks, sorted);
    }

    #[test]
    fn budget_status_linear_projection_without_baseline() {
        let fx = setup();
        // Only the current (partial) month — no baseline months at all.
        add(
            &fx,
            "2025-10-05",
            -15_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "g-oct",
        );
        fx.db.upsert_budget(fx.groceries, 20_000).unwrap();

        let as_of = NaiveDate::from_ymd_opt(2025, 10, 15).unwrap();
        let statuses = compute_budget_status(&fx.db, as_of, None, false).unwrap();
        assert_eq!(statuses.len(), 1);
        let s = &statuses[0];
        // Linear: 150 * 31 / 15 = 310 -> projected $310 > $200 -> AtRisk (spent not yet over).
        assert_eq!(s.projected_cents, 31_000);
        assert_eq!(s.state, BudgetState::AtRisk);
    }

    #[test]
    fn budget_status_nets_refunds_and_flags_over() {
        let fx = setup();
        for m in ["2025-07", "2025-08", "2025-09"] {
            add(
                &fx,
                &format!("{m}-05"),
                -10_000,
                Some(fx.m_grocer),
                Some(fx.groceries),
                "costco",
                &format!("g-{m}"),
            );
        }
        add(
            &fx,
            "2025-10-05",
            -22_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "g-oct",
        );
        // Refund nets against the same category: 220 - 30 = 190 spent.
        add(
            &fx,
            "2025-10-10",
            3_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco refund",
            "r-oct",
        );
        fx.db.upsert_budget(fx.groceries, 15_000).unwrap();

        let as_of = NaiveDate::from_ymd_opt(2025, 10, 15).unwrap();
        let statuses = compute_budget_status(&fx.db, as_of, None, false).unwrap();
        assert_eq!(statuses[0].spent_cents, 19_000);
        assert_eq!(statuses[0].state, BudgetState::Over);
    }

    #[test]
    fn suggest_budgets_rounds_up_and_excludes_budgeted() {
        let fx = setup();
        for m in ["2025-07", "2025-08", "2025-09"] {
            add(
                &fx,
                &format!("{m}-05"),
                -10_500,
                Some(fx.m_grocer),
                Some(fx.groceries),
                "costco",
                &format!("g-{m}"),
            );
            add(
                &fx,
                &format!("{m}-07"),
                -2_000,
                Some(fx.m_cafe),
                Some(fx.dining),
                "local cafe",
                &format!("d-{m}"),
            );
        }
        add(
            &fx,
            "2025-10-05",
            -10_500,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "g-oct",
        );
        fx.db.upsert_budget(fx.dining, 5_000).unwrap();

        let as_of = NaiveDate::from_ymd_opt(2025, 10, 15).unwrap();
        let suggestions = suggest_budgets(&fx.db, as_of, 50).unwrap();
        assert!(suggestions.iter().all(|s| s.category_id != fx.dining));
        let groceries = suggestions
            .iter()
            .find(|s| s.category_id == fx.groceries)
            .expect("groceries should be suggested");
        // Typical $105/mo -> rounded UP to $110.
        assert_eq!(groceries.suggested_cents, 11_000);
        // Sorted descending by suggestion.
        let amts: Vec<i64> = suggestions.iter().map(|s| s.suggested_cents).collect();
        let mut sorted = amts.clone();
        sorted.sort_unstable_by(|a, b| b.cmp(a));
        assert_eq!(amts, sorted);
    }

    #[test]
    fn suggest_budgets_empty_without_two_baseline_months() {
        let fx = setup();
        add(
            &fx,
            "2025-09-05",
            -10_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "g-sep",
        );
        add(
            &fx,
            "2025-10-05",
            -10_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "g-oct",
        );
        let as_of = NaiveDate::from_ymd_opt(2025, 10, 15).unwrap();
        assert!(suggest_budgets(&fx.db, as_of, 5).unwrap().is_empty());
    }

    #[test]
    fn budget_insights_dedupe_against_category_above_usual() {
        let fx = setup();
        for m in ["2025-07", "2025-08", "2025-09"] {
            add(
                &fx,
                &format!("{m}-05"),
                -10_000,
                Some(fx.m_grocer),
                Some(fx.groceries),
                "costco",
                &format!("g-{m}"),
            );
        }
        // Groceries at $190 to-date vs typical $100 -> a $90 excess that would
        // normally surface CategoryAboveUsual (charges are normal-sized, so no
        // one-off anomaly can mask the assertion).
        add(
            &fx,
            "2025-10-05",
            -10_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "g-oct1",
        );
        add(
            &fx,
            "2025-10-10",
            -9_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "g-oct2",
        );
        let as_of = NaiveDate::from_ymd_opt(2025, 10, 15).unwrap();

        // Sanity check: without a budget, CategoryAboveUsual does fire here.
        let insights = compute_insights(&fx.db, as_of, None, false, 90_000).unwrap();
        assert!(insights
            .iter()
            .any(|i| i.kind == InsightKind::CategoryAboveUsual));

        // $190 spent > $180 budget -> BudgetOver, and the category insight is suppressed.
        fx.db.upsert_budget(fx.groceries, 18_000).unwrap();
        let insights = compute_insights(&fx.db, as_of, None, false, 90_000).unwrap();
        let budget = insights
            .iter()
            .find(|i| matches!(i.kind, InsightKind::BudgetOver | InsightKind::BudgetAtRisk))
            .expect("budget insight should fire");
        assert!(matches!(budget.drill, InsightDrill::Category { .. }));
        // No CategoryAboveUsual for the same category.
        let cat_hits: Vec<_> = insights
            .iter()
            .filter(|i| i.kind == InsightKind::CategoryAboveUsual)
            .filter(|i| {
                matches!(
                    i.drill,
                    InsightDrill::Category {
                        category_id: Some(id),
                        ..
                    } if id == fx.groceries
                )
            })
            .collect();
        assert!(
            cat_hits.is_empty(),
            "should be suppressed: {:?}",
            cat_hits.iter().map(|i| &i.title).collect::<Vec<_>>()
        );
    }

    #[test]
    fn budget_over_insight_reports_spent_minus_budget() {
        let fx = setup();
        for m in ["2025-07", "2025-08", "2025-09"] {
            add(
                &fx,
                &format!("{m}-05"),
                -10_000,
                Some(fx.m_grocer),
                Some(fx.groceries),
                "costco",
                &format!("g-{m}"),
            );
        }
        add(
            &fx,
            "2025-10-05",
            -25_000,
            Some(fx.m_grocer),
            Some(fx.groceries),
            "costco",
            "g-oct",
        );
        fx.db.upsert_budget(fx.groceries, 20_000).unwrap();

        let as_of = NaiveDate::from_ymd_opt(2025, 10, 15).unwrap();
        let insights = compute_insights(&fx.db, as_of, None, false, 90_000).unwrap();
        let over = insights
            .iter()
            .find(|i| i.kind == InsightKind::BudgetOver)
            .expect("over-budget insight expected");
        assert_eq!(over.impact_cents, 5_000);
    }
}
