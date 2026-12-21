use crate::analytics::burn::median_i64;
use crate::db::Database;
use crate::error::Result;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// What kind of recurring charge a detected cadence represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecurringClass {
    /// Every charge within max(5%, $1) of the median — a true subscription price.
    FixedSubscription,
    /// Amounts vary but the category looks like a utility/bill (hydro, phone, rent...).
    VariableBill,
    /// Regular cadence at a merchant that is really ordinary spending (groceries, takeout).
    RegularSpending,
}

/// Category-path keywords (matched case-insensitively) that mark a detected
/// recurring charge as a household bill rather than discretionary spending.
const BILL_CATEGORY_KEYWORDS: &[&str] = &[
    "utilit",
    "phone",
    "internet",
    "insurance",
    "rent",
    "mortgage",
    "hydro",
    "electric",
    "gas & heating",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecurringCharge {
    pub merchant_id: i64,
    pub merchant_name: String,
    pub category_name: String,
    pub avg_amount_cents: i64,
    pub interval_days: f64,
    pub cadence_label: String,
    pub occurrences: usize,
    pub estimated_annual_cents: i64,
    pub first_seen: NaiveDate,
    pub last_seen: NaiveDate,
    /// `last_seen + round(interval_days)`.
    pub next_expected: NaiveDate,
    /// Absolute amount of the most recent charge.
    pub latest_amount_cents: i64,
    /// Median of the charges before the most recent one, when those amounts are
    /// stable (all within max(1%, 50c) of their median); `None` otherwise.
    pub previous_amount_cents: Option<i64>,
    pub classification: RecurringClass,
}

struct TxnSample {
    date: NaiveDate,
    abs_amount_cents: i64,
    category_id: Option<i64>,
    account_id: i64,
}

struct CadenceSpec {
    label: &'static str,
    min_days: f64,
    max_days: f64,
    min_occurrences: usize,
    annual_multiplier: i64,
}

const CADENCES: &[CadenceSpec] = &[
    CadenceSpec {
        label: "Weekly",
        min_days: 6.0,
        max_days: 8.0,
        min_occurrences: 3,
        annual_multiplier: 52,
    },
    CadenceSpec {
        label: "Biweekly",
        min_days: 12.0,
        max_days: 16.0,
        min_occurrences: 2,
        annual_multiplier: 26,
    },
    CadenceSpec {
        label: "Monthly",
        min_days: 26.0,
        max_days: 34.0,
        min_occurrences: 2,
        annual_multiplier: 12,
    },
    CadenceSpec {
        label: "Quarterly",
        min_days: 85.0,
        max_days: 98.0,
        min_occurrences: 2,
        annual_multiplier: 4,
    },
    CadenceSpec {
        label: "Annual",
        min_days: 355.0,
        max_days: 375.0,
        min_occurrences: 2,
        annual_multiplier: 1,
    },
];

/// Detect recurring charges across non-transfer outflow transactions grouped by merchant.
pub fn detect_recurring(db: &Database) -> Result<Vec<RecurringCharge>> {
    let cat_labels = db.category_display_map()?;

    let mut stmt = db.conn().prepare(
        "SELECT t.merchant_id,
                m.canonical_name,
                t.txn_date,
                -t.amount_cents AS abs_amount_cents,
                t.category_id,
                t.account_id
         FROM transactions t
         INNER JOIN merchants m ON m.id = t.merchant_id
         LEFT JOIN categories c ON c.id = t.category_id
         WHERE t.merchant_id IS NOT NULL
           AND t.transfer_group_id IS NULL
           AND COALESCE(c.kind, 'discretionary') NOT IN ('transfer', 'savings')
           AND t.amount_cents < 0
         ORDER BY t.merchant_id ASC, t.txn_date ASC, t.id ASC",
    )?;

    let mut grouped: HashMap<i64, (String, Vec<TxnSample>)> = HashMap::new();
    let rows = stmt.query_map([], |r| {
        let ds: String = r.get(2)?;
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            ds,
            r.get::<_, i64>(3)?,
            r.get::<_, Option<i64>>(4)?,
            r.get::<_, i64>(5)?,
        ))
    })?;

    for row in rows {
        let (merchant_id, merchant_name, date_s, abs_amount_cents, category_id, account_id) = row?;
        let Ok(date) = NaiveDate::parse_from_str(&date_s, "%Y-%m-%d") else {
            continue;
        };
        let entry = grouped
            .entry(merchant_id)
            .or_insert_with(|| (merchant_name, Vec::new()));
        entry.1.push(TxnSample {
            date,
            abs_amount_cents,
            category_id,
            account_id,
        });
    }

    // Latest ledger date per account, used to drop charges that stopped (cancelled subscriptions).
    let mut latest_by_account: HashMap<i64, NaiveDate> = HashMap::new();
    {
        let mut stmt = db
            .conn()
            .prepare("SELECT account_id, MAX(txn_date) FROM transactions GROUP BY account_id")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (account_id, date_s) = row?;
            if let Ok(date) = NaiveDate::parse_from_str(&date_s, "%Y-%m-%d") {
                latest_by_account.insert(account_id, date);
            }
        }
    }

    let mut out = Vec::new();
    for (merchant_id, (merchant_name, samples)) in grouped {
        if samples.len() < 2 {
            continue;
        }

        let amounts: Vec<i64> = samples.iter().map(|s| s.abs_amount_cents).collect();
        let med_amt = median_i64(&amounts);
        let pct_tol = ((med_amt as f64) * 0.15).round() as i64;
        let max_diff = pct_tol.max(300); // ±15% or ±$3.00
        if !amounts.iter().all(|&a| (a - med_amt).abs() <= max_diff) {
            continue;
        }

        let gaps: Vec<f64> = samples
            .windows(2)
            .map(|w| (w[1].date - w[0].date).num_days() as f64)
            .collect();
        if gaps.is_empty() {
            continue;
        }

        let avg_interval = gaps.iter().sum::<f64>() / gaps.len() as f64;
        let matched_cadence = CADENCES.iter().find(|spec| {
            if samples.len() < spec.min_occurrences {
                return false;
            }
            if !(spec.min_days..=spec.max_days).contains(&avg_interval) {
                return false;
            }
            let in_bucket = gaps
                .iter()
                .filter(|&&g| (spec.min_days..=spec.max_days).contains(&g))
                .count();
            if gaps.len() <= 2 {
                in_bucket == gaps.len()
            } else {
                in_bucket * 4 >= gaps.len() * 3
            }
        });

        let Some(spec) = matched_cadence else {
            continue;
        };

        let avg_amount_cents =
            (amounts.iter().sum::<i64>() as f64 / amounts.len() as f64).round() as i64;
        let estimated_annual_cents = avg_amount_cents * spec.annual_multiplier;
        let last = samples.last().unwrap();
        // The account kept receiving statements for two full cycles without another charge.
        let lapsed = latest_by_account
            .get(&last.account_id)
            .is_some_and(|&latest| (latest - last.date).num_days() as f64 > spec.max_days * 2.0);
        if lapsed {
            continue;
        }
        let category_name = last
            .category_id
            .and_then(|cid| cat_labels.get(&cid).cloned())
            .unwrap_or_else(|| "Uncategorized".to_string());

        // Fixed price = all charges within max(5%, $1) of the median, or a stable
        // prior price point (all but the latest charge) that just moved — the
        // latter is still a subscription, it just changed price.
        let stable_price_point = |vals: &[i64]| -> bool {
            let med = median_i64(vals);
            let tol = ((med as f64) * 0.05).round().max(100.0) as i64;
            vals.iter().all(|&a| (a - med).abs() <= tol)
        };
        let priors_stable = samples.len() >= 3 && stable_price_point(&amounts[..amounts.len() - 1]);
        let classification = if stable_price_point(&amounts) || priors_stable {
            RecurringClass::FixedSubscription
        } else {
            let lower = category_name.to_lowercase();
            if BILL_CATEGORY_KEYWORDS.iter().any(|k| lower.contains(k)) {
                RecurringClass::VariableBill
            } else {
                RecurringClass::RegularSpending
            }
        };

        let first_seen = samples.first().unwrap().date;
        // Only report a "previous" amount when the earlier charges were stable —
        // a varying grocery/ride-share bill is not a subscription price point.
        let prior_amounts: Vec<i64> = samples[..samples.len() - 1]
            .iter()
            .map(|s| s.abs_amount_cents)
            .collect();
        let previous_amount_cents = if prior_amounts.is_empty() {
            None
        } else {
            let prior_med = median_i64(&prior_amounts);
            let stable_tol = ((prior_med as f64) * 0.01).round().max(50.0) as i64;
            if prior_amounts
                .iter()
                .all(|&a| (a - prior_med).abs() <= stable_tol)
            {
                Some(prior_med)
            } else {
                None
            }
        };
        out.push(RecurringCharge {
            merchant_id,
            merchant_name,
            category_name,
            avg_amount_cents,
            interval_days: avg_interval,
            cadence_label: spec.label.to_string(),
            occurrences: samples.len(),
            estimated_annual_cents,
            first_seen,
            last_seen: last.date,
            next_expected: last.date + chrono::Duration::days(avg_interval.round() as i64),
            latest_amount_cents: last.abs_amount_cents,
            previous_amount_cents,
            classification,
        });
    }

    out.sort_by(|a, b| {
        b.estimated_annual_cents
            .cmp(&a.estimated_annual_cents)
            .then_with(|| a.merchant_name.cmp(&b.merchant_name))
    });

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewTransaction;
    use crate::models::{AccountType, CategorySource};

    #[test]
    fn detects_monthly_and_weekly_recurring_and_rejects_irregular() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        let subs = db
            .find_category_by_path("Entertainment > Subscriptions")
            .unwrap()
            .unwrap();
        let dining = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();

        let m_netflix = db.upsert_merchant("Netflix", None).unwrap();
        let m_cafe = db.upsert_merchant("Weekly Meal Prep", None).unwrap();
        let m_random = db.upsert_merchant("Random Store", None).unwrap();

        let add = |date: &str, amt: i64, mid: i64, cid: i64, fp: &str| {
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
            .unwrap();
        };

        // Monthly Netflix ($16.99 -> $17.99 price bump within $3)
        add("2025-01-15", -1_699, m_netflix.id, subs.id, "nf1");
        add("2025-02-15", -1_699, m_netflix.id, subs.id, "nf2");
        add("2025-03-15", -1_799, m_netflix.id, subs.id, "nf3");

        // Weekly (needs >= 3 occurrences)
        add("2025-03-01", -5_000, m_cafe.id, dining.id, "wk1");
        add("2025-03-08", -5_000, m_cafe.id, dining.id, "wk2");
        add("2025-03-15", -5_000, m_cafe.id, dining.id, "wk3");

        // Irregular amounts/intervals should NOT be flagged
        add("2025-01-01", -2_000, m_random.id, dining.id, "rnd1");
        add("2025-01-02", -9_500, m_random.id, dining.id, "rnd2");
        add("2025-03-03", -2_500, m_random.id, dining.id, "rnd3");

        let charges = detect_recurring(&db).unwrap();
        assert_eq!(charges.len(), 2);
        assert_eq!(charges[0].merchant_name, "Weekly Meal Prep");
        assert_eq!(charges[0].cadence_label, "Weekly");
        assert_eq!(charges[0].estimated_annual_cents, 260_000);

        assert_eq!(charges[1].merchant_name, "Netflix");
        assert_eq!(charges[1].cadence_label, "Monthly");
        assert_eq!(charges[1].occurrences, 3);
        assert_eq!(
            charges[1].first_seen,
            NaiveDate::from_ymd_opt(2025, 1, 15).unwrap()
        );
        assert_eq!(
            charges[1].last_seen,
            NaiveDate::from_ymd_opt(2025, 3, 15).unwrap()
        );
        // last_seen + round(avg_interval of 29.5 days) = ~Apr 14
        let next = charges[1].next_expected;
        assert!(
            (NaiveDate::from_ymd_opt(2025, 4, 13).unwrap()
                ..=NaiveDate::from_ymd_opt(2025, 4, 15).unwrap())
                .contains(&next),
            "unexpected next_expected {next}"
        );
        assert_eq!(charges[1].latest_amount_cents, 1_799);
        assert_eq!(charges[1].previous_amount_cents, Some(1_699));

        // The card keeps being used but Netflix and the meal prep stop: both are cancelled.
        add("2025-06-20", -2_000, m_random.id, dining.id, "rnd4");
        assert!(detect_recurring(&db).unwrap().is_empty());
    }

    #[test]
    fn classifies_fixed_subscription_variable_bill_and_regular_spending() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        let subs = db
            .find_category_by_path("Entertainment > Subscriptions")
            .unwrap()
            .unwrap();
        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();
        let utilities = db
            .find_category_by_path("Housing > Utilities")
            .unwrap()
            .unwrap();

        let m_sub = db.upsert_merchant("Streamly", None).unwrap();
        let m_grocer = db.upsert_merchant("Budget Grocer", None).unwrap();
        let m_hydro = db.upsert_merchant("City Power", None).unwrap();

        let add = |date: &str, amt: i64, mid: i64, cid: i64, fp: &str| {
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
            .unwrap();
        };

        // Fixed $15.99 every month.
        for (i, m) in ["2025-06", "2025-07", "2025-08", "2025-09"]
            .iter()
            .enumerate()
        {
            add(
                &format!("{m}-10"),
                -1_599,
                m_sub.id,
                subs.id,
                &format!("sub-{i}"),
            );
        }
        // Grocery run varies by more than 5% (within the detection band).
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
                &format!("{m}-12"),
                -*amt,
                m_grocer.id,
                groceries.id,
                &format!("gr-{i}"),
            );
        }
        // Utility bill varies seasonally by more than 5%.
        for (i, (m, amt)) in [
            ("2025-06", 7_000),
            ("2025-07", 7_800),
            ("2025-08", 7_500),
            ("2025-09", 7_200),
        ]
        .iter()
        .enumerate()
        {
            add(
                &format!("{m}-14"),
                -*amt,
                m_hydro.id,
                utilities.id,
                &format!("hy-{i}"),
            );
        }

        let charges = detect_recurring(&db).unwrap();
        let class_of = |name: &str| {
            charges
                .iter()
                .find(|c| c.merchant_name == name)
                .map(|c| c.classification)
        };
        assert_eq!(
            class_of("Streamly"),
            Some(RecurringClass::FixedSubscription)
        );
        assert_eq!(
            class_of("Budget Grocer"),
            Some(RecurringClass::RegularSpending)
        );
        assert_eq!(class_of("City Power"), Some(RecurringClass::VariableBill));
    }
}
