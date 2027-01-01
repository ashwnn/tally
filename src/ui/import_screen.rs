use crate::categorize::CascadeStats;
use crate::import::all_parsers;
use crate::import::pipeline::{ImportOutcome, ImportSummary};
use crate::models::{format_cents, Account};
use crate::ui::theme::{
    section_card, semantic_color, status_badge, subtle_text_color, ACCENT_BLUE, INCOME_GREEN,
    SPEND_RED, WARN_AMBER,
};
use crate::ui::{FinanceApp, Screen};
use crate::{import_and_categorize_file, BatchFileRequest};
use egui::{Color32, RichText, Stroke, Ui, Vec2};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct ImportLogEntry {
    pub path: PathBuf,
    pub filename: String,
    pub status: ImportEntryStatus,
}

#[derive(Debug, Clone)]
pub enum ImportEntryStatus {
    Imported {
        summary: Box<ImportSummary>,
        cascade: Option<CascadeStats>,
        transfer_linking_deferred: bool,
    },
    SkippedDuplicate {
        sha256: String,
        statement_id: i64,
    },
    NeedsConfirmation {
        candidates: Vec<(String, f32)>,
        selected_parser: String,
        selected_account_id: Option<i64>,
        account_required: bool,
    },
    Error(String),
}

pub fn show(app: &mut FinanceApp, ui: &mut Ui, ctx: &egui::Context) {
    let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
    let bg_busy = app.is_background_busy();
    let dark = ui.visuals().dark_mode;
    let subtle = subtle_text_color(dark);
    let accent_blue = semantic_color(ACCENT_BLUE, dark);
    let warn_amber = semantic_color(WARN_AMBER, dark);
    let spend_red = semantic_color(SPEND_RED, dark);

    egui::ScrollArea::vertical()
        .id_salt("import_screen_main_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let statements = app.db.list_statements().unwrap_or_default();
            let first=statements.is_empty() && app.import_log.is_empty();
            if first{
                ui.label(super::theme::display("Start with one month",20.));
                ui.label("Download a statement from your bank. No bank login is needed here.");
                ui.add_space(8.);
            }
            // Drop zone card
            let drop_fill = if hovering {
                Color32::from_rgba_unmultiplied(79, 156, 249, 40)
            } else if dark {
                Color32::from_rgb(23, 28, 38)
            } else {
                Color32::from_rgb(242, 246, 252)
            };
            let drop_stroke_w = if hovering { 2.0_f32 } else { 1.5_f32 };
            let drop_stroke = if hovering {
                Stroke::new(drop_stroke_w, accent_blue)
            } else if dark {
                Stroke::new(drop_stroke_w, Color32::from_rgb(70, 82, 104))
            } else {
                Stroke::new(drop_stroke_w, Color32::from_rgb(186, 198, 218))
            };

            let avail_w = ui.available_width();
            egui::Frame::new()
                .fill(drop_fill)
                .stroke(drop_stroke)
                .corner_radius(10.0)
                .inner_margin(egui::Margin::symmetric(24, 22))
                .show(ui, |ui| {
                    ui.set_min_width((avail_w - 48.0 - drop_stroke_w * 2.0).floor().max(0.0));
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(if hovering {
                                "Release to review files"
                            } else {
                                "Drop your statements here"
                            })
                            .size(16.0)
                            .strong(),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "RBC bank or credit card PDFs · Amex Canada CSV",
                            )
                            .size(12.0)
                            .color(subtle),
                        );
                        ui.add_space(10.0);

                        if ui
                            .add_sized(
                                Vec2::new(200.0, 32.0),
                                egui::Button::new(
                                    RichText::new("Choose files…")
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(super::theme::PRIMARY),
                            )
                            .clicked()
                        {
                            if let Some(files) = rfd::FileDialog::new()
                                .add_filter("Statements", &["pdf", "csv"])
                                .pick_files()
                            {
                                app.open_upload_dialog(files);
                            }
                        }

                        ui.add_space(6.0);
                        ui.label(RichText::new("Add bank and card statements for the same dates. Matched payments and transfers won’t count as spending or income.").color(subtle));
                    });
                });

            ui.add_space(14.0);
            if first{
                section_card(ui,"What happens next?",None,|ui|{
                    for (step,detail) in [
                        ("1   Import","Tally finds your accounts, skips duplicate files and sorts purchases locally."),
                        ("2   Review","Check uncertain categories and note why you spent over $50."),
                        ("3   Plan","Compare daily spending, set a category limit or choose a savings goal."),
                    ]{
                        ui.horizontal_wrapped(|ui|{
                            ui.strong(step);
                            ui.label(RichText::new(detail).color(subtle));
                        });
                    }
                });
                return;
            }
            if !bg_busy && !statements.is_empty(){
                let pending=app.cached_review_count;
                section_card(ui,if pending>0{"Check your transactions"}else{"Explore your spending"},app.last_import_receipt.as_deref(),|ui|{
                    if pending>0{
                        ui.label("Check categories first. A purchase may also need a reason, but it only counts once.");
                    }
                    ui.horizontal_wrapped(|ui|{
                        if pending>0 && ui.button(format!("Review {pending} transactions")).clicked(){
                            app.purchase_review.open_pending();
                            app.active_screen=Screen::Review;
                        }
                        if ui.button("See spending").clicked(){
                            app.spending_state=Default::default();
                            app.active_screen=Screen::Spending;
                        }
                        if ui.link("View transactions").clicked(){
                            app.txns_state=Default::default();
                            app.active_screen=Screen::Transactions;
                        }
                    });
                });
                ui.add_space(10.);
            }

            // Recent session import results
            if !app.import_log.is_empty() {
                let mut clear_log = false;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "Files this session ({})",
                            app.import_log.len()
                        ))
                        .size(15.0)
                        .strong(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Dismiss results").clicked() {
                            clear_log = true;
                        }
                    });
                });
                ui.add_space(4.0);

                // Digestible summary banner when 10+ files were imported in this session
                if app.import_log.len() >= 10 {
                    let session_summary = summarize_session_log(&app.import_log);
                    let banner_fill = if dark {
                        Color32::from_rgb(24, 34, 52)
                    } else {
                        Color32::from_rgb(235, 243, 255)
                    };
                    let banner_w = ui.available_width();
                    egui::Frame::new()
                        .fill(banner_fill)
                        .stroke(Stroke::new(
                            1.0_f32,
                            Color32::from_rgba_unmultiplied(
                                accent_blue.r(),
                                accent_blue.g(),
                                accent_blue.b(),
                                120,
                            ),
                        ))
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin::symmetric(14, 10))
                        .show(ui, |ui| {
                            ui.set_min_width((banner_w - 28.0 - 2.0).floor().max(0.0));
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "Session: {} files — {} imported, {} duplicates, {} errors",
                                        session_summary.total_files,
                                        session_summary.imported_files,
                                        session_summary.duplicate_files,
                                        session_summary.error_files,
                                    ))
                                    .strong(),
                                );
                                if session_summary.needs_confirmation > 0 {
                                    status_badge(
                                        ui,
                                        &format!(
                                            "{} NEED CONFIRMATION",
                                            session_summary.needs_confirmation
                                        ),
                                        WARN_AMBER,
                                    );
                                }
                                if session_summary.total_inserted_txns > 0 {
                                    status_badge(
                                        ui,
                                        &format!("{} NEW TXNS", session_summary.total_inserted_txns),
                                        INCOME_GREEN,
                                    );
                                }
                            });
                        });
                    ui.add_space(6.0);
                }

                // Latest batch categorization cascade summary (for multi-file background batches)
                if let Some(ref batch_cascade) = app.last_batch_cascade {
                    if app.import_log.len() > 1 && batch_cascade.total > 0 {
                        ui.label(
                            RichText::new(format!(
                                "Checked {} transactions · {} need a category review",
                                batch_cascade.total,
                                batch_cascade.needs_review
                            ))
                            .size(12.0)
                            .color(accent_blue),
                        );
                        ui.add_space(4.0);
                    }
                }

                let accounts: Vec<Account> = app.db.list_accounts().unwrap_or_default();
                let parser_names: Vec<String> =
                    all_parsers().iter().map(|p| p.name().to_string()).collect();
                let mut retry_action: Option<(usize, PathBuf, String, Option<i64>)> = None;

                for (idx, entry) in app.import_log.iter_mut().enumerate() {
                    let card_w = ui.available_width();
                    egui::Frame::group(ui.style())
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(12, 8))
                        .show(ui, |ui| {
                            ui.set_min_width((card_w - 24.0 - 2.0).floor().max(0.0));
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::Label::new(RichText::new(&entry.filename).strong())
                                        .truncate(),
                                );
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| match &entry.status {
                                        ImportEntryStatus::Imported { summary, .. } => {
                                            if summary.reconciled {
                                                status_badge(ui, "RECONCILED", INCOME_GREEN);
                                            } else {
                                                let diff = summary
                                                    .reconciliation_diff_cents
                                                    .map(format_cents)
                                                    .unwrap_or_else(|| "?".into());
                                                status_badge(
                                                    ui,
                                                    &format!("RECONCILIATION FAILED ({})", diff),
                                                    SPEND_RED,
                                                );
                                            }
                                        }
                                        ImportEntryStatus::SkippedDuplicate { .. } => {
                                            status_badge(ui, "DUPLICATE FILE SKIPPED", WARN_AMBER);
                                        }
                                        ImportEntryStatus::NeedsConfirmation { .. } => {
                                            status_badge(
                                                ui,
                                                "LOW CONFIDENCE — CONFIRM FORMAT",
                                                WARN_AMBER,
                                            );
                                        }
                                        ImportEntryStatus::Error(_) => {
                                            status_badge(ui, "ERROR", SPEND_RED);
                                        }
                                    },
                                );
                            });

                            match &mut entry.status {
                                ImportEntryStatus::Imported {
                                    summary,
                                    cascade,
                                    transfer_linking_deferred,
                                } => {
                                    ui.label(
                                        RichText::new(format!(
                                            "Format: {} ({})  •  Account: {}  •  Period: {} to {}",
                                            summary.parser_name,
                                            summary.parser_version,
                                            summary.account.nickname,
                                            summary.period_start,
                                            summary.period_end
                                        ))
                                        .size(12.0)
                                        .color(subtle),
                                    );
                                    ui.label(
                                        RichText::new(format_import_receipt(
                                            summary,
                                            *transfer_linking_deferred,
                                        ))
                                        .size(12.0),
                                    );
                                    if let Some(c) = cascade {
                                        ui.label(
                                            RichText::new(format!(
                                                "Checked {} transactions · {} need a category review",
                                                c.total, c.needs_review
                                            ))
                                            .size(11.5)
                                            .color(accent_blue),
                                        );
                                    }
                                    for w in &summary.warnings {
                                        ui.label(
                                            RichText::new(format!("Warning: {}", w))
                                                .size(11.5)
                                                .color(warn_amber),
                                        );
                                    }
                                }
                                ImportEntryStatus::SkippedDuplicate {
                                    sha256,
                                    statement_id,
                                } => {
                                    ui.label(
                                        RichText::new(format!(
                                            "Already imported as statement #{} (SHA-256: {}…). Zero duplicates created.",
                                            statement_id,
                                            &sha256[..12.min(sha256.len())]
                                        ))
                                        .size(12.0)
                                        .color(subtle),
                                    );
                                }
                                ImportEntryStatus::NeedsConfirmation {
                                    candidates,
                                    selected_parser,
                                    selected_account_id,
                                    account_required,
                                } => {
                                    if *account_required {
                                        ui.label("Select an existing Amex card, or add the card digits to the filename (for example, amex_card-1234.csv) and upload it again.");
                                    }
                                    let cand_str: Vec<String> = candidates
                                        .iter()
                                        .map(|(n, s)| format!("{} ({:.0}%)", n, s * 100.0))
                                        .collect();
                                    ui.label(
                                        RichText::new(format!(
                                            "Detected candidates: {}",
                                            cand_str.join(", ")
                                        ))
                                        .size(12.0)
                                        .color(subtle),
                                    );
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label("Parser:");
                                        egui::ComboBox::from_id_salt(format!(
                                            "parser_pick_{}",
                                            idx
                                        ))
                                        .selected_text(selected_parser.as_str())
                                        .show_ui(ui, |ui| {
                                            for pname in &parser_names {
                                                ui.selectable_value(
                                                    selected_parser,
                                                    pname.clone(),
                                                    pname,
                                                );
                                            }
                                        });
                                        ui.label("Account:");
                                        let acc_label = selected_account_id
                                            .and_then(|id| accounts.iter().find(|a| a.id == id))
                                            .map(|a| a.nickname.clone())
                                            .unwrap_or_else(|| "Auto-detect from file".into());
                                        egui::ComboBox::from_id_salt(format!("acc_pick_{}", idx))
                                            .selected_text(acc_label)
                                            .show_ui(ui, |ui| {
                                                if !*account_required {
                                                    ui.selectable_value(
                                                        selected_account_id,
                                                        None,
                                                        "Auto-detect from file",
                                                    );
                                                }
                                                for a in accounts.iter().filter(|a| !*account_required ||
                                                    (a.institution == "Amex" && a.account_type == crate::models::AccountType::ChargeCard)) {
                                                    ui.selectable_value(
                                                        selected_account_id,
                                                        Some(a.id),
                                                        &a.nickname,
                                                    );
                                                }
                                            });
                                        if ui
                                            .add_enabled(
                                                !bg_busy && (!*account_required || selected_account_id.is_some()),
                                                egui::Button::new("Re-run Parser"),
                                            )
                                            .clicked()
                                        {
                                            retry_action = Some((
                                                idx,
                                                entry.path.clone(),
                                                selected_parser.clone(),
                                                *selected_account_id,
                                            ));
                                        }
                                    });
                                }
                                ImportEntryStatus::Error(err) => {
                                    ui.label(
                                        RichText::new(err.as_str()).size(12.0).color(spend_red),
                                    );
                                }
                            }
                        });
                    ui.add_space(4.0);
                }

                if clear_log {
                    app.import_log.clear();
                    app.last_import_receipt=None;
                    app.last_batch_cascade = None;
                } else if let Some((idx, path, parser, acc_id)) = retry_action {
                    if idx < app.import_log.len() {
                        app.import_log.remove(idx);
                    }
                    let use_llm = app.use_ollama_on_import;
                    app.start_background_import(
                        ctx,
                        vec![BatchFileRequest {
                            path,
                            forced_parser: Some(parser),
                            forced_account_id: acc_id,
                        }],
                        use_llm,
                    );
                }

                ui.add_space(12.0);
            }

            // Imported statement history inside a responsive card with horizontal scroll
            let accounts = app.db.list_accounts().unwrap_or_default();
            let mut to_delete: Option<i64> = None;

            section_card(
                ui,
                "Statement history",
                Some("Status reflects the original import. If marked Check, compare the entries with your statement."),
                |ui| {
                    if statements.is_empty() {
                        ui.label(
                            RichText::new(
                                "No statements imported yet. Drop an RBC PDF or Amex CSV anywhere to begin.",
                            )
                            .color(subtle),
                        );
                    } else {
                        egui::ScrollArea::horizontal()
                            .id_salt("stmt_history_hscroll")
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                egui::Grid::new("stmt_history_grid")
                                    .striped(true)
                                    .num_columns(7)
                                    .spacing([14.0, 6.0])
                                    .show(ui, |ui| {
                                        ui.label(RichText::new("File").strong());
                                        ui.label(RichText::new("Account").strong());
                                        ui.label(RichText::new("Period").strong());
                                        ui.label(RichText::new("Closing").strong());
                                        ui.label(RichText::new("Parser").strong());
                                        ui.label(RichText::new("Status").strong());
                                        ui.label(RichText::new("Action").strong());
                                        ui.end_row();

                                        for s in &statements {
                                            let acc_name = accounts
                                                .iter()
                                                .find(|a| a.id == s.account_id)
                                                .map(|a| super::accounts::name(a,&accounts))
                                                .unwrap_or_else(||"Account".into());
                                            ui.label(&s.original_filename);
                                            ui.label(acc_name);
                                            ui.label(format!(
                                                "{} to {}",
                                                s.period_start, s.period_end
                                            ));
                                            ui.label(
                                                s.closing_cents
                                                    .map(format_cents)
                                                    .unwrap_or_else(|| "—".into()),
                                            );
                                            ui.label(&s.parser_version);
                                            if s.reconciled {
                                                status_badge(ui, "OK", INCOME_GREEN);
                                            } else {
                                                status_badge(ui, "CHECK", SPEND_RED);
                                            }
                                            if ui
                                                .add_enabled(
                                                    !bg_busy,
                                                    egui::Button::new("Delete").small(),
                                                )
                                                .clicked()
                                            {
                                                to_delete = Some(s.id);
                                            }
                                            ui.end_row();
                                        }
                                    });
                            });
                    }
                },
            );

            if let Some(sid) = to_delete {
                app.pending_statement_delete = Some(sid);
            }
        });

    show_statement_delete_confirmation(app, ctx);
}

fn show_statement_delete_confirmation(app: &mut FinanceApp, ctx: &egui::Context) {
    let Some(sid) = app.pending_statement_delete else {
        return;
    };
    let statement = app
        .db
        .list_statements()
        .unwrap_or_default()
        .into_iter()
        .find(|s| s.id == sid);
    let Some(statement) = statement else {
        app.pending_statement_delete = None;
        return;
    };
    let txn_count: i64 = app
        .db
        .count_exclusive_statement_transactions(sid)
        .unwrap_or(0);

    let mut open = true;
    let mut confirmed = false;
    let mut cancelled = false;
    let max_w = (ctx.content_rect().width() - 48.0).clamp(300.0, 460.0);
    egui::Window::new("Delete Statement?")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .default_width(max_w)
        .max_width(max_w)
        .show(ctx, |ui| {
            ui.add(
                egui::Label::new(format!(
                    "Delete {} ({} to {}) and its {} exclusive transaction(s)? Transactions also found on other statements are kept. Categories, splits, and notes on deleted transactions are removed.",
                    statement.original_filename,
                    statement.period_start,
                    statement.period_end,
                    txn_count
                ))
                .wrap(),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let delete_btn = egui::Button::new(
                    RichText::new("Delete Statement").strong().color(Color32::WHITE),
                )
                .fill(semantic_color(SPEND_RED, ui.visuals().dark_mode));
                if ui
                    .add_enabled(!app.is_background_busy(), delete_btn)
                    .clicked()
                {
                    confirmed = true;
                }
                if ui.button("Cancel").clicked() {
                    cancelled = true;
                }
            });
        });

    if confirmed {
        app.pending_statement_delete = None;
        match app.db.delete_statement(sid) {
            Ok(()) => {
                app.set_toast(
                    format!(
                        "Deleted {} and {} transaction(s)",
                        statement.original_filename, txn_count
                    ),
                    false,
                );
                app.mark_dirty();
            }
            Err(e) => app.set_toast(format!("Failed to delete statement: {}", e), true),
        }
    } else if cancelled || !open {
        app.pending_statement_delete = None;
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
struct SessionLogSummary {
    total_files: usize,
    imported_files: usize,
    duplicate_files: usize,
    needs_confirmation: usize,
    error_files: usize,
    total_inserted_txns: usize,
}

pub(super) fn format_import_receipt(
    summary: &ImportSummary,
    transfer_linking_deferred: bool,
) -> String {
    let rows = format!(
        "Rows parsed: {}  •  Inserted: {}  •  Duplicates skipped: {}",
        summary.total_parsed, summary.inserted_count, summary.skipped_duplicates
    );
    if transfer_linking_deferred {
        rows
    } else {
        format!("{rows}  •  Transfers linked: {}", summary.linked_transfers)
    }
}

fn summarize_session_log(entries: &[ImportLogEntry]) -> SessionLogSummary {
    let mut s = SessionLogSummary {
        total_files: entries.len(),
        ..Default::default()
    };
    for e in entries {
        match &e.status {
            ImportEntryStatus::Imported { summary, .. } => {
                s.imported_files += 1;
                s.total_inserted_txns += summary.inserted_count;
            }
            ImportEntryStatus::SkippedDuplicate { .. } => s.duplicate_files += 1,
            ImportEntryStatus::NeedsConfirmation { .. } => s.needs_confirmation += 1,
            ImportEntryStatus::Error(_) => s.error_files += 1,
        }
    }
    s
}

/// Formats an expanded human-readable summary of [`CascadeStats`] including fuzzy keyword,
/// in-app micro-model, and active local AI backend.
pub fn format_cascade_breakdown(c: &CascadeStats) -> String {
    let mut text = format!(
        "{} user rules, {} memory, {} built-in, {} fuzzy, {} embeddings, {} LLM, {} in-app model, {} queued for review",
        c.user_rule,
        c.merchant_memory,
        c.builtin_rule,
        c.fuzzy_keyword,
        c.embedding_match,
        c.llm_classified,
        c.in_app_model,
        c.needs_review
    );
    if !c.active_backend.is_empty() {
        text.push_str(&format!("  •  Backend: {}", c.active_backend));
    }
    text
}

/// Thin synchronous helper preserved for backwards compatibility with callers/tests.
pub fn run_import(
    app: &mut FinanceApp,
    path: PathBuf,
    forced_parser: Option<&str>,
    forced_account_id: Option<i64>,
) {
    let filename = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string());

    let res = import_and_categorize_file(
        &app.db,
        &app.config,
        Some(&app.master_key),
        &path,
        forced_parser,
        forced_account_id,
        app.use_ollama_on_import,
    );

    let entry = match res {
        Ok(full) => match full.outcome {
            ImportOutcome::Imported(summary) => {
                let mut receipt = format!(
                    "Imported {} ({} new rows)",
                    filename, summary.inserted_count
                );
                if let Some(error) = full.categorization_error {
                    receipt.push_str(&format!(
                        " • Categorization failed: {error}. Run Categorize to retry."
                    ));
                }
                app.set_toast(receipt, false);
                app.mark_dirty();
                ImportLogEntry {
                    path,
                    filename,
                    status: ImportEntryStatus::Imported {
                        summary,
                        cascade: full.cascade,
                        transfer_linking_deferred: false,
                    },
                }
            }
            ImportOutcome::SkippedDuplicateFile {
                sha256,
                statement_id,
            } => {
                app.set_toast(format!("Skipped duplicate file {}", filename), false);
                ImportLogEntry {
                    path,
                    filename,
                    status: ImportEntryStatus::SkippedDuplicate {
                        sha256,
                        statement_id,
                    },
                }
            }
            ImportOutcome::NeedsConfirmation {
                candidates,
                account_required,
                ..
            } => {
                let default_p = candidates
                    .first()
                    .map(|(n, _)| n.clone())
                    .unwrap_or_else(|| "amex_csv".into());
                ImportLogEntry {
                    path,
                    filename,
                    status: ImportEntryStatus::NeedsConfirmation {
                        candidates,
                        selected_parser: default_p,
                        selected_account_id: None,
                        account_required,
                    },
                }
            }
        },
        Err(e) => {
            app.set_toast(format!("Import error ({}): {}", filename, e), true);
            ImportLogEntry {
                path,
                filename,
                status: ImportEntryStatus::Error(e.to_string()),
            }
        }
    };

    app.import_log.insert(0, entry);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_import(app: &mut FinanceApp) {
        let ctx = egui::Context::default();
        crate::ui::theme::apply_theme(&ctx, true);
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(1280.0, 820.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(raw, |ui| app.render_ui(ui));
        output.textures_delta.clear();
    }

    fn make_app() -> (FinanceApp, i64) {
        use crate::crypto::{KeySource, MasterKey};
        use crate::db::Database;
        use crate::models::AccountType;
        let tmp = tempfile::tempdir().unwrap();
        let cfg = crate::config::AppConfig::from_data_dir(tmp.keep());
        let db = Database::open_in_memory().unwrap();
        let acct = db
            .upsert_account("RBC", AccountType::Chequing, "0000", None, "CAD")
            .unwrap();
        let d = chrono::NaiveDate::from_ymd_opt(2025, 1, 1).unwrap();
        let sid = db
            .insert_statement(
                acct.id,
                "feed",
                d,
                d,
                None,
                None,
                true,
                "test-1",
                "synthetic.pdf",
                None,
            )
            .unwrap();
        let mut app = FinanceApp::new(
            db,
            cfg,
            MasterKey::from_bytes([3u8; 32]),
            KeySource::Ephemeral,
        );
        app.active_screen = crate::ui::Screen::Import;
        (app, sid)
    }

    #[test]
    fn statement_delete_waits_for_confirmation() {
        let (mut app, sid) = make_app();
        app.pending_statement_delete = Some(sid);
        render_import(&mut app);
        assert_eq!(app.pending_statement_delete, Some(sid));
        assert_eq!(app.db.list_statements().unwrap().len(), 1);
    }

    #[test]
    fn stale_statement_delete_request_is_dropped() {
        let (mut app, sid) = make_app();
        app.pending_statement_delete = Some(sid + 1000);
        render_import(&mut app);
        assert_eq!(app.pending_statement_delete, None);
        assert_eq!(app.db.list_statements().unwrap().len(), 1);
    }

    #[test]
    fn cascade_breakdown_includes_fuzzy_in_app_and_backend() {
        let stats = CascadeStats {
            total: 12,
            user_rule: 2,
            merchant_memory: 1,
            builtin_rule: 3,
            fuzzy_keyword: 2,
            embedding_match: 1,
            llm_classified: 1,
            in_app_model: 1,
            needs_review: 1,
            uncategorized: 0,
            ollama_available: true,
            active_backend: "llama.cpp:qwen2.5".into(),
        };
        let s = format_cascade_breakdown(&stats);
        assert!(s.contains("2 fuzzy"));
        assert!(s.contains("1 in-app model"));
        assert!(s.contains("Backend: llama.cpp:qwen2.5"));
    }

    #[test]
    fn summarize_session_log_counts_all_statuses() {
        let entries = vec![
            ImportLogEntry {
                path: PathBuf::from("a.pdf"),
                filename: "a.pdf".into(),
                status: ImportEntryStatus::SkippedDuplicate {
                    sha256: "abc".into(),
                    statement_id: 1,
                },
            },
            ImportLogEntry {
                path: PathBuf::from("b.pdf"),
                filename: "b.pdf".into(),
                status: ImportEntryStatus::Error("bad pdf".into()),
            },
            ImportLogEntry {
                path: PathBuf::from("c.csv"),
                filename: "c.csv".into(),
                status: ImportEntryStatus::NeedsConfirmation {
                    candidates: vec![],
                    selected_parser: "amex_csv".into(),
                    selected_account_id: None,
                    account_required: false,
                },
            },
        ];
        let summary = summarize_session_log(&entries);
        assert_eq!(summary.total_files, 3);
        assert_eq!(summary.imported_files, 0);
        assert_eq!(summary.duplicate_files, 1);
        assert_eq!(summary.needs_confirmation, 1);
        assert_eq!(summary.error_files, 1);
    }
}
