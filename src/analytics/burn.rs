use super::is_likely_unlinked_transfer;
use crate::db::Database;
use crate::error::Result;
use crate::models::{Category, CategoryKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BurnWindow {
    pub months: usize,
    pub excluded_category_ids: Vec<i64>,
    pub outlier_threshold_cents: i64,
}

impl Default for BurnWindow {
    fn default() -> Self {
        Self {
            months: 12,
            excluded_category_ids: Vec::new(),
            outlier_threshold_cents: 50_000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonthlyBurnPoint {
    pub month: String,
    pub gross_cents: i64,
    pub essential_cents: i64,
    pub trimmed_cents: i64,
    pub rolling_3m_gross_cents: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BurnReport {
    pub window_months: usize,
    pub gross_monthly_cents: i64,
    pub essential_monthly_cents: i64,
    pub trimmed_median_monthly_cents: i64,
    pub trimmed_mean_monthly_cents: i64,
    pub yoy_change_pct: Option<f64>,
    pub monthly_series: Vec<MonthlyBurnPoint>,
}

/// Deterministically compute monthly and window-averaged burn metrics over `v_effective_transactions`.
/// Transfers and savings contributions are always excluded; refunds offset their category's
/// spend for the month (floored at zero), matching `compute_cash_flow`.
pub fn compute_burn(db: &Database, window: &BurnWindow) -> Result<BurnReport> {
    let categories = db.list_categories()?;
    let cat_map: HashMap<i64, Category> = categories.into_iter().map(|c| (c.id, c)).collect();
    let excluded_set: HashSet<i64> = window.excluded_category_ids.iter().copied().collect();

    // Collect all non-transfer active months so months with zero spending (e.g. income-only months)
    // remain represented in the monthly series.
    let mut active_months: BTreeSet<String> = BTreeSet::new();

    let mut gross_by_month: HashMap<String, i64> = HashMap::new();
    let mut essential_by_month: HashMap<String, i64> = HashMap::new();
    let mut trimmed_by_month: HashMap<String, i64> = HashMap::new();
    let mut net_by_month_cat: HashMap<(String, Option<i64>), (CategoryKind, i64, i64)> =
        HashMap::new();

    {
        let mut stmt = db.conn().prepare(
            "SELECT e.month, e.category_id, e.amount_cents, e.is_one_off,
                    CASE WHEN e.category_id IS NULL THEN t.raw_description END
             FROM v_effective_transactions e
             INNER JOIN transactions t ON t.id = e.transaction_id
             LEFT JOIN categories c ON c.id = e.category_id
             WHERE e.transfer_group_id IS NULL
               AND COALESCE(c.kind, 'discretionary') != 'transfer'",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)? != 0,
                r.get::<_, Option<String>>(4)?,
            ))
        })?;

        for row in rows {
            let (month, category_id, amount_cents, is_one_off, uncategorized_description) = row?;
            if uncategorized_description
                .as_deref()
                .is_some_and(is_likely_unlinked_transfer)
            {
                continue;
            }
            active_months.insert(month.clone());
            if category_id.is_none() && amount_cents >= 0 {
                continue;
            }
            let (kind, is_excluded) = match category_id.and_then(|id| cat_map.get(&id)) {
                Some(cat) => {
                    let excluded = excluded_set.contains(&cat.id)
                        || cat
                            .parent_id
                            .map(|pid| excluded_set.contains(&pid))
                            .unwrap_or(false);
                    (cat.kind, excluded)
                }
                None => {
                    let excluded = category_id
                        .map(|id| excluded_set.contains(&id))
                        .unwrap_or(false);
                    (CategoryKind::Discretionary, excluded)
                }
            };

            // Only essential and discretionary outflows are spending, matching cash flow and
            // spending analytics (income reversals, savings and transfers are not burn).
            if !matches!(kind, CategoryKind::Essential | CategoryKind::Discretionary) || is_excluded
            {
                continue;
            }

            // Refunds (inflows) offset their category's spend within the month.
            let outflow = -amount_cents;
            let is_outlier = window.outlier_threshold_cents > 0
                && amount_cents.abs() >= window.outlier_threshold_cents;
            let entry = net_by_month_cat
                .entry((month, category_id))
                .or_insert((kind, 0, 0));
            entry.1 += outflow;
            if !is_one_off && !is_outlier {
                entry.2 += outflow;
            }
        }
    }

    for ((month, _), (kind, gross, trimmed)) in net_by_month_cat {
        let gross = gross.max(0);
        if kind == CategoryKind::Essential {
            *essential_by_month.entry(month.clone()).or_insert(0) += gross;
        }
        *gross_by_month.entry(month.clone()).or_insert(0) += gross;
        *trimmed_by_month.entry(month).or_insert(0) += trimmed.max(0);
    }

    let mut full_series: Vec<MonthlyBurnPoint> = Vec::with_capacity(active_months.len());
    for month in &active_months {
        let gross = *gross_by_month.get(month).unwrap_or(&0);
        let essential = *essential_by_month.get(month).unwrap_or(&0);
        let trimmed = *trimmed_by_month.get(month).unwrap_or(&0);

        // Include current month plus up to 2 preceding months in the 3-month rolling average.
        let prev_count = full_series.len().min(2);
        let prev_sum: i64 = full_series[full_series.len() - prev_count..]
            .iter()
            .map(|p| p.gross_cents)
            .sum();
        let rolling_3m = ((prev_sum + gross) as f64 / (prev_count + 1) as f64).round() as i64;

        full_series.push(MonthlyBurnPoint {
            month: month.clone(),
            gross_cents: gross,
            essential_cents: essential,
            trimmed_cents: trimmed,
            rolling_3m_gross_cents: rolling_3m,
        });
    }

    let effective_window = if window.months == 0 {
        full_series.len()
    } else {
        window.months.min(full_series.len())
    };
    let window_slice = &full_series[full_series.len() - effective_window..];

    let gross_vals: Vec<i64> = window_slice.iter().map(|p| p.gross_cents).collect();
    let essential_vals: Vec<i64> = window_slice.iter().map(|p| p.essential_cents).collect();
    let trimmed_vals: Vec<i64> = window_slice.iter().map(|p| p.trimmed_cents).collect();

    let gross_monthly_cents = mean_i64(&gross_vals);
    let essential_monthly_cents = mean_i64(&essential_vals);
    let trimmed_median_monthly_cents = median_i64(&gross_vals);
    let trimmed_mean_monthly_cents = mean_i64(&trimmed_vals);

    let yoy_change_pct = compute_yoy_change(&full_series, effective_window);

    Ok(BurnReport {
        window_months: effective_window,
        gross_monthly_cents,
        essential_monthly_cents,
        trimmed_median_monthly_cents,
        trimmed_mean_monthly_cents,
        yoy_change_pct,
        monthly_series: window_slice.to_vec(),
    })
}

fn compute_yoy_change(full_series: &[MonthlyBurnPoint], effective_window: usize) -> Option<f64> {
    let n = full_series.len();
    if n < 13 || effective_window == 0 {
        return None;
    }

    let by_month: HashMap<&str, &MonthlyBurnPoint> =
        full_series.iter().map(|p| (p.month.as_str(), p)).collect();

    if n >= 12 + effective_window {
        let curr_slice = &full_series[n - effective_window..];
        let mut curr_sum = 0i64;
        let mut prior_sum = 0i64;
        let mut all_matched = true;
        for pt in curr_slice {
            if let Some(prev_key) = shift_year_month(&pt.month, -12) {
                if let Some(prev_pt) = by_month.get(prev_key.as_str()) {
                    curr_sum += pt.gross_cents;
                    prior_sum += prev_pt.gross_cents;
                    continue;
                }
            }
            all_matched = false;
            break;
        }
        if all_matched {
            if prior_sum > 0 {
                return Some(((curr_sum - prior_sum) as f64 / prior_sum as f64) * 100.0);
            }
            return None;
        }
    }

    let latest = &full_series[n - 1];
    let prior_key = shift_year_month(&latest.month, -12)?;
    let prior = by_month.get(prior_key.as_str())?;
    if prior.gross_cents > 0 {
        Some(((latest.gross_cents - prior.gross_cents) as f64 / prior.gross_cents as f64) * 100.0)
    } else {
        None
    }
}

pub(crate) fn shift_year_month(ym: &str, delta_months: i32) -> Option<String> {
    let mut parts = ym.split('-');
    let year: i32 = parts.next()?.parse().ok()?;
    let month: i32 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) {
        return None;
    }
    let total = year * 12 + (month - 1) + delta_months;
    let new_year = total.div_euclid(12);
    let new_month = total.rem_euclid(12) + 1;
    Some(format!("{:04}-{:02}", new_year, new_month))
}

pub(crate) fn mean_i64(values: &[i64]) -> i64 {
    if values.is_empty() {
        return 0;
    }
    let sum: i128 = values.iter().map(|&v| v as i128).sum();
    (sum as f64 / values.len() as f64).round() as i64
}

pub(crate) fn median_i64(values: &[i64]) -> i64 {
    if values.is_empty() {
        return 0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        ((sorted[mid - 1] as i128 + sorted[mid] as i128) as f64 / 2.0).round() as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewTransaction;
    use crate::models::{AccountType, CategorySource};
    use chrono::NaiveDate;

    #[allow(clippy::too_many_arguments)]
    fn insert_txn(
        db: &Database,
        account_id: i64,
        date: &str,
        amount_cents: i64,
        category_id: Option<i64>,
        transfer_group_id: Option<&str>,
        is_one_off: bool,
        fp: &str,
    ) -> i64 {
        let id = db
            .insert_transaction_dedup(&NewTransaction {
                account_id,
                statement_id: None,
                txn_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
                post_date: None,
                amount_cents,
                raw_description: fp.to_string(),
                clean_description: fp.to_string(),
                merchant_id: None,
                category_id,
                category_source: CategorySource::User,
                confidence: 1.0,
                transfer_group_id: transfer_group_id.map(|s| s.to_string()),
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
            .unwrap();
        if is_one_off {
            db.set_transaction_one_off(id, true).unwrap();
        }
        id
    }

    #[test]
    fn burn_excludes_single_sided_uncategorized_payments() {
        let db = Database::open_in_memory().unwrap();
        let bank = db
            .upsert_account("Bank", AccountType::Chequing, "1000", None, "CAD")
            .unwrap();
        let card = db
            .upsert_account("Card", AccountType::ChargeCard, "2000", None, "CAD")
            .unwrap();
        insert_txn(
            &db,
            bank.id,
            "2025-01-02",
            -50_000,
            None,
            None,
            false,
            "MB-CREDIT CARD/LOC PAY",
        );
        insert_txn(
            &db,
            bank.id,
            "2025-01-03",
            -30_000,
            None,
            None,
            false,
            "AMEX BILL PAYMENT",
        );
        insert_txn(
            &db,
            card.id,
            "2025-02-04",
            90_000,
            None,
            None,
            false,
            "PAYMENT - THANK YOU",
        );
        let empty = compute_burn(&db, &BurnWindow::default()).unwrap();
        assert!(empty.monthly_series.is_empty());
        assert_eq!(empty.gross_monthly_cents, 0);

        insert_txn(
            &db,
            card.id,
            "2025-01-05",
            -2_500,
            None,
            None,
            false,
            "Bookshop",
        );
        let report = compute_burn(&db, &BurnWindow::default()).unwrap();
        assert_eq!(report.monthly_series.len(), 1);
        assert_eq!(report.gross_monthly_cents, 2_500);
    }

    #[test]
    fn burn_excludes_transfers_savings_outliers_and_honors_splits() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("RBC", AccountType::Chequing, "1234", None, "CAD")
            .unwrap();

        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();
        let restaurants = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();
        let shopping = db
            .find_category_by_path("Shopping > General Shopping")
            .unwrap()
            .unwrap();
        let transfer = db
            .find_category_by_path("Transfers > Account Transfer")
            .unwrap()
            .unwrap();
        let savings = db
            .find_category_by_path("Savings > Investments & Contributions")
            .unwrap()
            .unwrap();

        // Month 1: $1,000 groceries across 3 trips (<$500 each) + $200 dining + $500 transfer (ignored) + $300 savings (ignored)
        insert_txn(
            &db,
            acc.id,
            "2025-01-03",
            -35_000,
            Some(groceries.id),
            None,
            false,
            "m1-g1",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-01-06",
            -35_000,
            Some(groceries.id),
            None,
            false,
            "m1-g2",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-01-09",
            -30_000,
            Some(groceries.id),
            None,
            false,
            "m1-g3",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-01-10",
            -20_000,
            Some(restaurants.id),
            None,
            false,
            "m1-r",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-01-12",
            -50_000,
            Some(transfer.id),
            Some("tg-1"),
            false,
            "m1-t",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-01-15",
            -30_000,
            Some(savings.id),
            None,
            false,
            "m1-s",
        );

        // Month 2: $900 groceries across 3 trips (<$500 each) + $800 one-off shopping (above $500 outlier threshold)
        insert_txn(
            &db,
            acc.id,
            "2025-02-04",
            -30_000,
            Some(groceries.id),
            None,
            false,
            "m2-g1",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-02-11",
            -30_000,
            Some(groceries.id),
            None,
            false,
            "m2-g2",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-02-17",
            -30_000,
            Some(groceries.id),
            None,
            false,
            "m2-g3",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-02-18",
            -80_000,
            Some(shopping.id),
            None,
            true,
            "m2-o",
        );

        // Month 3: Split transaction -$400 total => -$250 groceries + -$150 restaurants
        let split_id = insert_txn(
            &db,
            acc.id,
            "2025-03-08",
            -40_000,
            Some(shopping.id),
            None,
            false,
            "m3-split",
        );
        db.set_transaction_splits(
            split_id,
            &[
                (groceries.id, -25_000, None),
                (restaurants.id, -15_000, None),
            ],
        )
        .unwrap();

        let report = compute_burn(
            &db,
            &BurnWindow {
                months: 3,
                excluded_category_ids: vec![],
                outlier_threshold_cents: 50_000,
            },
        )
        .unwrap();

        assert_eq!(report.window_months, 3);
        assert_eq!(report.monthly_series.len(), 3);

        // Month 1: gross=1200, essential=1000, trimmed=1200
        assert_eq!(report.monthly_series[0].gross_cents, 120_000);
        assert_eq!(report.monthly_series[0].essential_cents, 100_000);
        assert_eq!(report.monthly_series[0].trimmed_cents, 120_000);

        // Month 2: gross=1700, essential=900, trimmed=900 (outlier excluded)
        assert_eq!(report.monthly_series[1].gross_cents, 170_000);
        assert_eq!(report.monthly_series[1].essential_cents, 90_000);
        assert_eq!(report.monthly_series[1].trimmed_cents, 90_000);

        // Month 3: gross=400, essential=250, trimmed=400, rolling_3m = (1200+1700+400)/3 = 1100
        assert_eq!(report.monthly_series[2].gross_cents, 40_000);
        assert_eq!(report.monthly_series[2].essential_cents, 25_000);
        assert_eq!(report.monthly_series[2].rolling_3m_gross_cents, 110_000);

        // Gross mean = 1100, median gross = 1200, trimmed mean = (1200+900+400)/3 = 833.33 => 83333
        assert_eq!(report.gross_monthly_cents, 110_000);
        assert_eq!(report.trimmed_median_monthly_cents, 120_000);
        assert_eq!(report.trimmed_mean_monthly_cents, 83_333);
        assert!(report.yoy_change_pct.is_none());

        // Excluding Restaurants removes $200 from m1 and $150 split portion from m3
        let excluded_report = compute_burn(
            &db,
            &BurnWindow {
                months: 3,
                excluded_category_ids: vec![restaurants.id],
                outlier_threshold_cents: 50_000,
            },
        )
        .unwrap();
        assert_eq!(excluded_report.monthly_series[0].gross_cents, 100_000);
        assert_eq!(excluded_report.monthly_series[2].gross_cents, 25_000);
    }

    #[test]
    fn burn_ignores_outflows_in_income_categories() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("RBC", AccountType::Chequing, "9012", None, "CAD")
            .unwrap();
        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();
        let payroll = db
            .find_category_by_path("Income > Payroll & Salary")
            .unwrap()
            .unwrap();

        insert_txn(
            &db,
            acc.id,
            "2025-01-05",
            -10_000,
            Some(groceries.id),
            None,
            false,
            "inc-g",
        );
        // Payroll correction (money out in an income category) is not spending.
        insert_txn(
            &db,
            acc.id,
            "2025-01-06",
            -20_000,
            Some(payroll.id),
            None,
            false,
            "inc-p",
        );

        let report = compute_burn(&db, &BurnWindow::default()).unwrap();
        assert_eq!(report.monthly_series.len(), 1);
        assert_eq!(report.monthly_series[0].gross_cents, 10_000);
        assert_eq!(report.gross_monthly_cents, 10_000);
    }

    #[test]
    fn burn_nets_refunds_per_category_month() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1006", None, "CAD")
            .unwrap();
        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();
        let shopping = db
            .find_category_by_path("Shopping > General Shopping")
            .unwrap()
            .unwrap();

        insert_txn(
            &db,
            acc.id,
            "2025-01-05",
            -30_000,
            Some(shopping.id),
            None,
            false,
            "rf-s1",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-01-08",
            10_000,
            Some(shopping.id),
            None,
            false,
            "rf-s2",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-01-09",
            -5_000,
            Some(groceries.id),
            None,
            false,
            "rf-g1",
        );
        insert_txn(
            &db,
            acc.id,
            "2025-02-03",
            -4_000,
            Some(groceries.id),
            None,
            false,
            "rf-g2",
        );
        // Refund of a January purchase landing in February cannot push February below zero.
        insert_txn(
            &db,
            acc.id,
            "2025-02-04",
            6_000,
            Some(shopping.id),
            None,
            false,
            "rf-s3",
        );
        // Uncategorized card credit is not a refund of anything.
        insert_txn(
            &db,
            acc.id,
            "2025-02-05",
            50_000,
            None,
            None,
            false,
            "rf-pay",
        );

        let report = compute_burn(&db, &BurnWindow::default()).unwrap();
        assert_eq!(report.monthly_series.len(), 2);
        assert_eq!(report.monthly_series[0].gross_cents, 25_000);
        assert_eq!(report.monthly_series[0].essential_cents, 5_000);
        assert_eq!(report.monthly_series[0].trimmed_cents, 25_000);
        assert_eq!(report.monthly_series[1].gross_cents, 4_000);

        let cf = crate::analytics::cashflow::compute_cash_flow(&db, 0).unwrap();
        assert_eq!(cf.monthly[0].spending_cents, 25_000);
        assert_eq!(cf.monthly[1].spending_cents, 4_000);
        assert_eq!(cf.monthly[1].income_cents, 0);
    }

    #[test]
    fn burn_computes_yoy_over_13_months() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("RBC", AccountType::Chequing, "5678", None, "CAD")
            .unwrap();
        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();

        // 13 months: 2024-01 ($1,000) through 2025-01 ($1,250 => +25% YoY)
        for idx in 0..13 {
            let ym = shift_year_month("2024-01", idx).unwrap();
            let date = format!("{}-15", ym);
            let amt = if idx == 12 { -125_000 } else { -100_000 };
            insert_txn(
                &db,
                acc.id,
                &date,
                amt,
                Some(groceries.id),
                None,
                false,
                &format!("yoy-{}", idx),
            );
        }

        let report = compute_burn(&db, &BurnWindow::default()).unwrap();
        let yoy = report.yoy_change_pct.expect("Expected YoY percentage");
        assert!((yoy - 25.0).abs() < 0.01);
    }
}
