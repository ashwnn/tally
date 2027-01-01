use crate::categorize::in_app_model::{InAppMicroModel, MicroModelStats};
use crate::categorize::local_runtime::{global_llama_manager, LlamaRuntimeStatus};
use crate::categorize::ollama::OllamaClient;
use crate::config::AiBackendMode;
use crate::db::Database;
use crate::mcp::sample_mcp_client_config;
use crate::models::{CategoryKind, RuleMatchType};
use crate::ui::theme::{
    section_card, status_badge, ACCENT_BLUE, INCOME_GREEN, MUTED_TEXT, PURPLE_ACCENT, WARN_AMBER,
};
use crate::ui::FinanceApp;
use egui::{Color32, RichText, Ui};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

fn subtle_text(dark: bool) -> Color32 {
    if dark {
        MUTED_TEXT
    } else {
        Color32::from_rgb(82, 96, 118)
    }
}

fn theme_accent(color: Color32, dark: bool) -> Color32 {
    if dark {
        return color;
    }
    if color == WARN_AMBER {
        Color32::from_rgb(154, 86, 0)
    } else if color == INCOME_GREEN {
        Color32::from_rgb(15, 118, 58)
    } else if color == ACCENT_BLUE {
        Color32::from_rgb(24, 94, 192)
    } else if color == PURPLE_ACCENT {
        Color32::from_rgb(102, 56, 189)
    } else if color == MUTED_TEXT {
        Color32::from_rgb(82, 96, 118)
    } else {
        color
    }
}

struct RecommendedGgufModel {
    name: &'static str,
    approx_size: &'static str,
    hf_repo: &'static str,
    filename: &'static str,
    ollama_tag: &'static str,
}

const RECOMMENDED_TINY_GGUF_MODELS: &[RecommendedGgufModel] = &[
    RecommendedGgufModel {
        name: "Qwen2.5-1.5B-Instruct",
        approx_size: "~1.0 GB",
        hf_repo: "Qwen/Qwen2.5-1.5B-Instruct-GGUF",
        filename: "qwen2.5-1.5b-instruct-q4_k_m.gguf",
        ollama_tag: "ollama pull qwen2.5:1.5b",
    },
    RecommendedGgufModel {
        name: "Qwen2.5-0.5B-Instruct",
        approx_size: "~400 MB",
        hf_repo: "Qwen/Qwen2.5-0.5B-Instruct-GGUF",
        filename: "qwen2.5-0.5b-instruct-q4_k_m.gguf",
        ollama_tag: "ollama pull qwen2.5:0.5b",
    },
    RecommendedGgufModel {
        name: "Qwen3-1.7B",
        approx_size: "~1.15 GB",
        hf_repo: "Qwen/Qwen3-1.7B-GGUF",
        filename: "Qwen3-1.7B-Q4_K_M.gguf",
        ollama_tag: "ollama pull qwen3:1.7b",
    },
    RecommendedGgufModel {
        name: "Llama-3.2-1B-Instruct",
        approx_size: "~808 MB",
        hf_repo: "bartowski/Llama-3.2-1B-Instruct-GGUF",
        filename: "Llama-3.2-1B-Instruct-Q4_K_M.gguf",
        ollama_tag: "ollama pull llama3.2:1b",
    },
    RecommendedGgufModel {
        name: "Gemma-3-1B-IT",
        approx_size: "~780 MB",
        hf_repo: "bartowski/google_gemma-3-1b-it-GGUF",
        filename: "google_gemma-3-1b-it-Q4_K_M.gguf",
        ollama_tag: "ollama pull gemma3:1b",
    },
];

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingsTab {
    #[default]
    General,
    Categories,
    Backup,
    Models,
    Integrations,
}

#[derive(Default)]
pub struct SettingsState {
    pub tab: SettingsTab,
    pub new_cat_name: String,
    pub new_cat_parent: Option<i64>,
    pub new_cat_kind: Option<CategoryKind>,
    pub new_rule_pattern: String,
    pub new_rule_match_type: RuleMatchType,
    pub new_rule_category: Option<i64>,
    pub new_rule_priority: i32,
    pub ollama_status: Option<String>,
    pub backup_passphrase: String,
    pub account_rename_bufs: std::collections::HashMap<i64, String>,
    // Managed llama.cpp & AI telemetry UI state
    pub llama_server_path_buf: String,
    pub llama_model_path_buf: String,
    pub llama_paths_synced: bool,
    cached_llama_status: Option<(Instant, LlamaRuntimeStatus)>,
    cached_micro_model_rev: Option<u64>,
    cached_micro_model_stats: Option<MicroModelStats>,
    job_rx: Option<Receiver<SettingsJobResult>>,
    job_label: Option<&'static str>,
    pending_rule_delete: Option<i64>,
}

/// Outcome of slow Settings actions (backups, network probes, llama-server start-up)
/// that run on a worker thread so the UI never freezes.
enum SettingsJobResult {
    Backup(Result<(usize, PathBuf), String>),
    Verify(Result<usize, String>),
    Ollama(Result<Vec<String>, String>),
    LlamaStart(Result<String, String>),
}

impl SettingsState {
    pub fn is_job_running(&self) -> bool {
        self.job_rx.is_some()
    }
}

fn spawn_settings_job(
    app: &mut FinanceApp,
    ctx: &egui::Context,
    label: &'static str,
    job: impl FnOnce() -> SettingsJobResult + Send + 'static,
) {
    if app.settings_state.job_rx.is_some() {
        app.set_toast("Another settings task is still running.", true);
        return;
    }
    let (tx, rx) = mpsc::channel();
    let repaint = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("tally-settings-job".to_string())
        .spawn(move || {
            let _ = tx.send(job());
            repaint.request_repaint();
        });
    match spawned {
        Ok(_) => {
            app.settings_state.job_rx = Some(rx);
            app.settings_state.job_label = Some(label);
        }
        Err(e) => app.set_toast(format!("Failed to start {}: {}", label, e), true),
    }
}

/// Applies finished Settings worker results. Called every frame from the app shell.
pub fn poll_settings_jobs(app: &mut FinanceApp) {
    let Some(rx) = app.settings_state.job_rx.as_ref() else {
        return;
    };
    let result = match rx.try_recv() {
        Ok(result) => result,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => {
            let label = app
                .settings_state
                .job_label
                .take()
                .unwrap_or("settings task");
            app.settings_state.job_rx = None;
            app.set_toast(format!("The {} stopped unexpectedly.", label), true);
            return;
        }
    };
    app.settings_state.job_rx = None;
    app.settings_state.job_label = None;
    match result {
        SettingsJobResult::Backup(Ok((bytes, dest))) => app.set_toast(
            format!(
                "Exported encrypted backup ({} bytes) to {}",
                bytes,
                dest.display()
            ),
            false,
        ),
        SettingsJobResult::Backup(Err(e)) => app.set_toast(format!("Backup failed: {}", e), true),
        SettingsJobResult::Verify(Ok(count)) => app.set_toast(
            format!("Backup verified! Contains {} readable transactions.", count),
            false,
        ),
        SettingsJobResult::Verify(Err(e)) => {
            app.set_toast(format!("Backup verify failed: {}", e), true)
        }
        SettingsJobResult::Ollama(Ok(models)) => {
            let chat_ready = models
                .iter()
                .any(|name| name.eq_ignore_ascii_case(app.config.ollama_model.trim()));
            let embed_ready = models
                .iter()
                .any(|name| name.eq_ignore_ascii_case(app.config.ollama_embed_model.trim()));
            let msg =
                if !chat_ready {
                    format!(
                    "Ollama is running, but chat model '{}' is not installed. Installed models: {}",
                    app.config.ollama_model,
                    if models.is_empty() { "none".into() } else { models.join(", ") }
                )
                } else if embed_ready {
                    format!(
                        "Connected! Chat and embedding models are installed: {}",
                        models.join(", ")
                    )
                } else {
                    format!(
                        "Chat model '{}' is ready. Embedding model '{}' is not installed.",
                        app.config.ollama_model, app.config.ollama_embed_model
                    )
                };
            app.settings_state.ollama_status = Some(msg);
            app.set_toast(
                if chat_ready {
                    "Ollama chat model is ready"
                } else {
                    "Ollama chat model is missing"
                },
                !chat_ready,
            );
        }
        SettingsJobResult::Ollama(Err(e)) => {
            app.settings_state.ollama_status = Some(format!("Offline / Error: {}", e));
            app.set_toast(format!("Ollama connection failed: {}", e), true);
        }
        SettingsJobResult::LlamaStart(Ok(endpoint)) => {
            app.settings_state.cached_llama_status = None;
            app.set_toast(
                format!("Managed llama-server running at {}", endpoint),
                false,
            );
        }
        SettingsJobResult::LlamaStart(Err(e)) => {
            app.settings_state.cached_llama_status = None;
            app.set_toast(format!("Failed to start llama-server: {}", e), true);
        }
    }
}

#[derive(Clone, Copy)]
enum BackupAction {
    Export,
    Verify,
}

fn run_backup_action(app: &mut FinanceApp, ctx: &egui::Context, action: BackupAction) {
    if let Err(msg) = validate_backup_passphrase(&app.settings_state.backup_passphrase) {
        app.set_toast(msg, true);
        return;
    }
    let path = match action {
        BackupAction::Export => rfd::FileDialog::new()
            .set_file_name("tally-backup.tally.enc")
            .save_file(),
        BackupAction::Verify => rfd::FileDialog::new()
            .add_filter("Encrypted Backup", &["enc"])
            .pick_file(),
    };
    let Some(path) = path else {
        return;
    };
    // Move the passphrase out of the UI buffer; it is wiped when the worker finishes.
    let passphrase = Zeroizing::new(std::mem::take(&mut app.settings_state.backup_passphrase));
    match action {
        BackupAction::Export => {
            let cfg = app.config.clone();
            let key = app.master_key.clone();
            spawn_settings_job(app, ctx, "encrypted backup", move || {
                let res = Database::open(&cfg.db_path, Some(&key))
                    .and_then(|db| db.export_encrypted_backup(&path, &passphrase))
                    .map(|bytes| (bytes, path))
                    .map_err(|e| e.to_string());
                SettingsJobResult::Backup(res)
            });
        }
        BackupAction::Verify => {
            spawn_settings_job(app, ctx, "backup verification", move || {
                let tmp =
                    std::env::temp_dir().join(format!("lfm_verify_{}.db", uuid::Uuid::new_v4()));
                let res = Database::restore_encrypted_backup(&path, &passphrase, &tmp)
                    .map_err(|e| e.to_string());
                remove_scratch_db(&tmp);
                SettingsJobResult::Verify(res)
            });
        }
    }
    if app.settings_state.is_job_running() {
        app.set_toast("Working on backup in the background…", false);
    }
}

fn validate_backup_passphrase(passphrase: &str) -> Result<(), String> {
    if passphrase.chars().count() < 6 {
        Err("Backup passphrase must be at least 6 characters.".into())
    } else {
        Ok(())
    }
}

/// Removes a scratch database and its SQLite sidecar files.
fn remove_scratch_db(path: &std::path::Path) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_os_string();
        name.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(name));
    }
}

fn format_model_size_mb(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        format!("{:.2} GB ({:.0} MB)", mb / 1024.0, mb)
    } else {
        format!("{:.1} MB", mb)
    }
}

fn sync_llama_paths_to_config(state: &SettingsState, config: &mut crate::config::AppConfig) {
    let bin_trimmed = state.llama_server_path_buf.trim();
    config.llama_server_path = if bin_trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(bin_trimmed))
    };
    let model_trimmed = state.llama_model_path_buf.trim();
    config.llama_model_path = if model_trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(model_trimmed))
    };
}

fn get_or_refresh_llama_status(app: &mut FinanceApp, force: bool) -> LlamaRuntimeStatus {
    let needs_refresh = force
        || app
            .settings_state
            .cached_llama_status
            .as_ref()
            .is_none_or(|(ts, _)| ts.elapsed() > Duration::from_secs(2));

    if needs_refresh {
        // A worker may hold the manager while llama-server boots; never block the UI on it.
        let mgr_arc = global_llama_manager();
        let status = match mgr_arc.try_lock() {
            Ok(mut mgr) => Some(mgr.status(&app.config)),
            Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner().status(&app.config)),
            Err(std::sync::TryLockError::WouldBlock) => None,
        };
        if let Some(status) = status {
            app.settings_state.cached_llama_status = Some((Instant::now(), status.clone()));
            return status;
        }
        if let Some((_, cached)) = app.settings_state.cached_llama_status.as_ref() {
            return cached.clone();
        }
        LlamaRuntimeStatus {
            backend_active: "busy".to_string(),
            llama_binary_found: None,
            llama_model_found: None,
            running: false,
            pid: None,
            endpoint: app.config.llama_endpoint_url(),
            model_name: None,
            discovered_models: Vec::new(),
            last_error: None,
        }
    } else {
        app.settings_state
            .cached_llama_status
            .as_ref()
            .map(|(_, s)| s.clone())
            .expect("cached_llama_status checked above")
    }
}

fn get_or_refresh_micro_model_stats(app: &mut FinanceApp) -> MicroModelStats {
    if app.settings_state.cached_micro_model_rev != Some(app.db_revision)
        || app.settings_state.cached_micro_model_stats.is_none()
    {
        let stats = InAppMicroModel::train(&app.db)
            .map(|m| m.stats())
            .unwrap_or_default();
        app.settings_state.cached_micro_model_rev = Some(app.db_revision);
        app.settings_state.cached_micro_model_stats = Some(stats.clone());
        stats
    } else {
        app.settings_state
            .cached_micro_model_stats
            .clone()
            .unwrap_or_default()
    }
}

pub fn show(app: &mut FinanceApp, ui: &mut Ui) {
    if app.settings_state.new_rule_priority == 0 {
        app.settings_state.new_rule_priority = 110;
    }
    if !app.settings_state.llama_paths_synced {
        app.settings_state.llama_server_path_buf = app
            .config
            .llama_server_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        app.settings_state.llama_model_path_buf = app
            .config
            .llama_model_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        app.settings_state.llama_paths_synced = true;
    }

    ui.horizontal_wrapped(|ui| {
        for (tab, label) in [
            (SettingsTab::General, "General"),
            (SettingsTab::Categories, "Categories & rules"),
            (SettingsTab::Backup, "Backup & export"),
            (SettingsTab::Models, "Local models"),
            (SettingsTab::Integrations, "Integrations"),
        ] {
            if super::theme::tab(ui, label, app.settings_state.tab == tab) {
                app.settings_state.tab = tab;
            }
        }
    });
    ui.separator();
    let tab = app.settings_state.tab;
    let job_busy = app.settings_state.is_job_running();
    let dark = ui.visuals().dark_mode;
    let subtle_col = subtle_text(dark);
    let accent_green = theme_accent(INCOME_GREEN, dark);
    let accent_blue = theme_accent(ACCENT_BLUE, dark);
    let accent_amber = theme_accent(WARN_AMBER, dark);
    let accent_purple = theme_accent(PURPLE_ACCENT, dark);

    egui::ScrollArea::vertical()
        .id_salt(("settings_screen_vscroll", tab))
        .show(ui, |ui| match tab {
        SettingsTab::Models => {
            let cat_map = app.db.category_display_map().unwrap_or_default();
            // =================================================================
            // 1. Local models
            // =================================================================
            let mut invalidate_llama_cache = false;
            let mut start_llama_clicked = false;
            let mut stop_llama_clicked = false;
            let mut save_ai_config_clicked = false;
            let mut test_ollama_clicked = false;
            let mut run_bg_categorize_clicked = false;
            let bg_busy = app.is_background_busy();
            let llama_status = get_or_refresh_llama_status(app, false);
            let micro_stats = get_or_refresh_micro_model_stats(app);
            if let Some(stats) = &app.last_batch_cascade {
                ui.label(super::import_screen::format_cascade_breakdown(stats));
            }

            section_card(
                ui,
                "Local models",
                Some("Rules and merchant corrections run first. The built-in classifier works offline without a download. Qwen is optional."),
                |ui| {
                    // Backend mode selector
                    ui.horizontal_wrapped(|ui| {
                        ui.strong("AI Backend Mode:");
                        let combo_w = (ui.available_width() - 150.0).clamp(180.0, 310.0);
                        egui::ComboBox::from_id_salt("ai_backend_mode_combo")
                            .width(combo_w)
                            .selected_text(app.config.ai_backend.label())
                            .show_ui(ui, |ui| {
                                for mode in AiBackendMode::all() {
                                    if ui
                                        .selectable_value(
                                            &mut app.config.ai_backend,
                                            *mode,
                                            mode.label(),
                                        )
                                        .changed()
                                    {
                                        invalidate_llama_cache = true;
                                        save_ai_config_clicked = true;
                                    }
                                }
                            });
                        status_badge(ui, &llama_status.backend_active, accent_purple);
                    });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    // Managed llama.cpp (llama-server) Panel
                    ui.label(
                        RichText::new("Managed llama.cpp Server (llama-server)")
                            .size(13.5)
                            .strong(),
                    );
                    ui.horizontal_wrapped(|ui| {
                        if llama_status.running {
                            let pid_txt = llama_status
                                .pid
                                .map(|p| format!("RUNNING (PID {})", p))
                                .unwrap_or_else(|| "RUNNING".into());
                            status_badge(ui, &pid_txt, accent_green);
                        } else {
                            status_badge(ui, "STOPPED", subtle_col);
                        }
                        status_badge(
                            ui,
                            &format!("Loopback: {}", llama_status.endpoint),
                            accent_blue,
                        );
                    });

                    // Binary & GGUF discovery status
                    let bin_dir_hint = app.config.data_dir.join("bin");
                    let models_dir_hint = app.config.data_dir.join("models");

                    if let Some(ref bin_path) = llama_status.llama_binary_found {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!(
                                    "Binary detected: {}",
                                    bin_path.display()
                                ))
                                .size(12.0)
                                .color(accent_green),
                            )
                            .wrap(),
                        );
                    } else {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!(
                                    "Binary: Not found — place llama-server in {}/",
                                    bin_dir_hint.display()
                                ))
                                .size(12.0)
                                .color(accent_amber),
                            )
                            .wrap(),
                        );
                    }

                    if let Some(ref model_path) = llama_status.llama_model_found {
                        let size_bytes = llama_status
                            .discovered_models
                            .iter()
                            .find(|m| &m.path == model_path)
                            .map(|m| m.size_bytes)
                            .or_else(|| std::fs::metadata(model_path).ok().map(|m| m.len()))
                            .unwrap_or(0);
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!(
                                    "GGUF model: {} ({})",
                                    model_path.display(),
                                    format_model_size_mb(size_bytes)
                                ))
                                .size(12.0)
                                .color(accent_green),
                            )
                            .wrap(),
                        );
                    } else {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!(
                                    "GGUF model: No .gguf found — place tiny GGUF in {}/",
                                    models_dir_hint.display()
                                ))
                                .size(12.0)
                                .color(accent_amber),
                            )
                            .wrap(),
                        );
                    }

                    if llama_status.discovered_models.len() > 1 {
                        egui::CollapsingHeader::new(format!(
                            "Discovered Local GGUF Models ({})",
                            llama_status.discovered_models.len()
                        ))
                        .show(ui, |ui| {
                            for m in &llama_status.discovered_models {
                                ui.horizontal_wrapped(|ui| {
                                    ui.monospace(&m.name);
                                    ui.label(
                                        RichText::new(format_model_size_mb(m.size_bytes))
                                            .size(11.5)
                                            .color(subtle_col),
                                    );
                                    if ui.small_button("Use").clicked() {
                                        app.settings_state.llama_model_path_buf =
                                            m.path.display().to_string();
                                        sync_llama_paths_to_config(
                                            &app.settings_state,
                                            &mut app.config,
                                        );
                                        invalidate_llama_cache = true;
                                    }
                                });
                            }
                        });
                    }

                    if let Some(ref err) = llama_status.last_error {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("Last llama-server notice: {}", err))
                                    .size(11.5)
                                    .color(accent_amber),
                            )
                            .wrap(),
                        );
                    }

                    ui.add_space(4.0);

                    // Editable llama.cpp infra config
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Port:");
                        if ui
                            .add(
                                egui::DragValue::new(&mut app.config.llama_port)
                                    .range(1024..=65535),
                            )
                            .changed()
                        {
                            invalidate_llama_cache = true;
                        }
                        ui.label("Context (-c):");
                        ui.add(
                            egui::DragValue::new(&mut app.config.llama_ctx_size)
                                .speed(256)
                                .range(512..=32768),
                        );
                        ui.label("GPU Layers (-ngl):");
                        ui.add(
                            egui::DragValue::new(&mut app.config.llama_gpu_layers)
                                .range(0..=999),
                        );
                        ui.checkbox(
                            &mut app.config.auto_start_llama_server,
                            "Auto-start llama-server",
                        );
                    });

                    // Optional custom binary & GGUF paths with Browse...
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Custom llama-server binary:");
                        let path_w = (ui.available_width() - 180.0).clamp(160.0, 320.0);
                        if ui
                            .add(
                                egui::TextEdit::singleline(
                                    &mut app.settings_state.llama_server_path_buf,
                                )
                                .hint_text("Auto-discover (data_dir/bin or PATH)")
                                .desired_width(path_w),
                            )
                            .changed()
                        {
                            sync_llama_paths_to_config(&app.settings_state, &mut app.config);
                            invalidate_llama_cache = true;
                        }
                        if ui.button("Browse…").clicked() {
                            if let Some(p) = rfd::FileDialog::new()
                                .set_title("Select llama-server Binary")
                                .pick_file()
                            {
                                app.settings_state.llama_server_path_buf =
                                    p.display().to_string();
                                sync_llama_paths_to_config(&app.settings_state, &mut app.config);
                                invalidate_llama_cache = true;
                            }
                        }
                        if !app.settings_state.llama_server_path_buf.is_empty()
                            && ui.small_button("Clear").clicked()
                        {
                            app.settings_state.llama_server_path_buf.clear();
                            sync_llama_paths_to_config(&app.settings_state, &mut app.config);
                            invalidate_llama_cache = true;
                        }
                    });

                    ui.horizontal_wrapped(|ui| {
                        ui.label("Custom .gguf model:");
                        let path_w = (ui.available_width() - 180.0).clamp(160.0, 320.0);
                        if ui
                            .add(
                                egui::TextEdit::singleline(
                                    &mut app.settings_state.llama_model_path_buf,
                                )
                                .hint_text("Auto-discover (data_dir/models/*.gguf)")
                                .desired_width(path_w),
                            )
                            .changed()
                        {
                            sync_llama_paths_to_config(&app.settings_state, &mut app.config);
                            invalidate_llama_cache = true;
                        }
                        if ui.button("Browse…").clicked() {
                            if let Some(p) = rfd::FileDialog::new()
                                .set_title("Select GGUF Model")
                                .add_filter("GGUF Model", &["gguf"])
                                .pick_file()
                            {
                                app.settings_state.llama_model_path_buf = p.display().to_string();
                                sync_llama_paths_to_config(&app.settings_state, &mut app.config);
                                invalidate_llama_cache = true;
                            }
                        }
                        if !app.settings_state.llama_model_path_buf.is_empty()
                            && ui.small_button("Clear").clicked()
                        {
                            app.settings_state.llama_model_path_buf.clear();
                            sync_llama_paths_to_config(&app.settings_state, &mut app.config);
                            invalidate_llama_cache = true;
                        }
                    });

                    // Managed llama-server control buttons
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(
                                !llama_status.running && !job_busy,
                                egui::Button::new("Start llama-server"),
                            )
                            .clicked()
                        {
                            start_llama_clicked = true;
                        }
                        if ui
                            .add_enabled(
                                llama_status.running && !job_busy,
                                egui::Button::new("Stop llama-server"),
                            )
                            .clicked()
                        {
                            stop_llama_clicked = true;
                        }
                        if ui.button("Save AI Config").clicked() {
                            save_ai_config_clicked = true;
                        }
                        if ui.button("Rescan Local Files").clicked() {
                            invalidate_llama_cache = true;
                        }
                    });

                    ui.add_space(4.0);
                    egui::CollapsingHeader::new(
                        "Recommended Tiny GGUF Models (Drop into models/ folder)",
                    )
                    .show(ui, |ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!(
                                    "Drop any Q4_K_M .gguf file into {} and click Rescan (or pull via Ollama):",
                                    models_dir_hint.display()
                                ))
                                .size(11.5)
                                .color(subtle_col),
                            )
                            .wrap(),
                        );
                        ui.add_space(4.0);
                        egui::ScrollArea::horizontal()
                            .id_salt("recommended_gguf_hscroll")
                            .show(ui, |ui| {
                                egui::Grid::new("recommended_gguf_grid")
                                    .striped(true)
                                    .num_columns(5)
                                    .spacing([12.0, 5.0])
                                    .show(ui, |ui| {
                                        ui.strong("Model");
                                        ui.strong("Size");
                                        ui.strong("HuggingFace Repo");
                                        ui.strong("GGUF Filename");
                                        ui.strong("Ollama Pull Tag");
                                        ui.end_row();
                                        for m in RECOMMENDED_TINY_GGUF_MODELS {
                                            ui.label(RichText::new(m.name).strong());
                                            ui.label(m.approx_size);
                                            ui.monospace(m.hf_repo);
                                            ui.monospace(m.filename);
                                            ui.monospace(m.ollama_tag);
                                            ui.end_row();
                                        }
                                    });
                            });
                    });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    // Ollama Configuration
                    ui.label(
                        RichText::new("Local Ollama Configuration")
                            .size(13.5)
                            .strong(),
                    );
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Ollama URL:");
                        ui.add(
                            egui::TextEdit::singleline(&mut app.config.ollama_url)
                                .desired_width(210.0),
                        );
                        ui.checkbox(
                            &mut app.config.allow_non_loopback_ollama,
                            "Allow non-loopback host (unsafe)",
                        );
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Chat model:");
                        ui.add(
                            egui::TextEdit::singleline(&mut app.config.ollama_model)
                                .desired_width(185.0),
                        );
                        ui.label("Embedding model:");
                        ui.add(
                            egui::TextEdit::singleline(&mut app.config.ollama_embed_model)
                                .desired_width(185.0),
                        );
                        if ui
                            .add_enabled(!job_busy, egui::Button::new("Test Connection"))
                            .clicked()
                        {
                            test_ollama_clicked = true;
                        }
                    });
                    if let Some(ref st) = app.settings_state.ollama_status {
                        ui.add(
                            egui::Label::new(RichText::new(st).size(12.0).color(accent_blue))
                                .wrap(),
                        );
                    }

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    // Bundled In-App Micro-Model Telemetry
                    ui.label(
                        RichText::new("Bundled In-App Micro-Model (Zero External Runtime)")
                            .size(13.5)
                            .strong(),
                    );
                    ui.horizontal_wrapped(|ui| {
                        status_badge(ui, "IN-PROCESS • PURE RUST", accent_green);
                        status_badge(
                            ui,
                            &format!("Vocab: {}", micro_stats.vocab_size),
                            accent_blue,
                        );
                        status_badge(
                            ui,
                            &format!("Samples: {}", micro_stats.training_samples),
                            accent_purple,
                        );
                        status_badge(
                            ui,
                            &format!("Categories: {}", micro_stats.categories_covered),
                            accent_amber,
                        );
                    });
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "Runs 100% in-process (Multinomial Naive Bayes + TF-IDF cosine) with zero external downloads. Retrains automatically in milliseconds from your corrections.",
                            )
                            .size(11.5)
                            .color(subtle_col),
                        )
                        .wrap(),
                    );

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    // Non-blocking background categorization trigger
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(
                            &mut app.use_ollama_on_import,
                            "Enable Local LLM during cascade",
                        );
                        let btn_lbl = if bg_busy {
                            "Categorization Running in Background…"
                        } else {
                            "Run Categorization Cascade (Background)"
                        };
                        if ui
                            .add_enabled(!bg_busy, egui::Button::new(btn_lbl))
                            .clicked()
                        {
                            run_bg_categorize_clicked = true;
                        }
                    });
                },
            );

            if start_llama_clicked {
                sync_llama_paths_to_config(&app.settings_state, &mut app.config);
                let cfg = app.config.clone();
                spawn_settings_job(app, ui.ctx(), "llama-server start-up", move || {
                    let mgr_arc = global_llama_manager();
                    let mut mgr = mgr_arc.lock().unwrap_or_else(|e| e.into_inner());
                    SettingsJobResult::LlamaStart(mgr.start(&cfg).map_err(|e| e.to_string()))
                });
                if app.settings_state.is_job_running() {
                    app.set_toast("Starting llama-server…", false);
                }
                invalidate_llama_cache = true;
            }
            if stop_llama_clicked {
                {
                    let mgr_arc = global_llama_manager();
                    let mut mgr = mgr_arc.lock().unwrap_or_else(|e| e.into_inner());
                    mgr.stop();
                }
                app.set_toast("Stopped managed llama-server", false);
                invalidate_llama_cache = true;
            }
            if save_ai_config_clicked {
                sync_llama_paths_to_config(&app.settings_state, &mut app.config);
                match app.config.validate_ollama_url().and_then(|_| app.config.save()) {
                    Ok(()) => app.set_toast("Saved AI configuration", false),
                    Err(e) => app.set_toast(format!("Config error: {}", e), true),
                }
                invalidate_llama_cache = true;
            }
            if test_ollama_clicked {
                let cfg = app.config.clone();
                spawn_settings_job(app, ui.ctx(), "Ollama connection test", move || {
                    SettingsJobResult::Ollama(
                        OllamaClient::new(&cfg)
                            .and_then(|c| c.health_check())
                            .map_err(|e| e.to_string()),
                    )
                });
                if app.settings_state.is_job_running() {
                    app.settings_state.ollama_status = Some("Testing connection…".to_string());
                }
            }
            if run_bg_categorize_clicked {
                app.start_background_categorize(ui.ctx(), app.use_ollama_on_import);
            }
            if invalidate_llama_cache {
                app.settings_state.cached_llama_status = None;
            }

            ui.add_space(12.0);

            // =================================================================
            // 2. Learned corrections
            // =================================================================
            let learning_count = app.db.count_learning_examples().unwrap_or(0);
            let mut del_learning_id: Option<i64> = None;

            section_card(
                ui,
                "Learned corrections",
                Some("Category edits in the Ledger and Review Queue teach both the local LLM (few-shot corrections) and the In-App Micro-Model."),
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        status_badge(
                            ui,
                            &format!("{} Learned Example(s)", learning_count),
                            if learning_count > 0 {
                                accent_green
                            } else {
                                subtle_col
                            },
                        );
                        ui.label(
                            RichText::new(
                                "Inspect and prune stored merchant corrections at any time.",
                            )
                            .size(12.0)
                            .color(subtle_col),
                        );
                    });

                    ui.add_space(4.0);
                    egui::CollapsingHeader::new(format!(
                        "Inspect Recent Learned Examples ({})",
                        learning_count
                    ))
                    .show(ui, |ui| {
                        let examples = app.db.list_learning_examples(100).unwrap_or_default();
                        if examples.is_empty() {
                            ui.label(
                                RichText::new(
                                    "No learning examples recorded yet. Edit a category in Transactions or Review Queue to teach the local AI.",
                                )
                                .color(subtle_col),
                            );
                        } else {
                            egui::ScrollArea::horizontal()
                                .id_salt("learning_examples_hscroll")
                                .show(ui, |ui| {
                                    egui::Grid::new("learning_examples_grid")
                                        .striped(true)
                                        .num_columns(5)
                                        .spacing([14.0, 5.0])
                                        .show(ui, |ui| {
                                            ui.strong("Merchant");
                                            ui.strong("Prior Prediction");
                                            ui.strong("Learned Category");
                                            ui.strong("Source");
                                            ui.strong("");
                                            ui.end_row();
                                            for ex in &examples {
                                                let merch_lbl = if ex.merchant_name.trim().is_empty() {
                                                    ex.clean_description.as_str()
                                                } else {
                                                    ex.merchant_name.as_str()
                                                };
                                                let prior_lbl = ex
                                                    .predicted_category_id
                                                    .and_then(|cid| cat_map.get(&cid).cloned())
                                                    .unwrap_or_else(|| "—".into());
                                                let learned_lbl = cat_map
                                                    .get(&ex.corrected_category_id)
                                                    .cloned()
                                                    .unwrap_or_else(|| {
                                                        format!("#{}", ex.corrected_category_id)
                                                    });
                                                ui.label(merch_lbl)
                                                    .on_hover_text(&ex.raw_description);
                                                ui.label(
                                                    RichText::new(prior_lbl).color(subtle_col),
                                                );
                                                ui.label(
                                                    RichText::new(learned_lbl)
                                                        .strong()
                                                        .color(accent_green),
                                                );
                                                ui.label(
                                                    RichText::new(&ex.source)
                                                        .size(11.5)
                                                        .color(subtle_col),
                                                );
                                                if ui.small_button("Delete").clicked() {
                                                    del_learning_id = Some(ex.id);
                                                }
                                                ui.end_row();
                                            }
                                        });
                                });
                        }
                    });
                },
            );

            if let Some(ex_id) = del_learning_id {
                match app.db.delete_learning_example(ex_id) {
                    Ok(()) => {
                        app.set_toast("Deleted learning example", false);
                        app.mark_dirty();
                    }
                    Err(e) => app.set_toast(format!("Delete failed: {}", e), true),
                }
            }

            ui.add_space(12.0);

        }
        SettingsTab::Integrations => {
            // =================================================================
            // 3. MCP Server (Model Context Protocol)
            // =================================================================
            let exe_path = std::env::current_exe()
                .unwrap_or_else(|_| PathBuf::from("tally"));
            let mcp_snippet = sample_mcp_client_config(&exe_path, Some(&app.config.data_dir));
            let mut copy_mcp_clicked = false;

            section_card(
                ui,
                "MCP Server (Model Context Protocol)",
                Some("Expose your local ledger over stdio (tally mcp) with 11 tools and 4 resources for Claude Desktop, Cursor, Antigravity, or self-hosted MCP clients."),
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        status_badge(ui, "LOCAL STDIO TRANSPORT", accent_green);
                        status_badge(ui, "11 TOOLS • 4 RESOURCES", accent_blue);
                        if ui.button("Copy MCP Config JSON").clicked() {
                            copy_mcp_clicked = true;
                        }
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "The transport never opens a network port, but the connected client decides where your data goes next: cloud-connected clients (e.g. Claude Desktop) can send ledger details off this machine, and the write-capable tools (classify_transaction, run_categorization) can modify your ledger. Connect only clients you trust with full access.",
                        )
                        .size(11.5)
                        .color(subtle_col),
                    );
                    ui.add_space(4.0);
                    egui::Frame::group(ui.style())
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            egui::ScrollArea::horizontal()
                                .id_salt("mcp_config_snippet_hscroll")
                                .show(ui, |ui| {
                                    ui.monospace(&mcp_snippet);
                                });
                        });
                },
            );

            if copy_mcp_clicked {
                ui.ctx().copy_text(mcp_snippet);
                app.set_toast("Copied MCP client config JSON", false);
            }

            ui.add_space(12.0);

        }
        SettingsTab::Backup => {
            // =================================================================
            // 4. Security, Encrypted Backup & Ledger Export
            // =================================================================
            let mut backup_action: Option<BackupAction> = None;
            section_card(
                ui,
                "Security, Encrypted Backup & Ledger Export",
                Some("Authenticated ChaCha20-Poly1305 backups, OS keychain protection, and full CSV export."),
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Key source:");
                        status_badge(ui, &app.key_source.to_string(), accent_green);
                        ui.label("Network:");
                        status_badge(
                            ui,
                            if app.config.allow_non_loopback_ollama {
                                "NON-LOOPBACK ENABLED"
                            } else {
                                "LOOPBACK ONLY (127.0.0.1)"
                            },
                            if app.config.allow_non_loopback_ollama {
                                accent_amber
                            } else {
                                accent_green
                            },
                        );
                    });
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!(
                                "Database: {}  •  Encrypted Archive: {}",
                                app.config.db_path.display(),
                                app.config.archive_dir.display()
                            ))
                            .size(11.5)
                            .color(subtle_col),
                        )
                        .wrap(),
                    );
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Backup passphrase:");
                        ui.add(
                            egui::TextEdit::singleline(&mut app.settings_state.backup_passphrase)
                                .password(true)
                                .hint_text("min 6 chars")
                                .desired_width(175.0),
                        );
                        if ui
                            .add_enabled(
                                !job_busy,
                                egui::Button::new("Export Encrypted Backup (.tally.enc)"),
                            )
                            .clicked()
                        {
                            backup_action = Some(BackupAction::Export);
                        }
                        if ui
                            .add_enabled(!job_busy, egui::Button::new("Verify Backup Restore"))
                            .clicked()
                        {
                            backup_action = Some(BackupAction::Verify);
                        }
                        if ui.button("Export Full Ledger CSV").clicked() {
                            if let Some(dest) = rfd::FileDialog::new()
                                .set_file_name("ledger-export.csv")
                                .save_file()
                            {
                                match app.db.export_ledger_csv(&dest) {
                                    Ok(n) => app.set_toast(
                                        format!("Exported {} rows to {}", n, dest.display()),
                                        false,
                                    ),
                                    Err(e) => {
                                        app.set_toast(format!("CSV export failed: {}", e), true)
                                    }
                                }
                            }
                        }
                    });
                },
            );

            if let Some(action) = backup_action {
                run_backup_action(app, ui.ctx(), action);
            }

            ui.add_space(12.0);

        }
        SettingsTab::General => {
            // =================================================================
            // 5. Accounts
            // =================================================================
            let accounts = app.db.list_accounts().unwrap_or_default();
            let mut rename_req: Option<(i64, String)> = None;

            section_card(
                ui,
                "Accounts",
                Some("Rename imported bank and credit card accounts."),
                |ui| {
                    if accounts.is_empty() {
                        ui.label(
                            RichText::new(
                                "Accounts are created automatically when statements are imported.",
                            )
                            .color(subtle_col),
                        );
                    } else {
                        for a in &accounts {
                            let buf = app
                                .settings_state
                                .account_rename_bufs
                                .entry(a.id)
                                .or_insert_with(|| a.nickname.clone());
                            ui.horizontal_wrapped(|ui| {
                                ui.label(format!(
                                    "{} {} ••{}",
                                    a.institution, a.account_type, a.last4
                                ));
                                ui.add(egui::TextEdit::singleline(buf).desired_width(195.0));
                                if ui.small_button("Rename").clicked() {
                                    rename_req = Some((a.id, buf.clone()));
                                }
                            });
                        }
                    }
                },
            );

            if let Some((aid, name)) = rename_req {
                let name = name.trim().to_string();
                if name.is_empty() {
                    app.set_toast("Account nickname cannot be empty.", true);
                } else {
                    match app.db.update_account_nickname(aid, &name) {
                        Ok(()) => {
                            app.settings_state.account_rename_bufs.insert(aid, name);
                            app.set_toast("Updated account nickname", false);
                            app.mark_dirty();
                        }
                        Err(e) => app.set_toast(format!("Rename failed: {}", e), true),
                    }
                }
            }

            ui.add_space(12.0);

            appearance(app,ui);
        }
        SettingsTab::Categories => {
            let categories = app.db.list_categories().unwrap_or_default();
            let cat_map = app.db.category_display_map().unwrap_or_default();
            // =================================================================
            // 6. Categories Editor
            // =================================================================
            let parents: Vec<_> = categories.iter().filter(|c| c.parent_id.is_none()).collect();
            let mut kind = app
                .settings_state
                .new_cat_kind
                .unwrap_or(CategoryKind::Discretionary);
            let mut add_cat_clicked = false;

            section_card(
                ui,
                "Categories",
                Some("Add custom categories or browse the full needs/discretionary/income hierarchy."),
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut app.settings_state.new_cat_name)
                                .hint_text("New category name")
                                .desired_width(160.0),
                        );
                        let plbl = app
                            .settings_state
                            .new_cat_parent
                            .and_then(|pid| cat_map.get(&pid).cloned())
                            .unwrap_or_else(|| "Top-level".into());
                        egui::ComboBox::from_id_salt("new_cat_parent")
                            .width(150.0)
                            .selected_text(plbl)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut app.settings_state.new_cat_parent,
                                    None,
                                    "Top-level",
                                );
                                for p in &parents {
                                    ui.selectable_value(
                                        &mut app.settings_state.new_cat_parent,
                                        Some(p.id),
                                        &p.name,
                                    );
                                }
                            });
                        egui::ComboBox::from_id_salt("new_cat_kind")
                            .width(135.0)
                            .selected_text(kind.to_string())
                            .show_ui(ui, |ui| {
                                for k in CategoryKind::all() {
                                    ui.selectable_value(&mut kind, *k, k.to_string());
                                }
                            });
                        if ui.button("Add Category").clicked()
                            && !app.settings_state.new_cat_name.trim().is_empty()
                        {
                            add_cat_clicked = true;
                        }
                    });

                    egui::CollapsingHeader::new(format!("Browse All {} Categories", categories.len()))
                        .show(ui, |ui| {
                            for c in &categories {
                                if let Some(lbl) = cat_map.get(&c.id) {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(lbl);
                                        ui.label(
                                            RichText::new(format!("({})", c.kind))
                                                .size(11.5)
                                                .color(subtle_col),
                                        );
                                    });
                                }
                            }
                        });
                },
            );

            app.settings_state.new_cat_kind = Some(kind);
            if add_cat_clicked {
                match app.db.create_category(
                    app.settings_state.new_cat_parent,
                    &app.settings_state.new_cat_name,
                    kind,
                ) {
                    Ok(_) => {
                        app.settings_state.new_cat_name.clear();
                        app.set_toast("Added category", false);
                        app.mark_dirty();
                    }
                    Err(e) => app.set_toast(format!("Category error: {}", e), true),
                }
            }

            ui.add_space(12.0);

            // =================================================================
            // 7. Categorization Rules
            // =================================================================
            let rules = app.db.list_rules().unwrap_or_default();
            let mut add_rule_clicked = false;
            let mut del_rule: Option<i64> = None;

            section_card(
                ui,
                "Categorization Rules",
                Some("Deterministic user and built-in rules evaluated before embedding and LLM stages."),
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut app.settings_state.new_rule_pattern)
                                .hint_text("Pattern (e.g. COSTCO)")
                                .desired_width(150.0),
                        );
                        egui::ComboBox::from_id_salt("settings_rule_mt")
                            .width(115.0)
                            .selected_text(app.settings_state.new_rule_match_type.to_string())
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut app.settings_state.new_rule_match_type,
                                    RuleMatchType::Contains,
                                    "Contains",
                                );
                                ui.selectable_value(
                                    &mut app.settings_state.new_rule_match_type,
                                    RuleMatchType::Merchant,
                                    "Merchant",
                                );
                                ui.selectable_value(
                                    &mut app.settings_state.new_rule_match_type,
                                    RuleMatchType::Regex,
                                    "Regex",
                                );
                            });
                        let clbl = app
                            .settings_state
                            .new_rule_category
                            .and_then(|id| cat_map.get(&id).cloned())
                            .unwrap_or_else(|| "Category…".into());
                        egui::ComboBox::from_id_salt("settings_rule_cat")
                            .width(175.0)
                            .selected_text(clbl)
                            .show_ui(ui, |ui| {
                                for c in &categories {
                                    if let Some(lbl) = cat_map.get(&c.id) {
                                        ui.selectable_value(
                                            &mut app.settings_state.new_rule_category,
                                            Some(c.id),
                                            lbl,
                                        );
                                    }
                                }
                            });
                        ui.label("Priority:");
                        ui.add(
                            egui::DragValue::new(&mut app.settings_state.new_rule_priority)
                                .range(1..=500),
                        );
                        if ui.button("Add Rule").clicked() {
                            add_rule_clicked = true;
                        }
                    });

                    ui.add_space(4.0);
                    egui::CollapsingHeader::new(format!("Active Rules ({})", rules.len())).show(
                        ui,
                        |ui| {
                            egui::ScrollArea::horizontal()
                                .id_salt("rules_table_hscroll")
                                .show(ui, |ui| {
                                    egui::Grid::new("rules_table")
                                        .striped(true)
                                        .num_columns(6)
                                        .spacing([12.0, 4.0])
                                        .show(ui, |ui| {
                                            ui.strong("Priority");
                                            ui.strong("Match");
                                            ui.strong("Pattern");
                                            ui.strong("Category");
                                            ui.strong("Source");
                                            ui.strong("");
                                            ui.end_row();
                                            for r in &rules {
                                                ui.label(r.priority.to_string());
                                                ui.label(r.match_type.to_string());
                                                ui.monospace(&r.pattern);
                                                ui.label(
                                                    cat_map
                                                        .get(&r.category_id)
                                                        .cloned()
                                                        .unwrap_or_else(|| "?".into()),
                                                );
                                                ui.label(
                                                    RichText::new(&r.created_from)
                                                        .size(11.5)
                                                        .color(subtle_col),
                                                );
                                                let confirming = app
                                                    .settings_state
                                                    .pending_rule_delete
                                                    == Some(r.id);
                                                let lbl = if confirming { "Confirm Delete" } else { "Delete" };
                                                if ui.small_button(lbl).clicked() {
                                                    del_rule = Some(r.id);
                                                }
                                                ui.end_row();
                                            }
                                        });
                                });
                        },
                    );
                },
            );

            if add_rule_clicked {
                let pattern = app.settings_state.new_rule_pattern.trim().to_string();
                if let Err(msg) = crate::ui::transactions_screen::validate_rule_input(
                    &pattern,
                    app.settings_state.new_rule_match_type,
                    app.settings_state.new_rule_category,
                ) {
                    app.set_toast(msg, true);
                } else if let Some(cid) = app.settings_state.new_rule_category {
                    match app.db.upsert_user_rule(
                        &pattern,
                        app.settings_state.new_rule_match_type,
                        None,
                        None,
                        None,
                        cid,
                        app.settings_state.new_rule_priority,
                        "user_settings",
                    ) {
                        Ok(_) => {
                            app.settings_state.new_rule_pattern.clear();
                            app.set_toast("Added categorization rule", false);
                            app.mark_dirty();
                        }
                        Err(e) => app.set_toast(format!("Rule error: {}", e), true),
                    }
                }
            }
            if let Some(rid) = del_rule {
                if app.settings_state.pending_rule_delete == Some(rid) {
                    app.settings_state.pending_rule_delete = None;
                    match app.db.delete_rule(rid) {
                        Ok(()) => {
                            app.set_toast("Deleted rule", false);
                            app.mark_dirty();
                        }
                        Err(e) => app.set_toast(format!("Delete rule failed: {}", e), true),
                    }
                } else {
                    app.settings_state.pending_rule_delete = Some(rid);
                }
            }

            ui.add_space(12.0);

        }
        });
}

fn appearance(app: &mut FinanceApp, ui: &mut Ui) {
    let dark = ui.visuals().dark_mode;
    let subtle_col = subtle_text(dark);
    let accent_blue = theme_accent(ACCENT_BLUE, dark);
    let accent_purple = theme_accent(PURPLE_ACCENT, dark);
    section_card(
        ui,
        "Audit Log & Appearance",
        Some("Inspect recent ledger edits and toggle Dark / Light theme."),
        |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button(if app.dark_mode {
                        "Switch to Light Theme"
                    } else {
                        "Switch to Dark Theme"
                    })
                    .clicked()
                {
                    app.dark_mode = !app.dark_mode;
                    crate::ui::theme::apply_theme(ui.ctx(), app.dark_mode);
                    app.config.light_mode = !app.dark_mode;
                    if let Err(e) = app.config.save() {
                        app.set_toast(format!("Could not save theme preference: {}", e), true);
                    }
                }
                status_badge(
                    ui,
                    if app.dark_mode {
                        "DARK THEME"
                    } else {
                        "LIGHT THEME"
                    },
                    if app.dark_mode {
                        accent_purple
                    } else {
                        accent_blue
                    },
                );
            });

            ui.add_space(6.0);
            egui::CollapsingHeader::new("Audit Log (Recent Edits)").show(ui, |ui| {
                let entries = app.db.list_audit_log(30).unwrap_or_default();
                if entries.is_empty() {
                    ui.label(RichText::new("No audit entries recorded yet.").color(subtle_col));
                } else {
                    for e in &entries {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(e.at.format("%Y-%m-%d %H:%M").to_string())
                                    .size(11.5)
                                    .color(subtle_col),
                            );
                            ui.label(RichText::new(&e.action).strong().size(11.5));
                            ui.label(RichText::new(&e.entity).size(11.5));
                            if let Some(ref after) = e.after {
                                ui.label(
                                    RichText::new(format!("-> {}", after))
                                        .size(11.5)
                                        .color(accent_blue),
                                );
                            }
                        });
                    }
                }
            });
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::crypto::{KeySource, MasterKey};
    use crate::db::Database;
    use crate::ui::Screen;

    #[test]
    fn backup_passphrase_requires_six_characters() {
        assert!(validate_backup_passphrase("abc").is_err());
        assert!(validate_backup_passphrase("ééééé").is_err());
        assert!(validate_backup_passphrase("secret").is_ok());
    }

    #[test]
    fn settings_job_results_are_applied_and_channel_cleared() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = AppConfig::from_data_dir(tmp.keep());
        let db = Database::open_in_memory().unwrap();
        let mut app = FinanceApp::new(
            db,
            cfg,
            MasterKey::from_bytes([5u8; 32]),
            KeySource::Ephemeral,
        );
        let ctx = egui::Context::default();
        crate::ui::theme::apply_theme(&ctx, true);
        spawn_settings_job(&mut app, &ctx, "test job", || {
            SettingsJobResult::Ollama(Err("connection refused".into()))
        });
        assert!(app.settings_state.is_job_running());
        for _ in 0..200 {
            poll_settings_jobs(&mut app);
            if !app.settings_state.is_job_running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!app.settings_state.is_job_running());
        assert!(app
            .settings_state
            .ollama_status
            .as_deref()
            .unwrap()
            .contains("connection refused"));
        assert!(app.toast.as_ref().unwrap().1);
    }

    #[test]
    fn format_model_size_mb_formats_mb_and_gb() {
        assert_eq!(format_model_size_mb(400 * 1024 * 1024), "400.0 MB");
        assert_eq!(
            format_model_size_mb(1536 * 1024 * 1024),
            "1.50 GB (1536 MB)"
        );
    }

    #[test]
    fn light_mode_accents_meet_wcag_aa_contrast_on_white() {
        fn rel_lum(c: Color32) -> f64 {
            let lin = |ch: u8| {
                let s = ch as f64 / 255.0;
                if s <= 0.03928 {
                    s / 12.92
                } else {
                    ((s + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
        }
        let white_lum = 1.0;
        for raw in [
            WARN_AMBER,
            INCOME_GREEN,
            ACCENT_BLUE,
            PURPLE_ACCENT,
            MUTED_TEXT,
        ] {
            let light_c = theme_accent(raw, false);
            let ratio = (white_lum + 0.05) / (rel_lum(light_c) + 0.05);
            assert!(
                ratio >= 4.5,
                "Expected WCAG AA >= 4.5:1 for {:?} -> {:?}, got {:.2}",
                raw,
                light_c,
                ratio
            );
            assert_eq!(theme_accent(raw, true), raw);
        }
    }

    #[test]
    fn settings_screen_renders_cleanly_across_resolutions() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = AppConfig::from_data_dir(tmp.keep());
        let db = Database::open_in_memory().unwrap();
        let rest_cat = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();
        db.record_learning_example(
            "Ramen Danbo",
            "RAMEN DANBO VANCOUVER BC",
            "Ramen Danbo",
            -2150,
            None,
            rest_cat.id,
            "transactions_ledger",
        )
        .unwrap();

        let mut app = FinanceApp::new(
            db,
            cfg,
            MasterKey::from_bytes([9u8; 32]),
            KeySource::Ephemeral,
        );
        app.active_screen = Screen::Settings;

        let ctx = egui::Context::default();
        crate::ui::theme::apply_theme(&ctx, true);
        for (w, h) in [(960.0_f32, 640.0_f32), (1280.0, 800.0), (1920.0, 1080.0)] {
            for tab in [
                SettingsTab::General,
                SettingsTab::Categories,
                SettingsTab::Backup,
                SettingsTab::Models,
                SettingsTab::Integrations,
            ] {
                app.settings_state.tab = tab;
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::Vec2::new(w, h),
                    )),
                    ..Default::default()
                };
                let mut output = ctx.run_ui(raw, |ui| {
                    app.render_ui(ui);
                });
                output.textures_delta.clear();
            }
        }
        assert!(app.settings_state.cached_micro_model_stats.is_some());
        assert_eq!(app.db.count_learning_examples().unwrap(), 1);
    }
}
