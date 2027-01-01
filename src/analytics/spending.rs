use super::is_likely_unlinked_transfer;
use crate::db::Database;
use crate::error::{FinanceError, Result};
use crate::models::CategoryKind;
use chrono::{Datelike, Duration, NaiveDate};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

const WEEKDAY_LABELS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const TOP_TREND_CATEGORY_LIMIT: usize = 6;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategoryRanking {
    pub category_id: Option<i64>,
    pub category_name: String,
    pub kind: CategoryKind,
    pub spend_cents: i64,
    pub prev_window_spend_cents: i64,
    pub delta_cents: i64,
    pub delta_pct: Option<f64>,
    pub txn_count: usize,
    pub share_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MerchantRanking {
    pub merchant_id: Option<i64>,
    pub merchant_name: String,
    pub spend_cents: i64,
    pub prev_window_spend_cents: i64,
    pub txn_count: usize,
    pub avg_ticket_cents: i64,
    pub frequency_per_month: f64,
}

pub(crate) fn per_days(cents: i64, days: usize, period: usize) -> Option<i64> {
    (days > 0).then(|| (cents as f64 * period as f64 / days as f64).round() as i64)
}

#[test]
fn comparable_rates_use_actual_calendar_lengths() {
    assert_eq!(per_days(28000, 28, 1), per_days(31000, 31, 1));
    assert_eq!(per_days(31000, 31, 30), Some(30000));
    assert_eq!(per_days(100, 0, 30), None);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonthBridgeItem {
    pub category_id: Option<i64>,
    pub category_name: String,
    pub prev_cents: i64,
    pub curr_cents: i64,
    pub delta_cents: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonthBridge {
    pub prev_month: String,
    pub curr_month: String,
    pub prev_total_cents: i64,
    pub curr_total_cents: i64,
    pub total_delta_cents: i64,
    pub items: Vec<MonthBridgeItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpendingBreakdown {
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    pub total_spend_cents: i64,
    pub prev_total_spend_cents: i64,
    pub categories: Vec<CategoryRanking>,
    pub merchants: Vec<MerchantRanking>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpendingFilter {
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
    pub account_id: Option<i64>,
    /// `None` = All spending (essential + discretionary), `Some(Essential)`, or `Some(Discretionary)`.
    pub kind_filter: Option<CategoryKind>,
    pub exclude_one_offs: bool,
}

impl SpendingFilter {
    pub fn new(start_date: NaiveDate, end_date: NaiveDate) -> Self {
        Self {
            start_date,
            end_date,
            account_id: None,
            kind_filter: None,
            exclude_one_offs: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LargestTxnInfo {
    pub txn_id: i64,
    pub txn_date: NaiveDate,
    pub merchant_name: String,
    pub category_name: String,
    pub account_label: String,
    /// Positive spend magnitude in cents.
    pub amount_cents: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonthlySpendPoint {
    pub month: String,
    pub total_cents: i64,
    pub essential_cents: i64,
    pub discretionary_cents: i64,
    pub txn_count: usize,
    /// Aligned with `DetailedSpendingAnalysis::top_trend_categories` (+ `"Other"` if > 6 categories).
    pub category_cents: Vec<(String, i64)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeekdaySpend {
    /// 0 = Mon .. 6 = Sun
    pub weekday_index: usize,
    /// "Mon" .. "Sun"
    pub label: String,
    pub total_cents: i64,
    pub avg_per_txn_cents: i64,
    pub txn_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountSpend {
    pub account_id: i64,
    pub account_name: String,
    pub spend_cents: i64,
    pub prev_spend_cents: i64,
    pub share_pct: f64,
    pub txn_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CumulativeSpendPoint {
    /// 1-based day index (`1..=N`) within the window.
    pub day_index: usize,
    pub cumulative_cents: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetailedSpendingAnalysis {
    pub breakdown: SpendingBreakdown,
    pub essential_cents: i64,
    pub discretionary_cents: i64,
    pub essential_pct: f64,
    pub discretionary_pct: f64,
    pub txn_count: usize,
    pub daily_avg_cents: i64,
    pub avg_txn_cents: i64,
    pub median_txn_cents: i64,
    pub largest_txn: Option<LargestTxnInfo>,
    #[serde(default)]
    pub recent: Vec<LargestTxnInfo>,
    pub top_trend_categories: Vec<String>,
    pub monthly_trend: Vec<MonthlySpendPoint>,
    /// Always 7 elements ordered Mon..Sun.
    pub weekday_spending: Vec<WeekdaySpend>,
    pub account_breakdown: Vec<AccountSpend>,
    pub cumulative_current: Vec<CumulativeSpendPoint>,
    pub cumulative_previous: Vec<CumulativeSpendPoint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum MerchantKey {
    Id(i64),
    Description(String),
}

pub(crate) struct CategoryAgg {
    pub kind: CategoryKind,
    pub spend_cents: i64,
    pub txn_ids: HashSet<i64>,
}

pub(crate) struct MerchantAgg {
    pub merchant_id: Option<i64>,
    pub merchant_name: String,
    pub spend_cents: i64,
    pub txn_ids: HashSet<i64>,
}

struct AccountAgg {
    account_name: String,
    spend_cents: i64,
    txn_ids: HashSet<i64>,
}

struct MonthAgg {
    total_cents: i64,
    essential_cents: i64,
    discretionary_cents: i64,
    txn_ids: HashSet<i64>,
    cat_spend: HashMap<Option<i64>, i64>,
}

struct TxnAgg {
    txn_id: i64,
    txn_date: NaiveDate,
    merchant_name: String,
    account_label: String,
    total_spend_cents: i64,
    cat_spend: HashMap<Option<i64>, i64>,
}

#[derive(Clone)]
pub(crate) struct EffectiveSpendRow {
    pub txn_id: i64,
    pub account_id: i64,
    pub account_label: String,
    pub txn_date: NaiveDate,
    pub month: String,
    pub cat_id: Option<i64>,
    pub kind: CategoryKind,
    pub merchant_id: Option<i64>,
    pub merchant_label: String,
    pub spend_cents: i64,
}

/// Compute spending rankings by category and merchant over `[start_date, end_date]`
/// alongside an immediately preceding comparison window of equal duration.
pub fn compute_spending_breakdown(
    db: &Database,
    start_date: NaiveDate,
    end_date: NaiveDate,
) -> Result<SpendingBreakdown> {
    let filter = SpendingFilter::new(start_date, end_date);
    compute_spending_breakdown_filtered(db, &filter)
}

fn compute_spending_breakdown_filtered(
    db: &Database,
    filter: &SpendingFilter,
) -> Result<SpendingBreakdown> {
    if filter.end_date < filter.start_date {
        return Err(FinanceError::Validation(
            "end_date must be greater than or equal to start_date".into(),
        ));
    }

    let duration_days = (filter.end_date - filter.start_date).num_days() + 1;
    let (Some(prev_end), Some(prev_start)) = (
        filter.start_date.checked_sub_signed(Duration::days(1)),
        filter
            .start_date
            .checked_sub_signed(Duration::days(duration_days)),
    ) else {
        return Err(FinanceError::Validation(
            "date range is out of bounds".into(),
        ));
    };

    let cat_labels = db.category_display_map()?;
    let curr_rows = query_filtered_window_rows(db, filter.start_date, filter.end_date, filter)?;
    let prev_rows = query_filtered_window_rows(db, prev_start, prev_end, filter)?;

    let (curr_cats, curr_merchants, total_spend_cents) = aggregate_cats_and_merchants(&curr_rows);
    let (prev_cats, prev_merchants, prev_total_spend_cents) =
        aggregate_cats_and_merchants(&prev_rows);

    Ok(build_spending_breakdown(
        filter.start_date,
        filter.end_date,
        duration_days,
        &cat_labels,
        curr_cats,
        curr_merchants,
        total_spend_cents,
        &prev_cats,
        &prev_merchants,
        prev_total_spend_cents,
    ))
}

/// Compute comprehensive spending analytics over `filter` alongside an equal-length
/// preceding comparison window, honoring splits, transfer exclusion, account filter,
/// essential/discretionary kind filter, and one-off exclusion.
pub fn compute_detailed_spending_analysis(
    db: &Database,
    filter: &SpendingFilter,
) -> Result<DetailedSpendingAnalysis> {
    detailed_with_comparison(db, filter, None)
}

pub(crate) fn detailed_with_comparison(
    db: &Database,
    filter: &SpendingFilter,
    comparison: Option<(NaiveDate, NaiveDate)>,
) -> Result<DetailedSpendingAnalysis> {
    if filter.end_date < filter.start_date {
        return Err(FinanceError::Validation(
            "end_date must be greater than or equal to start_date".into(),
        ));
    }

    let duration_days = (filter.end_date - filter.start_date).num_days() + 1;
    let duration_days_usize = duration_days as usize;
    let (Some(prev_end), Some(prev_start)) = (
        filter.start_date.checked_sub_signed(Duration::days(1)),
        filter
            .start_date
            .checked_sub_signed(Duration::days(duration_days)),
    ) else {
        return Err(FinanceError::Validation(
            "date range is out of bounds".into(),
        ));
    };

    let (prev_start, prev_end) = comparison.unwrap_or((prev_start, prev_end));
    let cat_labels = db.category_display_map()?;
    let curr_rows = query_filtered_window_rows(db, filter.start_date, filter.end_date, filter)?;
    let prev_rows = query_filtered_window_rows(db, prev_start, prev_end, filter)?;

    // Category & merchant rankings (reusing shared aggregation)
    let (curr_cats, curr_merchants, total_spend_cents) = aggregate_cats_and_merchants(&curr_rows);
    let (prev_cats, prev_merchants, prev_total_spend_cents) =
        aggregate_cats_and_merchants(&prev_rows);
    let essential_cents: i64 = curr_cats
        .values()
        .filter(|c| c.kind == CategoryKind::Essential)
        .map(|c| c.spend_cents)
        .sum();
    let discretionary_cents = total_spend_cents - essential_cents;

    let breakdown = build_spending_breakdown(
        filter.start_date,
        filter.end_date,
        duration_days,
        &cat_labels,
        curr_cats,
        curr_merchants,
        total_spend_cents,
        &prev_cats,
        &prev_merchants,
        prev_total_spend_cents,
    );

    // Essential vs Discretionary, per-transaction metrics, monthly trend, accounts, and daily series
    let mut curr_txns: HashMap<i64, TxnAgg> = HashMap::new();
    let mut monthly_aggs: BTreeMap<String, MonthAgg> = BTreeMap::new();
    let mut curr_accounts: HashMap<i64, AccountAgg> = HashMap::new();
    let daily_curr = daily_changes(&curr_rows, filter.start_date, duration_days_usize);

    let mut cat_kinds: HashMap<Option<i64>, CategoryKind> = HashMap::new();

    for row in &curr_rows {
        let is_purchase = row.spend_cents > 0;
        cat_kinds.insert(row.cat_id, row.kind);

        // Per-transaction aggregate (respects splits as a single transaction); refunds are not purchases.
        if is_purchase {
            let txn_entry = curr_txns.entry(row.txn_id).or_insert_with(|| TxnAgg {
                txn_id: row.txn_id,
                txn_date: row.txn_date,
                merchant_name: row.merchant_label.clone(),
                account_label: row.account_label.clone(),
                total_spend_cents: 0,
                cat_spend: HashMap::new(),
            });
            txn_entry.total_spend_cents += row.spend_cents;
            *txn_entry.cat_spend.entry(row.cat_id).or_insert(0) += row.spend_cents;
        }

        // Monthly trend aggregate (totals derived from refund-netted category spend below)
        let m_entry = monthly_aggs
            .entry(row.month.clone())
            .or_insert_with(|| MonthAgg {
                total_cents: 0,
                essential_cents: 0,
                discretionary_cents: 0,
                txn_ids: HashSet::new(),
                cat_spend: HashMap::new(),
            });
        if is_purchase {
            m_entry.txn_ids.insert(row.txn_id);
        }
        *m_entry.cat_spend.entry(row.cat_id).or_insert(0) += row.spend_cents;

        // Account aggregate
        let a_entry = curr_accounts
            .entry(row.account_id)
            .or_insert_with(|| AccountAgg {
                account_name: row.account_label.clone(),
                spend_cents: 0,
                txn_ids: HashSet::new(),
            });
        a_entry.spend_cents += row.spend_cents;
        if is_purchase {
            a_entry.txn_ids.insert(row.txn_id);
        }
    }

    for agg in monthly_aggs.values_mut() {
        agg.cat_spend.retain(|_, v| *v > 0);
        for (cat_id, &amt) in &agg.cat_spend {
            agg.total_cents += amt;
            match cat_kinds.get(cat_id) {
                Some(CategoryKind::Essential) => agg.essential_cents += amt,
                _ => agg.discretionary_cents += amt,
            }
        }
    }
    monthly_aggs.retain(|_, agg| agg.total_cents > 0);
    curr_accounts.retain(|_, agg| agg.spend_cents > 0);

    // Previous window: account totals & daily cumulative series
    let mut prev_account_spend: HashMap<i64, i64> = HashMap::new();
    let daily_prev = daily_changes(
        &prev_rows,
        prev_start,
        (prev_end - prev_start).num_days() as usize + 1,
    );
    for row in &prev_rows {
        *prev_account_spend.entry(row.account_id).or_insert(0) += row.spend_cents;
    }

    let essential_pct = if total_spend_cents > 0 {
        (essential_cents as f64 / total_spend_cents as f64) * 100.0
    } else {
        0.0
    };
    let discretionary_pct = if total_spend_cents > 0 {
        (discretionary_cents as f64 / total_spend_cents as f64) * 100.0
    } else {
        0.0
    };

    // Transaction-level summary statistics & weekday aggregation
    let txn_count = curr_txns.len();
    let daily_avg_cents = (total_spend_cents as f64 / duration_days as f64).round() as i64;

    let mut txn_amounts: Vec<i64> = Vec::with_capacity(txn_count);
    let mut largest_txn_agg: Option<&TxnAgg> = None;
    let mut weekday_totals = [0i64; 7];
    let mut weekday_counts = [0usize; 7];

    for txn in curr_txns.values() {
        txn_amounts.push(txn.total_spend_cents);

        let wd = txn.txn_date.weekday().num_days_from_monday() as usize;
        weekday_totals[wd] += txn.total_spend_cents;
        weekday_counts[wd] += 1;

        let is_larger = match largest_txn_agg {
            None => true,
            Some(best) => {
                txn.total_spend_cents > best.total_spend_cents
                    || (txn.total_spend_cents == best.total_spend_cents
                        && (txn.txn_date > best.txn_date
                            || (txn.txn_date == best.txn_date && txn.txn_id > best.txn_id)))
            }
        };
        if is_larger {
            largest_txn_agg = Some(txn);
        }
    }

    txn_amounts.sort_unstable();
    let avg_txn_cents = if txn_count > 0 {
        (txn_amounts.iter().sum::<i64>() as f64 / txn_count as f64).round() as i64
    } else {
        0
    };
    let median_txn_cents = if txn_amounts.is_empty() {
        0
    } else {
        let mid = txn_amounts.len() / 2;
        if txn_amounts.len() % 2 == 1 {
            txn_amounts[mid]
        } else {
            ((txn_amounts[mid - 1] + txn_amounts[mid]) as f64 / 2.0).round() as i64
        }
    };

    let describe = |t: &TxnAgg| {
        let category_name = t
            .cat_spend
            .iter()
            .map(|(cat_id, &spend)| {
                let name = cat_id
                    .and_then(|id| cat_labels.get(&id).cloned())
                    .unwrap_or_else(|| "Uncategorized".to_string());
                (spend, name)
            })
            .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)))
            .map(|(_, name)| name)
            .unwrap_or_else(|| "Uncategorized".to_string());

        LargestTxnInfo {
            txn_id: t.txn_id,
            txn_date: t.txn_date,
            merchant_name: t.merchant_name.clone(),
            category_name,
            account_label: t.account_label.clone(),
            amount_cents: t.total_spend_cents,
        }
    };
    let largest_txn = largest_txn_agg.map(describe);
    let mut ordered: Vec<_> = curr_txns.values().collect();
    ordered.sort_unstable_by_key(|t| std::cmp::Reverse((t.txn_date, t.txn_id)));
    let recent = ordered.into_iter().take(7).map(describe).collect();

    // Top trend categories (up to 6) + "Other" bucket when more than 6 categories exist
    let top_trend_pairs: Vec<(Option<i64>, String)> = breakdown
        .categories
        .iter()
        .take(TOP_TREND_CATEGORY_LIMIT)
        .map(|c| (c.category_id, c.category_name.clone()))
        .collect();
    let has_other_categories = breakdown.categories.len() > TOP_TREND_CATEGORY_LIMIT;
    let top_trend_categories: Vec<String> = top_trend_pairs
        .iter()
        .map(|(_, name)| name.clone())
        .collect();

    let monthly_trend: Vec<MonthlySpendPoint> = monthly_aggs
        .into_iter()
        .map(|(month, agg)| {
            let mut category_cents =
                Vec::with_capacity(top_trend_pairs.len() + usize::from(has_other_categories));
            let mut top_sum = 0i64;
            for (cat_id, name) in &top_trend_pairs {
                let amt = agg.cat_spend.get(cat_id).copied().unwrap_or(0);
                top_sum += amt;
                category_cents.push((name.clone(), amt));
            }
            if has_other_categories {
                category_cents.push(("Other".to_string(), agg.total_cents - top_sum));
            }
            MonthlySpendPoint {
                month,
                total_cents: agg.total_cents,
                essential_cents: agg.essential_cents,
                discretionary_cents: agg.discretionary_cents,
                txn_count: agg.txn_ids.len(),
                category_cents,
            }
        })
        .collect();

    // Weekday spending (always 7 elements Mon..Sun)
    let weekday_spending: Vec<WeekdaySpend> = (0..7)
        .map(|idx| {
            let total_cents = weekday_totals[idx];
            let count = weekday_counts[idx];
            let avg_per_txn_cents = if count > 0 {
                (total_cents as f64 / count as f64).round() as i64
            } else {
                0
            };
            WeekdaySpend {
                weekday_index: idx,
                label: WEEKDAY_LABELS[idx].to_string(),
                total_cents,
                avg_per_txn_cents,
                txn_count: count,
            }
        })
        .collect();

    // Account breakdown sorted by spend_cents DESC
    let mut account_breakdown: Vec<AccountSpend> = curr_accounts
        .into_iter()
        .map(|(account_id, agg)| {
            let prev_spend_cents = prev_account_spend
                .get(&account_id)
                .copied()
                .unwrap_or(0)
                .max(0);
            let share_pct = if total_spend_cents > 0 {
                (agg.spend_cents as f64 / total_spend_cents as f64) * 100.0
            } else {
                0.0
            };
            AccountSpend {
                account_id,
                account_name: agg.account_name,
                spend_cents: agg.spend_cents,
                prev_spend_cents,
                share_pct,
                txn_count: agg.txn_ids.len(),
            }
        })
        .collect();

    account_breakdown.sort_by(|a, b| {
        b.spend_cents
            .cmp(&a.spend_cents)
            .then_with(|| a.account_name.cmp(&b.account_name))
            .then_with(|| a.account_id.cmp(&b.account_id))
    });

    let cumulative_current = build_cumulative_series(&daily_curr);
    let cumulative_previous = build_cumulative_series(&daily_prev);

    Ok(DetailedSpendingAnalysis {
        breakdown,
        essential_cents,
        discretionary_cents,
        essential_pct,
        discretionary_pct,
        txn_count,
        daily_avg_cents,
        avg_txn_cents,
        median_txn_cents,
        largest_txn,
        recent,
        top_trend_categories,
        monthly_trend,
        weekday_spending,
        account_breakdown,
        cumulative_current,
        cumulative_previous,
    })
}

pub(crate) fn aggregate_cats_and_merchants(
    rows: &[EffectiveSpendRow],
) -> (
    HashMap<Option<i64>, CategoryAgg>,
    HashMap<MerchantKey, MerchantAgg>,
    i64,
) {
    let mut cats: HashMap<Option<i64>, CategoryAgg> = HashMap::new();
    let mut merchants: HashMap<MerchantKey, MerchantAgg> = HashMap::new();

    for row in rows {
        let c_entry = cats.entry(row.cat_id).or_insert_with(|| CategoryAgg {
            kind: row.kind,
            spend_cents: 0,
            txn_ids: HashSet::new(),
        });
        c_entry.spend_cents += row.spend_cents;
        if row.spend_cents > 0 {
            c_entry.txn_ids.insert(row.txn_id);
        }

        let m_key = match row.merchant_id {
            Some(mid) => MerchantKey::Id(mid),
            None => MerchantKey::Description(row.merchant_label.to_lowercase()),
        };
        let m_entry = merchants.entry(m_key).or_insert_with(|| MerchantAgg {
            merchant_id: row.merchant_id,
            merchant_name: row.merchant_label.clone(),
            spend_cents: 0,
            txn_ids: HashSet::new(),
        });
        m_entry.spend_cents += row.spend_cents;
        if row.spend_cents > 0 {
            m_entry.txn_ids.insert(row.txn_id);
        }
    }

    // Refunds offset spend; a category or merchant refunded down to zero has no spending left.
    cats.retain(|_, c| c.spend_cents > 0);
    merchants.retain(|_, m| m.spend_cents > 0);
    let total_spend = cats.values().map(|c| c.spend_cents).sum();

    (cats, merchants, total_spend)
}

#[allow(clippy::too_many_arguments)]
fn build_spending_breakdown(
    start_date: NaiveDate,
    end_date: NaiveDate,
    duration_days: i64,
    cat_labels: &HashMap<i64, String>,
    curr_cats: HashMap<Option<i64>, CategoryAgg>,
    curr_merchants: HashMap<MerchantKey, MerchantAgg>,
    total_spend_cents: i64,
    prev_cats: &HashMap<Option<i64>, CategoryAgg>,
    prev_merchants: &HashMap<MerchantKey, MerchantAgg>,
    prev_total_spend_cents: i64,
) -> SpendingBreakdown {
    let mut categories: Vec<CategoryRanking> = curr_cats
        .into_iter()
        .map(|(cat_id, agg)| {
            let category_name = cat_id
                .and_then(|id| cat_labels.get(&id).cloned())
                .unwrap_or_else(|| "Uncategorized".to_string());
            let prev_window_spend_cents =
                prev_cats.get(&cat_id).map(|p| p.spend_cents).unwrap_or(0);
            let delta_cents = agg.spend_cents - prev_window_spend_cents;
            let delta_pct = if prev_window_spend_cents > 0 {
                Some((delta_cents as f64 / prev_window_spend_cents as f64) * 100.0)
            } else {
                None
            };
            let share_pct = if total_spend_cents > 0 {
                (agg.spend_cents as f64 / total_spend_cents as f64) * 100.0
            } else {
                0.0
            };

            CategoryRanking {
                category_id: cat_id,
                category_name,
                kind: agg.kind,
                spend_cents: agg.spend_cents,
                prev_window_spend_cents,
                delta_cents,
                delta_pct,
                txn_count: agg.txn_ids.len(),
                share_pct,
            }
        })
        .collect();

    categories.sort_by(|a, b| {
        b.spend_cents
            .cmp(&a.spend_cents)
            .then_with(|| a.category_name.cmp(&b.category_name))
    });

    let window_months = if (28..=31).contains(&duration_days) {
        1.0
    } else {
        (duration_days as f64 / 30.4375).max(1.0)
    };

    let mut merchants: Vec<MerchantRanking> = curr_merchants
        .into_iter()
        .map(|(key, agg)| {
            let prev_window_spend_cents =
                prev_merchants.get(&key).map(|p| p.spend_cents).unwrap_or(0);
            let txn_count = agg.txn_ids.len();
            let avg_ticket_cents = if txn_count > 0 {
                (agg.spend_cents as f64 / txn_count as f64).round() as i64
            } else {
                0
            };
            let frequency_per_month = txn_count as f64 / window_months;

            MerchantRanking {
                merchant_id: agg.merchant_id,
                merchant_name: agg.merchant_name,
                spend_cents: agg.spend_cents,
                prev_window_spend_cents,
                txn_count,
                avg_ticket_cents,
                frequency_per_month,
            }
        })
        .collect();

    merchants.sort_by(|a, b| {
        b.spend_cents
            .cmp(&a.spend_cents)
            .then_with(|| a.merchant_name.cmp(&b.merchant_name))
    });

    SpendingBreakdown {
        start_date,
        end_date,
        total_spend_cents,
        prev_total_spend_cents,
        categories,
        merchants,
    }
}

// Apply the same per-category refund floor as the headline at every date.
fn daily_changes(rows: &[EffectiveSpendRow], start: NaiveDate, days: usize) -> Vec<i64> {
    let mut totals = HashMap::new();
    let mut daily = vec![0; days];
    for row in rows {
        let net = totals.entry(row.cat_id).or_insert(0i64);
        let before = (*net).max(0);
        *net += row.spend_cents;
        daily[(row.txn_date - start).num_days() as usize] += (*net).max(0) - before;
    }
    daily
}

fn build_cumulative_series(daily_spend: &[i64]) -> Vec<CumulativeSpendPoint> {
    let n = daily_spend.len();
    if n == 0 {
        return Vec::new();
    }
    let step = if n <= 366 {
        1
    } else {
        7usize.max(n.div_ceil(366))
    };

    let mut running = 0i64;
    let mut out = Vec::with_capacity(if step == 1 { n } else { n / step + 2 });
    for (idx, &amt) in daily_spend.iter().enumerate() {
        running += amt;
        let day_index = idx + 1;
        if step == 1 || day_index == 1 || day_index % step == 0 || day_index == n {
            out.push(CumulativeSpendPoint {
                day_index,
                cumulative_cents: running,
            });
        }
    }
    out
}

pub(crate) fn query_filtered_window_rows(
    db: &Database,
    start_date: NaiveDate,
    end_date: NaiveDate,
    filter: &SpendingFilter,
) -> Result<Vec<EffectiveSpendRow>> {
    let start_s = start_date.format("%Y-%m-%d").to_string();
    let end_s = end_date.format("%Y-%m-%d").to_string();
    let kind_s = filter.kind_filter.map(|k| k.as_str());
    let exclude_one_offs_flag = if filter.exclude_one_offs { 1i64 } else { 0i64 };

    let mut stmt = db.conn().prepare(
        "SELECT e.transaction_id,
                e.account_id,
                a.nickname AS account_label,
                e.txn_date,
                e.month,
                e.category_id,
                COALESCE(c.kind, 'discretionary') AS cat_kind,
                e.merchant_id,
                COALESCE(m.canonical_name, NULLIF(trim(t.clean_description), ''), t.raw_description) AS merchant_label,
                -e.amount_cents AS spend_cents,
                CASE WHEN e.category_id IS NULL THEN t.raw_description END
         FROM v_effective_transactions e
         INNER JOIN transactions t ON t.id = e.transaction_id
         INNER JOIN accounts a ON a.id = e.account_id
         LEFT JOIN categories c ON c.id = e.category_id
         LEFT JOIN merchants m ON m.id = e.merchant_id
         WHERE e.transfer_group_id IS NULL
           AND COALESCE(c.kind, 'discretionary') IN ('essential', 'discretionary')
           AND (?3 IS NULL OR COALESCE(c.kind, 'discretionary') = ?3)
           AND (?4 IS NULL OR e.account_id = ?4)
           AND (?5 = 0 OR e.is_one_off = 0)
           AND (e.amount_cents < 0 OR c.id IS NOT NULL)
           AND e.txn_date >= ?1
           AND e.txn_date <= ?2 ORDER BY e.txn_date",
    )?;

    let rows = stmt.query_map(
        params![
            start_s,
            end_s,
            kind_s,
            filter.account_id,
            exclude_one_offs_flag
        ],
        |r| {
            if r.get::<_, Option<String>>(10)?
                .as_deref()
                .is_some_and(is_likely_unlinked_transfer)
            {
                return Ok(None);
            }
            let txn_date_s: String = r.get(3)?;
            let kind_str: String = r.get(6)?;
            Ok(Some(EffectiveSpendRow {
                txn_id: r.get(0)?,
                account_id: r.get(1)?,
                account_label: r.get(2)?,
                txn_date: NaiveDate::parse_from_str(&txn_date_s, "%Y-%m-%d").unwrap_or(start_date),
                month: r.get(4)?,
                cat_id: r.get(5)?,
                kind: CategoryKind::parse(&kind_str).unwrap_or(CategoryKind::Discretionary),
                merchant_id: r.get(7)?,
                merchant_label: r.get(8)?,
                spend_cents: r.get(9)?,
            }))
        },
    )?;

    rows.filter_map(|row| row.transpose())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(Into::into)
}

/// Compare category spending between two `YYYY-MM` months, sorted by largest absolute delta.
pub fn compute_month_bridge(
    db: &Database,
    prev_month: &str,
    curr_month: &str,
) -> Result<MonthBridge> {
    compute_month_bridge_filtered(db, prev_month, curr_month, None, false)
}

/// Compare category spending between two `YYYY-MM` months, optionally filtered by account
/// and/or excluding transactions flagged as one-offs, sorted by largest absolute delta.
pub fn compute_month_bridge_filtered(
    db: &Database,
    prev_month: &str,
    curr_month: &str,
    account_id: Option<i64>,
    exclude_one_offs: bool,
) -> Result<MonthBridge> {
    let cat_labels = db.category_display_map()?;
    let exclude_one_offs_flag = if exclude_one_offs { 1i64 } else { 0i64 };

    let mut stmt = db.conn().prepare(
        "SELECT e.category_id,
                SUM(CASE WHEN e.month = ?1 THEN -e.amount_cents ELSE 0 END) AS prev_cents,
                SUM(CASE WHEN e.month = ?2 THEN -e.amount_cents ELSE 0 END) AS curr_cents,
                CASE WHEN e.category_id IS NULL THEN t.raw_description END AS uncategorized_description
         FROM v_effective_transactions e
         INNER JOIN transactions t ON t.id = e.transaction_id
         LEFT JOIN categories c ON c.id = e.category_id
         WHERE e.transfer_group_id IS NULL
           AND COALESCE(c.kind, 'discretionary') IN ('essential', 'discretionary')
           AND (e.amount_cents < 0 OR c.id IS NOT NULL)
           AND e.month IN (?1, ?2)
           AND (?3 IS NULL OR e.account_id = ?3)
           AND (?4 = 0 OR e.is_one_off = 0)
         GROUP BY e.category_id, uncategorized_description",
    )?;

    let mut items = Vec::new();
    let mut prev_total_cents = 0i64;
    let mut curr_total_cents = 0i64;

    let rows = stmt.query_map(
        params![prev_month, curr_month, account_id, exclude_one_offs_flag],
        |r| {
            Ok((
                r.get::<_, Option<i64>>(0)?,
                r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                r.get::<_, Option<String>>(3)?,
            ))
        },
    )?;

    let mut by_category = HashMap::new();
    for row in rows {
        let (cat_id, prev_cents, curr_cents, uncategorized_description) = row?;
        if uncategorized_description
            .as_deref()
            .is_some_and(is_likely_unlinked_transfer)
        {
            continue;
        }
        let (prev, curr) = by_category.entry(cat_id).or_insert((0i64, 0i64));
        *prev += prev_cents;
        *curr += curr_cents;
    }
    for (cat_id, (prev, curr)) in by_category {
        let prev_cents = prev.max(0);
        let curr_cents = curr.max(0);
        if prev_cents == 0 && curr_cents == 0 {
            continue;
        }
        prev_total_cents += prev_cents;
        curr_total_cents += curr_cents;
        let category_name = cat_id
            .and_then(|id| cat_labels.get(&id).cloned())
            .unwrap_or_else(|| "Uncategorized".to_string());
        items.push(MonthBridgeItem {
            category_id: cat_id,
            category_name,
            prev_cents,
            curr_cents,
            delta_cents: curr_cents - prev_cents,
        });
    }

    items.sort_by(|a, b| {
        b.delta_cents
            .abs()
            .cmp(&a.delta_cents.abs())
            .then_with(|| b.curr_cents.cmp(&a.curr_cents))
            .then_with(|| a.category_name.cmp(&b.category_name))
            .then_with(|| a.category_id.cmp(&b.category_id))
    });

    Ok(MonthBridge {
        prev_month: prev_month.to_string(),
        curr_month: curr_month.to_string(),
        prev_total_cents,
        curr_total_cents,
        total_delta_cents: curr_total_cents - prev_total_cents,
        items,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewTransaction;
    use crate::models::{AccountType, CategorySource};

    #[test]
    fn spending_breakdown_and_month_bridge_handle_splits_and_deltas() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        let m_grocer = db.upsert_merchant("Costco", None).unwrap();
        let m_cafe = db.upsert_merchant("Starbucks", None).unwrap();

        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();
        let dining = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();
        let coffee = db
            .find_category_by_path("Food > Coffee & Cafes")
            .unwrap()
            .unwrap();

        let add = |date: &str, amt: i64, mid: i64, cid: i64, fp: &str| -> i64 {
            db.insert_transaction_dedup(&NewTransaction {
                account_id: acc.id,
                statement_id: None,
                txn_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
                post_date: None,
                amount_cents: amt,
                raw_description: fp.to_string(),
                clean_description: fp.to_string(),
                merchant_id: Some(mid),
                category_id: Some(cid),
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
        };

        // Prev window (Jan 1 - Jan 31): $100 groceries, $50 coffee
        add("2025-01-10", -10_000, m_grocer.id, groceries.id, "j1");
        add("2025-01-20", -5_000, m_cafe.id, coffee.id, "j2");

        // Curr window (Feb 1 - Mar 3 -> 31 days vs prev 31 days Jan 1 - Jan 31):
        // Costco $300 split: $220 groceries + $80 dining; Starbucks 2x $10 = $20
        let split_id = add("2025-02-05", -30_000, m_grocer.id, groceries.id, "f1");
        db.set_transaction_splits(
            split_id,
            &[(groceries.id, -22_000, None), (dining.id, -8_000, None)],
        )
        .unwrap();
        add("2025-02-12", -1_000, m_cafe.id, coffee.id, "f2");
        add("2025-02-22", -1_000, m_cafe.id, coffee.id, "f3");

        let breakdown = compute_spending_breakdown(
            &db,
            NaiveDate::from_ymd_opt(2025, 2, 1).unwrap(),
            NaiveDate::from_ymd_opt(2025, 3, 3).unwrap(),
        )
        .unwrap();

        assert_eq!(breakdown.total_spend_cents, 32_000);
        assert_eq!(breakdown.prev_total_spend_cents, 15_000);
        assert_eq!(breakdown.categories[0].category_name, "Food > Groceries");
        assert_eq!(breakdown.categories[0].spend_cents, 22_000);
        assert_eq!(breakdown.categories[0].prev_window_spend_cents, 10_000);
        assert_eq!(breakdown.categories[0].delta_cents, 12_000);

        // Costco has txn_count = 1 even though split into 2 lines
        assert_eq!(breakdown.merchants[0].merchant_name, "Costco");
        assert_eq!(breakdown.merchants[0].txn_count, 1);
        assert_eq!(breakdown.merchants[0].avg_ticket_cents, 30_000);

        // Month bridge 2025-01 -> 2025-02 sorted by |delta| descending: Groceries (+120), Dining (+80), Coffee (-30)
        let bridge = compute_month_bridge(&db, "2025-01", "2025-02").unwrap();
        assert_eq!(bridge.total_delta_cents, 17_000);
        assert_eq!(bridge.items[0].category_name, "Food > Groceries");
        assert_eq!(bridge.items[0].delta_cents, 12_000);
        assert_eq!(bridge.items[1].category_name, "Food > Restaurants");
        assert_eq!(bridge.items[1].delta_cents, 8_000);
        assert_eq!(bridge.items[2].category_name, "Food > Coffee & Cafes");
        assert_eq!(bridge.items[2].delta_cents, -3_000);
    }

    fn insert_test_txn(
        db: &Database,
        account_id: i64,
        date: &str,
        amount_cents: i64,
        merchant_id: Option<i64>,
        category_id: Option<i64>,
        fp: &str,
    ) -> i64 {
        db.insert_transaction_dedup(&NewTransaction {
            account_id,
            statement_id: None,
            txn_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
            post_date: None,
            amount_cents,
            raw_description: fp.to_string(),
            clean_description: fp.to_string(),
            merchant_id,
            category_id,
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
    fn spending_and_month_bridge_skip_uncategorized_payment_descriptions() {
        let db = Database::open_in_memory().unwrap();
        let bank = db
            .upsert_account("Bank", AccountType::Chequing, "1000", None, "CAD")
            .unwrap();
        let grocery = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();
        insert_test_txn(
            &db,
            bank.id,
            "2025-01-03",
            -30_000,
            None,
            None,
            "MB-CREDIT CARD",
        );
        insert_test_txn(
            &db,
            bank.id,
            "2025-02-01",
            -50_000,
            None,
            None,
            "AMEX BILL PAYMENT",
        );
        insert_test_txn(&db, bank.id, "2025-02-02", -2_500, None, None, "Bookshop");
        insert_test_txn(
            &db,
            bank.id,
            "2025-02-03",
            -1_000,
            None,
            Some(grocery.id),
            "LOC PAY",
        );

        let breakdown = compute_spending_breakdown(
            &db,
            NaiveDate::from_ymd_opt(2025, 2, 1).unwrap(),
            NaiveDate::from_ymd_opt(2025, 2, 28).unwrap(),
        )
        .unwrap();
        assert_eq!(breakdown.total_spend_cents, 3_500);
        let bridge = compute_month_bridge(&db, "2025-01", "2025-02").unwrap();
        assert_eq!(bridge.prev_total_cents, 0);
        assert_eq!(bridge.curr_total_cents, 3_500);
    }

    #[test]
    fn detailed_analysis_essential_discretionary_stats_and_largest_txn() {
        let db = Database::open_in_memory().unwrap();
        let amex = db
            .upsert_account(
                "Amex",
                AccountType::ChargeCard,
                "1004",
                Some("Amex Cobalt"),
                "CAD",
            )
            .unwrap();
        let m_costco = db.upsert_merchant("Costco", None).unwrap();
        let m_rent = db.upsert_merchant("Landlord", None).unwrap();
        let m_cafe = db.upsert_merchant("Starbucks", None).unwrap();

        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap(); // Essential
        let rent = db
            .find_category_by_path("Housing > Rent & Mortgage")
            .unwrap()
            .unwrap(); // Essential
        let dining = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap(); // Discretionary
        let coffee = db
            .find_category_by_path("Food > Coffee & Cafes")
            .unwrap()
            .unwrap(); // Discretionary
        let transfer_cat = db
            .find_category_by_path("Transfers > Credit Card Payment")
            .unwrap()
            .unwrap();

        // 10-day window: 2025-03-01 ..= 2025-03-10
        // Txns:
        // 1) Rent: $1,000 (Essential) on 2025-03-01
        let rent_id = insert_test_txn(
            &db,
            amex.id,
            "2025-03-01",
            -100_000,
            Some(m_rent.id),
            Some(rent.id),
            "t_rent",
        );
        // 2) Costco split: $300 total ($200 Groceries Essential + $100 Dining Discretionary) on 2025-03-03
        let split_id = insert_test_txn(
            &db,
            amex.id,
            "2025-03-03",
            -30_000,
            Some(m_costco.id),
            Some(groceries.id),
            "t_split",
        );
        db.set_transaction_splits(
            split_id,
            &[(groceries.id, -20_000, None), (dining.id, -10_000, None)],
        )
        .unwrap();
        // 3) Starbucks: $10 (Discretionary) on 2025-03-05
        insert_test_txn(
            &db,
            amex.id,
            "2025-03-05",
            -1_000,
            Some(m_cafe.id),
            Some(coffee.id),
            "t_coffee1",
        );
        // 4) Starbucks: $90 (Discretionary) on 2025-03-08
        insert_test_txn(
            &db,
            amex.id,
            "2025-03-08",
            -9_000,
            Some(m_cafe.id),
            Some(coffee.id),
            "t_coffee2",
        );
        // Transfer should be ignored
        insert_test_txn(
            &db,
            amex.id,
            "2025-03-09",
            -50_000,
            None,
            Some(transfer_cat.id),
            "t_transfer",
        );

        let start = NaiveDate::from_ymd_opt(2025, 3, 1).unwrap();
        let end = NaiveDate::from_ymd_opt(2025, 3, 10).unwrap();

        // Unfiltered (All): total = $1,400 ($1,200 essential + $200 discretionary), 4 txns
        // Sorted per-txn amounts: [1_000, 9_000, 30_000, 100_000] -> median = (9_000 + 30_000) / 2 = 19_500
        let all =
            compute_detailed_spending_analysis(&db, &SpendingFilter::new(start, end)).unwrap();
        assert_eq!(all.breakdown.total_spend_cents, 140_000);
        assert_eq!(all.essential_cents, 120_000);
        assert_eq!(all.discretionary_cents, 20_000);
        assert!((all.essential_pct - (120_000.0 / 140_000.0 * 100.0)).abs() < 1e-6);
        assert!((all.discretionary_pct - (20_000.0 / 140_000.0 * 100.0)).abs() < 1e-6);
        assert_eq!(all.txn_count, 4);
        assert_eq!(all.daily_avg_cents, 14_000); // 140_000 / 10 days
        assert_eq!(all.avg_txn_cents, 35_000); // 140_000 / 4 txns
        assert_eq!(all.median_txn_cents, 19_500);

        let largest = all.largest_txn.as_ref().expect("largest_txn present");
        assert_eq!(largest.txn_id, rent_id);
        assert_eq!(
            largest.txn_date,
            NaiveDate::from_ymd_opt(2025, 3, 1).unwrap()
        );
        assert_eq!(largest.merchant_name, "Landlord");
        assert_eq!(largest.category_name, "Housing > Rent & Mortgage");
        assert_eq!(largest.account_label, "Amex Cobalt");
        assert_eq!(largest.amount_cents, 100_000);

        // Kind filter: Essential only -> $1,200 across 2 txns ($1,000 rent, $200 groceries split)
        let mut essential_filter = SpendingFilter::new(start, end);
        essential_filter.kind_filter = Some(CategoryKind::Essential);
        let ess = compute_detailed_spending_analysis(&db, &essential_filter).unwrap();
        assert_eq!(ess.breakdown.total_spend_cents, 120_000);
        assert_eq!(ess.essential_cents, 120_000);
        assert_eq!(ess.discretionary_cents, 0);
        assert!((ess.essential_pct - 100.0).abs() < 1e-6);
        assert_eq!(ess.txn_count, 2);
        assert_eq!(ess.median_txn_cents, 60_000);

        // Kind filter: Discretionary only -> $200 across 3 txns ($100 dining split, $90 coffee, $10 coffee) -> odd median = 9_000
        let mut disc_filter = SpendingFilter::new(start, end);
        disc_filter.kind_filter = Some(CategoryKind::Discretionary);
        let disc = compute_detailed_spending_analysis(&db, &disc_filter).unwrap();
        assert_eq!(disc.breakdown.total_spend_cents, 20_000);
        assert_eq!(disc.essential_cents, 0);
        assert_eq!(disc.discretionary_cents, 20_000);
        assert!((disc.discretionary_pct - 100.0).abs() < 1e-6);
        assert_eq!(disc.txn_count, 3);
        assert_eq!(disc.median_txn_cents, 9_000);
        assert_eq!(disc.largest_txn.as_ref().unwrap().txn_id, split_id);
        assert_eq!(
            disc.largest_txn.as_ref().unwrap().category_name,
            "Food > Restaurants"
        );
        assert_eq!(disc.largest_txn.as_ref().unwrap().amount_cents, 10_000);
    }

    #[test]
    fn detailed_analysis_weekday_aggregation() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account(
                "RBC",
                AccountType::CreditCard,
                "4242",
                Some("RBC Visa"),
                "CAD",
            )
            .unwrap();
        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();
        let dining = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();

        // 2025-03-03 is Monday, 2025-03-08 is Saturday, 2025-03-09 is Sunday
        insert_test_txn(
            &db,
            acc.id,
            "2025-03-03",
            -4_000,
            None,
            Some(groceries.id),
            "mon1",
        );
        insert_test_txn(
            &db,
            acc.id,
            "2025-03-10",
            -6_000,
            None,
            Some(groceries.id),
            "mon2",
        );
        insert_test_txn(
            &db,
            acc.id,
            "2025-03-08",
            -12_000,
            None,
            Some(dining.id),
            "sat1",
        );
        insert_test_txn(
            &db,
            acc.id,
            "2025-03-09",
            -3_000,
            None,
            Some(dining.id),
            "sun1",
        );

        let filter = SpendingFilter::new(
            NaiveDate::from_ymd_opt(2025, 3, 1).unwrap(),
            NaiveDate::from_ymd_opt(2025, 3, 15).unwrap(),
        );
        let analysis = compute_detailed_spending_analysis(&db, &filter).unwrap();

        assert_eq!(analysis.weekday_spending.len(), 7);
        let labels: Vec<&str> = analysis
            .weekday_spending
            .iter()
            .map(|w| w.label.as_str())
            .collect();
        assert_eq!(
            labels,
            vec!["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
        );

        // Monday (index 0): 2 txns, $100 total, $50 avg
        assert_eq!(analysis.weekday_spending[0].weekday_index, 0);
        assert_eq!(analysis.weekday_spending[0].total_cents, 10_000);
        assert_eq!(analysis.weekday_spending[0].txn_count, 2);
        assert_eq!(analysis.weekday_spending[0].avg_per_txn_cents, 5_000);

        // Tuesday (index 1): zero
        assert_eq!(analysis.weekday_spending[1].total_cents, 0);
        assert_eq!(analysis.weekday_spending[1].txn_count, 0);
        assert_eq!(analysis.weekday_spending[1].avg_per_txn_cents, 0);

        // Saturday (index 5): 1 txn, $120
        assert_eq!(analysis.weekday_spending[5].total_cents, 12_000);
        assert_eq!(analysis.weekday_spending[5].txn_count, 1);
        assert_eq!(analysis.weekday_spending[5].avg_per_txn_cents, 12_000);

        // Sunday (index 6): 1 txn, $30
        assert_eq!(analysis.weekday_spending[6].total_cents, 3_000);
        assert_eq!(analysis.weekday_spending[6].txn_count, 1);
        assert_eq!(analysis.weekday_spending[6].avg_per_txn_cents, 3_000);
    }

    #[test]
    fn detailed_analysis_account_breakdown_account_filter_and_one_offs() {
        let db = Database::open_in_memory().unwrap();
        let amex = db
            .upsert_account(
                "Amex",
                AccountType::ChargeCard,
                "1004",
                Some("Amex Gold"),
                "CAD",
            )
            .unwrap();
        let rbc = db
            .upsert_account(
                "RBC",
                AccountType::Chequing,
                "9999",
                Some("RBC Chequing"),
                "CAD",
            )
            .unwrap();

        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();
        let travel = db
            .find_category_by_path("Travel > Flights & Hotels")
            .unwrap()
            .unwrap();

        // Previous window (2025-01-01 ..= 2025-01-31):
        // Amex: $100 normal + $200 one-off; RBC: $50 normal
        insert_test_txn(
            &db,
            amex.id,
            "2025-01-10",
            -10_000,
            None,
            Some(groceries.id),
            "p_amex1",
        );
        let prev_one_off = insert_test_txn(
            &db,
            amex.id,
            "2025-01-15",
            -20_000,
            None,
            Some(travel.id),
            "p_amex_oo",
        );
        db.set_transaction_one_off(prev_one_off, true).unwrap();
        insert_test_txn(
            &db,
            rbc.id,
            "2025-01-20",
            -5_000,
            None,
            Some(groceries.id),
            "p_rbc1",
        );

        // Current window (2025-02-01 ..= 2025-03-03 -> 31 days):
        // Amex: $300 normal + $500 one-off; RBC: $200 normal
        insert_test_txn(
            &db,
            amex.id,
            "2025-02-05",
            -30_000,
            None,
            Some(groceries.id),
            "c_amex1",
        );
        let curr_one_off = insert_test_txn(
            &db,
            amex.id,
            "2025-02-10",
            -50_000,
            None,
            Some(travel.id),
            "c_amex_oo",
        );
        db.set_transaction_one_off(curr_one_off, true).unwrap();
        insert_test_txn(
            &db,
            rbc.id,
            "2025-02-15",
            -20_000,
            None,
            Some(groceries.id),
            "c_rbc1",
        );

        let start = NaiveDate::from_ymd_opt(2025, 2, 1).unwrap();
        let end = NaiveDate::from_ymd_opt(2025, 3, 3).unwrap();

        // All accounts, including one-offs: total = $1,000 ($800 Amex, $200 RBC)
        let all =
            compute_detailed_spending_analysis(&db, &SpendingFilter::new(start, end)).unwrap();
        assert_eq!(all.breakdown.total_spend_cents, 100_000);
        assert_eq!(all.breakdown.prev_total_spend_cents, 35_000);
        assert_eq!(all.account_breakdown.len(), 2);
        assert_eq!(all.account_breakdown[0].account_id, amex.id);
        assert_eq!(all.account_breakdown[0].account_name, "Amex Gold");
        assert_eq!(all.account_breakdown[0].spend_cents, 80_000);
        assert_eq!(all.account_breakdown[0].prev_spend_cents, 30_000);
        assert!((all.account_breakdown[0].share_pct - 80.0).abs() < 1e-6);
        assert_eq!(all.account_breakdown[0].txn_count, 2);
        assert_eq!(all.account_breakdown[1].account_id, rbc.id);
        assert_eq!(all.account_breakdown[1].spend_cents, 20_000);
        assert_eq!(all.account_breakdown[1].prev_spend_cents, 5_000);
        assert!((all.account_breakdown[1].share_pct - 20.0).abs() < 1e-6);

        // Exclude one-offs across BOTH current and previous windows: total = $500 ($300 Amex, $200 RBC), prev = $150
        let mut no_oo_filter = SpendingFilter::new(start, end);
        no_oo_filter.exclude_one_offs = true;
        let no_oo = compute_detailed_spending_analysis(&db, &no_oo_filter).unwrap();
        assert_eq!(no_oo.breakdown.total_spend_cents, 50_000);
        assert_eq!(no_oo.breakdown.prev_total_spend_cents, 15_000);
        assert_eq!(no_oo.account_breakdown[0].spend_cents, 30_000);
        assert_eq!(no_oo.account_breakdown[0].prev_spend_cents, 10_000);
        assert_eq!(no_oo.account_breakdown[0].txn_count, 1);

        // Filter to RBC account only
        let mut rbc_filter = SpendingFilter::new(start, end);
        rbc_filter.account_id = Some(rbc.id);
        let rbc_only = compute_detailed_spending_analysis(&db, &rbc_filter).unwrap();
        assert_eq!(rbc_only.breakdown.total_spend_cents, 20_000);
        assert_eq!(rbc_only.breakdown.prev_total_spend_cents, 5_000);
        assert_eq!(rbc_only.account_breakdown.len(), 1);
        assert_eq!(rbc_only.account_breakdown[0].account_id, rbc.id);
        assert!((rbc_only.account_breakdown[0].share_pct - 100.0).abs() < 1e-6);

        // Month bridge filtered by account and exclude_one_offs
        let bridge_all =
            compute_month_bridge_filtered(&db, "2025-01", "2025-02", None, false).unwrap();
        assert_eq!(bridge_all.prev_total_cents, 35_000);
        assert_eq!(bridge_all.curr_total_cents, 100_000);

        let bridge_no_oo =
            compute_month_bridge_filtered(&db, "2025-01", "2025-02", None, true).unwrap();
        assert_eq!(bridge_no_oo.prev_total_cents, 15_000);
        assert_eq!(bridge_no_oo.curr_total_cents, 50_000);

        let bridge_rbc =
            compute_month_bridge_filtered(&db, "2025-01", "2025-02", Some(rbc.id), false).unwrap();
        assert_eq!(bridge_rbc.prev_total_cents, 5_000);
        assert_eq!(bridge_rbc.curr_total_cents, 20_000);
        assert_eq!(bridge_rbc.total_delta_cents, 15_000);
    }

    #[test]
    fn detailed_analysis_monthly_trend_top_6_plus_other_and_cumulative_curves() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", Some("Amex"), "CAD")
            .unwrap();

        // 8 distinct categories so top 6 + "Other" (remaining 2) is exercised
        let c1 = db
            .find_category_by_path("Housing > Rent & Mortgage")
            .unwrap()
            .unwrap(); // Essential
        let c2 = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap(); // Essential
        let c3 = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap(); // Discretionary
        let c4 = db
            .find_category_by_path("Travel > Flights & Hotels")
            .unwrap()
            .unwrap(); // Discretionary
        let c5 = db
            .find_category_by_path("Shopping > Clothing")
            .unwrap()
            .unwrap(); // Discretionary
        let c6 = db
            .find_category_by_path("Housing > Utilities")
            .unwrap()
            .unwrap(); // Essential
        let c7 = db
            .find_category_by_path("Food > Coffee & Cafes")
            .unwrap()
            .unwrap(); // Discretionary
        let c8 = db
            .find_category_by_path("Entertainment > Subscriptions")
            .unwrap()
            .unwrap(); // Discretionary

        // Current 60-day window: 2025-02-01 ..= 2025-04-01 (spans 2025-02, 2025-03, 2025-04)
        // Previous 60-day window: 2024-12-03 ..= 2025-01-31
        insert_test_txn(
            &db,
            acc.id,
            "2024-12-03",
            -10_000,
            None,
            Some(c2.id),
            "prev_day1",
        );
        insert_test_txn(
            &db,
            acc.id,
            "2025-01-31",
            -25_000,
            None,
            Some(c3.id),
            "prev_last",
        );

        // Feb 2025
        insert_test_txn(
            &db,
            acc.id,
            "2025-02-01",
            -100_000,
            None,
            Some(c1.id),
            "m_c1",
        ); // #1: 100k
        insert_test_txn(
            &db,
            acc.id,
            "2025-02-10",
            -50_000,
            None,
            Some(c2.id),
            "m_c2",
        ); // #2: 50k
        insert_test_txn(&db, acc.id, "2025-02-15", -5_000, None, Some(c7.id), "m_c7"); // #7 (Other): 5k
                                                                                       // Mar 2025
        insert_test_txn(
            &db,
            acc.id,
            "2025-03-01",
            -40_000,
            None,
            Some(c3.id),
            "m_c3",
        ); // #3: 40k
        insert_test_txn(
            &db,
            acc.id,
            "2025-03-05",
            -30_000,
            None,
            Some(c4.id),
            "m_c4",
        ); // #4: 30k
        insert_test_txn(
            &db,
            acc.id,
            "2025-03-10",
            -20_000,
            None,
            Some(c5.id),
            "m_c5",
        ); // #5: 20k
        insert_test_txn(
            &db,
            acc.id,
            "2025-03-15",
            -10_000,
            None,
            Some(c6.id),
            "m_c6",
        ); // #6: 10k
        insert_test_txn(&db, acc.id, "2025-03-20", -2_000, None, Some(c8.id), "m_c8"); // #8 (Other): 2k
                                                                                       // Apr 2025 (day 60)
        insert_test_txn(
            &db,
            acc.id,
            "2025-04-01",
            -1_000,
            None,
            Some(c7.id),
            "m_c7b",
        ); // #7 (Other): +1k -> 6k total

        let start = NaiveDate::from_ymd_opt(2025, 2, 1).unwrap();
        let end = NaiveDate::from_ymd_opt(2025, 4, 1).unwrap();
        let analysis =
            compute_detailed_spending_analysis(&db, &SpendingFilter::new(start, end)).unwrap();

        assert_eq!(analysis.top_trend_categories.len(), 6);
        assert_eq!(
            analysis.top_trend_categories,
            vec![
                "Housing > Rent & Mortgage",
                "Food > Groceries",
                "Food > Restaurants",
                "Travel > Flights & Hotels",
                "Shopping > Clothing",
                "Housing > Utilities",
            ]
        );

        // Monthly trend sorted chronologically: 2025-02, 2025-03, 2025-04
        assert_eq!(analysis.monthly_trend.len(), 3);
        assert_eq!(analysis.monthly_trend[0].month, "2025-02");
        assert_eq!(analysis.monthly_trend[0].total_cents, 155_000);
        assert_eq!(analysis.monthly_trend[0].essential_cents, 150_000);
        assert_eq!(analysis.monthly_trend[0].discretionary_cents, 5_000);
        assert_eq!(analysis.monthly_trend[0].txn_count, 3);
        assert_eq!(analysis.monthly_trend[0].category_cents.len(), 7);
        assert_eq!(
            analysis.monthly_trend[0].category_cents[0],
            ("Housing > Rent & Mortgage".to_string(), 100_000)
        );
        assert_eq!(
            analysis.monthly_trend[0].category_cents[6],
            ("Other".to_string(), 5_000)
        );

        assert_eq!(analysis.monthly_trend[1].month, "2025-03");
        assert_eq!(analysis.monthly_trend[1].total_cents, 102_000);
        assert_eq!(analysis.monthly_trend[1].essential_cents, 10_000);
        assert_eq!(analysis.monthly_trend[1].discretionary_cents, 92_000);
        assert_eq!(
            analysis.monthly_trend[1].category_cents[6],
            ("Other".to_string(), 2_000)
        );

        assert_eq!(analysis.monthly_trend[2].month, "2025-04");
        assert_eq!(analysis.monthly_trend[2].total_cents, 1_000);
        assert_eq!(
            analysis.monthly_trend[2].category_cents[6],
            ("Other".to_string(), 1_000)
        );

        // Cumulative series (60 days <= 366 -> exact daily points)
        assert_eq!(analysis.cumulative_current.len(), 60);
        assert_eq!(analysis.cumulative_previous.len(), 60);
        assert_eq!(analysis.cumulative_current[0].day_index, 1);
        assert_eq!(analysis.cumulative_current[0].cumulative_cents, 100_000);
        assert_eq!(analysis.cumulative_current.last().unwrap().day_index, 60);
        assert_eq!(
            analysis.cumulative_current.last().unwrap().cumulative_cents,
            analysis.breakdown.total_spend_cents
        );

        assert_eq!(analysis.cumulative_previous[0].day_index, 1);
        assert_eq!(analysis.cumulative_previous[0].cumulative_cents, 10_000);
        assert_eq!(analysis.cumulative_previous.last().unwrap().day_index, 60);
        assert_eq!(
            analysis
                .cumulative_previous
                .last()
                .unwrap()
                .cumulative_cents,
            35_000
        );

        // Long window (> 366 days, e.g., 5 years = 1826 days) samples weekly buckets cleanly
        let long_start = NaiveDate::from_ymd_opt(2021, 1, 1).unwrap();
        let long_end = NaiveDate::from_ymd_opt(2025, 12, 31).unwrap();
        let long_analysis =
            compute_detailed_spending_analysis(&db, &SpendingFilter::new(long_start, long_end))
                .unwrap();
        assert!(long_analysis.cumulative_current.len() < 300);
        assert_eq!(long_analysis.cumulative_current[0].day_index, 1);
        assert_eq!(
            long_analysis.cumulative_current.last().unwrap().day_index,
            1826
        );
        assert_eq!(
            long_analysis
                .cumulative_current
                .last()
                .unwrap()
                .cumulative_cents,
            long_analysis.breakdown.total_spend_cents
        );
        assert_eq!(
            long_analysis.cumulative_current.len(),
            long_analysis.cumulative_previous.len()
        );
    }

    #[test]
    fn detailed_analysis_empty_window_and_validation() {
        let db = Database::open_in_memory().unwrap();
        let start = NaiveDate::from_ymd_opt(2025, 5, 1).unwrap();
        let end = NaiveDate::from_ymd_opt(2025, 5, 31).unwrap();

        let empty =
            compute_detailed_spending_analysis(&db, &SpendingFilter::new(start, end)).unwrap();
        assert_eq!(empty.breakdown.total_spend_cents, 0);
        assert_eq!(empty.txn_count, 0);
        assert_eq!(empty.daily_avg_cents, 0);
        assert_eq!(empty.avg_txn_cents, 0);
        assert_eq!(empty.median_txn_cents, 0);
        assert!(empty.largest_txn.is_none());
        assert!(empty.monthly_trend.is_empty());
        assert!(empty.account_breakdown.is_empty());
        assert_eq!(empty.weekday_spending.len(), 7);
        assert_eq!(empty.cumulative_current.len(), 31);
        assert_eq!(empty.cumulative_current.last().unwrap().cumulative_cents, 0);

        // Invalid range (end < start) returns validation error
        let err = compute_detailed_spending_analysis(&db, &SpendingFilter::new(end, start));
        assert!(err.is_err());
    }

    #[test]
    fn refunds_offset_category_spend_without_going_negative() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1007", None, "CAD")
            .unwrap();
        let m_store = db.upsert_merchant("Gadget Store", None).unwrap();
        let shopping = db
            .find_category_by_path("Shopping > General Shopping")
            .unwrap()
            .unwrap();
        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();

        insert_test_txn(
            &db,
            acc.id,
            "2025-02-03",
            -40_000,
            Some(m_store.id),
            Some(shopping.id),
            "rf1",
        );
        insert_test_txn(
            &db,
            acc.id,
            "2025-02-10",
            10_000,
            Some(m_store.id),
            Some(shopping.id),
            "rf2",
        );
        insert_test_txn(
            &db,
            acc.id,
            "2025-02-11",
            -6_000,
            None,
            Some(groceries.id),
            "rf3",
        );
        // A March refund of February shopping leaves March shopping at zero rather than negative.
        insert_test_txn(
            &db,
            acc.id,
            "2025-03-02",
            5_000,
            Some(m_store.id),
            Some(shopping.id),
            "rf4",
        );
        insert_test_txn(
            &db,
            acc.id,
            "2025-03-05",
            -2_000,
            None,
            Some(groceries.id),
            "rf5",
        );
        // Uncategorized card credit is not treated as a refund.
        insert_test_txn(&db, acc.id, "2025-02-20", 50_000, None, None, "rf6");

        let feb = SpendingFilter::new(
            NaiveDate::from_ymd_opt(2025, 2, 1).unwrap(),
            NaiveDate::from_ymd_opt(2025, 2, 28).unwrap(),
        );
        let a = compute_detailed_spending_analysis(&db, &feb).unwrap();
        assert_eq!(a.breakdown.total_spend_cents, 36_000);
        assert_eq!(a.breakdown.categories[0].spend_cents, 30_000);
        assert_eq!(a.breakdown.categories[0].txn_count, 1);
        assert_eq!(a.breakdown.merchants[0].spend_cents, 30_000);
        assert_eq!(a.essential_cents + a.discretionary_cents, 36_000);
        assert_eq!(a.txn_count, 2);
        assert_eq!(a.avg_txn_cents, 23_000);
        assert_eq!(a.largest_txn.as_ref().unwrap().amount_cents, 40_000);
        assert_eq!(a.monthly_trend[0].total_cents, 36_000);
        assert_eq!(a.account_breakdown[0].spend_cents, 36_000);

        let mar = SpendingFilter::new(
            NaiveDate::from_ymd_opt(2025, 3, 1).unwrap(),
            NaiveDate::from_ymd_opt(2025, 3, 31).unwrap(),
        );
        let b = compute_detailed_spending_analysis(&db, &mar).unwrap();
        assert_eq!(b.breakdown.total_spend_cents, 2_000);
        assert_eq!(b.cumulative_current.last().unwrap().cumulative_cents, 2_000);
        assert_eq!(b.recent.len(), 1);
        let calendar =
            detailed_with_comparison(&db, &mar, Some((feb.start_date, feb.end_date))).unwrap();
        assert_eq!(calendar.cumulative_previous.len(), 28);
        assert_eq!(
            calendar
                .cumulative_previous
                .last()
                .unwrap()
                .cumulative_cents,
            36_000
        );
        assert_eq!(b.breakdown.categories.len(), 1);
        assert!(b.breakdown.merchants.iter().all(|m| m.spend_cents > 0));

        let bridge = compute_month_bridge(&db, "2025-02", "2025-03").unwrap();
        assert_eq!(bridge.prev_total_cents, 36_000);
        assert_eq!(bridge.curr_total_cents, 2_000);
    }
}
