use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sfoltire_core::RefoldConfig;

use crate::error::GatewayError;

/// How to ask the upstream to stop emitting reasoning for one request.
///
/// Every OpenAI-compatible server spells this differently, and a strict server
/// answers 400 when it sees an unknown field. `Auto` resolves from the upstream
/// port (Ollama 11434, LM Studio 1234, everything else TabbyAPI/llama.cpp).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThinkingToggleMode {
    Auto,
    /// TabbyAPI / ExLlamaV3: `enable_thinking: false` and `reasoning_effort`.
    Tabby,
    /// llama.cpp / llama-server: `chat_template_kwargs.enable_thinking`.
    LlamaCpp,
    /// vLLM / OpenAI: `reasoning_effort: "none"`.
    OpenAiEffort,
    /// Ollama: `think: false` (plus the effort hint it understands).
    Ollama,
    /// Send nothing; leave whatever the caller set.
    None,
}

impl ThinkingToggleMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(Self::Auto),
            "tabby" | "tabbyapi" | "exllama" => Some(Self::Tabby),
            "llamacpp" | "llama.cpp" | "llama-server" | "llama_server" => Some(Self::LlamaCpp),
            "openai_effort" | "openai" | "effort" | "vllm" => Some(Self::OpenAiEffort),
            "ollama" => Some(Self::Ollama),
            "none" | "off" => Some(Self::None),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Tabby => "tabby",
            Self::LlamaCpp => "llamacpp",
            Self::OpenAiEffort => "openai_effort",
            Self::Ollama => "ollama",
            Self::None => "none",
        }
    }
}

/// Optional per-upstream or global normalization policy for `reasoning_effort`
/// (both at root and inside `chat_template_kwargs`).
///
/// Defaults to [`ReasoningEffortMap::Passthrough`], which performs zero mutation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReasoningEffortMap {
    /// Leave `reasoning_effort` untouched (default).
    #[default]
    Passthrough,
    /// Map `medium`/`minimal` -> `low` and `xhigh`/`max` -> `high`.
    MediumToLow,
    /// Map `medium`/`xhigh`/`max` -> `high` and `minimal` -> `low`.
    MediumToHigh,
    /// Apply `apply_thinking_off_mode` on `off`/`none`, and strip `reasoning_effort`
    /// when `thinking_mode != ThinkingToggleMode::OpenAiEffort`.
    Strip,
}

impl ReasoningEffortMap {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "passthrough" | "default" | "keep" => Some(Self::Passthrough),
            "medium_to_low" | "medium-to-low" | "low" => Some(Self::MediumToLow),
            "medium_to_high" | "medium-to-high" | "high" => Some(Self::MediumToHigh),
            "strip" | "remove" => Some(Self::Strip),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passthrough => "passthrough",
            Self::MediumToLow => "medium_to_low",
            Self::MediumToHigh => "medium_to_high",
            Self::Strip => "strip",
        }
    }
}

/// Validate an upstream alias carried in `/u/<alias>/v1/...`, `X-Sfoltire-Upstream`,
/// `SFOLTIRE_UPSTREAMS`, or `POST /v1/settings`.
/// Operates on raw bytes before percent-decoding so `%2e%2e`, `%2f`, `*`, etc.
/// are rejected outright. Returns the lowercase-normalized alias.
pub fn validate_upstream_alias(alias: &str) -> Result<String, &'static str> {
    if alias.is_empty() || alias.len() > 64 {
        return Err("upstream alias must be between 1 and 64 ASCII characters");
    }
    if alias == "." || alias == ".." || alias.contains("..") {
        return Err("upstream alias must not be '.' or contain '..'");
    }
    if !alias
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("upstream alias may only contain [A-Za-z0-9._-]");
    }
    Ok(alias.to_ascii_lowercase())
}

/// Convert a validated upstream alias into its env-var suffix
/// (e.g. `"my-cloud.v1"` -> `"MY_CLOUD_V1"`).
pub fn upstream_alias_env_key(alias: &str) -> String {
    alias
        .chars()
        .map(|c| match c {
            '-' | '.' => '_',
            other => other.to_ascii_uppercase(),
        })
        .collect()
}

/// Environment variables that must NEVER be referenced as an upstream API key
/// (prevents exfiltrating gateway auth tokens or DB credentials).
pub fn is_forbidden_api_key_env(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_uppercase().as_str(),
        "SFOLTIRE_API_TOKEN"
            | "SFOLTIRE_API_KEY"
            | "DATABASE_URL"
            | "POSTGRES_PASSWORD"
            | "PGPASSWORD"
    )
}

/// Strict allowlist for `api_key_env` submitted via HTTP `POST /v1/settings`:
/// must be `SFOLTIRE_UPSTREAM_<ALIAS>_API_KEY` so callers cannot probe or
/// exfiltrate arbitrary host environment variables.
pub fn validate_settings_api_key_env(name: &str) -> Result<(), &'static str> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 128 {
        return Err("api_key_env must be 1..=128 ASCII characters");
    }
    if is_forbidden_api_key_env(trimmed) {
        return Err("api_key_env references a forbidden gateway/database secret");
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    {
        return Err("api_key_env may only contain [A-Z0-9_]");
    }
    let Some(mid) = trimmed
        .strip_prefix("SFOLTIRE_UPSTREAM_")
        .and_then(|s| s.strip_suffix("_API_KEY"))
    else {
        return Err("api_key_env in settings must match SFOLTIRE_UPSTREAM_<ALIAS>_API_KEY");
    };
    if mid.is_empty() {
        return Err("api_key_env in settings must match SFOLTIRE_UPSTREAM_<ALIAS>_API_KEY");
    }
    Ok(())
}

/// Whether two URLs share the exact same normalized `(scheme, host, port)` origin.
pub fn same_origin(a: &str, b: &str) -> bool {
    fn origin(url: &str) -> Option<(String, String, u16)> {
        let parsed = reqwest::Url::parse(url.trim()).ok()?;
        let scheme = parsed.scheme().to_ascii_lowercase();
        let host = parsed.host_str()?.to_ascii_lowercase();
        let port = parsed.port_or_known_default()?;
        Some((scheme, host, port))
    }
    match (origin(a), origin(b)) {
        (Some(l), Some(r)) => l == r,
        _ => false,
    }
}

/// Named upstream server profile (local Ollama/llama.cpp/vLLM or cloud
/// DeepSeek/OpenRouter/OpenAI/Anthropic).
///
/// `api_key` is kept strictly in memory, redacted in `Debug`, and never
/// serialized or persisted to PostgreSQL.
#[derive(Clone, PartialEq, Eq)]
pub struct UpstreamProfile {
    pub alias: String,
    pub base_url: String,
    pub api_key_env: Option<String>,
    pub api_key: Option<String>,
    pub max_ctx: Option<usize>,
    pub thinking_toggle_mode: Option<ThinkingToggleMode>,
    pub reasoning_effort_map: Option<ReasoningEffortMap>,
    pub default_model: Option<String>,
    /// When `true`, `resolve_api_key()` never falls back to the implicit
    /// `SFOLTIRE_UPSTREAM_<ALIAS>_API_KEY` process env var (set when a key is
    /// explicitly cleared or the upstream's origin changes).
    pub suppress_default_env: bool,
}

impl fmt::Debug for UpstreamProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpstreamProfile")
            .field("alias", &self.alias)
            .field("base_url", &self.base_url)
            .field("api_key_env", &self.api_key_env)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("max_ctx", &self.max_ctx)
            .field("thinking_toggle_mode", &self.thinking_toggle_mode)
            .field("reasoning_effort_map", &self.reasoning_effort_map)
            .field("default_model", &self.default_model)
            .field("suppress_default_env", &self.suppress_default_env)
            .finish()
    }
}

impl UpstreamProfile {
    /// Resolve the upstream API key in memory: explicit in-memory `api_key`
    /// (`Some("")` acts as an explicit runtime clear/reset tombstone that
    /// suppresses boot-time `std::env` fallback), then custom `api_key_env`
    /// (strictly bound when configured—never falling through to the default
    /// alias env var if unset), then `SFOLTIRE_UPSTREAM_<ALIAS_UPPER>_API_KEY`
    /// unless `suppress_default_env` is set.
    pub fn resolve_api_key(&self) -> Option<String> {
        if let Some(ref key) = self.api_key {
            let trimmed = key.trim();
            return (!trimmed.is_empty()).then(|| trimmed.to_string());
        }
        if let Some(ref env_name) = self.api_key_env {
            let trimmed_name = env_name.trim();
            if !trimmed_name.is_empty() {
                if is_forbidden_api_key_env(trimmed_name) {
                    return None;
                }
                return std::env::var(trimmed_name)
                    .ok()
                    .map(|v| v.trim().to_string())
                    .filter(|s| !s.is_empty());
            }
        }
        if self.suppress_default_env {
            return None;
        }
        let default_env = format!(
            "SFOLTIRE_UPSTREAM_{}_API_KEY",
            upstream_alias_env_key(&self.alias)
        );
        if let Ok(val) = std::env::var(&default_env) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        None
    }

    pub fn to_public(&self) -> UpstreamProfilePublic {
        UpstreamProfilePublic {
            alias: self.alias.clone(),
            base_url: self.base_url.clone(),
            max_ctx: self.max_ctx,
            thinking_toggle_mode: self.thinking_toggle_mode.map(|m| m.as_str().to_string()),
            reasoning_effort_map: self.reasoning_effort_map.map(|m| m.as_str().to_string()),
            default_model: self.default_model.clone(),
            api_key_env: self.api_key_env.clone(),
            has_api_key: self.resolve_api_key().is_some(),
        }
    }
}

/// Safe, non-secret projection of `UpstreamProfile` for HTTP APIs and
/// `gateway_settings` persistence. Never contains raw API keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamProfilePublic {
    pub alias: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ctx: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_toggle_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort_map: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default)]
    pub has_api_key: bool,
}

/// Effective upstream target resolved for a single HTTP request.
///
/// `auth_header` is kept strictly in memory and redacted in `Debug`.
#[derive(Clone)]
pub struct ResolvedUpstream {
    pub alias: String,
    pub base_url: String,
    pub max_ctx: Option<usize>,
    pub thinking_mode: ThinkingToggleMode,
    pub reasoning_effort_map: ReasoningEffortMap,
    pub default_model: Option<String>,
    pub auth_header: Option<String>,
}

impl fmt::Debug for ResolvedUpstream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedUpstream")
            .field("alias", &self.alias)
            .field("base_url", &self.base_url)
            .field("max_ctx", &self.max_ctx)
            .field("thinking_mode", &self.thinking_mode)
            .field("reasoning_effort_map", &self.reasoning_effort_map)
            .field("default_model", &self.default_model)
            .field(
                "auth_header",
                &self.auth_header.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl ResolvedUpstream {
    pub fn default_from_config(cfg: &Config) -> Self {
        let default_key = std::env::var("SFOLTIRE_UPSTREAM_DEFAULT_API_KEY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            alias: "default".to_string(),
            base_url: cfg.upstream_url.clone(),
            max_ctx: cfg.upstream_max_ctx,
            thinking_mode: cfg.thinking_mode(),
            reasoning_effort_map: cfg.reasoning_effort_map,
            default_model: None,
            auth_header: default_key.map(|k| format!("Bearer {k}")),
        }
    }

    pub fn is_default(&self) -> bool {
        self.alias == "default"
    }

    pub fn chat_completions_url(&self) -> String {
        format!("{}/chat/completions", self.base_url)
    }

    pub fn models_url(&self) -> String {
        format!("{}/models", self.base_url)
    }

    pub fn upstream_root(&self) -> String {
        self.base_url
            .strip_suffix("/v1")
            .unwrap_or(&self.base_url)
            .trim_end_matches('/')
            .to_string()
    }

    pub fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.auth_header {
            Some(auth) => req.header(reqwest::header::AUTHORIZATION, auth),
            None => req,
        }
    }
}

/// Runtime configuration, sourced from the environment only.
///
/// Everything has a working default for this machine (`:8083` gateway, TabbyAPI
/// on `:8080`, Harrier embeddings on `:8082`) so `sfoltire-gateway serve` works
/// with no arguments and no `.env` file.
#[derive(Debug, Clone)]
pub struct Config {
    pub bind: SocketAddr,
    pub database_url: String,
    /// When set, every route except `/health` and the static UI shell requires
    /// `Authorization: Bearer <token>`. Off by default for loopback use.
    pub api_token: Option<String>,
    /// When non-empty, `POST /v1/index` only accepts roots under these paths.
    /// When empty, the roots registered by `serve --watch` are used instead;
    /// when there are none either, the request is allowed (loopback default).
    pub index_allowlist: Vec<PathBuf>,
    /// How to disable thinking for rescue/loop-break requests.
    pub thinking_toggle_mode: ThinkingToggleMode,
    /// Optional `reasoning_effort` normalization policy (default `Passthrough`).
    pub reasoning_effort_map: ReasoningEffortMap,
    /// OpenAI-compatible base URL *including* `/v1`.
    pub upstream_url: String,
    /// Optional explicit upstream context ceiling override (`n_ctx` / `max_seq_len`).
    /// When `None`, the gateway probes the upstream (`/v1/model`, `/props`, `/v1/models`).
    pub upstream_max_ctx: Option<usize>,
    /// Named secondary upstreams addressed via `/u/<alias>/v1` or `X-Sfoltire-Upstream`.
    /// Alias `"default"` always resolves to `upstream_url`.
    pub upstreams: BTreeMap<String, UpstreamProfile>,
    /// Normalized `upstream_alias_env_key` values whose boot-time
    /// `SFOLTIRE_UPSTREAM_<KEY>_API_KEY` env var has been explicitly cleared or
    /// invalidated by a cross-origin URL change in this process.
    pub suppressed_upstream_env_keys: BTreeSet<String>,
    /// Boot-time origin (`base_url`) recorded per `upstream_alias_env_key` from
    /// environment variables so omitting and re-adding an alias at a different
    /// origin cannot silently reuse the original boot-time API key.
    pub boot_upstream_origins: BTreeMap<String, String>,
    /// Optional dedicated OpenAI-compatible upstream URL (including `/v1`) for
    /// `count_semantic` map micro-batches (`SFOLTIRE_MAP_UPSTREAM`). When unset
    /// or equal to `upstream_url`, `count_semantic` runs strictly sequentially
    /// (`concurrency = 1`) to protect the main GPU KV cache.
    pub map_upstream_url: Option<String>,
    /// Optional explicit model name for `count_semantic` map micro-batches
    /// (`SFOLTIRE_MAP_MODEL`).
    pub map_model: Option<String>,
    /// Embedding service base URL *including* `/v1`.
    pub embed_url: String,
    pub embed_model: String,
    pub embed_dim: usize,
    pub embed_batch: usize,
    pub embed_enabled: bool,
    /// `qwen` | `deepseek` | `generic`.
    pub reasoning_adapter: String,
    pub project: String,
    pub refold: RefoldConfig,
    pub rrf_k: f64,
    /// RRF weights for `[fts, trigram, vector, ppr]`.
    pub weights: [f64; 4],
    pub top_k: usize,
    pub candidate_limit: usize,
    pub strip_reasoning: bool,
    pub request_timeout: Duration,
    pub max_conns: u32,
    pub mcp_max_conns: u32,
    pub hnsw_ef_search: i32,
    pub trgm_threshold: f32,
    /// Inject matching live `VERIFIED_TRUE`/`FALSIFIED` facts and `pin`/`live_*`
    /// fields at the tail of `/v1/chat/completions` without mutating prefix cache.
    pub tail_truth: bool,
    /// Keep assistant reasoning_content untouched below the ReFold watermark so KV cache prefixes stay byte-identical.
    pub preserve_prefix_below_watermark: bool,
    /// Bounded character budget for automatic tail snippet recall when a client
    /// has no MCP `recall_memory` tool registered (`0` disables auto-recall).
    pub tail_recall_chars: usize,
    /// Strip the `-clean` suffix from a model alias and, depending on whether
    /// reasoning is enabled, ban Hanzi tokens upstream or remove them from the
    /// visible answer.
    pub clean_alias: bool,
    /// JSON array of token ids banned when `-clean` is used with reasoning off.
    pub hanzi_ban_path: Option<std::path::PathBuf>,
    pub hanzi_ban_ids: Vec<u32>,
    /// Recover a blank `finish_reason == "length"` reply by compressing the
    /// partial reasoning and re-prefilling a short final answer.
    pub length_rescue: bool,
    pub length_rescue_max_tokens: u32,
    /// Abort a reasoning stream that is circling and synthesise the answer.
    pub loop_break: bool,
    pub loop_break_cosine: f32,
    pub loop_break_min_tokens: usize,
    pub loop_break_lambda: f32,
    pub loop_break_keep: usize,
    pub loop_break_max_tokens: u32,
    /// Runaway-reasoning ceiling (chars) while `loop_break` is enabled; `0` is
    /// unlimited. Prevents small models in `thinking=high` from spinning for
    /// minutes without emitting an answer.
    pub loop_max_reasoning_chars: usize,
    /// Per-chunk idle timeout for supervised SSE streams; `0` disables it. A
    /// stalled upstream otherwise leaves the client in `phase: streaming`.
    pub stream_idle_timeout_secs: u64,
    /// How long a streamed chat request waits for the upstream's response
    /// headers before opening the SSE body and sending keepalive comments.
    /// Also the keepalive comment interval. Milliseconds so tests can exercise
    /// the slow-prefill path without waiting 15 seconds.
    pub sse_keepalive_ms: u64,
    /// Defer background embedding while an LLM request is active, up to this
    /// many seconds (`0` disables). Only applies when the embedder shares a
    /// host:port with the upstream (one Ollama/LM Studio process).
    pub embed_defer_secs: u64,
    /// UI language preference (`auto` | `es` | `en` | `zh`), persisted via Settings.
    pub ui_lang: String,
    /// UI timestamp format (`24h` | `iso` | `us`), persisted via Settings.
    pub date_format: String,
    /// Maximum HTTP request body size in MiB (default 512 MiB, configurable up
    /// to 4096 MiB) so large multimodal images, videos, and KB uploads never hit
    /// `413 Payload Too Large` (prefer `file:///abs/path` for multi-GB videos).
    pub max_body_mb: usize,
    /// Run pure-Rust deterministic pre-flight syntax & identifier-drift guards
    /// (`date_1` vs `date_01`, invalid JSON/Python/HTML, escaped newlines) and
    /// cross-lingual semantic session recall hints at the prompt tail.
    pub contract_guard: bool,
    /// Inject passive tree-sitter `[syntax_alert: ...]` hints on user turns
    /// when indexed workspace files contain syntax errors.
    pub syntax_alerts: bool,
    /// Number of newest historical images/keyframes kept raw in live context before
    /// monotonically folding older visuals into deterministic stubs (`0` disables).
    pub keep_recent_visuals: usize,
    /// Hard per-video Qwen4-VL vision-token ceiling when transcoding `video_url` inputs.
    pub max_video_tokens: usize,
    /// Maximum pixel edge (`width` or `height`) for incoming `data:image/...` parts
    /// (`0` disables downscaling; non-zero downscales 4K/oversized captures deterministically).
    pub max_image_edge: u32,
    /// Optional explicit cosine similarity floor overriding the embedder-family
    /// calibrated gate for Rama B session semantic recall (`SFOLTIRE_SEMANTIC_RECALL_MIN_SIM`).
    pub semantic_recall_min_sim: Option<f64>,
    /// Target Unicode character length for prose/log/tool sub-chunks
    /// (`SFOLTIRE_CHUNK_TARGET_CHARS`, default `800`, clamped to `300..=1400`).
    pub chunk_target_chars: usize,
    /// CSLS hubness penalty weight (`SFOLTIRE_CSLS_LAMBDA`, default `0.70`,
    /// clamped to `0.0..=1.2`; `0.0` disables hubness scaling).
    pub csls_lambda: f64,
    /// Optional `.env` file path used by `POST`/`DELETE /v1/upstreams` (`None` in
    /// unit/integration tests unless explicitly pointed at a temp `.env`).
    pub env_file_path: Option<PathBuf>,
    /// Automatic session/fold retention window in days (`SFOLTIRE_RETENTION_DAYS`,
    /// `0` = disabled; `> 0` runs periodic cleanup matching `sfoltire gc --older-than N`).
    pub retention_days: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            bind: "127.0.0.1:8083".parse().expect("valid default bind addr"),
            database_url: "postgres://sfoltire:CHANGE_ME@127.0.0.1:5433/sfoltire".to_string(),
            api_token: None,
            index_allowlist: Vec::new(),
            thinking_toggle_mode: ThinkingToggleMode::Auto,
            reasoning_effort_map: ReasoningEffortMap::Passthrough,
            upstream_url: "http://127.0.0.1:8080/v1".to_string(),
            upstream_max_ctx: None,
            upstreams: BTreeMap::new(),
            suppressed_upstream_env_keys: BTreeSet::new(),
            boot_upstream_origins: BTreeMap::new(),
            map_upstream_url: None,
            map_model: None,
            embed_url: "http://127.0.0.1:8082/v1".to_string(),
            embed_model: "microsoft/harrier-oss-v1-0.6b".to_string(),
            embed_dim: 1024,
            embed_batch: 32,
            embed_enabled: true,
            reasoning_adapter: "qwen".to_string(),
            project: "default".to_string(),
            refold: RefoldConfig::default(),
            rrf_k: 60.0,
            weights: [1.0, 0.8, 1.0, 1.2],
            top_k: 10,
            candidate_limit: 200,
            strip_reasoning: false,
            request_timeout: Duration::from_secs(600),
            max_conns: 16,
            mcp_max_conns: 2,
            hnsw_ef_search: 100,
            trgm_threshold: 0.15,
            tail_truth: true,
            preserve_prefix_below_watermark: true,
            tail_recall_chars: 1_200,
            clean_alias: true,
            hanzi_ban_path: None,
            hanzi_ban_ids: Vec::new(),
            length_rescue: true,
            length_rescue_max_tokens: 1_600,
            loop_break: false,
            loop_break_cosine: 0.90,
            loop_break_min_tokens: 1_200,
            loop_break_lambda: 0.7,
            loop_break_keep: 6,
            loop_break_max_tokens: 1_600,
            loop_max_reasoning_chars: 96_000,
            stream_idle_timeout_secs: 120,
            sse_keepalive_ms: 15_000,
            embed_defer_secs: 60,
            ui_lang: "es".to_string(),
            date_format: "24h".to_string(),
            max_body_mb: 512,
            contract_guard: true,
            syntax_alerts: true,
            keep_recent_visuals: 6,
            max_video_tokens: 3_600,
            max_image_edge: 1_536,
            semantic_recall_min_sim: None,
            chunk_target_chars: crate::chunking::DEFAULT_PROSE_CHUNK_TARGET_CHARS,
            csls_lambda: crate::csls::DEFAULT_CSLS_LAMBDA,
            env_file_path: None,
            retention_days: 0,
        }
    }
}

impl Config {
    pub fn from_env() -> Result<Self, GatewayError> {
        let mut cfg = Self {
            env_file_path: Some(resolve_default_env_file_path()),
            ..Self::default()
        };

        if let Ok(v) = std::env::var("SFOLTIRE_BIND") {
            cfg.bind = v
                .parse()
                .map_err(|e| GatewayError::Config(format!("SFOLTIRE_BIND={v:?}: {e}")))?;
        }
        if let Ok(v) = std::env::var("DATABASE_URL") {
            cfg.database_url = v;
        }
        let api_tok_env = std::env::var("SFOLTIRE_API_TOKEN").ok();
        let api_key_env = std::env::var("SFOLTIRE_API_KEY").ok();
        cfg.api_token = resolve_api_token_values(api_tok_env.as_deref(), api_key_env.as_deref());
        if let Ok(v) = std::env::var("SFOLTIRE_INDEX_ALLOWLIST") {
            cfg.index_allowlist = split_allowlist_paths(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_MCP_MAX_CONNS") {
            cfg.mcp_max_conns = parse_env::<u32>("SFOLTIRE_MCP_MAX_CONNS", &v)?.clamp(1, 32);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_THINKING_TOGGLE_MODE") {
            cfg.thinking_toggle_mode = ThinkingToggleMode::parse(&v).ok_or_else(|| {
                GatewayError::Config(format!(
                    "SFOLTIRE_THINKING_TOGGLE_MODE={v:?}: expected auto|tabby|openai_effort|ollama|none"
                ))
            })?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_REASONING_EFFORT_MAP") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                cfg.reasoning_effort_map = ReasoningEffortMap::parse(trimmed).ok_or_else(|| {
                    GatewayError::Config(format!(
                        "SFOLTIRE_REASONING_EFFORT_MAP={v:?}: expected passthrough|medium_to_low|medium_to_high|strip"
                    ))
                })?;
            }
        }
        if let Ok(v) = std::env::var("SFOLTIRE_UPSTREAM") {
            cfg.upstream_url = normalize_v1_base_url(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_UPSTREAM_MAX_CTX") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                cfg.upstream_max_ctx = Some(parse_env("SFOLTIRE_UPSTREAM_MAX_CTX", trimmed)?);
            }
        }
        {
            let env_pairs: Vec<(String, String)> = std::env::vars().collect();
            let json_raw = std::env::var("SFOLTIRE_UPSTREAMS").ok();
            cfg.upstreams = load_upstreams_from_env_pairs(json_raw.as_deref(), &env_pairs)?;
            cfg.boot_upstream_origins = cfg
                .upstreams
                .values()
                .map(|p| (upstream_alias_env_key(&p.alias), p.base_url.clone()))
                .collect();
        }
        if let Ok(v) = std::env::var("SFOLTIRE_MAP_UPSTREAM") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                cfg.map_upstream_url = Some(normalize_v1_base_url(trimmed));
            }
        }
        if let Ok(v) = std::env::var("SFOLTIRE_MAP_MODEL") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                cfg.map_model = Some(trimmed.to_string());
            }
        }
        if let Ok(v) = std::env::var("SFOLTIRE_EMBED_URL") {
            cfg.embed_url = normalize_v1_base_url(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_EMBED_MODEL") {
            cfg.embed_model = v;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_EMBED_DIM") {
            cfg.embed_dim = parse_env("SFOLTIRE_EMBED_DIM", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_EMBED_DISABLED") {
            cfg.embed_enabled = !truthy(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_REASONING_ADAPTER") {
            cfg.reasoning_adapter = v;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_PROJECT") {
            cfg.project = v;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_TOP_K") {
            cfg.top_k = parse_env("SFOLTIRE_TOP_K", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_RRF_K") {
            cfg.rrf_k = parse_env("SFOLTIRE_RRF_K", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_STRIP_REASONING") {
            cfg.strip_reasoning = truthy(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_REFOLD_KEEP") {
            cfg.refold.keep_recent = parse_env("SFOLTIRE_REFOLD_KEEP", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_REFOLD_MAX_CHARS") {
            cfg.refold.max_inline_chars = parse_env("SFOLTIRE_REFOLD_MAX_CHARS", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_REFOLD_MAX_THINK_CHARS") {
            cfg.refold.max_think_chars = parse_env("SFOLTIRE_REFOLD_MAX_THINK_CHARS", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_REFOLD_STRIDE") {
            cfg.refold.stride = parse_env::<usize>("SFOLTIRE_REFOLD_STRIDE", &v)?.max(1);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_REFOLD_PENDING_MAX_CHARS") {
            cfg.refold.pending_max_chars = parse_env("SFOLTIRE_REFOLD_PENDING_MAX_CHARS", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_REFOLD_QUERY_GUARD") {
            cfg.refold.query_guard = truthy(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_REFOLD_QUERY_GUARD_GRAPH") {
            cfg.refold.query_guard_graph = truthy(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_REFOLD_COORDINATED_EPOCH") {
            cfg.refold.coordinated_epoch = truthy(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_REFOLD_ACTIVATE_PCT") {
            cfg.refold.activate_pct =
                parse_env::<f32>("SFOLTIRE_REFOLD_ACTIVATE_PCT", &v)?.clamp(0.0, 1.0);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_REFOLD_LOW_PCT") {
            cfg.refold.target_low_pct =
                parse_env::<f32>("SFOLTIRE_REFOLD_LOW_PCT", &v)?.clamp(0.0, 1.0);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_ADMISSION_CRUSH_CHARS") {
            cfg.refold.admission_crush_chars = parse_env("SFOLTIRE_ADMISSION_CRUSH_CHARS", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_TAIL_TRUTH") {
            cfg.tail_truth = truthy(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_PRESERVE_PREFIX_BELOW_WATERMARK") {
            cfg.preserve_prefix_below_watermark = truthy(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_TAIL_RECALL_CHARS") {
            cfg.tail_recall_chars = parse_env("SFOLTIRE_TAIL_RECALL_CHARS", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_CLEAN_ALIAS") {
            cfg.clean_alias = truthy(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_HANZI_BAN") {
            let path = std::path::PathBuf::from(v);
            let raw = std::fs::read_to_string(&path).map_err(|e| {
                GatewayError::Config(format!("SFOLTIRE_HANZI_BAN {}: {e}", path.display()))
            })?;
            cfg.hanzi_ban_ids = serde_json::from_str::<Vec<u32>>(&raw).map_err(|e| {
                GatewayError::Config(format!("SFOLTIRE_HANZI_BAN {}: {e}", path.display()))
            })?;
            cfg.hanzi_ban_path = Some(path);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_LENGTH_RESCUE") {
            cfg.length_rescue = truthy(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_LENGTH_RESCUE_MAX_TOKENS") {
            cfg.length_rescue_max_tokens = parse_env("SFOLTIRE_LENGTH_RESCUE_MAX_TOKENS", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_LOOP_BREAK") {
            cfg.loop_break = truthy(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_LOOP_BREAK_COSINE") {
            cfg.loop_break_cosine =
                parse_env::<f32>("SFOLTIRE_LOOP_BREAK_COSINE", &v)?.clamp(-1.0, 1.0);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_LOOP_BREAK_MIN_TOKENS") {
            cfg.loop_break_min_tokens = parse_env("SFOLTIRE_LOOP_BREAK_MIN_TOKENS", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_LOOP_BREAK_LAMBDA") {
            cfg.loop_break_lambda =
                parse_env::<f32>("SFOLTIRE_LOOP_BREAK_LAMBDA", &v)?.clamp(0.0, 1.0);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_LOOP_BREAK_KEEP") {
            cfg.loop_break_keep = parse_env::<usize>("SFOLTIRE_LOOP_BREAK_KEEP", &v)?.max(1);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_LOOP_BREAK_MAX_TOKENS") {
            cfg.loop_break_max_tokens = parse_env("SFOLTIRE_LOOP_BREAK_MAX_TOKENS", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_LOOP_MAX_REASONING_CHARS") {
            cfg.loop_max_reasoning_chars = parse_env("SFOLTIRE_LOOP_MAX_REASONING_CHARS", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_STREAM_IDLE_TIMEOUT_SECS") {
            cfg.stream_idle_timeout_secs = parse_env("SFOLTIRE_STREAM_IDLE_TIMEOUT_SECS", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_SSE_KEEPALIVE_SECS") {
            cfg.sse_keepalive_ms =
                parse_env::<u64>("SFOLTIRE_SSE_KEEPALIVE_SECS", &v)?.saturating_mul(1_000);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_SSE_KEEPALIVE_MS") {
            cfg.sse_keepalive_ms = parse_env("SFOLTIRE_SSE_KEEPALIVE_MS", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_EMBED_DEFER_SECS") {
            cfg.embed_defer_secs = parse_env("SFOLTIRE_EMBED_DEFER_SECS", &v)?;
        }
        if let Ok(v) = std::env::var("SFOLTIRE_MAX_BODY_MB") {
            cfg.max_body_mb = parse_env::<usize>("SFOLTIRE_MAX_BODY_MB", &v)?.clamp(2, 4096);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_CONTRACT_GUARD") {
            cfg.contract_guard = truthy(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_SYNTAX_ALERTS") {
            cfg.syntax_alerts = truthy(&v);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_KEEP_RECENT_VISUALS") {
            cfg.keep_recent_visuals =
                parse_env::<usize>("SFOLTIRE_KEEP_RECENT_VISUALS", &v)?.min(64);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_MAX_VIDEO_TOKENS") {
            cfg.max_video_tokens =
                parse_env::<usize>("SFOLTIRE_MAX_VIDEO_TOKENS", &v)?.clamp(300, 32_768);
        }
        if let Ok(v) = std::env::var("SFOLTIRE_MAX_IMAGE_EDGE") {
            let edge = parse_env::<u32>("SFOLTIRE_MAX_IMAGE_EDGE", &v)?;
            cfg.max_image_edge = if edge == 0 { 0 } else { edge.clamp(256, 4096) };
        }
        if let Ok(v) = std::env::var("SFOLTIRE_SEMANTIC_RECALL_MIN_SIM") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                let parsed = parse_env::<f64>("SFOLTIRE_SEMANTIC_RECALL_MIN_SIM", trimmed)?;
                if parsed.is_finite() {
                    cfg.semantic_recall_min_sim = Some(parsed.clamp(0.0, 1.0));
                }
            }
        }
        if let Ok(v) = std::env::var("SFOLTIRE_CHUNK_TARGET_CHARS") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                cfg.chunk_target_chars =
                    parse_env::<usize>("SFOLTIRE_CHUNK_TARGET_CHARS", trimmed)?.clamp(
                        crate::chunking::MIN_PROSE_CHUNK_TARGET_CHARS,
                        crate::chunking::MAX_PROSE_CHUNK_TARGET_CHARS,
                    );
            }
        }
        if let Ok(v) = std::env::var("SFOLTIRE_CSLS_LAMBDA") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                let parsed = parse_env::<f64>("SFOLTIRE_CSLS_LAMBDA", trimmed)?;
                if parsed.is_finite() {
                    cfg.csls_lambda =
                        parsed.clamp(crate::csls::MIN_CSLS_LAMBDA, crate::csls::MAX_CSLS_LAMBDA);
                }
            }
        }
        if let Ok(v) = std::env::var("SFOLTIRE_RETENTION_DAYS") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                let digits = trimmed.strip_suffix('d').unwrap_or(trimmed).trim();
                cfg.retention_days = parse_env::<u64>("SFOLTIRE_RETENTION_DAYS", digits)?;
            }
        }
        if let Ok(v) = std::env::var("SFOLTIRE_UI_LANG") {
            let l = v.trim().to_ascii_lowercase();
            if matches!(l.as_str(), "es" | "en" | "pt" | "zh" | "auto") {
                cfg.ui_lang = l;
            }
        }
        if let Ok(v) = std::env::var("SFOLTIRE_LOG") {
            // handled by main via tracing-subscriber; kept for completeness
            let _ = v;
        }
        crate::settings::clamp_hysteresis(&mut cfg);
        Ok(cfg)
    }

    /// Config with the project namespace used to salt `mem_id`s.
    pub fn refold_for_project(&self, project: &str) -> RefoldConfig {
        let mut r = self.refold.clone();
        r.salt = project.to_string();
        r
    }

    /// Resolve `auto` from the given upstream URL; explicit modes pass through.
    pub fn thinking_mode_for_url(
        mode: ThinkingToggleMode,
        upstream_url: &str,
    ) -> ThinkingToggleMode {
        match mode {
            ThinkingToggleMode::Auto => {
                let parsed = reqwest::Url::parse(upstream_url).ok();
                let port = parsed.as_ref().and_then(|url| url.port_or_known_default());
                let host = parsed
                    .as_ref()
                    .and_then(|url| url.host_str())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();
                match port {
                    Some(11434) => ThinkingToggleMode::Ollama,
                    Some(1234) => ThinkingToggleMode::OpenAiEffort,
                    _ if host.contains("openai.com") || host.contains("openrouter.ai") => {
                        ThinkingToggleMode::OpenAiEffort
                    }
                    _ if host.contains("deepseek.com") || host.contains("anthropic.com") => {
                        ThinkingToggleMode::None
                    }
                    _ => ThinkingToggleMode::Tabby,
                }
            }
            explicit => explicit,
        }
    }

    /// Resolve `auto` from the primary upstream URL; explicit modes pass through.
    pub fn thinking_mode(&self) -> ThinkingToggleMode {
        Self::thinking_mode_for_url(self.thinking_toggle_mode, &self.upstream_url)
    }

    /// Public, non-secret views of all configured named upstreams.
    pub fn upstream_public_views(&self) -> Vec<UpstreamProfilePublic> {
        self.upstreams
            .values()
            .map(UpstreamProfile::to_public)
            .collect()
    }

    pub fn chat_completions_url(&self) -> String {
        format!("{}/chat/completions", self.upstream_url)
    }

    pub fn map_chat_completions_url(&self) -> String {
        let base = self
            .map_upstream_url
            .as_deref()
            .unwrap_or(&self.upstream_url);
        format!("{}/chat/completions", base.trim_end_matches('/'))
    }

    /// True only when `SFOLTIRE_MAP_UPSTREAM` points to an endpoint distinct
    /// from the primary chat `upstream_url`.
    pub fn map_uses_dedicated_upstream(&self) -> bool {
        match self.map_upstream_url.as_deref() {
            Some(dedicated) => !dedicated
                .trim_end_matches('/')
                .eq_ignore_ascii_case(self.upstream_url.trim_end_matches('/')),
            None => false,
        }
    }

    /// Config view whose `upstream_url` matches the map endpoint so
    /// `ThinkingToggleMode::Auto` resolves against the map server's port.
    pub fn map_thinking_config(&self) -> Config {
        let mut cloned = self.clone();
        if let Some(ref dedicated) = self.map_upstream_url {
            cloned.upstream_url = dedicated.clone();
        }
        cloned
    }

    /// Base URL without the trailing `/v1`, for llama.cpp's root-level
    /// `/tokenize` and `/detokenize`.
    pub fn upstream_root(&self) -> String {
        self.upstream_url
            .strip_suffix("/v1")
            .unwrap_or(&self.upstream_url)
            .trim_end_matches('/')
            .to_string()
    }

    pub fn embeddings_url(&self) -> String {
        format!("{}/embeddings", normalize_v1_base_url(&self.embed_url))
    }

    pub fn embed_root(&self) -> String {
        let base = normalize_v1_base_url(&self.embed_url);
        base.strip_suffix("/v1")
            .unwrap_or(&base)
            .trim_end_matches('/')
            .to_string()
    }
}

/// Normalize an OpenAI-compatible base URL so both `http://host:8082` and
/// `http://host:8082/v1` (or accidental `/v1/embeddings` suffixes pasted in UI)
/// resolve cleanly to `<origin>/v1` (while preserving custom subpaths like
/// `/api/v1` or `/openai/v1`).
fn resolve_default_env_file_path() -> PathBuf {
    if let Some(explicit) = std::env::var_os("SFOLTIRE_ENV_FILE") {
        let p = PathBuf::from(explicit);
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    let cwd_env = PathBuf::from(".env");
    if cwd_env.exists() {
        return cwd_env;
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(".env");
            if sibling.exists() {
                return sibling;
            }
        }
    }
    cwd_env
}

pub fn normalize_v1_base_url(raw: &str) -> String {
    let mut s = raw.trim().trim_end_matches('/').to_string();
    for suffix in ["/chat/completions", "/embeddings", "/models"] {
        if let Some(stripped) = s.strip_suffix(suffix) {
            s = stripped.trim_end_matches('/').to_string();
        }
    }
    if let Ok(parsed) = reqwest::Url::parse(&s) {
        if parsed.path().is_empty() || parsed.path() == "/" {
            return format!("{s}/v1");
        }
    }
    s
}

/// Whether two OpenAI-compatible base URLs share the same normalized
/// `host:port`. `localhost`, `127.0.0.1` and `[::1]` are treated as the same
/// loopback host. When the embedder and the streaming LLM share one server
/// (single-server Ollama / LM Studio), mid-stream embedding calls contend
/// directly with generation and must be skipped in favour of the lexical
/// Tier-1 detector.
pub fn same_host_port(a: &str, b: &str) -> bool {
    fn normalized(url: &str) -> Option<(String, u16)> {
        let parsed = reqwest::Url::parse(url.trim()).ok()?;
        let host = parsed.host_str()?;
        let host = match host {
            "localhost" | "0.0.0.0" => "127.0.0.1",
            "::" | "[::]" | "::1" | "[::1]" => "127.0.0.1",
            other => other,
        }
        .to_ascii_lowercase();
        let port = parsed.port_or_known_default()?;
        Some((host, port))
    }
    match (normalized(a), normalized(b)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn resolve_api_token_values(primary: Option<&str>, alias: Option<&str>) -> Option<String> {
    [primary, alias]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_env<T: std::str::FromStr>(name: &str, raw: &str) -> Result<T, GatewayError>
where
    T::Err: std::fmt::Display,
{
    raw.trim()
        .parse()
        .map_err(|e| GatewayError::Config(format!("{name}={raw:?}: {e}")))
}

pub fn truthy(v: &str) -> bool {
    matches!(
        v.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Split `SFOLTIRE_INDEX_ALLOWLIST` on `,`, `;`, or Unix `:` while preserving
/// Windows drive prefixes (`C:\...` or `C:/...`).
pub fn split_allowlist_paths(raw: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        let is_sep = if b == b',' || b == b';' {
            true
        } else if b == b':' {
            let seg_len = i - start;
            let is_win_drive = seg_len == 1
                && bytes[start].is_ascii_alphabetic()
                && bytes
                    .get(i + 1)
                    .is_some_and(|&next| next == b'\\' || next == b'/');
            !is_win_drive
        } else {
            false
        };
        if is_sep {
            let piece = raw[start..i].trim();
            if !piece.is_empty() {
                out.push(PathBuf::from(piece));
            }
            start = i + 1;
        }
        i += 1;
    }
    let tail = raw[start..].trim();
    if !tail.is_empty() {
        out.push(PathBuf::from(tail));
    }
    out
}

#[derive(Debug, Deserialize)]
struct RawUpstreamJson {
    #[serde(default)]
    alias: Option<String>,
    base_url: String,
    #[serde(default)]
    api_key_env: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    max_ctx: Option<usize>,
    #[serde(default)]
    thinking_toggle_mode: Option<String>,
    #[serde(default)]
    reasoning_effort_map: Option<String>,
    #[serde(default)]
    default_model: Option<String>,
}

/// Parse named upstream profiles from `SFOLTIRE_UPSTREAMS` (JSON map or array)
/// plus auto-discovered `SFOLTIRE_UPSTREAM_<ALIAS>_URL` (+ optional `_API_KEY`,
/// `_MAX_CTX`, `_THINKING_MODE`, `_MODEL`) environment variables.
pub fn load_upstreams_from_env_pairs(
    json_raw: Option<&str>,
    vars: &[(String, String)],
) -> Result<BTreeMap<String, UpstreamProfile>, GatewayError> {
    let env_map: BTreeMap<&str, &str> =
        vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let mut profiles: BTreeMap<String, UpstreamProfile> = BTreeMap::new();

    if let Some(raw) = json_raw.map(str::trim).filter(|s| !s.is_empty()) {
        let val: Value = serde_json::from_str(raw)
            .map_err(|e| GatewayError::Config(format!("SFOLTIRE_UPSTREAMS invalid JSON: {e}")))?;
        let mut entries: Vec<(String, RawUpstreamJson)> = Vec::new();
        match val {
            Value::Object(map) => {
                for (k, v) in map {
                    let item: RawUpstreamJson = serde_json::from_value(v).map_err(|e| {
                        GatewayError::Config(format!(
                            "SFOLTIRE_UPSTREAMS[{k:?}] invalid profile: {e}"
                        ))
                    })?;
                    let alias = item.alias.clone().unwrap_or(k);
                    entries.push((alias, item));
                }
            }
            Value::Array(arr) => {
                for (idx, v) in arr.into_iter().enumerate() {
                    let item: RawUpstreamJson = serde_json::from_value(v).map_err(|e| {
                        GatewayError::Config(format!(
                            "SFOLTIRE_UPSTREAMS[{idx}] invalid profile: {e}"
                        ))
                    })?;
                    let alias = item.alias.clone().ok_or_else(|| {
                        GatewayError::Config(format!(
                            "SFOLTIRE_UPSTREAMS[{idx}] missing required field `alias`"
                        ))
                    })?;
                    entries.push((alias, item));
                }
            }
            _ => {
                return Err(GatewayError::Config(
                    "SFOLTIRE_UPSTREAMS must be a JSON object map or array".to_string(),
                ));
            }
        }
        for (raw_alias, item) in entries {
            let alias = validate_upstream_alias(&raw_alias).map_err(|e| {
                GatewayError::Config(format!("SFOLTIRE_UPSTREAMS alias {raw_alias:?}: {e}"))
            })?;
            if alias == "default" {
                return Err(GatewayError::Config(
                    "upstream alias 'default' is reserved for SFOLTIRE_UPSTREAM".to_string(),
                ));
            }
            let base_url = item.base_url.trim();
            if base_url.is_empty() {
                return Err(GatewayError::Config(format!(
                    "SFOLTIRE_UPSTREAMS[{alias:?}] base_url must not be empty"
                )));
            }
            let thinking_toggle_mode = match item.thinking_toggle_mode.as_deref() {
                Some(m) if !m.trim().is_empty() => {
                    Some(ThinkingToggleMode::parse(m).ok_or_else(|| {
                        GatewayError::Config(format!(
                            "SFOLTIRE_UPSTREAMS[{alias:?}] invalid thinking_toggle_mode {m:?}"
                        ))
                    })?)
                }
                _ => None,
            };
            let reasoning_effort_map = match item.reasoning_effort_map.as_deref() {
                Some(m) if !m.trim().is_empty() => {
                    Some(ReasoningEffortMap::parse(m).ok_or_else(|| {
                        GatewayError::Config(format!(
                            "SFOLTIRE_UPSTREAMS[{alias:?}] invalid reasoning_effort_map {m:?}"
                        ))
                    })?)
                }
                _ => None,
            };
            let api_key_env = item
                .api_key_env
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if let Some(ref env_name) = api_key_env {
                if is_forbidden_api_key_env(env_name) {
                    return Err(GatewayError::Config(format!(
                        "SFOLTIRE_UPSTREAMS[{alias:?}] api_key_env {env_name:?} is forbidden"
                    )));
                }
            }
            let mut api_key = item
                .api_key
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            if api_key.is_none() {
                if let Some(ref env_name) = api_key_env {
                    api_key = env_map
                        .get(env_name.as_str())
                        .map(|v| v.trim().to_string())
                        .filter(|s| !s.is_empty());
                }
            }
            profiles.insert(
                alias.clone(),
                UpstreamProfile {
                    alias,
                    base_url: normalize_v1_base_url(base_url),
                    api_key_env,
                    api_key,
                    max_ctx: item.max_ctx.filter(|&c| c > 0),
                    thinking_toggle_mode,
                    reasoning_effort_map,
                    default_model: item
                        .default_model
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                    suppress_default_env: false,
                },
            );
        }
    }

    // Map env_key -> existing alias (so `SFOLTIRE_UPSTREAM_MY_CLOUD_*` augments `my-cloud`).
    let mut env_key_to_alias: BTreeMap<String, String> = profiles
        .keys()
        .map(|a| (upstream_alias_env_key(a), a.clone()))
        .collect();

    // Auto-discover `SFOLTIRE_UPSTREAM_<KEY>_URL`.
    const PREFIX: &str = "SFOLTIRE_UPSTREAM_";
    const URL_SUFFIX: &str = "_URL";
    for (k, v) in vars {
        if let Some(rest) = k.strip_prefix(PREFIX) {
            if let Some(raw_key) = rest.strip_suffix(URL_SUFFIX) {
                if raw_key.is_empty() || raw_key.eq_ignore_ascii_case("DEFAULT") {
                    continue;
                }
                let trimmed_url = v.trim();
                if trimmed_url.is_empty() {
                    continue;
                }
                let env_key = raw_key.to_ascii_uppercase();
                let alias = if let Some(existing) = env_key_to_alias.get(&env_key) {
                    existing.clone()
                } else {
                    let a = validate_upstream_alias(raw_key)
                        .map_err(|e| GatewayError::Config(format!("{k} alias {raw_key:?}: {e}")))?;
                    env_key_to_alias.insert(env_key.clone(), a.clone());
                    a
                };
                let entry = profiles
                    .entry(alias.clone())
                    .or_insert_with(|| UpstreamProfile {
                        alias: alias.clone(),
                        base_url: normalize_v1_base_url(trimmed_url),
                        api_key_env: None,
                        api_key: None,
                        max_ctx: None,
                        thinking_toggle_mode: None,
                        reasoning_effort_map: None,
                        default_model: None,
                        suppress_default_env: false,
                    });
                entry.base_url = normalize_v1_base_url(trimmed_url);
            }
        }
    }

    // Apply per-alias env overrides (`_API_KEY`, `_MAX_CTX`, `_THINKING_MODE`, `_MODEL`).
    for profile in profiles.values_mut() {
        let env_key = upstream_alias_env_key(&profile.alias);
        let key_var = format!("{PREFIX}{env_key}_API_KEY");
        if let Some(val) = env_map
            .get(key_var.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            profile.api_key = Some(val.to_string());
        }
        let ctx_var = format!("{PREFIX}{env_key}_MAX_CTX");
        if let Some(val) = env_map
            .get(ctx_var.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            let parsed: usize = parse_env(&ctx_var, val)?;
            profile.max_ctx = (parsed > 0).then_some(parsed);
        }
        let mode_var = format!("{PREFIX}{env_key}_THINKING_MODE");
        if let Some(val) = env_map
            .get(mode_var.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            profile.thinking_toggle_mode =
                Some(ThinkingToggleMode::parse(val).ok_or_else(|| {
                    GatewayError::Config(format!(
                    "{mode_var}={val:?}: expected auto|tabby|llamacpp|openai_effort|ollama|none"
                ))
                })?);
        }
        let effort_var = format!("{PREFIX}{env_key}_REASONING_EFFORT_MAP");
        if let Some(val) = env_map
            .get(effort_var.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            profile.reasoning_effort_map =
                Some(ReasoningEffortMap::parse(val).ok_or_else(|| {
                    GatewayError::Config(format!(
                        "{effort_var}={val:?}: expected passthrough|medium_to_low|medium_to_high|strip"
                    ))
                })?);
        }
        let model_var = format!("{PREFIX}{env_key}_MODEL");
        if let Some(val) = env_map
            .get(model_var.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            profile.default_model = Some(val.to_string());
        }
    }

    Ok(profiles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_api_token_prefers_primary_and_falls_back_to_api_key_alias() {
        assert_eq!(
            resolve_api_token_values(Some("  tok-1  "), Some("key-2")),
            Some("tok-1".to_string())
        );
        assert_eq!(
            resolve_api_token_values(Some("   "), Some("  key-2  ")),
            Some("key-2".to_string())
        );
        assert_eq!(resolve_api_token_values(None, Some("   ")), None);
    }

    #[test]
    fn same_host_port_treats_loopback_aliases_as_identical() {
        assert!(same_host_port(
            "http://localhost:11434/v1",
            "http://127.0.0.1:11434/v1"
        ));
        assert!(same_host_port(
            "http://[::1]:11434/v1",
            "http://localhost:11434/v1"
        ));
        assert!(same_host_port(
            "http://LOCALHOST:1234/v1",
            "http://127.0.0.1:1234"
        ));
        assert!(!same_host_port(
            "http://localhost:11434/v1",
            "http://localhost:11435/v1"
        ));
        assert!(!same_host_port(
            "http://example.com:11434/v1",
            "http://127.0.0.1:11434/v1"
        ));
        assert!(same_host_port(
            "http://0.0.0.0:11434/v1",
            "http://localhost:11434/v1"
        ));
        assert!(same_host_port(
            "http://[::]:11434/v1",
            "http://127.0.0.1:11434/v1"
        ));
        assert!(!same_host_port("not a url", "http://127.0.0.1:11434/v1"));
    }

    #[test]
    fn upstream_alias_validation_normalizes_and_rejects_traversal() {
        assert_eq!(
            validate_upstream_alias("DeepSeek-V3").unwrap(),
            "deepseek-v3"
        );
        assert_eq!(validate_upstream_alias("my.cloud_1").unwrap(), "my.cloud_1");
        assert!(validate_upstream_alias("").is_err());
        assert!(validate_upstream_alias(".").is_err());
        assert!(validate_upstream_alias("..").is_err());
        assert!(validate_upstream_alias("a..b").is_err());
        assert!(validate_upstream_alias("foo/bar").is_err());
        assert!(validate_upstream_alias("foo%2fbar").is_err());
        assert!(validate_upstream_alias(&"a".repeat(65)).is_err());
        assert_eq!(upstream_alias_env_key("my-cloud.v1"), "MY_CLOUD_V1");
    }

    #[test]
    fn load_upstreams_supports_json_map_array_and_env_autodiscovery_and_redacts_debug() {
        let json_map = r#"{
            "ollama": {"base_url": "http://127.0.0.1:11434", "max_ctx": 32768},
            "my-cloud": {"base_url": "https://api.deepseek.com/v1", "api_key_env": "CUSTOM_DS_KEY"}
        }"#;
        let vars = vec![
            (
                "CUSTOM_DS_KEY".to_string(),
                "sk-custom-secret-1".to_string(),
            ),
            (
                "SFOLTIRE_UPSTREAM_OPENROUTER_URL".to_string(),
                "https://openrouter.ai/api/v1".to_string(),
            ),
            (
                "SFOLTIRE_UPSTREAM_OPENROUTER_API_KEY".to_string(),
                "sk-or-secret-2".to_string(),
            ),
            (
                "SFOLTIRE_UPSTREAM_OPENROUTER_MAX_CTX".to_string(),
                "128000".to_string(),
            ),
            (
                "SFOLTIRE_UPSTREAM_OPENROUTER_THINKING_MODE".to_string(),
                "openai_effort".to_string(),
            ),
            (
                "SFOLTIRE_UPSTREAM_OPENROUTER_MODEL".to_string(),
                "anthropic/claude-sonnet-4".to_string(),
            ),
            (
                "SFOLTIRE_UPSTREAM_MY_CLOUD_MAX_CTX".to_string(),
                "65536".to_string(),
            ),
        ];
        let map = load_upstreams_from_env_pairs(Some(json_map), &vars).unwrap();
        assert_eq!(map.len(), 3);
        assert_eq!(map["ollama"].base_url, "http://127.0.0.1:11434/v1");
        assert_eq!(map["ollama"].max_ctx, Some(32768));
        assert_eq!(map["my-cloud"].max_ctx, Some(65536));
        assert_eq!(
            map["my-cloud"].resolve_api_key().as_deref(),
            Some("sk-custom-secret-1")
        );
        assert_eq!(map["openrouter"].base_url, "https://openrouter.ai/api/v1");
        assert_eq!(
            map["openrouter"].resolve_api_key().as_deref(),
            Some("sk-or-secret-2")
        );
        assert_eq!(
            map["openrouter"].thinking_toggle_mode,
            Some(ThinkingToggleMode::OpenAiEffort)
        );
        assert_eq!(
            map["openrouter"].default_model.as_deref(),
            Some("anthropic/claude-sonnet-4")
        );

        // Debug and public view must never leak the raw secret.
        let dbg = format!("{:?}", map["openrouter"]);
        assert!(!dbg.contains("sk-or-secret-2"));
        assert!(dbg.contains("[REDACTED]"));
        let pub_json = serde_json::to_string(&map["openrouter"].to_public()).unwrap();
        assert!(!pub_json.contains("sk-or-secret-2"));
        assert!(pub_json.contains(r#""has_api_key":true"#));

        // Array format + reserved "default" rejection.
        let arr_json = r#"[{"alias":"vllm","base_url":"http://127.0.0.1:8000"}]"#;
        let arr_map = load_upstreams_from_env_pairs(Some(arr_json), &[]).unwrap();
        assert_eq!(arr_map["vllm"].base_url, "http://127.0.0.1:8000/v1");

        let bad_default = r#"{"default":{"base_url":"http://127.0.0.1:9999"}}"#;
        assert!(load_upstreams_from_env_pairs(Some(bad_default), &[]).is_err());
    }

    #[test]
    fn reasoning_effort_map_parses_global_json_and_per_upstream_env() {
        assert_eq!(
            ReasoningEffortMap::default(),
            ReasoningEffortMap::Passthrough
        );
        assert_eq!(
            ReasoningEffortMap::parse("passthrough"),
            Some(ReasoningEffortMap::Passthrough)
        );
        assert_eq!(
            ReasoningEffortMap::parse("default"),
            Some(ReasoningEffortMap::Passthrough)
        );
        assert_eq!(
            ReasoningEffortMap::parse("keep"),
            Some(ReasoningEffortMap::Passthrough)
        );
        assert_eq!(
            ReasoningEffortMap::parse("medium_to_low"),
            Some(ReasoningEffortMap::MediumToLow)
        );
        assert_eq!(
            ReasoningEffortMap::parse("low"),
            Some(ReasoningEffortMap::MediumToLow)
        );
        assert_eq!(
            ReasoningEffortMap::parse("medium_to_high"),
            Some(ReasoningEffortMap::MediumToHigh)
        );
        assert_eq!(
            ReasoningEffortMap::parse("high"),
            Some(ReasoningEffortMap::MediumToHigh)
        );
        assert_eq!(
            ReasoningEffortMap::parse("strip"),
            Some(ReasoningEffortMap::Strip)
        );
        assert_eq!(
            ReasoningEffortMap::parse("remove"),
            Some(ReasoningEffortMap::Strip)
        );
        assert_eq!(ReasoningEffortMap::parse("invalid"), None);

        let json_map = r#"{
            "local-a": {"base_url": "http://127.0.0.1:8080", "reasoning_effort_map": "medium_to_low"},
            "local-b": {"base_url": "http://127.0.0.1:8081"}
        }"#;
        let vars = vec![
            (
                "SFOLTIRE_UPSTREAM_LOCAL_B_REASONING_EFFORT_MAP".to_string(),
                "medium_to_high".to_string(),
            ),
            (
                "SFOLTIRE_UPSTREAM_STRICT_URL".to_string(),
                "http://127.0.0.1:8085".to_string(),
            ),
            (
                "SFOLTIRE_UPSTREAM_STRICT_REASONING_EFFORT_MAP".to_string(),
                "strip".to_string(),
            ),
        ];
        let map = load_upstreams_from_env_pairs(Some(json_map), &vars).unwrap();
        assert_eq!(
            map["local-a"].reasoning_effort_map,
            Some(ReasoningEffortMap::MediumToLow)
        );
        assert_eq!(
            map["local-b"].reasoning_effort_map,
            Some(ReasoningEffortMap::MediumToHigh)
        );
        assert_eq!(
            map["strict"].reasoning_effort_map,
            Some(ReasoningEffortMap::Strip)
        );
        assert_eq!(
            map["local-a"].to_public().reasoning_effort_map.as_deref(),
            Some("medium_to_low")
        );

        let bad_vars = vec![
            (
                "SFOLTIRE_UPSTREAM_BAD_URL".to_string(),
                "http://127.0.0.1:8086".to_string(),
            ),
            (
                "SFOLTIRE_UPSTREAM_BAD_REASONING_EFFORT_MAP".to_string(),
                "turbo".to_string(),
            ),
        ];
        assert!(load_upstreams_from_env_pairs(None, &bad_vars).is_err());
    }
}
