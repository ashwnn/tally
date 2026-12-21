use crate::analytics::burn::median_i64;
use crate::db::Database;
use crate::error::Result;
use crate::models::format_cents;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnomalyKind {
    MerchantSpike,
    LargeNewMerchant,
    PossibleDuplicate,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnomalyItem {
    pub kind: AnomalyKind,
    pub transaction_id: i64,
    pub txn_date: NaiveDate,
    pub merchant_name: String,
    pub amount_cents: i64,
    pub explanation: String,
}

struct TxnRow {
    id: i64,
    account_id: i64,
    txn_date: NaiveDate,
    amount_cents: i64,
    merchant_id: Option<i64>,
    merchant_name: String,
    clean_description: String,
    raw_description: String,
    reference: Option<String>,
}

/// Detect merchant spikes, large one-time/new merchants, and possible duplicate transactions.
/// Transfers are excluded.
pub fn detect_anomalies(db: &Database, large_new_merchant_cents: i64) -> Result<Vec<AnomalyItem>> {
    let mut stmt = db.conn().prepare(
        "SELECT t.id,
                t.account_id,
                t.txn_date,
                t.amount_cents,
                t.merchant_id,
                COALESCE(m.canonical_name, NULLIF(trim(t.clean_description), ''), t.raw_description) AS merchant_name,
                t.clean_description,
                t.raw_description,
                t.reference
         FROM transactions t
         LEFT JOIN merchants m ON m.id = t.merchant_id
         LEFT JOIN categories c ON c.id = t.category_id
         WHERE t.transfer_group_id IS NULL
           AND COALESCE(c.kind, 'discretionary') != 'transfer'
         ORDER BY t.txn_date ASC, t.id ASC",
    )?;

    let mut txns = Vec::new();
    let rows = stmt.query_map([], |r| {
        let ds: String = r.get(2)?;
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            ds,
            r.get::<_, i64>(3)?,
            r.get::<_, Option<i64>>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, Option<String>>(8)?,
        ))
    })?;

    for row in rows {
        let (
            id,
            account_id,
            date_s,
            amount_cents,
            merchant_id,
            merchant_name,
            clean_description,
            raw_description,
            reference,
        ) = row?;
        let Ok(txn_date) = NaiveDate::parse_from_str(&date_s, "%Y-%m-%d") else {
            continue;
        };
        txns.push(TxnRow {
            id,
            account_id,
            txn_date,
            amount_cents,
            merchant_id,
            merchant_name,
            clean_description,
            raw_description,
            reference,
        });
    }

    let mut anomalies = Vec::new();

    // 1. MerchantSpike & 2. LargeNewMerchant (evaluated over outflow transactions)
    let mut by_merchant_id: HashMap<i64, Vec<&TxnRow>> = HashMap::new();
    let mut by_unlinked_name: HashMap<String, Vec<&TxnRow>> = HashMap::new();

    for t in &txns {
        if t.amount_cents >= 0 {
            continue;
        }
        if let Some(mid) = t.merchant_id {
            by_merchant_id.entry(mid).or_default().push(t);
        } else {
            by_unlinked_name
                .entry(normalize_desc(&t.clean_description, &t.raw_description))
                .or_default()
                .push(t);
        }
    }

    for group in by_merchant_id.values() {
        if group.len() >= 3 {
            let abs_amounts: Vec<i64> = group.iter().map(|t| t.amount_cents.abs()).collect();
            let med = median_i64(&abs_amounts);
            for t in group {
                let abs_amt = t.amount_cents.abs();
                if (abs_amt as f64) > (med as f64) * 2.5 && (abs_amt - med) >= 2_500 {
                    let ratio = if med > 0 {
                        abs_amt as f64 / med as f64
                    } else {
                        0.0
                    };
                    anomalies.push(AnomalyItem {
                        kind: AnomalyKind::MerchantSpike,
                        transaction_id: t.id,
                        txn_date: t.txn_date,
                        merchant_name: t.merchant_name.clone(),
                        amount_cents: t.amount_cents,
                        explanation: format!(
                            "{} charge of {} is {:.1}x the usual median of {}",
                            t.merchant_name,
                            format_cents(abs_amt),
                            ratio,
                            format_cents(med)
                        ),
                    });
                }
            }
        } else if group.len() == 1 {
            let t = group[0];
            if t.amount_cents.abs() >= large_new_merchant_cents {
                anomalies.push(AnomalyItem {
                    kind: AnomalyKind::LargeNewMerchant,
                    transaction_id: t.id,
                    txn_date: t.txn_date,
                    merchant_name: t.merchant_name.clone(),
                    amount_cents: t.amount_cents,
                    explanation: format!(
                        "First/single purchase at {} for {} (>= {})",
                        t.merchant_name,
                        format_cents(t.amount_cents.abs()),
                        format_cents(large_new_merchant_cents)
                    ),
                });
            }
        }
    }

    for group in by_unlinked_name.values() {
        if group.len() == 1 {
            let t = group[0];
            if t.amount_cents.abs() >= large_new_merchant_cents {
                anomalies.push(AnomalyItem {
                    kind: AnomalyKind::LargeNewMerchant,
                    transaction_id: t.id,
                    txn_date: t.txn_date,
                    merchant_name: t.merchant_name.clone(),
                    amount_cents: t.amount_cents,
                    explanation: format!(
                        "First/single purchase at {} for {} (>= {})",
                        t.merchant_name,
                        format_cents(t.amount_cents.abs()),
                        format_cents(large_new_merchant_cents)
                    ),
                });
            }
        }
    }

    // 3. PossibleDuplicate: same account, same date, same amount, same normalized description,
    // and at least one lacks a distinct reference.
    let mut dup_buckets: HashMap<(i64, NaiveDate, i64, String), Vec<&TxnRow>> = HashMap::new();
    for t in &txns {
        let norm = normalize_desc(&t.clean_description, &t.raw_description);
        dup_buckets
            .entry((t.account_id, t.txn_date, t.amount_cents, norm))
            .or_default()
            .push(t);
    }

    for bucket in dup_buckets.values() {
        if bucket.len() < 2 {
            continue;
        }
        for i in 1..bucket.len() {
            let curr = bucket[i];
            let has_non_distinct_pair = bucket[..i]
                .iter()
                .any(|prev| !has_distinct_references(&prev.reference, &curr.reference));
            if has_non_distinct_pair {
                anomalies.push(AnomalyItem {
                    kind: AnomalyKind::PossibleDuplicate,
                    transaction_id: curr.id,
                    txn_date: curr.txn_date,
                    merchant_name: curr.merchant_name.clone(),
                    amount_cents: curr.amount_cents,
                    explanation: format!(
                        "Possible duplicate {} charge of {} on {} (missing distinct reference)",
                        curr.merchant_name,
                        format_cents(curr.amount_cents.abs()),
                        curr.txn_date
                    ),
                });
            }
        }
    }

    anomalies.sort_by(|a, b| {
        b.txn_date
            .cmp(&a.txn_date)
            .then_with(|| b.transaction_id.cmp(&a.transaction_id))
    });

    Ok(anomalies)
}

fn normalize_desc(clean: &str, raw: &str) -> String {
    let base = if clean.trim().is_empty() { raw } else { clean };
    base.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn has_distinct_references(a: &Option<String>, b: &Option<String>) -> bool {
    match (a, b) {
        (Some(ra), Some(rb)) => {
            let ta = ra.trim();
            let tb = rb.trim();
            !ta.is_empty() && !tb.is_empty() && ta != tb
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewTransaction;
    use crate::models::{AccountType, CategorySource};

    #[test]
    fn detects_all_three_anomaly_kinds() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        let shopping = db
            .find_category_by_path("Shopping > General Shopping")
            .unwrap()
            .unwrap();

        let m_cafe = db.upsert_merchant("Local Cafe", None).unwrap();
        let m_bike = db.upsert_merchant("Pro Bike Shop", None).unwrap();

        let add = |date: &str,
                   amt: i64,
                   mid: Option<i64>,
                   desc: &str,
                   ref_s: Option<&str>,
                   fp: &str|
         -> i64 {
            db.insert_transaction_dedup(&NewTransaction {
                account_id: acc.id,
                statement_id: None,
                txn_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
                post_date: None,
                amount_cents: amt,
                raw_description: desc.to_string(),
                clean_description: desc.to_string(),
                merchant_id: mid,
                category_id: Some(shopping.id),
                category_source: CategorySource::User,
                confidence: 1.0,
                transfer_group_id: None,
                fingerprint: fp.to_string(),
                reference: ref_s.map(|s| s.to_string()),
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

        // 1. Merchant spike at Local Cafe: median $10, spike $45 (> 2.5x and diff >= $25)
        add(
            "2025-01-01",
            -1_000,
            Some(m_cafe.id),
            "Local Cafe",
            Some("R1"),
            "c1",
        );
        add(
            "2025-01-05",
            -1_000,
            Some(m_cafe.id),
            "Local Cafe",
            Some("R2"),
            "c2",
        );
        add(
            "2025-01-10",
            -1_000,
            Some(m_cafe.id),
            "Local Cafe",
            Some("R3"),
            "c3",
        );
        let spike_id = add(
            "2025-01-15",
            -4_500,
            Some(m_cafe.id),
            "Local Cafe",
            Some("R4"),
            "c4",
        );

        // 2. Large new merchant ($350 >= $200)
        let new_id = add(
            "2025-01-20",
            -35_000,
            Some(m_bike.id),
            "Pro Bike Shop",
            Some("R5"),
            "b1",
        );

        // 3. Duplicate without distinct ref vs non-duplicate with distinct refs
        add(
            "2025-01-25",
            -2_500,
            Some(m_cafe.id),
            "Local Cafe",
            None,
            "d1",
        );
        let dup_id = add(
            "2025-01-25",
            -2_500,
            Some(m_cafe.id),
            "Local Cafe",
            None,
            "d2",
        );

        // Distinct references on same day/amount should NOT be flagged
        add(
            "2025-01-26",
            -1_200,
            Some(m_cafe.id),
            "Local Cafe",
            Some("REF-A"),
            "ok1",
        );
        add(
            "2025-01-26",
            -1_200,
            Some(m_cafe.id),
            "Local Cafe",
            Some("REF-B"),
            "ok2",
        );

        let items = detect_anomalies(&db, 20_000).unwrap();
        assert!(items
            .iter()
            .any(|i| i.kind == AnomalyKind::MerchantSpike && i.transaction_id == spike_id));
        assert!(items
            .iter()
            .any(|i| i.kind == AnomalyKind::LargeNewMerchant && i.transaction_id == new_id));
        assert!(items
            .iter()
            .any(|i| i.kind == AnomalyKind::PossibleDuplicate && i.transaction_id == dup_id));
        assert!(!items
            .iter()
            .any(|i| i.kind == AnomalyKind::PossibleDuplicate
                && i.txn_date == NaiveDate::from_ymd_opt(2025, 1, 26).unwrap()));
    }
}
