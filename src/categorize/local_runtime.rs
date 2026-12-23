use crate::categorize::ollama::{
    build_classify_json_schema, build_classify_system_prompt, build_classify_user_payload,
    build_loopback_agent, ensure_success_status, parse_and_validate_classify_response, read_json,
    FewShotExample, LearnedCorrection, LlmClassifyInput, LlmClassifyOutput,
};
use crate::config::{AiBackendMode, AppConfig};
use crate::error::{FinanceError, Result};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use url::Url;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A locally discovered `.gguf` model file for `llama.cpp`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveredModel {
    pub name: String,
    pub path: PathBuf,
    pub size_bytes: u64,
}

/// Curated recommended tiny GGUF model entry for Settings UI & offline setup guidance.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct RecommendedGgufModel {
    pub name: &'static str,
    pub params: &'static str,
    pub size_label: &'static str,
    pub hf_repo: &'static str,
    pub filename: &'static str,
    pub ollama_tag: &'static str,
    pub notes: &'static str,
}

static RECOMMENDED_GGUF_MODELS: &[RecommendedGgufModel] = &[
    RecommendedGgufModel {
        name: "Qwen2.5-1.5B-Instruct (Q4_K_M)",
        params: "1.5B",
        size_label: "~1.1 GB",
        hf_repo: "Qwen/Qwen2.5-1.5B-Instruct-GGUF",
        filename: "qwen2.5-1.5b-instruct-q4_k_m.gguf",
        ollama_tag: "qwen2.5:1.5b",
        notes: "Best accuracy/speed balance for structured JSON transaction classification on CPU.",
    },
    RecommendedGgufModel {
        name: "Qwen3-1.7B (Q4_K_M)",
        params: "1.7B",
        size_label: "~1.2 GB",
        hf_repo: "unsloth/Qwen3-1.7B-GGUF",
        filename: "Qwen3-1.7B-Q4_K_M.gguf",
        ollama_tag: "qwen3:1.7b",
        notes: "Strong merchant reasoning and multilingual support (automatically runs with thinking disabled).",
    },
    RecommendedGgufModel {
        name: "Qwen2.5-3B-Instruct (Q4_K_M)",
        params: "3B",
        size_label: "~2.0 GB",
        hf_repo: "Qwen/Qwen2.5-3B-Instruct-GGUF",
        filename: "qwen2.5-3b-instruct-q4_k_m.gguf",
        ollama_tag: "qwen2.5:3b",
        notes: "Highest accuracy for ambiguous merchants and advisor Q&A on machines with 8GB+ RAM.",
    },
    RecommendedGgufModel {
        name: "Llama-3.2-1B-Instruct (Q4_K_M)",
        params: "1B",
        size_label: "~0.8 GB",
        hf_repo: "bartowski/Llama-3.2-1B-Instruct-GGUF",
        filename: "Llama-3.2-1B-Instruct-Q4_K_M.gguf",
        ollama_tag: "llama3.2:1b",
        notes: "Fast North American brand recognition with a very small memory footprint.",
    },
    RecommendedGgufModel {
        name: "Qwen2.5-0.5B-Instruct (Q4_K_M)",
        params: "0.5B",
        size_label: "~0.4 GB",
        hf_repo: "Qwen/Qwen2.5-0.5B-Instruct-GGUF",
        filename: "qwen2.5-0.5b-instruct-q4_k_m.gguf",
        ollama_tag: "qwen2.5:0.5b",
        notes: "Ultra-lightweight fallback for older CPUs and constrained RAM.",
    },
];

/// Return the top 5 recommended tiny GGUF models for local `llama.cpp` / Ollama classification.
pub fn recommended_gguf_models() -> &'static [RecommendedGgufModel] {
    RECOMMENDED_GGUF_MODELS
}

/// Snapshot of the managed `llama.cpp` runtime and discovered local assets for Settings UI / MCP.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlamaRuntimeStatus {
    pub backend_active: String,
    pub llama_binary_found: Option<PathBuf>,
    pub llama_model_found: Option<PathBuf>,
    pub running: bool,
    pub pid: Option<u32>,
    pub endpoint: String,
    pub model_name: Option<String>,
    pub discovered_models: Vec<DiscoveredModel>,
    pub last_error: Option<String>,
}

/// Strictly enforce loopback-only URLs (`127.0.0.1`, `localhost`, `[::1]`) for managed `llama-server`.
pub fn validate_loopback_only_url(url_str: &str) -> Result<Url> {
    let parsed = Url::parse(url_str).map_err(|e| {
        FinanceError::Security(format!("Invalid llama-server URL '{}': {}", url_str, e))
    })?;

    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(FinanceError::Security(format!(
                "Disallowed URL scheme '{}' for managed llama-server; expected http or https",
                other
            )));
        }
    }

    let host = parsed
        .host_str()
        .ok_or_else(|| FinanceError::Security("Managed llama-server URL missing host".into()))?;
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
            "Refusing non-loopback llama-server host '{}'. Managed llama.cpp is strictly loopback-only.",
            host
        )));
    }

    Ok(parsed)
}

/// Auto-discover the `llama-server` executable across explicit config, exe dir, data dir, and PATH.
pub fn discover_llama_server_binary(config: &AppConfig) -> Option<PathBuf> {
    if let Some(ref explicit) = config.llama_server_path {
        if explicit.is_file() {
            return Some(explicit.clone());
        }
    }

    let binary_names: &[&str] = if cfg!(windows) {
        &["llama-server.exe", "llama-server"]
    } else {
        &["llama-server"]
    };

    let mut search_dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            search_dirs.push(exe_dir.join("bin"));
            search_dirs.push(exe_dir.to_path_buf());
        }
    }
    search_dirs.push(config.data_dir.join("bin"));
    search_dirs.push(config.data_dir.clone());

    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            search_dirs.push(dir);
        }
    }

    for dir in search_dirs {
        for bin in binary_names {
            let candidate = dir.join(bin);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    None
}

/// List all locally discovered `.gguf` models sorted by preference (small fast models first).
pub fn list_discovered_gguf_models(config: &AppConfig) -> Vec<DiscoveredModel> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            dirs.push(exe_dir.join("models"));
        }
    }
    dirs.push(config.data_dir.join("models"));
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("models"));
    }

    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut models: Vec<DiscoveredModel> = Vec::new();

    if let Some(ref explicit) = config.llama_model_path {
        if explicit.is_file() {
            if let Some(m) = build_discovered_model(explicit, &mut seen) {
                models.push(m);
            }
        }
    }

    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
            {
                if let Some(m) = build_discovered_model(&path, &mut seen) {
                    models.push(m);
                }
            }
        }
    }

    models.sort_by(|a, b| {
        model_preference_rank(&a.name)
            .cmp(&model_preference_rank(&b.name))
            .then_with(|| a.size_bytes.cmp(&b.size_bytes))
            .then_with(|| a.name.cmp(&b.name))
    });

    models
}

/// Discover the preferred `.gguf` model file for `llama-server`.
pub fn discover_gguf_model(config: &AppConfig) -> Option<PathBuf> {
    if let Some(ref explicit) = config.llama_model_path {
        if explicit.is_file() {
            return Some(explicit.clone());
        }
    }
    list_discovered_gguf_models(config)
        .into_iter()
        .next()
        .map(|m| m.path)
}

fn build_discovered_model(path: &Path, seen: &mut HashSet<PathBuf>) -> Option<DiscoveredModel> {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !seen.insert(key) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("model.gguf")
        .to_string();
    Some(DiscoveredModel {
        name,
        path: path.to_path_buf(),
        size_bytes: meta.len(),
    })
}

fn model_preference_rank(filename: &str) -> u8 {
    let lower = filename.to_ascii_lowercase();
    if lower.contains("qwen2.5-1.5b") || lower.contains("qwen2.5_1.5b") {
        0
    } else if lower.contains("qwen3-1.7b") || lower.contains("qwen3_1.7b") {
        1
    } else if lower.contains("qwen2.5-3b") || lower.contains("qwen2.5_3b") {
        2
    } else if lower.contains("llama-3.2-1b")
        || lower.contains("llama3.2-1b")
        || lower.contains("llama-3.2_1b")
    {
        3
    } else if lower.contains("gemma-3-1b")
        || lower.contains("gemma3-1b")
        || lower.contains("gemma-3_1b")
    {
        4
    } else if lower.contains("qwen2.5-0.5b") || lower.contains("qwen2.5_0.5b") {
        5
    } else if lower.contains("qwen3-0.6b") || lower.contains("qwen3_0.6b") {
        6
    } else if lower.contains("smollm2-1.7b")
        || lower.contains("smollm2_1.7b")
        || lower.contains("smollm-2-1.7b")
    {
        7
    } else if lower.contains("smollm2-360m")
        || lower.contains("smollm2_360m")
        || lower.contains("smollm-2-360m")
        || lower.contains("smollm2")
        || lower.contains("smollm-2")
    {
        8
    } else if lower.contains("llama-3.2-3b")
        || lower.contains("llama3.2-3b")
        || lower.contains("tinyllama")
        || lower.contains("phi-3")
        || lower.contains("gemma-2-2b")
    {
        9
    } else {
        10
    }
}

/// Process manager for an app-owned, loopback-only `llama-server` (`llama.cpp`) subprocess.
pub struct LlamaServerManager {
    child: Option<Child>,
    pid: Option<u32>,
    binary_path: Option<PathBuf>,
    model_path: Option<PathBuf>,
    port: u16,
    last_error: Option<String>,
}

impl Default for LlamaServerManager {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for LlamaServerManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LlamaServerManager")
            .field("pid", &self.pid)
            .field("binary_path", &self.binary_path)
            .field("model_path", &self.model_path)
            .field("port", &self.port)
            .field("last_error", &self.last_error)
            .finish()
    }
}

impl LlamaServerManager {
    pub fn new() -> Self {
        Self {
            child: None,
            pid: None,
            binary_path: None,
            model_path: None,
            port: 11435,
            last_error: None,
        }
    }

    pub fn endpoint(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// Check if the managed child process is currently alive (reaping it if it exited).
    pub fn is_running(&mut self) -> bool {
        if let Some(ref mut child) = self.child {
            match child.try_wait() {
                Ok(None) => return true,
                Ok(Some(status)) => {
                    self.last_error = Some(format!("llama-server exited with status {}", status));
                    self.child = None;
                    self.pid = None;
                    return false;
                }
                Err(e) => {
                    self.last_error = Some(format!("Failed checking llama-server status: {}", e));
                    self.child = None;
                    self.pid = None;
                    return false;
                }
            }
        }
        false
    }

    /// Start (or reuse) the managed `llama-server` bound strictly to `127.0.0.1:<config.llama_port>`.
    pub fn start(&mut self, config: &AppConfig) -> Result<String> {
        if config.llama_port == 0 {
            let msg = "llama_port must be non-zero".to_string();
            self.last_error = Some(msg.clone());
            return Err(FinanceError::Validation(msg));
        }

        let Some(binary) = discover_llama_server_binary(config) else {
            let msg = "llama-server binary not found in exe/bin, data_dir/bin, or PATH".to_string();
            self.last_error = Some(msg.clone());
            return Err(FinanceError::NotFound(msg));
        };

        let Some(model) = discover_gguf_model(config) else {
            let msg = "No .gguf model found in exe/models or data_dir/models".to_string();
            self.last_error = Some(msg.clone());
            return Err(FinanceError::NotFound(msg));
        };

        // Reuse existing server if running with identical port and model.
        if self.is_running()
            && self.port == config.llama_port
            && self.model_path.as_ref() == Some(&model)
        {
            return Ok(self.endpoint());
        }

        // Stop any stale process with different config.
        if self.child.is_some() {
            self.stop();
        }

        let endpoint = format!("http://127.0.0.1:{}", config.llama_port);
        validate_loopback_only_url(&endpoint)?;

        // A foreign process on the port would answer /health while our child fails to bind.
        if let Err(e) = std::net::TcpListener::bind(("127.0.0.1", config.llama_port)) {
            let msg = format!(
                "llama_port {} on 127.0.0.1 is already in use ({}); stop that process or choose another port",
                config.llama_port, e
            );
            self.last_error = Some(msg.clone());
            return Err(FinanceError::Ollama(msg));
        }

        let mut cmd = Command::new(&binary);
        cmd.arg("-m")
            .arg(&model)
            .arg("--host")
            .arg("127.0.0.1")
            .arg("--port")
            .arg(config.llama_port.to_string())
            .arg("-c")
            .arg(config.llama_ctx_size.max(512).to_string())
            .arg("-ngl")
            .arg(config.llama_gpu_layers.to_string())
            .arg("--embeddings")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        if let Some(threads) = config.llama_threads {
            if threads > 0 {
                cmd.arg("-t").arg(threads.to_string());
            }
        }

        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);

        let mut child = cmd.spawn().map_err(|e| {
            let msg = format!("Failed to spawn llama-server '{}': {}", binary.display(), e);
            self.last_error = Some(msg.clone());
            FinanceError::Ollama(msg)
        })?;

        let pid = child.id();
        self.port = config.llama_port;
        self.binary_path = Some(binary);
        self.model_path = Some(model);
        self.pid = Some(pid);
        self.last_error = None;

        // Poll `/health` briefly (up to 10 seconds) so callers get a ready server.
        let health_url = format!("{}/health", endpoint);
        let agent = build_loopback_agent(Duration::from_millis(600));
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut ready = false;

        while Instant::now() < deadline {
            if let Ok(Some(exit_status)) = child.try_wait() {
                let msg = format!(
                    "llama-server exited prematurely during startup ({})",
                    exit_status
                );
                self.last_error = Some(msg.clone());
                self.pid = None;
                return Err(FinanceError::Ollama(msg));
            }

            if let Ok(resp) = agent.get(&health_url).call() {
                if resp.status() == 200 {
                    ready = true;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }

        self.child = Some(child);

        if !ready {
            log::warn!(
                "Managed llama-server (PID {}) did not report /health=200 within 10s; still starting up",
                pid
            );
        }

        Ok(endpoint)
    }

    /// Cleanly terminate the managed `llama-server` subprocess.
    pub fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.pid = None;
    }

    /// Return current status and discovered local runtime assets.
    pub fn status(&mut self, config: &AppConfig) -> LlamaRuntimeStatus {
        let running = self.is_running();
        let binary_found = discover_llama_server_binary(config);
        let discovered_models = list_discovered_gguf_models(config);
        let model_found = discover_gguf_model(config);
        let endpoint = if running {
            self.endpoint()
        } else {
            config.llama_endpoint_url()
        };
        let model_name = self
            .model_path
            .as_ref()
            .or(model_found.as_ref())
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(ToString::to_string);

        let backend_active = if running {
            "managed_llama_cpp".to_string()
        } else {
            match config.ai_backend {
                AiBackendMode::InAppMicroModel => "in_app_micro_model".to_string(),
                AiBackendMode::Ollama => "ollama".to_string(),
                AiBackendMode::ManagedLlamaCpp => {
                    if binary_found.is_some() && model_found.is_some() {
                        "managed_llama_cpp (stopped)".to_string()
                    } else {
                        "in_app_micro_model (llama.cpp not installed)".to_string()
                    }
                }
                AiBackendMode::Auto => {
                    if binary_found.is_some() && model_found.is_some() {
                        "auto (llama.cpp ready)".to_string()
                    } else {
                        "auto (ollama / in_app_micro_model)".to_string()
                    }
                }
            }
        };

        LlamaRuntimeStatus {
            backend_active,
            llama_binary_found: binary_found,
            llama_model_found: model_found,
            running,
            pid: if running { self.pid } else { None },
            endpoint,
            model_name,
            discovered_models,
            last_error: self.last_error.clone(),
        }
    }
}

impl Drop for LlamaServerManager {
    fn drop(&mut self) {
        self.stop();
    }
}

static GLOBAL_LLAMA_MANAGER: Lazy<Arc<Mutex<LlamaServerManager>>> =
    Lazy::new(|| Arc::new(Mutex::new(LlamaServerManager::new())));

/// Stop the managed `llama-server`. Call on app exit: the global manager is never dropped, so
/// without this the child process outlives the app.
pub fn shutdown_global_llama_manager() {
    match GLOBAL_LLAMA_MANAGER.lock() {
        Ok(mut mgr) => mgr.stop(),
        Err(poisoned) => poisoned.into_inner().stop(),
    }
}

/// Shared process-wide handle to the managed `llama-server` instance so GUI and background
/// worker threads never double-spawn.
pub fn global_llama_manager() -> Arc<Mutex<LlamaServerManager>> {
    Arc::clone(&GLOBAL_LLAMA_MANAGER)
}

/// Loopback-only OpenAI-compatible HTTP client for managed `llama-server`.
pub struct LlamaOpenAiClient {
    base_url: String,
    model_name: String,
    agent: ureq::Agent,
}

impl fmt::Debug for LlamaOpenAiClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LlamaOpenAiClient")
            .field("base_url", &self.base_url)
            .field("model_name", &self.model_name)
            .finish()
    }
}

#[derive(Debug, Deserialize)]
struct OpenAiChatResponse {
    choices: Vec<OpenAiChoice>,
}

#[derive(Debug, Deserialize)]
struct OpenAiChoice {
    message: OpenAiMessage,
}

#[derive(Debug, Deserialize)]
struct OpenAiMessage {
    content: String,
}

#[derive(Debug, Deserialize)]
struct OpenAiEmbedResponse {
    #[serde(default)]
    data: Vec<OpenAiEmbedItem>,
    embedding: Option<Vec<f32>>,
}

#[derive(Debug, Deserialize)]
struct OpenAiEmbedItem {
    embedding: Vec<f32>,
}

impl LlamaOpenAiClient {
    /// Construct a strictly loopback-only client for `llama-server`.
    pub fn new(base_url: &str, model_name: Option<String>, timeout_secs: u64) -> Result<Self> {
        let validated = validate_loopback_only_url(base_url)?;
        let normalized = validated.as_str().trim_end_matches('/').to_string();
        let timeout = Duration::from_secs(timeout_secs.max(1));
        let agent = build_loopback_agent(timeout);
        Ok(Self {
            base_url: normalized,
            model_name: model_name.unwrap_or_else(|| "local-gguf".to_string()),
            agent,
        })
    }

    pub fn from_config(config: &AppConfig) -> Result<Self> {
        let model_name = discover_gguf_model(config)
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));
        Self::new(
            &config.llama_endpoint_url(),
            model_name,
            config.ollama_timeout_secs,
        )
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn model_name(&self) -> &str {
        &self.model_name
    }

    /// Verify `llama-server` reachability via `/health` (falling back to `/v1/models`).
    pub fn health_check(&self) -> Result<()> {
        let health_url = format!("{}/health", self.base_url);
        let resp = match self.agent.get(&health_url).call() {
            Ok(resp) => resp,
            Err(e) => return Err(map_llama_err("llama-server /health", e)),
        };
        if resp.status() == 200 {
            return Ok(());
        }
        if resp.status() == 404 {
            let models_url = format!("{}/v1/models", self.base_url);
            let resp = self
                .agent
                .get(&models_url)
                .call()
                .map_err(|e| map_llama_err("llama-server /v1/models", e))?;
            ensure_success_status("llama-server /v1/models", resp)?;
            return Ok(());
        }
        Err(FinanceError::Ollama(format!(
            "llama-server /health returned HTTP {}",
            resp.status()
        )))
    }

    /// Request an embedding vector via POST `/v1/embeddings`.
    pub fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let url = format!("{}/v1/embeddings", self.base_url);
        let payload = json!({
            "model": self.model_name,
            "input": text,
        });
        let resp = self
            .agent
            .post(&url)
            .send_json(&payload)
            .map_err(|e| map_llama_err("llama-server /v1/embeddings", e))?;
        let resp = ensure_success_status("llama-server /v1/embeddings", resp)?;
        let parsed: OpenAiEmbedResponse = read_json(resp).map_err(|e| {
            FinanceError::Ollama(format!("Failed to parse /v1/embeddings JSON: {}", e))
        })?;
        if let Some(first) = parsed.data.into_iter().next() {
            if !first.embedding.is_empty() {
                return Ok(first.embedding);
            }
        }
        if let Some(emb) = parsed.embedding {
            if !emb.is_empty() {
                return Ok(emb);
            }
        }
        Err(FinanceError::Ollama(
            "llama-server returned an empty embedding vector".into(),
        ))
    }

    /// Classify a batch of transactions via `/v1/chat/completions`, sharing the exact same
    /// hardened prompt, JSON schema, and response validator as `OllamaClient`.
    pub fn classify_batch_with_learning(
        &self,
        items: &[LlmClassifyInput],
        categories: &[(i64, String)],
        examples: &[FewShotExample],
        corrections: &[LearnedCorrection],
    ) -> Result<Vec<LlmClassifyOutput>> {
        if items.is_empty() {
            return Ok(Vec::new());
        }
        if categories.is_empty() {
            return Err(FinanceError::Validation(
                "Cannot classify transactions with an empty category list".into(),
            ));
        }

        let system_prompt = build_classify_system_prompt();
        let user_payload = build_classify_user_payload(items, categories, examples, corrections)?;
        let schema = build_classify_json_schema(categories);
        let chat_url = format!("{}/v1/chat/completions", self.base_url);

        let body_schema = json!({
            "model": self.model_name,
            "temperature": 0.0,
            "chat_template_kwargs": {
                "enable_thinking": false
            },
            "response_format": {
                "type": "json_schema",
                "json_schema": {
                    "name": "transaction_classifications",
                    "strict": true,
                    "schema": schema
                }
            },
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_payload }
            ]
        });

        let first_resp = match self.agent.post(&chat_url).send_json(&body_schema) {
            Ok(r) => r,
            Err(e) => return Err(map_llama_err("llama-server /v1/chat/completions", e)),
        };
        let first_status = first_resp.status().as_u16();
        let resp = if first_status == 400 || first_status == 422 {
            // Fallback for older llama-server builds that only accept json_object.
            let body_obj = json!({
                "model": self.model_name,
                "temperature": 0.0,
                "response_format": { "type": "json_object" },
                "messages": [
                    { "role": "system", "content": system_prompt },
                    { "role": "user", "content": user_payload }
                ]
            });
            self.agent
                .post(&chat_url)
                .send_json(&body_obj)
                .map_err(|e| map_llama_err("llama-server /v1/chat/completions", e))?
        } else {
            first_resp
        };
        let resp = ensure_success_status("llama-server /v1/chat/completions", resp)?;

        let chat: OpenAiChatResponse = read_json(resp).map_err(|e| {
            FinanceError::Ollama(format!(
                "Failed to parse /v1/chat/completions response JSON: {}",
                e
            ))
        })?;
        let content = chat
            .choices
            .into_iter()
            .next()
            .map(|c| c.message.content)
            .ok_or_else(|| {
                FinanceError::Ollama("llama-server returned no choices in chat completion".into())
            })?;

        let allowed_txn_ids: HashSet<i64> = items.iter().map(|i| i.txn_id).collect();
        parse_and_validate_classify_response(&content, categories, &allowed_txn_ids)
    }

    /// Plain chat completion via `/v1/chat/completions` (`temperature: 0.2`).
    pub fn chat_plain(&self, system_prompt: &str, user_payload: &str) -> Result<String> {
        let chat_url = format!("{}/v1/chat/completions", self.base_url);
        let body = json!({
            "model": self.model_name,
            "temperature": 0.2,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_payload }
            ]
        });

        let resp = self
            .agent
            .post(&chat_url)
            .send_json(&body)
            .map_err(|e| map_llama_err("llama-server /v1/chat/completions", e))?;
        let resp = ensure_success_status("llama-server /v1/chat/completions", resp)?;
        let chat: OpenAiChatResponse = read_json(resp).map_err(|e| {
            FinanceError::Ollama(format!(
                "Failed to parse /v1/chat/completions response JSON: {}",
                e
            ))
        })?;
        chat.choices
            .into_iter()
            .next()
            .map(|c| c.message.content)
            .ok_or_else(|| {
                FinanceError::Ollama("llama-server returned no choices in chat completion".into())
            })
    }
}

fn map_llama_err(context: &str, err: ureq::Error) -> FinanceError {
    // With `http_status_as_error(false)` only transport-level failures (connect, IO, timeout,
    // protocol) reach this path; HTTP statuses are handled via `ensure_success_status`.
    FinanceError::Ollama(format!("{} transport error: {}", context, err))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn llama_loopback_policy_strictly_blocks_remote_hosts() {
        assert!(validate_loopback_only_url("http://127.0.0.1:11435").is_ok());
        assert!(validate_loopback_only_url("http://localhost:11435").is_ok());
        assert!(validate_loopback_only_url("http://[::1]:11435").is_ok());

        assert!(matches!(
            validate_loopback_only_url("http://192.168.1.5:11435"),
            Err(FinanceError::Security(_))
        ));
        assert!(matches!(
            validate_loopback_only_url("https://api.openai.com/v1"),
            Err(FinanceError::Security(_))
        ));
        assert!(matches!(
            LlamaOpenAiClient::new("http://10.0.0.10:11435", None, 30),
            Err(FinanceError::Security(_))
        ));
        assert!(LlamaOpenAiClient::new("http://127.0.0.1:11435", None, 30).is_ok());
    }

    #[test]
    fn model_and_binary_discovery_prefers_small_gguf_models() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_path_buf();
        let models_dir = data_dir.join("models");
        let bin_dir = data_dir.join("bin");
        std::fs::create_dir_all(&models_dir).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();

        let big_model = models_dir.join("custom-large-7b.gguf");
        let small_model = models_dir.join("SmolLM2-360M-Instruct-Q4_K_M.gguf");
        let qwen_model = models_dir.join("qwen2.5-1.5b-instruct-q4_k_m.gguf");
        let ignored = models_dir.join("readme.txt");

        std::fs::write(&big_model, vec![0u8; 2048]).unwrap();
        std::fs::write(&small_model, vec![0u8; 512]).unwrap();
        std::fs::write(&qwen_model, vec![0u8; 1024]).unwrap();
        std::fs::write(&ignored, b"not a model").unwrap();

        let bin_name = if cfg!(windows) {
            "llama-server.exe"
        } else {
            "llama-server"
        };
        let fake_bin = bin_dir.join(bin_name);
        std::fs::write(&fake_bin, b"fake").unwrap();

        let cfg = AppConfig::from_data_dir(data_dir);
        let found_bin = discover_llama_server_binary(&cfg);
        assert_eq!(found_bin, Some(fake_bin));

        let discovered = list_discovered_gguf_models(&cfg);
        assert_eq!(discovered.len(), 3);
        assert_eq!(discovered[0].name, "qwen2.5-1.5b-instruct-q4_k_m.gguf");
        assert_eq!(discovered[1].name, "SmolLM2-360M-Instruct-Q4_K_M.gguf");
        assert_eq!(discovered[2].name, "custom-large-7b.gguf");

        let preferred = discover_gguf_model(&cfg).unwrap();
        assert_eq!(preferred, qwen_model);

        let mut mgr = LlamaServerManager::new();
        let st = mgr.status(&cfg);
        assert!(!st.running);
        assert_eq!(st.llama_model_found, Some(qwen_model));
        assert_eq!(st.discovered_models.len(), 3);
    }

    #[test]
    fn model_preference_ranking_and_recommended_catalog() {
        let ordered = [
            "qwen2.5-1.5b-instruct-q4_k_m.gguf",
            "Qwen3-1.7B-Q4_K_M.gguf",
            "qwen2.5-3b-instruct-q4_k_m.gguf",
            "Llama-3.2-1B-Instruct-Q4_K_M.gguf",
            "gemma-3-1b-it-Q4_K_M.gguf",
            "qwen2.5-0.5b-instruct-q4_k_m.gguf",
            "Qwen3-0.6B-Q4_K_M.gguf",
            "SmolLM2-1.7B-Instruct-Q4_K_M.gguf",
            "SmolLM2-360M-Instruct-Q4_K_M.gguf",
        ];
        for (expected_rank, filename) in ordered.iter().enumerate() {
            assert_eq!(
                model_preference_rank(filename) as usize,
                expected_rank,
                "Unexpected rank for '{}'",
                filename
            );
        }

        let catalog = recommended_gguf_models();
        assert_eq!(catalog.len(), 5);
        assert_eq!(catalog[0].ollama_tag, "qwen2.5:1.5b");
        assert_eq!(catalog[1].ollama_tag, "qwen3:1.7b");
    }

    fn serve_once(body: String) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&req).to_ascii_lowercase();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if req.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(body.as_bytes());
        });
        format!("http://{}", addr)
    }

    #[test]
    fn llama_client_rejects_oversized_response_bodies() {
        let ok_url = serve_once(r#"{"choices":[{"message":{"content":"hi"}}]}"#.to_string());
        let client = LlamaOpenAiClient::new(&ok_url, None, 30).unwrap();
        assert_eq!(client.chat_plain("sys", "user").unwrap(), "hi");

        let huge = format!(
            r#"{{"choices":[{{"message":{{"content":"{}"}}}}]}}"#,
            "a".repeat(11 * 1024 * 1024)
        );
        let big_url = serve_once(huge);
        let client = LlamaOpenAiClient::new(&big_url, None, 30).unwrap();
        assert!(client.chat_plain("sys", "user").is_err());
    }

    #[test]
    fn start_refuses_port_already_in_use() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().to_path_buf();
        std::fs::create_dir_all(data_dir.join("models")).unwrap();
        std::fs::create_dir_all(data_dir.join("bin")).unwrap();
        std::fs::write(data_dir.join("models").join("tiny.gguf"), b"gguf").unwrap();
        let bin = data_dir.join("bin").join("llama-server-fake");
        std::fs::write(&bin, b"fake").unwrap();

        let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut cfg = AppConfig::from_data_dir(data_dir);
        cfg.llama_server_path = Some(bin);
        cfg.llama_port = occupied.local_addr().unwrap().port();

        let mut mgr = LlamaServerManager::new();
        let err = mgr.start(&cfg).unwrap_err().to_string();
        assert!(err.contains("already in use"), "{}", err);
        assert!(!mgr.is_running());
        assert!(mgr
            .status(&cfg)
            .last_error
            .unwrap()
            .contains("already in use"));
    }
}
