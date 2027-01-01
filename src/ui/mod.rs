mod accounts;
pub mod burn_screen;
pub mod goals_screen;
pub mod import_screen;
mod overview;
pub mod review_screen;
pub mod settings_screen;
mod shell;
pub mod spending_screen;
pub mod theme;
pub mod transactions_screen;

use crate::categorize::{run_categorization_cascade_with_progress, CascadeStats};
use crate::config::AppConfig;
use crate::crypto::{KeySource, MasterKey};
use crate::db::Database;
use crate::import::all_parsers;
use crate::import::pipeline::ImportOutcome;
use crate::models::Account;
use crate::ui::burn_screen::BurnScreenState;
use crate::ui::goals_screen::GoalsScreenState;
use crate::ui::import_screen::{ImportEntryStatus, ImportLogEntry};
use crate::ui::settings_screen::SettingsState;
use crate::ui::spending_screen::SpendingState;
use crate::ui::theme::{
    apply_theme, semantic_color, status_badge, subtle_text_color, ACCENT_BLUE, INCOME_GREEN,
    SPEND_RED, WARN_AMBER,
};
use crate::ui::transactions_screen::TransactionsState;
use crate::{import_and_categorize_batch, BatchFileRequest, BatchImportEvent, BatchImportSummary};
use egui::{Color32, RichText, Stroke, Vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Import,
    Transactions,
    Review,
    Spending,
    BurnAndCashFlow,
    Goals,
    Settings,
}

/// Modal state for the global Drag-and-Drop / Upload Statements dialog.
#[derive(Debug, Clone)]
pub struct UploadDialogState {
    pub open: bool,
    pub files: Vec<PathBuf>,
    pub rejected_files: Vec<String>,
    pub forced_parser: Option<String>,
    pub forced_account_id: Option<i64>,
    pub use_llm: bool,
}

impl Default for UploadDialogState {
    fn default() -> Self {
        Self {
            open: false,
            files: Vec::new(),
            rejected_files: Vec::new(),
            forced_parser: None,
            forced_account_id: None,
            use_llm: true,
        }
    }
}

/// Live progress indicator for non-blocking background import and categorization tasks.
#[derive(Debug, Clone)]
pub struct BackgroundJobProgress {
    pub title: String,
    pub detail: String,
    pub completed: usize,
    pub total: usize,
    pub cancel_flag: Arc<AtomicBool>,
}

enum BackgroundMsg {
    Progress {
        title: String,
        detail: String,
        completed: usize,
        total: usize,
    },
    ImportFileFinished {
        index: usize,
        total: usize,
        path: PathBuf,
        filename: String,
        outcome: Result<ImportOutcome, String>,
    },
    ImportBatchFinished(BatchImportSummary),
    CategorizeFinished(CascadeStats),
    JobError(String),
}

pub struct FinanceApp {
    pub db: Database,
    pub config: AppConfig,
    pub master_key: MasterKey,
    pub key_source: KeySource,
    pub active_screen: Screen,
    pub dark_mode: bool,
    pub use_ollama_on_import: bool,
    pub import_log: Vec<ImportLogEntry>,
    pub txns_state: TransactionsState,
    pub review_selected_cats: HashMap<String, Option<i64>>,
    purchase_review: review_screen::PurchaseReview,
    pub spending_state: SpendingState,
    pub burn_state: BurnScreenState,
    pub goals_state: GoalsScreenState,
    pub settings_state: SettingsState,
    pub toast: Option<(String, bool)>,
    pub cached_review_count: usize,
    pub dirty: bool,
    pub db_revision: u64,
    db_data_version: Option<i64>,
    pub upload_dialog: UploadDialogState,
    pub bg_progress: Option<BackgroundJobProgress>,
    pub last_batch_cascade: Option<CascadeStats>,
    last_import_receipt: Option<String>,
    pub pending_statement_delete: Option<i64>,
    bg_rx: Option<Receiver<BackgroundMsg>>,
    bg_cancellable: bool,
}

impl FinanceApp {
    pub fn new(
        db: Database,
        config: AppConfig,
        master_key: MasterKey,
        key_source: KeySource,
    ) -> Self {
        let dark_mode = !config.light_mode;
        let db_data_version = db_data_version(&db);
        let mut app = Self {
            config,
            master_key,
            key_source,
            active_screen: if db
                .conn()
                .query_row("SELECT EXISTS(SELECT 1 FROM transactions)", [], |r| {
                    r.get(0)
                })
                .unwrap_or(false)
            {
                Screen::Spending
            } else {
                Screen::Import
            },
            db,
            dark_mode,
            use_ollama_on_import: true,
            import_log: Vec::new(),
            txns_state: TransactionsState::default(),
            review_selected_cats: HashMap::new(),
            purchase_review: Default::default(),
            spending_state: SpendingState::default(),
            burn_state: BurnScreenState::default(),
            goals_state: GoalsScreenState::default(),
            settings_state: SettingsState::default(),
            toast: None,
            cached_review_count: 0,
            dirty: true,
            db_revision: 0,
            db_data_version,
            upload_dialog: UploadDialogState::default(),
            bg_progress: None,
            last_batch_cascade: None,
            last_import_receipt: None,
            pending_statement_delete: None,
            bg_rx: None,
            bg_cancellable: true,
        };
        app.refresh_counts();
        app
    }

    pub fn set_toast(&mut self, msg: impl Into<String>, is_error: bool) {
        self.toast = Some((msg.into(), is_error));
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
        self.db_revision = self.db_revision.wrapping_add(1);
    }

    pub fn is_background_busy(&self) -> bool {
        self.bg_progress.is_some() || self.bg_rx.is_some()
    }

    /// Filter dropped or picked statement paths (`.csv` / `.pdf` case-insensitive),
    /// deduplicate against currently staged files, record unsupported filenames,
    /// sync `use_llm`, and open the global Upload Statements modal.
    pub fn open_upload_dialog(&mut self, paths: Vec<PathBuf>) {
        for path in paths {
            if is_supported_statement_path(&path) {
                if !self
                    .upload_dialog
                    .files
                    .iter()
                    .any(|existing| existing == &path)
                {
                    self.upload_dialog.files.push(path);
                }
            } else {
                let name = path
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| path.display().to_string());
                if !self.upload_dialog.rejected_files.contains(&name) {
                    self.upload_dialog.rejected_files.push(name);
                }
            }
        }
        self.upload_dialog.use_llm = self.use_ollama_on_import;
        self.upload_dialog.open = true;
    }

    /// Launches a non-blocking background thread to import a batch of statements,
    /// link internal transfers once, and run the categorization cascade once.
    pub fn start_background_import(
        &mut self,
        ctx: &egui::Context,
        requests: Vec<BatchFileRequest>,
        use_llm: bool,
    ) {
        if requests.is_empty() {
            return;
        }
        if self.is_background_busy() {
            self.set_toast(
                "A background task is already running. Please wait or cancel it first.",
                true,
            );
            return;
        }

        let total = requests.len();
        let cancel_flag = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<BackgroundMsg>();

        self.bg_progress = Some(BackgroundJobProgress {
            title: format!("Importing {} statement(s)…", total),
            detail: "Opening local encrypted database…".to_string(),
            completed: 0,
            total,
            cancel_flag: Arc::clone(&cancel_flag),
        });
        self.bg_rx = Some(rx);
        self.bg_cancellable = true;

        let bg_config = self.config.clone();
        let bg_key = self.master_key.clone();
        let bg_ctx = ctx.clone();

        let spawn_res = std::thread::Builder::new()
            .name("tally-bg-import".to_string())
            .spawn(move || {
                let bg_db = match Database::open(&bg_config.db_path, Some(&bg_key)) {
                    Ok(db) => db,
                    Err(e) => {
                        let _ = tx.send(BackgroundMsg::JobError(format!(
                            "Background import failed to open database: {}",
                            e
                        )));
                        bg_ctx.request_repaint();
                        return;
                    }
                };

                let total_files = requests.len();
                let res = import_and_categorize_batch(
                    &bg_db,
                    &bg_config,
                    Some(&bg_key),
                    &requests,
                    use_llm,
                    Some(&cancel_flag),
                    |ev| {
                        match ev {
                            BatchImportEvent::Started { total_files } => {
                                let _ = tx.send(BackgroundMsg::Progress {
                                    title: format!("Importing {} statement(s)…", total_files),
                                    detail: "Preparing statement batch…".to_string(),
                                    completed: 0,
                                    total: total_files.max(1),
                                });
                            }
                            BatchImportEvent::FileStarting {
                                index,
                                total,
                                filename,
                            } => {
                                let _ = tx.send(BackgroundMsg::Progress {
                                    title: format!(
                                        "Importing Statements ({}/{})",
                                        index + 1,
                                        total
                                    ),
                                    detail: format!("Parsing {}…", filename),
                                    completed: index,
                                    total: total.max(1),
                                });
                            }
                            BatchImportEvent::FileFinished {
                                index,
                                total,
                                path,
                                filename,
                                outcome,
                            } => {
                                let _ = tx.send(BackgroundMsg::ImportFileFinished {
                                    index,
                                    total: total.max(1),
                                    path,
                                    filename,
                                    outcome,
                                });
                            }
                            BatchImportEvent::LinkingTransfers => {
                                let _ = tx.send(BackgroundMsg::Progress {
                                    title: "Linking Internal Transfers…".to_string(),
                                    detail: "Matching cross-account transfers & payments…"
                                        .to_string(),
                                    completed: total_files,
                                    total: total_files.max(1),
                                });
                            }
                            BatchImportEvent::TransfersLinked { linked_pairs } => {
                                let _ = tx.send(BackgroundMsg::Progress {
                                    title: "Internal Transfers Linked".to_string(),
                                    detail: format!("Linked {} transfer pair(s)", linked_pairs),
                                    completed: total_files,
                                    total: total_files.max(1),
                                });
                            }
                            BatchImportEvent::Categorizing { total_new_txns } => {
                                let _ = tx.send(BackgroundMsg::Progress {
                                    title: "Categorizing Transactions…".to_string(),
                                    detail: format!(
                                        "Running local cascade on {} new transaction(s)…",
                                        total_new_txns
                                    ),
                                    completed: 0,
                                    total: total_new_txns.max(1),
                                });
                            }
                            BatchImportEvent::CategorizationProgress {
                                phase,
                                current,
                                total,
                            } => {
                                let _ = tx.send(BackgroundMsg::Progress {
                                    title: format!("Categorizing ({})", phase),
                                    detail: format!("{} / {} transactions", current, total),
                                    completed: current,
                                    total: total.max(1),
                                });
                            }
                            BatchImportEvent::Finished(_) => {}
                        }
                        bg_ctx.request_repaint();
                    },
                );

                match res {
                    Ok(summary) => {
                        let _ = tx.send(BackgroundMsg::ImportBatchFinished(summary));
                    }
                    Err(e) => {
                        let _ = tx.send(BackgroundMsg::JobError(format!(
                            "Batch import failed: {}",
                            e
                        )));
                    }
                }
                bg_ctx.request_repaint();
            });

        if let Err(e) = spawn_res {
            self.bg_progress = None;
            self.bg_rx = None;
            self.set_toast(
                format!("Failed to start background import thread: {}", e),
                true,
            );
        }
    }

    /// Launches a non-blocking background thread to categorize all uncategorized transactions.
    pub fn start_background_categorize(&mut self, ctx: &egui::Context, use_llm: bool) {
        self.start_background_categorize_targets(ctx, use_llm, None);
    }

    /// Launches the categorization cascade for a specified set of non-user transactions.
    pub fn start_background_categorize_for_ids(
        &mut self,
        ctx: &egui::Context,
        use_llm: bool,
        txn_ids: Vec<i64>,
    ) {
        self.start_background_categorize_targets(ctx, use_llm, Some(txn_ids));
    }

    fn start_background_categorize_targets(
        &mut self,
        ctx: &egui::Context,
        use_llm: bool,
        txn_ids: Option<Vec<i64>>,
    ) {
        if self.is_background_busy() {
            self.set_toast(
                "A background task is already running. Please wait or cancel it first.",
                true,
            );
            return;
        }

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<BackgroundMsg>();

        self.bg_progress = Some(BackgroundJobProgress {
            title: "Categorizing Transactions…".to_string(),
            detail: "Starting local categorization cascade…".to_string(),
            completed: 0,
            total: 1,
            cancel_flag,
        });
        self.bg_rx = Some(rx);
        // The categorization cascade has no cancellation hook, so do not offer Cancel.
        self.bg_cancellable = false;

        let bg_config = self.config.clone();
        let bg_key = self.master_key.clone();
        let bg_ctx = ctx.clone();

        let spawn_res = std::thread::Builder::new()
            .name("tally-bg-categorize".to_string())
            .spawn(move || {
                let bg_db = match Database::open(&bg_config.db_path, Some(&bg_key)) {
                    Ok(db) => db,
                    Err(e) => {
                        let _ = tx.send(BackgroundMsg::JobError(format!(
                            "Background categorization failed to open database: {}",
                            e
                        )));
                        bg_ctx.request_repaint();
                        return;
                    }
                };

                let res = run_categorization_cascade_with_progress(
                    &bg_db,
                    &bg_config,
                    txn_ids.as_deref(),
                    use_llm,
                    |p| {
                        let _ = tx.send(BackgroundMsg::Progress {
                            title: format!("Categorizing ({})", p.phase),
                            detail: format!("{} / {} transactions", p.current, p.total),
                            completed: p.current,
                            total: p.total.max(1),
                        });
                        bg_ctx.request_repaint();
                    },
                );

                match res {
                    Ok(stats) => {
                        let _ = tx.send(BackgroundMsg::CategorizeFinished(stats));
                    }
                    Err(e) => {
                        let _ = tx.send(BackgroundMsg::JobError(format!(
                            "Categorization cascade failed: {}",
                            e
                        )));
                    }
                }
                bg_ctx.request_repaint();
            });

        if let Err(e) = spawn_res {
            self.bg_progress = None;
            self.bg_rx = None;
            self.set_toast(
                format!("Failed to start categorization thread: {}", e),
                true,
            );
        }
    }

    /// Drains any pending background worker messages and updates UI state incrementally.
    pub fn poll_background_jobs(&mut self, ctx: &egui::Context) {
        let mut messages = Vec::new();
        let mut disconnected = false;

        if let Some(ref rx) = self.bg_rx {
            loop {
                match rx.try_recv() {
                    Ok(msg) => messages.push(msg),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }

        let mut finished_job = false;

        for msg in messages {
            match msg {
                BackgroundMsg::Progress {
                    title,
                    detail,
                    completed,
                    total,
                } => {
                    if let Some(ref mut prog) = self.bg_progress {
                        prog.title = title;
                        prog.detail = detail;
                        prog.completed = completed;
                        prog.total = total.max(1);
                    }
                }
                BackgroundMsg::ImportFileFinished {
                    index,
                    total,
                    path,
                    filename,
                    outcome,
                } => {
                    let entry = outcome_to_log_entry(path, filename.clone(), outcome);
                    self.import_log.insert(0, entry);
                    if let Some(ref mut prog) = self.bg_progress {
                        prog.completed = index + 1;
                        prog.total = total.max(1);
                        prog.detail = format!("Finished {}", filename);
                    }
                    self.mark_dirty();
                }
                BackgroundMsg::ImportBatchFinished(summary) => {
                    if let Some(ref cascade) = summary.cascade {
                        self.last_batch_cascade = Some(cascade.clone());
                        // For single-file batches, also attach cascade directly to that entry card.
                        if summary.imported_files == 1 {
                            if let Some(entry) = self.import_log.iter_mut().find(|e| {
                                matches!(
                                    e.status,
                                    ImportEntryStatus::Imported { cascade: None, .. }
                                )
                            }) {
                                if let ImportEntryStatus::Imported {
                                    cascade: ref mut entry_cascade,
                                    ..
                                } = entry.status
                                {
                                    *entry_cascade = Some(cascade.clone());
                                }
                            }
                        }
                    }

                    let toast_msg = format_batch_summary_toast(&summary);
                    self.last_import_receipt = Some(toast_msg.clone());
                    let is_err = summary.error_files > 0 && summary.imported_files == 0;
                    self.set_toast(toast_msg, is_err);
                    self.mark_dirty();
                    finished_job = true;
                }
                BackgroundMsg::CategorizeFinished(stats) => {
                    self.last_batch_cascade = Some(stats.clone());
                    self.set_toast(
                        format!(
                            "Checked {} transactions · {} need a category review",
                            stats.total, stats.needs_review,
                        ),
                        false,
                    );
                    self.mark_dirty();
                    finished_job = true;
                }
                BackgroundMsg::JobError(err) => {
                    self.set_toast(err, true);
                    self.mark_dirty();
                    finished_job = true;
                }
            }
        }

        if finished_job || disconnected {
            if !finished_job {
                self.set_toast(
                    "Background task stopped unexpectedly before finishing.",
                    true,
                );
                self.mark_dirty();
            }
            self.bg_progress = None;
            self.bg_rx = None;
            self.bg_cancellable = true;
            ctx.request_repaint();
        }
    }

    fn refresh_counts(&mut self) {
        if self.dirty {
            match self.purchase_review.refresh(&self.db) {
                Ok(count) => self.cached_review_count = count,
                Err(e) => self.set_toast(format!("Could not load review queue: {e}"), true),
            }
            self.dirty = false;
        }
    }

    fn refresh_for_external_writes(&mut self) {
        if let Some(version) = db_data_version(&self.db) {
            if self.db_data_version.replace(version) != Some(version) {
                self.mark_dirty();
            }
        }
    }

    /// Drives the complete application UI for one egui frame.
    /// Exposed publicly so headless visual tests can render any screen directly.
    pub fn render_ui(&mut self, ui: &mut egui::Ui) {
        let duration = if self.config.reduce_motion {
            0.001
        } else {
            0.16
        };
        if ui.ctx().global_style().animation_time != duration {
            ui.ctx().global_style_mut(|s| s.animation_time = duration);
        }
        self.poll_background_jobs(ui.ctx());
        goals_screen::poll_advisor_jobs(self);
        settings_screen::poll_settings_jobs(self);
        self.refresh_for_external_writes();
        self.refresh_counts();

        // Keyboard shortcut: Ctrl+Z for Undo
        // Skipped while a text field has focus so Ctrl+Z there only undoes typing.
        if !ui.egui_wants_keyboard_input()
            && ui
                .input(|i| i.modifiers.command && !i.modifiers.shift && i.key_pressed(egui::Key::Z))
        {
            match self.db.undo_last_category_edit() {
                Ok(Some(msg)) => {
                    self.set_toast(msg, false);
                    self.mark_dirty();
                }
                Ok(None) => self.set_toast("Nothing to undo", false),
                Err(e) => self.set_toast(format!("Undo failed: {}", e), true),
            }
        }

        // Global drag-and-drop file capture (works on ANY screen!)
        let dropped: Vec<PathBuf> = ui.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            self.open_upload_dialog(dropped);
        }

        // Non-blocking top background job progress bar (visible on ALL screens)
        if let Some(prog) = self.bg_progress.clone() {
            let frac = if prog.total == 0 {
                0.0
            } else {
                (prog.completed as f32 / prog.total as f32).clamp(0.0, 1.0)
            };
            let is_cancelling = prog.cancel_flag.load(Ordering::Relaxed);
            let dark = ui.global_style().visuals.dark_mode;
            let bar_fill = if dark {
                Color32::from_rgb(24, 34, 52)
            } else {
                Color32::from_rgb(232, 241, 254)
            };
            let accent = semantic_color(ACCENT_BLUE, dark);
            let subtle = subtle_text_color(dark);

            egui::Panel::top("bg_progress_bar")
                .frame(
                    egui::Frame::new()
                        .fill(bar_fill)
                        .inner_margin(egui::Margin::symmetric(16, 8))
                        .stroke(Stroke::new(
                            1.0_f32,
                            Color32::from_rgba_unmultiplied(
                                accent.r(),
                                accent.g(),
                                accent.b(),
                                120,
                            ),
                        )),
                )
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(RichText::new(&prog.title).strong().color(accent));
                        ui.add(
                            egui::ProgressBar::new(frac)
                                .desired_width(180.0)
                                .show_percentage(),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(if is_cancelling {
                                    "Cancelling…"
                                } else {
                                    prog.detail.as_str()
                                })
                                .size(12.0)
                                .color(subtle),
                            )
                            .truncate(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if self.bg_cancellable
                                && ui
                                    .add_enabled(!is_cancelling, egui::Button::new("Cancel"))
                                    .clicked()
                            {
                                prog.cancel_flag.store(true, Ordering::Relaxed);
                                if let Some(ref mut live) = self.bg_progress {
                                    live.detail = "Cancelling after current step…".to_string();
                                }
                            }
                        });
                    });
                });

            ui.request_repaint_after(Duration::from_millis(80));
        }

        shell::sidebar(self, ui);
        // Bottom toast status bar
        if let Some((msg, is_err)) = self.toast.clone() {
            egui::Panel::bottom("toast_bar").show(ui, |ui| {
                ui.horizontal(|ui| {
                    let col = semantic_color(
                        if is_err { SPEND_RED } else { INCOME_GREEN },
                        self.dark_mode,
                    );
                    let msg_col = if is_err {
                        semantic_color(WARN_AMBER, self.dark_mode)
                    } else {
                        col
                    };
                    ui.label(RichText::new(if is_err { "●" } else { "✓" }).color(col));
                    ui.add(egui::Label::new(RichText::new(msg).color(msg_col)).wrap());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Dismiss").clicked() {
                            self.toast = None;
                        }
                    });
                });
            });
        }

        // Main screen content with comfortable inner padding
        let margin = if ui.content_rect().width() < 1120. {
            26
        } else {
            44
        };
        let central_frame = egui::Frame::central_panel(&ui.global_style())
            .inner_margin(egui::Margin::symmetric(margin, 28));
        egui::CentralPanel::default()
            .frame(central_frame)
            .show(ui, |ui| {
                let ctx = ui.ctx().clone();
                shell::header(self, ui);
                match self.active_screen {
                    Screen::Import => import_screen::show(self, ui, &ctx),
                    Screen::Transactions => transactions_screen::show(self, ui),
                    Screen::Review => review_screen::show(self, ui),
                    Screen::Spending => spending_screen::show(self, ui),
                    Screen::BurnAndCashFlow => burn_screen::show(self, ui),
                    Screen::Goals => goals_screen::show(self, ui),
                    Screen::Settings => settings_screen::show(self, ui),
                }
            });

        // Global Upload Statements modal dialog
        if self.upload_dialog.open {
            self.render_upload_dialog(ui.ctx());
        } else {
            transactions_screen::detail(self, ui.ctx());
        }

        // Full-viewport drag-and-drop hover overlay (works over ANY screen)
        if ui.input(|i| !i.raw.hovered_files.is_empty()) {
            render_global_dnd_overlay(ui.ctx());
        }
        // Cover menus, table rows and custom controls as well as standard buttons.
        let ctx = ui.ctx();
        if ctx.output(|o| o.cursor_icon == egui::CursorIcon::Default) {
            let hovered = ctx.interaction_snapshot(|s| s.hovered.clone());
            if hovered.iter().any(|&id| {
                ctx.read_response(id).is_some_and(|r| {
                    r.enabled() && r.sense.senses_click() && !r.sense.senses_drag()
                })
            }) {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
        }
    }

    fn render_upload_dialog(&mut self, ctx: &egui::Context) {
        let screen_rect = ctx.content_rect();
        let max_w = (screen_rect.width() - 48.0).clamp(320.0, 620.0);
        let max_h = (screen_rect.height() - 48.0).clamp(300.0, 560.0);
        let default_w = max_w.min(560.0);
        let dark = ctx.global_style().visuals.dark_mode;
        let subtle = subtle_text_color(dark);
        let warn_col = semantic_color(WARN_AMBER, dark);

        let accounts: Vec<Account> = self.db.list_accounts().unwrap_or_default();
        let parser_names: Vec<String> =
            all_parsers().iter().map(|p| p.name().to_string()).collect();
        let busy = self.is_background_busy();

        let mut keep_open = true;
        let mut cancel_clicked = false;
        let mut import_clicked = false;
        let mut add_more_paths: Vec<PathBuf> = Vec::new();

        // Translucent dark backdrop scrim so the modal stands out cleanly from background UI
        egui::Area::new(egui::Id::unique("upload_dialog_scrim"))
            .order(egui::Order::Middle)
            .fixed_pos(egui::Pos2::ZERO)
            .interactable(false)
            .show(ctx, |ui| {
                ui.painter()
                    .rect_filled(screen_rect, 0.0, Color32::from_black_alpha(115));
            });

        egui::Window::new("Import statements")
            .open(&mut keep_open)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .default_width(default_w)
            .max_width(max_w)
            .max_height(max_h)
            .show(ctx, |ui| {
                ui.set_min_width((default_w - 28.0).max(280.0));

                let pdf_count = self
                    .upload_dialog
                    .files
                    .iter()
                    .filter(|p| is_extension(p, "pdf"))
                    .count();
                let csv_count = self
                    .upload_dialog
                    .files
                    .iter()
                    .filter(|p| is_extension(p, "csv"))
                    .count();
                let total_count = self.upload_dialog.files.len();

                // Summary header
                ui.horizontal_wrapped(|ui| {
                    let summary_txt = if total_count == 0 {
                        "No statement files staged yet.".to_string()
                    } else {
                        format!(
                            "{} statement file{} ready ({} PDF, {} CSV)",
                            total_count,
                            if total_count == 1 { "" } else { "s" },
                            pdf_count,
                            csv_count
                        )
                    };
                    ui.label(RichText::new(summary_txt).size(14.0).strong());

                    if !self.upload_dialog.rejected_files.is_empty() {
                        status_badge(
                            ui,
                            &format!(
                                "{} unsupported skipped",
                                self.upload_dialog.rejected_files.len()
                            ),
                            WARN_AMBER,
                        );
                    }
                });

                if !self.upload_dialog.rejected_files.is_empty() {
                    let preview = self
                        .upload_dialog
                        .rejected_files
                        .iter()
                        .take(4)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ");
                    let suffix = if self.upload_dialog.rejected_files.len() > 4 {
                        format!(" (+{} more)", self.upload_dialog.rejected_files.len() - 4)
                    } else {
                        String::new()
                    };
                    ui.label(
                        RichText::new(format!(
                            "Skipped non-CSV/PDF: {}{}",
                            preview, suffix
                        ))
                        .size(11.5)
                        .color(warn_col),
                    );
                }

                ui.add_space(4.0);

                // File staging list
                let mut remove_idx: Option<usize> = None;
                egui::Frame::group(ui.style())
                    .corner_radius(6.0)
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        if self.upload_dialog.files.is_empty() {
                            ui.label(
                                RichText::new(
                                    "Drop PDF or CSV statements here or click \"+ Add More Files…\" below.",
                                )
                                .color(subtle),
                            );
                        } else {
                            egui::ScrollArea::vertical()
                                .id_salt("upload_dialog_files_scroll")
                                .max_height(240.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    for (idx, path) in self.upload_dialog.files.iter().enumerate() {
                                        let is_pdf = is_extension(path, "pdf");
                                        let badge_txt = if is_pdf { "PDF" } else { "CSV" };
                                        let badge_col = if is_pdf { ACCENT_BLUE } else { INCOME_GREEN };
                                        let filename = path
                                            .file_name()
                                            .map(|s| s.to_string_lossy().to_string())
                                            .unwrap_or_else(|| path.display().to_string());
                                        let size_str = std::fs::metadata(path)
                                            .map(|m| format_file_size(m.len()))
                                            .unwrap_or_else(|_| "—".to_string());

                                        ui.horizontal(|ui| {
                                            status_badge(ui, badge_txt, badge_col);
                                            ui.add(
                                                egui::Label::new(RichText::new(&filename).size(12.5))
                                                    .truncate(),
                                            )
                                            .on_hover_text(path.display().to_string());

                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui
                                                        .small_button("×")
                                                        .on_hover_text("Remove file")
                                                        .clicked()
                                                    {
                                                        remove_idx = Some(idx);
                                                    }
                                                    ui.label(
                                                        RichText::new(size_str)
                                                            .size(11.5)
                                                            .color(subtle),
                                                    );
                                                },
                                            );
                                        });
                                    }
                                });
                        }
                    });

                if let Some(idx) = remove_idx {
                    if idx < self.upload_dialog.files.len() {
                        self.upload_dialog.files.remove(idx);
                    }
                }

                // Toolbar: Add More Files / Clear All
                ui.horizontal_wrapped(|ui| {
                    if ui.button("+ Add More Files…").clicked() {
                        if let Some(picked) = rfd::FileDialog::new()
                            .add_filter("Statements", &["pdf", "csv"])
                            .pick_files()
                        {
                            add_more_paths = picked;
                        }
                    }
                    if ui
                        .add_enabled(
                            !self.upload_dialog.files.is_empty()
                                || !self.upload_dialog.rejected_files.is_empty(),
                            egui::Button::new("Clear All"),
                        )
                        .clicked()
                    {
                        self.upload_dialog.files.clear();
                        self.upload_dialog.rejected_files.clear();
                    }
                });

                ui.separator();

                ui.label("Tally detects each account and categorizes purchases on this device. Duplicate files are skipped.");
                ui.collapsing("Advanced import options",|ui|{
                ui.checkbox(
                    &mut self.upload_dialog.use_llm,
                    "Use optional local model alongside built-in categorization",
                );

                ui.horizontal_wrapped(|ui| {
                    ui.label("File format:");
                    let parser_lbl = self
                        .upload_dialog
                        .forced_parser
                        .as_deref()
                        .unwrap_or("Auto-detect (Recommended)");
                    egui::ComboBox::from_id_salt("upload_dialog_parser")
                        .selected_text(parser_lbl)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.upload_dialog.forced_parser,
                                None,
                                "Auto-detect (Recommended)",
                            );
                            for pname in &parser_names {
                                ui.selectable_value(
                                    &mut self.upload_dialog.forced_parser,
                                    Some(pname.clone()),
                                    pname,
                                );
                            }
                        });

                    if total_count>1{
                        self.upload_dialog.forced_account_id=None;
                        ui.label("Each file will use its own account.");
                        return;
                    }
                    ui.label("Account:");
                    let acc_lbl = self
                        .upload_dialog
                        .forced_account_id
                        .and_then(|id| accounts.iter().find(|a| a.id == id))
                        .map(|a| a.nickname.clone())
                        .unwrap_or_else(|| "Auto-detect from file".to_string());
                    egui::ComboBox::from_id_salt("upload_dialog_account")
                        .selected_text(acc_lbl)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.upload_dialog.forced_account_id,
                                None,
                                "Auto-detect from file",
                            );
                            for a in &accounts {
                                ui.selectable_value(
                                    &mut self.upload_dialog.forced_account_id,
                                    Some(a.id),
                                    &a.nickname,
                                );
                            }
                        });
                });

                });
                if self.upload_dialog.forced_account_id.is_some() && total_count>1{
                    self.upload_dialog.forced_account_id=None;
                }
                if self.upload_dialog.forced_account_id.is_some() || self.upload_dialog.forced_parser.is_some(){
                    ui.colored_label(warn_col,"Manual import settings are active. Check Advanced import options before importing.");
                }
                if busy {
                    ui.label(
                        RichText::new(
                            "A background task is currently running. Wait for it to finish before starting a new import.",
                        )
                        .size(11.5)
                        .color(warn_col),
                    );
                }

                ui.add_space(6.0);

                // Action Bar
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let count = self.upload_dialog.files.len();
                        let import_lbl = format!(
                            "Import {} File{}",
                            count,
                            if count == 1 { "" } else { "s" }
                        );
                        let primary_btn = egui::Button::new(
                            RichText::new(import_lbl).strong().color(Color32::WHITE),
                        )
                        .fill(ACCENT_BLUE);
                        if ui
                            .add_enabled(count > 0 && !busy, primary_btn)
                            .clicked()
                        {
                            import_clicked = true;
                        }
                        if ui.button("Cancel").clicked() {
                            cancel_clicked = true;
                        }
                    });
                });
            });

        if !add_more_paths.is_empty() {
            self.open_upload_dialog(add_more_paths);
        }

        if import_clicked {
            let forced_parser = self.upload_dialog.forced_parser.clone();
            let forced_account_id = self.upload_dialog.forced_account_id;
            let use_llm = self.upload_dialog.use_llm;
            self.use_ollama_on_import = use_llm;

            let requests: Vec<BatchFileRequest> = self
                .upload_dialog
                .files
                .drain(..)
                .map(|path| BatchFileRequest {
                    path,
                    forced_parser: forced_parser.clone(),
                    forced_account_id,
                })
                .collect();
            self.upload_dialog = UploadDialogState::default();
            self.active_screen = Screen::Import;
            self.start_background_import(ctx, requests, use_llm);
        } else if !keep_open || cancel_clicked {
            // Also drops any forced parser/account so they cannot leak into the next batch.
            self.upload_dialog = UploadDialogState::default();
        }
    }
}

impl eframe::App for FinanceApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render_ui(ui);
    }

    fn on_exit(&mut self) {
        crate::categorize::local_runtime::shutdown_global_llama_manager();
    }
}

fn render_global_dnd_overlay(ctx: &egui::Context) {
    let screen_rect = ctx.content_rect();
    egui::Area::new(egui::Id::unique("global_dnd_overlay"))
        .order(egui::Order::Foreground)
        .fixed_pos(screen_rect.min)
        .interactable(false)
        .show(ctx, |ui| {
            let painter = ui.painter();
            painter.rect_filled(
                screen_rect,
                0.0,
                Color32::from_rgba_unmultiplied(12, 18, 30, 185),
            );

            let card_size = Vec2::new((screen_rect.width() - 64.0).clamp(280.0, 440.0), 148.0);
            let card_rect = egui::Rect::from_center_size(screen_rect.center(), card_size);
            let dark = ctx.global_style().visuals.dark_mode;
            let card_bg = if dark {
                Color32::from_rgb(24, 31, 45)
            } else {
                Color32::from_rgb(248, 251, 255)
            };
            let accent = semantic_color(ACCENT_BLUE, dark);
            let subtle = subtle_text_color(dark);

            painter.rect(
                card_rect,
                12.0,
                card_bg,
                Stroke::new(2.0_f32, accent),
                egui::StrokeKind::Inside,
            );

            ui.scope_builder(egui::UiBuilder::new().max_rect(card_rect), |ui| {
                ui.centered_and_justified(|ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(34.0);
                        ui.label(
                            RichText::new("Drop CSV or PDF Statements")
                                .size(20.0)
                                .strong()
                                .color(accent),
                        );
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("Release to open the Upload Dialog")
                                .size(13.5)
                                .color(subtle),
                        );
                    });
                });
            });
        });
}

fn outcome_to_log_entry(
    path: PathBuf,
    filename: String,
    outcome: Result<ImportOutcome, String>,
) -> ImportLogEntry {
    match outcome {
        Ok(ImportOutcome::Imported(summary)) => ImportLogEntry {
            path,
            filename,
            status: ImportEntryStatus::Imported {
                summary,
                cascade: None,
                transfer_linking_deferred: true,
            },
        },
        Ok(ImportOutcome::SkippedDuplicateFile {
            sha256,
            statement_id,
        }) => ImportLogEntry {
            path,
            filename,
            status: ImportEntryStatus::SkippedDuplicate {
                sha256,
                statement_id,
            },
        },
        Ok(ImportOutcome::NeedsConfirmation {
            candidates,
            account_required,
            ..
        }) => {
            let default_p = candidates
                .first()
                .map(|(n, _)| n.clone())
                .unwrap_or_else(|| "amex_csv".to_string());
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
        Err(err) => ImportLogEntry {
            path,
            filename,
            status: ImportEntryStatus::Error(err),
        },
    }
}

fn format_batch_summary_toast(summary: &BatchImportSummary) -> String {
    let prefix = if summary.cancelled {
        "Import cancelled"
    } else {
        "Import complete"
    };
    let mut parts = vec![format!(
        "{} of {} files imported",
        summary.imported_files, summary.total_files
    )];
    if summary.total_inserted_txns > 0 {
        parts.push(format!("{} new transactions", summary.total_inserted_txns));
    }
    if summary.linked_transfers > 0 {
        parts.push(format!("{} transfers linked", summary.linked_transfers));
    }
    if summary.duplicate_files > 0 {
        parts.push(format!("{} duplicate(s)", summary.duplicate_files));
    }
    if summary.confirmation_needed > 0 {
        parts.push(format!("{} need confirmation", summary.confirmation_needed));
    }
    if summary.error_files > 0 {
        parts.push(format!("{} error(s)", summary.error_files));
    }
    if let Some(error) = &summary.categorization_error {
        parts.push(format!(
            "Categorization failed: {error}. Run Categorize to retry."
        ));
    }
    if let Some(ref c) = summary.cascade {
        if c.needs_review > 0 {
            parts.push(format!("{} need a category review", c.needs_review));
        }
    }
    format!("{}: {}", prefix, parts.join(" • "))
}

fn db_data_version(db: &Database) -> Option<i64> {
    db.conn()
        .query_row("PRAGMA data_version", [], |row| row.get(0))
        .ok()
}

fn is_extension(path: &Path, ext: &str) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

fn is_supported_statement_path(path: &Path) -> bool {
    is_extension(path, "csv") || is_extension(path, "pdf")
}

fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

pub fn launch_desktop_app(
    db: Database,
    config: AppConfig,
    master_key: MasterKey,
    key_source: KeySource,
) -> anyhow::Result<()> {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../../assets/tally-icon.png"))?;
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Tally")
            .with_icon(icon)
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([960.0, 640.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Tally",
        options,
        Box::new(move |cc| {
            apply_theme(&cc.egui_ctx, !config.light_mode);
            Ok(Box::new(FinanceApp::new(
                db, config, master_key, key_source,
            )))
        }),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {}", e))
}

fn category_search(ui: &mut egui::Ui) -> String {
    let id = ui.scope_id().with("category_search");
    let mut query = ui
        .data(|data| data.get_temp::<String>(id))
        .unwrap_or_default();
    ui.add(egui::TextEdit::singleline(&mut query).hint_text("Search categories"));
    let name = query.trim().to_owned();
    ui.data_mut(|data| data.insert_temp(id, query));
    name
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::MasterKey;

    fn make_test_app(tmp: &tempfile::TempDir) -> FinanceApp {
        let cfg = AppConfig::from_data_dir(tmp.path().join("data"));
        cfg.ensure_dirs().unwrap();
        let key = MasterKey::generate();
        let db = Database::open(&cfg.db_path, Some(&key)).unwrap();
        FinanceApp::new(db, cfg, key, KeySource::Ephemeral)
    }

    #[test]
    fn open_upload_dialog_filters_deduplicates_and_tracks_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = make_test_app(&tmp);
        app.use_ollama_on_import = false;

        let p1 = tmp.path().join("statement_1.PDF");
        let p2 = tmp.path().join("amex.csv");
        let p3 = tmp.path().join("notes.txt");

        app.open_upload_dialog(vec![p1.clone(), p2.clone(), p1.clone(), p3.clone()]);
        assert!(app.upload_dialog.open);
        assert!(!app.upload_dialog.use_llm);
        assert_eq!(app.upload_dialog.files, vec![p1, p2]);
        assert_eq!(
            app.upload_dialog.rejected_files,
            vec!["notes.txt".to_string()]
        );
    }

    #[test]
    fn navigation_has_pointer_feedback_even_with_reduced_motion() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = make_test_app(&tmp);
        app.config.reduce_motion = true;
        let ctx = egui::Context::default();
        apply_theme(&ctx, true);
        let render = |app: &mut FinanceApp, events| {
            ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960., 640.),
                    )),
                    events,
                    ..Default::default()
                },
                |ui| app.render_ui(ui),
            )
        };
        let mut first = render(&mut app, vec![]);
        first.textures_delta.clear();
        let pos = first
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "Spending" => {
                    Some(t.pos + t.galley.size() * 0.5)
                }
                _ => None,
            })
            .expect("Spending sidebar button");
        let mut hovered = render(&mut app, vec![egui::Event::PointerMoved(pos)]);
        hovered.textures_delta.clear();
        assert_eq!(
            hovered.platform_output.cursor_icon,
            egui::CursorIcon::PointingHand
        );
        assert!(ctx.global_style().animation_time <= 0.001);
    }

    #[test]
    fn review_refreshes_on_the_first_frame_after_an_external_write() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = make_test_app(&tmp);
        app.active_screen = Screen::Review;
        let writer = Database::open(&app.config.db_path, Some(&app.master_key)).unwrap();
        let account = writer
            .upsert_account(
                "Bank",
                crate::models::AccountType::Chequing,
                "1000",
                None,
                "CAD",
            )
            .unwrap();
        writer
            .conn()
            .execute(
                "INSERT INTO transactions (account_id, txn_date, amount_cents, raw_description,
                                       clean_description, fingerprint, needs_review)
             VALUES (?1, '2025-01-01', -100, 'Bookshop', 'Bookshop', 'review-test', 1)",
                [account.id],
            )
            .unwrap();
        let ctx = egui::Context::default();
        let render = |app: &mut FinanceApp| {
            ctx.run_ui(egui::RawInput::default(), |ui| app.render_ui(ui))
                .textures_delta
                .clear();
        };
        assert_eq!(app.cached_review_count, 0);
        render(&mut app);
        assert_eq!(app.cached_review_count, 1);
        writer
            .conn()
            .execute("UPDATE transactions SET needs_review=0", [])
            .unwrap();
        render(&mut app);
        assert_eq!(app.cached_review_count, 0);
    }

    #[test]
    fn mark_dirty_increments_db_revision() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = make_test_app(&tmp);
        let rev0 = app.db_revision;
        app.mark_dirty();
        assert_eq!(app.db_revision, rev0 + 1);
        app.mark_dirty();
        assert_eq!(app.db_revision, rev0 + 2);
    }

    #[test]
    fn render_ui_runs_headlessly_across_screens_dialog_and_overlay() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = make_test_app(&tmp);
        let ctx = egui::Context::default();
        apply_theme(&ctx, true);

        let screens = [
            Screen::Import,
            Screen::Transactions,
            Screen::Review,
            Screen::Spending,
            Screen::BurnAndCashFlow,
            Screen::Goals,
            Screen::Settings,
        ];

        for scr in screens {
            app.active_screen = scr;
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    Vec2::new(960.0, 640.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(raw, |ui| app.render_ui(ui));
            output.textures_delta.clear();
        }

        // Test Upload Dialog + Drag Hover Overlay + Progress Bar simultaneously
        app.open_upload_dialog(vec![tmp.path().join("sample.csv")]);
        app.bg_progress = Some(BackgroundJobProgress {
            title: "Importing 1 statement(s)…".into(),
            detail: "Parsing sample.csv…".into(),
            completed: 0,
            total: 1,
            cancel_flag: Arc::new(AtomicBool::new(false)),
        });
        let raw_hover = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(1280.0, 820.0),
            )),
            hovered_files: vec![egui::HoveredFile::default()],
            ..Default::default()
        };
        let mut output = ctx.run_ui(raw_hover, |ui| app.render_ui(ui));
        output.textures_delta.clear();
    }

    #[test]
    fn background_import_streams_results_into_import_log() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = make_test_app(&tmp);
        let ctx = egui::Context::default();

        let csv_path = tmp.path().join("amex_card-1008_bg.csv");
        std::fs::write(
            &csv_path,
            "\
Date,Date Processed,Description,Amount,Foreign Spend Amount,Commission,Exchange Rate,Additional Information,Merchant,Address,City / Province,Postal Code,Country,Reference
15 Jun 2024,16 Jun 2024,STARBUCKS COFFEE #1234,6.75,,,,,,,,CANADA,'320241670000100001'
",
        )
        .unwrap();

        app.start_background_import(
            &ctx,
            vec![BatchFileRequest {
                path: csv_path,
                forced_parser: None,
                forced_account_id: None,
            }],
            false,
        );
        assert!(app.is_background_busy());

        for _ in 0..200 {
            app.poll_background_jobs(&ctx);
            if !app.is_background_busy() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        assert!(!app.is_background_busy());
        assert_eq!(app.import_log.len(), 1);
        assert!(matches!(
            app.import_log[0].status,
            ImportEntryStatus::Imported { .. }
        ));
        let ImportEntryStatus::Imported {
            ref summary,
            transfer_linking_deferred,
            ..
        } = app.import_log[0].status
        else {
            unreachable!();
        };
        assert_eq!(
            import_screen::format_import_receipt(summary, transfer_linking_deferred),
            "Rows parsed: 1  •  Inserted: 1  •  Duplicates skipped: 0"
        );
        assert!(
            import_screen::format_import_receipt(summary, false).ends_with("Transfers linked: 0")
        );
        assert!(app.db_revision > 0);
    }

    #[test]
    fn background_categorize_runs_non_blocking_and_finishes() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = make_test_app(&tmp);
        let ctx = egui::Context::default();

        app.start_background_categorize(&ctx, false);
        assert!(app.is_background_busy());

        for _ in 0..200 {
            app.poll_background_jobs(&ctx);
            if !app.is_background_busy() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        assert!(!app.is_background_busy());
        assert!(app.toast.is_some());
        assert!(app.db_revision > 0);
    }
}
