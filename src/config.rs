use crate::error::{FinanceError, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use url::Url;

/// Local AI backend selection mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AiBackendMode {
    /// Auto-select best available local backend: Managed llama.cpp -> Ollama -> In-App Micro-Model.
    #[default]
    Auto,
    /// Use the app-managed loopback `llama-server` (`llama.cpp`) subprocess.
    ManagedLlamaCpp,
    /// Use a local Ollama server.
    Ollama,
    /// Use only the zero-dependency in-app statistical micro-model (no external process).
    InAppMicroModel,
}

impl AiBackendMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            AiBackendMode::Auto => "auto",
            AiBackendMode::ManagedLlamaCpp => "managed_llama_cpp",
            AiBackendMode::Ollama => "ollama",
            AiBackendMode::InAppMicroModel => "in_app_micro_model",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            AiBackendMode::Auto => "Auto (llama.cpp -> Ollama -> In-App Model)",
            AiBackendMode::ManagedLlamaCpp => "Managed llama.cpp Server",
            AiBackendMode::Ollama => "Local Ollama",
            AiBackendMode::InAppMicroModel => "In-App Micro-Model Only",
        }
    }

    pub fn all() -> &'static [AiBackendMode] {
        &[
            AiBackendMode::Auto,
            AiBackendMode::ManagedLlamaCpp,
            AiBackendMode::Ollama,
            AiBackendMode::InAppMicroModel,
        ]
    }
}

impl fmt::Display for AiBackendMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

fn default_llama_port() -> u16 {
    11435
}

fn default_llama_ctx_size() -> u32 {
    4096
}

fn default_auto_start_llama_server() -> bool {
    true
}

fn default_max_statement_bytes() -> u64 {
    25 * 1024 * 1024
}

/// Application configuration persisted locally (never transmitted).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    /// Directory containing the SQLite database, encrypted archive, and config.
    pub data_dir: PathBuf,
    /// Path to the SQLite ledger file.
    pub db_path: PathBuf,
    /// Directory storing encrypted copies of imported statements.
    pub archive_dir: PathBuf,
    /// Ollama API base URL. Restricted to loopback unless `allow_non_loopback_ollama` is true.
    pub ollama_url: String,
    /// Explicit opt-in required to talk to a non-loopback Ollama instance.
    pub allow_non_loopback_ollama: bool,
    /// Pinned chat/classification model name and tag for reproducibility.
    pub ollama_model: String,
    /// Pinned embedding model name and tag.
    pub ollama_embed_model: String,
    /// Ollama HTTP timeout in seconds.
    pub ollama_timeout_secs: u64,
    /// Maximum allowed statement input file size in bytes for CSV and PDF imports (default: 25 MiB).
    /// Existing config files using the legacy `max_pdf_bytes` key are migrated by serde's alias.
    #[serde(default = "default_max_statement_bytes", alias = "max_pdf_bytes")]
    pub max_statement_bytes: u64,
    /// Maximum allowed PDF page count (default: 100 pages).
    pub max_pdf_pages: usize,
    /// Whether to keep full street addresses parsed from Amex statements (default: false for privacy).
    pub keep_full_addresses: bool,
    /// Default outlier threshold in cents for trimmed burn (default: $500.00).
    pub outlier_threshold_cents: i64,
    /// Minimum cosine similarity for embedding-based merchant category reuse.
    pub embedding_similarity_threshold: f32,
    /// Confidence threshold below which transactions go to the Review queue.
    pub review_confidence_threshold: f32,
    /// Batch size for LLM classification (20 to 50).
    pub llm_batch_size: usize,
    /// Active local AI backend selection mode (default: `Auto`).
    #[serde(default)]
    pub ai_backend: AiBackendMode,
    /// Optional explicit path to `llama-server` binary (auto-discovered when `None`).
    #[serde(default)]
    pub llama_server_path: Option<PathBuf>,
    /// Optional explicit path to `.gguf` model file (auto-discovered when `None`).
    #[serde(default)]
    pub llama_model_path: Option<PathBuf>,
    /// Loopback port for managed `llama-server` (default: 11435).
    #[serde(default = "default_llama_port")]
    pub llama_port: u16,
    /// Context window size for managed `llama-server` (default: 4096).
    #[serde(default = "default_llama_ctx_size")]
    pub llama_ctx_size: u32,
    /// Number of GPU layers (`-ngl`) to offload in managed `llama-server` (default: 0 = CPU).
    #[serde(default)]
    pub llama_gpu_layers: i32,
    /// Optional CPU thread count (`-t`) for managed `llama-server`.
    #[serde(default)]
    pub llama_threads: Option<u32>,
    /// Whether to automatically start managed `llama-server` when binary and GGUF model are present.
    #[serde(default = "default_auto_start_llama_server")]
    pub auto_start_llama_server: bool,
    /// Persisted UI theme preference (default: dark).
    #[serde(default)]
    pub light_mode: bool,
    #[serde(default)]
    pub reduce_motion: bool,
    #[serde(default)]
    pub emergency_fund_months: Option<u8>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let data_dir = default_data_dir();
        Self::from_data_dir(data_dir)
    }
}

impl AppConfig {
    pub fn from_data_dir(data_dir: PathBuf) -> Self {
        let db_path = data_dir.join("ledger.db");
        let archive_dir = data_dir.join("archive");
        Self {
            data_dir,
            db_path,
            archive_dir,
            ollama_url: "http://127.0.0.1:11434".to_string(),
            allow_non_loopback_ollama: false,
            ollama_model: "qwen2.5:7b-instruct".to_string(),
            ollama_embed_model: "nomic-embed-text:latest".to_string(),
            ollama_timeout_secs: 60,
            max_statement_bytes: default_max_statement_bytes(),
            max_pdf_pages: 100,
            keep_full_addresses: false,
            outlier_threshold_cents: 50_000,
            embedding_similarity_threshold: 0.85,
            review_confidence_threshold: 0.70,
            llm_batch_size: 25,
            ai_backend: AiBackendMode::Auto,
            llama_server_path: None,
            llama_model_path: None,
            llama_port: default_llama_port(),
            llama_ctx_size: default_llama_ctx_size(),
            llama_gpu_layers: 0,
            llama_threads: None,
            auto_start_llama_server: default_auto_start_llama_server(),
            light_mode: false,
            reduce_motion: false,
            emergency_fund_months: None,
        }
    }

    pub fn llama_endpoint_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.llama_port)
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        std::fs::create_dir_all(&self.data_dir)?;
        std::fs::create_dir_all(&self.archive_dir)?;
        Ok(())
    }

    pub fn config_file_path(&self) -> PathBuf {
        self.data_dir.join("config.json")
    }

    pub fn load_or_default(data_dir: Option<PathBuf>) -> Result<Self> {
        let dir = data_dir.unwrap_or_else(default_data_dir);
        let path = dir.join("config.json");
        if path.exists() {
            let raw = std::fs::read_to_string(&path)?;
            let mut cfg: AppConfig = serde_json::from_str(&raw)?;
            cfg.data_dir = dir;
            if cfg.db_path.as_os_str().is_empty() || !cfg.db_path.starts_with(&cfg.data_dir) {
                cfg.db_path = cfg.data_dir.join("ledger.db");
            }
            if cfg.archive_dir.as_os_str().is_empty() || !cfg.archive_dir.starts_with(&cfg.data_dir)
            {
                cfg.archive_dir = cfg.data_dir.join("archive");
            }
            Ok(cfg)
        } else {
            let cfg = Self::from_data_dir(dir);
            cfg.ensure_dirs()?;
            cfg.save()?;
            Ok(cfg)
        }
    }

    pub fn save(&self) -> Result<()> {
        self.ensure_dirs()?;
        let path = self.config_file_path();
        let json = serde_json::to_string_pretty(self)?;
        crate::crypto::write_atomic(&path, json.as_bytes())
    }

    /// Enforce loopback-only Ollama URL policy unless explicitly opted-in.
    pub fn validate_ollama_url(&self) -> Result<Url> {
        validate_ollama_url_str(&self.ollama_url, self.allow_non_loopback_ollama)
    }
}

pub fn validate_ollama_url_str(url_str: &str, allow_non_loopback: bool) -> Result<Url> {
    let parsed = Url::parse(url_str)
        .map_err(|e| FinanceError::Security(format!("Invalid Ollama URL '{}': {}", url_str, e)))?;

    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(FinanceError::Security(format!(
                "Disallowed URL scheme '{}' for Ollama; expected http or https",
                other
            )));
        }
    }

    if !allow_non_loopback {
        let host = parsed
            .host_str()
            .ok_or_else(|| FinanceError::Security("Ollama URL missing host".into()))?;
        let is_loopback = if host.eq_ignore_ascii_case("localhost") {
            true
        } else if let Ok(ip) = host
            .trim_matches(|c| c == '[' || c == ']')
            .parse::<IpAddr>()
        {
            ip.is_loopback()
        } else {
            false
        };
        if !is_loopback {
            return Err(FinanceError::Security(format!(
                "Refusing non-loopback Ollama host '{}'. Enable 'allow_non_loopback_ollama' explicitly to override.",
                host
            )));
        }
    }

    Ok(parsed)
}

fn resolve_data_dir(primary_dir: PathBuf, legacy_dir: PathBuf) -> PathBuf {
    if !primary_dir.join("ledger.db").exists() && legacy_dir.join("ledger.db").exists() {
        legacy_dir
    } else {
        primary_dir
    }
}

pub fn default_data_dir() -> PathBuf {
    let primary_dir = ProjectDirs::from("ca", "tally", "Tally")
        .map(|proj| proj.data_local_dir().to_path_buf())
        .unwrap_or_else(|| Path::new(".").join(".tally-data"));
    let legacy_dir = ProjectDirs::from("ca", "localfinance", "LocalFinanceManager")
        .map(|legacy| legacy.data_local_dir().to_path_buf())
        .unwrap_or_else(|| Path::new(".").join(".local-finance-data"));
    resolve_data_dir(primary_dir, legacy_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_policy_blocks_remote_hosts() {
        assert!(validate_ollama_url_str("http://127.0.0.1:11434", false).is_ok());
        assert!(validate_ollama_url_str("http://localhost:11434", false).is_ok());
        assert!(validate_ollama_url_str("http://[::1]:11434", false).is_ok());
        assert!(validate_ollama_url_str("http://192.168.1.50:11434", false).is_err());
        assert!(validate_ollama_url_str("https://api.openai.com", false).is_err());
        assert!(validate_ollama_url_str("http://192.168.1.50:11434", true).is_ok());
        for bypass in [
            "http://127.0.0.1@evil.example:11434",
            "http://localhost:11434@evil.example",
            "http://evil.example#@127.0.0.1",
            "http://127.0.0.1.nip.io:11434",
            "http://localhost.evil.example",
            "http://[::ffff:c0a8:132]:11434",
            "http://0.0.0.0:11434",
            "file:///etc/passwd",
        ] {
            assert!(validate_ollama_url_str(bypass, false).is_err(), "{bypass}");
        }
        assert!(validate_ollama_url_str("http://127.1:11434", false).is_ok());
    }

    #[test]
    fn legacy_config_json_deserializes_with_new_defaults() {
        let legacy_json = r#"{
            "data_dir": "/tmp/lfm",
            "db_path": "/tmp/lfm/ledger.db",
            "archive_dir": "/tmp/lfm/archive",
            "ollama_url": "http://127.0.0.1:11434",
            "allow_non_loopback_ollama": false,
            "ollama_model": "qwen2.5:7b-instruct",
            "ollama_embed_model": "nomic-embed-text:latest",
            "ollama_timeout_secs": 60,
            "max_pdf_bytes": 26214400,
            "max_pdf_pages": 100,
            "keep_full_addresses": false,
            "outlier_threshold_cents": 50000,
            "embedding_similarity_threshold": 0.85,
            "review_confidence_threshold": 0.7,
            "llm_batch_size": 25
        }"#;
        let cfg: AppConfig = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(cfg.ai_backend, AiBackendMode::Auto);
        assert_eq!(cfg.max_statement_bytes, 26_214_400);
        assert_eq!(cfg.llama_server_path, None);
        assert_eq!(cfg.llama_model_path, None);
        assert_eq!(cfg.llama_port, 11435);
        assert_eq!(cfg.llama_ctx_size, 4096);
        assert_eq!(cfg.llama_gpu_layers, 0);
        assert_eq!(cfg.llama_threads, None);
        assert!(cfg.auto_start_llama_server);
        assert_eq!(cfg.llama_endpoint_url(), "http://127.0.0.1:11435");
        assert!(!cfg.light_mode);
        assert!(!cfg.reduce_motion);
    }

    #[test]
    fn load_resets_foreign_db_and_archive_paths_into_data_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        let mut cfg = AppConfig::from_data_dir(dir.clone());
        cfg.light_mode = true;
        cfg.reduce_motion = true;
        cfg.save().unwrap();
        let reloaded = AppConfig::load_or_default(Some(dir.clone())).unwrap();
        assert!(reloaded.light_mode);
        assert!(reloaded.reduce_motion);

        // Stored paths pointing into a different data dir get reset into the resolved one.
        let other = tempfile::tempdir().unwrap();
        let foreign = other.path().to_path_buf();
        let mut cfg2 = AppConfig::from_data_dir(foreign.clone());
        cfg2.data_dir = dir.clone();
        let json = serde_json::to_string_pretty(&cfg2).unwrap();
        std::fs::write(dir.join("config.json"), json).unwrap();
        let reloaded2 = AppConfig::load_or_default(Some(dir.clone())).unwrap();
        assert_eq!(reloaded2.db_path, dir.join("ledger.db"));
        assert_eq!(reloaded2.archive_dir, dir.join("archive"));

        // A valid in-dir custom archive dir is preserved.
        cfg.archive_dir = dir.join("vault");
        cfg.save().unwrap();
        let reloaded3 = AppConfig::load_or_default(Some(dir)).unwrap();
        assert_eq!(reloaded3.archive_dir, reloaded3.data_dir.join("vault"));
    }

    #[test]
    fn data_dir_resolution_preserves_legacy_ledger_and_defaults_new_installs_to_tally() {
        let tmp = tempfile::tempdir().unwrap();
        let primary = tmp.path().join("Tally");
        let legacy = tmp.path().join("LocalFinanceManager");

        // 1. Fresh install: neither exists -> use primary Tally directory.
        assert_eq!(resolve_data_dir(primary.clone(), legacy.clone()), primary);

        // 2. Existing legacy user: legacy ledger.db exists, primary does not -> fallback to legacy.
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(legacy.join("ledger.db"), b"sqlite").unwrap();
        assert_eq!(resolve_data_dir(primary.clone(), legacy.clone()), legacy);

        // 3. Primary ledger exists -> always use primary Tally directory.
        std::fs::create_dir_all(&primary).unwrap();
        std::fs::write(primary.join("ledger.db"), b"sqlite").unwrap();
        assert_eq!(resolve_data_dir(primary.clone(), legacy.clone()), primary);
    }

    #[test]
    fn save_replaces_config_atomically_without_leftovers() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = AppConfig::load_or_default(Some(tmp.path().to_path_buf())).unwrap();
        cfg.llm_batch_size = 40;
        cfg.save().unwrap();
        let reloaded = AppConfig::load_or_default(Some(tmp.path().to_path_buf())).unwrap();
        assert_eq!(reloaded.llm_batch_size, 40);
        let leftovers: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }
}
