use crate::config::AppConfig;
use crate::crypto::{archive_source_file, sha256_hex, MasterKey};
use crate::db::{Database, NewTransaction, TransactionFilter};
use crate::error::{FinanceError, Result};
use crate::import::{
    all_parsers, collapse_whitespace, compute_fingerprint, normalize_desc_for_fingerprint,
    score_parsers, ParserInput, StatementParser,
};
use crate::models::{Account, AccountType, CategoryKind, CategorySource, TransactionView};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;
use uuid::Uuid;

/// Summary returned when a statement is successfully imported.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportSummary {
    pub statement_id: i64,
    pub account: Account,
    pub parser_name: String,
    pub parser_version: String,
    pub file_sha256: String,
    pub period_start: NaiveDate,
    pub period_end: NaiveDate,
    pub opening_cents: Option<i64>,
    pub closing_cents: Option<i64>,
    pub reconciled: bool,
    pub reconciliation_diff_cents: Option<i64>,
    pub total_parsed: usize,
    pub inserted_count: usize,
    pub skipped_duplicates: usize,
    pub linked_transfers: usize,
    pub inserted_txn_ids: Vec<i64>,
    pub warnings: Vec<String>,
    pub archived_path: Option<String>,
}

/// Outcome of attempting to ingest a statement file or byte buffer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ImportOutcome {
    SkippedDuplicateFile {
        sha256: String,
        statement_id: i64,
    },
    NeedsConfirmation {
        filename: String,
        file_sha256: String,
        candidates: Vec<(String, f32)>,
        account_required: bool,
    },
    Imported(Box<ImportSummary>),
}

type PersistedImport = (Account, Option<String>, i64, Vec<i64>, usize);

/// Read a file from disk and run the statement ingestion pipeline.
pub fn import_file(
    db: &Database,
    cfg: &AppConfig,
    key: Option<&MasterKey>,
    path: &Path,
    forced_parser: Option<&str>,
    forced_account_id: Option<i64>,
) -> Result<ImportOutcome> {
    import_file_with_options(db, cfg, key, path, forced_parser, forced_account_id, true)
}

/// Read a file from disk and run the statement ingestion pipeline with optional deferred transfer linking.
pub fn import_file_with_options(
    db: &Database,
    cfg: &AppConfig,
    key: Option<&MasterKey>,
    path: &Path,
    forced_parser: Option<&str>,
    forced_account_id: Option<i64>,
    run_transfer_link: bool,
) -> Result<ImportOutcome> {
    let bytes = read_statement_file(path, cfg.max_statement_bytes)?;
    let filename = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("statement")
        .to_string();
    import_bytes_with_options(
        db,
        cfg,
        key,
        &filename,
        &bytes,
        forced_parser,
        forced_account_id,
        run_transfer_link,
    )
}

/// Ingest an in-memory statement buffer through deduplication, detection, parsing,
/// encrypted archival, DB insertion, balance snapshotting, and internal transfer linking.
pub fn import_bytes(
    db: &Database,
    cfg: &AppConfig,
    key: Option<&MasterKey>,
    filename: &str,
    bytes: &[u8],
    forced_parser: Option<&str>,
    forced_account_id: Option<i64>,
) -> Result<ImportOutcome> {
    import_bytes_with_options(
        db,
        cfg,
        key,
        filename,
        bytes,
        forced_parser,
        forced_account_id,
        true,
    )
}

/// Ingest an in-memory statement buffer with control over whether internal transfer linking runs immediately.
#[allow(clippy::too_many_arguments)]
pub fn import_bytes_with_options(
    db: &Database,
    cfg: &AppConfig,
    key: Option<&MasterKey>,
    filename: &str,
    bytes: &[u8],
    forced_parser: Option<&str>,
    forced_account_id: Option<i64>,
    run_transfer_link: bool,
) -> Result<ImportOutcome> {
    validate_statement_size(bytes.len() as u64, cfg.max_statement_bytes)?;

    // 1. Check exact file SHA-256 duplicate
    let file_sha256 = sha256_hex(bytes);
    if let Some(statement_id) = db.statement_exists_by_sha256(&file_sha256)? {
        return Ok(ImportOutcome::SkippedDuplicateFile {
            sha256: file_sha256,
            statement_id,
        });
    }

    // 2. Pick forced parser or detect best parser (confidence >= 0.8 required without override)
    let input = ParserInput {
        filename: filename.to_string(),
        bytes: bytes.to_vec(),
        keep_full_addresses: cfg.keep_full_addresses,
        max_statement_bytes: cfg.max_statement_bytes,
        max_pdf_pages: cfg.max_pdf_pages,
    };

    let doc = if forced_parser.is_none() && super::pdf::has_pdf_header(bytes) {
        Some(super::pdf::extract_statement_pdf(&input)?)
    } else {
        None
    };
    let parser = select_parser(&input, forced_parser, doc.as_ref())?;
    let parser = match parser {
        ParserChoice::Selected(p) => p,
        ParserChoice::NeedsConfirmation(candidates) => {
            return Ok(ImportOutcome::NeedsConfirmation {
                filename: filename.to_string(),
                file_sha256,
                candidates,
                account_required: false,
            });
        }
    };

    // 3. Parse statement
    let parsed = match &doc {
        Some(doc) => parser.parse_pdf(&input, doc)?,
        None => parser.parse(&input)?,
    };
    if parsed.parser_name == "amex_csv"
        && parsed.account.last4 == "AMEX"
        && forced_account_id.is_none()
    {
        return Ok(ImportOutcome::NeedsConfirmation {
            filename: filename.to_string(),
            file_sha256,
            candidates: vec![(parsed.parser_name, parser.detect(&input))],
            account_required: true,
        });
    }

    // 4-8. Persist account, statement, deduplicated transactions, and closing balance snapshot atomically
    db.conn().execute_batch("SAVEPOINT lfm_import_sp;")?;
    let tx_res = (|| -> Result<PersistedImport> {
        // 4. Upsert or look up forced account
        let account = if let Some(acc_id) = forced_account_id {
            let account = db
                .get_account(acc_id)?
                .ok_or_else(|| FinanceError::NotFound(format!("Account {}", acc_id)))?;
            if parsed.parser_name == "amex_csv"
                && (account.institution != parsed.account.institution
                    || account.account_type != parsed.account.account_type)
            {
                return Err(FinanceError::Validation(
                    "Choose an Amex charge card account for this statement".into(),
                ));
            }
            account
        } else {
            db.upsert_account(
                &parsed.account.institution,
                parsed.account.account_type,
                &parsed.account.last4,
                None,
                &parsed.account.currency,
            )?
        };

        // 5. Archive encrypted original file if key is provided
        let archived_path = if let Some(k) = key {
            let p = archive_source_file(&cfg.archive_dir, k, &file_sha256, bytes)?;
            Some(p.to_string_lossy().into_owned())
        } else {
            None
        };

        let parser_ver = format!("{}:{}", parsed.parser_name, parsed.parser_version);
        let statement_id = db.insert_statement(
            account.id,
            &file_sha256,
            parsed.period_start,
            parsed.period_end,
            parsed.opening_cents,
            parsed.closing_cents,
            parsed.reconciled,
            &parser_ver,
            filename,
            archived_path.as_deref(),
        )?;

        let mut occurrence_counts: HashMap<(NaiveDate, i64, String), usize> = HashMap::new();
        let mut inserted_txn_ids = Vec::with_capacity(parsed.transactions.len());
        let mut skipped_duplicates = 0usize;

        for raw_txn in &parsed.transactions {
            let norm_desc = normalize_desc_for_fingerprint(&raw_txn.raw_description);
            let has_ref = raw_txn
                .reference
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .is_some();

            let occurrence = if has_ref {
                0
            } else {
                let occ_key = (raw_txn.txn_date, raw_txn.amount_cents, norm_desc.clone());
                let entry = occurrence_counts.entry(occ_key).or_insert(0);
                let current = *entry;
                *entry += 1;
                current
            };

            let fingerprint = compute_fingerprint(
                account.id,
                raw_txn.txn_date,
                raw_txn.amount_cents,
                &norm_desc,
                raw_txn.reference.as_deref(),
                occurrence,
            );

            let clean_description = collapse_whitespace(&raw_txn.raw_description);
            let new_txn = NewTransaction {
                account_id: account.id,
                statement_id: Some(statement_id),
                txn_date: raw_txn.txn_date,
                post_date: raw_txn.post_date,
                amount_cents: raw_txn.amount_cents,
                raw_description: raw_txn.raw_description.clone(),
                clean_description,
                merchant_id: None,
                category_id: None,
                category_source: CategorySource::Uncategorized,
                confidence: 0.0,
                transfer_group_id: None,
                fingerprint,
                reference: raw_txn.reference.clone(),
                fx_amount: raw_txn.fx_amount,
                fx_currency: raw_txn.fx_currency.clone(),
                source_page: raw_txn.source_page,
                source_line: raw_txn.source_line,
                merchant_city: raw_txn.merchant_city.clone(),
                merchant_province: raw_txn.merchant_province.clone(),
                merchant_country: raw_txn.merchant_country.clone(),
            };

            match db.insert_transaction_dedup(&new_txn)? {
                Some(id) => inserted_txn_ids.push(id),
                None => skipped_duplicates += 1,
            }
        }

        // 8. Record closing balance snapshot if closing_cents is present.
        // Card parsers report the amount owed as positive and a credit balance as negative.
        if let Some(closing) = parsed.closing_cents {
            db.record_balance_snapshot(
                Some(account.id),
                None,
                parsed.period_end,
                closing,
                "statement",
                None,
                None,
            )?;
        }

        db.log_audit(
            "import_statement",
            &format!("statement:{}", statement_id),
            None,
            Some(&format!(
                "file={}, parser={}, inserted={}, skipped={}",
                filename,
                parser_ver,
                inserted_txn_ids.len(),
                skipped_duplicates
            )),
        )?;

        Ok((
            account,
            archived_path,
            statement_id,
            inserted_txn_ids,
            skipped_duplicates,
        ))
    })();

    let (account, archived_path, statement_id, inserted_txn_ids, skipped_duplicates) = match tx_res
    {
        Ok(res) => {
            db.conn()
                .execute_batch("RELEASE SAVEPOINT lfm_import_sp;")?;
            res
        }
        Err(e) => {
            let _ = db.conn().execute_batch(
                "ROLLBACK TO SAVEPOINT lfm_import_sp; RELEASE SAVEPOINT lfm_import_sp;",
            );
            return Err(e);
        }
    };

    // 9. Optionally link matching opposite-sign internal transfers across user's own accounts
    let linked_transfers = if run_transfer_link {
        link_internal_transfers(db)?
    } else {
        0
    };

    // 10. Return structured summary
    Ok(ImportOutcome::Imported(Box::new(ImportSummary {
        statement_id,
        account,
        parser_name: parsed.parser_name,
        parser_version: parsed.parser_version,
        file_sha256,
        period_start: parsed.period_start,
        period_end: parsed.period_end,
        opening_cents: parsed.opening_cents,
        closing_cents: parsed.closing_cents,
        reconciled: parsed.reconciled,
        reconciliation_diff_cents: parsed.reconciliation_diff_cents,
        total_parsed: parsed.transactions.len(),
        inserted_count: inserted_txn_ids.len(),
        skipped_duplicates,
        linked_transfers,
        inserted_txn_ids,
        warnings: parsed.warnings,
        archived_path,
    })))
}

fn validate_statement_size(size_bytes: u64, max_bytes: u64) -> Result<()> {
    if size_bytes > max_bytes {
        return Err(FinanceError::Parse(format!(
            "Statement file size ({} bytes) exceeds configured limit ({} bytes).",
            size_bytes, max_bytes
        )));
    }
    Ok(())
}

fn read_statement_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(FinanceError::Validation(format!(
            "Statement path '{}' is not a regular file.",
            path.display()
        )));
    }
    validate_statement_size(metadata.len(), max_bytes)?;

    let file = std::fs::File::open(path)?;
    let mut limited = file.take(max_bytes.saturating_add(1));
    let capacity = metadata.len().min(usize::MAX as u64) as usize;
    let mut bytes = Vec::with_capacity(capacity);
    limited.read_to_end(&mut bytes)?;
    validate_statement_size(bytes.len() as u64, max_bytes)?;
    Ok(bytes)
}

enum ParserChoice {
    Selected(Box<dyn StatementParser>),
    NeedsConfirmation(Vec<(String, f32)>),
}

fn select_parser(
    input: &ParserInput,
    forced_parser: Option<&str>,
    doc: Option<&super::pdf::PdfDocumentData>,
) -> Result<ParserChoice> {
    if std::path::Path::new(&input.filename)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
    {
        super::pdf::validate_pdf_bytes(&input.bytes, input.max_statement_bytes)?;
    }
    if let Some(forced) = forced_parser {
        let p = all_parsers()
            .into_iter()
            .find(|p| p.name().eq_ignore_ascii_case(forced.trim()))
            .ok_or_else(|| {
                FinanceError::Validation(format!("Unknown statement parser '{}'", forced))
            })?;
        return Ok(ParserChoice::Selected(p));
    }

    let candidates = score_parsers(input, doc);
    let Some((best_name, best_score)) = candidates.first().cloned() else {
        return Err(FinanceError::Parse(
            "No statement parsers registered.".into(),
        ));
    };

    let close_runner_up = candidates
        .get(1)
        .is_some_and(|(_, score)| *score >= 0.8 && best_score - score < 0.05);
    if best_score < 0.8 || close_runner_up {
        return Ok(ParserChoice::NeedsConfirmation(candidates));
    }

    let parser = all_parsers()
        .into_iter()
        .find(|p| p.name() == best_name)
        .ok_or_else(|| FinanceError::Parse(format!("Parser '{}' missing", best_name)))?;

    Ok(ParserChoice::Selected(parser))
}

/// Match opposite-sign internal transfers / card payments across different user accounts
/// within ±3 days with equal absolute amount, assigning a shared UUID `transfer_group_id`
/// and setting category to the appropriate Transfer category if uncategorized.
///
/// Returns the number of matched transfer pairs linked.
pub fn link_internal_transfers(db: &Database) -> Result<usize> {
    let all_txns = db.query_transactions(&TransactionFilter::default())?;
    let candidates: Vec<&TransactionView> = all_txns
        .iter()
        .filter(|t| t.txn.transfer_group_id.is_none() && t.txn.amount_cents != 0)
        .collect();

    if candidates.len() < 2 {
        return Ok(0);
    }

    // Group candidate indices by absolute amount into (negative outflows, positive inflows).
    // Transactions with i64::MIN have no representable positive counterpart in i64 and are skipped.
    let mut buckets: HashMap<i64, (Vec<usize>, Vec<usize>)> = HashMap::new();
    for (idx, view) in candidates.iter().enumerate() {
        let amt = view.txn.amount_cents;
        let Some(abs_amt) = amt.checked_abs() else {
            continue;
        };
        let entry = buckets.entry(abs_amt).or_default();
        if amt < 0 {
            entry.0.push(idx);
        } else {
            entry.1.push(idx);
        }
    }

    #[derive(Debug, Clone)]
    struct PairCandidate {
        idx_a: usize,
        idx_b: usize,
        keyword_score: u8,
        date_diff: i64,
        txn_id_a: i64,
        txn_id_b: i64,
    }

    let accounts: HashMap<i64, Account> =
        db.list_accounts()?.into_iter().map(|a| (a.id, a)).collect();
    let account_types: Vec<_> = candidates
        .iter()
        .map(|v| accounts.get(&v.txn.account_id).map(|a| a.account_type))
        .collect();
    let dates = |idx: usize| {
        let txn = &candidates[idx].txn;
        std::iter::once(txn.txn_date).chain(txn.post_date.filter(|&date| date != txn.txn_date))
    };
    let mut pairs: Vec<PairCandidate> = Vec::new();
    let seven_days = chrono::Duration::days(7);

    for (outflows, inflows) in buckets.into_values() {
        if outflows.is_empty() || inflows.is_empty() {
            continue;
        }

        let outflow_sigs: Vec<(usize, bool)> = outflows
            .into_iter()
            .map(|idx| (idx, has_transfer_signal(candidates[idx])))
            .collect();
        let mut inflow_dates: Vec<_> = inflows
            .into_iter()
            .flat_map(|idx| {
                let signal = has_transfer_signal(candidates[idx]);
                dates(idx).map(move |date| (date, idx, signal))
            })
            .collect();

        inflow_dates.sort_unstable_by_key(|&(date, _, _)| date);

        for (neg_idx, neg_sig) in outflow_sigs {
            let neg_txn = candidates[neg_idx];
            let mut nearby = HashMap::new();
            for neg_date in dates(neg_idx) {
                let min_date = neg_date
                    .checked_sub_signed(seven_days)
                    .unwrap_or(NaiveDate::MIN);
                let max_date = neg_date
                    .checked_add_signed(seven_days)
                    .unwrap_or(NaiveDate::MAX);
                let start = inflow_dates.partition_point(|&(date, _, _)| date < min_date);
                for &(pos_date, pos_idx, pos_sig) in &inflow_dates[start..] {
                    if pos_date > max_date {
                        break;
                    }
                    let diff = (neg_date - pos_date).num_days().abs();
                    let best = nearby.entry((pos_idx, pos_sig)).or_insert(diff);
                    *best = (*best).min(diff);
                }
            }
            for ((pos_idx, pos_sig), date_diff) in nearby {
                let pos_txn = candidates[pos_idx];
                if neg_txn.txn.account_id == pos_txn.txn.account_id {
                    continue;
                }

                let neg_is_card = account_types[neg_idx].is_some_and(is_card);
                let pos_is_card = account_types[pos_idx].is_some_and(is_card);
                let max_diff = if neg_is_card || pos_is_card { 7 } else { 5 };
                if date_diff > max_diff {
                    continue;
                }

                if pos_is_card
                    && matches!(
                        account_types[neg_idx],
                        Some(AccountType::Chequing | AccountType::Savings)
                    )
                    && !has_card_payment_signal(neg_txn)
                    && !has_card_payment_signal(pos_txn)
                {
                    continue;
                }

                let keyword_score = (neg_sig as u8) + (pos_sig as u8);
                if keyword_score == 0 {
                    continue;
                }

                // Preserve original (idx_a < idx_b) ordering for identical tie-breaking semantics.
                let (idx_a, idx_b) = if neg_idx < pos_idx {
                    (neg_idx, pos_idx)
                } else {
                    (pos_idx, neg_idx)
                };

                pairs.push(PairCandidate {
                    idx_a,
                    idx_b,
                    keyword_score,
                    date_diff,
                    txn_id_a: candidates[idx_a].txn.id,
                    txn_id_b: candidates[idx_b].txn.id,
                });
            }
        }
    }

    if pairs.is_empty() {
        return Ok(0);
    }

    // Prefer pairs where both sides carry transfer/payment signals and closest transaction dates
    pairs.sort_by(|p1, p2| {
        p2.keyword_score
            .cmp(&p1.keyword_score)
            .then_with(|| p1.date_diff.cmp(&p2.date_diff))
            .then_with(|| p1.txn_id_a.cmp(&p2.txn_id_a))
            .then_with(|| p1.txn_id_b.cmp(&p2.txn_id_b))
    });

    let cc_payment_cat_id = db
        .find_category_by_path("Transfers > Credit Card Payment")?
        .map(|c| c.id);
    let etransfer_cat_id = db
        .find_category_by_path("Transfers > e-Transfer")?
        .map(|c| c.id);
    let acct_transfer_cat_id = match db.find_category_by_path("Transfers > Account Transfer")? {
        Some(c) => Some(c.id),
        None => db.find_category_by_path("Transfers")?.map(|c| c.id),
    };

    db.conn().execute_batch("SAVEPOINT lfm_link_transfers;")?;
    let link_res = (|| -> Result<usize> {
        let mut used_ids: HashSet<i64> = HashSet::new();
        let mut linked_pairs = 0usize;

        for pair in pairs {
            let a = candidates[pair.idx_a];
            let b = candidates[pair.idx_b];
            if used_ids.contains(&a.txn.id) || used_ids.contains(&b.txn.id) {
                continue;
            }
            used_ids.insert(a.txn.id);
            used_ids.insert(b.txn.id);

            let group_id = Uuid::new_v4().to_string();
            db.set_transaction_transfer_group(a.txn.id, Some(&group_id))?;
            db.set_transaction_transfer_group(b.txn.id, Some(&group_id))?;

            let target_cat = pick_transfer_category(
                a,
                b,
                &accounts,
                cc_payment_cat_id,
                etransfer_cat_id,
                acct_transfer_cat_id,
            );

            if let Some(cat_id) = target_cat {
                for leg in [a, b] {
                    if leg.txn.category_source != CategorySource::User
                        && leg.category_kind != Some(CategoryKind::Transfer)
                    {
                        db.update_transaction_category(
                            leg.txn.id,
                            Some(cat_id),
                            CategorySource::Rule,
                            0.98,
                            false,
                            None,
                        )?;
                    }
                }
            }

            linked_pairs += 1;
        }

        Ok(linked_pairs)
    })();

    match link_res {
        Ok(linked_pairs) => {
            db.conn()
                .execute_batch("RELEASE SAVEPOINT lfm_link_transfers;")?;
            Ok(linked_pairs)
        }
        Err(e) => {
            let _ = db.conn().execute_batch(
                "ROLLBACK TO SAVEPOINT lfm_link_transfers; RELEASE SAVEPOINT lfm_link_transfers;",
            );
            Err(e)
        }
    }
}

fn is_card(account_type: AccountType) -> bool {
    matches!(
        account_type,
        AccountType::CreditCard | AccountType::ChargeCard
    )
}

fn has_transfer_signal(v: &TransactionView) -> bool {
    if v.category_kind == Some(CategoryKind::Transfer) {
        return true;
    }
    let up = v.txn.raw_description.to_ascii_uppercase();
    const KEYWORDS: &[&str] = &[
        "FIND & SAVE",
        "FIND AND SAVE",
        "PAYMENT",
        "TRANSFER",
        "TFR",
        "E-TRANSFER",
        "ETRANSFER",
        "RBC",
        "AMEX",
        "AMERICAN EXPRESS",
        "ROYAL BANK",
        "VISA",
        "MASTERCARD",
        "CREDIT CARD",
        "BILL PYMT",
        "ONLINE BANKING",
        "AUTOMATIC PAYMENT",
        "AUTOPAY",
        "PAIEMENT",
        "VIREMENT",
        "MB-",
        "WWW",
        "TRF",
        "PYMT",
        "PMT",
        "BILL",
        "LOC PAY",
        "TD ",
        "BMO",
        "SCOTIA",
        "CIBC",
        "TANGERINE",
        "SIMPLII",
        "WEALTHSIMPLE",
        "EQ BANK",
        "KOHO",
        "ROGERS",
        "MBNA",
        "CAPITAL ONE",
        "TRIANGLE",
        "PC FINANCIAL",
        "PRE-AUTH",
        "E-TFR",
        "INTERAC",
        "SAVINGS",
        "CHEQUING",
        "CHECKING",
        "THANK YOU",
        "MC ",
        "CARD PAY",
    ];
    KEYWORDS.iter().any(|kw| up.contains(kw))
}

fn has_card_payment_signal(v: &TransactionView) -> bool {
    v.category_kind == Some(CategoryKind::Transfer)
        || crate::analytics::is_likely_unlinked_transfer(&v.txn.raw_description)
        || [
            "BILL PAYMENT",
            "CARD PAY",
            "VISA PAYMENT",
            "MASTERCARD PAYMENT",
            "PAIEMENT",
        ]
        .iter()
        .any(|marker| v.txn.raw_description.to_ascii_uppercase().contains(marker))
}

fn pick_transfer_category(
    a: &TransactionView,
    b: &TransactionView,
    accounts: &HashMap<i64, Account>,
    cc_payment_cat_id: Option<i64>,
    etransfer_cat_id: Option<i64>,
    acct_transfer_cat_id: Option<i64>,
) -> Option<i64> {
    let involves_card = [a.txn.account_id, b.txn.account_id].iter().any(|id| {
        accounts
            .get(id)
            .is_some_and(|acc| is_card(acc.account_type))
    });

    let combined_upper = format!(
        "{} {}",
        a.txn.raw_description.to_ascii_uppercase(),
        b.txn.raw_description.to_ascii_uppercase()
    );

    if involves_card
        || combined_upper.contains("CREDIT CARD")
        || combined_upper.contains("PAYMENT")
        || combined_upper.contains("AMEX")
        || combined_upper.contains("VISA")
        || combined_upper.contains("MASTERCARD")
    {
        return cc_payment_cat_id.or(acct_transfer_cat_id);
    }

    if combined_upper.contains("E-TRANSFER") || combined_upper.contains("ETRANSFER") {
        return etransfer_cat_id.or(acct_transfer_cat_id);
    }

    acct_transfer_cat_id
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::pdf::test_pdf_builder::build_test_pdf;

    fn test_config(dir: &Path) -> AppConfig {
        AppConfig::from_data_dir(dir.to_path_buf())
    }

    fn make_chequing_pdf() -> Vec<u8> {
        build_test_pdf(vec![vec![
            (50.0, 740.0, "RBC Royal Bank"),
            (50.0, 722.0, "RBC Day to Day Banking - Chequing"),
            (50.0, 704.0, "Account number: 01111-2223334"),
            (50.0, 686.0, "From Jun 1, 2024 to Jun 30, 2024"),
            (50.0, 665.0, "Your opening balance on Jun 1, 2024"),
            (490.0, 665.0, "$3,000.00"),
            (50.0, 648.0, "Your closing balance on Jun 30, 2024"),
            (490.0, 648.0, "$2,300.00"),
            (50.0, 610.0, "Date"),
            (110.0, 610.0, "Description"),
            (350.0, 610.0, "Withdrawals ($)"),
            (430.0, 610.0, "Deposits ($)"),
            (505.0, 610.0, "Balance ($)"),
            (50.0, 585.0, "10 Jun"),
            (110.0, 585.0, "FIND & SAVE TRANSFER TO SAVINGS"),
            (360.0, 585.0, "200.00"),
            (505.0, 585.0, "2,800.00"),
            (50.0, 565.0, "20 Jun"),
            (110.0, 565.0, "AMEX BILL PAYMENT"),
            (360.0, 565.0, "500.00"),
            (505.0, 565.0, "2,300.00"),
        ]])
    }

    fn make_savings_pdf() -> Vec<u8> {
        build_test_pdf(vec![vec![
            (50.0, 740.0, "RBC Royal Bank"),
            (50.0, 722.0, "RBC High Interest eSavings"),
            (50.0, 704.0, "Account number: 01111-9998887"),
            (50.0, 686.0, "From Jun 1, 2024 to Jun 30, 2024"),
            (50.0, 665.0, "Your opening balance on Jun 1, 2024"),
            (490.0, 665.0, "$1,000.00"),
            (50.0, 648.0, "Your closing balance on Jun 30, 2024"),
            (490.0, 648.0, "$1,200.00"),
            (50.0, 610.0, "Date"),
            (110.0, 610.0, "Description"),
            (350.0, 610.0, "Withdrawals ($)"),
            (430.0, 610.0, "Deposits ($)"),
            (505.0, 610.0, "Balance ($)"),
            (50.0, 585.0, "11 Jun"),
            (110.0, 585.0, "FIND & SAVE DEPOSIT"),
            (435.0, 585.0, "200.00"),
            (505.0, 585.0, "1,200.00"),
        ]])
    }

    #[test]
    fn pipeline_imports_archives_dedupes_snapshots_and_links_internal_transfers() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = test_config(tmp.path());
        cfg.ensure_dirs().unwrap();
        let key = MasterKey::generate();
        let db = Database::open_in_memory().unwrap();

        let chequing_pdf = make_chequing_pdf();
        let savings_pdf = make_savings_pdf();
        let amex_csv = "\
Date,Date Processed,Description,Amount,Foreign Spend Amount,Commission,Exchange Rate,Additional Information,Merchant,Address,City / Province,Postal Code,Country,Reference
15 Jun 2024,16 Jun 2024,GROCERY STORE,45.00,,,,,,,,CANADA,'320241670000100001'
21 Jun 2024,22 Jun 2024,PAYMENT RECEIVED - THANK YOU,-500.00,,,,,,,,,'320241720000200002'
";

        // 1. Import Chequing
        let out1 = import_bytes(
            &db,
            &cfg,
            Some(&key),
            "chequing_jun2024.pdf",
            &chequing_pdf,
            None,
            None,
        )
        .unwrap();
        let sum1 = match out1 {
            ImportOutcome::Imported(s) => s,
            other => panic!("unexpected outcome: {:?}", other),
        };
        assert!(sum1.reconciled);
        assert_eq!(sum1.inserted_count, 2);
        assert!(sum1.archived_path.is_some());
        assert!(Path::new(sum1.archived_path.as_ref().unwrap()).exists());

        // Duplicate exact file returns SkippedDuplicateFile
        let dup_out = import_bytes(
            &db,
            &cfg,
            Some(&key),
            "chequing_jun2024.pdf",
            &chequing_pdf,
            None,
            None,
        )
        .unwrap();
        assert!(matches!(
            dup_out,
            ImportOutcome::SkippedDuplicateFile { .. }
        ));

        // 2. Import Savings -> links Find & Save ($200) across Chequing <-> Savings
        let out2 = import_bytes(
            &db,
            &cfg,
            Some(&key),
            "savings_jun2024.pdf",
            &savings_pdf,
            None,
            None,
        )
        .unwrap();
        let sum2 = match out2 {
            ImportOutcome::Imported(s) => s,
            other => panic!("unexpected outcome: {:?}", other),
        };
        assert_eq!(sum2.linked_transfers, 1);

        // 3. Import Amex CSV -> links Amex Bill Payment ($500) across Chequing <-> Amex
        let out3 = import_bytes(
            &db,
            &cfg,
            Some(&key),
            "amex_1008.csv",
            amex_csv.as_bytes(),
            None,
            None,
        )
        .unwrap();
        let sum3 = match out3 {
            ImportOutcome::Imported(s) => s,
            other => panic!("unexpected outcome: {:?}", other),
        };
        assert_eq!(sum3.linked_transfers, 1);

        // Overlapping Amex CSV export deduplicates cleanly via Reference fingerprint
        let overlapping_amex_csv = "\
Date,Date Processed,Description,Amount,Foreign Spend Amount,Commission,Exchange Rate,Additional Information,Merchant,Address,City / Province,Postal Code,Country,Reference
21 Jun 2024,22 Jun 2024,PAYMENT RECEIVED - THANK YOU,-500.00,,,,,,,,,'320241720000200002'
25 Jun 2024,26 Jun 2024,COFFEE SHOP,5.50,,,,,,,,CANADA,'320241770000300003'
";
        let out4 = import_bytes(
            &db,
            &cfg,
            Some(&key),
            "amex_1008_overlap.csv",
            overlapping_amex_csv.as_bytes(),
            None,
            None,
        )
        .unwrap();
        let sum4 = match out4 {
            ImportOutcome::Imported(s) => s,
            other => panic!("unexpected outcome: {:?}", other),
        };
        assert_eq!(sum4.total_parsed, 2);
        assert_eq!(sum4.inserted_count, 1);
        assert_eq!(sum4.skipped_duplicates, 1);

        // Verify both internal transfers have shared transfer_group_id and Transfer category
        let txns = db
            .query_transactions(&TransactionFilter::default())
            .unwrap();
        let grouped: Vec<_> = txns
            .iter()
            .filter(|v| v.txn.transfer_group_id.is_some())
            .collect();
        assert_eq!(grouped.len(), 4);
        assert!(grouped
            .iter()
            .all(|v| v.category_kind == Some(CategoryKind::Transfer)));

        // Verify closing balance snapshots recorded
        let snaps = db.list_balance_snapshots().unwrap();
        assert_eq!(snaps.len(), 2);
    }

    #[test]
    fn import_file_rejects_oversized_statement_before_parsing() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = test_config(tmp.path());
        cfg.max_statement_bytes = 8;
        let db = Database::open_in_memory().unwrap();
        let path = tmp.path().join("oversized.csv");
        std::fs::write(&path, b"123456789").unwrap();

        let err = import_file(&db, &cfg, None, &path, None, None).unwrap_err();
        assert!(
            matches!(err, FinanceError::Parse(ref msg) if msg.contains("Statement file size")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn import_bytes_rejects_oversized_csv_before_detection() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = test_config(tmp.path());
        cfg.max_statement_bytes = 8;
        let db = Database::open_in_memory().unwrap();

        let err =
            import_bytes(&db, &cfg, None, "activity.csv", b"123456789", None, None).unwrap_err();
        assert!(
            matches!(err, FinanceError::Parse(ref msg) if msg.contains("Statement file size")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn statement_reader_rejects_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let err = read_statement_file(tmp.path(), 1024).unwrap_err();
        assert!(
            matches!(err, FinanceError::Validation(ref msg) if msg.contains("not a regular file")),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn unknown_format_returns_needs_confirmation_and_liability_snapshot_is_positive() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = test_config(tmp.path());
        let db = Database::open_in_memory().unwrap();

        let unknown_out = import_bytes(
            &db,
            &cfg,
            None,
            "random.txt",
            b"hello world, this is not a bank statement",
            None,
            None,
        )
        .unwrap();
        assert!(matches!(
            unknown_out,
            ImportOutcome::NeedsConfirmation { .. }
        ));

        // Liability closing balance snapshot stores abs()
        let cc_pdf = build_test_pdf(vec![vec![
            (50.0, 750.0, "RBC Avion Visa"),
            (50.0, 732.0, "4512 34** **** 5678"),
            (50.0, 714.0, "STATEMENT FROM MAY 1, 2024 TO MAY 31, 2024"),
            (430.0, 732.0, "Previous Balance"),
            (525.0, 732.0, "$0.00"),
            (430.0, 714.0, "New Balance"),
            (525.0, 714.0, "$120.00"),
            (42.0, 640.0, "TRANSACTION DATE"),
            (95.0, 640.0, "POSTING DATE"),
            (150.0, 640.0, "ACTIVITY DESCRIPTION"),
            (360.0, 640.0, "AMOUNT ($)"),
            (42.0, 600.0, "MAY 10"),
            (95.0, 600.0, "MAY 12"),
            (150.0, 600.0, "WHOLE FOODS"),
            (365.0, 600.0, "$120.00"),
        ]]);

        let cc_out = import_bytes(&db, &cfg, None, "visa.pdf", &cc_pdf, None, None).unwrap();
        let cc_sum = match cc_out {
            ImportOutcome::Imported(s) => s,
            other => panic!("unexpected: {:?}", other),
        };
        assert!(cc_sum.reconciled);
        let snaps = db.list_balance_snapshots().unwrap();
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].balance_cents, 12_000);
    }

    #[test]
    fn card_credit_balance_snapshot_keeps_its_sign() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = test_config(tmp.path());
        let db = Database::open_in_memory().unwrap();
        let cc_pdf = build_test_pdf(vec![vec![
            (50.0, 750.0, "RBC Avion Visa"),
            (50.0, 732.0, "4512 34** **** 5678"),
            (50.0, 714.0, "STATEMENT FROM MAY 1, 2024 TO MAY 31, 2024"),
            (430.0, 732.0, "Previous Balance"),
            (525.0, 732.0, "$0.00"),
            (430.0, 714.0, "New Balance"),
            (525.0, 714.0, "-$50.00"),
            (42.0, 640.0, "TRANSACTION DATE"),
            (95.0, 640.0, "POSTING DATE"),
            (150.0, 640.0, "ACTIVITY DESCRIPTION"),
            (360.0, 640.0, "AMOUNT ($)"),
            (42.0, 600.0, "MAY 10"),
            (95.0, 600.0, "MAY 12"),
            (150.0, 600.0, "PAYMENT - THANK YOU"),
            (365.0, 600.0, "-$50.00"),
        ]]);
        let out = import_bytes(&db, &cfg, None, "visa.pdf", &cc_pdf, None, None).unwrap();
        assert!(matches!(out, ImportOutcome::Imported(ref s) if s.reconciled));
        let snaps = db.list_balance_snapshots().unwrap();
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].balance_cents, -5_000);
    }

    #[test]
    fn failed_import_rolls_back_account_statement_and_transactions() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = test_config(tmp.path());
        let db = Database::open_in_memory().unwrap();
        db.conn()
            .execute_batch("ALTER TABLE balance_snapshots RENAME TO balance_snapshots_gone;")
            .unwrap();

        let pdf = make_chequing_pdf();
        assert!(import_bytes(&db, &cfg, None, "chequing_jun2024.pdf", &pdf, None, None).is_err());

        assert!(db.list_accounts().unwrap().is_empty());
        assert!(db
            .query_transactions(&TransactionFilter::default())
            .unwrap()
            .is_empty());
        assert!(db
            .statement_exists_by_sha256(&sha256_hex(&pdf))
            .unwrap()
            .is_none());
    }

    #[test]
    fn deferred_transfer_linking_via_import_bytes_with_options() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = test_config(tmp.path());
        let db = Database::open_in_memory().unwrap();

        let chequing_pdf = make_chequing_pdf();
        let savings_pdf = make_savings_pdf();

        let out1 = import_bytes_with_options(
            &db,
            &cfg,
            None,
            "chequing_jun2024.pdf",
            &chequing_pdf,
            None,
            None,
            false,
        )
        .unwrap();
        let sum1 = match out1 {
            ImportOutcome::Imported(s) => s,
            other => panic!("unexpected: {:?}", other),
        };
        assert_eq!(sum1.linked_transfers, 0);
        let expense = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();
        let outflow = db
            .query_transactions(&TransactionFilter::default())
            .unwrap()
            .into_iter()
            .find(|v| v.txn.raw_description.contains("FIND & SAVE"))
            .unwrap();
        db.update_transaction_category(
            outflow.txn.id,
            Some(expense.id),
            CategorySource::Rule,
            0.8,
            false,
            None,
        )
        .unwrap();

        let out2 = import_bytes_with_options(
            &db,
            &cfg,
            None,
            "savings_jun2024.pdf",
            &savings_pdf,
            None,
            None,
            false,
        )
        .unwrap();
        let sum2 = match out2 {
            ImportOutcome::Imported(s) => s,
            other => panic!("unexpected: {:?}", other),
        };
        assert_eq!(sum2.linked_transfers, 0);

        // Nothing linked yet because transfer linking was deferred.
        let before = db
            .query_transactions(&TransactionFilter::default())
            .unwrap();
        assert!(before.iter().all(|v| v.txn.transfer_group_id.is_none()));
        let inflow = before
            .iter()
            .find(|v| {
                v.txn.account_id != outflow.txn.account_id
                    && v.txn.amount_cents == -outflow.txn.amount_cents
            })
            .unwrap();
        db.update_transaction_category(
            inflow.txn.id,
            Some(expense.id),
            CategorySource::User,
            1.0,
            false,
            None,
        )
        .unwrap();

        // Running link_internal_transfers once links the deferred pair.
        assert_eq!(link_internal_transfers(&db).unwrap(), 1);
        assert_eq!(link_internal_transfers(&db).unwrap(), 0);
        let after = db
            .query_transactions(&TransactionFilter::default())
            .unwrap();
        let updated = after.iter().find(|v| v.txn.id == outflow.txn.id).unwrap();
        let preserved = after.iter().find(|v| v.txn.id == inflow.txn.id).unwrap();
        assert_eq!(updated.category_kind, Some(CategoryKind::Transfer));
        assert_eq!(preserved.txn.category_id, Some(expense.id));
        assert_eq!(preserved.txn.category_source, CategorySource::User);
        assert_eq!(
            updated.txn.transfer_group_id,
            preserved.txn.transfer_group_id
        );
    }

    fn insert_transfer_leg(
        db: &Database,
        account_id: i64,
        day: u32,
        posted_day: Option<u32>,
        amount: i64,
        description: &str,
    ) -> i64 {
        let date = |day| NaiveDate::from_ymd_opt(2025, 1, day).unwrap();
        db.insert_transaction_dedup(&NewTransaction {
            account_id,
            statement_id: None,
            txn_date: date(day),
            post_date: posted_day.map(date),
            raw_description: description.into(),
            clean_description: description.into(),
            amount_cents: amount,
            merchant_id: None,
            category_id: None,
            category_source: CategorySource::Uncategorized,
            confidence: 0.0,
            transfer_group_id: None,
            fingerprint: format!("{account_id}-{day}-{amount}"),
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
        .unwrap()
    }

    #[test]
    fn transfer_windows_use_the_closest_transaction_or_posting_dates() {
        let db = Database::open_in_memory().unwrap();
        let bank = db
            .upsert_account("Test Bank", AccountType::Chequing, "1000", None, "CAD")
            .unwrap();
        let savings = db
            .upsert_account("Test Bank", AccountType::Savings, "2000", None, "CAD")
            .unwrap();
        let card = db
            .upsert_account("Test Card", AccountType::CreditCard, "3000", None, "CAD")
            .unwrap();

        let cases = [
            (card.id, 6, None, None, true),         // Five days apart.
            (card.id, 9, None, None, false),        // Outside the card window.
            (card.id, 9, Some(17), Some(10), true), // Only posting dates bring these within seven days.
            (savings.id, 6, None, None, true),      // Five days is allowed for deposits.
            (savings.id, 7, None, None, false),     // Six days is not.
        ];
        let mut expected = Vec::new();
        for (i, (account, day, bank_post, other_post, should_link)) in cases.into_iter().enumerate()
        {
            let amount = 1000 + i as i64;
            let bank_leg =
                insert_transfer_leg(&db, bank.id, 1, bank_post, -amount, "MB-TRANSFER 123");
            let other_leg =
                insert_transfer_leg(&db, account, day, other_post, amount, "Confirmation");
            expected.push((bank_leg, other_leg, should_link));
        }
        assert_eq!(link_internal_transfers(&db).unwrap(), 3);
        let txns = db
            .query_transactions(&TransactionFilter::default())
            .unwrap();
        let group = |id| {
            &txns
                .iter()
                .find(|v| v.txn.id == id)
                .unwrap()
                .txn
                .transfer_group_id
        };
        for (a, b, should_link) in expected {
            assert_eq!(group(a).is_some(), should_link);
            assert_eq!(group(a), group(b));
        }
    }

    #[test]
    fn nearby_card_refund_and_debit_do_not_link_without_payment_evidence() {
        let db = Database::open_in_memory().unwrap();
        let bank = db
            .upsert_account("Test Bank", AccountType::Chequing, "1000", None, "CAD")
            .unwrap();
        let card = db
            .upsert_account("Test Card", AccountType::ChargeCard, "2000", None, "CAD")
            .unwrap();
        insert_transfer_leg(&db, bank.id, 1, None, -3000, "Grocery debit");
        insert_transfer_leg(&db, card.id, 4, None, 3000, "Coat return");
        insert_transfer_leg(&db, bank.id, 1, None, -3500, "RBC Grocery debit");
        insert_transfer_leg(&db, card.id, 4, None, 3500, "Coat return");
        insert_transfer_leg(&db, bank.id, 1, None, -4000, "Debit 234");
        insert_transfer_leg(&db, card.id, 5, None, 4000, "Credit 567");
        insert_transfer_leg(&db, card.id, 1, None, -5000, "Debit 345");
        insert_transfer_leg(&db, bank.id, 2, None, 5000, "Credit 678");

        assert_eq!(link_internal_transfers(&db).unwrap(), 0);
        let txns = db
            .query_transactions(&TransactionFilter::default())
            .unwrap();
        assert!(txns.iter().all(|v| v.txn.transfer_group_id.is_none()));
    }

    #[test]
    fn link_internal_transfers_handles_1000_plus_txns_accurately_and_quickly() {
        use std::time::Instant;

        let db = Database::open_in_memory().unwrap();
        let chequing = db
            .upsert_account("RBC", AccountType::Chequing, "1111", None, "CAD")
            .unwrap();
        let savings = db
            .upsert_account("RBC", AccountType::Savings, "2222", None, "CAD")
            .unwrap();
        let card = db
            .upsert_account("AMEX", AccountType::CreditCard, "3333", None, "CAD")
            .unwrap();

        let base_date = NaiveDate::from_ymd_opt(2022, 1, 1).unwrap();
        let expected_pairs = 100usize;

        // Bulk-insert 1,200+ synthetic transactions inside a savepoint for fast test setup.
        db.conn().execute_batch("SAVEPOINT test_seed;").unwrap();

        // 1) 1,000 non-transfer transactions across accounts (some with recurring amounts).
        for i in 0..1_000i64 {
            let acc_id = match i % 3 {
                0 => chequing.id,
                1 => savings.id,
                _ => card.id,
            };
            let txn_date = base_date + chrono::Duration::days(i % 700);
            // Distinct non-transfer spending/refunds; deliberately include opposite signs with NO transfer signal.
            let amount_cents = if i % 10 == 0 {
                1_500 + (i % 50) * 100
            } else {
                -(1_500 + (i % 50) * 100)
            };
            let desc = format!("LOCAL COFFEE ROASTERS #{}", i);
            let fp = compute_fingerprint(acc_id, txn_date, amount_cents, &desc, None, i as usize);
            db.insert_transaction_dedup(&NewTransaction {
                account_id: acc_id,
                statement_id: None,
                txn_date,
                post_date: Some(txn_date),
                amount_cents,
                raw_description: desc.clone(),
                clean_description: desc,
                merchant_id: None,
                category_id: None,
                category_source: CategorySource::Uncategorized,
                confidence: 0.0,
                transfer_group_id: None,
                fingerprint: fp,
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
        }

        // 2) 100 valid internal transfer pairs (200 transactions):
        //    - 50 Chequing <-> Savings transfers (repeating shared amounts to stress buckets)
        //    - 50 Chequing <-> Amex credit card payments (0..=3 day lag)
        for p in 0..expected_pairs {
            let d_out = base_date + chrono::Duration::days((p as i64) * 10);
            let lag = (p % 4) as i64; // 0, 1, 2, or 3 days
            let d_in = d_out + chrono::Duration::days(lag);
            // Reuse a small set of round transfer amounts so buckets contain many candidates!
            let amount = 25_000 + ((p % 5) as i64) * 5_000;

            let (in_acc, out_desc, in_desc) = if p % 2 == 0 {
                (
                    savings.id,
                    format!("FIND & SAVE TRANSFER OUT #{}", p),
                    format!("FIND & SAVE DEPOSIT IN #{}", p),
                )
            } else {
                (
                    card.id,
                    format!("AMEX BILL PAYMENT #{}", p),
                    format!("PAYMENT RECEIVED - THANK YOU #{}", p),
                )
            };

            let fp_out = compute_fingerprint(chequing.id, d_out, -amount, &out_desc, None, p);
            db.insert_transaction_dedup(&NewTransaction {
                account_id: chequing.id,
                statement_id: None,
                txn_date: d_out,
                post_date: Some(d_out),
                amount_cents: -amount,
                raw_description: out_desc.clone(),
                clean_description: out_desc,
                merchant_id: None,
                category_id: None,
                category_source: CategorySource::Uncategorized,
                confidence: 0.0,
                transfer_group_id: None,
                fingerprint: fp_out,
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

            let fp_in = compute_fingerprint(in_acc, d_in, amount, &in_desc, None, p);
            db.insert_transaction_dedup(&NewTransaction {
                account_id: in_acc,
                statement_id: None,
                txn_date: d_in,
                post_date: Some(d_in),
                amount_cents: amount,
                raw_description: in_desc.clone(),
                clean_description: in_desc,
                merchant_id: None,
                category_id: None,
                category_source: CategorySource::Uncategorized,
                confidence: 0.0,
                transfer_group_id: None,
                fingerprint: fp_in,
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
        }

        // 3) 40 negative controls: transfer signal + equal abs amount, but six days apart
        //    across deposit accounts, so none should link.
        for c in 0..20i64 {
            let d = NaiveDate::from_ymd_opt(2025, 1, 1).unwrap() + chrono::Duration::days(c * 14);
            let amt = 77_700 + c * 100;
            let later = d + chrono::Duration::days(6);
            let desc_out = format!("ONLINE BANKING TRANSFER OUT FAR #{}", c);
            let desc_in = format!("ONLINE BANKING TRANSFER IN FAR #{}", c);
            let fp1 = compute_fingerprint(chequing.id, d, -amt, &desc_out, None, c as usize);
            let fp2 = compute_fingerprint(savings.id, later, amt, &desc_in, None, c as usize);
            for (acc_id, dt, a, desc, fp) in [
                (chequing.id, d, -amt, desc_out, fp1),
                (savings.id, later, amt, desc_in, fp2),
            ] {
                db.insert_transaction_dedup(&NewTransaction {
                    account_id: acc_id,
                    statement_id: None,
                    txn_date: dt,
                    post_date: Some(dt),
                    amount_cents: a,
                    raw_description: desc.clone(),
                    clean_description: desc,
                    merchant_id: None,
                    category_id: None,
                    category_source: CategorySource::Uncategorized,
                    confidence: 0.0,
                    transfer_group_id: None,
                    fingerprint: fp,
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
            }
        }

        db.conn()
            .execute_batch("RELEASE SAVEPOINT test_seed;")
            .unwrap();

        let total_txns = db
            .query_transactions(&TransactionFilter::default())
            .unwrap()
            .len();
        assert_eq!(total_txns, 1_240);

        let started = Instant::now();
        let linked = link_internal_transfers(&db).unwrap();
        let elapsed = started.elapsed();

        assert_eq!(linked, expected_pairs);
        assert!(
            elapsed.as_secs_f64() < 2.0,
            "link_internal_transfers took too long on 1,240 txns: {:?}",
            elapsed
        );

        // Verify every transfer group has exactly 2 opposite-sign legs on different accounts within ±3 days
        // and assigned a Transfer category.
        let all = db
            .query_transactions(&TransactionFilter::default())
            .unwrap();
        let mut by_group: HashMap<String, Vec<&TransactionView>> = HashMap::new();
        for view in &all {
            if let Some(gid) = &view.txn.transfer_group_id {
                by_group.entry(gid.clone()).or_default().push(view);
            }
        }
        assert_eq!(by_group.len(), expected_pairs);
        for legs in by_group.values() {
            assert_eq!(legs.len(), 2);
            assert_ne!(legs[0].txn.account_id, legs[1].txn.account_id);
            assert_eq!(legs[0].txn.amount_cents, -legs[1].txn.amount_cents);
            assert!(
                (legs[0].txn.txn_date - legs[1].txn.txn_date)
                    .num_days()
                    .abs()
                    <= 3
            );
            assert_eq!(legs[0].category_kind, Some(CategoryKind::Transfer));
            assert_eq!(legs[1].category_kind, Some(CategoryKind::Transfer));
        }

        // Second invocation is a fast no-op.
        assert_eq!(link_internal_transfers(&db).unwrap(), 0);
    }
}
