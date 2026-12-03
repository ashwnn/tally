use crate::analytics::burn::median_i64;
use crate::db::Database;
use crate::error::Result;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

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
    pub last_seen: NaiveDate,
}

struct TxnSample {
    date: NaiveDate,
    abs_amount_cents: i64,
    category_id: Option<i64>,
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
                t.category_id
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
        ))
    })?;

    for row in rows {
        let (merchant_id, merchant_name, date_s, abs_amount_cents, category_id) = row?;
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
        });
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
        let category_name = last
            .category_id
            .and_then(|cid| cat_labels.get(&cid).cloned())
            .unwrap_or_else(|| "Uncategorized".to_string());

        out.push(RecurringCharge {
            merchant_id,
            merchant_name,
            category_name,
            avg_amount_cents,
            interval_days: avg_interval,
            cadence_label: spec.label.to_string(),
            occurrences: samples.len(),
            estimated_annual_cents,
            last_seen: last.date,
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
    }
}
