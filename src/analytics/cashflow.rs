use super::is_likely_unlinked_transfer;
use crate::analytics::burn::shift_year_month;
use crate::analytics::networth::compute_liquid_assets_cents;
use crate::db::Database;
use crate::error::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonthlyCashFlow {
    pub month: String,
    pub income_cents: i64,
    pub spending_cents: i64,
    pub essential_cents: i64,
    pub saved_cents: i64,
    pub savings_rate_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CashFlowSummary {
    pub monthly: Vec<MonthlyCashFlow>,
    pub trailing_12m_income_cents: i64,
    pub trailing_12m_spending_cents: i64,
    pub trailing_12m_saved_cents: i64,
    pub trailing_12m_avg_monthly_savings_cents: i64,
    pub trailing_12m_savings_rate_pct: Option<f64>,
    pub liquid_assets_cents: i64,
    pub runway_months: Option<f64>,
}

/// Compute monthly and trailing 12-month cash flow over `v_effective_transactions` (transfers excluded,
/// splits honored), along with liquid assets and emergency runway in months.
/// Inflows in essential/discretionary categories are refunds that offset that category's spending
/// (floored at zero per category-month) instead of counting as income. Uncategorized inflows on
/// liability accounts (card payments/credits) are not income.
pub fn compute_cash_flow(
    db: &Database,
    essential_monthly_burn_cents: i64,
) -> Result<CashFlowSummary> {
    let mut stmt = db.conn().prepare(
        "SELECT e.month,
                    COALESCE(c.kind, 'discretionary') AS kind,
                    e.category_id,
                    CASE WHEN e.category_id IS NULL THEN t.raw_description END AS uncategorized_description,
                    SUM(CASE
                        WHEN c.kind = 'income' THEN e.amount_cents
                        WHEN c.id IS NULL AND e.amount_cents > 0 AND a.is_asset = 1 THEN e.amount_cents
                        ELSE 0 END) AS income,
                    SUM(CASE
                        WHEN c.kind IN ('essential', 'discretionary') THEN -e.amount_cents
                        WHEN c.id IS NULL AND e.amount_cents < 0 THEN -e.amount_cents
                        ELSE 0 END) AS spend
             FROM v_effective_transactions e
             INNER JOIN accounts a ON a.id = e.account_id
             INNER JOIN transactions t ON t.id = e.transaction_id
             LEFT JOIN categories c ON c.id = e.category_id
             WHERE e.transfer_group_id IS NULL
               AND COALESCE(c.kind, 'discretionary') != 'transfer'
             GROUP BY e.month, e.category_id, uncategorized_description",
    )?;

    let mut categories = HashMap::new();
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        if row
            .get::<_, Option<String>>(3)?
            .as_deref()
            .is_some_and(is_likely_unlinked_transfer)
        {
            continue;
        }
        let month: String = row.get(0)?;
        let kind: String = row.get(1)?;
        let category_id: Option<i64> = row.get(2)?;
        let (income, spend) = categories
            .entry((month, category_id, kind))
            .or_insert((0i64, 0i64));
        *income += row.get::<_, i64>(4)?;
        *spend += row.get::<_, i64>(5)?;
    }
    let mut months = BTreeMap::new();
    for ((month, _, kind), (income, spend)) in categories {
        let (income_cents, spending_cents, essential_cents) =
            months.entry(month).or_insert((0, 0, 0));
        *income_cents += income.max(0);
        *spending_cents += spend.max(0);
        if kind == "essential" {
            *essential_cents += spend.max(0);
        }
    }
    let monthly: Vec<_> = months
        .into_iter()
        .map(|(month, (income_cents, spending_cents, essential_cents))| {
            let saved_cents = income_cents - spending_cents;
            let savings_rate_pct = if income_cents > 0 {
                Some((saved_cents as f64 / income_cents as f64) * 100.0)
            } else {
                None
            };
            MonthlyCashFlow {
                month,
                income_cents,
                spending_cents,
                essential_cents,
                saved_cents,
                savings_rate_pct,
            }
        })
        .collect();

    let (first_month, last_month): (Option<String>, Option<String>) = db.conn().query_row(
        "SELECT substr(MIN(txn_date), 1, 7), substr(MAX(txn_date), 1, 7) FROM transactions",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let (tail_start, covered_months) = match (first_month, last_month) {
        (Some(first), Some(last)) => {
            let mut covered = 1;
            let mut start = last;
            for _ in 1..12 {
                let Some(previous) = shift_year_month(&start, -1).filter(|p| p >= &first) else {
                    break;
                };
                start = previous;
                covered += 1;
            }
            (start, covered)
        }
        _ => (String::new(), 0),
    };
    let tail = &monthly[monthly.partition_point(|row| row.month < tail_start)..];

    let trailing_12m_income_cents: i64 = tail.iter().map(|m| m.income_cents).sum();
    let trailing_12m_spending_cents: i64 = tail.iter().map(|m| m.spending_cents).sum();
    let trailing_12m_saved_cents = trailing_12m_income_cents - trailing_12m_spending_cents;
    let trailing_12m_avg_monthly_savings_cents = if covered_months == 0 {
        0
    } else {
        (trailing_12m_saved_cents as f64 / f64::from(covered_months)).round() as i64
    };
    let trailing_12m_savings_rate_pct = if trailing_12m_income_cents > 0 {
        Some((trailing_12m_saved_cents as f64 / trailing_12m_income_cents as f64) * 100.0)
    } else {
        None
    };

    let liquid_assets_cents = compute_liquid_assets_cents(db)?;
    let runway_months = if essential_monthly_burn_cents > 0 {
        Some((liquid_assets_cents.max(0) as f64) / (essential_monthly_burn_cents as f64))
    } else {
        None
    };

    Ok(CashFlowSummary {
        monthly,
        trailing_12m_income_cents,
        trailing_12m_spending_cents,
        trailing_12m_saved_cents,
        trailing_12m_avg_monthly_savings_cents,
        trailing_12m_savings_rate_pct,
        liquid_assets_cents,
        runway_months,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewTransaction;
    use crate::models::{AccountType, CategorySource};
    use chrono::NaiveDate;

    #[test]
    fn cashflow_and_runway_calculation() {
        let db = Database::open_in_memory().unwrap();
        let chq = db
            .upsert_account("RBC", AccountType::Chequing, "1111", None, "CAD")
            .unwrap();
        let sav = db
            .upsert_account("RBC", AccountType::Savings, "2222", None, "CAD")
            .unwrap();
        let card = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();

        let payroll = db
            .find_category_by_path("Income > Payroll & Salary")
            .unwrap()
            .unwrap();
        let rent = db
            .find_category_by_path("Housing > Rent & Mortgage")
            .unwrap()
            .unwrap();
        let dining = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();
        let xfer = db
            .find_category_by_path("Transfers > Account Transfer")
            .unwrap()
            .unwrap();

        let add =
            |account_id: i64, date: &str, amt: i64, cat_id: i64, tg: Option<&str>, fp: &str| {
                db.insert_transaction_dedup(&NewTransaction {
                    account_id,
                    statement_id: None,
                    txn_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
                    post_date: None,
                    amount_cents: amt,
                    raw_description: fp.to_string(),
                    clean_description: fp.to_string(),
                    merchant_id: None,
                    category_id: Some(cat_id),
                    category_source: CategorySource::User,
                    confidence: 1.0,
                    transfer_group_id: tg.map(|s| s.to_string()),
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

        // 2025-01: income $5,000, rent $2,000 (essential), dining $500 (discretionary), transfer $1,000 (excluded)
        add(chq.id, "2025-01-01", 500_000, payroll.id, None, "p1");
        add(chq.id, "2025-01-02", -200_000, rent.id, None, "r1");
        add(card.id, "2025-01-10", -50_000, dining.id, None, "d1");
        add(chq.id, "2025-01-15", -100_000, xfer.id, Some("tg1"), "x1");
        add(sav.id, "2025-01-15", 100_000, xfer.id, Some("tg1"), "x2");

        // Snapshots: Chequing $4,000, Savings $10,000, Amex $500 liability (ignored for liquid assets)
        db.record_balance_snapshot(
            Some(chq.id),
            None,
            NaiveDate::from_ymd_opt(2025, 1, 31).unwrap(),
            400_000,
            "statement",
            None,
            None,
        )
        .unwrap();
        db.record_balance_snapshot(
            Some(sav.id),
            None,
            NaiveDate::from_ymd_opt(2025, 1, 31).unwrap(),
            1_000_000,
            "statement",
            None,
            None,
        )
        .unwrap();
        db.record_balance_snapshot(
            Some(card.id),
            None,
            NaiveDate::from_ymd_opt(2025, 1, 31).unwrap(),
            50_000,
            "statement",
            None,
            None,
        )
        .unwrap();

        let summary = compute_cash_flow(&db, 200_000).unwrap();
        assert_eq!(summary.monthly.len(), 1);
        assert_eq!(summary.monthly[0].income_cents, 500_000);
        assert_eq!(summary.monthly[0].spending_cents, 250_000);
        assert_eq!(summary.monthly[0].essential_cents, 200_000);
        assert_eq!(summary.monthly[0].saved_cents, 250_000);
        assert!((summary.monthly[0].savings_rate_pct.unwrap() - 50.0).abs() < 0.01);

        assert_eq!(summary.trailing_12m_avg_monthly_savings_cents, 250_000);
        assert_eq!(summary.liquid_assets_cents, 1_400_000);
        assert!((summary.runway_months.unwrap() - 7.0).abs() < 0.001);
    }

    #[test]
    fn cashflow_nets_refunds_against_spending_and_ignores_card_credits() {
        let db = Database::open_in_memory().unwrap();
        let chq = db
            .upsert_account("RBC", AccountType::Chequing, "3333", None, "CAD")
            .unwrap();
        let card = db
            .upsert_account("Amex", AccountType::ChargeCard, "1005", None, "CAD")
            .unwrap();
        let payroll = db
            .find_category_by_path("Income > Payroll & Salary")
            .unwrap()
            .unwrap();
        let shopping = db
            .find_category_by_path("Shopping > General Shopping")
            .unwrap()
            .unwrap();
        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();

        let add = |account_id: i64, date: &str, amt: i64, cat_id: Option<i64>, fp: &str| {
            db.insert_transaction_dedup(&NewTransaction {
                account_id,
                statement_id: None,
                txn_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
                post_date: None,
                amount_cents: amt,
                raw_description: fp.to_string(),
                clean_description: fp.to_string(),
                merchant_id: None,
                category_id: cat_id,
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

        add(chq.id, "2025-01-01", 300_000, Some(payroll.id), "rf-pay");
        add(card.id, "2025-01-05", -20_000, Some(shopping.id), "rf-buy");
        add(card.id, "2025-01-09", 5_000, Some(shopping.id), "rf-ret");
        // A refund larger than the month's spend in its category cannot make spending negative.
        add(card.id, "2025-01-10", 9_000, Some(groceries.id), "rf-groc");
        // Uncategorized card credit (e.g. an unmatched payment) is not income.
        add(card.id, "2025-01-20", 50_000, None, "rf-cardpay");

        let summary = compute_cash_flow(&db, 0).unwrap();
        assert_eq!(summary.monthly.len(), 1);
        assert_eq!(summary.monthly[0].income_cents, 300_000);
        assert_eq!(summary.monthly[0].spending_cents, 15_000);
        assert_eq!(summary.monthly[0].saved_cents, 285_000);

        let view_income: i64 = db
            .conn()
            .query_row(
                "SELECT income_cents FROM v_monthly_cash_flow WHERE month = '2025-01'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(view_income, 300_000);
    }

    #[test]
    fn trailing_window_uses_ledger_months_even_when_activity_is_sparse() {
        let db = Database::open_in_memory().unwrap();
        assert_eq!(
            compute_cash_flow(&db, 0)
                .unwrap()
                .trailing_12m_avg_monthly_savings_cents,
            0
        );
        let bank = db
            .upsert_account("Bank", AccountType::Chequing, "1000", None, "CAD")
            .unwrap();
        let add = |date, amount, description| {
            db.conn().execute(
            "INSERT INTO transactions (account_id, txn_date, amount_cents, raw_description,
                                       clean_description, fingerprint) VALUES (?1, ?2, ?3, ?4, ?4, ?4)",
            rusqlite::params![bank.id, date, amount, description],
        ).unwrap()
        };
        add("2024-03-31", 50_000, "Old deposit");
        add("2024-04-01", 13_000, "Boundary deposit");
        add("2025-01-01", -1_000, "Bookshop");
        add("2025-03-01", -9_000, "LOC PAY");
        let summary = compute_cash_flow(&db, 0).unwrap();
        assert_eq!(summary.monthly.len(), 3);
        assert_eq!(summary.trailing_12m_income_cents, 13_000);
        assert_eq!(summary.trailing_12m_spending_cents, 1_000);
        assert_eq!(summary.trailing_12m_avg_monthly_savings_cents, 1_000);
    }

    #[test]
    fn cashflow_excludes_single_sided_uncategorized_payments() {
        let db = Database::open_in_memory().unwrap();
        let bank = db
            .upsert_account("Bank", AccountType::Chequing, "1000", None, "CAD")
            .unwrap();
        let card = db
            .upsert_account("Card", AccountType::CreditCard, "2000", None, "CAD")
            .unwrap();
        let add =
            |account_id, date: &str, amount_cents, description: &str| {
                db.conn().execute(
                "INSERT INTO transactions (account_id, txn_date, amount_cents, raw_description,
                  clean_description, fingerprint) VALUES (?1, ?2, ?3, ?4, ?4, ?4)",
                rusqlite::params![account_id, date, amount_cents, description],
            ).unwrap();
            };
        add(bank.id, "2025-01-02", -50_000, "MB-CREDIT CARD/LOC PAY");
        add(bank.id, "2025-01-03", -30_000, "AMEX BILL PAYMENT");
        add(card.id, "2025-01-04", 90_000, "PAYMENT - THANK YOU");
        add(bank.id, "2025-01-05", 20_000, "tfr-fr savings");
        add(bank.id, "2025-02-05", -9_000, "LOC PAY");
        let empty = compute_cash_flow(&db, 0).unwrap();
        assert!(empty.monthly.is_empty());
        assert_eq!(empty.trailing_12m_income_cents, 0);
        assert_eq!(empty.trailing_12m_spending_cents, 0);

        add(bank.id, "2025-01-06", 10_000, "Deposit");
        add(card.id, "2025-01-07", -2_500, "Bookshop");
        let summary = compute_cash_flow(&db, 0).unwrap();
        assert_eq!(summary.monthly.len(), 1);
        assert_eq!(summary.trailing_12m_income_cents, 10_000);
        assert_eq!(summary.trailing_12m_spending_cents, 2_500);
    }
}
