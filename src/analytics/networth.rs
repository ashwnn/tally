use crate::analytics::burn::shift_year_month;
use crate::db::Database;
use crate::error::Result;
use crate::models::{Account, AccountType, BalanceSnapshot, ManualAsset};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetWorthPoint {
    pub month: String,
    pub assets_cents: i64,
    pub liabilities_cents: i64,
    pub net_worth_cents: i64,
    pub contributions_cents: i64,
    pub market_change_cents: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetWorthSummary {
    pub current_net_worth_cents: i64,
    pub current_assets_cents: i64,
    pub current_liabilities_cents: i64,
    pub liquid_assets_cents: i64,
    pub series: Vec<NetWorthPoint>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum EntityKey {
    Account(i64),
    Manual(i64),
}

/// Compute the latest known liquid assets balance (Chequing + Savings accounts),
/// using `balance_snapshots` first and falling back to cumulative transactions if no snapshot exists.
pub fn compute_liquid_assets_cents(db: &Database) -> Result<i64> {
    let accounts = db.list_accounts()?;
    let snapshots = db.list_balance_snapshots()?;

    let mut latest_snap_by_acc: HashMap<i64, i64> = HashMap::new();
    for s in &snapshots {
        if let Some(aid) = s.account_id {
            latest_snap_by_acc.insert(aid, s.balance_cents);
        }
    }

    let mut total = 0i64;
    for acc in accounts {
        if !matches!(acc.account_type, AccountType::Chequing | AccountType::Savings) {
            continue;
        }
        if let Some(&bal) = latest_snap_by_acc.get(&acc.id) {
            total += bal;
        } else {
            let fallback: i64 = db.conn().query_row(
                "SELECT COALESCE(SUM(amount_cents), 0) FROM transactions WHERE account_id = ?1",
                [acc.id],
                |r| r.get(0),
            )?;
            total += fallback;
        }
    }

    Ok(total)
}

/// Compute monthly net worth history combining account and manual asset snapshots (forward-filled)
/// plus cumulative-transaction fallback for accounts without any snapshots yet.
pub fn compute_net_worth(db: &Database) -> Result<NetWorthSummary> {
    let accounts = db.list_accounts()?;
    let manual_assets = db.list_manual_assets()?;
    let snapshots = db.list_balance_snapshots()?;

    let acc_map: HashMap<i64, Account> = accounts.into_iter().map(|a| (a.id, a)).collect();
    let manual_map: HashMap<i64, ManualAsset> =
        manual_assets.into_iter().map(|m| (m.id, m)).collect();

    let mut accounts_with_snapshots: HashSet<i64> = HashSet::new();
    let mut snaps_by_month: HashMap<String, Vec<&BalanceSnapshot>> = HashMap::new();
    let mut all_months: BTreeSet<String> = BTreeSet::new();

    for snap in &snapshots {
        if let Some(aid) = snap.account_id {
            accounts_with_snapshots.insert(aid);
        }
        let ym = snap.date.format("%Y-%m").to_string();
        all_months.insert(ym.clone());
        snaps_by_month.entry(ym).or_default().push(snap);
    }

    // Fallback monthly deltas for accounts that have transactions but zero snapshots.
    let mut fallback_deltas: HashMap<String, Vec<(i64, i64)>> = HashMap::new();
    {
        let mut stmt = db.conn().prepare(
            "SELECT account_id, substr(txn_date, 1, 7) AS month, COALESCE(SUM(amount_cents), 0)
             FROM transactions
             GROUP BY account_id, month
             ORDER BY month ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (aid, ym, net_delta) = row?;
            if !accounts_with_snapshots.contains(&aid) && acc_map.contains_key(&aid) {
                all_months.insert(ym.clone());
                fallback_deltas.entry(ym).or_default().push((aid, net_delta));
            }
        }
    }

    let liquid_assets_cents = compute_liquid_assets_cents(db)?;

    if all_months.is_empty() {
        return Ok(NetWorthSummary {
            current_net_worth_cents: 0,
            current_assets_cents: 0,
            current_liabilities_cents: 0,
            liquid_assets_cents,
            series: Vec::new(),
        });
    }

    let min_month = all_months.iter().next().unwrap().clone();
    let max_month = all_months.iter().next_back().unwrap().clone();
    let timeline = expand_month_range(&min_month, &max_month);

    let mut latest_snap_balance: HashMap<EntityKey, i64> = HashMap::new();
    let mut fallback_running: HashMap<i64, i64> = HashMap::new();
    let mut series = Vec::with_capacity(timeline.len());

    for ym in timeline {
        let mut contributions_cents = 0i64;
        let mut market_change_cents = 0i64;

        if let Some(month_snaps) = snaps_by_month.get(&ym) {
            for snap in month_snaps {
                if let Some(aid) = snap.account_id {
                    latest_snap_balance.insert(EntityKey::Account(aid), snap.balance_cents);
                } else if let Some(mid) = snap.manual_asset_id {
                    latest_snap_balance.insert(EntityKey::Manual(mid), snap.balance_cents);
                }
                contributions_cents += snap.contribution_cents.unwrap_or(0);
                market_change_cents += snap.market_change_cents.unwrap_or(0);
            }
        }

        if let Some(deltas) = fallback_deltas.get(&ym) {
            for &(aid, delta) in deltas {
                *fallback_running.entry(aid).or_insert(0) += delta;
            }
        }

        let mut assets_cents = 0i64;
        let mut liabilities_cents = 0i64;

        for (key, &bal) in &latest_snap_balance {
            match key {
                EntityKey::Account(aid) => {
                    if let Some(acc) = acc_map.get(aid) {
                        if acc.is_asset {
                            assets_cents += bal;
                        } else {
                            liabilities_cents += bal.abs();
                        }
                    }
                }
                EntityKey::Manual(mid) => {
                    if let Some(asset) = manual_map.get(mid) {
                        if asset.is_liability {
                            liabilities_cents += bal.abs();
                        } else {
                            assets_cents += bal;
                        }
                    }
                }
            }
        }

        for (&aid, &cum_bal) in &fallback_running {
            if let Some(acc) = acc_map.get(&aid) {
                if acc.is_asset {
                    assets_cents += cum_bal;
                } else {
                    liabilities_cents += -cum_bal;
                }
            }
        }

        let net_worth_cents = assets_cents - liabilities_cents;
        series.push(NetWorthPoint {
            month: ym,
            assets_cents,
            liabilities_cents,
            net_worth_cents,
            contributions_cents,
            market_change_cents,
        });
    }

    let last = series.last().unwrap();
    Ok(NetWorthSummary {
        current_net_worth_cents: last.net_worth_cents,
        current_assets_cents: last.assets_cents,
        current_liabilities_cents: last.liabilities_cents,
        liquid_assets_cents,
        series,
    })
}

fn expand_month_range(min_month: &str, max_month: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut curr = min_month.to_string();
    for _ in 0..2400 {
        out.push(curr.clone());
        if curr.as_str() >= max_month {
            break;
        }
        match shift_year_month(&curr, 1) {
            Some(next) => curr = next,
            None => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewTransaction;
    use crate::models::{AssetKind, CategorySource};
    use chrono::NaiveDate;

    #[test]
    fn net_worth_forward_fills_snapshots_and_falls_back_to_transactions() {
        let db = Database::open_in_memory().unwrap();
        let chq = db
            .upsert_account("RBC", AccountType::Chequing, "1234", None, "CAD")
            .unwrap();
        let card = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();

        let tfsa = db
            .upsert_manual_asset("Questrade TFSA", AssetKind::Investment, false, "CAD", None)
            .unwrap();
        let loan = db
            .upsert_manual_asset("Car Loan", AssetKind::Loan, true, "CAD", None)
            .unwrap();

        // Chequing has NO snapshots: falls back to cumulative transactions (+$2,000 in Jan, -$500 in Mar)
        db.insert_transaction_dedup(&NewTransaction {
            account_id: chq.id,
            statement_id: None,
            txn_date: NaiveDate::from_ymd_opt(2025, 1, 10).unwrap(),
            post_date: None,
            amount_cents: 200_000,
            raw_description: "Payroll".into(),
            clean_description: "Payroll".into(),
            merchant_id: None,
            category_id: None,
            category_source: CategorySource::Uncategorized,
            confidence: 0.0,
            transfer_group_id: None,
            fingerprint: "nw-1".into(),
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
        db.insert_transaction_dedup(&NewTransaction {
            account_id: chq.id,
            statement_id: None,
            txn_date: NaiveDate::from_ymd_opt(2025, 3, 5).unwrap(),
            post_date: None,
            amount_cents: -50_000,
            raw_description: "Rent".into(),
            clean_description: "Rent".into(),
            merchant_id: None,
            category_id: None,
            category_source: CategorySource::Uncategorized,
            confidence: 0.0,
            transfer_group_id: None,
            fingerprint: "nw-2".into(),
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

        // Card has snapshot in Jan ($400)
        db.record_balance_snapshot(
            Some(card.id),
            None,
            NaiveDate::from_ymd_opt(2025, 1, 31).unwrap(),
            40_000,
            "statement",
            None,
            None,
        )
        .unwrap();

        // TFSA snapshots in Jan ($10,000, +$500 contrib) and Mar ($11,200, +$500 contrib, +$700 market)
        db.record_balance_snapshot(
            None,
            Some(tfsa),
            NaiveDate::from_ymd_opt(2025, 1, 31).unwrap(),
            1_000_000,
            "manual",
            Some(50_000),
            Some(0),
        )
        .unwrap();
        db.record_balance_snapshot(
            None,
            Some(tfsa),
            NaiveDate::from_ymd_opt(2025, 3, 31).unwrap(),
            1_120_000,
            "manual",
            Some(50_000),
            Some(70_000),
        )
        .unwrap();

        // Loan snapshot in Feb ($3,000)
        db.record_balance_snapshot(
            None,
            Some(loan),
            NaiveDate::from_ymd_opt(2025, 2, 28).unwrap(),
            300_000,
            "manual",
            None,
            None,
        )
        .unwrap();

        let summary = compute_net_worth(&db).unwrap();
        assert_eq!(summary.series.len(), 3);

        // Jan: assets = 2000 (chq) + 10000 (tfsa) = 12000; liab = 400 (card); nw = 11600
        assert_eq!(summary.series[0].month, "2025-01");
        assert_eq!(summary.series[0].assets_cents, 1_200_000);
        assert_eq!(summary.series[0].liabilities_cents, 40_000);
        assert_eq!(summary.series[0].net_worth_cents, 1_160_000);
        assert_eq!(summary.series[0].contributions_cents, 50_000);

        // Feb: chq & tfsa & card forward-filled; loan added -> assets = 12000, liab = 3400, nw = 8600
        assert_eq!(summary.series[1].month, "2025-02");
        assert_eq!(summary.series[1].assets_cents, 1_200_000);
        assert_eq!(summary.series[1].liabilities_cents, 340_000);
        assert_eq!(summary.series[1].net_worth_cents, 860_000);

        // Mar: chq=1500, tfsa=11200 -> assets=12700, liab=3400, nw=9300
        assert_eq!(summary.series[2].month, "2025-03");
        assert_eq!(summary.current_assets_cents, 1_270_000);
        assert_eq!(summary.current_liabilities_cents, 340_000);
        assert_eq!(summary.current_net_worth_cents, 930_000);
        assert_eq!(summary.liquid_assets_cents, 150_000);
        assert_eq!(summary.series[2].market_change_cents, 70_000);
    }
}
