use crate::analytics::networth::compute_liquid_assets_cents;
use crate::db::Database;
use crate::error::Result;
use serde::{Deserialize, Serialize};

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
        "SELECT month,
                SUM(MAX(income, 0)),
                SUM(MAX(spend, 0)),
                SUM(CASE WHEN kind = 'essential' THEN MAX(spend, 0) ELSE 0 END)
         FROM (
             SELECT e.month AS month,
                    COALESCE(c.kind, 'discretionary') AS kind,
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
             LEFT JOIN categories c ON c.id = e.category_id
             WHERE e.transfer_group_id IS NULL
               AND COALESCE(c.kind, 'discretionary') != 'transfer'
             GROUP BY e.month, e.category_id
         )
         GROUP BY month
         ORDER BY month ASC",
    )?;

    let rows = stmt.query_map([], |r| {
        let month: String = r.get(0)?;
        let income_cents: i64 = r.get(1)?;
        let spending_cents: i64 = r.get(2)?;
        let essential_cents: i64 = r.get(3)?;
        let saved_cents = income_cents - spending_cents;
        let savings_rate_pct = if income_cents > 0 {
            Some((saved_cents as f64 / income_cents as f64) * 100.0)
        } else {
            None
        };
        Ok(MonthlyCashFlow {
            month,
            income_cents,
            spending_cents,
            essential_cents,
            saved_cents,
            savings_rate_pct,
        })
    })?;

    let monthly = rows.collect::<std::result::Result<Vec<_>, _>>()?;

    let tail_start = monthly.len().saturating_sub(12);
    let tail = &monthly[tail_start..];

    let trailing_12m_income_cents: i64 = tail.iter().map(|m| m.income_cents).sum();
    let trailing_12m_spending_cents: i64 = tail.iter().map(|m| m.spending_cents).sum();
    let trailing_12m_saved_cents = trailing_12m_income_cents - trailing_12m_spending_cents;
    let trailing_12m_avg_monthly_savings_cents = if tail.is_empty() {
        0
    } else {
        (trailing_12m_saved_cents as f64 / tail.len() as f64).round() as i64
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
    }
}
