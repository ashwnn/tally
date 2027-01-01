use super::{Database, FinanceError, Result};
use crate::analytics::is_likely_unlinked_transfer;
use rusqlite::params;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PurchaseReason {
    Impulse,
    Justified(String),
}

pub struct Purchase {
    pub id: i64,
    pub date: String,
    pub merchant: String,
    pub account: String,
    pub spent_cents: i64,
    pub reason: Option<PurchaseReason>,
    pub needs_category: bool,
}

impl Database {
    pub fn purchases_over_50(&self) -> Result<Vec<Purchase>> {
        // Sum only spending splits; a savings or transfer split is not a purchase.
        let mut stmt = self.conn.prepare(
            "SELECT t.id, t.txn_date, COALESCE(m.canonical_name, NULLIF(trim(t.clean_description), ''), t.raw_description),
                    a.nickname, -SUM(e.amount_cents), r.reason, r.impulse, t.needs_review,
                    CASE WHEN COUNT(e.category_id) = 0 THEN t.raw_description END
             FROM v_effective_transactions e
             JOIN transactions t ON t.id = e.transaction_id
             JOIN accounts a ON t.account_id = a.id
             LEFT JOIN merchants m ON t.merchant_id = m.id
             LEFT JOIN categories c ON e.category_id = c.id
             LEFT JOIN purchase_reviews r ON r.transaction_id = t.id
             WHERE t.amount_cents < -5000 AND t.transfer_group_id IS NULL
               AND COALESCE(c.kind, 'discretionary') IN ('essential','discretionary')
             GROUP BY t.id HAVING SUM(e.amount_cents) < -5000
             ORDER BY t.txn_date DESC, t.id DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            if row
                .get::<_, Option<String>>(8)?
                .as_deref()
                .is_some_and(is_likely_unlinked_transfer)
            {
                return Ok(None);
            }
            let reason = match row.get::<_, Option<bool>>(6)? {
                Some(true) => Some(PurchaseReason::Impulse),
                Some(false) => Some(PurchaseReason::Justified(row.get(5)?)),
                None => None,
            };
            Ok(Some(Purchase {
                id: row.get(0)?,
                date: row.get(1)?,
                merchant: row.get(2)?,
                account: row.get(3)?,
                spent_cents: row.get(4)?,
                reason,
                needs_category: row.get(7)?,
            }))
        })?;
        Ok(rows
            .filter_map(|r| r.transpose())
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn review_purchase(&self, id: i64, reason: &PurchaseReason) -> Result<()> {
        let text = match reason {
            PurchaseReason::Impulse => None,
            PurchaseReason::Justified(s) if !s.trim().is_empty() => Some(s.trim()),
            _ => {
                return Err(FinanceError::Validation(
                    "Enter a reason or choose Impulse.".into(),
                ))
            }
        };
        self.conn.execute(
            "INSERT INTO purchase_reviews(transaction_id, reason, impulse) VALUES (?1, ?2, ?3)
             ON CONFLICT(transaction_id) DO UPDATE SET reason=excluded.reason, impulse=excluded.impulse",
            params![id,text,text.is_none()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deleting_one_entry_preserves_transfer_exclusion_and_cleans_children() {
        let db = Database::open_in_memory().unwrap();
        db.conn.execute_batch(
            "INSERT INTO accounts VALUES(1,'Example','chequing','1234','Checking','CAD',1);
             INSERT INTO categories(id,name,kind) VALUES(901,'Example expense','essential');
             INSERT INTO transactions(id,account_id,txn_date,amount_cents,raw_description,clean_description,transfer_group_id,fingerprint)
             VALUES (1,1,'2026-01-01',8000,'Payment','Payment','pair','1'),
                    (2,1,'2026-01-01',-8000,'Payment','Payment','pair','2');
             INSERT INTO transaction_splits(transaction_id,category_id,amount_cents) VALUES(1,901,8000);"
        ).unwrap();
        db.review_purchase(1, &PurchaseReason::Impulse).unwrap();
        let t = db.get_transaction(1).unwrap().unwrap();
        db.delete_transaction(&t).unwrap();
        assert!(db.delete_transaction(&t).is_err());
        assert!(db.get_transaction_splits(1).unwrap().is_empty());
        assert!(db.purchases_over_50().unwrap().is_empty());
        assert!(db
            .get_transaction(2)
            .unwrap()
            .unwrap()
            .transfer_group_id
            .unwrap()
            .starts_with("manual-"));
        assert_eq!(
            db.conn
                .query_row("SELECT count(*) FROM purchase_reviews", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert_eq!(
            db.conn
                .query_row(
                    "SELECT count(*) FROM audit_log WHERE action='delete_transaction'",
                    [],
                    |r| r.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
    }

    #[test]
    fn spending_review_is_independent_of_category_review_and_honors_splits() {
        let db = Database::open_in_memory().unwrap();
        db.conn.execute_batch(
            "INSERT INTO accounts VALUES(1,'Example','chequing','1234','Checking','CAD',1);
             INSERT INTO categories(id,name,kind) VALUES
               (901,'Example transfer','transfer'),(902,'Example expense','essential'),
               (903,'Example savings','savings'),(904,'Example income','income');
             INSERT INTO transactions(id,account_id,txn_date,amount_cents,raw_description,clean_description,category_id,transfer_group_id,needs_review,fingerprint)
             VALUES (1,1,'2026-01-01',-5000,'Store','Store',902,NULL,0,'1'),
                    (2,1,'2026-01-01',-5001,'Store','Store',NULL,NULL,1,'2'),
                    (3,1,'2026-01-01',-6000,'Card','Card',901,NULL,0,'3'),
                    (4,1,'2026-01-01',-6000,'Store','Store',902,'linked',0,'4'),
                    (5,1,'2026-01-01',-6000,'CREDIT CARD PAYMENT','Card',NULL,NULL,0,'5'),
                    (6,1,'2026-01-01',7000,'Refund','Refund',902,NULL,0,'6'),
                    (7,1,'2026-01-01',-8000,'Payroll','Payroll',904,NULL,0,'7'),
                    (8,1,'2026-01-01',-9000,'Split','Split',NULL,NULL,0,'8'),
                    (9,1,'2026-01-01',-9000,'Split','Split',NULL,NULL,0,'9');
             INSERT INTO transaction_splits(transaction_id,category_id,amount_cents)
             VALUES (8,902,-4000),(8,903,-5000),(9,902,-4500),(9,902,-4500);"
        ).unwrap();
        let rows = db.purchases_over_50().unwrap();
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), [9, 2]);
        assert_eq!(rows[0].spent_cents, 9000);
        assert!(db
            .review_purchase(2, &PurchaseReason::Justified("   ".into()))
            .is_err());
        db.review_purchase(2, &PurchaseReason::Impulse).unwrap();
        let row = db.purchases_over_50().unwrap().pop().unwrap();
        assert!(row.needs_category);
        assert_eq!(row.reason, Some(PurchaseReason::Impulse));
        db.review_purchase(2, &PurchaseReason::Justified(" Repair ".into()))
            .unwrap();
        db.conn
            .execute(
                "UPDATE transactions SET needs_review=0,category_id=902 WHERE id=2",
                [],
            )
            .unwrap();
        assert_eq!(
            db.purchases_over_50().unwrap()[1].reason,
            Some(PurchaseReason::Justified("Repair".into()))
        );
        db.conn
            .execute(
                "UPDATE transactions SET transfer_group_id='matched' WHERE id=2",
                [],
            )
            .unwrap();
        assert_eq!(db.purchases_over_50().unwrap().len(), 1);
        db.conn
            .execute("DELETE FROM transactions WHERE id=2", [])
            .unwrap();
        assert_eq!(
            db.conn
                .query_row("SELECT COUNT(*) FROM purchase_reviews", [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}
