pub mod advisor;
pub mod analytics;
pub mod categorize;
pub mod config;
pub mod crypto;
pub mod db;
pub mod error;
pub mod import;
pub mod mcp;
pub mod models;
pub mod ui;

use crate::categorize::{
    run_categorization_cascade, run_categorization_cascade_with_progress, CascadeStats,
};
use crate::config::AppConfig;
use crate::crypto::MasterKey;
use crate::db::Database;
use crate::error::Result;
use crate::import::pipeline::{
    import_bytes, import_file, import_file_with_options, link_internal_transfers, ImportOutcome,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Result of importing a statement and immediately running the categorization cascade on new rows.
#[derive(Debug, Clone)]
pub struct FullImportResult {
    pub outcome: ImportOutcome,
    pub cascade: Option<CascadeStats>,
    pub categorization_error: Option<String>,
}

/// High-level end-to-end import + categorization pipeline for a file on disk.
pub fn import_and_categorize_file(
    db: &Database,
    config: &AppConfig,
    key: Option<&MasterKey>,
    path: &Path,
    forced_parser: Option<&str>,
    forced_account_id: Option<i64>,
    use_ollama: bool,
) -> Result<FullImportResult> {
    let outcome = import_file(db, config, key, path, forced_parser, forced_account_id)?;
    Ok(categorize_import(db, config, outcome, use_ollama))
}

/// High-level end-to-end import + categorization pipeline for raw statement bytes.
#[allow(clippy::too_many_arguments)]
pub fn import_and_categorize_bytes(
    db: &Database,
    config: &AppConfig,
    key: Option<&MasterKey>,
    filename: &str,
    bytes: &[u8],
    forced_parser: Option<&str>,
    forced_account_id: Option<i64>,
    use_ollama: bool,
) -> Result<FullImportResult> {
    let outcome = import_bytes(
        db,
        config,
        key,
        filename,
        bytes,
        forced_parser,
        forced_account_id,
    )?;
    Ok(categorize_import(db, config, outcome, use_ollama))
}

fn categorize_import(
    db: &Database,
    config: &AppConfig,
    outcome: ImportOutcome,
    use_ollama: bool,
) -> FullImportResult {
    let (cascade, categorization_error) = match &outcome {
        ImportOutcome::Imported(summary) if !summary.inserted_txn_ids.is_empty() => {
            match run_categorization_cascade(
                db,
                config,
                Some(&summary.inserted_txn_ids),
                use_ollama,
            ) {
                Ok(stats) => (Some(stats), None),
                Err(error) => (None, Some(error.to_string())),
            }
        }
        _ => (None, None),
    };
    FullImportResult {
        outcome,
        cascade,
        categorization_error,
    }
}

/// Request entry describing a single statement file to ingest as part of a batch import.
#[derive(Debug, Clone)]
pub struct BatchFileRequest {
    pub path: PathBuf,
    pub forced_parser: Option<String>,
    pub forced_account_id: Option<i64>,
}

/// Progress and lifecycle events emitted by [`import_and_categorize_batch`].
#[derive(Debug, Clone)]
pub enum BatchImportEvent {
    Started {
        total_files: usize,
    },
    FileStarting {
        index: usize,
        total: usize,
        filename: String,
    },
    FileFinished {
        index: usize,
        total: usize,
        path: PathBuf,
        filename: String,
        outcome: std::result::Result<ImportOutcome, String>,
    },
    LinkingTransfers,
    TransfersLinked {
        linked_pairs: usize,
    },
    Categorizing {
        total_new_txns: usize,
    },
    CategorizationProgress {
        phase: String,
        current: usize,
        total: usize,
    },
    Finished(BatchImportSummary),
}

/// Aggregated summary of a batch import + transfer-linking + categorization run.
#[derive(Debug, Clone, Default)]
pub struct BatchImportSummary {
    pub total_files: usize,
    pub imported_files: usize,
    pub duplicate_files: usize,
    pub confirmation_needed: usize,
    pub error_files: usize,
    pub total_inserted_txns: usize,
    pub linked_transfers: usize,
    pub cascade: Option<CascadeStats>,
    pub categorization_error: Option<String>,
    pub cancelled: bool,
}

/// High-performance batch import pipeline designed for background UI threads and CLI bulk imports.
///
/// Imports every requested file with transfer linking deferred, streams per-file progress via
/// `on_event`, then runs internal transfer linking once and categorization cascade once across
/// all newly inserted transactions.
pub fn import_and_categorize_batch<F>(
    db: &Database,
    config: &AppConfig,
    key: Option<&MasterKey>,
    files: &[BatchFileRequest],
    use_ollama: bool,
    cancel_flag: Option<&AtomicBool>,
    mut on_event: F,
) -> Result<BatchImportSummary>
where
    F: FnMut(BatchImportEvent),
{
    let total_files = files.len();
    let mut summary = BatchImportSummary {
        total_files,
        ..Default::default()
    };

    on_event(BatchImportEvent::Started { total_files });

    let is_cancelled = || cancel_flag.is_some_and(|flag| flag.load(Ordering::Relaxed));
    let mut all_inserted_txn_ids: Vec<i64> = Vec::new();

    for (index, req) in files.iter().enumerate() {
        if is_cancelled() {
            summary.cancelled = true;
            break;
        }

        let filename = req
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("statement")
            .to_string();

        on_event(BatchImportEvent::FileStarting {
            index,
            total: total_files,
            filename: filename.clone(),
        });

        match import_file_with_options(
            db,
            config,
            key,
            &req.path,
            req.forced_parser.as_deref(),
            req.forced_account_id,
            false,
        ) {
            Ok(outcome) => {
                match &outcome {
                    ImportOutcome::Imported(imp) => {
                        summary.imported_files += 1;
                        summary.total_inserted_txns += imp.inserted_count;
                        all_inserted_txn_ids.extend_from_slice(&imp.inserted_txn_ids);
                    }
                    ImportOutcome::SkippedDuplicateFile { .. } => {
                        summary.duplicate_files += 1;
                    }
                    ImportOutcome::NeedsConfirmation { .. } => {
                        summary.confirmation_needed += 1;
                    }
                }
                on_event(BatchImportEvent::FileFinished {
                    index,
                    total: total_files,
                    path: req.path.clone(),
                    filename,
                    outcome: Ok(outcome),
                });
            }
            Err(err) => {
                summary.error_files += 1;
                on_event(BatchImportEvent::FileFinished {
                    index,
                    total: total_files,
                    path: req.path.clone(),
                    filename,
                    outcome: Err(err.to_string()),
                });
            }
        }
    }

    if !summary.cancelled && is_cancelled() {
        summary.cancelled = true;
    }

    if !all_inserted_txn_ids.is_empty() {
        on_event(BatchImportEvent::LinkingTransfers);
        let linked_pairs = link_internal_transfers(db)?;
        summary.linked_transfers = linked_pairs;
        on_event(BatchImportEvent::TransfersLinked { linked_pairs });
    }

    if !summary.cancelled && is_cancelled() {
        summary.cancelled = true;
    }

    if !all_inserted_txn_ids.is_empty() && !summary.cancelled {
        on_event(BatchImportEvent::Categorizing {
            total_new_txns: all_inserted_txn_ids.len(),
        });
        match run_categorization_cascade_with_progress(
            db,
            config,
            Some(&all_inserted_txn_ids),
            use_ollama,
            |p| {
                on_event(BatchImportEvent::CategorizationProgress {
                    phase: p.phase,
                    current: p.current,
                    total: p.total,
                });
            },
        ) {
            Ok(stats) => summary.cascade = Some(stats),
            Err(error) => summary.categorization_error = Some(error.to_string()),
        }
    }

    on_event(BatchImportEvent::Finished(summary.clone()));
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::TransactionFilter;
    use crate::import::pdf::test_pdf_builder::build_test_pdf;
    use crate::models::{CategoryKind, CategorySource};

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

    fn make_amex_csv() -> &'static str {
        "\
Date,Date Processed,Description,Amount,Foreign Spend Amount,Commission,Exchange Rate,Additional Information,Merchant,Address,City / Province,Postal Code,Country,Reference
15 Jun 2024,16 Jun 2024,STARBUCKS COFFEE #1234,6.75,,,,,,,,CANADA,'320241670000100001'
21 Jun 2024,22 Jun 2024,PAYMENT RECEIVED - THANK YOU,-500.00,,,,,,,,,'320241720000200002'
"
    }

    #[test]
    fn categorization_errors_preserve_single_and_batch_import_receipts() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = AppConfig::from_data_dir(tmp.path().to_path_buf());
        cfg.ai_backend = crate::config::AiBackendMode::Ollama;
        cfg.ollama_url = "not a URL".into();
        let path = tmp.path().join("amex_1008.csv");
        let csv = make_amex_csv()
            .lines()
            .take(2)
            .collect::<Vec<_>>()
            .join("\n")
            .replace("STARBUCKS COFFEE #1234", "QZXJ VQXJ #1234");
        std::fs::write(&path, csv).unwrap();

        let db = Database::open_in_memory().unwrap();
        let first = import_and_categorize_file(&db, &cfg, None, &path, None, None, true).unwrap();
        assert!(
            matches!(first.outcome, ImportOutcome::Imported(ref summary) if summary.inserted_count == 1)
        );
        assert!(first.cascade.is_none());
        assert!(first.categorization_error.is_some());
        assert_eq!(db.list_statements().unwrap().len(), 1);
        let duplicate =
            import_and_categorize_file(&db, &cfg, None, &path, None, None, true).unwrap();
        assert!(matches!(
            duplicate.outcome,
            ImportOutcome::SkippedDuplicateFile { .. }
        ));
        assert!(duplicate.categorization_error.is_none());
        assert_eq!(
            run_categorization_cascade(&db, &cfg, None, false)
                .unwrap()
                .total,
            1
        );

        let db = Database::open_in_memory().unwrap();
        let mut finished = false;
        let batch = import_and_categorize_batch(
            &db,
            &cfg,
            None,
            &[BatchFileRequest {
                path,
                forced_parser: None,
                forced_account_id: None,
            }],
            true,
            None,
            |event| {
                if let BatchImportEvent::Finished(summary) = event {
                    assert!(summary.categorization_error.is_some());
                    finished = true;
                }
            },
        )
        .unwrap();
        assert!(finished);
        assert_eq!(batch.imported_files, 1);
        assert_eq!(batch.error_files, 0);
        assert!(batch.categorization_error.is_some());
        assert_eq!(db.list_statements().unwrap().len(), 1);
    }

    #[test]
    fn batch_import_defers_transfer_link_runs_once_and_categorizes_once() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = AppConfig::from_data_dir(tmp.path().join("data"));
        cfg.ensure_dirs().unwrap();
        let db = Database::open_in_memory().unwrap();

        let p_cheq = tmp.path().join("chequing_jun2024.pdf");
        let p_sav = tmp.path().join("savings_jun2024.pdf");
        let p_amex = tmp.path().join("amex_1008.csv");
        let p_dup = tmp.path().join("chequing_dup.pdf");
        let p_unknown = tmp.path().join("notes.txt");
        let p_missing = tmp.path().join("does_not_exist.pdf");

        std::fs::write(&p_cheq, make_chequing_pdf()).unwrap();
        std::fs::write(&p_sav, make_savings_pdf()).unwrap();
        std::fs::write(&p_amex, make_amex_csv()).unwrap();
        std::fs::write(&p_dup, make_chequing_pdf()).unwrap();
        std::fs::write(&p_unknown, b"not a valid statement file").unwrap();

        let requests = vec![
            BatchFileRequest {
                path: p_cheq,
                forced_parser: None,
                forced_account_id: None,
            },
            BatchFileRequest {
                path: p_sav,
                forced_parser: None,
                forced_account_id: None,
            },
            BatchFileRequest {
                path: p_amex,
                forced_parser: None,
                forced_account_id: None,
            },
            BatchFileRequest {
                path: p_dup,
                forced_parser: None,
                forced_account_id: None,
            },
            BatchFileRequest {
                path: p_unknown,
                forced_parser: None,
                forced_account_id: None,
            },
            BatchFileRequest {
                path: p_missing,
                forced_parser: None,
                forced_account_id: None,
            },
        ];

        let mut events: Vec<BatchImportEvent> = Vec::new();
        let summary = import_and_categorize_batch(&db, &cfg, None, &requests, false, None, |ev| {
            events.push(ev)
        })
        .unwrap();

        assert_eq!(summary.total_files, 6);
        assert_eq!(summary.imported_files, 3);
        assert_eq!(summary.duplicate_files, 1);
        assert_eq!(summary.confirmation_needed, 1);
        assert_eq!(summary.error_files, 1);
        assert_eq!(summary.total_inserted_txns, 5);
        assert_eq!(summary.linked_transfers, 2);
        assert!(!summary.cancelled);

        let cascade = summary.cascade.as_ref().expect("cascade should run once");
        assert_eq!(cascade.total, 5);

        // Verify per-file imports deferred transfer linking (each FileFinished had linked_transfers == 0).
        let mut linking_events = 0usize;
        let mut linked_events = 0usize;
        let mut categorizing_events = 0usize;
        let mut categorization_progress_events = 0usize;
        for ev in &events {
            match ev {
                BatchImportEvent::FileFinished {
                    outcome: Ok(ImportOutcome::Imported(imp)),
                    ..
                } => {
                    assert_eq!(
                        imp.linked_transfers, 0,
                        "transfer linking must be deferred during batch file loop"
                    );
                }
                BatchImportEvent::LinkingTransfers => linking_events += 1,
                BatchImportEvent::TransfersLinked { linked_pairs } => {
                    assert_eq!(*linked_pairs, 2);
                    linked_events += 1;
                }
                BatchImportEvent::Categorizing { total_new_txns } => {
                    assert_eq!(*total_new_txns, 5);
                    categorizing_events += 1;
                }
                BatchImportEvent::CategorizationProgress { total, .. } => {
                    assert!(*total > 0);
                    categorization_progress_events += 1;
                }
                _ => {}
            }
        }
        assert_eq!(linking_events, 1);
        assert_eq!(linked_events, 1);
        assert_eq!(categorizing_events, 1);
        assert!(categorization_progress_events >= 1);
        assert!(matches!(
            events.first(),
            Some(BatchImportEvent::Started { total_files: 6 })
        ));
        assert!(matches!(
            events.last(),
            Some(BatchImportEvent::Finished(s)) if s.linked_transfers == 2 && !s.cancelled
        ));

        // Verify DB state: 4 transfer legs linked + Starbucks categorized by built-in rule.
        let txns = db
            .query_transactions(&TransactionFilter::default())
            .unwrap();
        assert_eq!(txns.len(), 5);
        let linked: Vec<_> = txns
            .iter()
            .filter(|v| v.txn.transfer_group_id.is_some())
            .collect();
        assert_eq!(linked.len(), 4);
        assert!(linked
            .iter()
            .all(|v| v.category_kind == Some(CategoryKind::Transfer)));

        let starbucks = txns
            .iter()
            .find(|v| v.txn.raw_description.contains("STARBUCKS"))
            .expect("starbucks txn present");
        assert_ne!(starbucks.txn.category_source, CategorySource::Uncategorized);
        assert!(starbucks.txn.category_id.is_some());
    }

    #[test]
    fn batch_import_respects_cancel_flag_mid_batch_and_pre_cancelled() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = AppConfig::from_data_dir(tmp.path().join("data"));
        cfg.ensure_dirs().unwrap();
        let db = Database::open_in_memory().unwrap();

        let p_cheq = tmp.path().join("chequing_jun2024.pdf");
        let p_sav = tmp.path().join("savings_jun2024.pdf");
        let p_amex = tmp.path().join("amex_1008.csv");

        std::fs::write(&p_cheq, make_chequing_pdf()).unwrap();
        std::fs::write(&p_sav, make_savings_pdf()).unwrap();
        std::fs::write(&p_amex, make_amex_csv()).unwrap();

        let requests = vec![
            BatchFileRequest {
                path: p_cheq,
                forced_parser: None,
                forced_account_id: None,
            },
            BatchFileRequest {
                path: p_sav,
                forced_parser: None,
                forced_account_id: None,
            },
            BatchFileRequest {
                path: p_amex,
                forced_parser: None,
                forced_account_id: None,
            },
        ];

        // 1) Pre-cancelled flag stops immediately before importing any file.
        let pre_cancel = AtomicBool::new(true);
        let mut pre_events = Vec::new();
        let pre_summary = import_and_categorize_batch(
            &db,
            &cfg,
            None,
            &requests,
            false,
            Some(&pre_cancel),
            |ev| pre_events.push(ev),
        )
        .unwrap();
        assert!(pre_summary.cancelled);
        assert_eq!(pre_summary.imported_files, 0);
        assert_eq!(pre_summary.total_inserted_txns, 0);
        assert!(pre_summary.cascade.is_none());
        assert_eq!(pre_events.len(), 2); // Started + Finished only

        // 2) Cancel right after first file finishes: only 1 file imported, categorization skipped.
        let cancel_flag = AtomicBool::new(false);
        let mut file_finished_count = 0usize;
        let mut saw_categorizing = false;
        let mid_summary = import_and_categorize_batch(
            &db,
            &cfg,
            None,
            &requests,
            false,
            Some(&cancel_flag),
            |ev| match ev {
                BatchImportEvent::FileFinished { .. } => {
                    file_finished_count += 1;
                    cancel_flag.store(true, Ordering::Relaxed);
                }
                BatchImportEvent::Categorizing { .. } => {
                    saw_categorizing = true;
                }
                _ => {}
            },
        )
        .unwrap();

        assert!(mid_summary.cancelled);
        assert_eq!(file_finished_count, 1);
        assert_eq!(mid_summary.imported_files, 1);
        assert_eq!(mid_summary.total_inserted_txns, 2);
        assert!(!saw_categorizing);
        assert!(mid_summary.cascade.is_none());
    }
}
