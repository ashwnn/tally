use crate::analytics::burn::shift_year_month;
use crate::db::Database;
use crate::error::Result;
use crate::models::{Account, AccountType, BalanceSnapshot, ManualAsset};
use chrono::{Duration, NaiveDate};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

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
/// using the latest snapshot plus posted activity, or cumulative transactions without a snapshot.
pub fn compute_liquid_assets_cents(db: &Database) -> Result<i64> {
    let accounts = db.list_accounts()?;
    let snapshots = db.list_balance_snapshots()?;

    let mut latest_snap_by_acc = HashMap::new();
    for s in &snapshots {
        if let Some(aid) = s.account_id {
            latest_snap_by_acc.insert(aid, s);
        }
    }

    let mut total = 0i64;
    for acc in accounts {
        if !matches!(
            acc.account_type,
            AccountType::Chequing | AccountType::Savings
        ) {
            continue;
        }
        let snapshot = latest_snap_by_acc.get(&acc.id);
        let after = snapshot.map(|s| s.date.format("%Y-%m-%d").to_string());
        let activity: i64 = db.conn().query_row(
            "SELECT COALESCE(SUM(amount_cents), 0) FROM transactions
             WHERE account_id = ?1 AND (?2 IS NULL OR COALESCE(post_date, txn_date) > ?2)",
            rusqlite::params![acc.id, after],
            |r| r.get(0),
        )?;
        total += snapshot.map_or(0, |s| s.balance_cents) + activity;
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

    let mut snaps_by_month: HashMap<String, Vec<&BalanceSnapshot>> = HashMap::new();
    let mut all_months: BTreeSet<String> = BTreeSet::new();

    for snap in &snapshots {
        let ym = snap.date.format("%Y-%m").to_string();
        all_months.insert(ym.clone());
        snaps_by_month.entry(ym).or_default().push(snap);
    }

    // First snapshot per account: months before it are back-filled from that balance minus later activity.
    let mut first_snap: HashMap<i64, (NaiveDate, i64)> = HashMap::new();
    for snap in &snapshots {
        if let Some(aid) = snap.account_id {
            first_snap
                .entry(aid)
                .or_insert((snap.date, snap.balance_cents));
        }
    }
    let mut pre_snap_txns: HashMap<i64, Vec<(NaiveDate, i64)>> = HashMap::new();

    let mut monthly_movements: HashMap<String, Vec<(i64, NaiveDate, i64)>> = HashMap::new();
    {
        let mut stmt = db.conn().prepare(
            "SELECT account_id, COALESCE(post_date, txn_date) AS effective_date, SUM(amount_cents)
             FROM transactions
             GROUP BY account_id, effective_date",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (aid, date_s, net_delta) = row?;
            if !acc_map.contains_key(&aid) {
                continue;
            }
            let Ok(date) = NaiveDate::parse_from_str(&date_s, "%Y-%m-%d") else {
                continue;
            };
            let ym = date.format("%Y-%m").to_string();
            all_months.insert(ym.clone());
            if first_snap
                .get(&aid)
                .is_some_and(|&(snap_date, _)| date <= snap_date)
            {
                pre_snap_txns
                    .entry(aid)
                    .or_default()
                    .push((date, net_delta));
            } else {
                monthly_movements
                    .entry(ym)
                    .or_default()
                    .push((aid, date, net_delta));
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
    let mut latest_snap_date: HashMap<i64, NaiveDate> = HashMap::new();
    let mut fallback_running: HashMap<i64, i64> = HashMap::new();
    let mut series = Vec::with_capacity(timeline.len());

    for ym in timeline {
        let mut contributions_cents = 0i64;
        let mut market_change_cents = 0i64;

        if let Some(month_snaps) = snaps_by_month.get(&ym) {
            for snap in month_snaps {
                if let Some(aid) = snap.account_id {
                    latest_snap_balance.insert(EntityKey::Account(aid), snap.balance_cents);
                    latest_snap_date.insert(aid, snap.date);
                } else if let Some(mid) = snap.manual_asset_id {
                    latest_snap_balance.insert(EntityKey::Manual(mid), snap.balance_cents);
                }
                contributions_cents += snap.contribution_cents.unwrap_or(0);
                market_change_cents += snap.market_change_cents.unwrap_or(0);
            }
        }

        if let Some(movements) = monthly_movements.get(&ym) {
            for &(aid, date, delta) in movements {
                if let Some(snap_date) = latest_snap_date.get(&aid) {
                    if date > *snap_date {
                        let balance = latest_snap_balance
                            .get_mut(&EntityKey::Account(aid))
                            .unwrap();
                        *balance += if acc_map[&aid].is_asset {
                            delta
                        } else {
                            -delta
                        };
                    }
                } else {
                    *fallback_running.entry(aid).or_insert(0) += delta;
                }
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
                            liabilities_cents += bal;
                        }
                    }
                }
                EntityKey::Manual(mid) => {
                    if let Some(asset) = manual_map.get(mid) {
                        if asset.is_liability {
                            liabilities_cents += bal;
                        } else {
                            assets_cents += bal;
                        }
                    }
                }
            }
        }

        if let Some(m_end) = month_end(&ym) {
            for (&aid, txns) in &pre_snap_txns {
                if latest_snap_balance.contains_key(&EntityKey::Account(aid))
                    || !txns.iter().any(|&(d, _)| d <= m_end)
                {
                    continue;
                }
                let (Some(acc), Some(&(_, snap_bal))) = (acc_map.get(&aid), first_snap.get(&aid))
                else {
                    continue;
                };
                let later: i64 = txns
                    .iter()
                    .filter(|&&(d, _)| d > m_end)
                    .map(|&(_, a)| a)
                    .sum();
                if acc.is_asset {
                    assets_cents += snap_bal - later;
                } else {
                    liabilities_cents += snap_bal + later;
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

fn month_end(ym: &str) -> Option<NaiveDate> {
    let next = shift_year_month(ym, 1)?;
    let first = NaiveDate::parse_from_str(&format!("{}-01", next), "%Y-%m-%d").ok()?;
    Some(first - Duration::days(1))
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

    #[test]
    fn snapshots_roll_forward_by_posting_date_until_replaced() {
        let db = Database::open_in_memory().unwrap();
        let bank = db
            .upsert_account("Bank", AccountType::Chequing, "1000", None, "CAD")
            .unwrap();
        let card = db
            .upsert_account("Card", AccountType::CreditCard, "2000", None, "CAD")
            .unwrap();
        let snap = |id, month, value| {
            db.record_balance_snapshot(
                Some(id),
                None,
                NaiveDate::from_ymd_opt(2025, month, 15).unwrap(),
                value,
                "statement",
                None,
                None,
            )
            .unwrap()
        };
        snap(bank.id, 1, 10_000);
        snap(card.id, 1, 2_000);
        snap(bank.id, 2, 20_000);
        let add = |id, date, posted, amount, fingerprint| {
            db.conn()
                .execute(
                    "INSERT INTO transactions (account_id, txn_date, post_date, amount_cents,
                                       raw_description, clean_description, fingerprint)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?5)",
                    rusqlite::params![id, date, posted, amount, fingerprint],
                )
                .unwrap()
        };
        add(
            bank.id,
            "2025-01-15",
            None::<&str>,
            700,
            "included in January snapshot",
        );
        add(
            bank.id,
            "2025-01-14",
            Some("2025-01-16"),
            -500,
            "posted after January snapshot",
        );
        add(card.id, "2025-01-16", None, 500, "card payment");
        add(
            bank.id,
            "2025-02-14",
            None,
            900,
            "included in February snapshot",
        );
        add(
            bank.id,
            "2025-02-14",
            Some("2025-02-16"),
            -200,
            "posted after February snapshot",
        );
        add(card.id, "2025-03-01", None, -100, "card purchase");

        let summary = compute_net_worth(&db).unwrap();
        assert_eq!(summary.series.len(), 3);
        assert_eq!(summary.series[0].assets_cents, 9_500);
        assert_eq!(summary.series[0].liabilities_cents, 1_500);
        assert_eq!(summary.series[1].assets_cents, 19_800);
        assert_eq!(summary.current_liabilities_cents, 1_600);
        assert_eq!(summary.current_net_worth_cents, 18_200);
        assert_eq!(summary.liquid_assets_cents, 19_800);
    }

    #[test]
    fn net_worth_backfills_months_before_first_statement_snapshot() {
        let db = Database::open_in_memory().unwrap();
        let chq = db
            .upsert_account("RBC", AccountType::Chequing, "4321", None, "CAD")
            .unwrap();
        let card = db
            .upsert_account("RBC", AccountType::CreditCard, "9876", None, "CAD")
            .unwrap();
        let add = |account_id: i64, date: &str, amt: i64, fp: &str| {
            db.insert_transaction_dedup(&NewTransaction {
                account_id,
                statement_id: None,
                txn_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
                post_date: None,
                amount_cents: amt,
                raw_description: fp.into(),
                clean_description: fp.into(),
                merchant_id: None,
                category_id: None,
                category_source: CategorySource::Uncategorized,
                confidence: 0.0,
                transfer_group_id: None,
                fingerprint: fp.into(),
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
        // Statements span mid-January to mid-February; closing balances land in February.
        add(chq.id, "2025-01-20", 50_000, "bf1");
        add(chq.id, "2025-02-05", -20_000, "bf2");
        add(card.id, "2025-01-25", -10_000, "bf3");
        add(card.id, "2025-02-03", -5_000, "bf4");
        let feb = |d| NaiveDate::from_ymd_opt(2025, 2, d).unwrap();
        db.record_balance_snapshot(
            Some(chq.id),
            None,
            feb(14),
            100_000,
            "statement",
            None,
            None,
        )
        .unwrap();
        db.record_balance_snapshot(
            Some(card.id),
            None,
            feb(10),
            30_000,
            "statement",
            None,
            None,
        )
        .unwrap();

        let summary = compute_net_worth(&db).unwrap();
        assert_eq!(summary.series.len(), 2);
        assert_eq!(summary.series[0].month, "2025-01");
        assert_eq!(summary.series[0].assets_cents, 120_000);
        assert_eq!(summary.series[0].liabilities_cents, 25_000);
        assert_eq!(summary.series[1].assets_cents, 100_000);
        assert_eq!(summary.series[1].liabilities_cents, 30_000);
    }
}
