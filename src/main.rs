use anyhow::Result;
use chrono::{Datelike, Local, NaiveDate};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use tally::advisor::llm_advisor::{answer_freeform_question, generate_recommendations};
use tally::analytics::burn::{compute_burn, BurnWindow};
use tally::analytics::cashflow::compute_cash_flow;
use tally::analytics::networth::compute_net_worth;
use tally::analytics::recurring::detect_recurring;
use tally::categorize::{evaluate_labelled_set, run_categorization_cascade, LabelledSample};
use tally::config::AppConfig;
use tally::crypto::MasterKey;
use tally::db::{Database, TransactionFilter};
use tally::import::pipeline::ImportOutcome;
use tally::mcp::{ai_and_learning_status_json, run_mcp_stdio_server};
use tally::models::{format_cents, Goal, GoalAssumptions};
use tally::ui::launch_desktop_app;
use tally::{
    import_and_categorize_batch, import_and_categorize_file, BatchFileRequest, BatchImportEvent,
};

#[derive(Parser)]
#[command(
    name = "tally",
    version,
    about = "Tally — offline personal finance ledger, spending clarity, local AI & MCP server"
)]
struct Cli {
    /// Custom data directory for SQLite ledger, encrypted archive, and config.json
    #[arg(long)]
    data_dir: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Launch the native desktop GUI (default when no subcommand is passed)
    Gui,

    /// Import one or more RBC PDF or Amex CSV statement files and print imported rows
    Import {
        #[arg(required = true)]
        files: Vec<PathBuf>,

        /// Force a specific parser (amex_csv, rbc_savings, rbc_chequing, rbc_credit_card)
        #[arg(long)]
        parser: Option<String>,

        /// Import into an existing account ID (required for Amex exports without account digits)
        #[arg(long)]
        account: Option<i64>,

        /// Disable local Ollama LLM classification during import
        #[arg(long)]
        no_ollama: bool,
    },

    /// List transactions from the local ledger
    List {
        #[arg(long, default_value_t = 50)]
        limit: usize,

        #[arg(long)]
        search: Option<String>,

        #[arg(long)]
        review_only: bool,
    },

    /// Run the categorization cascade on uncategorized rows
    Categorize {
        #[arg(long)]
        no_ollama: bool,
    },

    /// Print burn rate, cash flow, recurring charges, and net worth summary
    Stats {
        #[arg(long, default_value_t = 12)]
        months: usize,
    },

    /// Generate grounded net worth goal recommendations
    Advise {
        #[arg(long)]
        target_dollars: Option<f64>,

        #[arg(long)]
        target_year: Option<i32>,

        #[arg(long)]
        no_ollama: bool,
    },

    /// Ask a free-form question answered strictly from deterministic ledger queries
    Ask {
        question: String,

        #[arg(long)]
        no_ollama: bool,
    },

    /// Export full normalized ledger to CSV
    ExportCsv { out: PathBuf },

    /// Export an authenticated passphrase-encrypted backup (.tally.enc)
    Backup {
        out: PathBuf,
        /// Backup passphrase (falls back to TALLY_BACKUP_PASSPHRASE, then a line read from stdin)
        #[arg(long)]
        passphrase: Option<String>,
    },

    /// Verify and restore an encrypted backup to a target SQLite file
    RestoreBackup {
        backup: PathBuf,
        target_db: PathBuf,
        /// Backup passphrase (falls back to TALLY_BACKUP_PASSPHRASE, then a line read from stdin)
        #[arg(long)]
        passphrase: Option<String>,
    },

    /// Benchmark categorization accuracy against a labelled JSON dataset
    Benchmark {
        labelled_json: PathBuf,
        #[arg(long)]
        no_ollama: bool,
    },

    /// Run the local Model Context Protocol (MCP) JSON-RPC 2.0 server over stdio
    Mcp,

    /// Print JSON telemetry for active AI backends, llama-server/GGUF discovery, and learning stats
    AiStatus,
}

fn main() -> Result<()> {
    env_logger::init();
    let cli = Cli::parse();
    let config = AppConfig::load_or_default(cli.data_dir)?;
    config.ensure_dirs()?;
    let command = cli.command.unwrap_or(Commands::Gui);

    // Restore without holding a connection, so the target may be the configured ledger itself.
    if let Commands::RestoreBackup {
        backup,
        target_db,
        passphrase,
    } = command
    {
        let passphrase = resolve_backup_passphrase(passphrase)?;
        let count = Database::restore_encrypted_backup(&backup, &passphrase, &target_db)?;
        println!(
            "Restored and verified backup to {} ({} transactions)",
            target_db.display(),
            count
        );
        return Ok(());
    }

    let (master_key, key_source) = MasterKey::load_or_create_from_keychain(Some(&config.data_dir))?;
    let db = Database::open(&config.db_path, Some(&master_key))?;

    match command {
        Commands::Gui => launch_desktop_app(db, config, master_key, key_source)?,

        Commands::Import {
            files,
            parser,
            account,
            no_ollama,
        } => {
            if files.len() > 1 {
                let requests: Vec<BatchFileRequest> = files
                    .into_iter()
                    .map(|path| BatchFileRequest {
                        path,
                        forced_parser: parser.clone(),
                        forced_account_id: account,
                    })
                    .collect();

                let summary = import_and_categorize_batch(
                    &db,
                    &config,
                    Some(&master_key),
                    &requests,
                    !no_ollama,
                    None,
                    |ev| match ev {
                        BatchImportEvent::Started { total_files } => {
                            println!("Batch importing {} file(s)...", total_files);
                        }
                        BatchImportEvent::FileStarting {
                            index,
                            total,
                            filename,
                        } => {
                            println!("[{}/{}] Importing {}...", index + 1, total, filename);
                        }
                        BatchImportEvent::FileFinished {
                            filename, outcome, ..
                        } => match outcome {
                            Ok(ImportOutcome::SkippedDuplicateFile {
                                sha256,
                                statement_id,
                            }) => {
                                println!(
                                    "  Skipped duplicate file (statement #{}, sha256={}...)",
                                    statement_id,
                                    &sha256[..12.min(sha256.len())]
                                );
                            }
                            Ok(ImportOutcome::NeedsConfirmation {
                                filename,
                                candidates,
                                account_required,
                                ..
                            }) => {
                                print_import_confirmation(&filename, &candidates, account_required);
                            }
                            Ok(ImportOutcome::Imported(imp)) => {
                                println!(
                                    "  Account: {} | Format: {} ({}) | Period: {} to {} | Reconciled: {}",
                                    imp.account.nickname,
                                    imp.parser_name,
                                    imp.parser_version,
                                    imp.period_start,
                                    imp.period_end,
                                    if imp.reconciled { "PASS" } else { "FAIL" }
                                );
                                println!(
                                    "  Parsed: {} | Inserted: {} | Duplicates skipped: {}",
                                    imp.total_parsed, imp.inserted_count, imp.skipped_duplicates
                                );
                            }
                            Err(err) => {
                                println!("  Error importing '{}': {}", filename, err);
                            }
                        },
                        BatchImportEvent::LinkingTransfers => {
                            println!("Linking internal transfers across imported statements...");
                        }
                        BatchImportEvent::TransfersLinked { linked_pairs } => {
                            println!("  Transfers linked: {} pair(s)", linked_pairs);
                        }
                        BatchImportEvent::Categorizing { total_new_txns } => {
                            println!(
                                "Categorizing {} newly inserted transaction(s)...",
                                total_new_txns
                            );
                        }
                        BatchImportEvent::CategorizationProgress {
                            phase,
                            current,
                            total,
                        } => {
                            if current > 0 {
                                println!("  [{}] {}/{}", phase, current, total);
                            }
                        }
                        BatchImportEvent::Finished(_) => {}
                    },
                )?;

                println!(
                    "\nBatch complete: files={} (imported={}, duplicates={}, needs_confirm={}, errors={}) | inserted={} | transfers_linked={}",
                    summary.total_files,
                    summary.imported_files,
                    summary.duplicate_files,
                    summary.confirmation_needed,
                    summary.error_files,
                    summary.total_inserted_txns,
                    summary.linked_transfers
                );
                if let Some(c) = summary.cascade {
                    println!(
                        "  Categorized [{}]: rules={} memory={} fuzzy={} embed={} llm={} micro={} review={}",
                        c.active_backend,
                        c.user_rule + c.builtin_rule,
                        c.merchant_memory,
                        c.fuzzy_keyword,
                        c.embedding_match,
                        c.llm_classified,
                        c.in_app_model,
                        c.needs_review
                    );
                }
                if let Some(error) = &summary.categorization_error {
                    print_categorization_warning(error);
                }
                if summary.error_files > 0 {
                    std::process::exit(1);
                }
            } else {
                for path in files {
                    println!("Importing {}...", path.display());
                    let full = import_and_categorize_file(
                        &db,
                        &config,
                        Some(&master_key),
                        &path,
                        parser.as_deref(),
                        account,
                        !no_ollama,
                    )?;
                    let categorization_error = full.categorization_error;
                    match full.outcome {
                        ImportOutcome::SkippedDuplicateFile {
                            sha256,
                            statement_id,
                        } => {
                            println!(
                                "  Skipped duplicate file (statement #{}, sha256={}...)",
                                statement_id,
                                &sha256[..12.min(sha256.len())]
                            );
                        }
                        ImportOutcome::NeedsConfirmation {
                            filename,
                            candidates,
                            account_required,
                            ..
                        } => {
                            print_import_confirmation(&filename, &candidates, account_required);
                        }
                        ImportOutcome::Imported(summary) => {
                            println!(
                                "  Account: {} | Format: {} ({}) | Period: {} to {} | Reconciled: {}",
                                summary.account.nickname,
                                summary.parser_name,
                                summary.parser_version,
                                summary.period_start,
                                summary.period_end,
                                if summary.reconciled { "PASS" } else { "FAIL" }
                            );
                            println!(
                                "  Parsed: {} | Inserted: {} | Duplicates skipped: {} | Transfers linked: {}",
                                summary.total_parsed,
                                summary.inserted_count,
                                summary.skipped_duplicates,
                                summary.linked_transfers
                            );
                            if let Some(c) = full.cascade {
                                println!(
                                    "  Categorized [{}]: rules={} memory={} fuzzy={} embed={} llm={} micro={} review={}",
                                    c.active_backend,
                                    c.user_rule + c.builtin_rule,
                                    c.merchant_memory,
                                    c.fuzzy_keyword,
                                    c.embedding_match,
                                    c.llm_classified,
                                    c.in_app_model,
                                    c.needs_review
                                );
                            }
                            for txn_id in &summary.inserted_txn_ids {
                                if let Some(t) = db.get_transaction(*txn_id)? {
                                    println!(
                                        "    {} | {:>11} | {}",
                                        t.txn_date,
                                        format_cents(t.amount_cents),
                                        t.clean_description
                                    );
                                }
                            }
                        }
                    }
                    if let Some(error) = categorization_error {
                        print_categorization_warning(&error);
                    }
                }
            }
        }

        Commands::List {
            limit,
            search,
            review_only,
        } => {
            let rows = db.query_transactions(&TransactionFilter {
                search,
                only_needs_review: review_only,
                limit: Some(limit),
                ..Default::default()
            })?;
            println!("Showing {} transaction(s):", rows.len());
            for r in rows {
                let t = r.txn;
                println!(
                    "#{:<5} {} | {:<22} | {:>11} | {:<28} | {} ({:.0}%)",
                    t.id,
                    t.txn_date,
                    r.account_label,
                    format_cents(t.amount_cents),
                    r.category_name.as_deref().unwrap_or("Uncategorized"),
                    r.merchant_name.as_deref().unwrap_or(&t.clean_description),
                    t.confidence * 100.0
                );
            }
        }

        Commands::Categorize { no_ollama } => {
            let stats = run_categorization_cascade(&db, &config, None, !no_ollama)?;
            println!("{}", serde_json::to_string_pretty(&stats)?);
        }

        Commands::Stats { months } => {
            let burn = compute_burn(
                &db,
                &BurnWindow {
                    months,
                    excluded_category_ids: Vec::new(),
                    outlier_threshold_cents: config.outlier_threshold_cents,
                },
            )?;
            let cf = compute_cash_flow(&db, burn.essential_monthly_cents)?;
            let nw = compute_net_worth(&db)?;
            let recurring = detect_recurring(&db)?;

            println!("=== Burn Rate ({}-month window) ===", burn.window_months);
            println!(
                "  Gross Burn:          {}/mo",
                format_cents(burn.gross_monthly_cents)
            );
            println!(
                "  Essential Burn:      {}/mo",
                format_cents(burn.essential_monthly_cents)
            );
            println!(
                "  Trimmed (Median):    {}/mo",
                format_cents(burn.trimmed_median_monthly_cents)
            );
            println!(
                "  Trimmed (Mean):      {}/mo",
                format_cents(burn.trimmed_mean_monthly_cents)
            );
            if let Some(yoy) = burn.yoy_change_pct {
                println!("  YoY Change:          {:+.1}%", yoy);
            }
            println!("\n=== Cash Flow & Runway ===");
            println!(
                "  Trailing 12M Income: {}",
                format_cents(cf.trailing_12m_income_cents)
            );
            println!(
                "  Trailing 12M Spend:  {}",
                format_cents(cf.trailing_12m_spending_cents)
            );
            println!(
                "  Trailing 12M Saved:  {}",
                format_cents(cf.trailing_12m_saved_cents)
            );
            if let Some(sr) = cf.trailing_12m_savings_rate_pct {
                println!("  Savings Rate:        {:.1}%", sr);
            }
            if let Some(rw) = cf.runway_months {
                println!("  Runway:              {:.1} months", rw);
            }
            println!("\n=== Net Worth ===");
            println!(
                "  Net Worth:           {}",
                format_cents(nw.current_net_worth_cents)
            );
            println!(
                "  Assets:              {}",
                format_cents(nw.current_assets_cents)
            );
            println!(
                "  Liabilities:         {}",
                format_cents(nw.current_liabilities_cents)
            );
            println!("  Recurring Charges:   {} detected", recurring.len());
        }

        Commands::Advise {
            target_dollars,
            target_year,
            no_ollama,
        } => {
            if let Some(dollars) = target_dollars {
                if !dollars.is_finite() || dollars <= 0.0 || dollars > 1e15 {
                    anyhow::bail!("--target-dollars must be a positive amount");
                }
            }
            let as_of = Local::now().date_naive();
            let goal = if let Some(mut existing) = db.list_goals()?.into_iter().next() {
                if target_dollars.is_some() || target_year.is_some() {
                    if let Some(dollars) = target_dollars {
                        existing.target_cents = (dollars * 100.0).round() as i64;
                    }
                    if let Some(year) = target_year {
                        existing.target_date =
                            NaiveDate::from_ymd_opt(year, existing.target_date.month(), 1)
                                .unwrap_or(existing.target_date);
                    }
                    db.upsert_goal(&existing)?;
                }
                existing
            } else {
                let g = Goal {
                    id: 0,
                    name: "Net Worth Goal".into(),
                    target_cents: (target_dollars.unwrap_or(250_000.0) * 100.0).round() as i64,
                    target_date: NaiveDate::from_ymd_opt(
                        target_year.unwrap_or(as_of.year() + 5),
                        as_of.month(),
                        1,
                    )
                    .unwrap_or(as_of),
                    monthly_contribution_cents: 0,
                    assumptions: GoalAssumptions::default(),
                };
                let id = db.upsert_goal(&g)?;
                Goal { id, ..g }
            };
            let rec = generate_recommendations(&db, &config, &goal, as_of, !no_ollama)?;
            println!(
                "[Model: {} | Status: {}]\n\n{}",
                rec.model, rec.status, rec.text
            );
        }

        Commands::Ask {
            question,
            no_ollama,
        } => {
            let ans = answer_freeform_question(&db, &config, &question, !no_ollama)?;
            println!("{}", ans);
        }

        Commands::ExportCsv { out } => {
            let n = db.export_ledger_csv(&out)?;
            println!("Exported {} transactions to {}", n, out.display());
        }

        Commands::Backup { out, passphrase } => {
            let passphrase = resolve_backup_passphrase(passphrase)?;
            let bytes = db.export_encrypted_backup(&out, &passphrase)?;
            println!(
                "Created encrypted backup ({} bytes) at {}",
                bytes,
                out.display()
            );
        }

        Commands::RestoreBackup { .. } => unreachable!("restore runs before the ledger is opened"),

        Commands::Benchmark {
            labelled_json,
            no_ollama,
        } => {
            let raw = std::fs::read_to_string(&labelled_json)?;
            let samples: Vec<LabelledSample> = serde_json::from_str(&raw)?;
            let report = evaluate_labelled_set(&db, &config, &samples, !no_ollama)?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }

        Commands::Mcp => {
            run_mcp_stdio_server(&db, &config)?;
        }

        Commands::AiStatus => {
            let status = ai_and_learning_status_json(&db, &config)?;
            println!("{}", serde_json::to_string_pretty(&status)?);
        }
    }

    tally::categorize::local_runtime::shutdown_global_llama_manager();
    Ok(())
}

fn print_import_confirmation(filename: &str, candidates: &[(String, f32)], account_required: bool) {
    if account_required {
        println!(
            "  No Amex card digits found in '{}'. Add the digits to the filename (for example, amex_card-1234.csv) or re-run with --account <id> for an existing Amex card.",
            filename
        );
    } else {
        println!(
            "  Low parser confidence for '{}'. Re-run with --parser <name>. Candidates: {:?}",
            filename, candidates
        );
    }
}

fn print_categorization_warning(error: &str) {
    eprintln!("  Statements were imported, but categorization failed: {error}. Retry with 'tally categorize' (or 'tally categorize --no-ollama').");
}

/// Take the backup passphrase from `--passphrase`, then `TALLY_BACKUP_PASSPHRASE`, then one line
/// of stdin, so it need not appear in shell history or process listings.
fn resolve_backup_passphrase(flag: Option<String>) -> Result<String> {
    if let Some(p) = flag {
        return Ok(p);
    }
    if let Ok(p) = std::env::var("TALLY_BACKUP_PASSPHRASE") {
        if !p.is_empty() {
            return Ok(p);
        }
    }
    eprint!("Backup passphrase: ");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let p = line.trim_end_matches(['\r', '\n']).to_string();
    if p.is_empty() {
        anyhow::bail!(
            "No backup passphrase given (use --passphrase, TALLY_BACKUP_PASSPHRASE, or stdin)"
        );
    }
    Ok(p)
}
