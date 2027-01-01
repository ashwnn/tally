pub mod purchases;
pub mod schema;
pub mod seed;

use crate::crypto::{decrypt_with_passphrase, encrypt_with_passphrase, MasterKey};
use crate::error::{FinanceError, Result};
use crate::models::*;
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::path::Path;

pub struct Database {
    conn: Connection,
}

#[derive(Debug, Default, Clone)]
pub struct TransactionFilter {
    pub search: Option<String>,
    pub account_id: Option<i64>,
    pub category_id: Option<i64>,
    pub merchant_id: Option<i64>,
    pub start_date: Option<NaiveDate>,
    pub end_date: Option<NaiveDate>,
    pub only_needs_review: bool,
    pub exclude_transfers: bool,
    pub only_one_offs: bool,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct NewTransaction {
    pub account_id: i64,
    pub statement_id: Option<i64>,
    pub txn_date: NaiveDate,
    pub post_date: Option<NaiveDate>,
    pub amount_cents: i64,
    pub raw_description: String,
    pub clean_description: String,
    pub merchant_id: Option<i64>,
    pub category_id: Option<i64>,
    pub category_source: CategorySource,
    pub confidence: f32,
    pub transfer_group_id: Option<String>,
    pub fingerprint: String,
    pub reference: Option<String>,
    pub fx_amount: Option<f64>,
    pub fx_currency: Option<String>,
    pub source_page: Option<i32>,
    pub source_line: Option<i32>,
    pub merchant_city: Option<String>,
    pub merchant_province: Option<String>,
    pub merchant_country: Option<String>,
}

impl Database {
    /// Open or create the SQLite database at `path`, run migrations, and seed defaults.
    pub fn open(path: &Path, key: Option<&MasterKey>) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut conn = Connection::open(path)?;
        Self::configure_and_migrate(&mut conn, key)?;
        Ok(Self { conn })
    }

    /// Open an in-memory SQLite database (great for tests).
    pub fn open_in_memory() -> Result<Self> {
        let mut conn = Connection::open_in_memory()?;
        Self::configure_and_migrate(&mut conn, None)?;
        Ok(Self { conn })
    }

    fn configure_and_migrate(conn: &mut Connection, _key: Option<&MasterKey>) -> Result<()> {
        #[cfg(feature = "sqlcipher")]
        if let Some(k) = _key {
            let pragma = format!("PRAGMA key = \"x'{}'\";", k.to_hex());
            conn.execute_batch(&pragma)?;
        }

        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 10000;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;",
        )?;

        schema::migrations().to_latest(conn)?;
        conn.execute_batch("SAVEPOINT tally_seed;")?;
        let seeded =
            seed::seed_defaults(conn).and_then(|_| seed::ensure_post_migration_rules(conn));
        if let Err(e) = seeded {
            let _ = conn
                .execute_batch("ROLLBACK TO SAVEPOINT tally_seed; RELEASE SAVEPOINT tally_seed;");
            return Err(e);
        }
        conn.execute_batch("RELEASE SAVEPOINT tally_seed;")?;
        Ok(())
    }

    /// Run `f` inside a SAVEPOINT so a multi-statement mutation applies fully or not at all.
    fn atomic<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        self.conn.execute_batch("SAVEPOINT tally_db_atomic;")?;
        match f() {
            Ok(v) => {
                self.conn
                    .execute_batch("RELEASE SAVEPOINT tally_db_atomic;")?;
                Ok(v)
            }
            Err(e) => {
                let _ = self.conn.execute_batch(
                    "ROLLBACK TO SAVEPOINT tally_db_atomic; RELEASE SAVEPOINT tally_db_atomic;",
                );
                Err(e)
            }
        }
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    // -------------------------------------------------------------------------
    // Accounts
    // -------------------------------------------------------------------------

    pub fn upsert_account(
        &self,
        institution: &str,
        account_type: AccountType,
        last4: &str,
        nickname: Option<&str>,
        currency: &str,
    ) -> Result<Account> {
        let existing: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM accounts WHERE institution = ?1 AND type = ?2 AND last4 = ?3",
                params![institution, account_type.as_str(), last4],
                |r| r.get(0),
            )
            .optional()?;

        let id = if let Some(id) = existing {
            id
        } else {
            let default_nick = nickname
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("{} {} ••{}", institution, account_type.label(), last4));
            let is_asset = if account_type.is_asset_default() {
                1
            } else {
                0
            };
            self.conn.execute(
                "INSERT INTO accounts (institution, type, last4, nickname, currency, is_asset)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    institution,
                    account_type.as_str(),
                    last4,
                    default_nick,
                    currency,
                    is_asset
                ],
            )?;
            let new_id = self.conn.last_insert_rowid();
            self.log_audit(
                "create_account",
                &format!("account:{}", new_id),
                None,
                Some(&default_nick),
            )?;
            new_id
        };

        self.get_account(id)?
            .ok_or_else(|| FinanceError::NotFound(format!("Account {}", id)))
    }

    pub fn get_account(&self, id: i64) -> Result<Option<Account>> {
        self.conn
            .query_row(
                "SELECT id, institution, type, last4, nickname, currency, is_asset
                 FROM accounts WHERE id = ?1",
                params![id],
                |r| {
                    let typ_s: String = r.get(2)?;
                    Ok(Account {
                        id: r.get(0)?,
                        institution: r.get(1)?,
                        account_type: AccountType::parse(&typ_s).unwrap_or(AccountType::Chequing),
                        last4: r.get(3)?,
                        nickname: r.get(4)?,
                        currency: r.get(5)?,
                        is_asset: r.get::<_, i64>(6)? != 0,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_accounts(&self) -> Result<Vec<Account>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, institution, type, last4, nickname, currency, is_asset
             FROM accounts ORDER BY is_asset DESC, institution, nickname",
        )?;
        let rows = stmt.query_map([], |r| {
            let typ_s: String = r.get(2)?;
            Ok(Account {
                id: r.get(0)?,
                institution: r.get(1)?,
                account_type: AccountType::parse(&typ_s).unwrap_or(AccountType::Chequing),
                last4: r.get(3)?,
                nickname: r.get(4)?,
                currency: r.get(5)?,
                is_asset: r.get::<_, i64>(6)? != 0,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn update_account_nickname(&self, account_id: i64, nickname: &str) -> Result<()> {
        let before = self
            .get_account(account_id)?
            .map(|a| a.nickname)
            .unwrap_or_default();
        self.conn.execute(
            "UPDATE accounts SET nickname = ?1 WHERE id = ?2",
            params![nickname, account_id],
        )?;
        self.log_audit(
            "rename_account",
            &format!("account:{}", account_id),
            Some(&before),
            Some(nickname),
        )?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Statements
    // -------------------------------------------------------------------------

    pub fn statement_exists_by_sha256(&self, sha256: &str) -> Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT id FROM statements WHERE file_sha256 = ?1",
                params![sha256],
                |r| r.get(0),
            )
            .optional()
            .map_err(Into::into)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_statement(
        &self,
        account_id: i64,
        file_sha256: &str,
        period_start: NaiveDate,
        period_end: NaiveDate,
        opening_cents: Option<i64>,
        closing_cents: Option<i64>,
        reconciled: bool,
        parser_version: &str,
        original_filename: &str,
        archived_path: Option<&str>,
    ) -> Result<i64> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO statements (
                account_id, file_sha256, period_start, period_end,
                opening_cents, closing_cents, reconciled, parser_version,
                original_filename, archived_path, imported_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                account_id,
                file_sha256,
                period_start.format("%Y-%m-%d").to_string(),
                period_end.format("%Y-%m-%d").to_string(),
                opening_cents,
                closing_cents,
                if reconciled { 1 } else { 0 },
                parser_version,
                original_filename,
                archived_path,
                now,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn list_statements(&self) -> Result<Vec<Statement>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, account_id, file_sha256, period_start, period_end,
                    opening_cents, closing_cents, reconciled, parser_version,
                    original_filename, archived_path, imported_at
             FROM statements ORDER BY period_end DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            let ps: String = r.get(3)?;
            let pe: String = r.get(4)?;
            let imp: String = r.get(11)?;
            Ok(Statement {
                id: r.get(0)?,
                account_id: r.get(1)?,
                file_sha256: r.get(2)?,
                period_start: NaiveDate::parse_from_str(&ps, "%Y-%m-%d")
                    .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2000, 1, 1).unwrap()),
                period_end: NaiveDate::parse_from_str(&pe, "%Y-%m-%d")
                    .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2000, 1, 1).unwrap()),
                opening_cents: r.get(5)?,
                closing_cents: r.get(6)?,
                reconciled: r.get::<_, i64>(7)? != 0,
                parser_version: r.get(8)?,
                original_filename: r.get(9)?,
                archived_path: r.get(10)?,
                imported_at: DateTime::parse_from_rfc3339(&imp)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn delete_statement(&self, statement_id: i64) -> Result<()> {
        self.atomic(|| {
            // Unlink surviving transfer legs so they count again and can be re-linked on re-import.
            self.conn.execute(
                "UPDATE transactions SET transfer_group_id = NULL
                 WHERE transfer_group_id IN (
                       SELECT t.transfer_group_id FROM transactions t
                       JOIN statement_transactions st ON st.transaction_id = t.id
                       WHERE st.statement_id = ?1 AND t.statement_id IS NOT NULL
                         AND NOT EXISTS (
                             SELECT 1 FROM statement_transactions other
                             WHERE other.transaction_id = t.id AND other.statement_id != ?1
                         )
                   )",
                params![statement_id],
            )?;
            self.conn.execute(
                "DELETE FROM transactions
                 WHERE statement_id IS NOT NULL
                   AND id IN (SELECT transaction_id FROM statement_transactions WHERE statement_id = ?1)
                   AND NOT EXISTS (
                       SELECT 1 FROM statement_transactions other
                       WHERE other.transaction_id = transactions.id AND other.statement_id != ?1
                   )",
                params![statement_id],
            )?;
            self.conn.execute(
                "UPDATE transactions SET statement_id = (
                     SELECT MIN(other.statement_id) FROM statement_transactions other
                     WHERE other.transaction_id = transactions.id AND other.statement_id != ?1
                 ) WHERE statement_id = ?1",
                params![statement_id],
            )?;
            // Drop the closing-balance snapshot this statement contributed, unless another
            // statement for the same account ends on the same date.
            self.conn.execute(
                "DELETE FROM balance_snapshots
                 WHERE source = 'statement'
                   AND EXISTS (
                       SELECT 1 FROM statements s
                       WHERE s.id = ?1
                         AND s.closing_cents IS NOT NULL
                         AND s.account_id = balance_snapshots.account_id
                         AND s.period_end = balance_snapshots.date
                   )
                   AND NOT EXISTS (
                       SELECT 1 FROM statements o
                       WHERE o.id != ?1
                         AND o.closing_cents IS NOT NULL
                         AND o.account_id = balance_snapshots.account_id
                         AND o.period_end = balance_snapshots.date
                   )",
                params![statement_id],
            )?;
            self.conn.execute(
                "DELETE FROM statements WHERE id = ?1",
                params![statement_id],
            )?;
            self.log_audit(
                "delete_statement",
                &format!("statement:{}", statement_id),
                None,
                None,
            )
        })
    }

    pub(crate) fn count_exclusive_statement_transactions(&self, statement_id: i64) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COUNT(*) FROM transactions t
             JOIN statement_transactions st ON st.transaction_id = t.id
             WHERE st.statement_id = ?1 AND t.statement_id IS NOT NULL
               AND NOT EXISTS (
                   SELECT 1 FROM statement_transactions other
                   WHERE other.transaction_id = t.id AND other.statement_id != ?1
               )",
            [statement_id],
            |r| r.get(0),
        )?)
    }

    // -------------------------------------------------------------------------
    // Categories
    // -------------------------------------------------------------------------

    pub fn list_categories(&self) -> Result<Vec<Category>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, parent_id, name, kind FROM categories ORDER BY parent_id NULLS FIRST, name",
        )?;
        let rows = stmt.query_map([], |r| {
            let kind_s: String = r.get(3)?;
            Ok(Category {
                id: r.get(0)?,
                parent_id: r.get(1)?,
                name: r.get(2)?,
                kind: CategoryKind::parse(&kind_s).unwrap_or(CategoryKind::Discretionary),
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// Returns a map from category_id -> display label (e.g. `"Food > Restaurants"`).
    pub fn category_display_map(&self) -> Result<HashMap<i64, String>> {
        let cats = self.list_categories()?;
        let by_id: HashMap<i64, &Category> = cats.iter().map(|c| (c.id, c)).collect();
        let mut out = HashMap::new();
        for c in &cats {
            let label = match c.parent_id.and_then(|pid| by_id.get(&pid)) {
                Some(parent) => format!("{} > {}", parent.name, c.name),
                None => c.name.clone(),
            };
            out.insert(c.id, label);
        }
        Ok(out)
    }

    pub fn find_category_by_path(&self, full_name: &str) -> Result<Option<Category>> {
        let cats = self.list_categories()?;
        let display = self.category_display_map()?;
        for c in cats {
            if let Some(lbl) = display.get(&c.id) {
                if lbl.eq_ignore_ascii_case(full_name) || c.name.eq_ignore_ascii_case(full_name) {
                    return Ok(Some(c));
                }
            }
        }
        Ok(None)
    }

    pub fn create_category(
        &self,
        parent_id: Option<i64>,
        name: &str,
        kind: CategoryKind,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO categories (parent_id, name, kind) VALUES (?1, ?2, ?3)",
            params![parent_id, name.trim(), kind.as_str()],
        )?;
        let id = self.conn.last_insert_rowid();
        self.log_audit(
            "create_category",
            &format!("category:{}", id),
            None,
            Some(name),
        )?;
        Ok(id)
    }

    pub fn delete_category(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM categories WHERE id = ?1", params![id])?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Merchants & Embeddings
    // -------------------------------------------------------------------------

    pub fn upsert_merchant(&self, canonical_name: &str, alias: Option<&str>) -> Result<Merchant> {
        let existing: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT id, aliases FROM merchants WHERE lower(canonical_name) = lower(?1)",
                params![canonical_name.trim()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        let id = if let Some((id, aliases_json)) = existing {
            if let Some(a) = alias {
                let mut aliases: Vec<String> =
                    serde_json::from_str(&aliases_json).unwrap_or_default();
                let trimmed = a.trim();
                if !trimmed.is_empty() && !aliases.iter().any(|x| x.eq_ignore_ascii_case(trimmed)) {
                    aliases.push(trimmed.to_string());
                    let updated = serde_json::to_string(&aliases)?;
                    self.conn.execute(
                        "UPDATE merchants SET aliases = ?1 WHERE id = ?2",
                        params![updated, id],
                    )?;
                }
            }
            id
        } else {
            let aliases: Vec<String> = alias
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .into_iter()
                .collect();
            let aliases_json = serde_json::to_string(&aliases)?;
            self.conn.execute(
                "INSERT INTO merchants (canonical_name, aliases) VALUES (?1, ?2)",
                params![canonical_name.trim(), aliases_json],
            )?;
            self.conn.last_insert_rowid()
        };

        self.get_merchant(id)?
            .ok_or_else(|| FinanceError::NotFound(format!("Merchant {}", id)))
    }

    pub fn get_merchant(&self, id: i64) -> Result<Option<Merchant>> {
        self.conn
            .query_row(
                "SELECT id, canonical_name, aliases, default_category_id, embedding
                 FROM merchants WHERE id = ?1",
                params![id],
                Self::row_to_merchant,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn list_merchants(&self) -> Result<Vec<Merchant>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, canonical_name, aliases, default_category_id, embedding
             FROM merchants ORDER BY canonical_name",
        )?;
        let rows = stmt.query_map([], Self::row_to_merchant)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn set_merchant_default_category(&self, merchant_id: i64, category_id: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE merchants SET default_category_id = ?1 WHERE id = ?2",
            params![category_id, merchant_id],
        )?;
        Ok(())
    }

    pub fn set_merchant_embedding(&self, merchant_id: i64, embedding: &[f32]) -> Result<()> {
        let blob = encode_f32_blob(embedding);
        self.conn.execute(
            "UPDATE merchants SET embedding = ?1 WHERE id = ?2",
            params![blob, merchant_id],
        )?;
        Ok(())
    }

    fn row_to_merchant(r: &rusqlite::Row<'_>) -> rusqlite::Result<Merchant> {
        let aliases_s: String = r.get(2)?;
        let aliases: Vec<String> = serde_json::from_str(&aliases_s).unwrap_or_default();
        let blob: Option<Vec<u8>> = r.get(4)?;
        Ok(Merchant {
            id: r.get(0)?,
            canonical_name: r.get(1)?,
            aliases,
            default_category_id: r.get(3)?,
            embedding: blob.map(|b| decode_f32_blob(&b)),
        })
    }

    // -------------------------------------------------------------------------
    // Transactions & Splits
    // -------------------------------------------------------------------------

    /// Inserts a transaction if its `fingerprint` does not already exist.
    /// Returns `Ok(Some(id))` if inserted, or `Ok(None)` if skipped as duplicate.
    pub fn insert_transaction_dedup(&self, txn: &NewTransaction) -> Result<Option<i64>> {
        if let Some(statement_id) = txn.statement_id {
            self.atomic(|| {
                let (id, inserted) = self.insert_transaction_if_new(txn)?;
                self.conn.execute(
                    "INSERT INTO statement_transactions (statement_id, transaction_id) VALUES (?1, ?2)
                     ON CONFLICT (statement_id, transaction_id) DO NOTHING",
                    params![statement_id, id],
                )?;
                Ok(inserted.then_some(id))
            })
        } else {
            let (id, inserted) = self.insert_transaction_if_new(txn)?;
            Ok(inserted.then_some(id))
        }
    }

    fn insert_transaction_if_new(&self, txn: &NewTransaction) -> Result<(i64, bool)> {
        let existing: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM transactions WHERE fingerprint = ?1",
                params![txn.fingerprint],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            return Ok((id, false));
        }

        self.conn.execute(
            "INSERT INTO transactions (
                account_id, statement_id, txn_date, post_date, amount_cents,
                raw_description, clean_description, merchant_id, category_id,
                category_source, confidence, transfer_group_id, fingerprint,
                reference, fx_amount, fx_currency, source_page, source_line,
                merchant_city, merchant_province, merchant_country
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9,
                ?10, ?11, ?12, ?13,
                ?14, ?15, ?16, ?17, ?18,
                ?19, ?20, ?21
             )",
            params![
                txn.account_id,
                txn.statement_id,
                txn.txn_date.format("%Y-%m-%d").to_string(),
                txn.post_date.map(|d| d.format("%Y-%m-%d").to_string()),
                txn.amount_cents,
                txn.raw_description,
                txn.clean_description,
                txn.merchant_id,
                txn.category_id,
                txn.category_source.as_str(),
                txn.confidence,
                txn.transfer_group_id,
                txn.fingerprint,
                txn.reference,
                txn.fx_amount,
                txn.fx_currency,
                txn.source_page,
                txn.source_line,
                txn.merchant_city,
                txn.merchant_province,
                txn.merchant_country,
            ],
        )?;
        Ok((self.conn.last_insert_rowid(), true))
    }

    pub(crate) fn delete_transaction(&self, expected: &Transaction) -> Result<()> {
        self.atomic(|| {
            let id = expected.id;
            let removed = self.conn.execute(
                "DELETE FROM transactions WHERE id=?1 AND fingerprint=?2 AND transfer_group_id IS ?3",
                params![id, expected.fingerprint, expected.transfer_group_id],
            )?;
            if removed != 1 {
                return Err(FinanceError::Validation("Entry changed or already deleted. Reopen it to check.".into()));
            }
            if let Some(group) = &expected.transfer_group_id {
                // A surviving payment is still a transfer, not new income or spending.
                self.conn.execute(
                    "UPDATE transactions SET transfer_group_id=?1 WHERE transfer_group_id=?2",
                    params![format!("manual-{}",uuid::Uuid::new_v4()),group],
                )?;
            }
            self.log_audit("delete_transaction",&format!("transaction:{id}"),Some(&expected.amount_cents.to_string()),None)
        })
    }

    pub fn get_transaction(&self, id: i64) -> Result<Option<Transaction>> {
        self.conn
            .query_row(
                "SELECT id, account_id, statement_id, txn_date, post_date, amount_cents,
                        raw_description, clean_description, merchant_id, category_id,
                        category_source, confidence, transfer_group_id, fingerprint,
                        reference, fx_amount, fx_currency, source_page, source_line,
                        is_one_off, needs_review, review_reason,
                        merchant_city, merchant_province, merchant_country, notes
                 FROM transactions WHERE id = ?1",
                params![id],
                Self::row_to_transaction,
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn query_transactions(&self, filter: &TransactionFilter) -> Result<Vec<TransactionView>> {
        let cat_map = self.category_display_map()?;
        let mut sql = String::from(
            "SELECT t.id, t.account_id, t.statement_id, t.txn_date, t.post_date, t.amount_cents,
                    t.raw_description, t.clean_description, t.merchant_id, t.category_id,
                    t.category_source, t.confidence, t.transfer_group_id, t.fingerprint,
                    t.reference, t.fx_amount, t.fx_currency, t.source_page, t.source_line,
                    t.is_one_off, t.needs_review, t.review_reason,
                    t.merchant_city, t.merchant_province, t.merchant_country, t.notes,
                    a.nickname, m.canonical_name, c.kind, s.original_filename,
                    (SELECT COUNT(*) FROM transaction_splits sp WHERE sp.transaction_id = t.id)
             FROM transactions t
             INNER JOIN accounts a ON a.id = t.account_id
             LEFT JOIN merchants m ON m.id = t.merchant_id
             LEFT JOIN categories c ON c.id = t.category_id
             LEFT JOIN statements s ON s.id = t.statement_id
             WHERE 1=1",
        );

        let mut dyn_params: Vec<rusqlite::types::Value> = Vec::new();
        if let Some(acc) = filter.account_id {
            sql.push_str(" AND t.account_id = ?");
            dyn_params.push(acc.into());
        }
        if let Some(cat) = filter.category_id {
            sql.push_str(" AND (t.category_id = ? OR EXISTS (SELECT 1 FROM transaction_splits sp WHERE sp.transaction_id = t.id AND sp.category_id = ?))");
            dyn_params.push(cat.into());
            dyn_params.push(cat.into());
        }
        if let Some(merch) = filter.merchant_id {
            sql.push_str(" AND t.merchant_id = ?");
            dyn_params.push(merch.into());
        }
        if let Some(start) = filter.start_date {
            sql.push_str(" AND t.txn_date >= ?");
            dyn_params.push(start.format("%Y-%m-%d").to_string().into());
        }
        if let Some(end) = filter.end_date {
            sql.push_str(" AND t.txn_date <= ?");
            dyn_params.push(end.format("%Y-%m-%d").to_string().into());
        }
        if filter.only_needs_review {
            sql.push_str(" AND t.needs_review = 1");
        }
        if filter.exclude_transfers {
            sql.push_str(" AND t.transfer_group_id IS NULL AND COALESCE(c.kind, 'discretionary') != 'transfer'");
        }
        if filter.only_one_offs {
            sql.push_str(" AND t.is_one_off = 1");
        }
        if let Some(ref q) = filter.search {
            let trimmed = q.trim();
            if !trimmed.is_empty() {
                let escaped = trimmed
                    .to_lowercase()
                    .replace('!', "!!")
                    .replace('%', "!%")
                    .replace('_', "!_");
                let pat = format!("%{}%", escaped);
                sql.push_str(" AND (lower(t.raw_description) LIKE ? ESCAPE '!' OR lower(t.clean_description) LIKE ? ESCAPE '!' OR lower(COALESCE(m.canonical_name,'')) LIKE ? ESCAPE '!' OR lower(COALESCE(t.notes,'')) LIKE ? ESCAPE '!')");
                dyn_params.push(pat.clone().into());
                dyn_params.push(pat.clone().into());
                dyn_params.push(pat.clone().into());
                dyn_params.push(pat.into());
            }
        }
        sql.push_str(" ORDER BY t.txn_date DESC, t.id DESC");
        if let Some(lim) = filter.limit {
            sql.push_str(&format!(" LIMIT {}", lim));
        }

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(dyn_params.iter()), |r| {
            let txn = Self::row_to_transaction(r)?;
            let account_label: String = r.get(26)?;
            let merchant_name: Option<String> = r.get(27)?;
            let cat_kind_s: Option<String> = r.get(28)?;
            let statement_filename: Option<String> = r.get(29)?;
            let split_count: i64 = r.get(30)?;
            let category_name = txn.category_id.and_then(|cid| cat_map.get(&cid).cloned());
            Ok(TransactionView {
                txn,
                account_label,
                merchant_name,
                category_name,
                category_kind: cat_kind_s.and_then(|s| CategoryKind::parse(&s)),
                statement_filename,
                split_count,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn update_transaction_category(
        &self,
        txn_id: i64,
        category_id: Option<i64>,
        source: CategorySource,
        confidence: f32,
        needs_review: bool,
        review_reason: Option<&str>,
    ) -> Result<()> {
        let before = if source == CategorySource::User {
            self.get_transaction(txn_id)?
                .map(|t| serde_json::to_string(&t.category_id).unwrap_or_default())
        } else {
            None
        };
        self.conn.execute(
            "UPDATE transactions
             SET category_id = ?1, category_source = ?2, confidence = ?3,
                 needs_review = ?4, review_reason = ?5
             WHERE id = ?6",
            params![
                category_id,
                source.as_str(),
                confidence,
                if needs_review { 1 } else { 0 },
                review_reason,
                txn_id
            ],
        )?;
        if source == CategorySource::User {
            self.log_audit(
                "update_category",
                &format!("transaction:{}", txn_id),
                before.as_deref(),
                Some(&serde_json::to_string(&category_id)?),
            )?;
        }
        Ok(())
    }

    pub fn update_transaction_merchant(
        &self,
        txn_id: i64,
        merchant_id: i64,
        clean_desc: &str,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE transactions SET merchant_id = ?1, clean_description = ?2 WHERE id = ?3",
            params![merchant_id, clean_desc, txn_id],
        )?;
        Ok(())
    }

    pub fn set_transaction_one_off(&self, txn_id: i64, is_one_off: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE transactions SET is_one_off = ?1 WHERE id = ?2",
            params![if is_one_off { 1 } else { 0 }, txn_id],
        )?;
        self.log_audit(
            "toggle_one_off",
            &format!("transaction:{}", txn_id),
            None,
            Some(if is_one_off { "true" } else { "false" }),
        )?;
        Ok(())
    }

    pub fn set_transaction_transfer_group(
        &self,
        txn_id: i64,
        transfer_group_id: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE transactions SET transfer_group_id = ?1 WHERE id = ?2",
            params![transfer_group_id, txn_id],
        )?;
        self.log_audit(
            "set_transfer_group",
            &format!("transaction:{}", txn_id),
            None,
            transfer_group_id,
        )?;
        Ok(())
    }

    pub fn set_transaction_notes(&self, txn_id: i64, notes: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE transactions SET notes = ?1 WHERE id = ?2",
            params![notes, txn_id],
        )?;
        Ok(())
    }

    /// Apply a user category correction to all past transactions for this merchant,
    /// update the merchant's default category, record a learning example, and optionally create a
    /// high-priority user rule.
    pub fn apply_merchant_category_to_all(
        &self,
        merchant_id: i64,
        category_id: i64,
        create_rule: bool,
    ) -> Result<usize> {
        self.atomic(|| {
            self.apply_merchant_category_to_all_inner(merchant_id, category_id, create_rule)
        })
    }

    fn apply_merchant_category_to_all_inner(
        &self,
        merchant_id: i64,
        category_id: i64,
        create_rule: bool,
    ) -> Result<usize> {
        let merchant = self
            .get_merchant(merchant_id)?
            .ok_or_else(|| FinanceError::NotFound(format!("Merchant {}", merchant_id)))?;

        // Capture a representative transaction before updating so we preserve any prior prediction.
        let sample_txn: Option<(String, String, i64, Option<i64>)> = self
            .conn
            .query_row(
                "SELECT raw_description, clean_description, amount_cents, category_id
                 FROM transactions
                 WHERE merchant_id = ?1
                 ORDER BY txn_date DESC, id DESC
                 LIMIT 1",
                params![merchant_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;

        let (raw_desc, clean_desc, amount_cents, predicted_cat_id) = match sample_txn {
            Some((raw, clean, amt, prior_cat)) => {
                let pred = if prior_cat == Some(category_id) {
                    merchant.default_category_id.filter(|&c| c != category_id)
                } else {
                    prior_cat
                };
                (raw, clean, amt, pred)
            }
            None => (
                merchant.canonical_name.clone(),
                merchant.canonical_name.clone(),
                0,
                merchant.default_category_id.filter(|&c| c != category_id),
            ),
        };

        self.set_merchant_default_category(merchant_id, category_id)?;
        let updated = self.conn.execute(
            "UPDATE transactions
             SET category_id = ?1, category_source = 'user', confidence = 1.0,
                 needs_review = 0, review_reason = NULL
             WHERE merchant_id = ?2",
            params![category_id, merchant_id],
        )?;

        self.record_learning_example(
            &merchant.canonical_name,
            &raw_desc,
            &clean_desc,
            amount_cents,
            predicted_cat_id,
            category_id,
            "merchant_apply_all",
        )?;

        if create_rule {
            self.upsert_user_rule(
                &merchant.canonical_name,
                RuleMatchType::Merchant,
                None,
                None,
                None,
                category_id,
                120,
                "review_correction",
            )?;
        }

        self.log_audit(
            "apply_merchant_category",
            &format!("merchant:{}", merchant_id),
            None,
            Some(&format!("category={}, rows={}", category_id, updated)),
        )?;
        Ok(updated)
    }

    // -------------------------------------------------------------------------
    // LLM Learning Examples & User Classification Feedback
    // -------------------------------------------------------------------------

    /// Record or update a user classification / correction example for local LLM few-shot
    /// prompting and in-app micro-model training. Upserts by `lower(merchant_name)` so repeated
    /// confirmations reflect the latest user preference cleanly.
    #[allow(clippy::too_many_arguments)]
    pub fn record_learning_example(
        &self,
        merchant_name: &str,
        raw_description: &str,
        clean_description: &str,
        amount_cents: i64,
        predicted_category_id: Option<i64>,
        corrected_category_id: i64,
        source: &str,
    ) -> Result<i64> {
        let trimmed_merchant = merchant_name.trim();
        let effective_merchant = if trimmed_merchant.is_empty() {
            let clean_t = clean_description.trim();
            if clean_t.is_empty() {
                raw_description.trim()
            } else {
                clean_t
            }
        } else {
            trimmed_merchant
        };
        let now = Utc::now().to_rfc3339();

        let existing: Option<(i64, Option<i64>)> = self
            .conn
            .query_row(
                "SELECT id, predicted_category_id FROM llm_learning_examples
                 WHERE lower(merchant_name) = lower(?1)
                 ORDER BY updated_at DESC, id DESC
                 LIMIT 1",
                params![effective_merchant],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        if let Some((id, existing_pred)) = existing {
            let pred_to_store = predicted_category_id.or(existing_pred);
            self.conn.execute(
                "UPDATE llm_learning_examples
                 SET merchant_name = ?1,
                     raw_description = ?2,
                     clean_description = ?3,
                     amount_cents = ?4,
                     predicted_category_id = ?5,
                     corrected_category_id = ?6,
                     source = ?7,
                     updated_at = ?8
                 WHERE id = ?9",
                params![
                    effective_merchant,
                    raw_description,
                    clean_description,
                    amount_cents,
                    pred_to_store,
                    corrected_category_id,
                    source,
                    now,
                    id,
                ],
            )?;
            Ok(id)
        } else {
            self.conn.execute(
                "INSERT INTO llm_learning_examples (
                    merchant_name, raw_description, clean_description, amount_cents,
                    predicted_category_id, corrected_category_id, source, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    effective_merchant,
                    raw_description,
                    clean_description,
                    amount_cents,
                    predicted_category_id,
                    corrected_category_id,
                    source,
                    now,
                    now,
                ],
            )?;
            Ok(self.conn.last_insert_rowid())
        }
    }

    pub fn list_learning_examples(&self, limit: usize) -> Result<Vec<LlmLearningExample>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, merchant_name, raw_description, clean_description, amount_cents,
                    predicted_category_id, corrected_category_id, source, created_at, updated_at
             FROM llm_learning_examples
             ORDER BY updated_at DESC, id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            let created_s: String = r.get(8)?;
            let updated_s: String = r.get(9)?;
            Ok(LlmLearningExample {
                id: r.get(0)?,
                merchant_name: r.get(1)?,
                raw_description: r.get(2)?,
                clean_description: r.get(3)?,
                amount_cents: r.get(4)?,
                predicted_category_id: r.get(5)?,
                corrected_category_id: r.get(6)?,
                source: r.get(7)?,
                created_at: DateTime::parse_from_rfc3339(&created_s)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                updated_at: DateTime::parse_from_rfc3339(&updated_s)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn count_learning_examples(&self) -> Result<usize> {
        let count: i64 =
            self.conn
                .query_row("SELECT COUNT(*) FROM llm_learning_examples", [], |r| {
                    r.get(0)
                })?;
        Ok(count.max(0) as usize)
    }

    pub fn delete_learning_example(&self, id: i64) -> Result<()> {
        self.conn.execute(
            "DELETE FROM llm_learning_examples WHERE id = ?1",
            params![id],
        )?;
        Ok(())
    }

    /// Record a user's manual classification of a transaction:
    /// - Preserves any prior prediction as `predicted_category_id`.
    /// - Marks the transaction as `CategorySource::User`, `confidence = 1.0`, `needs_review = false`.
    /// - When `category_id` is `Some(cid)`, records a learning example in `llm_learning_examples`
    ///   and updates `merchants.default_category_id` if the transaction has a merchant.
    pub fn record_user_classification(
        &self,
        txn_id: i64,
        category_id: Option<i64>,
        source_tag: &str,
    ) -> Result<()> {
        self.atomic(|| self.record_user_classification_inner(txn_id, category_id, source_tag))
    }

    fn record_user_classification_inner(
        &self,
        txn_id: i64,
        category_id: Option<i64>,
        source_tag: &str,
    ) -> Result<()> {
        let existing = self
            .get_transaction(txn_id)?
            .ok_or_else(|| FinanceError::NotFound(format!("Transaction {}", txn_id)))?;

        let predicted_category_id = if existing.category_id != category_id
            || existing.category_source != CategorySource::User
        {
            existing.category_id
        } else {
            None
        };

        self.update_transaction_category(
            txn_id,
            category_id,
            CategorySource::User,
            1.0,
            false,
            None,
        )?;

        if let Some(cid) = category_id {
            let merchant_name = if let Some(mid) = existing.merchant_id {
                self.set_merchant_default_category(mid, cid)?;
                self.get_merchant(mid)?
                    .map(|m| m.canonical_name)
                    .unwrap_or_else(|| existing.clean_description.clone())
            } else if !existing.clean_description.trim().is_empty() {
                existing.clean_description.clone()
            } else {
                existing.raw_description.clone()
            };

            self.record_learning_example(
                &merchant_name,
                &existing.raw_description,
                &existing.clean_description,
                existing.amount_cents,
                predicted_category_id,
                cid,
                source_tag,
            )?;
        }

        Ok(())
    }

    pub fn set_transaction_splits(
        &self,
        txn_id: i64,
        splits: &[(i64, i64, Option<String>)],
    ) -> Result<()> {
        let txn = self
            .get_transaction(txn_id)?
            .ok_or_else(|| FinanceError::NotFound(format!("Transaction {}", txn_id)))?;

        if !splits.is_empty() {
            let sum: i64 = splits.iter().map(|(_, amt, _)| *amt).sum();
            if sum != txn.amount_cents {
                return Err(FinanceError::Validation(format!(
                    "Split amounts ({}) must equal transaction amount ({})",
                    format_cents(sum),
                    format_cents(txn.amount_cents)
                )));
            }
        }

        self.atomic(|| {
            self.conn.execute(
                "DELETE FROM transaction_splits WHERE transaction_id = ?1",
                params![txn_id],
            )?;
            for (cat_id, amt, notes) in splits {
                self.conn.execute(
                    "INSERT INTO transaction_splits (transaction_id, category_id, amount_cents, notes)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![txn_id, cat_id, amt, notes],
                )?;
            }
            self.log_audit(
                "set_splits",
                &format!("transaction:{}", txn_id),
                None,
                Some(&format!("{} splits", splits.len())),
            )
        })
    }

    pub fn get_transaction_splits(&self, txn_id: i64) -> Result<Vec<TransactionSplit>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, transaction_id, category_id, amount_cents, notes
             FROM transaction_splits WHERE transaction_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![txn_id], |r| {
            Ok(TransactionSplit {
                id: r.get(0)?,
                transaction_id: r.get(1)?,
                category_id: r.get(2)?,
                amount_cents: r.get(3)?,
                notes: r.get(4)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    fn row_to_transaction(r: &rusqlite::Row<'_>) -> rusqlite::Result<Transaction> {
        let txn_date_s: String = r.get(3)?;
        let post_date_s: Option<String> = r.get(4)?;
        let src_s: String = r.get(10)?;
        Ok(Transaction {
            id: r.get(0)?,
            account_id: r.get(1)?,
            statement_id: r.get(2)?,
            txn_date: NaiveDate::parse_from_str(&txn_date_s, "%Y-%m-%d")
                .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2000, 1, 1).unwrap()),
            post_date: post_date_s.and_then(|s| NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok()),
            amount_cents: r.get(5)?,
            raw_description: r.get(6)?,
            clean_description: r.get(7)?,
            merchant_id: r.get(8)?,
            category_id: r.get(9)?,
            category_source: CategorySource::parse(&src_s),
            confidence: r.get::<_, f64>(11)? as f32,
            transfer_group_id: r.get(12)?,
            fingerprint: r.get(13)?,
            reference: r.get(14)?,
            fx_amount: r.get(15)?,
            fx_currency: r.get(16)?,
            source_page: r.get(17)?,
            source_line: r.get(18)?,
            is_one_off: r.get::<_, i64>(19)? != 0,
            needs_review: r.get::<_, i64>(20)? != 0,
            review_reason: r.get(21)?,
            merchant_city: r.get(22)?,
            merchant_province: r.get(23)?,
            merchant_country: r.get(24)?,
            notes: r.get(25)?,
        })
    }

    // -------------------------------------------------------------------------
    // Rules
    // -------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_user_rule(
        &self,
        pattern: &str,
        match_type: RuleMatchType,
        account_filter: Option<i64>,
        amount_min_cents: Option<i64>,
        amount_max_cents: Option<i64>,
        category_id: i64,
        priority: i32,
        created_from: &str,
    ) -> Result<i64> {
        let existing: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM rules WHERE lower(pattern) = lower(?1) AND match_type = ?2",
                params![pattern.trim(), match_type.as_str()],
                |r| r.get(0),
            )
            .optional()?;

        if let Some(id) = existing {
            // The caller now owns the rule, so startup built-in maintenance must leave it alone.
            self.conn.execute(
                "UPDATE rules
                 SET account_filter = ?1, amount_min_cents = ?2, amount_max_cents = ?3,
                     category_id = ?4, priority = ?5, enabled = 1, created_from = ?6
                 WHERE id = ?7",
                params![
                    account_filter,
                    amount_min_cents,
                    amount_max_cents,
                    category_id,
                    priority,
                    created_from,
                    id
                ],
            )?;
            Ok(id)
        } else {
            self.conn.execute(
                "INSERT INTO rules (
                    pattern, match_type, account_filter, amount_min_cents, amount_max_cents,
                    category_id, priority, created_from, enabled
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1)",
                params![
                    pattern.trim(),
                    match_type.as_str(),
                    account_filter,
                    amount_min_cents,
                    amount_max_cents,
                    category_id,
                    priority,
                    created_from
                ],
            )?;
            let id = self.conn.last_insert_rowid();
            self.log_audit("create_rule", &format!("rule:{}", id), None, Some(pattern))?;
            Ok(id)
        }
    }

    pub fn list_rules(&self) -> Result<Vec<Rule>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, pattern, match_type, account_filter, amount_min_cents,
                    amount_max_cents, category_id, priority, created_from, enabled
             FROM rules ORDER BY priority DESC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let mt_s: String = r.get(2)?;
            Ok(Rule {
                id: r.get(0)?,
                pattern: r.get(1)?,
                match_type: RuleMatchType::parse(&mt_s).unwrap_or(RuleMatchType::Contains),
                account_filter: r.get(3)?,
                amount_min_cents: r.get(4)?,
                amount_max_cents: r.get(5)?,
                category_id: r.get(6)?,
                priority: r.get(7)?,
                created_from: r.get(8)?,
                enabled: r.get::<_, i64>(9)? != 0,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn delete_rule(&self, id: i64) -> Result<()> {
        self.atomic(|| {
            // Remember deleted built-in rules so startup seeding does not re-create them.
            self.conn.execute(
                "INSERT OR REPLACE INTO app_settings (key, value)
                 SELECT 'deleted_builtin_rule:' || match_type || ':' || lower(pattern), '1'
                 FROM rules WHERE id = ?1 AND created_from = 'builtin'",
                params![id],
            )?;
            self.conn
                .execute("DELETE FROM rules WHERE id = ?1", params![id])?;
            Ok(())
        })
    }

    // -------------------------------------------------------------------------
    // Manual Assets & Balance Snapshots
    // -------------------------------------------------------------------------

    pub fn upsert_manual_asset(
        &self,
        name: &str,
        kind: AssetKind,
        is_liability: bool,
        currency: &str,
        notes: Option<&str>,
    ) -> Result<i64> {
        let existing: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM manual_assets WHERE lower(name) = lower(?1)",
                params![name.trim()],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            self.conn.execute(
                "UPDATE manual_assets SET kind = ?1, is_liability = ?2, currency = ?3, notes = ?4 WHERE id = ?5",
                params![kind.as_str(), if is_liability { 1 } else { 0 }, currency, notes, id],
            )?;
            Ok(id)
        } else {
            self.conn.execute(
                "INSERT INTO manual_assets (name, kind, is_liability, currency, notes)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    name.trim(),
                    kind.as_str(),
                    if is_liability { 1 } else { 0 },
                    currency,
                    notes
                ],
            )?;
            Ok(self.conn.last_insert_rowid())
        }
    }

    pub fn list_manual_assets(&self) -> Result<Vec<ManualAsset>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, kind, is_liability, currency, notes
             FROM manual_assets ORDER BY is_liability ASC, name",
        )?;
        let rows = stmt.query_map([], |r| {
            let ks: String = r.get(2)?;
            Ok(ManualAsset {
                id: r.get(0)?,
                name: r.get(1)?,
                kind: AssetKind::parse(&ks).unwrap_or(AssetKind::Other),
                is_liability: r.get::<_, i64>(3)? != 0,
                currency: r.get(4)?,
                notes: r.get(5)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn delete_manual_asset(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM manual_assets WHERE id = ?1", params![id])?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_balance_snapshot(
        &self,
        account_id: Option<i64>,
        manual_asset_id: Option<i64>,
        date: NaiveDate,
        balance_cents: i64,
        source: &str,
        contribution_cents: Option<i64>,
        market_change_cents: Option<i64>,
    ) -> Result<i64> {
        let date_s = date.format("%Y-%m-%d").to_string();
        // Upsert snapshot for same entity + date + source
        let existing: Option<i64> = if let Some(aid) = account_id {
            self.conn
                .query_row(
                    "SELECT id FROM balance_snapshots WHERE account_id = ?1 AND date = ?2 AND source = ?3",
                    params![aid, date_s, source],
                    |r| r.get(0),
                )
                .optional()?
        } else if let Some(mid) = manual_asset_id {
            self.conn
                .query_row(
                    "SELECT id FROM balance_snapshots WHERE manual_asset_id = ?1 AND date = ?2 AND source = ?3",
                    params![mid, date_s, source],
                    |r| r.get(0),
                )
                .optional()?
        } else {
            return Err(FinanceError::Validation(
                "Balance snapshot requires either account_id or manual_asset_id".into(),
            ));
        };

        if let Some(id) = existing {
            self.conn.execute(
                "UPDATE balance_snapshots
                 SET balance_cents = ?1, contribution_cents = ?2, market_change_cents = ?3
                 WHERE id = ?4",
                params![balance_cents, contribution_cents, market_change_cents, id],
            )?;
            Ok(id)
        } else {
            self.conn.execute(
                "INSERT INTO balance_snapshots (
                    account_id, manual_asset_id, date, balance_cents, source,
                    contribution_cents, market_change_cents
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    account_id,
                    manual_asset_id,
                    date_s,
                    balance_cents,
                    source,
                    contribution_cents,
                    market_change_cents
                ],
            )?;
            Ok(self.conn.last_insert_rowid())
        }
    }

    pub fn list_balance_snapshots(&self) -> Result<Vec<BalanceSnapshot>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, account_id, manual_asset_id, date, balance_cents, source,
                    contribution_cents, market_change_cents
             FROM balance_snapshots ORDER BY date ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let ds: String = r.get(3)?;
            Ok(BalanceSnapshot {
                id: r.get(0)?,
                account_id: r.get(1)?,
                manual_asset_id: r.get(2)?,
                date: NaiveDate::parse_from_str(&ds, "%Y-%m-%d")
                    .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2000, 1, 1).unwrap()),
                balance_cents: r.get(4)?,
                source: r.get(5)?,
                contribution_cents: r.get(6)?,
                market_change_cents: r.get(7)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    // -------------------------------------------------------------------------
    // Goals, Budgets & Recommendations
    // -------------------------------------------------------------------------

    pub fn upsert_goal(&self, goal: &Goal) -> Result<i64> {
        let assumptions_json = serde_json::to_string(&goal.assumptions)?;
        let date_s = goal.target_date.format("%Y-%m-%d").to_string();
        if goal.id > 0 {
            self.conn.execute(
                "UPDATE goals
                 SET name = ?1, target_cents = ?2, target_date = ?3,
                     monthly_contribution_cents = ?4, assumptions = ?5
                 WHERE id = ?6",
                params![
                    goal.name,
                    goal.target_cents,
                    date_s,
                    goal.monthly_contribution_cents,
                    assumptions_json,
                    goal.id
                ],
            )?;
            Ok(goal.id)
        } else {
            self.conn.execute(
                "INSERT INTO goals (name, target_cents, target_date, monthly_contribution_cents, assumptions)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    goal.name,
                    goal.target_cents,
                    date_s,
                    goal.monthly_contribution_cents,
                    assumptions_json
                ],
            )?;
            Ok(self.conn.last_insert_rowid())
        }
    }

    pub fn list_goals(&self) -> Result<Vec<Goal>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, target_cents, target_date, monthly_contribution_cents, assumptions
             FROM goals ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let ds: String = r.get(3)?;
            let aj: String = r.get(5)?;
            Ok(Goal {
                id: r.get(0)?,
                name: r.get(1)?,
                target_cents: r.get(2)?,
                target_date: NaiveDate::parse_from_str(&ds, "%Y-%m-%d")
                    .unwrap_or_else(|_| NaiveDate::from_ymd_opt(2030, 1, 1).unwrap()),
                monthly_contribution_cents: r.get(4)?,
                assumptions: serde_json::from_str(&aj).unwrap_or_default(),
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn save_recommendation(
        &self,
        goal_id: Option<i64>,
        model: &str,
        prompt_hash: &str,
        text: &str,
        inputs_json: &str,
        status: &str,
    ) -> Result<i64> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO recommendations (goal_id, created_at, model, prompt_hash, text, inputs, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![goal_id, now, model, prompt_hash, text, inputs_json, status],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn list_recommendations(&self, goal_id: Option<i64>) -> Result<Vec<Recommendation>> {
        let mut recs = Vec::new();
        let (sql, p): (&str, Vec<i64>) = match goal_id {
            Some(gid) => (
                "SELECT id, goal_id, created_at, model, prompt_hash, text, inputs, status
                 FROM recommendations WHERE goal_id = ?1 ORDER BY id DESC LIMIT 20",
                vec![gid],
            ),
            None => (
                "SELECT id, goal_id, created_at, model, prompt_hash, text, inputs, status
                 FROM recommendations ORDER BY id DESC LIMIT 20",
                vec![],
            ),
        };
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(p.iter()), |r| {
            let ts: String = r.get(2)?;
            Ok(Recommendation {
                id: r.get(0)?,
                goal_id: r.get(1)?,
                created_at: DateTime::parse_from_rfc3339(&ts)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                model: r.get(3)?,
                prompt_hash: r.get(4)?,
                text: r.get(5)?,
                inputs_json: r.get(6)?,
                status: r.get(7)?,
            })
        })?;
        for row in rows {
            recs.push(row?);
        }
        Ok(recs)
    }

    /// One monthly budget per category. Upserts on `category_id`.
    pub fn upsert_budget(&self, category_id: i64, monthly_cents: i64) -> Result<i64> {
        if monthly_cents <= 0 {
            return Err(FinanceError::Validation(
                "Budget amount must be greater than zero".into(),
            ));
        }
        let before: Option<i64> = self
            .conn
            .query_row(
                "SELECT monthly_cents FROM budgets WHERE category_id = ?1",
                params![category_id],
                |r| r.get(0),
            )
            .optional()?;
        self.conn.execute(
            "INSERT INTO budgets (category_id, monthly_cents) VALUES (?1, ?2)
             ON CONFLICT(category_id) DO UPDATE SET monthly_cents = excluded.monthly_cents",
            params![category_id, monthly_cents],
        )?;
        let id: i64 = self.conn.query_row(
            "SELECT id FROM budgets WHERE category_id = ?1",
            params![category_id],
            |r| r.get(0),
        )?;
        self.log_audit(
            "upsert_budget",
            &format!("budget:{}", id),
            before.map(|c| c.to_string()).as_deref(),
            Some(&monthly_cents.to_string()),
        )?;
        Ok(id)
    }

    pub fn delete_budget(&self, category_id: i64) -> Result<()> {
        let before: Option<i64> = self
            .conn
            .query_row(
                "SELECT monthly_cents FROM budgets WHERE category_id = ?1",
                params![category_id],
                |r| r.get(0),
            )
            .optional()?;
        self.conn.execute(
            "DELETE FROM budgets WHERE category_id = ?1",
            params![category_id],
        )?;
        if let Some(cents) = before {
            self.log_audit(
                "delete_budget",
                &format!("budget:{}", category_id),
                Some(&cents.to_string()),
                None,
            )?;
        }
        Ok(())
    }

    pub fn list_budgets(&self) -> Result<Vec<Budget>> {
        let display = self.category_display_map()?;
        let mut stmt = self
            .conn
            .prepare("SELECT id, category_id, monthly_cents FROM budgets ORDER BY category_id")?;
        let rows = stmt.query_map([], |r| {
            let category_id: i64 = r.get(1)?;
            Ok(Budget {
                id: r.get(0)?,
                category_id,
                category_name: display
                    .get(&category_id)
                    .cloned()
                    .unwrap_or_else(|| "Unknown".to_string()),
                monthly_cents: r.get(2)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    // -------------------------------------------------------------------------
    // Audit Log & Undo
    // -------------------------------------------------------------------------

    pub fn log_audit(
        &self,
        action: &str,
        entity: &str,
        before: Option<&str>,
        after: Option<&str>,
    ) -> Result<()> {
        let now = Utc::now().to_rfc3339();
        self.conn.execute(
            "INSERT INTO audit_log (at, action, entity, before, after)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![now, action, entity, before, after],
        )?;
        Ok(())
    }

    pub fn list_audit_log(&self, limit: usize) -> Result<Vec<AuditEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, at, action, entity, before, after
             FROM audit_log ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            let ts: String = r.get(1)?;
            Ok(AuditEntry {
                id: r.get(0)?,
                at: DateTime::parse_from_rfc3339(&ts)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
                action: r.get(2)?,
                entity: r.get(3)?,
                before: r.get(4)?,
                after: r.get(5)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    /// Undo the most recent reversible transaction category edit recorded in `audit_log`.
    pub fn undo_last_category_edit(&self) -> Result<Option<String>> {
        let entry: Option<(i64, String, Option<String>)> = self
            .conn
            .query_row(
                "SELECT id, entity, before FROM audit_log
                 WHERE action = 'update_category' AND EXISTS (
                     SELECT 1 FROM transactions t WHERE entity = 'transaction:' || t.id
                 )
                 ORDER BY id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;

        let Some((audit_id, entity, before_json)) = entry else {
            return Ok(None);
        };
        let txn_id: i64 = entity
            .strip_prefix("transaction:")
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| FinanceError::Validation(format!("Invalid audit entity {}", entity)))?;
        let prev_cat: Option<i64> = before_json
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(None);

        self.conn.execute(
            "UPDATE transactions SET category_id = ?1, category_source = 'user' WHERE id = ?2",
            params![prev_cat, txn_id],
        )?;
        self.conn
            .execute("DELETE FROM audit_log WHERE id = ?1", params![audit_id])?;
        Ok(Some(format!("Reverted transaction #{} category", txn_id)))
    }

    // -------------------------------------------------------------------------
    // Export & Encrypted Backup / Restore
    // -------------------------------------------------------------------------

    /// Export the entire normalized ledger to a CSV file.
    pub fn export_ledger_csv(&self, out_path: &Path) -> Result<usize> {
        let txns = self.query_transactions(&TransactionFilter::default())?;
        let mut wtr = csv::Writer::from_path(out_path)?;
        wtr.write_record([
            "id",
            "txn_date",
            "post_date",
            "account",
            "merchant",
            "category",
            "category_kind",
            "amount_cad",
            "amount_cents",
            "category_source",
            "confidence",
            "transfer_group_id",
            "is_one_off",
            "reference",
            "raw_description",
            "statement_file",
            "source_page",
            "source_line",
            "notes",
        ])?;

        for row in &txns {
            let t = &row.txn;
            wtr.write_record([
                t.id.to_string(),
                t.txn_date.format("%Y-%m-%d").to_string(),
                t.post_date
                    .map(|d| d.format("%Y-%m-%d").to_string())
                    .unwrap_or_default(),
                csv_text_cell(&row.account_label),
                csv_text_cell(row.merchant_name.as_deref().unwrap_or_default()),
                csv_text_cell(row.category_name.as_deref().unwrap_or_default()),
                row.category_kind
                    .map(|k| k.as_str().to_string())
                    .unwrap_or_default(),
                format!("{:.2}", t.amount_cents as f64 / 100.0),
                t.amount_cents.to_string(),
                t.category_source.as_str().to_string(),
                format!("{:.2}", t.confidence),
                t.transfer_group_id.clone().unwrap_or_default(),
                t.is_one_off.to_string(),
                csv_text_cell(t.reference.as_deref().unwrap_or_default()),
                csv_text_cell(&t.raw_description),
                csv_text_cell(row.statement_filename.as_deref().unwrap_or_default()),
                t.source_page.map(|v| v.to_string()).unwrap_or_default(),
                t.source_line.map(|v| v.to_string()).unwrap_or_default(),
                csv_text_cell(t.notes.as_deref().unwrap_or_default()),
            ])?;
        }
        wtr.flush()?;
        Ok(txns.len())
    }

    /// Create an authenticated ChaCha20-Poly1305 encrypted backup of the SQLite database using a passphrase.
    pub fn export_encrypted_backup(&self, dest_path: &Path, passphrase: &str) -> Result<usize> {
        if passphrase.len() < 6 {
            return Err(FinanceError::Validation(
                "Backup passphrase must be at least 6 characters".into(),
            ));
        }
        let raw = {
            let dir = private_backup_dir(&std::env::temp_dir())?;
            let snapshot = tempfile::NamedTempFile::new_in(dir.path())?;
            {
                let mut dst = Connection::open(snapshot.path())?;
                let backup = rusqlite::backup::Backup::new(&self.conn, &mut dst)?;
                backup.run_to_completion(100, std::time::Duration::from_millis(5), None)?;
            }
            std::fs::read(snapshot.path())?
        };

        let encrypted = encrypt_with_passphrase(passphrase, &raw)?;
        let parent = backup_parent(dest_path);
        std::fs::create_dir_all(parent)?;
        // Write-then-rename so a failed export cannot truncate an existing good backup.
        let mut output = tempfile::NamedTempFile::new_in(parent)?;
        std::io::Write::write_all(&mut output, &encrypted)?;
        output.persist(dest_path).map_err(|e| e.error)?;
        Ok(encrypted.len())
    }

    /// Verify and restore an encrypted backup to `target_db_path`, returning the transaction count.
    pub fn restore_encrypted_backup(
        backup_path: &Path,
        passphrase: &str,
        target_db_path: &Path,
    ) -> Result<usize> {
        let encrypted = std::fs::read(backup_path)?;
        let raw = decrypt_with_passphrase(passphrase, &encrypted)?;
        if !raw.starts_with(b"SQLite format 3\0") {
            return Err(FinanceError::Crypto(
                "Decrypted backup is not a valid SQLite database".into(),
            ));
        }
        let parent = backup_parent(target_db_path);
        std::fs::create_dir_all(parent)?;
        // Restore into a sibling file and verify it before touching `target_db_path`, so a
        // damaged or incompatible backup can never destroy an existing ledger.
        let staging_dir = private_backup_dir(parent)?;
        let mut staging = tempfile::NamedTempFile::new_in(staging_dir.path())?;
        std::io::Write::write_all(&mut staging, &raw)?;
        let count: i64 = {
            let restored = Database::open(staging.path(), None)?;
            let integrity: String = restored
                .conn
                .query_row("PRAGMA quick_check", [], |r| r.get(0))?;
            if integrity != "ok" {
                return Err(FinanceError::Crypto(format!(
                    "Restored backup failed SQLite integrity check: {}",
                    integrity
                )));
            }
            let count: i64 =
                restored
                    .conn
                    .query_row("SELECT COUNT(*) FROM transactions", [], |r| r.get(0))?;
            restored
                .conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
            count
        };
        staging.persist(target_db_path).map_err(|e| e.error)?;
        // A stale WAL from the replaced database must not be replayed onto the restored one.
        for suffix in ["-wal", "-shm", "-journal"] {
            let side = sibling_path(target_db_path, suffix);
            if side.exists() {
                std::fs::remove_file(&side)?;
            }
        }
        Ok(count as usize)
    }
}

fn sibling_path(path: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    name.into()
}

fn backup_parent(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

pub(crate) fn private_backup_dir(parent: &Path) -> std::io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.prefix("tally-backup-").tempdir_in(parent)
}

/// Neutralise spreadsheet formula injection in free-text CSV cells.
fn csv_text_cell(value: &str) -> String {
    if value.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{}", value)
    } else {
        value.to_string()
    }
}

pub fn encode_f32_blob(vec: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vec.len() * 4);
    for f in vec {
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

pub fn decode_f32_blob(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_seeds_categories_and_rules_and_backup_restores() {
        let db = Database::open_in_memory().unwrap();
        let cats = db.list_categories().unwrap();
        assert!(cats.len() >= 35);
        let rules = db.list_rules().unwrap();
        assert!(rules.len() >= 30);

        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        let inserted = db
            .insert_transaction_dedup(&NewTransaction {
                account_id: acc.id,
                statement_id: None,
                txn_date: NaiveDate::from_ymd_opt(2025, 6, 15).unwrap(),
                post_date: None,
                amount_cents: -1299,
                raw_description: "NETFLIX.COM".into(),
                clean_description: "Netflix".into(),
                merchant_id: None,
                category_id: None,
                category_source: CategorySource::Uncategorized,
                confidence: 0.0,
                transfer_group_id: None,
                fingerprint: "fp-test-1".into(),
                reference: Some("REF1".into()),
                fx_amount: None,
                fx_currency: None,
                source_page: Some(1),
                source_line: Some(2),
                merchant_city: Some("Vancouver".into()),
                merchant_province: Some("BC".into()),
                merchant_country: Some("CA".into()),
            })
            .unwrap();
        assert!(inserted.is_some());

        // Duplicate fingerprint skipped
        let dup = db
            .insert_transaction_dedup(&NewTransaction {
                account_id: acc.id,
                statement_id: None,
                txn_date: NaiveDate::from_ymd_opt(2025, 6, 15).unwrap(),
                post_date: None,
                amount_cents: -1299,
                raw_description: "NETFLIX.COM".into(),
                clean_description: "Netflix".into(),
                merchant_id: None,
                category_id: None,
                category_source: CategorySource::Uncategorized,
                confidence: 0.0,
                transfer_group_id: None,
                fingerprint: "fp-test-1".into(),
                reference: Some("REF1".into()),
                fx_amount: None,
                fx_currency: None,
                source_page: Some(1),
                source_line: Some(2),
                merchant_city: None,
                merchant_province: None,
                merchant_country: None,
            })
            .unwrap();
        assert!(dup.is_none());

        // Encrypted backup & restore roundtrip
        let tmp = tempfile::tempdir().unwrap();
        let enc_path = tmp.path().join("backup.tally.enc");
        let restored_path = tmp.path().join("restored.db");
        db.export_encrypted_backup(&enc_path, "super-secret-pass")
            .unwrap();
        let count =
            Database::restore_encrypted_backup(&enc_path, "super-secret-pass", &restored_path)
                .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn migration_v2_migrates_existing_v1_db_and_preserves_user_rules() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();

        // Apply only Migration #1 to simulate an existing v1 user DB.
        schema::migrations().to_version(&mut conn, 1).unwrap();

        // Seed v1 categories including old Food > Alcohol and Entertainment parent.
        conn.execute(
            "INSERT INTO categories (parent_id, name, kind) VALUES (NULL, 'Food', 'discretionary')",
            [],
        )
        .unwrap();
        let food_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO categories (parent_id, name, kind) VALUES (?1, 'Alcohol', 'discretionary')",
            params![food_id],
        )
        .unwrap();
        let old_alc_id = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO categories (parent_id, name, kind) VALUES (?1, 'Restaurants', 'discretionary')",
            params![food_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO categories (parent_id, name, kind) VALUES (NULL, 'Entertainment', 'discretionary')",
            [],
        )
        .unwrap();

        // Insert a builtin liquor rule and a user rule both pointing at Food > Alcohol.
        conn.execute(
            "INSERT INTO rules (pattern, match_type, category_id, priority, created_from, enabled)
             VALUES ('BC LIQUOR', 'contains', ?1, 40, 'builtin', 1)",
            params![old_alc_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rules (pattern, match_type, category_id, priority, created_from, enabled)
             VALUES ('MY CUSTOM WINE CLUB', 'contains', ?1, 120, 'user', 1)",
            params![old_alc_id],
        )
        .unwrap();

        // Now upgrade to latest (Migration #2).
        schema::migrations().to_latest(&mut conn).unwrap();
        seed::ensure_post_migration_rules(&conn).unwrap();

        // Entertainment > Alcohol & Cannabis should exist.
        let new_alc_id: i64 = conn
            .query_row(
                "SELECT c.id FROM categories c INNER JOIN categories p ON p.id = c.parent_id
                 WHERE p.name = 'Entertainment' AND c.name = 'Alcohol & Cannabis'",
                [],
                |r| r.get(0),
            )
            .unwrap();

        // Built-in BC LIQUOR rule should have moved to Entertainment > Alcohol & Cannabis.
        let bc_liquor_cat: i64 = conn
            .query_row(
                "SELECT category_id FROM rules WHERE pattern = 'BC LIQUOR'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(bc_liquor_cat, new_alc_id);

        // User-created rule must remain untouched!
        let custom_rule_cat: i64 = conn
            .query_row(
                "SELECT category_id FROM rules WHERE pattern = 'MY CUSTOM WINE CLUB'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(custom_rule_cat, old_alc_id);

        // Expanded built-in rules should be present.
        let cannabis_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM rules WHERE pattern = 'BC CANNABIS' AND category_id = ?1",
                params![new_alc_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cannabis_count, 1);

        // llm_learning_examples table should exist.
        let ex_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM llm_learning_examples", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(ex_count, 0);
    }

    #[test]
    fn budgets_upsert_list_delete_and_validate() {
        let db = Database::open_in_memory().unwrap();
        let groceries = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap()
            .id;
        let dining = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap()
            .id;

        assert!(db.upsert_budget(groceries, 0).is_err());
        assert!(db.upsert_budget(groceries, -500).is_err());

        let id = db.upsert_budget(groceries, 40_000).unwrap();
        db.upsert_budget(dining, 15_000).unwrap();
        // Upsert on the same category replaces the amount, no duplicate row.
        let id2 = db.upsert_budget(groceries, 45_000).unwrap();
        assert_eq!(id, id2);

        let budgets = db.list_budgets().unwrap();
        assert_eq!(budgets.len(), 2);
        let g = budgets.iter().find(|b| b.category_id == groceries).unwrap();
        assert_eq!(g.monthly_cents, 45_000);
        assert_eq!(g.category_name, "Food > Groceries");

        db.delete_budget(groceries).unwrap();
        let budgets = db.list_budgets().unwrap();
        assert_eq!(budgets.len(), 1);
        assert_eq!(budgets[0].category_id, dining);

        // Deleting the category cascades its budget away.
        let kids = db
            .create_category(Some(dining), "Test Child", CategoryKind::Discretionary)
            .unwrap();
        db.upsert_budget(kids, 9_900).unwrap();
        db.conn()
            .execute("DELETE FROM categories WHERE id = ?1", params![kids])
            .unwrap();
        assert!(db
            .list_budgets()
            .unwrap()
            .iter()
            .all(|b| b.category_id != kids));
    }

    #[test]
    fn migration_v3_converts_legacy_monthly_budgets() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();

        // Apply migrations 1+2 to simulate an existing pre-budgets user DB.
        schema::migrations().to_version(&mut conn, 2).unwrap();
        conn.execute(
            "INSERT INTO categories (parent_id, name, kind) VALUES (NULL, 'Food', 'discretionary')",
            [],
        )
        .unwrap();
        let food_id = conn.last_insert_rowid();
        // Legacy per-month rows: latest month wins, non-positive rows dropped.
        conn.execute(
            "INSERT INTO budgets (category_id, month, limit_cents) VALUES (?1, '2025-08', 30000)",
            params![food_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO budgets (category_id, month, limit_cents) VALUES (?1, '2025-10', 45000)",
            params![food_id],
        )
        .unwrap();

        schema::migrations().to_latest(&mut conn).unwrap();

        // New shape: one row per category with the latest month's limit.
        let (cnt, cents): (i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), MAX(monthly_cents) FROM budgets",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((cnt, cents), (1, 45_000));
        // CHECK constraint present in the new schema.
        assert!(conn
            .execute(
                "INSERT INTO budgets (category_id, monthly_cents) VALUES (?1, 0)",
                params![food_id],
            )
            .is_err());
    }

    #[test]
    fn learning_examples_and_record_user_classification_work() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        let rest_cat = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();
        let groc_cat = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();

        let merch = db.upsert_merchant("Ramen Danbo", None).unwrap();
        let txn_id = db
            .insert_transaction_dedup(&NewTransaction {
                account_id: acc.id,
                statement_id: None,
                txn_date: NaiveDate::from_ymd_opt(2025, 6, 15).unwrap(),
                post_date: None,
                amount_cents: -2150,
                raw_description: "RAMEN DANBO VANCOUVER BC".into(),
                clean_description: "Ramen Danbo".into(),
                merchant_id: Some(merch.id),
                category_id: Some(groc_cat.id),
                category_source: CategorySource::Llm,
                confidence: 0.55,
                transfer_group_id: None,
                fingerprint: "fp-learn-1".into(),
                reference: None,
                fx_amount: None,
                fx_currency: None,
                source_page: None,
                source_line: None,
                merchant_city: Some("Vancouver".into()),
                merchant_province: Some("BC".into()),
                merchant_country: Some("CA".into()),
            })
            .unwrap()
            .unwrap();

        db.record_user_classification(txn_id, Some(rest_cat.id), "review_queue")
            .unwrap();

        let updated_txn = db.get_transaction(txn_id).unwrap().unwrap();
        assert_eq!(updated_txn.category_id, Some(rest_cat.id));
        assert_eq!(updated_txn.category_source, CategorySource::User);
        assert!(!updated_txn.needs_review);
        assert_eq!(updated_txn.confidence, 1.0);

        let updated_merch = db.get_merchant(merch.id).unwrap().unwrap();
        assert_eq!(updated_merch.default_category_id, Some(rest_cat.id));

        assert_eq!(db.count_learning_examples().unwrap(), 1);
        let examples = db.list_learning_examples(10).unwrap();
        assert_eq!(examples.len(), 1);
        assert_eq!(examples[0].merchant_name, "Ramen Danbo");
        assert_eq!(examples[0].predicted_category_id, Some(groc_cat.id));
        assert_eq!(examples[0].corrected_category_id, rest_cat.id);
        assert_eq!(examples[0].source, "review_queue");

        // Re-recording for same merchant upserts cleanly (count stays 1).
        db.record_learning_example(
            "ramen danbo",
            "RAMEN DANBO ROBSON",
            "Ramen Danbo",
            -2300,
            None,
            rest_cat.id,
            "user_edit",
        )
        .unwrap();
        assert_eq!(db.count_learning_examples().unwrap(), 1);

        // apply_merchant_category_to_all also records a learning example for another merchant.
        let m2 = db.upsert_merchant("Marutama Ramen", None).unwrap();
        db.apply_merchant_category_to_all(m2.id, rest_cat.id, false)
            .unwrap();
        assert_eq!(db.count_learning_examples().unwrap(), 2);

        // Deletion works.
        db.delete_learning_example(examples[0].id).unwrap();
        assert_eq!(db.count_learning_examples().unwrap(), 1);
    }

    fn audit_txn(
        account_id: i64,
        statement_id: Option<i64>,
        fp: &str,
        desc: &str,
        cents: i64,
    ) -> NewTransaction {
        NewTransaction {
            account_id,
            statement_id,
            txn_date: NaiveDate::from_ymd_opt(2025, 3, 10).unwrap(),
            post_date: None,
            amount_cents: cents,
            raw_description: desc.into(),
            clean_description: desc.into(),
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
        }
    }

    #[test]
    fn search_treats_like_wildcards_literally() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("RBC", AccountType::Chequing, "0001", None, "CAD")
            .unwrap();
        db.insert_transaction_dedup(&audit_txn(acc.id, None, "fp-a", "SAVE 50% STORE", -100))
            .unwrap();
        db.insert_transaction_dedup(&audit_txn(acc.id, None, "fp-b", "PLAIN SHOP", -200))
            .unwrap();
        db.insert_transaction_dedup(&audit_txn(acc.id, None, "fp-c", "A_B MART", -300))
            .unwrap();
        let find = |q: &str| {
            db.query_transactions(&TransactionFilter {
                search: Some(q.into()),
                ..Default::default()
            })
            .unwrap()
            .len()
        };
        assert_eq!(find("%"), 1);
        assert_eq!(find("_"), 1);
        assert_eq!(find("50%"), 1);
        assert_eq!(find("shop"), 1);
    }

    #[test]
    fn delete_statement_removes_snapshot_and_unlinks_surviving_transfer_leg() {
        let db = Database::open_in_memory().unwrap();
        let cheq = db
            .upsert_account("RBC", AccountType::Chequing, "0001", None, "CAD")
            .unwrap();
        let sav = db
            .upsert_account("RBC", AccountType::Savings, "0002", None, "CAD")
            .unwrap();
        let d1 = NaiveDate::from_ymd_opt(2025, 3, 1).unwrap();
        let d2 = NaiveDate::from_ymd_opt(2025, 3, 31).unwrap();
        let st_cheq = db
            .insert_statement(
                cheq.id,
                "sha-cheq",
                d1,
                d2,
                Some(0),
                Some(-5000),
                true,
                "v1",
                "c.pdf",
                None,
            )
            .unwrap();
        let st_sav = db
            .insert_statement(
                sav.id,
                "sha-sav",
                d1,
                d2,
                Some(0),
                Some(5000),
                true,
                "v1",
                "s.pdf",
                None,
            )
            .unwrap();
        db.record_balance_snapshot(Some(cheq.id), None, d2, -5000, "statement", None, None)
            .unwrap();
        db.record_balance_snapshot(Some(sav.id), None, d2, 5000, "statement", None, None)
            .unwrap();
        let out_id = db
            .insert_transaction_dedup(&audit_txn(
                cheq.id,
                Some(st_cheq),
                "fp-out",
                "TRANSFER OUT",
                -5000,
            ))
            .unwrap()
            .unwrap();
        let in_id = db
            .insert_transaction_dedup(&audit_txn(
                sav.id,
                Some(st_sav),
                "fp-in",
                "TRANSFER IN",
                5000,
            ))
            .unwrap()
            .unwrap();
        db.set_transaction_transfer_group(out_id, Some("grp-1"))
            .unwrap();
        db.set_transaction_transfer_group(in_id, Some("grp-1"))
            .unwrap();

        db.delete_statement(st_cheq).unwrap();

        assert!(db.get_transaction(out_id).unwrap().is_none());
        let survivor = db.get_transaction(in_id).unwrap().unwrap();
        assert_eq!(survivor.transfer_group_id, None);
        let snaps = db.list_balance_snapshots().unwrap();
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].account_id, Some(sav.id));
        assert_eq!(db.list_statements().unwrap().len(), 1);
    }

    #[test]
    fn failed_split_update_keeps_existing_splits() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("RBC", AccountType::Chequing, "0001", None, "CAD")
            .unwrap();
        let id = db
            .insert_transaction_dedup(&audit_txn(acc.id, None, "fp-split", "MIXED BASKET", -1000))
            .unwrap()
            .unwrap();
        let cats = db.list_categories().unwrap();
        db.set_transaction_splits(id, &[(cats[0].id, -600, None), (cats[1].id, -400, None)])
            .unwrap();
        // Second leg references a category that does not exist -> FK failure after the delete.
        let res =
            db.set_transaction_splits(id, &[(cats[0].id, -500, None), (9_999_999, -500, None)]);
        assert!(res.is_err());
        let splits = db.get_transaction_splits(id).unwrap();
        assert_eq!(splits.len(), 2);
        assert_eq!(splits[0].amount_cents, -600);
    }

    #[test]
    fn deleted_builtin_rule_is_not_resurrected_on_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ledger.db");
        let rule_id = {
            let db = Database::open(&path, None).unwrap();
            let rule = db
                .list_rules()
                .unwrap()
                .into_iter()
                .find(|r| r.pattern == "BEST BUY" && r.created_from == "builtin")
                .expect("built-in BEST BUY rule seeded");
            db.delete_rule(rule.id).unwrap();
            rule.id
        };
        let db = Database::open(&path, None).unwrap();
        let rules = db.list_rules().unwrap();
        assert!(rules
            .iter()
            .all(|r| r.id != rule_id && r.pattern != "BEST BUY"));
        // Other built-in rules are still present.
        assert!(rules.iter().any(|r| r.pattern == "SEPHORA"));
    }

    #[test]
    fn csv_export_neutralises_formula_cells_but_keeps_amounts_numeric() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("RBC", AccountType::Chequing, "0001", None, "CAD")
            .unwrap();
        let id = db
            .insert_transaction_dedup(&audit_txn(
                acc.id,
                None,
                "fp-csv",
                "=HYPERLINK(\"http://x\",\"y\")",
                -1234,
            ))
            .unwrap()
            .unwrap();
        db.set_transaction_notes(id, Some("@SUM(A1)")).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("ledger.csv");
        assert_eq!(db.export_ledger_csv(&out).unwrap(), 1);
        let mut rdr = csv::Reader::from_path(&out).unwrap();
        let headers = rdr.headers().unwrap().clone();
        let rec = rdr.records().next().unwrap().unwrap();
        let col = |name: &str| rec[headers.iter().position(|h| h == name).unwrap()].to_string();
        assert_eq!(col("raw_description"), "'=HYPERLINK(\"http://x\",\"y\")");
        assert_eq!(col("notes"), "'@SUM(A1)");
        assert_eq!(col("amount_cad"), "-12.34");
        assert_eq!(col("amount_cents"), "-1234");
    }

    #[test]
    fn restore_never_damages_existing_target_and_clears_stale_wal() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("RBC", AccountType::Chequing, "0001", None, "CAD")
            .unwrap();
        db.insert_transaction_dedup(&audit_txn(acc.id, None, "fp-bk", "BACKED UP", -100))
            .unwrap();
        let enc = tmp.path().join("b.tally.enc");
        db.export_encrypted_backup(&enc, "passphrase-1").unwrap();
        assert!(!tmp.path().join("b.tally.enc.partial").exists());

        let target = tmp.path().join("live.db");
        std::fs::write(&target, b"existing ledger bytes").unwrap();

        // Wrong passphrase and corrupted archives leave the existing target untouched.
        assert!(Database::restore_encrypted_backup(&enc, "wrong-pass", &target).is_err());
        let mut corrupt = std::fs::read(&enc).unwrap();
        let mid = corrupt.len() / 2;
        corrupt[mid] ^= 0x01;
        let bad = tmp.path().join("bad.tally.enc");
        std::fs::write(&bad, &corrupt).unwrap();
        assert!(Database::restore_encrypted_backup(&bad, "passphrase-1", &target).is_err());
        // Authentic archive whose payload is not a usable database.
        let junk = tmp.path().join("junk.tally.enc");
        let mut payload = b"SQLite format 3\0".to_vec();
        payload.extend_from_slice(&[0xAB; 4096]);
        std::fs::write(
            &junk,
            encrypt_with_passphrase("passphrase-1", &payload).unwrap(),
        )
        .unwrap();
        assert!(Database::restore_encrypted_backup(&junk, "passphrase-1", &target).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"existing ledger bytes");
        assert!(!tmp.path().join("live.db.restoring").exists());

        // A stale WAL beside the target must not survive a successful restore.
        std::fs::write(tmp.path().join("live.db-wal"), b"stale wal").unwrap();
        let count = Database::restore_encrypted_backup(&enc, "passphrase-1", &target).unwrap();
        assert_eq!(count, 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                target.metadata().unwrap().permissions().mode() & 0o777,
                0o600
            );
            let scratch = private_backup_dir(tmp.path()).unwrap();
            assert_eq!(
                scratch.path().metadata().unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        assert!(!tmp.path().join("live.db.restoring").exists());
        let reopened = Database::open(&target, None).unwrap();
        let rows = reopened
            .query_transactions(&TransactionFilter::default())
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].txn.raw_description, "BACKED UP");
    }

    #[test]
    fn user_override_of_builtin_rule_survives_reopen() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("ledger.db");
        let fitness = {
            let db = Database::open(&path, None).unwrap();
            let fitness = db
                .find_category_by_path("Health > Fitness & Wellness")
                .unwrap()
                .unwrap()
                .id;
            assert!(db
                .list_rules()
                .unwrap()
                .iter()
                .any(|r| r.pattern == "DENTAL" && r.created_from == "builtin"));
            db.upsert_user_rule(
                "DENTAL",
                RuleMatchType::Contains,
                None,
                None,
                None,
                fitness,
                120,
                "user",
            )
            .unwrap();
            fitness
        };
        let db = Database::open(&path, None).unwrap();
        let rule = db
            .list_rules()
            .unwrap()
            .into_iter()
            .find(|r| r.pattern == "DENTAL")
            .expect("DENTAL rule kept");
        assert_eq!(rule.category_id, fitness);
        assert_eq!(rule.created_from, "user");
    }
}
