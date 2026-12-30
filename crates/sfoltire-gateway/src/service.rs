//! High-level operations shared by the HTTP proxy and the MCP server.
//!
//! Nothing in this module touches axum or rmcp: both front-ends are thin adapters
//! over `Gateway`, which keeps behaviour identical whether a call arrives as
//! `POST /v1/search` or as the `search_hybrid` MCP tool.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sfoltire_core::adapters::{ReasoningAdapter, ReasoningStyle};
use sfoltire_core::refold::{
    plan_refold_session, FoldReason, QueryLinks, RefoldConfig, RefoldInput, RefoldSessionOptions,
};
use sfoltire_core::{BlockKind, FoldedBlock};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::config::{Config, ResolvedUpstream, ThinkingToggleMode};
use crate::db::models::*;
use crate::db::{search, store, truth};
use crate::embed::{spawn_embed_worker, EmbedClient, EmbedJob};
use crate::error::GatewayError;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchRequest {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub top_k: Option<usize>,
    #[serde(default)]
    pub source_kinds: Option<Vec<String>>,
    #[serde(default)]
    pub path_prefix: Option<String>,
    #[serde(default = "default_true")]
    pub include_ppr: bool,
    /// Strictly omit ephemeral session scratchpad folds (`think`, pathless tool output).
    #[serde(default = "default_exclude_session_folds")]
    pub exclude_session_folds: bool,
    /// Optional agentic expansion terms (max 8 non-empty terms), run as a
    /// separate disjunctive FTS leg (`0.80x`).
    #[serde(default)]
    pub expand_terms: Option<Vec<String>>,
    /// Optional validated regex pattern (`<= 256` chars, anti-ReDoS, `\b -> \y`).
    #[serde(default)]
    pub regex: Option<String>,
    /// Optional lower-bound ISO-8601 date (`YYYY-MM-DD`) or RFC3339 timestamp.
    #[serde(default)]
    pub since: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_exclude_session_folds() -> bool {
    crate::db::search::DEFAULT_EXCLUDE_SESSION_FOLDS
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FoldedRecord {
    pub mem_id: String,
    pub kind: String,
    pub path: String,
    pub symbol: String,
    pub line_start: i32,
    pub line_end: i32,
    pub reason: String,
    pub original_chars: usize,
    /// Characters removed from the request by the stub (original length minus
    /// replacement length). Persisted so session aggregates do not have to
    /// reconstruct the stub.
    #[serde(default)]
    pub saved_chars: usize,
}

/// One filesystem root followed by the running process, paired with the project
/// namespace it writes to. Reported in `GET /health` so the UI can show (and
/// re-index) every root without guessing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchRoot {
    pub project: String,
    pub root: String,
}

/// Where a folded input lives in the request body: a piece of `content`, a
/// top-level string field (`reasoning_content` / `reasoning`), or a large
/// string value inside `assistant.tool_calls[call_idx].function.arguments[key]`
/// (such as `write` / `edit` / `bash` heredoc payloads, preserving valid JSON
/// `dict` structure for strict Jinja chat templates).
#[derive(Debug, Clone)]
enum Slot {
    Content(usize, usize),
    ToolArg {
        msg_idx: usize,
        call_idx: usize,
        key: String,
        was_json_string: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertDocumentInput {
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpsertProjectInput {
    pub project: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub source_kind: Option<String>,
    #[serde(default)]
    pub root_path: Option<String>,
    #[serde(default)]
    pub index_root: bool,
    #[serde(default)]
    pub include_research_docs: bool,
    #[serde(default)]
    pub documents: Vec<UpsertDocumentInput>,
    #[serde(default = "default_true")]
    pub embed: bool,
    #[serde(default)]
    pub async_embed: Option<bool>,
    /// When `true`, also switches the cross-process default active KB in
    /// `gateway_settings` so `/v1/chat/completions` and MCP tools default to it.
    #[serde(default)]
    pub activate: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpsertProjectOutcome {
    pub project: ProjectRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub indexed: Option<crate::indexer::IndexReport>,
    pub ingested_blocks: usize,
    pub doc_edges: usize,
    pub embedded: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub async_job_id: Option<u64>,
    pub activated: bool,
}

fn tool_arg_kind(name: &str) -> BlockKind {
    let n = name.to_ascii_lowercase();
    if ["write", "edit", "create", "patch", "replace", "save"]
        .iter()
        .any(|k| n.contains(k))
    {
        BlockKind::Read
    } else {
        tool_kind(name)
    }
}

/// Map a tool name to the kind of block it produces. Only a heuristic, but the
/// alternative is treating a 2k-line `bash` dump and a 40-line file read as the
/// same kind, which makes `keep_recent` evict by arrival order instead of by
/// what the model actually needs in context.
fn tool_kind(name: &str) -> BlockKind {
    let n = name.to_ascii_lowercase();
    if ["bash", "shell", "exec", "command", "terminal"]
        .iter()
        .any(|k| n.contains(k))
    {
        BlockKind::Bash
    } else if ["read", "view", "cat", "open"]
        .iter()
        .any(|k| n.contains(k))
    {
        BlockKind::Read
    } else {
        BlockKind::Tool
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PruneOutcome {
    pub folded: Vec<FoldedRecord>,
    pub saved_chars: usize,
    pub kept_large_blocks: usize,
    #[serde(default)]
    pub effective_l_work: usize,
}

#[derive(Debug, Clone, Default)]
pub struct UsageReport {
    pub prompt_tokens: Option<i32>,
    pub cached_tokens: Option<i32>,
    pub completion_tokens: Option<i32>,
    pub ttft_ms: Option<i32>,
    pub tok_s: Option<f32>,
    /// `prompt_tokens` was derived from a character estimate because the
    /// upstream omitted streaming usage. Persisted on the message row, but it
    /// must not overwrite `sessions.last_prompt_tokens`.
    pub estimated: bool,
}

#[derive(Clone, Default)]
pub(crate) struct CatalogCacheEntry {
    pub updated_at: Option<Instant>,
    pub catalog: Option<HashMap<String, usize>>,
    pub last_probe_ok: bool,
}

type UpstreamModelCache = Arc<std::sync::Mutex<HashMap<String, (Instant, Option<String>)>>>;
type UpstreamCtxCache = Arc<std::sync::Mutex<HashMap<String, (Instant, Option<usize>)>>>;
type UpstreamModelCatalogCache = Arc<std::sync::Mutex<HashMap<String, CatalogCacheEntry>>>;
type UpstreamCatalogInflight = Arc<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>;
type EmbedPingCache = Arc<std::sync::Mutex<Option<(Instant, bool)>>>;
type EmbedTelemetryCache =
    Arc<std::sync::Mutex<Option<(Instant, crate::embed::EmbedderTelemetry)>>>;
type SharedProjectCache = Arc<std::sync::Mutex<Option<(Instant, Option<String>)>>>;
type ProjectRootsCache = Arc<std::sync::Mutex<Option<(Instant, Vec<(String, String)>)>>>;
/// Bounded in-memory LRU cache (`<= 256` entries) for OpenAI Responses API
/// `previous_response_id` chaining, scoped by `(project, upstream_alias, response_id)`.
pub(crate) type ResponsesLruCache = Arc<
    std::sync::Mutex<
        std::collections::VecDeque<((String, String, String), Vec<serde_json::Value>)>,
    >,
>;

const UPSTREAM_CTX_TTL: Duration = Duration::from_secs(60);
/// A probe that found no upstream context window (`None`) is cached only briefly:
/// after an Ollama cold start the model loads within seconds, and a 60s negative
/// cache would pin the fallback window for the whole first minute.
const UPSTREAM_CTX_NEGATIVE_TTL: Duration = Duration::from_secs(3);
/// The OpenAI-compatible `/models` catalog is stable for minutes: a populated
/// entry is cached for 5 minutes; a miss is re-probed after 3s so an upstream
/// that comes back recovers quickly (same pattern as the ctx negative TTL).
const UPSTREAM_CATALOG_TTL: Duration = Duration::from_secs(300);
const UPSTREAM_CATALOG_NEGATIVE_TTL: Duration = Duration::from_secs(3);
const UPSTREAM_CATALOG_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
const EMBED_TELEMETRY_TTL: Duration = Duration::from_millis(2000);
const SHARED_PROJECT_TTL: Duration = Duration::from_millis(1500);
const PROJECT_ROOTS_TTL: Duration = Duration::from_millis(2000);

#[derive(Clone)]
pub struct Gateway {
    pub pool: PgPool,
    pub http: reqwest::Client,
    /// Hot-swappable runtime configuration (Settings UI / `POST /v1/settings`).
    pub(crate) runtime: Arc<std::sync::RwLock<Arc<Config>>>,
    /// Hot-swappable embedder client (rebuilt when URL/model/dim change).
    embed_slot: Arc<std::sync::RwLock<Option<EmbedClient>>>,
    pub adapter: Arc<dyn ReasoningAdapter>,
    pub(crate) embed_tx: Option<mpsc::Sender<EmbedJob>>,
    /// Roots followed by `serve --watch`, registered at startup.
    pub watch_roots: Arc<std::sync::RwLock<Vec<WatchRoot>>>,
    /// Short-lived cache for the upstream model name.
    pub(crate) upstream_model_cache: UpstreamModelCache,
    /// Short-lived cache for the upstream context ceiling (`max_seq_len` / `n_ctx`).
    pub(crate) upstream_ctx_cache: UpstreamCtxCache,
    /// OpenAI-compatible `/models` catalog per upstream (`alias|base_url`),
    /// backing per-model context resolution (S1/S2).
    pub(crate) upstream_model_catalog_cache: UpstreamModelCatalogCache,
    /// Per-key single-flight lock preventing concurrent `/models` stampedes and
    /// stale-`None` TOCTOU overwrites when an upstream is slow or unreachable.
    pub(crate) upstream_model_catalog_inflight: UpstreamCatalogInflight,
    /// Same idea for the embedder reachability probe.
    pub(crate) embed_ping_cache: EmbedPingCache,
    pub(crate) embed_telemetry_cache: EmbedTelemetryCache,
    /// Cross-process active project cache (`gateway_settings` sync between `serve` & `mcp`).
    pub(crate) shared_project_cache: SharedProjectCache,
    /// Longest-prefix KB `root_path` cache for automatic workspace routing.
    pub(crate) project_roots_cache: ProjectRootsCache,
    /// Live in-process activity (proxy streams, index/ingest/re-embed jobs).
    pub activity: crate::activity::ActivityRegistry,
    /// Bounded LRU cache for `/v1/responses` `previous_response_id` continuation.
    pub(crate) responses_cache: ResponsesLruCache,
    /// Serializes `.env` + runtime upstream mutations (`POST`/`DELETE /v1/upstreams`).
    pub(crate) upstream_env_lock: Arc<tokio::sync::Mutex<()>>,
    /// In-UI local 1024d embedder installer & supervisor (`/v1/embedder/*`).
    pub embedder_manager: Arc<crate::embedder_manager::EmbedderManager>,
}

/// llama-server exposes `/props` with `build_info` and a `.gguf` model path;
/// TabbyAPI's `/props` has neither. Resolve `Auto` only when the upstream is
/// actually llama.cpp, so a TabbyAPI on the same `:8080` keeps its spelling.
async fn detect_upstream_flavor(
    http: &reqwest::Client,
    cfg: &Config,
) -> Option<ThinkingToggleMode> {
    let url = format!("{}/props", cfg.upstream_root());
    let response = http
        .get(url)
        .timeout(Duration::from_millis(1500))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let props: Value = response.json().await.ok()?;
    let gguf = props
        .get("model_path")
        .and_then(|p| p.as_str())
        .is_some_and(|path| path.ends_with(".gguf"));
    (props.get("build_info").is_some() || gguf).then_some(ThinkingToggleMode::LlamaCpp)
}

impl Gateway {
    fn assemble(
        cfg: Config,
        pool: PgPool,
        http: reqwest::Client,
        embed: Option<EmbedClient>,
        spawn_worker: bool,
    ) -> Self {
        let adapter = sfoltire_core::adapters::resolve_adapter(&cfg.reasoning_adapter);
        let embed_slot = Arc::new(std::sync::RwLock::new(embed));
        let activity = crate::activity::ActivityRegistry::new();
        let runtime = Arc::new(std::sync::RwLock::new(Arc::new(cfg)));
        let embed_tx = spawn_worker.then(|| {
            spawn_embed_worker(
                pool.clone(),
                embed_slot.clone(),
                2048,
                activity.clone(),
                runtime.clone(),
            )
        });
        Self {
            pool,
            http,
            runtime,
            embed_slot,
            adapter: Arc::from(adapter),
            embed_tx,
            watch_roots: Arc::new(std::sync::RwLock::new(Vec::new())),
            upstream_model_cache: Arc::new(std::sync::Mutex::new(HashMap::new())),
            upstream_ctx_cache: Arc::new(std::sync::Mutex::new(HashMap::new())),
            upstream_model_catalog_cache: Arc::new(std::sync::Mutex::new(HashMap::new())),
            upstream_model_catalog_inflight: Arc::new(std::sync::Mutex::new(HashMap::new())),
            embed_ping_cache: Arc::new(std::sync::Mutex::new(None)),
            embed_telemetry_cache: Arc::new(std::sync::Mutex::new(None)),
            shared_project_cache: Arc::new(std::sync::Mutex::new(None)),
            project_roots_cache: Arc::new(std::sync::Mutex::new(None)),
            activity,
            responses_cache: Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new())),
            upstream_env_lock: Arc::new(tokio::sync::Mutex::new(())),
            embedder_manager: Arc::new(crate::embedder_manager::EmbedderManager::default()),
        }
    }

    pub async fn connect(cfg: Config) -> Result<Self, GatewayError> {
        let mut cfg = cfg;
        let pool = store::connect(&cfg.database_url, cfg.max_conns).await?;
        // Persisted Settings-UI overrides win over env defaults.
        if let Ok(saved) = store::load_gateway_settings(&pool).await {
            crate::settings::apply_overrides(&mut cfg, &saved);
        }
        let embed = if cfg.embed_enabled {
            Some(EmbedClient::from_config(&cfg)?)
        } else {
            None
        };
        let http = reqwest::Client::builder()
            .timeout(cfg.request_timeout)
            .build()?;
        if cfg.thinking_toggle_mode == ThinkingToggleMode::Auto {
            if let Some(mode) = detect_upstream_flavor(&http, &cfg).await {
                cfg.thinking_toggle_mode = mode;
            }
        }
        Ok(Self::assemble(cfg, pool, http, embed, true))
    }

    /// Lightweight constructor for `sfoltire mcp` stdio workers: opens a small
    /// Postgres pool (`mcp_max_conns`, default 2) without spawning an idle
    /// background embedding worker or blocking startup on upstream `/props`.
    pub async fn connect_mcp(cfg: Config) -> Result<Self, GatewayError> {
        let mut cfg = cfg;
        let pool = store::connect(&cfg.database_url, cfg.mcp_max_conns.max(1)).await?;
        if let Ok(saved) = store::load_gateway_settings(&pool).await {
            crate::settings::apply_overrides(&mut cfg, &saved);
        }
        let embed = if cfg.embed_enabled {
            Some(EmbedClient::from_config(&cfg)?)
        } else {
            None
        };
        let http = reqwest::Client::builder()
            .timeout(cfg.request_timeout)
            .build()?;
        Ok(Self::assemble(cfg, pool, http, embed, false))
    }

    pub fn for_tests(cfg: Config, pool: PgPool) -> Self {
        // The embedder is a plain HTTP client, so building it here is enough to
        // exercise the streaming loop breaker against a wiremock server; no
        // worker is spawned and nothing is sent unless a test enables it.
        let embed = cfg
            .embed_enabled
            .then(|| crate::embed::EmbedClient::from_config(&cfg).ok())
            .flatten();
        Self::assemble(cfg, pool, reqwest::Client::new(), embed, false)
    }

    /// Current runtime configuration snapshot (cheap `Arc` clone).
    pub fn config(&self) -> Arc<Config> {
        self.runtime
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Current embedder client, if enabled.
    pub fn embed_client(&self) -> Option<EmbedClient> {
        self.embed_slot
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Atomically swap the runtime configuration (hot reload from Settings),
    /// rebuilding the embedder client and invalidating upstream caches.
    pub fn apply_config(&self, new_cfg: Config) -> Result<(), GatewayError> {
        let embed = if new_cfg.embed_enabled {
            Some(EmbedClient::from_config(&new_cfg)?)
        } else {
            None
        };
        *self.embed_slot.write().unwrap_or_else(|p| p.into_inner()) = embed;
        *self.runtime.write().unwrap_or_else(|p| p.into_inner()) = Arc::new(new_cfg);
        if let Ok(mut g) = self.upstream_model_cache.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.upstream_ctx_cache.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.upstream_model_catalog_cache.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.upstream_model_catalog_inflight.lock() {
            g.clear();
        }
        if let Ok(mut g) = self.embed_ping_cache.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.embed_telemetry_cache.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.shared_project_cache.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.project_roots_cache.lock() {
            *g = None;
        }
        Ok(())
    }

    pub fn invalidate_project_caches(&self) {
        if let Ok(mut g) = self.shared_project_cache.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.project_roots_cache.lock() {
            *g = None;
        }
    }

    /// Cross-process default Knowledge Base: reads `gateway_settings["runtime"]["project"]`
    /// (cached for 1.5 s) so `sfoltire mcp` (`upsert_project(..., activate=true)`)
    /// and the `:8083` Web UI / HTTP proxy stay synchronized automatically.
    pub async fn active_default_project(&self) -> String {
        if let Ok(guard) = self.shared_project_cache.lock() {
            if let Some((at, ref cached)) = *guard {
                if at.elapsed() < SHARED_PROJECT_TTL {
                    if let Some(p) = cached {
                        return p.clone();
                    }
                    return self.config().project.clone();
                }
            }
        }
        let db_proj = store::load_gateway_settings(&self.pool)
            .await
            .ok()
            .and_then(|m| {
                m.get("runtime")
                    .and_then(|v| v.get("project"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            });
        if let Some(ref p) = db_proj {
            if self.config().project != *p {
                let mut next = (*self.config()).clone();
                next.project = p.clone();
                *self.runtime.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(next);
            }
        }
        if let Ok(mut guard) = self.shared_project_cache.lock() {
            *guard = Some((Instant::now(), db_proj.clone()));
        }
        db_proj.unwrap_or_else(|| self.config().project.clone())
    }

    /// Resolve the Knowledge Base for an incoming `/v1/chat/completions` turn:
    ///   1. Explicit `x-sfoltire-project` header,
    ///   2. Longest-prefix KB `root_path` matching recent file paths in `messages`
    ///      (so a sub-project like `.../sfoltire/assets/demo1` isolates itself
    ///      automatically from an enclosing parent repo `.../sfoltire`),
    ///   3. Cross-process `active_default_project()`.
    pub async fn resolve_request_project(
        &self,
        explicit: Option<&str>,
        messages: Option<&[Value]>,
    ) -> (String, bool) {
        if let Some(exp) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
            return (exp.to_string(), true);
        }
        let fallback = self.active_default_project().await;
        if let Some(msgs) = messages {
            let roots = self.cached_project_roots().await;
            if !roots.is_empty() {
                if let Some(matched) = match_workspace_project(msgs, &roots, &fallback) {
                    return (matched, true);
                }
            }
        }
        (fallback, false)
    }

    async fn cached_project_roots(&self) -> Vec<(String, String)> {
        if let Ok(guard) = self.project_roots_cache.lock() {
            if let Some((at, ref cached)) = *guard {
                if at.elapsed() < PROJECT_ROOTS_TTL {
                    return cached.clone();
                }
            }
        }
        let roots = store::project_roots(&self.pool).await.unwrap_or_default();
        if let Ok(mut guard) = self.project_roots_cache.lock() {
            *guard = Some((Instant::now(), roots.clone()));
        }
        roots
    }

    /// Shared KB creation / folder indexing / raw-document ingestion pipeline
    /// invoked by both `POST /v1/projects` and the `upsert_project` MCP tool.
    pub async fn upsert_project_kb<F>(
        &self,
        body: UpsertProjectInput,
        check_root_allowed: F,
    ) -> Result<UpsertProjectOutcome, GatewayError>
    where
        F: FnOnce(&str) -> Result<(), GatewayError>,
    {
        let project = body.project.trim().to_string();
        if project.is_empty() || project.len() > 128 {
            return Err(GatewayError::bad_request(
                "project slug must be between 1 and 128 characters",
            ));
        }
        let title = body
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&project)
            .to_string();
        let description = body.description.unwrap_or_default().trim().to_string();
        let source_kind = body
            .source_kind
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("mixed")
            .to_string();
        let root_path = body.root_path.unwrap_or_default().trim().to_string();

        if body.index_root && !root_path.is_empty() {
            check_root_allowed(&root_path)?;
        }

        let saved = store::upsert_project(
            &self.pool,
            &project,
            &title,
            &description,
            &source_kind,
            &root_path,
        )
        .await?;
        self.invalidate_project_caches();

        let indexed = if body.index_root && !root_path.is_empty() {
            let mut req = crate::indexer::IndexRequest::new(&root_path, &project);
            req.embed = body.embed;
            req.include_docs = source_kind != "code";
            req.include_research_docs = body.include_research_docs;
            Some(crate::indexer::index_project(self, &req).await?)
        } else {
            None
        };

        let mut ingested_blocks = 0usize;
        let mut doc_edges = 0usize;
        let mut embedded_docs = 0usize;
        let mut async_job_id: Option<u64> = None;

        if !body.documents.is_empty() {
            let mut doc_blocks: Vec<NewMemoryBlock> = Vec::new();
            for doc in &body.documents {
                let content = doc.content.trim();
                if content.is_empty() {
                    continue;
                }
                let doc_title = doc.title.trim();
                let path = doc
                    .path
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(if doc_title.is_empty() {
                        "notes/doc.md"
                    } else {
                        doc_title
                    })
                    .to_string();
                let chunks = crate::indexer::split_chunks(content, 1_600, 260);
                let total_chunks = chunks.len();
                for (idx, range) in chunks.iter().enumerate() {
                    let chunk_text = &content[range.clone()];
                    let bytes = content.as_bytes();
                    let line_start = 1 + bytes[..range.start.min(bytes.len())]
                        .iter()
                        .filter(|&&b| b == b'\n')
                        .count();
                    let line_end = 1 + bytes[..range.end.saturating_sub(1).min(bytes.len())]
                        .iter()
                        .filter(|&&b| b == b'\n')
                        .count();
                    let symbol = if doc_title.is_empty() {
                        if total_chunks > 1 {
                            format!("doc#{}", idx + 1)
                        } else {
                            String::new()
                        }
                    } else if total_chunks > 1 {
                        format!("{doc_title}#{}", idx + 1)
                    } else {
                        doc_title.to_string()
                    };
                    let first_line = chunk_text
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .unwrap_or("")
                        .trim();
                    let summary_head = sfoltire_core::truncate_chars(first_line, 120);
                    let summary = if total_chunks > 1 {
                        format!(
                            "{} [chunk {}/{}] ({} chars): {}",
                            path,
                            idx + 1,
                            total_chunks,
                            chunk_text.len(),
                            summary_head
                        )
                    } else {
                        format!("{} ({} chars): {}", path, chunk_text.len(), summary_head)
                    };
                    let mem_id =
                        sfoltire_core::FoldedBlock::mem_id_for_salted(chunk_text, &project);
                    let sha = hex::decode(sfoltire_core::FoldedBlock::content_hash(chunk_text))
                        .unwrap_or_default();
                    doc_blocks.push(NewMemoryBlock {
                        mem_id,
                        project: project.clone(),
                        source_kind: BlockKind::Prose.as_str().to_string(),
                        path: path.clone(),
                        symbol,
                        line_start: line_start as i32,
                        line_end: line_end.max(line_start) as i32,
                        raw_content: chunk_text.to_string(),
                        folded_summary: summary,
                        content_sha256: sha,
                        embedding: None,
                        priority: 0.9,
                        session_id: None,
                    });
                }
            }
            if !doc_blocks.is_empty() {
                ingested_blocks = doc_blocks.len();
                store::upsert_memory_blocks(&self.pool, &doc_blocks).await?;
                doc_edges = crate::indexer::rebuild_document_edges(&self.pool, &project)
                    .await
                    .unwrap_or(0);
                let run_async = body
                    .async_embed
                    .unwrap_or(doc_blocks.len() > 64 && self.embed_tx.is_some());
                if body.embed {
                    if run_async {
                        async_job_id = Some(crate::indexer::spawn_reembed_job(
                            self.clone(),
                            Some(project.clone()),
                            false,
                        ));
                    } else {
                        let jid = self.activity.start_job(
                            &project,
                            "ingest_docs",
                            "embedding",
                            doc_blocks.len(),
                        );
                        embedded_docs =
                            crate::indexer::embed_sync_with_job(self, &doc_blocks, Some(jid)).await;
                        self.activity.finish_job(
                            jid,
                            true,
                            embedded_docs,
                            Some(format!(
                                "{ingested_blocks} blocks, {doc_edges} edges, {embedded_docs} embedded"
                            )),
                        );
                    }
                }
            }
        }

        let mut activated = false;
        if body.activate {
            let patch = crate::settings::SettingsPatch {
                project: Some(project.clone()),
                ..Default::default()
            };
            let _ = crate::settings::persist_and_apply(self, patch).await?;
            self.invalidate_project_caches();
            activated = true;
        }

        Ok(UpsertProjectOutcome {
            project: saved,
            indexed,
            ingested_blocks,
            doc_edges,
            embedded: embedded_docs,
            async_job_id,
            activated,
        })
    }

    /// Enforce `SFOLTIRE_INDEX_ALLOWLIST` / `serve --watch` boundaries for any
    /// filesystem indexing root (used by `POST /v1/index`, `POST /v1/projects`,
    /// and the `upsert_project` MCP tool).
    pub fn ensure_index_root_allowed(&self, root: &str) -> Result<(), GatewayError> {
        let cfg = self.config();
        let allowed: Vec<std::path::PathBuf> = if cfg.index_allowlist.is_empty() {
            self.watch_roots()
                .iter()
                .map(|w| std::path::PathBuf::from(&w.root))
                .collect()
        } else {
            cfg.index_allowlist.clone()
        };
        if allowed.is_empty() {
            return Ok(());
        }
        let candidate = std::fs::canonicalize(root).map_err(|error| {
            GatewayError::bad_request(format!("index root {root:?} is not accessible: {error}"))
        })?;
        for permit in allowed {
            if let Ok(permit) = std::fs::canonicalize(&permit) {
                if candidate.starts_with(&permit) {
                    return Ok(());
                }
            }
        }
        Err(GatewayError::bad_request(format!(
            "index root {root:?} is outside SFOLTIRE_INDEX_ALLOWLIST / watched roots"
        )))
    }

    /// Live or 2s-cached embedder `/health` telemetry (CPU RSS, threads, ONNX
    /// runtime, cache stats, and gateway counters).
    /// Reconcile the live embedder's vector-space signature against Postgres so
    /// switching embedding model families automatically invalidates incompatible
    /// vectors and queues a clean background re-embed.
    pub async fn reconcile_embed_space(&self) -> Result<u64, GatewayError> {
        if self.embed_client().is_none() {
            return Ok(0);
        }
        let tel = self.embed_telemetry(true).await;
        if !tel.ok {
            return Ok(0);
        }
        let sig = tel
            .space_signature
            .clone()
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
            .unwrap_or_default();
        let invalidated = if sig.is_empty() {
            0
        } else {
            store::sync_embed_space_signature(&self.pool, &sig).await?
        };
        if !self.activity.has_active_job_kind("reembed_1024d") {
            if invalidated > 0 {
                let _ = crate::indexer::spawn_reembed_job(self.clone(), None, true);
            } else if store::has_blocks_needing_chunk_backfill(&self.pool)
                .await
                .unwrap_or(false)
            {
                let _ = crate::indexer::spawn_reembed_job(self.clone(), None, false);
            }
        }
        if sig.is_empty() {
            return Ok(0);
        }
        // Ensure CSLS query bank is cached (1x per vector space, query register)
        // and backfill any NULL `hub_baseline` rows purely on CPU without
        // re-embedding stored chunks.
        if let Some(client) = self.embed_client() {
            let pool = self.pool.clone();
            tokio::spawn(async move {
                match crate::csls::ensure_query_bank(&pool, &client).await {
                    Ok(Some(bank)) => {
                        if store::has_chunks_needing_hub_baseline(&pool)
                            .await
                            .unwrap_or(false)
                        {
                            match crate::csls::backfill_missing_hub_baselines(&pool, bank).await {
                                Ok(n) if n > 0 => {
                                    tracing::info!(
                                        chunks = n,
                                        "backfilled CSLS hub_baseline on CPU without re-embedding"
                                    );
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    tracing::warn!(error = %e, "CSLS hub_baseline CPU backfill failed");
                                }
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        tracing::warn!(error = %e, "CSLS query bank initialization failed");
                    }
                }
            });
        }
        Ok(invalidated)
    }

    /// Background watcher that monitors embedder health and automatically triggers
    /// vector-space reconciliation + 1024d chunk backfill once an asynchronous
    /// embedder (e.g. Docker `condition: service_started` or delayed host service)
    /// transitions from offline to healthy.
    pub fn spawn_embed_readiness_watcher(&self) -> tokio::task::JoinHandle<()> {
        let gw = self.clone();
        tokio::spawn(async move {
            let mut was_ready = gw.embed_telemetry(false).await.ok;
            let mut offline_ticks: u32 = 0;
            loop {
                let interval = if was_ready {
                    Duration::from_secs(25)
                } else {
                    Duration::from_secs(4)
                };
                tokio::time::sleep(interval).await;
                if gw.embed_client().is_none() {
                    was_ready = false;
                    offline_ticks = 0;
                    continue;
                }
                let mut ok_now = gw.embed_telemetry(true).await.ok;
                if !ok_now {
                    offline_ticks = offline_ticks.saturating_add(1);
                    // Hot auto-adoption: if an external local/host embedder starts AFTER
                    // `sfoltire serve`, periodically check for an unambiguous single local
                    // candidate (~every 12s while offline) and adopt it automatically.
                    if offline_ticks % 3 == 0
                        && !gw.embedder_manager.is_install_in_flight()
                        && gw
                            .embedder_manager
                            .auto_adopt_local_embedder_if_offline(&gw)
                            .await
                    {
                        ok_now = gw.embed_telemetry(true).await.ok;
                    }
                } else {
                    offline_ticks = 0;
                }
                if ok_now && !was_ready {
                    tracing::info!(
                        embed_url = %gw.config().embed_url,
                        "embedder became healthy; reconciling vector space and checking pending 1024d backfill"
                    );
                    match gw.reconcile_embed_space().await {
                        Ok(_) => {
                            was_ready = true;
                            offline_ticks = 0;
                        }
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                "auto embed space reconciliation failed; will retry on next tick"
                            );
                        }
                    }
                } else {
                    was_ready = ok_now;
                }
            }
        })
    }

    /// Gracefully tear down any gateway-spawned local embedder child and cancel
    /// in-flight embedder downloads.
    pub async fn shutdown(&self) {
        self.embedder_manager.shutdown().await;
    }

    pub async fn embed_telemetry(&self, force_live: bool) -> crate::embed::EmbedderTelemetry {
        let cfg = self.config();
        let Some(client) = self.embed_client() else {
            return crate::embed::EmbedderTelemetry {
                ok: false,
                url: cfg.embed_url.clone(),
                requested_dim: cfg.embed_dim,
                storage_dim: crate::embed::PG_EMBED_DIM,
                ..Default::default()
            };
        };
        if !force_live {
            if let Ok(guard) = self.embed_telemetry_cache.lock() {
                if let Some((at, cached)) = guard.as_ref() {
                    if at.elapsed() < EMBED_TELEMETRY_TTL {
                        let mut snap = cached.clone();
                        snap.gateway_embedded_total = client.embedded_total();
                        snap.gateway_inflight_batches = client.inflight_batches();
                        return snap;
                    }
                }
            }
        }
        let fresh = client.probe_telemetry().await;
        if let Ok(mut guard) = self.embed_telemetry_cache.lock() {
            *guard = Some((Instant::now(), fresh.clone()));
        }
        if let Ok(mut ping_guard) = self.embed_ping_cache.lock() {
            *ping_guard = Some((Instant::now(), fresh.ok));
        }
        fresh
    }

    pub fn register_watch_root(&self, project: impl Into<String>, root: impl Into<String>) {
        let project = project.into();
        let root = root.into();
        let mut roots = self
            .watch_roots
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !roots.iter().any(|w| w.project == project && w.root == root) {
            roots.push(WatchRoot { project, root });
        }
    }

    pub fn watch_roots(&self) -> Vec<WatchRoot> {
        self.watch_roots
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn refold_config(&self, project: &str) -> RefoldConfig {
        self.config().refold_for_project(project)
    }

    /// Detect the upstream context ceiling (`max_seq_len` / `n_ctx` / `context_length`),
    /// cached with a 60s TTL for a detected window and a short 3s negative TTL
    /// for a missed probe. Explicit `SFOLTIRE_UPSTREAM_MAX_CTX` overrides probing.
    pub async fn upstream_max_ctx(&self) -> Option<usize> {
        let default_upstream = ResolvedUpstream::default_from_config(&self.config());
        self.upstream_max_ctx_for(&default_upstream).await
    }

    /// Detect the context ceiling (`max_seq_len` / `n_ctx` / `context_length`)
    /// for a specific resolved upstream, cached independently per upstream alias.
    pub async fn upstream_max_ctx_for(&self, upstream: &ResolvedUpstream) -> Option<usize> {
        if let Some(configured) = upstream.max_ctx {
            return (configured > 0).then_some(configured);
        }
        if let Ok(guard) = self.upstream_ctx_cache.lock() {
            if let Some((at, value)) = guard.get(&upstream.alias) {
                if at.elapsed() < upstream_ctx_cache_ttl(value) {
                    return *value;
                }
            }
        }
        let value = fetch_upstream_max_ctx_for(self, upstream).await;
        if let Ok(mut guard) = self.upstream_ctx_cache.lock() {
            guard.insert(upstream.alias.clone(), (Instant::now(), value));
        }
        value
    }

    /// Return any still-fresh context ceiling already cached for `alias` without
    /// issuing new network probes. Used by loop/rescue continuations (`JD-A-003`)
    /// when `/models` does not advertise per-model windows (e.g. Ollama `/api/ps`).
    pub(crate) fn cached_upstream_max_ctx(&self, alias: &str) -> Option<usize> {
        let guard = self.upstream_ctx_cache.lock().ok()?;
        let (at, value) = guard.get(alias)?;
        (at.elapsed() < upstream_ctx_cache_ttl(value))
            .then_some(*value)
            .flatten()
    }

    /// Per-model context window resolution (`JD-A-004`):
    /// 1. `upstream.max_ctx == Some(0)` is the explicit probe-disable sentinel
    ///    (returns `None` with zero HTTP traffic for cold-start/hermetic tests).
    /// 2. Otherwise fetch the cached `/models` catalog first and combine it with
    ///    any positive `SFOLTIRE_UPSTREAM_<ALIAS>_MAX_CTX` ceiling via
    ///    [`resolve_model_ctx`]: `min(exact_catalog_ctx, ceiling)` for known
    ///    models (never inflating smaller models upward), `min(catalog_min, ceiling)`
    ///    for unlisted models (never `p99`), and `ceiling` alone only when the
    ///    catalog is unavailable or empty.
    pub async fn model_max_ctx_for(
        &self,
        upstream: &ResolvedUpstream,
        model: Option<&str>,
    ) -> Option<usize> {
        if upstream.max_ctx == Some(0) {
            return None;
        }
        let catalog = self.upstream_model_catalog_for(upstream).await;
        // Session-scoped models are qualified as `{alias}/{model}` while the
        // catalog advertises bare ids; strip the alias prefix before matching.
        let model = model.map(|m| m.strip_prefix(&format!("{}/", upstream.alias)).unwrap_or(m));
        if let Some(resolved) = resolve_model_ctx(&catalog, model, upstream.max_ctx) {
            return Some(resolved);
        }
        // Fallback for local runtimes whose `/v1/models` omits context windows
        // (Ollama `/api/ps`, llama.cpp `/props`, LM Studio `/api/v0/models`,
        // TabbyAPI `/v1/model`) when no explicit `_MAX_CTX` ceiling is set.
        self.upstream_max_ctx_for(upstream).await
    }

    /// OpenAI-compatible `/models` catalog for one upstream, cached per
    /// `alias|base_url` (5-minute TTL for a populated catalog, 3-second
    /// negative retry backoff for a failed/empty probe).
    ///
    /// Coalesces concurrent misses per upstream key (`JD-A-001`) so a broken or
    /// slow upstream cannot trigger a thundering herd or clobber a fresher
    /// catalog with a delayed `None`.
    pub async fn upstream_model_catalog_for(
        &self,
        upstream: &ResolvedUpstream,
    ) -> HashMap<String, usize> {
        let key = format!("{}\u{1}{}", upstream.alias, upstream.base_url);
        if let Some(hit) = self.read_fresh_catalog_cache(&key) {
            return hit;
        }
        let flight_lock = {
            let mut guard = self
                .upstream_model_catalog_inflight
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard
                .entry(key.clone())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let _flight_guard = flight_lock.lock().await;
        if let Some(hit) = self.read_fresh_catalog_cache(&key) {
            return hit;
        }
        let fetched = fetch_upstream_model_catalog(self, upstream).await;
        let mut guard = self
            .upstream_model_catalog_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let entry = guard.entry(key).or_default();
        entry.updated_at = Some(Instant::now());
        match fetched {
            Some(map) => {
                entry.last_probe_ok = true;
                entry.catalog = Some(map.clone());
                map
            }
            None => {
                entry.last_probe_ok = false;
                entry.catalog.clone().unwrap_or_default()
            }
        }
    }

    fn read_fresh_catalog_cache(&self, key: &str) -> Option<HashMap<String, usize>> {
        let guard = self.upstream_model_catalog_cache.lock().ok()?;
        let entry = guard.get(key)?;
        let at = entry.updated_at?;
        let ttl = if entry.last_probe_ok && entry.catalog.as_ref().is_some_and(|m| !m.is_empty()) {
            UPSTREAM_CATALOG_TTL
        } else {
            UPSTREAM_CATALOG_NEGATIVE_TTL
        };
        (at.elapsed() < ttl).then(|| entry.catalog.clone().unwrap_or_default())
    }

    /// Files structurally adjacent to the ones the user named, used by the
    /// graph-aware query guard. Cheap fast path: unless the message looks like
    /// it contains a path, no database query runs.
    async fn query_links(&self, project: &str, query: &str) -> Result<QueryLinks, GatewayError> {
        if !mentions_code_path(query) {
            return Ok(QueryLinks::default());
        }
        let lower = query.to_ascii_lowercase();
        let paths = store::project_paths(&self.pool, project).await?;
        let seeds: Vec<String> = paths
            .into_iter()
            .filter(|path| path_is_referenced(path, &lower))
            .collect();
        if seeds.is_empty() {
            return Ok(QueryLinks::default());
        }
        let mut linked = seeds.clone();
        linked.extend(store::connected_paths(&self.pool, project, &seeds).await?);
        Ok(QueryLinks {
            paths: linked.into_iter().collect(),
        })
    }

    // ── retrieval ───────────────────────────────────────────────────────────

    pub async fn search(&self, req: SearchRequest) -> Result<Vec<SearchHit>, GatewayError> {
        Ok(self.search_timed(req).await?.0)
    }

    /// Same as [`Gateway::search`], but also returns per-leg timings for the
    /// live diagnostics endpoint.
    pub async fn search_timed(
        &self,
        req: SearchRequest,
    ) -> Result<(Vec<SearchHit>, search::SearchTimings), GatewayError> {
        let (hits, _facts, timings) = self.search_full(req).await?;
        Ok((hits, timings))
    }

    /// Hybrid retrieval plus matching active `VERIFIED_TRUE` truth facts and per-leg timings.
    pub async fn search_full(
        &self,
        req: SearchRequest,
    ) -> Result<(Vec<SearchHit>, Vec<TruthFact>, search::SearchTimings), GatewayError> {
        let project = match req.project.clone() {
            Some(p) if !p.trim().is_empty() => p,
            _ => self.active_default_project().await,
        };
        let top_k = req.top_k.unwrap_or(self.config().top_k).clamp(1, 100);

        let since_ts = match req.since.as_deref() {
            Some(raw) => Some(search::parse_since_timestamp(raw)?),
            None => None,
        };
        if let Some(raw_re) = req.regex.as_deref() {
            sfoltire_core::regex_guard::validate_and_translate_regex(raw_re)
                .map_err(|e| GatewayError::bad_request(e.to_string()))?;
        }

        let leg = Instant::now();
        let query_vector = match (&self.embed_client(), req.query.trim().is_empty()) {
            (Some(client), false) => match client.embed_query(&req.query).await {
                Ok(v) => Some(crate::embed::to_storage_halfvec(&v).0),
                Err(e) => {
                    // Semantic recall is an enhancement; never fail the whole
                    // query because the CPU embedder is down.
                    tracing::warn!(error = %e, "query embedding failed; using lexical legs only");
                    None
                }
            },
            _ => None,
        };
        let query_embed_ms = leg.elapsed().as_secs_f64() * 1000.0;

        let params = search::SearchParams {
            project,
            query: req.query.clone(),
            top_k,
            candidate_limit: self.config().candidate_limit.max(top_k * 10),
            source_kinds: req.source_kinds,
            path_prefix: req.path_prefix,
            weights: self.config().weights,
            rrf_k: self.config().rrf_k,
            hnsw_ef_search: self.config().hnsw_ef_search,
            trgm_threshold: self.config().trgm_threshold,
            include_ppr: req.include_ppr,
            exclude_session_folds: req.exclude_session_folds,
            csls_lambda: self.config().csls_lambda,
            use_selroute: true,
            expand_terms: req.expand_terms.unwrap_or_default(),
            regex: req.regex,
            since: since_ts,
        };
        self.activity.record_search();
        let (hits, facts, mut leg_timings) =
            search::hybrid_search_with_truth(&self.pool, &params, query_vector.as_ref()).await?;
        leg_timings.query_embed_ms = query_embed_ms;
        Ok((hits, facts, leg_timings))
    }

    pub async fn recall(&self, mem_id: &str) -> Result<Option<MemoryBlock>, GatewayError> {
        store::get_memory_block(&self.pool, mem_id).await
    }

    pub async fn count_exact(
        &self,
        req: crate::db::count::CountExactRequest,
    ) -> Result<crate::db::count::CountExactResponse, GatewayError> {
        let project = match req.project.clone() {
            Some(p) if !p.trim().is_empty() => p,
            _ => self.active_default_project().await,
        };
        crate::db::count::execute_count_exact(&self.pool, &project, &req).await
    }

    pub async fn count_semantic(
        &self,
        req: crate::count_semantic::CountSemanticRequest,
    ) -> Result<crate::count_semantic::CountSemanticResponse, GatewayError> {
        let project = match req
            .project
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
        {
            Some(p) => p.to_string(),
            None => self.active_default_project().await,
        };
        let cfg = self.config();
        let embed = self.embed_client();
        crate::count_semantic::execute_count_semantic(
            &self.pool,
            &self.http,
            &cfg,
            embed.as_ref(),
            &project,
            &req,
        )
        .await
    }

    pub async fn truth(
        &self,
        project: Option<String>,
        subject: &str,
        predicate: Option<&str>,
    ) -> Result<TruthAnswer, GatewayError> {
        self.truth_with_options(project, subject, predicate, false)
            .await
    }

    pub async fn truth_with_options(
        &self,
        project: Option<String>,
        subject: &str,
        predicate: Option<&str>,
        include_revoked: bool,
    ) -> Result<TruthAnswer, GatewayError> {
        let project = match project {
            Some(p) if !p.trim().is_empty() => p,
            _ => self.active_default_project().await,
        };
        truth::truth_query_with_options(&self.pool, &project, subject, predicate, include_revoked)
            .await
    }

    pub async fn report_fact(&self, fact: NewFact) -> Result<TruthFact, GatewayError> {
        truth::report_fact(&self.pool, fact).await
    }

    pub async fn report_fact_mcp(
        &self,
        fact: NewFact,
    ) -> Result<truth::McpReportOutcome, GatewayError> {
        truth::report_fact_mcp(&self.pool, fact).await
    }

    pub async fn truth_adjudicate(
        &self,
        req: truth::TruthAdjudicateRequest,
    ) -> Result<truth::TruthAdjudicateResponse, GatewayError> {
        let project = match req.project.clone() {
            Some(p) if !p.trim().is_empty() => p,
            _ => self.active_default_project().await,
        };
        let embed = self.embed_slot.read().ok().and_then(|g| g.clone());
        truth::truth_adjudicate(&self.pool, embed.as_ref(), &project, req).await
    }

    pub async fn blackboard_stats(
        &self,
        project: Option<String>,
    ) -> Result<crate::db::models::BlackboardStats, GatewayError> {
        let project = match project {
            Some(p) if !p.trim().is_empty() => p,
            _ => self.active_default_project().await,
        };
        truth::blackboard_stats(&self.pool, &project).await
    }

    pub async fn truth_fact_detail(
        &self,
        project: Option<String>,
        id: i64,
    ) -> Result<truth::TruthFactDetail, GatewayError> {
        let project_opt = project.filter(|p| !p.trim().is_empty());
        truth::get_truth_fact_detail(&self.pool, project_opt.as_deref(), id).await
    }

    /// Unified AST/Graph/Similarity code inspection (`symbol`, `neighbors`,
    /// `outline`, `similar`) shared by `POST /v1/inspect`, MCP `code_inspect`,
    /// and the interactive Web UI Graph Inspector.
    pub async fn code_inspect(
        &self,
        req: crate::db::introspect::CodeInspectRequest,
    ) -> Result<crate::db::introspect::CodeInspectResponse, GatewayError> {
        use crate::db::introspect;
        let project = match req
            .project
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(p) => p.to_string(),
            None => self.active_default_project().await,
        };
        let target = req.target.as_deref();
        let path = req.path.as_deref();
        match req.action.trim().to_ascii_lowercase().as_str() {
            "symbol" => {
                introspect::inspect_symbol_source(
                    &self.pool,
                    &project,
                    target,
                    path,
                    req.max_chars.unwrap_or(12_000),
                )
                .await
            }
            "outline" => {
                introspect::inspect_file_outline(
                    &self.pool,
                    &project,
                    target,
                    path,
                    req.top_k.unwrap_or(100),
                )
                .await
            }
            "neighbors" => {
                introspect::inspect_neighbors(
                    &self.pool,
                    &project,
                    target,
                    path,
                    req.depth.unwrap_or(1),
                    req.direction.as_deref().unwrap_or("both"),
                    req.top_k.unwrap_or(20),
                )
                .await
            }
            "similar" => {
                let node = introspect::resolve_inspect_target(&self.pool, &project, target, path)
                    .await?
                    .ok_or_else(|| GatewayError::NotFound("target node not found".into()))?;
                let (stored_vec, raw_content) =
                    introspect::fetch_symbol_embedding_or_raw(&self.pool, &node.mem_id).await?;
                let vec = match stored_vec {
                    Some(v) => v,
                    None => {
                        let client = self.embed_client().ok_or_else(|| {
                            GatewayError::bad_request(
                                "target block has no stored embedding and embedder is disabled",
                            )
                        })?;
                        let snippet = sfoltire_core::truncate_chars(
                            &raw_content,
                            crate::db::models::EMBED_TEXT_MAX_CHARS,
                        )
                        .to_string();
                        let mut embs = client.embed_documents(&[snippet]).await?;
                        let raw_vec = embs.pop().ok_or_else(|| {
                            GatewayError::Embed("empty embedding response".into())
                        })?;
                        crate::embed::to_storage_halfvec(&raw_vec).0
                    }
                };
                let base_sym = node
                    .symbol
                    .split('#')
                    .next()
                    .unwrap_or(&node.symbol)
                    .to_string();
                let similar = introspect::find_similar_symbols(
                    &self.pool,
                    &project,
                    &node.mem_id,
                    &node.path,
                    &base_sym,
                    &vec,
                    req.top_k.unwrap_or(8),
                )
                .await?;
                Ok(introspect::CodeInspectResponse {
                    action: "similar".to_string(),
                    project: node.project.clone(),
                    target: Some(node),
                    code: None,
                    line_count: None,
                    truncated: None,
                    syntax_errors: Vec::new(),
                    symbols: Vec::new(),
                    neighbors: Vec::new(),
                    imports: Vec::new(),
                    similar,
                })
            }
            other => Err(GatewayError::bad_request(format!(
                "unknown inspect action `{other}` (expected symbol|neighbors|outline|similar)"
            ))),
        }
    }

    // ── request pruning (ReFold k=3 / DeLoop) ───────────────────────────────

    /// Fold oversized history blocks out of `messages`, persist them as memory
    /// blocks, and return a report. The insertion is a single batched statement
    /// (sub-millisecond); embeddings are queued to the background worker, so the
    /// request path never waits on the CPU embedder.
    pub async fn prune_chat_request(
        &self,
        body: &mut Value,
        project: &str,
    ) -> Result<PruneOutcome, GatewayError> {
        self.prune_chat_request_guarded(body, project, None).await
    }

    /// Query-aware variant: the latest user message protects blocks it is
    /// asking about from being folded (a `read` the user explicitly references
    /// is exactly the one that must stay verbatim).
    pub async fn prune_chat_request_guarded(
        &self,
        body: &mut Value,
        project: &str,
        query: Option<&str>,
    ) -> Result<PruneOutcome, GatewayError> {
        self.prune_chat_request_session(body, project, query, None)
            .await
    }

    /// Session-aware ReFold planner: preserves already-committed folded prefix
    /// blocks monotonically (`sessions.folded_mem_ids`), applies dynamic `max_ctx`
    /// high/low-watermark gating relative to the immutable fixed prefix
    /// (`system`/`developer` + `tools`), and uses persist-before-mutate so a DB
    /// failure never injects orphan `mem:id` stubs into `messages`.
    pub async fn prune_chat_request_session(
        &self,
        body: &mut Value,
        project: &str,
        query: Option<&str>,
        session: Option<&Session>,
    ) -> Result<PruneOutcome, GatewayError> {
        self.prune_chat_request_session_for_upstream(body, project, query, session, None, None)
            .await
    }

    /// Upstream-aware ReFold planner: resolves `max_ctx`, `BackendKind` quantum,
    /// and telemetry compatibility against the selected `ResolvedUpstream` and
    /// effective `(upstream_alias, model)` key.
    pub async fn prune_chat_request_session_for_upstream(
        &self,
        body: &mut Value,
        project: &str,
        query: Option<&str>,
        session: Option<&Session>,
        upstream: Option<&ResolvedUpstream>,
        effective_model: Option<&str>,
    ) -> Result<PruneOutcome, GatewayError> {
        let reserve_output_tokens = body
            .get("max_tokens")
            .or_else(|| body.get("max_completion_tokens"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as usize;
        let has_recall_tool = body_has_recall_tool(body);
        let (fixed_prefix_tokens, tools_chars) = estimate_fixed_prefix_and_tools(body);

        let Some(messages) = body.get_mut("messages").and_then(|m| m.as_array_mut()) else {
            return Ok(PruneOutcome::default());
        };

        let last_role = messages
            .last()
            .and_then(|m| m.get("role"))
            .and_then(|r| r.as_str())
            .unwrap_or("");
        let last_is_tool_step = !messages.is_empty()
            && (last_role == "tool"
                || is_synthetic_tool_user_message(messages, messages.len() - 1));
        let last_is_real_user = !messages.is_empty()
            && last_role == "user"
            && !is_synthetic_tool_user_message(messages, messages.len() - 1);
        let last_real_user_idx = (0..messages.len()).rev().find(|&i| {
            messages[i].get("role").and_then(|r| r.as_str()) == Some("user")
                && !is_synthetic_tool_user_message(messages, i)
        });

        let active_cfg = self.config();
        let mut refold_cfg = active_cfg.refold_for_project(project);
        let effective_upstream_url = upstream
            .map(|u| u.base_url.clone())
            .unwrap_or_else(|| active_cfg.upstream_url.clone());
        let effective_thinking_mode = upstream
            .map(|u| u.thinking_mode)
            .unwrap_or_else(|| active_cfg.thinking_mode());
        refold_cfg.max_ctx_tokens = match upstream {
            // Per-model resolution (`model_max_ctx_for` probes `/models` first
            // and falls back to `upstream_max_ctx_for` for local runtimes; `0`
            // is used only when the upstream window is genuinely unknown).
            Some(u) => self
                .model_max_ctx_for(u, effective_model)
                .await
                .unwrap_or(0),
            None => self.upstream_max_ctx().await.unwrap_or(0),
        };

        let ctx = PruneContext {
            project,
            query_text: query.unwrap_or("").trim(),
            session,
            effective_model,
            effective_upstream_url,
            effective_thinking_mode,
            active_cfg,
            refold_cfg,
            reserve_output_tokens,
            fixed_prefix_tokens,
            tools_chars,
            has_recall_tool,
            last_is_tool_step,
            last_is_real_user,
            last_real_user_idx,
        };

        let committed_mem_ids: HashSet<String> = session
            .map(|s| s.folded_mem_ids.iter().cloned().collect())
            .unwrap_or_default();

        // Phase 1: Monotonic replay of previously swept `cot:<sha16>` keys (and
        // unconditional strip when `strip_reasoning` is enabled). Active-epoch
        // CoT sweep decisions run AFTER Phase 4 (`apply_prune_plan`) against the
        // true post-replay live token count so stateless clients resending raw
        // Epoch 1 history never falsely trip the watermark in Epoch 2+.
        let monotonic_cot_saved =
            prune_committed_cot(messages, &*self.adapter, &ctx, &committed_mem_ids);

        // Phase 2: Plan historical visual folds without mutating `messages` yet.
        let (visual_mutations, visual_new_blocks) = plan_historical_visual_parts(messages, &ctx);
        let visual_saved_chars: usize = visual_mutations.iter().map(|m| m.saved_chars).sum();

        // Phase 3: Async graph query-links lookup, 3-hop `code_edges` AST
        // distance map, soft page-fault counter, and pure text ReFold /
        // Near-Duplicate Diff Collapse / Episodic Turn Rollup.
        let links = match query {
            Some(text) if ctx.refold_cfg.query_guard && ctx.refold_cfg.query_guard_graph => {
                self.query_links(project, text).await.unwrap_or_default()
            }
            _ => QueryLinks::default(),
        };

        let subtask_analysis = sfoltire_core::ast_eviction::analyze_subtasks(messages);
        let mut effective_closed_paths = subtask_analysis.closed_paths.clone();
        let recent_tool_paths = sfoltire_core::extract_recent_tool_call_paths(
            messages,
            ctx.refold_cfg.keep_recent.max(3),
            subtask_analysis
                .latest_boundary
                .as_ref()
                .map(|b| b.boundary_msg_idx()),
        );

        let mut pinned_reread_paths: HashSet<String> = HashSet::new();
        let mut reread_tail_notice: Option<String> = None;
        let mut reread_soft_faults = 0usize;
        if let Some(sess) = session {
            if let Ok(folded_hist) =
                crate::db::session_events::recent_folded_paths(&self.pool, project, sess.id).await
            {
                for rp in &recent_tool_paths {
                    let mut single_set = HashSet::with_capacity(1);
                    single_set.insert(rp.clone());
                    if let Some(hit) = folded_hist.iter().find(|h| {
                        sfoltire_core::ast_eviction::path_matches_set(&h.target_ref, &single_set)
                    }) {
                        if pinned_reread_paths.insert(rp.clone()) {
                            reread_soft_faults += 1;
                            effective_closed_paths.retain(|cp| {
                                !sfoltire_core::ast_eviction::path_matches_set(cp, &single_set)
                            });
                            if hit.fold_count >= 2 && reread_tail_notice.is_none() {
                                let base = rp.rsplit('/').next().unwrap_or(rp.as_str());
                                let base_short = sfoltire_core::truncate_chars(base, 36);
                                reread_tail_notice = Some(format!(
                                    "[sfoltire_reread: {base_short} stays pinned inline (archived: {}); act or call recall_memory instead of re-reading]",
                                    hit.latest_block_id
                                ));
                            }
                        }
                    }
                }
            }
        }

        let mut frontier_paths: Vec<String> = Vec::new();
        for p in &subtask_analysis.active_edited_paths {
            if !frontier_paths.contains(p) {
                frontier_paths.push(p.clone());
            }
        }
        for p in &subtask_analysis.active_error_paths {
            if !frontier_paths.contains(p) {
                frontier_paths.push(p.clone());
            }
        }
        if let Some(sess) = session {
            if let Ok(unresolved) =
                crate::db::failed_attempts::unresolved_attempt_paths(&self.pool, project, sess.id)
                    .await
            {
                for p in unresolved {
                    if !frontier_paths.contains(&p) {
                        frontier_paths.push(p);
                    }
                }
            }
        }
        if let Some(q) = query {
            for p in sfoltire_core::ast_eviction::extract_paths_from_text(q) {
                if !frontier_paths.contains(&p) {
                    frontier_paths.push(p);
                }
            }
        }
        // Pillar 2 Active Frontier Signal #4: files referenced by recent
        // post-boundary assistant tool calls. Causal signals (edits, errors,
        // unresolved attempts, query paths) dominate recency (CWL Principle 4),
        // so recent reads seed the frontier only when no causal signal exists
        // (e.g. read-only audits) — plus any re-read pinned by a soft page-fault.
        let causal_frontier_empty = frontier_paths.is_empty();
        for p in &recent_tool_paths {
            let pinned = pinned_reread_paths.contains(p);
            if (causal_frontier_empty || pinned)
                && !sfoltire_core::ast_eviction::path_matches_set(p, &effective_closed_paths)
                && !frontier_paths.contains(p)
            {
                frontier_paths.push(p.clone());
            }
        }

        let ast_distances = store::ast_distances_from_frontier(
            &self.pool,
            project,
            &frontier_paths,
            sfoltire_core::ast_eviction::MAX_TRACKED_AST_HOPS,
        )
        .await
        .unwrap_or_default();

        let mcp_recall_faults = if let Some(sess) = session {
            let prior_folded_raw = raw_mem_ids_from_committed(&committed_mem_ids, &[]);
            crate::db::session_events::count_recent_soft_page_faults(
                &self.pool,
                project,
                sess.id,
                &prior_folded_raw,
            )
            .await
            .unwrap_or(0)
        } else {
            0
        };
        let recent_soft_faults = mcp_recall_faults.saturating_add(reread_soft_faults);

        let extra_reclaimable_cot_chars = estimate_reclaimable_cot_chars(
            messages,
            &*self.adapter,
            &committed_mem_ids,
            ctx.refold_cfg.keep_recent.max(2),
        );

        let mut plan = plan_text_refold(
            messages,
            &ctx,
            &links,
            &committed_mem_ids,
            visual_saved_chars,
            &ast_distances,
            &effective_closed_paths,
            &pinned_reread_paths,
            extra_reclaimable_cot_chars,
            recent_soft_faults,
        );
        plan.pre_pruned_reasoning_chars = monotonic_cot_saved;
        plan.visual_mutations = visual_mutations;
        plan.visual_new_blocks = visual_new_blocks;

        // Phase 4: Persist-before-mutate. Persist all new `memory_blocks` FIRST;
        // if Postgres fails, skip mutating any slot whose stub points to a block
        // from `all_new_blocks` (zero orphan `mem:id`s), while still applying
        // already-persisted `FoldedMonotonic` / prior-turn `FoldedDuplicate` stubs.
        let mut all_new_blocks =
            Vec::with_capacity(plan.visual_new_blocks.len() + plan.new_blocks.len());
        all_new_blocks.append(&mut plan.visual_new_blocks);
        all_new_blocks.append(&mut plan.new_blocks);

        let new_block_ids: HashSet<String> =
            all_new_blocks.iter().map(|b| b.mem_id.clone()).collect();
        let new_blocks_persisted = if all_new_blocks.is_empty() {
            true
        } else {
            match store::upsert_memory_blocks(&self.pool, &all_new_blocks).await {
                Ok(_) => {
                    if let Some(tx) = &self.embed_tx {
                        let chunk_target_chars = self.config().chunk_target_chars;
                        for block in &all_new_blocks {
                            let job =
                                EmbedJob::from_new_block_with_target(block, chunk_target_chars);
                            if job.chunks.is_empty() {
                                continue;
                            }
                            if tx.try_send(job).is_err() {
                                tracing::warn!("embedding queue full; block stored without vector");
                            }
                        }
                    }
                    true
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        blocks = all_new_blocks.len(),
                        "failed to persist newly folded blocks; skipping new stub mutations to avoid orphan mem_ids"
                    );
                    false
                }
            }
        };

        let (mut outcome, mut newly_committed) =
            apply_prune_plan(messages, &plan, &new_block_ids, new_blocks_persisted);

        // Phase 4.5: Active-epoch CoT pruning synchronized onto the unified
        // closed-form EOQ Epoch Sweep gate. Between sweeps (`!physical_sweep_opened`
        // and `live_est_tokens <= h_dyn`), active-epoch CoTs stay 100% untouched
        // so `cached_tokens` grows monotonically across turns.
        let (active_cot_saved, newly_committed_cots) = prune_active_epoch_cot(
            messages,
            &*self.adapter,
            &ctx,
            &committed_mem_ids,
            plan.physical_sweep_opened && new_blocks_persisted,
        );
        outcome.saved_chars += active_cot_saved;
        for cot_key in newly_committed_cots {
            if !newly_committed.contains(&cot_key) {
                newly_committed.push(cot_key);
            }
        }

        // Phase 5: Async tail enrichment (truth ledger, Rama B, syntax alerts,
        // auto-recall snippets, deterministic pre-flight Drift guards).
        let raw_session_mem_ids = raw_mem_ids_from_committed(&committed_mem_ids, &newly_committed);
        let (safe_recall_hints, safe_auto_recall): (Vec<String>, Vec<AutoRecallTarget>) =
            if new_blocks_persisted {
                (plan.recall_hints.clone(), plan.auto_recall_targets.clone())
            } else {
                let hints = plan
                    .recall_hints
                    .iter()
                    .filter(|h| !new_block_ids.iter().any(|id| h.contains(id.as_str())))
                    .cloned()
                    .collect();
                let targets = plan
                    .auto_recall_targets
                    .iter()
                    .filter(|t| !new_block_ids.contains(&t.mem_id))
                    .cloned()
                    .collect();
                (hints, targets)
            };
        let persisted_blocks_for_drift: &[NewMemoryBlock] = if new_blocks_persisted {
            &all_new_blocks
        } else {
            &[]
        };
        let mut tail = self
            .collect_tail_notes(
                messages,
                &ctx,
                &raw_session_mem_ids,
                &safe_recall_hints,
                &safe_auto_recall,
                persisted_blocks_for_drift,
            )
            .await;

        // Emit compact epoch tombstone (<= 48 tokens) exclusively in `tail.step`
        // when a physical epoch sweep compacted new blocks (zero prefix mutation).
        if plan.epoch_sweep_triggered && new_blocks_persisted {
            let swept_ids: Vec<String> = outcome
                .folded
                .iter()
                .filter(|r| {
                    !matches!(
                        r.reason.as_str(),
                        "FoldedMonotonic" | "FoldedAtAdmission" | "FoldedNearDup"
                    )
                })
                .map(|r| r.mem_id.clone())
                .collect();
            if !swept_ids.is_empty() {
                tail.step.push(sfoltire_core::EpochPolicy::format_tombstone(
                    swept_ids.len(),
                    outcome.saved_chars,
                    &swept_ids,
                ));
            }
        }

        if let Some(notice) = reread_tail_notice {
            tail.step.push(notice);
        }

        // Emit compact sub-task closure tombstone (<= 48 tokens) exclusively in
        // `tail.step` when the current turn closed a sub-task (zero prefix mutation).
        if let Some(ref boundary) = subtask_analysis.latest_boundary {
            if boundary.boundary_msg_idx().saturating_add(2) >= messages.len() {
                tail.step
                    .push(sfoltire_core::ast_eviction::format_subtask_tombstone(
                        boundary,
                    ));
            }
        }

        // Observe trailing Edit/Write/Patch & test outcomes:
        //   - auto-propagate STALE on successful edits (non-fatal)
        //   - record/resolve `failed_attempts` and surface `[REGRESSION WARNING]`
        //     in `tail.step` on structural retries.
        let regression_warnings = crate::db::failed_attempts::observe_proxy_edit_and_test_outcomes(
            &self.pool,
            project,
            session.map(|s| s.id),
            messages,
        )
        .await;
        tail.step.extend(regression_warnings);

        let small_budget = small_window_tail_budget(ctx.refold_cfg.max_ctx_tokens);
        cap_all_tail_notes(&mut tail.user, &mut tail.step, small_budget);

        if ctx.last_is_real_user && !tail.user.is_empty() && !tail.step.is_empty() {
            // Both target the same final user message; merge into one suffix so
            // `has_marker` on the second call never silently drops `tail.step`
            // (e.g. `[epoch_tombstone: ...]`).
            tail.user.append(&mut tail.step);
        }
        if !tail.user.is_empty() {
            append_recall_tail_hints(messages, &tail.user);
        }
        if !tail.step.is_empty() {
            append_notes_to_last_message(messages, &tail.step);
        }

        // Phase 6: Best-effort session metadata updates.
        if let Some(sess) = session {
            if !newly_committed.is_empty() {
                if let Err(e) =
                    store::append_session_folded_ids(&self.pool, sess.id, &newly_committed).await
                {
                    tracing::warn!(
                        error = %e,
                        session = %sess.id,
                        "failed to append session folded_mem_ids (best-effort)"
                    );
                }
                for rec in &outcome.folded {
                    if rec.reason != "FoldedMonotonic"
                        && newly_committed
                            .iter()
                            .any(|id| id.split('#').next() == Some(rec.mem_id.as_str()))
                    {
                        crate::db::session_events::record_event_best_effort(
                            &self.pool,
                            &crate::db::session_events::NewSessionEvent {
                                project,
                                session_id: Some(sess.id),
                                turn_idx: None,
                                block_id: &rec.mem_id,
                                event_kind: "fold",
                                tool_name: &rec.kind,
                                target_ref: &rec.path,
                                error_sig: "",
                                outcome: &rec.reason,
                            },
                        )
                        .await;
                    }
                }
            }
            let final_chars =
                estimate_messages_prompt_chars(messages).saturating_add(ctx.tools_chars);
            let _ =
                store::update_session_prompt_chars(&self.pool, sess.id, final_chars as i32).await;
        }

        Ok(outcome)
    }

    async fn collect_tail_notes(
        &self,
        messages: &[Value],
        ctx: &PruneContext<'_>,
        raw_session_mem_ids: &[String],
        initial_recall_hints: &[String],
        initial_auto_recall: &[AutoRecallTarget],
        new_blocks: &[NewMemoryBlock],
    ) -> TailNotes {
        let mut tail = TailNotes::default();
        let mut recall_hints: Vec<String> = initial_recall_hints.to_vec();
        let mut auto_recall_targets: Vec<AutoRecallTarget> = initial_auto_recall.to_vec();

        // 1. Live Blackboard Truth Ledger + Clock/Session Macros (`tail_truth`).
        if ctx.active_cfg.tail_truth {
            match search::matching_tail_truth_facts(&self.pool, ctx.project, ctx.query_text, 4)
                .await
            {
                Ok(facts) => {
                    let now_utc = chrono::Utc::now();
                    let now_local = chrono::Local::now();
                    let now_utc_str = now_utc.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                    let now_local_str =
                        now_local.to_rfc3339_opts(chrono::SecondsFormat::Secs, false);
                    let unix_ts = now_utc.timestamp();
                    let session_elapsed_s = ctx
                        .session
                        .map(|s| (now_utc - s.created_at).num_seconds().max(0))
                        .unwrap_or(0);
                    let last_turn_gap_s = ctx
                        .session
                        .map(|s| (now_utc - s.updated_at).num_seconds().max(0))
                        .unwrap_or(0);
                    let mut static_truth_notes = Vec::new();

                    for fact in facts {
                        let raw_val = match &fact.value_json {
                            Value::String(s) => s.clone(),
                            other => other.to_string(),
                        };
                        let has_macro = raw_val.contains("{{");
                        let rendered = if has_macro {
                            sfoltire_core::expand_live_macros(
                                &raw_val,
                                &now_utc_str,
                                &now_local_str,
                                unix_ts,
                                session_elapsed_s,
                                last_turn_gap_s,
                                ctx.project,
                            )
                        } else {
                            raw_val
                        };
                        let val = sfoltire_core::truncate_chars(&rendered, 180);
                        let note = format!(
                            "[truth_ledger ({}): {}.{} = {}]",
                            fact.truth_status, fact.subject, fact.predicate, val
                        );
                        if has_macro && ctx.last_is_tool_step {
                            tail.step.push(note);
                        } else {
                            static_truth_notes.push(note);
                        }
                    }

                    if !static_truth_notes.is_empty() {
                        tail.user.push("Authoritative truth_ledger:".to_string());
                        tail.user.extend(static_truth_notes);
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, project = ctx.project, "tail_truth lookup failed");
                }
            }
        }

        // 2. Harrier Cross-Lingual Semantic Recall over this session's folded blocks
        //    (when lexical query-guard didn't already surface a recall_hint on a user turn).
        if ctx.active_cfg.contract_guard
            && ctx.last_is_real_user
            && recall_hints.is_empty()
            && !raw_session_mem_ids.is_empty()
            && !ctx.query_text.is_empty()
        {
            if let Some(client) = self.embed_client() {
                if let Ok(Ok(vec)) = tokio::time::timeout(
                    Duration::from_millis(450),
                    client.embed_query_general(ctx.query_text),
                )
                .await
                {
                    let (qvec, _) = crate::embed::to_storage_halfvec(&vec);
                    let family = crate::embed::EmbedModelFamily::from_model_id(
                        &client.resolved_model_name(),
                    );
                    if let Ok(raw_matches) =
                        store::semantic_match_session_blocks(&self.pool, raw_session_mem_ids, &qvec)
                            .await
                    {
                        let matches = filter_session_semantic_matches(
                            raw_matches,
                            family,
                            ctx.active_cfg.semantic_recall_min_sim,
                            2,
                        );
                        for m in matches {
                            let tool_suffix = if ctx.has_recall_tool {
                                "; call recall_memory if full detail is needed"
                            } else {
                                ""
                            };
                            let hint = if m.path.is_empty() {
                                format!(
                                    "[semantic_recall_hint: relevant folded block -> {} (sim={:.2}{tool_suffix})]",
                                    m.mem_id, m.sim
                                )
                            } else {
                                format!(
                                    "[semantic_recall_hint: relevant folded ({}) -> {} (sim={:.2}{tool_suffix})]",
                                    m.path, m.mem_id, m.sim
                                )
                            };
                            push_recall_hint(
                                &mut recall_hints,
                                &mut auto_recall_targets,
                                hint,
                                AutoRecallTarget {
                                    mem_id: m.mem_id,
                                    inline_raw: None,
                                    chunk_span: Some((m.chunk_line_start, m.chunk_line_end)),
                                },
                                ctx,
                            );
                        }
                    }
                }
            }
        }

        tail.user.extend(recall_hints);

        if ctx.active_cfg.syntax_alerts && ctx.last_is_real_user {
            if let Ok(alert_files) = store::project_syntax_alerts(&self.pool, ctx.project, 3).await
            {
                for (path, errs) in alert_files {
                    if let Some(arr) = errs.as_array() {
                        if let Some(first) = arr.first() {
                            let line = first.get("line").and_then(|v| v.as_u64()).unwrap_or(1);
                            let col = first.get("col").and_then(|v| v.as_u64()).unwrap_or(1);
                            let msg = first
                                .get("message")
                                .and_then(|v| v.as_str())
                                .unwrap_or("syntax error");
                            let extra = if arr.len() > 1 {
                                format!(" (+{} more)", arr.len() - 1)
                            } else {
                                String::new()
                            };
                            tail.user.push(format!(
                                "[syntax_alert: {path}:{line}:{col} — {msg}{extra}]"
                            ));
                        }
                    }
                }
            }
        }

        if !auto_recall_targets.is_empty()
            && !ctx.query_text.is_empty()
            && ctx.active_cfg.tail_recall_chars > 0
        {
            let effective_budget = if !ctx.has_recall_tool {
                ctx.active_cfg.tail_recall_chars.max(6_000)
            } else {
                ctx.active_cfg.tail_recall_chars
            };
            let per_block = (effective_budget / auto_recall_targets.len().max(1)).max(400);
            for AutoRecallTarget {
                mem_id,
                inline_raw,
                chunk_span,
            } in auto_recall_targets
            {
                let raw_and_base = match inline_raw {
                    Some(raw) => Some((raw, 1i32)),
                    None => store::get_memory_block(&self.pool, &mem_id)
                        .await
                        .ok()
                        .flatten()
                        .map(|b| (b.raw_content, b.line_start.max(1))),
                };
                if let Some((raw, base_line)) = raw_and_base {
                    let rel_span = chunk_span.map(|(ls, le)| {
                        let r_start = (ls - base_line + 1).max(1) as usize;
                        let r_end = (le - base_line + 1).max(r_start as i32) as usize;
                        (r_start, r_end)
                    });
                    let excerpt = extract_relevant_snippet_with_span(
                        &raw,
                        ctx.query_text,
                        per_block,
                        rel_span,
                    );
                    if !excerpt.is_empty() {
                        tail.user
                            .push(format!("[auto_recall {mem_id}]:\n{excerpt}"));
                    }
                }
            }
        }

        // 3. Deterministic Pre-Flight Syntax & Identifier-Drift Guards (appended
        //    only to the trailing tool message so prefix KV cache stays untouched).
        if ctx.active_cfg.contract_guard && ctx.last_is_tool_step {
            let edits = latest_edit_payloads(messages);
            if !edits.is_empty() {
                let db_refs = if raw_session_mem_ids.is_empty() {
                    Vec::new()
                } else {
                    store::raw_contents_for_mem_ids(&self.pool, raw_session_mem_ids, 10)
                        .await
                        .unwrap_or_default()
                };
                let mut ref_slices: Vec<&str> =
                    Vec::with_capacity(new_blocks.len() + db_refs.len());
                for b in new_blocks {
                    ref_slices.push(&b.raw_content);
                }
                for r in &db_refs {
                    ref_slices.push(r);
                }
                tail.step.extend(evaluate_drift_guards(&edits, &ref_slices));
            }
        }

        tail
    }

    // ── message recording ───────────────────────────────────────────────────

    pub async fn record_user_turn(
        &self,
        session_id: Uuid,
        content: &str,
        outcome: &PruneOutcome,
    ) -> Result<(), GatewayError> {
        self.record_user_turn_step(session_id, content, outcome, false)
            .await
    }

    /// Record (or deduplicate) the current user turn. During multi-step tool-call
    /// loops (`is_tool_continuation = true`), clients replay the same leading
    /// user prompt alongside intermediate blank/tool_call assistant messages;
    /// keeping `previous.content == content` on one row and merging newly
    /// folded blocks by `mem_id` eliminates repetitive `user` turn spam in the UI.
    pub async fn record_user_turn_step(
        &self,
        session_id: Uuid,
        content: &str,
        outcome: &PruneOutcome,
        is_tool_continuation: bool,
    ) -> Result<(), GatewayError> {
        let expected_stored = sfoltire_core::redact_secrets(content);
        if let Some(previous) = store::last_user_turn(&self.pool, session_id).await? {
            if previous.content == expected_stored && (is_tool_continuation || !previous.answered) {
                let merged = merge_folded_records(previous.folded_blocks.as_ref(), &outcome.folded);
                if merged.is_some() {
                    let clean_merged = merged.as_ref().map(sfoltire_core::redact_json_secrets);
                    store::update_message_folds(
                        &self.pool,
                        previous.id,
                        clean_merged.as_ref(),
                        true,
                    )
                    .await?;
                }
                store::touch_session(&self.pool, session_id).await?;
                return Ok(());
            }
        }
        let folded = if outcome.folded.is_empty() {
            None
        } else {
            Some(serde_json::to_value(&outcome.folded)?)
        };
        let msg = NewMessage {
            session_id,
            role: "user".to_string(),
            raw_content: content.to_string(),
            folded_blocks: folded,
            pruned: !outcome.folded.is_empty(),
            ..Default::default()
        };
        store::insert_message(&self.pool, &msg).await?;
        store::touch_session(&self.pool, session_id).await?;
        Ok(())
    }

    pub async fn record_assistant_turn(
        &self,
        session_id: Uuid,
        content: &str,
        reasoning: Option<&str>,
        usage: &UsageReport,
    ) -> Result<(), GatewayError> {
        let msg = NewMessage {
            session_id,
            role: "assistant".to_string(),
            raw_content: content.to_string(),
            reasoning: reasoning.map(str::to_string),
            prompt_tokens: usage.prompt_tokens,
            cached_tokens: usage.cached_tokens,
            ttft_ms: usage.ttft_ms,
            tok_s: usage.tok_s,
            ..Default::default()
        };
        store::insert_message(&self.pool, &msg).await?;
        // A character-estimated prompt must not become the session's live
        // context size: the next turn would report a fabricated delta.
        let session_prompt_tokens = if usage.estimated {
            None
        } else {
            usage.prompt_tokens
        };
        store::update_session_token_telemetry(
            &self.pool,
            session_id,
            session_prompt_tokens,
            usage.cached_tokens,
        )
        .await?;
        Ok(())
    }

    pub async fn ensure_session(
        &self,
        project: &str,
        model: &str,
    ) -> Result<Session, GatewayError> {
        store::ensure_session(&self.pool, project, model).await
    }

    /// Automatic-session variant keyed by the normalized system prompt. A
    /// stateless harness asking for approval/title JSON must not land in the
    /// main coding session just because it omitted an explicit session id.
    pub async fn ensure_session_with_hash(
        &self,
        project: &str,
        model: &str,
        system_hash: Option<&str>,
    ) -> Result<Session, GatewayError> {
        store::ensure_session_with_hash(&self.pool, project, model, system_hash).await
    }

    /// Resolve a client-provided session id (Pi `x-session-id`, OpenCode
    /// `x-sfoltire-session`), creating the row on first use.
    pub async fn ensure_session_with_id(
        &self,
        id: Uuid,
        project: &str,
        model: &str,
    ) -> Result<Session, GatewayError> {
        store::ensure_session_by_id(&self.pool, id, project, model).await
    }

    pub async fn session(&self, id: Uuid) -> Result<Option<Session>, GatewayError> {
        store::get_session(&self.pool, id).await
    }
}

/// Detect synthetic `role == "user"` wrappers injected by agent harnesses to carry
/// multimodal tool outputs (e.g. `Attached image(s) from tool result:`, `<tool_response>`).
pub fn is_synthetic_tool_user_message(messages: &[Value], idx: usize) -> bool {
    let Some(msg) = messages.get(idx) else {
        return false;
    };
    if msg.get("role").and_then(|r| r.as_str()) != Some("user") {
        return false;
    }
    let mut text_buf = String::new();
    let mut has_media = false;
    match msg.get("content") {
        Some(Value::String(s)) => text_buf.push_str(s),
        Some(Value::Array(parts)) => {
            for part in parts {
                let ptype = part.get("type").and_then(|v| v.as_str()).unwrap_or("");
                if matches!(
                    ptype,
                    "image_url" | "image" | "video_url" | "video" | "input_audio" | "audio"
                ) || part.get("image_url").is_some()
                    || part.get("video_url").is_some()
                {
                    has_media = true;
                }
                if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                    if !text_buf.is_empty() {
                        text_buf.push('\n');
                    }
                    text_buf.push_str(t);
                }
            }
        }
        _ => {}
    }
    let trimmed = text_buf.trim();
    if trimmed.starts_with("Attached image(s) from tool result")
        || trimmed.starts_with("Attached file(s) from tool result")
        || trimmed.starts_with("[tool_result")
        || (trimmed.starts_with("<tool_response>") && trimmed.ends_with("</tool_response>"))
    {
        return true;
    }
    if trimmed.is_empty() && has_media && idx > 0 {
        let prev = &messages[idx - 1];
        let prev_role = prev.get("role").and_then(|r| r.as_str());
        if prev_role == Some("tool") {
            return true;
        }
        if prev_role == Some("assistant")
            && prev
                .get("tool_calls")
                .and_then(|c| c.as_array())
                .is_some_and(|a| !a.is_empty())
        {
            return true;
        }
    }
    false
}

fn append_recall_tail_hints(messages: &mut [Value], hints: &[String]) {
    if hints.is_empty() {
        return;
    }
    let suffix = format!("\n\n{}", hints.join("\n"));
    let target_real = (0..messages.len()).rev().find(|&i| {
        messages[i].get("role").and_then(|r| r.as_str()) == Some("user")
            && !is_synthetic_tool_user_message(messages, i)
    });
    if let Some(idx) = target_real {
        if append_suffix_to_message(&mut messages[idx], &suffix) {
            return;
        }
    }
    for msg in messages.iter_mut().rev() {
        if msg.get("role").and_then(|r| r.as_str()) != Some("user") {
            continue;
        }
        if append_suffix_to_message(msg, &suffix) {
            return;
        }
    }
}

fn append_notes_to_last_message(messages: &mut [Value], notes: &[String]) {
    if notes.is_empty() {
        return;
    }
    let suffix = format!("\n\n{}", notes.join("\n"));
    if let Some(last) = messages.last_mut() {
        let _ = append_suffix_to_message(last, &suffix);
    }
}

fn is_injected_tail_marker_line(block: &str) -> bool {
    let first_line = block.lines().next().unwrap_or("");
    if first_line == "Authoritative truth_ledger:" {
        return true;
    }
    if first_line.starts_with("<tried_and_failed>[REGRESSION WARNING:")
        && first_line.ends_with("</tried_and_failed>")
    {
        return true;
    }
    if first_line.starts_with("[auto_recall ") && first_line.ends_with("]:") {
        return true;
    }
    const BRACKETED_PREFIXES: &[&str] = &[
        "[recall_hint:",
        "[semantic_recall_hint:",
        "[truth_ledger (",
        "[syntax_guard (",
        "[contract_guard:",
        "[syntax_alert:",
        "[epoch_tombstone:",
        "[sfoltire_archive:",
        "[sfoltire_reread:",
        "[subtask_closed:",
    ];
    BRACKETED_PREFIXES
        .iter()
        .any(|p| first_line.starts_with(p) && first_line.ends_with(']'))
}

/// Detect whether `s` already ends with a proxy-injected tail suffix block.
///
/// Anchored to column-0 `\n\n<marker>` blocks near the end of `s` (requiring
/// the exact closing delimiter on that marker line) so reading or grepping
/// `sfoltire` source files containing literal `"[truth_ledger ("` strings
/// never falsely suppresses `[REGRESSION WARNING]` or `[syntax_guard]`.
fn has_injected_tail_marker(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let mut start = s.len().saturating_sub(4_096);
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    let tail = &s[start..];
    if start == 0 && is_injected_tail_marker_line(tail) {
        return true;
    }
    for (idx, _) in tail.match_indices("\n\n") {
        let after = &tail[idx + 2..];
        if is_injected_tail_marker_line(after) {
            return true;
        }
    }
    false
}

fn append_suffix_to_message(msg: &mut Value, suffix: &str) -> bool {
    match msg.get_mut("content") {
        Some(Value::String(s)) => {
            if !has_injected_tail_marker(s) {
                s.push_str(suffix);
            }
            true
        }
        Some(Value::Array(parts)) => {
            for part in parts.iter_mut().rev() {
                if let Some(text) = part
                    .get("text")
                    .and_then(|t| t.as_str())
                    .map(str::to_string)
                {
                    if !has_injected_tail_marker(&text) {
                        part["text"] = Value::String(format!("{text}{suffix}"));
                    }
                    return true;
                }
            }
            parts.push(serde_json::json!({
                "type": "text",
                "text": suffix.trim_start_matches('\n'),
            }));
            true
        }
        _ => false,
    }
}

/// Multimodal-aware character budget estimator for `messages`.
///
/// A single base64 PNG/MP4/WAV attachment serializes to 500 KB–50 MB of JSON
/// text even though Qwen4-VL / Qwen2-Omni tokenizes an image to ~1–2K tokens.
/// Counting raw base64 bytes as prompt text chars would falsely trigger the 45%
/// ReFold high-watermark on turn 1.
pub fn estimate_messages_prompt_chars(messages: &[Value]) -> usize {
    messages.iter().map(estimate_json_chars).sum::<usize>() + 2
}

/// Deterministic short hash of the normalized `system` messages in a request.
/// `None` means "no system prompt" and matches legacy rows whose column is NULL.
///
/// Personas are stable only if volatile scaffolding is removed first: the
/// harness embeds `<env>Today's date: …</env>`, clocks and cwd into the system
/// prompt, which would otherwise isolate a new session on every single run.
pub fn system_prompt_hash(messages: &[Value]) -> Option<String> {
    fn text_of(content: &Value) -> String {
        match content {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        }
    }
    let mut parts: Vec<String> = messages
        .iter()
        .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("system"))
        .filter_map(|m| m.get("content"))
        .map(text_of)
        .map(|s| scrub_volatile_prompt(&s))
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    parts.sort();
    let digest = Sha256::digest(parts.join("\n").as_bytes());
    Some(hex::encode(&digest[..16]))
}

/// Strip the harness scaffolding that changes on every run: `<env>…</env>`
/// blocks, ISO dates, clock times. The result is whitespace-normalized and
/// truncated to the persona-bearing prefix (512 chars per system message) so a
/// volatile tail cannot fork the session.
fn scrub_volatile_prompt(text: &str) -> String {
    let mut without_env = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<env>") {
        without_env.push_str(&rest[..start]);
        match rest[start..].find("</env>") {
            Some(end) => rest = &rest[start + end + "</env>".len()..],
            None => {
                rest = "";
                break;
            }
        }
    }
    without_env.push_str(rest);

    let chars: Vec<char> = without_env.chars().collect();
    let mut out = String::with_capacity(without_env.len());
    let mut pending_space = false;
    let mut i = 0usize;
    while i < chars.len() {
        let iso_date = i + 10 <= chars.len()
            && chars[i..i + 4].iter().all(|c| c.is_ascii_digit())
            && chars[i + 4] == '-'
            && chars[i + 5..i + 7].iter().all(|c| c.is_ascii_digit())
            && chars[i + 7] == '-'
            && chars[i + 8..i + 10].iter().all(|c| c.is_ascii_digit());
        if iso_date {
            push_sep(&mut out, &mut pending_space);
            out.push_str("<date>");
            i += 10;
            continue;
        }
        let clock = i + 5 <= chars.len()
            && chars[i..i + 2].iter().all(|c| c.is_ascii_digit())
            && chars[i + 2] == ':'
            && chars[i + 3..i + 5].iter().all(|c| c.is_ascii_digit());
        if clock {
            push_sep(&mut out, &mut pending_space);
            out.push_str("<time>");
            i += 5;
            continue;
        }
        let ch = chars[i];
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
        } else {
            push_sep(&mut out, &mut pending_space);
            out.push(ch);
        }
        i += 1;
    }
    out.chars().take(512).collect()
}

fn push_sep(out: &mut String, pending_space: &mut bool) {
    if *pending_space {
        out.push(' ');
        *pending_space = false;
    }
}

/// On 8K–16K models, non-pinned recall/alerts must not eat ~40% of the window.
fn small_window_tail_budget(max_ctx_tokens: usize) -> Option<usize> {
    (max_ctx_tokens > 0 && max_ctx_tokens <= 24_576)
        .then(|| (max_ctx_tokens / 10).saturating_mul(3).max(240))
}

fn cap_tail_notes(notes: &mut Vec<String>, budget: usize) -> usize {
    let mut used = 0usize;
    notes.retain(|note| {
        // Truth-ledger facts are authoritative context; dropping them changes
        // what the model believes, so they are never charged or evicted.
        if is_truth_ledger_note(note) {
            return true;
        }
        let chars = note.chars().count();
        if used.saturating_add(chars) <= budget {
            used += chars;
            true
        } else {
            false
        }
    });
    used
}

fn is_truth_ledger_note(note: &str) -> bool {
    note.contains("[truth_ledger") || note.contains("Authoritative truth_ledger:")
}

/// Both tail surfaces share one small-window budget: recall hints and step
/// notes compete for the same 10% of an 8K–24K context, not 10% each.
fn cap_all_tail_notes(user: &mut Vec<String>, step: &mut Vec<String>, budget: Option<usize>) {
    let Some(budget) = budget else {
        return;
    };
    let used = cap_tail_notes(user, budget);
    cap_tail_notes(step, budget.saturating_sub(used));
}

fn estimate_json_chars(value: &Value) -> usize {
    match value {
        Value::Null => 4,
        Value::Bool(b) => {
            if *b {
                4
            } else {
                5
            }
        }
        Value::Number(n) => n.to_string().len(),
        Value::String(s) => {
            let head = &s.as_bytes()[..s.len().min(96)];
            if head.starts_with(b"data:") && head.windows(8).any(|w| w == b";base64,") {
                crate::media::estimate_data_url_vision_tokens(s).saturating_mul(3)
            } else {
                s.len() + 2
            }
        }
        Value::Array(items) => items.iter().map(estimate_json_chars).sum::<usize>() + 2,
        Value::Object(map) => {
            let looks_like_media = map.contains_key("format")
                || map
                    .get("type")
                    .and_then(|v| v.as_str())
                    .is_some_and(|t| matches!(t, "input_audio" | "image" | "video" | "audio"));
            let mut sum = 2usize;
            for (k, v) in map {
                sum += k.len() + 4;
                if looks_like_media && k == "data" {
                    if let Value::String(raw) = v {
                        if raw.len() > 4_096 && !raw.contains(' ') {
                            sum += 4_800;
                            continue;
                        }
                    }
                }
                sum += estimate_json_chars(v);
            }
            sum
        }
    }
}

/// Longest-prefix matcher over `projects.root_path` so sessions touching files
/// inside a nested workspace folder (e.g. `.../sfoltire/assets/demo1`) bind to
/// that KB automatically without manual headers.
pub fn match_workspace_project(
    messages: &[Value],
    roots: &[(String, String)],
    fallback: &str,
) -> Option<String> {
    if roots.is_empty() {
        return None;
    }
    let mut candidates: Vec<String> = Vec::new();
    for msg in messages.iter().rev().take(12) {
        if let Some(calls) = msg.get("tool_calls").and_then(|c| c.as_array()) {
            for call in calls.iter().rev() {
                let args = match call.pointer("/function/arguments") {
                    Some(Value::String(raw)) => serde_json::from_str::<Value>(raw).ok(),
                    Some(v @ Value::Object(_)) => Some(v.clone()),
                    _ => None,
                };
                let Some(obj) = args.as_ref().and_then(|v| v.as_object()) else {
                    continue;
                };
                for key in ["path", "file_path", "file", "filename", "cwd", "workdir"] {
                    if let Some(p) = obj.get(key).and_then(|v| v.as_str()) {
                        let trimmed = p.trim();
                        if trimmed.starts_with('/')
                            || (trimmed.len() > 2 && trimmed.as_bytes()[1] == b':')
                        {
                            candidates.push(trimmed.to_string());
                        }
                    }
                }
                if let Some(cmd) = obj.get("command").and_then(|v| v.as_str()) {
                    for tok in cmd.split_whitespace().take(16) {
                        let t = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | ';' | ')'));
                        if (t.starts_with('/') || (t.len() > 2 && t.as_bytes()[1] == b':'))
                            && t.len() > 3
                        {
                            candidates.push(t.to_string());
                        }
                    }
                }
            }
        }
    }
    for cand in &candidates {
        for (project, root) in roots {
            let clean_root = root.trim_end_matches(['/', '\\']);
            if clean_root.is_empty() {
                continue;
            }
            if cand == clean_root
                || cand.starts_with(&format!("{clean_root}/"))
                || cand.starts_with(&format!("{clean_root}\\"))
            {
                if project != fallback {
                    return Some(project.clone());
                }
                return None;
            }
        }
    }
    None
}

struct VisualSlot {
    mi: usize,
    pi: usize,
    mime: String,
    width: u32,
    height: u32,
    vision_tokens: usize,
    sha256_bytes: Vec<u8>,
    sha256_hex: String,
    mem_id: String,
    commit_key: String,
    caption: String,
}

fn neighbor_visual_caption(parts: &[Value], pi: usize) -> String {
    if pi > 0 {
        if let Some(t) = parts[pi - 1].get("text").and_then(Value::as_str) {
            let trimmed = t.trim();
            if !trimmed.is_empty() && !trimmed.starts_with("[folded:") {
                return sfoltire_core::truncate_chars(trimmed, 200).to_string();
            }
        }
    }
    String::new()
}

struct PruneContext<'a> {
    project: &'a str,
    query_text: &'a str,
    session: Option<&'a Session>,
    effective_model: Option<&'a str>,
    effective_upstream_url: String,
    effective_thinking_mode: ThinkingToggleMode,
    active_cfg: Arc<Config>,
    refold_cfg: sfoltire_core::RefoldConfig,
    reserve_output_tokens: usize,
    fixed_prefix_tokens: usize,
    tools_chars: usize,
    has_recall_tool: bool,
    last_is_tool_step: bool,
    last_is_real_user: bool,
    last_real_user_idx: Option<usize>,
}

#[derive(Default)]
struct TailNotes {
    user: Vec<String>,
    step: Vec<String>,
}

#[derive(Clone)]
struct AutoRecallTarget {
    mem_id: String,
    inline_raw: Option<String>,
    chunk_span: Option<(i32, i32)>,
}

struct PendingMutation {
    slot: Slot,
    replacement: String,
    mem_id: Option<String>,
    is_new_block: bool,
    is_monotonic: bool,
    saved_chars: usize,
    record: Option<FoldedRecord>,
    commit_key: Option<String>,
}

struct VisualMutation {
    mi: usize,
    pi: usize,
    stub: String,
    mem_id: String,
    is_new_block: bool,
    is_monotonic: bool,
    saved_chars: usize,
    record: FoldedRecord,
    commit_key: Option<String>,
}

#[derive(Default)]
struct PrunePlan {
    mutations: Vec<PendingMutation>,
    new_blocks: Vec<NewMemoryBlock>,
    visual_mutations: Vec<VisualMutation>,
    visual_new_blocks: Vec<NewMemoryBlock>,
    episode_plans: Vec<sfoltire_core::rollup::EpisodeBatchPlan>,
    physical_sweep_opened: bool,
    epoch_sweep_triggered: bool,
    effective_l_work: usize,
    kept_large_blocks: usize,
    pre_pruned_reasoning_chars: usize,
    recall_hints: Vec<String>,
    auto_recall_targets: Vec<AutoRecallTarget>,
}

/// Read-only estimate of `(fixed_prefix_tokens, tools_chars)` from `system`/`developer`
/// messages and `body.get("tools")`. Never mutates `tools` or `messages`.
fn estimate_fixed_prefix_and_tools(body: &Value) -> (usize, usize) {
    let mut sys_chars = 0usize;
    if let Some(msgs) = body.get("messages").and_then(|m| m.as_array()) {
        for m in msgs {
            if matches!(
                m.get("role").and_then(|r| r.as_str()),
                Some("system" | "developer")
            ) {
                sys_chars += estimate_json_chars(m);
            }
        }
    }
    let tools_chars = body.get("tools").map_or(0, estimate_json_chars);
    ((sys_chars.saturating_add(tools_chars)) / 3, tools_chars)
}

fn push_recall_hint(
    recall_hints: &mut Vec<String>,
    auto_recall_targets: &mut Vec<AutoRecallTarget>,
    hint: String,
    target: AutoRecallTarget,
    ctx: &PruneContext<'_>,
) {
    if !recall_hints.contains(&hint) {
        recall_hints.push(hint);
    }
    if !ctx.has_recall_tool
        && ctx.active_cfg.tail_recall_chars > 0
        && auto_recall_targets.len() < 2
        && !auto_recall_targets
            .iter()
            .any(|t| t.mem_id == target.mem_id)
    {
        auto_recall_targets.push(target);
    }
}

fn evaluate_drift_guards(edits: &[(Option<String>, String)], ref_slices: &[&str]) -> Vec<String> {
    let mut notes = Vec::new();
    for (path_opt, payload) in edits {
        if let Some(syntax_warn) = sfoltire_core::check_code_syntax(path_opt.as_deref(), payload) {
            notes.push(syntax_warn);
        }
    }
    if !ref_slices.is_empty() {
        for (_, payload) in edits {
            let drifts = sfoltire_core::detect_identifier_drift(ref_slices, payload, 3);
            if !drifts.is_empty() {
                notes.push(format!(
                    "[contract_guard: possible identifier drift in latest edit ({}) — verify exact field names]",
                    drifts.join("; ")
                ));
            }
        }
    }
    notes
}

fn strip_assistant_cot(
    map: &mut serde_json::Map<String, Value>,
    adapter: &dyn ReasoningAdapter,
) -> usize {
    let mut saved = 0usize;
    for field in ["reasoning_content", "reasoning"] {
        if let Some(removed) = map.remove(field) {
            if let Some(s) = removed.as_str() {
                saved += s.len();
            }
        }
    }
    let has_tools = map
        .get("tool_calls")
        .and_then(|c| c.as_array())
        .is_some_and(|a| !a.is_empty());
    let Some(raw_content) = map
        .get("content")
        .and_then(|v| v.as_str())
        .map(str::to_string)
    else {
        return saved;
    };
    let ex = adapter.extract(&raw_content);
    if ex.style == ReasoningStyle::None {
        return saved;
    }
    let new_body = if !ex.body.trim().is_empty() || has_tools {
        ex.body
    } else {
        sfoltire_core::adapters::collapse_reasoning(ex.reasoning.as_deref().unwrap_or(""), 240)
    };
    saved += raw_content.len().saturating_sub(new_body.len());
    map.insert("content".to_string(), Value::String(new_body));
    saved
}

fn collapse_kept_assistant_cot(
    map: &mut serde_json::Map<String, Value>,
    adapter: &dyn ReasoningAdapter,
    threshold: usize,
    collapse_target: usize,
) -> usize {
    let mut saved = 0usize;
    for field in ["reasoning_content", "reasoning"] {
        let Some(text) = map.get(field).and_then(|v| v.as_str()).map(str::to_string) else {
            continue;
        };
        if text.len() <= threshold {
            continue;
        }
        let collapsed = sfoltire_core::adapters::collapse_reasoning(&text, collapse_target);
        saved += text.len().saturating_sub(collapsed.len());
        map.insert(field.to_string(), Value::String(collapsed));
    }
    let Some(raw_content) = map
        .get("content")
        .and_then(|v| v.as_str())
        .map(str::to_string)
    else {
        return saved;
    };
    let ex = adapter.extract(&raw_content);
    if ex.style != ReasoningStyle::InlineTags {
        return saved;
    }
    let Some(ref r) = ex.reasoning else {
        return saved;
    };
    if r.len() <= threshold {
        return saved;
    }
    let collapsed = sfoltire_core::adapters::collapse_reasoning(r, collapse_target);
    let next_content = if ex.body.trim().is_empty() {
        format!("<think>{collapsed}</think>")
    } else {
        format!("<think>{collapsed}</think>\n{}", ex.body)
    };
    saved += raw_content.len().saturating_sub(next_content.len());
    map.insert("content".to_string(), Value::String(next_content));
    saved
}

/// Deterministic commit key (`cot:<sha16>`) for one assistant CoT message so
/// epoch sweeps can prune prior-epoch CoTs monotonically while leaving
/// active-epoch CoTs untouched below `H*`.
fn cot_commit_key(msg: &Value, adapter: &dyn ReasoningAdapter) -> String {
    let mut fp = String::new();
    for field in ["reasoning_content", "reasoning"] {
        if let Some(s) = msg.get(field).and_then(|v| v.as_str()) {
            fp.push_str(field);
            fp.push(':');
            fp.push_str(s);
            fp.push('\n');
        }
    }
    if let Some(c) = msg.get("content").and_then(|v| v.as_str()) {
        let ex = adapter.extract(c);
        if let Some(r) = ex.reasoning {
            fp.push_str("inline:");
            fp.push_str(&r);
            fp.push('\n');
        }
        fp.push_str("body:");
        fp.push_str(sfoltire_core::truncate_chars(&ex.body, 256));
    }
    if let Some(calls) = msg.get("tool_calls").and_then(|c| c.as_array()) {
        for call in calls {
            if let Some(id) = call.get("id").and_then(|v| v.as_str()) {
                fp.push_str("|tc:");
                fp.push_str(id);
            }
        }
    }
    let hash = FoldedBlock::content_hash(&fp);
    format!("cot:{}", &hash[..16.min(hash.len())])
}

fn collect_cot_indices(messages: &[Value], adapter: &dyn ReasoningAdapter) -> Vec<(usize, String)> {
    messages
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            m.get("role").and_then(|r| r.as_str()) == Some("assistant")
                && (["reasoning_content", "reasoning"].iter().any(|f| {
                    m.get(*f)
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| !s.trim().is_empty())
                }) || m
                    .get("content")
                    .and_then(|c| c.as_str())
                    .is_some_and(|s| adapter.extract(s).style != ReasoningStyle::None))
        })
        .map(|(mi, m)| (mi, cot_commit_key(m, adapter)))
        .collect()
}

/// Phase 1: Monotonic replay of already-committed `cot:<sha16>` keys (and
/// unconditional CoT stripping when `strip_reasoning` is enabled). Never
/// touches uncommitted active-epoch CoTs.
fn prune_committed_cot(
    messages: &mut [Value],
    adapter: &dyn ReasoningAdapter,
    ctx: &PruneContext<'_>,
    committed_mem_ids: &HashSet<String>,
) -> usize {
    let all_cot_indices = collect_cot_indices(messages, adapter);
    let mut saved = 0usize;
    for (mi, cot_key) in all_cot_indices {
        if !(ctx.active_cfg.strip_reasoning || committed_mem_ids.contains(&cot_key)) {
            continue;
        }
        if let Some(map) = messages.get_mut(mi).and_then(Value::as_object_mut) {
            saved += strip_assistant_cot(map, adapter);
        }
    }
    saved
}

fn calibrated_cpt_and_compat(ctx: &PruneContext<'_>) -> (usize, bool) {
    let telemetry_compatible = ctx.session.is_some_and(|s| {
        ctx.effective_model
            .map(|m| {
                if s.model == m {
                    return true;
                }
                let base_a = s.model.split(':').next().unwrap_or(&s.model);
                let base_b = m.split(':').next().unwrap_or(m);
                base_a == base_b
            })
            .unwrap_or(true)
    });
    let cpt = if telemetry_compatible {
        ctx.session
            .and_then(|s| {
                if s.last_prompt_chars > 400 && s.last_prompt_tokens > 100 {
                    Some(
                        ((s.last_prompt_chars as usize).saturating_mul(100)
                            / (s.last_prompt_tokens as usize))
                            .clamp(140, 550),
                    )
                } else {
                    None
                }
            })
            .unwrap_or(0)
    } else {
        0
    };
    (cpt, telemetry_compatible)
}

fn assistant_cot_chars(msg: &Value, adapter: &dyn ReasoningAdapter) -> usize {
    let mut chars = 0usize;
    for field in ["reasoning_content", "reasoning"] {
        if let Some(s) = msg.get(field).and_then(|v| v.as_str()) {
            chars += s.len();
        }
    }
    if let Some(c) = msg.get("content").and_then(|v| v.as_str()) {
        let ex = adapter.extract(c);
        if ex.style == ReasoningStyle::InlineTags {
            if let Some(r) = ex.reasoning {
                chars += r.len();
            }
        }
    }
    chars
}

fn estimate_reclaimable_cot_chars(
    messages: &[Value],
    adapter: &dyn ReasoningAdapter,
    committed_mem_ids: &HashSet<String>,
    keep_tail: usize,
) -> usize {
    let uncommitted: Vec<usize> = collect_cot_indices(messages, adapter)
        .into_iter()
        .filter(|(_, key)| !committed_mem_ids.contains(key))
        .map(|(mi, _)| mi)
        .collect();
    if uncommitted.len() <= keep_tail {
        return 0;
    }
    uncommitted[..uncommitted.len() - keep_tail]
        .iter()
        .filter_map(|&mi| messages.get(mi))
        .map(|m| assistant_cot_chars(m, adapter))
        .sum()
}

/// Phase 4.5: Active-epoch CoT pruning synchronized with the closed-form EOQ
/// `EpochPolicy` dynamic sweep threshold (`h_dyn`).
///
/// Between Epoch Sweeps (`!physical_sweep_opened && live_est_tokens <= h_dyn`),
/// active-epoch CoTs stay 100% untouched so upstream KV prefix hits climb
/// monotonically across turns instead of thrashing on high-baseline sessions.
fn prune_active_epoch_cot(
    messages: &mut [Value],
    adapter: &dyn ReasoningAdapter,
    ctx: &PruneContext<'_>,
    committed_mem_ids: &HashSet<String>,
    physical_sweep_opened: bool,
) -> (usize, Vec<String>) {
    const MAX_EMERGENCY_THINK_CHARS: usize = 16_000;

    if ctx.active_cfg.strip_reasoning {
        return (0, Vec::new());
    }
    let all_cot_indices = collect_cot_indices(messages, adapter);
    if all_cot_indices.is_empty() {
        return (0, Vec::new());
    }

    // Legacy mode: prefix preservation explicitly disabled, unknown upstream
    // window, or watermark gating disabled -> strip all but the newest 2 CoTs
    // and cap the kept ones (original v0.1.x semantics).
    let eoq_gated = ctx.active_cfg.preserve_prefix_below_watermark
        && ctx.refold_cfg.max_ctx_tokens > 0
        && ctx.refold_cfg.activate_pct > 0.0;
    if !eoq_gated {
        return prune_active_epoch_cot_legacy(messages, adapter, ctx, committed_mem_ids);
    }

    let (raw_cpt, _) = calibrated_cpt_and_compat(ctx);
    let cpt = if raw_cpt > 0 { raw_cpt } else { 355 };
    let keep_tail = ctx.refold_cfg.keep_recent.max(2);
    let live_chars = estimate_messages_prompt_chars(messages).saturating_add(ctx.tools_chars);
    let live_est_tokens = (live_chars.saturating_mul(100)) / cpt;
    let watermark_tokens = sfoltire_core::compute_watermark_tokens(
        ctx.refold_cfg.max_ctx_tokens,
        ctx.reserve_output_tokens,
        ctx.fixed_prefix_tokens,
        ctx.refold_cfg.activate_pct,
    );
    let low_watermark_tokens = sfoltire_core::compute_watermark_tokens(
        ctx.refold_cfg.max_ctx_tokens,
        ctx.reserve_output_tokens,
        ctx.fixed_prefix_tokens,
        ctx.refold_cfg.target_low_pct,
    );

    let reclaimable_cot_chars =
        estimate_reclaimable_cot_chars(messages, adapter, committed_mem_ids, keep_tail);
    let reclaimable_cot_tokens = (reclaimable_cot_chars.saturating_mul(100)) / cpt;
    let l_floor_tokens = live_est_tokens.saturating_sub(reclaimable_cot_tokens);
    let assistant_turns = messages
        .iter()
        .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("assistant"))
        .count()
        .max(1);
    let d_turn =
        (live_est_tokens.saturating_sub(ctx.fixed_prefix_tokens) / assistant_turns).max(256);
    let backend = sfoltire_core::BackendKind::infer_from_upstream(
        &ctx.effective_upstream_url,
        &format!("{:?}", ctx.effective_thinking_mode),
    );
    let base_l_work = low_watermark_tokens
        .saturating_sub(ctx.fixed_prefix_tokens)
        .max(1_024);
    let epoch_policy = sfoltire_core::EpochPolicy::compute(
        backend,
        ctx.refold_cfg.max_ctx_tokens,
        ctx.reserve_output_tokens,
        ctx.fixed_prefix_tokens,
        base_l_work,
        d_turn,
    );
    let h_dyn = epoch_policy.dynamic_sweep_threshold(
        watermark_tokens,
        low_watermark_tokens,
        l_floor_tokens,
        d_turn,
    );

    if !physical_sweep_opened && live_est_tokens <= h_dyn {
        return (0, Vec::new());
    }
    if physical_sweep_opened && low_watermark_tokens > 0 && live_est_tokens < low_watermark_tokens {
        return (0, Vec::new());
    }

    let tail_cot_keep: HashSet<usize> = all_cot_indices
        .iter()
        .filter(|(_, key)| !committed_mem_ids.contains(key))
        .rev()
        .take(keep_tail)
        .map(|(mi, _)| *mi)
        .collect();
    let emergency_pressure = epoch_policy.c_safe > 0
        && live_est_tokens
            > epoch_policy
                .c_safe
                .saturating_sub(d_turn.max(epoch_policy.align_quantum));

    let mut saved = 0usize;
    let mut newly_committed_cots = Vec::new();
    for (mi, cot_key) in all_cot_indices {
        let Some(map) = messages.get_mut(mi).and_then(Value::as_object_mut) else {
            continue;
        };
        if !tail_cot_keep.contains(&mi) {
            let stripped = strip_assistant_cot(map, adapter);
            saved += stripped;
            if stripped > 0 {
                newly_committed_cots.push(cot_key);
            }
            continue;
        }
        // Keep the latest `keep_tail` active CoTs 100% byte-identical across
        // normal sweeps (avoiding two-stage KV invalidation on recent assistant
        // turns); only collapse kept CoTs under true ceiling emergency pressure.
        if emergency_pressure {
            saved += collapse_kept_assistant_cot(map, adapter, MAX_EMERGENCY_THINK_CHARS, 2_400);
        }
    }
    (saved, newly_committed_cots)
}

/// Original v0.1.x active-epoch CoT pruning, used when EOQ prefix gating is
/// disabled (`preserve_prefix_below_watermark = false`, unknown `max_ctx`, or
/// `activate_pct = 0`).
fn prune_active_epoch_cot_legacy(
    messages: &mut [Value],
    adapter: &dyn ReasoningAdapter,
    ctx: &PruneContext<'_>,
    committed_mem_ids: &HashSet<String>,
) -> (usize, Vec<String>) {
    const MAX_ACTIVE_STEP_THINK_CHARS: usize = 12_000;
    const MAX_ANCHOR_THINK_CHARS: usize = 1_600;

    let all_cot_indices = collect_cot_indices(messages, adapter);
    let tail_cot_keep: HashSet<usize> = all_cot_indices
        .iter()
        .filter(|(_, key)| !committed_mem_ids.contains(key))
        .rev()
        .take(2)
        .map(|(mi, _)| *mi)
        .collect();

    let mut saved = 0usize;
    let mut newly_committed_cots = Vec::new();
    for (mi, cot_key) in all_cot_indices {
        let Some(map) = messages.get_mut(mi).and_then(Value::as_object_mut) else {
            continue;
        };
        if !tail_cot_keep.contains(&mi) {
            let stripped = strip_assistant_cot(map, adapter);
            saved += stripped;
            if stripped > 0 {
                newly_committed_cots.push(cot_key);
            }
            continue;
        }
        let is_active_step = ctx.last_real_user_idx.is_none_or(|lu| mi > lu);
        let (threshold, collapse_target) = if is_active_step {
            (MAX_ACTIVE_STEP_THINK_CHARS, 2_400)
        } else {
            (MAX_ANCHOR_THINK_CHARS, MAX_ANCHOR_THINK_CHARS)
        };
        saved += collapse_kept_assistant_cot(map, adapter, threshold, collapse_target);
    }
    (saved, newly_committed_cots)
}

#[allow(clippy::too_many_arguments)]
fn plan_text_refold(
    messages: &[Value],
    ctx: &PruneContext<'_>,
    links: &QueryLinks,
    committed_mem_ids: &HashSet<String>,
    visual_saved_chars: usize,
    ast_distances: &sfoltire_core::ast_eviction::AstDistanceMap,
    closed_subtask_paths: &HashSet<String>,
    pinned_reread_paths: &HashSet<String>,
    extra_reclaimable_cot_chars: usize,
    recent_soft_faults: usize,
) -> PrunePlan {
    let mut effective_refold_cfg = ctx.refold_cfg.clone();
    if recent_soft_faults >= 2 {
        effective_refold_cfg.keep_recent = effective_refold_cfg.keep_recent.saturating_add(1);
    }
    let (chars_per_token_x100, telemetry_compatible) = calibrated_cpt_and_compat(ctx);
    let cpt = if chars_per_token_x100 > 0 {
        chars_per_token_x100
    } else {
        355
    };
    let protected_tool_turns = effective_refold_cfg.keep_recent.max(2).saturating_mul(3);
    let tool_call_msg_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            m.get("role").and_then(|r| r.as_str()) == Some("assistant")
                && m.get("tool_calls")
                    .and_then(|c| c.as_array())
                    .is_some_and(|a| !a.is_empty())
        })
        .map(|(mi, _)| mi)
        .collect();
    let recent_tool_arg_cutoff = if tool_call_msg_indices.len() > protected_tool_turns {
        tool_call_msg_indices[tool_call_msg_indices.len() - protected_tool_turns]
    } else {
        usize::MAX
    };
    let emergency_exec_arg_chars =
        ((effective_refold_cfg.max_ctx_tokens.max(16_384) * cpt) / (100 * 6)).max(24_000);
    let total_messages_chars =
        estimate_messages_prompt_chars(messages).saturating_sub(visual_saved_chars);
    let mut inputs: Vec<RefoldInput> = Vec::new();
    let mut slots: Vec<Slot> = Vec::new();
    let mut tool_names: HashMap<String, String> = HashMap::new();
    let mut tool_paths: HashMap<String, String> = HashMap::new();

    for (mi, message) in messages.iter().enumerate() {
        let role = message.get("role").and_then(|r| r.as_str()).unwrap_or("");
        if role == "system" {
            continue;
        }

        if role == "assistant" {
            if let Some(calls) = message.get("tool_calls").and_then(|c| c.as_array()) {
                for (ci, call) in calls.iter().enumerate() {
                    let Some(name) = call.pointer("/function/name").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let id_opt = call.get("id").and_then(|v| v.as_str());
                    if let Some(id) = id_opt {
                        tool_names.insert(id.to_string(), name.to_string());
                    }

                    let (parsed_args, was_json_string) = match call.pointer("/function/arguments") {
                        Some(Value::String(raw)) => (
                            serde_json::from_str::<Value>(raw)
                                .ok()
                                .and_then(|v| v.as_object().cloned()),
                            true,
                        ),
                        Some(Value::Object(map)) => (Some(map.clone()), false),
                        _ => (None, false),
                    };

                    if let Some(arguments) = parsed_args {
                        let call_path =
                            ["path", "file_path", "file", "filename"]
                                .iter()
                                .find_map(|key| {
                                    arguments
                                        .get(*key)
                                        .and_then(|v| v.as_str())
                                        .map(str::to_string)
                                });
                        if let (Some(id), Some(ref path)) = (id_opt, &call_path) {
                            tool_paths.insert(id.to_string(), path.clone());
                        }

                        let arg_kind = tool_arg_kind(name);
                        let budget = arg_kind.inline_budget(&ctx.refold_cfg);
                        let mut keys: Vec<&String> = arguments.keys().collect();
                        keys.sort();
                        for key in keys {
                            if matches!(
                                key.as_str(),
                                "id" | "path"
                                    | "file_path"
                                    | "file"
                                    | "filename"
                                    | "mode"
                                    | "encoding"
                                    | "cwd"
                                    | "workdir"
                            ) {
                                continue;
                            }
                            if let Some(text) = arguments.get(key).and_then(|v| v.as_str()) {
                                if sfoltire_core::is_folded_stub(text)
                                    || mi >= recent_tool_arg_cutoff
                                {
                                    continue;
                                }
                                let is_exec_arg = matches!(
                                    key.as_str(),
                                    "code"
                                        | "script"
                                        | "command"
                                        | "cmd"
                                        | "query"
                                        | "pattern"
                                        | "regex"
                                );
                                let min_arg_chars = if is_exec_arg {
                                    emergency_exec_arg_chars
                                } else {
                                    budget
                                };
                                if text.len() > min_arg_chars {
                                    slots.push(Slot::ToolArg {
                                        msg_idx: mi,
                                        call_idx: ci,
                                        key: key.clone(),
                                        was_json_string,
                                    });
                                    inputs.push(RefoldInput {
                                        kind: arg_kind,
                                        content: text.to_string(),
                                        path: call_path.clone(),
                                        symbol: None,
                                        line_start: None,
                                        line_end: None,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        let kind = match role {
            "tool" => {
                let name = message
                    .get("tool_call_id")
                    .and_then(|v| v.as_str())
                    .and_then(|id| tool_names.get(id))
                    .map(String::as_str)
                    .or_else(|| message.get("name").and_then(|v| v.as_str()))
                    .unwrap_or("");
                if is_recall_memory_tool_name(name) {
                    continue;
                }
                tool_kind(name)
            }
            _ => BlockKind::Prose,
        };

        let tool_path = if role == "tool" {
            message
                .get("tool_call_id")
                .and_then(|v| v.as_str())
                .and_then(|id| tool_paths.get(id))
                .cloned()
        } else {
            None
        };

        match message.get("content") {
            Some(Value::String(s)) => {
                slots.push(Slot::Content(mi, usize::MAX));
                inputs.push(RefoldInput {
                    kind,
                    content: s.clone(),
                    path: tool_path.clone(),
                    symbol: None,
                    line_start: None,
                    line_end: None,
                });
            }
            Some(Value::Array(parts)) => {
                for (pi, part) in parts.iter().enumerate() {
                    if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
                        slots.push(Slot::Content(mi, pi));
                        inputs.push(RefoldInput {
                            kind,
                            content: text.to_string(),
                            path: tool_path.clone(),
                            symbol: None,
                            line_start: None,
                            line_end: None,
                        });
                    }
                }
            }
            _ => {}
        }
    }

    // Pre-resolve committed Near-Dup replays BEFORE `plan_refold_session` so
    // ReFold sees each collapsed slot's real compact stub size (never inflating
    // its token budget with raw bytes) and can NEVER overwrite a committed
    // `[DELTA ...]` / `[IDENTICAL ...]` prefix stub on a later epoch sweep.
    let mut committed_ndup: HashMap<String, String> = HashMap::new();
    for key in committed_mem_ids {
        if let Some(rest) = key.strip_prefix("ndup:") {
            if let Some((occ_k, base_id)) = rest.split_once('|') {
                committed_ndup.insert(occ_k.to_string(), base_id.to_string());
            }
        }
    }
    let mut pre_replayed_ndup: HashMap<usize, (String, String, usize)> = HashMap::new();
    if !committed_ndup.is_empty() {
        let mut occ_counts: HashMap<String, usize> = HashMap::new();
        let mut prev_by_id: HashMap<String, usize> = HashMap::new();
        for (slot_pos, inp) in inputs.iter().enumerate() {
            if !matches!(
                inp.kind,
                BlockKind::Tool | BlockKind::Bash | BlockKind::Read
            ) || inp.content.len() < sfoltire_core::neardup::MIN_NEARDUP_BYTES
            {
                continue;
            }
            let self_mem_id = FoldedBlock::mem_id_for_salted(&inp.content, ctx.project);
            let occ_n = occ_counts.entry(self_mem_id.clone()).or_insert(0);
            *occ_n += 1;
            let occ_key = format!("{self_mem_id}#{occ_n}");
            if let Some(base_mem_id) = committed_ndup.get(&occ_key) {
                if let Some(&base_pos) = prev_by_id.get(base_mem_id) {
                    if let Some(stub) = sfoltire_core::neardup::replay_near_duplicate_collapse(
                        &inputs[base_pos].content,
                        base_mem_id,
                        &inp.content,
                        inp.path.as_deref(),
                    ) {
                        pre_replayed_ndup
                            .insert(slot_pos, (self_mem_id.clone(), stub, inp.content.len()));
                    }
                }
            }
            prev_by_id.entry(self_mem_id).or_insert(slot_pos);
        }
    }

    let refold_inputs_owned: Option<Vec<RefoldInput>> = if pre_replayed_ndup.is_empty() {
        None
    } else {
        let mut cloned = inputs.clone();
        for (&pos, (_, stub, _)) in &pre_replayed_ndup {
            cloned[pos].content = stub.clone();
        }
        Some(cloned)
    };
    let refold_inputs: &[RefoldInput] = refold_inputs_owned.as_deref().unwrap_or(&inputs);
    let pre_ndup_saved: usize = pre_replayed_ndup
        .values()
        .map(|(_, stub, orig)| orig.saturating_sub(stub.len()))
        .sum();

    let total_input_chars: usize = refold_inputs.iter().map(|i| i.content.len()).sum();
    let base_prompt_chars = total_messages_chars
        .saturating_sub(pre_ndup_saved)
        .saturating_sub(total_input_chars)
        + ctx.tools_chars;

    let backend = sfoltire_core::BackendKind::infer_from_upstream(
        &ctx.effective_upstream_url,
        &format!("{:?}", ctx.effective_thinking_mode),
    );
    let cold_cache = telemetry_compatible
        && ctx.session.is_some_and(|s| {
            s.last_prompt_tokens > 4_096
                && s.last_cached_tokens == 0
                && (chrono::Utc::now() - s.updated_at).num_seconds() > 300
        });
    let extra_reclaimable_tokens = (extra_reclaimable_cot_chars.saturating_mul(100)) / cpt;
    let session_opts = RefoldSessionOptions {
        query: (!ctx.query_text.is_empty()).then_some(ctx.query_text),
        links,
        committed_mem_ids,
        base_prompt_chars,
        chars_per_token_x100,
        reserve_output_tokens: ctx.reserve_output_tokens,
        cold_cache,
        fixed_prefix_tokens: ctx.fixed_prefix_tokens,
        has_recall_tool: ctx.has_recall_tool,
        ast_distances: (!ast_distances.is_empty()).then_some(ast_distances),
        closed_subtask_paths: (!closed_subtask_paths.is_empty()).then_some(closed_subtask_paths),
        epoch_backend: Some(backend),
        extra_reclaimable_tokens,
        pinned_paths: (!pinned_reread_paths.is_empty()).then_some(pinned_reread_paths),
    };

    let input_occ_keys = compute_occurrence_keys(refold_inputs, &effective_refold_cfg);
    let decisions = plan_refold_session(refold_inputs, &effective_refold_cfg, &session_opts);
    let mut plan = PrunePlan::default();

    for (slot_pos, decision) in decisions.iter().enumerate() {
        if let Some((self_mem_id, stub, original_chars)) = pre_replayed_ndup.get(&slot_pos) {
            let saved_chars = original_chars.saturating_sub(stub.len());
            plan.mutations.push(PendingMutation {
                slot: slots[slot_pos].clone(),
                replacement: stub.clone(),
                mem_id: Some(self_mem_id.clone()),
                is_new_block: false,
                is_monotonic: true,
                saved_chars,
                record: Some(FoldedRecord {
                    mem_id: self_mem_id.clone(),
                    kind: inputs[slot_pos].kind.as_str().to_string(),
                    path: inputs[slot_pos].path.clone().unwrap_or_default(),
                    symbol: String::new(),
                    line_start: 0,
                    line_end: 0,
                    reason: "FoldedMonotonic".to_string(),
                    original_chars: *original_chars,
                    saved_chars,
                }),
                commit_key: None,
            });
            continue;
        }
        if decision.reason == FoldReason::KeptRecent {
            plan.kept_large_blocks += 1;
        }
        let Some(replacement) = &decision.replacement else {
            continue;
        };
        let original_chars = inputs[slot_pos].content.len();
        let saved_chars = original_chars.saturating_sub(replacement.len());

        if let Some(block) = &decision.block {
            let is_monotonic = decision.reason == FoldReason::FoldedMonotonic;
            let commit_key = input_occ_keys
                .get(slot_pos)
                .and_then(|k| k.clone())
                .unwrap_or_else(|| block.mem_id.clone());
            let new_commit = (!committed_mem_ids.contains(&commit_key)).then_some(commit_key);

            if decision.query_matched && plan.recall_hints.len() < 3 {
                let tool_suffix = if ctx.has_recall_tool {
                    " (call recall_memory if full detail is needed)"
                } else {
                    ""
                };
                let hint = if block.path.is_empty() {
                    format!(
                        "[recall_hint: relevant {} block -> {}{tool_suffix}]",
                        block.kind.as_str(),
                        block.mem_id
                    )
                } else {
                    format!(
                        "[recall_hint: relevant {} ({}) -> {}{tool_suffix}]",
                        block.kind.as_str(),
                        block.path,
                        block.mem_id
                    )
                };
                push_recall_hint(
                    &mut plan.recall_hints,
                    &mut plan.auto_recall_targets,
                    hint,
                    AutoRecallTarget {
                        mem_id: block.mem_id.clone(),
                        inline_raw: Some(block.raw_content.clone()),
                        chunk_span: None,
                    },
                    ctx,
                );
            }

            if !is_monotonic {
                let mut nb = NewMemoryBlock::from_folded(block, ctx.project);
                nb.session_id = ctx.session.map(|s| s.id);
                plan.new_blocks.push(nb);
            }

            plan.mutations.push(PendingMutation {
                slot: slots[slot_pos].clone(),
                replacement: replacement.clone(),
                mem_id: Some(block.mem_id.clone()),
                is_new_block: !is_monotonic,
                is_monotonic,
                saved_chars,
                record: Some(FoldedRecord {
                    mem_id: block.mem_id.clone(),
                    kind: block.kind.as_str().to_string(),
                    path: block.path.clone(),
                    symbol: block.symbol.clone(),
                    line_start: block.line_start,
                    line_end: block.line_end,
                    reason: format!("{:?}", decision.reason),
                    original_chars,
                    saved_chars,
                }),
                commit_key: new_commit,
            });
        } else if matches!(
            decision.reason,
            FoldReason::FoldedDuplicate | FoldReason::FoldedMonotonic
        ) {
            let is_monotonic = decision.reason == FoldReason::FoldedMonotonic;
            let id_opt = extract_mem_id(replacement);
            let mut commit_key_opt = None;
            let mut record_opt = None;
            if let Some(ref id) = id_opt {
                let commit_key = input_occ_keys
                    .get(slot_pos)
                    .and_then(|k| k.clone())
                    .unwrap_or_else(|| id.clone());
                if !committed_mem_ids.contains(&commit_key) {
                    commit_key_opt = Some(commit_key);
                }
                if decision.query_matched && plan.recall_hints.len() < 3 {
                    let tool_suffix = if ctx.has_recall_tool {
                        " (call recall_memory if full detail is needed)"
                    } else {
                        ""
                    };
                    let hint = format!(
                        "[recall_hint: relevant folded {} block -> {}{tool_suffix}]",
                        inputs[slot_pos].kind.as_str(),
                        id
                    );
                    push_recall_hint(
                        &mut plan.recall_hints,
                        &mut plan.auto_recall_targets,
                        hint,
                        AutoRecallTarget {
                            mem_id: id.clone(),
                            inline_raw: None,
                            chunk_span: None,
                        },
                        ctx,
                    );
                }
                record_opt = Some(FoldedRecord {
                    mem_id: id.clone(),
                    kind: inputs[slot_pos].kind.as_str().to_string(),
                    path: inputs[slot_pos].path.clone().unwrap_or_default(),
                    symbol: String::new(),
                    line_start: 0,
                    line_end: 0,
                    reason: format!("{:?}", decision.reason),
                    original_chars,
                    saved_chars,
                });
            }
            plan.mutations.push(PendingMutation {
                slot: slots[slot_pos].clone(),
                replacement: replacement.clone(),
                mem_id: id_opt,
                is_new_block: false,
                is_monotonic,
                saved_chars,
                record: record_opt,
                commit_key: commit_key_opt,
            });
        } else {
            plan.mutations.push(PendingMutation {
                slot: slots[slot_pos].clone(),
                replacement: replacement.clone(),
                mem_id: None,
                is_new_block: false,
                is_monotonic: false,
                saved_chars,
                record: None,
                commit_key: None,
            });
        }
    }

    // ── Tail-Only Near-Duplicate Diff Collapse (new tail admissions) ────────
    // Only newly admitted tail observations (after the latest assistant turn,
    // >= 1024 bytes) can initiate a new collapse against live observations of
    // the current epoch. Previously committed `ndup:<occ_key>|<base_mem_id>`
    // entries were already replayed monotonically above before ReFold.
    let last_assistant_idx = messages
        .iter()
        .rposition(|m| m.get("role").and_then(|r| r.as_str()) == Some("assistant"));
    let mut ndup_occ_counts: HashMap<String, usize> = HashMap::new();
    let mut live_bases: Vec<(String, Option<String>, usize)> = Vec::new();
    let mut all_prev_by_id: HashMap<String, usize> = HashMap::new();
    let mut planned_new_ids: HashSet<String> =
        plan.new_blocks.iter().map(|b| b.mem_id.clone()).collect();

    for (slot_pos, decision) in decisions.iter().enumerate() {
        let inp = &inputs[slot_pos];
        if !matches!(
            inp.kind,
            BlockKind::Tool | BlockKind::Bash | BlockKind::Read
        ) || inp.content.len() < sfoltire_core::neardup::MIN_NEARDUP_BYTES
        {
            continue;
        }
        let self_mem_id = FoldedBlock::mem_id_for_salted(&inp.content, ctx.project);
        let occ_n = ndup_occ_counts.entry(self_mem_id.clone()).or_insert(0);
        *occ_n += 1;
        let occ_key = format!("{self_mem_id}#{occ_n}");
        let msg_idx = match &slots[slot_pos] {
            Slot::Content(mi, _) => *mi,
            Slot::ToolArg { msg_idx, .. } => *msg_idx,
        };

        // Already replayed as Near-Dup or folded by ReFold: remember raw
        // content for base lookup, but do not double-mutate.
        if pre_replayed_ndup.contains_key(&slot_pos) || decision.replacement.is_some() {
            all_prev_by_id.entry(self_mem_id).or_insert(slot_pos);
            continue;
        }

        // Case B: Tail-only admission (strictly after the latest assistant turn).
        let is_tail_admission = last_assistant_idx.is_some_and(|la| msg_idx > la);
        if is_tail_admission && !live_bases.is_empty() {
            let bases_ref: Vec<sfoltire_core::neardup::NearDupBase<'_>> = live_bases
                .iter()
                .map(|(bid, bpath, bpos)| sfoltire_core::neardup::NearDupBase {
                    mem_id: bid.as_str(),
                    path: bpath.as_deref(),
                    raw: inputs[*bpos].content.as_str(),
                })
                .collect();
            if let Some(collapse) = sfoltire_core::neardup::try_collapse_near_duplicate(
                &inp.content,
                inp.path.as_deref(),
                &bases_ref,
            ) {
                let base_id = collapse.base_mem_id().to_string();
                let stub = collapse.stub().to_string();
                let original_chars = inp.content.len();
                let saved_chars = original_chars.saturating_sub(stub.len());

                // Persist-before-mutate: persist full raw_content of BOTH the
                // new observation and its live base so neither mem_id is orphan.
                if planned_new_ids.insert(self_mem_id.clone()) {
                    let fb = FoldedBlock {
                        mem_id: self_mem_id.clone(),
                        kind: inp.kind,
                        path: inp.path.clone().unwrap_or_default(),
                        symbol: inp.symbol.clone().unwrap_or_default(),
                        line_start: inp.line_start.unwrap_or(1),
                        line_end: inp
                            .line_end
                            .unwrap_or(inp.content.lines().count().max(1) as i32),
                        raw_content: inp.content.clone(),
                        summary: format!("Near-duplicate observation collapsed against {base_id}"),
                        kept_symbols: Vec::new(),
                        content_sha256: FoldedBlock::content_hash(&inp.content),
                    };
                    let mut nb = NewMemoryBlock::from_folded(&fb, ctx.project);
                    nb.session_id = ctx.session.map(|s| s.id);
                    plan.new_blocks.push(nb);
                }
                if let Some(&base_pos) = all_prev_by_id.get(&base_id) {
                    if planned_new_ids.insert(base_id.clone()) {
                        let base_inp = &inputs[base_pos];
                        let fb_base = FoldedBlock {
                            mem_id: base_id.clone(),
                            kind: base_inp.kind,
                            path: base_inp.path.clone().unwrap_or_default(),
                            symbol: base_inp.symbol.clone().unwrap_or_default(),
                            line_start: base_inp.line_start.unwrap_or(1),
                            line_end: base_inp
                                .line_end
                                .unwrap_or(base_inp.content.lines().count().max(1) as i32),
                            raw_content: base_inp.content.clone(),
                            summary: format!(
                                "Live base observation referenced by near-duplicate {self_mem_id}"
                            ),
                            kept_symbols: Vec::new(),
                            content_sha256: FoldedBlock::content_hash(&base_inp.content),
                        };
                        let mut nb_base = NewMemoryBlock::from_folded(&fb_base, ctx.project);
                        nb_base.session_id = ctx.session.map(|s| s.id);
                        plan.new_blocks.push(nb_base);
                    }
                }

                plan.mutations.push(PendingMutation {
                    slot: slots[slot_pos].clone(),
                    replacement: stub,
                    mem_id: Some(self_mem_id.clone()),
                    is_new_block: true,
                    is_monotonic: false,
                    saved_chars,
                    record: Some(FoldedRecord {
                        mem_id: self_mem_id.clone(),
                        kind: inp.kind.as_str().to_string(),
                        path: inp.path.clone().unwrap_or_default(),
                        symbol: String::new(),
                        line_start: 0,
                        line_end: 0,
                        reason: "FoldedNearDup".to_string(),
                        original_chars,
                        saved_chars,
                    }),
                    commit_key: Some(format!("ndup:{occ_key}|{base_id}")),
                });
                all_prev_by_id.entry(self_mem_id).or_insert(slot_pos);
                continue;
            }
        }

        // Uncollapsed live observation becomes an eligible base for later tail observations.
        all_prev_by_id
            .entry(self_mem_id.clone())
            .or_insert(slot_pos);
        live_bases.push((self_mem_id, inp.path.clone(), slot_pos));
    }

    // ── EpochPolicy & Pure-Chat Episodic Turn Rollup ────────────────────────
    let refold_saved_chars: usize = plan.mutations.iter().map(|m| m.saved_chars).sum();
    let post_refold_chars = total_messages_chars
        .saturating_sub(refold_saved_chars)
        .saturating_add(ctx.tools_chars);
    let post_refold_tokens = (post_refold_chars.saturating_mul(100)) / cpt;
    let pre_est_tokens = ((total_messages_chars + ctx.tools_chars).saturating_mul(100)) / cpt;
    let assistant_turns = messages
        .iter()
        .filter(|m| m.get("role").and_then(|r| r.as_str()) == Some("assistant"))
        .count()
        .max(1);
    let d_turn =
        (pre_est_tokens.saturating_sub(ctx.fixed_prefix_tokens) / assistant_turns).max(256);

    let base_l_work = sfoltire_core::compute_watermark_tokens(
        effective_refold_cfg.max_ctx_tokens,
        ctx.reserve_output_tokens,
        ctx.fixed_prefix_tokens,
        effective_refold_cfg.target_low_pct,
    )
    .saturating_sub(ctx.fixed_prefix_tokens)
    .max(2_048);
    let l_work = sfoltire_core::ast_eviction::compute_l_work_with_page_faults(
        base_l_work,
        recent_soft_faults,
    );
    let epoch_policy = sfoltire_core::EpochPolicy::compute(
        backend,
        effective_refold_cfg.max_ctx_tokens,
        ctx.reserve_output_tokens,
        ctx.fixed_prefix_tokens,
        l_work,
        d_turn,
    );
    plan.effective_l_work = epoch_policy.l_work;

    let mut swept_count = 0usize;
    let mut swept_saved_chars = 0usize;
    for m in &plan.mutations {
        if !m.is_monotonic
            && m.record.as_ref().is_some_and(|r| {
                !matches!(r.reason.as_str(), "FoldedAtAdmission" | "FoldedNearDup")
            })
        {
            swept_count += 1;
            swept_saved_chars += m.saved_chars;
        }
    }
    plan.physical_sweep_opened = swept_count > 0;
    let swept_saved_tokens = (swept_saved_chars.saturating_mul(100)) / cpt;
    let min_tombstone_tokens = if epoch_policy.c_safe > 0 {
        (epoch_policy.stride_tokens / 3)
            .max(epoch_policy.align_quantum)
            .min((epoch_policy.c_safe / 16).max(512))
    } else {
        2_048
    };
    if ctx.refold_cfg.max_ctx_tokens > 0
        && (swept_count >= effective_refold_cfg.stride.max(2)
            || (swept_count > 0 && swept_saved_tokens >= min_tombstone_tokens))
    {
        plan.epoch_sweep_triggered = true;
    }

    let has_committed_episodes = committed_mem_ids.iter().any(|k| k.starts_with("ep:"));
    let rollup_trigger = epoch_policy
        .h_star
        .max(sfoltire_core::compute_watermark_tokens(
            ctx.refold_cfg.max_ctx_tokens,
            ctx.reserve_output_tokens,
            ctx.fixed_prefix_tokens,
            0.75,
        ));
    let rollup_low = epoch_policy.l_min.min(rollup_trigger);
    if has_committed_episodes
        || (ctx.refold_cfg.max_ctx_tokens > 0
            && rollup_trigger > 0
            && post_refold_tokens > rollup_trigger)
    {
        let episodes = sfoltire_core::rollup::plan_episodic_rollup(
            messages,
            ctx.project,
            committed_mem_ids,
            post_refold_tokens,
            rollup_trigger,
            rollup_low,
            epoch_policy.c_safe,
            cpt,
        );
        for ep in &episodes {
            if !ep.is_monotonic {
                plan.physical_sweep_opened = true;
                plan.epoch_sweep_triggered = true;
                if planned_new_ids.insert(ep.mem_id.clone()) {
                    plan.new_blocks.push(NewMemoryBlock {
                        mem_id: ep.mem_id.clone(),
                        project: ctx.project.to_string(),
                        source_kind: "folded".to_string(),
                        path: ep.path.clone(),
                        symbol: format!("turns-{:04}-{:04}", ep.start_turn, ep.end_turn),
                        line_start: 1,
                        line_end: ep.raw_content.lines().count().max(1) as i32,
                        raw_content: ep.raw_content.clone(),
                        folded_summary: ep.summary.clone(),
                        content_sha256: hex::decode(&ep.content_sha256_hex).unwrap_or_default(),
                        embedding: None,
                        priority: 0.5,
                        session_id: ctx.session.map(|s| s.id),
                    });
                }
            }
        }
        plan.episode_plans = episodes;
    }

    plan
}

fn apply_prune_plan(
    messages: &mut Vec<Value>,
    plan: &PrunePlan,
    new_block_ids: &HashSet<String>,
    new_blocks_persisted: bool,
) -> (PruneOutcome, Vec<String>) {
    let mut outcome = PruneOutcome {
        saved_chars: plan.pre_pruned_reasoning_chars,
        kept_large_blocks: plan.kept_large_blocks,
        folded: Vec::new(),
        effective_l_work: plan.effective_l_work,
    };
    let mut newly_committed: Vec<String> = Vec::new();

    for vm in &plan.visual_mutations {
        let depends_on_new =
            !vm.is_monotonic && (vm.is_new_block || new_block_ids.contains(&vm.mem_id));
        if depends_on_new && !new_blocks_persisted {
            continue;
        }
        if let Some(parts) = messages
            .get_mut(vm.mi)
            .and_then(|m| m.get_mut("content"))
            .and_then(|c| c.as_array_mut())
        {
            if let Some(part) = parts.get_mut(vm.pi) {
                *part = serde_json::json!({
                    "type": "text",
                    "text": vm.stub,
                });
            }
        }
        outcome.saved_chars += vm.saved_chars;
        outcome.folded.push(vm.record.clone());
        if let Some(ref ck) = vm.commit_key {
            if !newly_committed.contains(ck) {
                newly_committed.push(ck.clone());
            }
        }
    }

    for m in &plan.mutations {
        let depends_on_new = !m.is_monotonic
            && (m.is_new_block
                || m.mem_id
                    .as_deref()
                    .is_some_and(|id| new_block_ids.contains(id)));
        if depends_on_new && !new_blocks_persisted {
            continue;
        }
        apply_slot_mutation(messages, &m.slot, &m.replacement);
        outcome.saved_chars += m.saved_chars;
        if let Some(ref rec) = m.record {
            outcome.folded.push(rec.clone());
        }
        if let Some(ref ck) = m.commit_key {
            if !newly_committed.contains(ck) {
                newly_committed.push(ck.clone());
            }
        }
    }

    // Apply episodic turn rollups last (splicing `messages` changes indices).
    // Respect persist-before-mutate: skip non-monotonic episodes if DB insert failed.
    if !plan.episode_plans.is_empty() {
        let mut safe_episodes = Vec::with_capacity(plan.episode_plans.len());
        for ep in &plan.episode_plans {
            if !ep.is_monotonic && !new_blocks_persisted {
                continue;
            }
            safe_episodes.push(ep.clone());
            outcome.saved_chars += ep.saved_chars;
            outcome.folded.push(FoldedRecord {
                mem_id: ep.mem_id.clone(),
                kind: "folded".to_string(),
                path: ep.path.clone(),
                symbol: format!("turns-{:04}-{:04}", ep.start_turn, ep.end_turn),
                line_start: 1,
                line_end: ep.raw_content.lines().count().max(1) as i32,
                reason: if ep.is_monotonic {
                    "FoldedMonotonic".to_string()
                } else {
                    "FoldedEpisode".to_string()
                },
                original_chars: ep.raw_content.len(),
                saved_chars: ep.saved_chars,
            });
            if !ep.is_monotonic && !newly_committed.contains(&ep.commit_key) {
                newly_committed.push(ep.commit_key.clone());
            }
        }
        if !safe_episodes.is_empty() {
            sfoltire_core::rollup::apply_episodic_rollup_plans(messages, &safe_episodes);
        }
    }

    (outcome, newly_committed)
}

fn apply_slot_mutation(messages: &mut [Value], slot: &Slot, replacement: &str) {
    match slot {
        Slot::Content(mi, pi) => {
            let Some(message) = messages.get_mut(*mi) else {
                return;
            };
            if *pi == usize::MAX {
                message["content"] = Value::String(replacement.to_string());
            } else if let Some(parts) = message.get_mut("content").and_then(|c| c.as_array_mut()) {
                if let Some(part) = parts.get_mut(*pi) {
                    part["text"] = Value::String(replacement.to_string());
                }
            }
        }
        Slot::ToolArg {
            msg_idx,
            call_idx,
            key,
            was_json_string,
        } => {
            let Some(func) = messages
                .get_mut(*msg_idx)
                .and_then(|m| m.get_mut("tool_calls"))
                .and_then(|c| c.as_array_mut())
                .and_then(|calls| calls.get_mut(*call_idx))
                .and_then(|call| call.get_mut("function"))
            else {
                return;
            };
            let mut map_opt = match func.get("arguments") {
                Some(Value::String(raw)) => serde_json::from_str::<Value>(raw)
                    .ok()
                    .and_then(|v| v.as_object().cloned()),
                Some(Value::Object(m)) => Some(m.clone()),
                _ => None,
            };
            if let Some(ref mut map) = map_opt {
                map.insert(key.clone(), Value::String(replacement.to_string()));
                if *was_json_string {
                    if let Ok(serialized) = serde_json::to_string(map) {
                        func["arguments"] = Value::String(serialized);
                    }
                } else {
                    func["arguments"] = Value::Object(map.clone());
                }
            }
        }
    }
}

fn plan_historical_visual_parts(
    messages: &[Value],
    ctx: &PruneContext<'_>,
) -> (Vec<VisualMutation>, Vec<NewMemoryBlock>) {
    let keep_recent_visuals = ctx.active_cfg.keep_recent_visuals;
    if keep_recent_visuals == 0 {
        return (Vec::new(), Vec::new());
    }
    use sha2::{Digest, Sha256};

    let committed_mem_ids: HashSet<String> = ctx
        .session
        .map(|s| s.folded_mem_ids.iter().cloned().collect())
        .unwrap_or_default();

    let mut slots: Vec<VisualSlot> = Vec::new();
    let mut occ_counts: HashMap<String, usize> = HashMap::new();
    for (mi, msg) in messages.iter().enumerate() {
        if msg.get("role").and_then(|r| r.as_str()) == Some("system") {
            continue;
        }
        let Some(parts) = msg.get("content").and_then(|c| c.as_array()) else {
            continue;
        };
        for (pi, part) in parts.iter().enumerate() {
            if part.get("type").and_then(Value::as_str) != Some("image_url") {
                continue;
            }
            let Some(url) = part.pointer("/image_url/url").and_then(Value::as_str) else {
                continue;
            };
            if !url.starts_with("data:image/") {
                continue;
            }
            let info = crate::media::inspect_data_url_image(url);
            let (width, height, mime) = match info {
                Some(i) => (i.width, i.height, i.mime.to_string()),
                None => (0, 0, "image/*".to_string()),
            };
            let vision_tokens = if width > 0 && height > 0 {
                crate::media::estimate_qwen_vision_tokens(width, height)
            } else {
                crate::media::estimate_data_url_vision_tokens(url)
            };
            let digest = Sha256::digest(url.as_bytes());
            let sha256_bytes = digest.to_vec();
            let sha256_hex = hex::encode(&sha256_bytes);
            let mem_id = sfoltire_core::FoldedBlock::mem_id_for_salted(
                &format!("media:{sha256_hex}"),
                ctx.project,
            );
            let occ = *occ_counts.get(&mem_id).unwrap_or(&0);
            occ_counts.insert(mem_id.clone(), occ + 1);
            let commit_key = sfoltire_core::refold::committed_occurrence_key(&mem_id, occ);
            slots.push(VisualSlot {
                mi,
                pi,
                mime,
                width,
                height,
                vision_tokens,
                sha256_bytes,
                sha256_hex,
                mem_id,
                commit_key,
                caption: neighbor_visual_caption(parts, pi),
            });
        }
    }

    if slots.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let eligible_indices: Vec<usize> = slots
        .iter()
        .enumerate()
        .filter(|(_, s)| ctx.last_real_user_idx.is_none_or(|lu| s.mi != lu))
        .map(|(i, _)| i)
        .collect();
    let protected_tail: HashSet<usize> = eligible_indices
        .iter()
        .rev()
        .take(keep_recent_visuals)
        .copied()
        .collect();

    let total_visual_tokens: usize = slots.iter().map(|s| s.vision_tokens).sum();
    let visual_ceiling = if ctx.refold_cfg.max_ctx_tokens > 0 {
        (ctx.refold_cfg.max_ctx_tokens / 6).max(3_600)
    } else {
        6_000
    };
    let est_prompt_tokens = (estimate_messages_prompt_chars(messages) + ctx.tools_chars) / 3;
    let watermark_tokens = sfoltire_core::compute_watermark_tokens(
        ctx.refold_cfg.max_ctx_tokens,
        ctx.reserve_output_tokens,
        ctx.fixed_prefix_tokens,
        ctx.refold_cfg.activate_pct,
    );
    let watermark_hit = ctx.refold_cfg.max_ctx_tokens > 0
        && ctx.refold_cfg.activate_pct > 0.0
        && est_prompt_tokens >= watermark_tokens;
    let fold_epoch_open = eligible_indices.len() > keep_recent_visuals
        && (total_visual_tokens > visual_ceiling
            || eligible_indices.len() >= keep_recent_visuals + ctx.refold_cfg.stride.max(2)
            || watermark_hit);

    let mut mutations = Vec::new();
    let mut new_blocks = Vec::new();
    let mut seen_new_commits: HashSet<String> = HashSet::new();

    for (idx, slot) in slots.iter().enumerate() {
        if ctx.last_real_user_idx == Some(slot.mi) {
            continue;
        }
        let already_committed = committed_mem_ids.contains(&slot.commit_key);
        if !already_committed && (!fold_epoch_open || protected_tail.contains(&idx)) {
            continue;
        }
        let dims_label = if slot.width > 0 && slot.height > 0 {
            format!("{}x{}", slot.width, slot.height)
        } else {
            "unknown".to_string()
        };
        let stub = format!(
            "[folded:image {} {} (~{} vision tok) sha256={} -> {}]",
            slot.mime,
            dims_label,
            slot.vision_tokens,
            &slot.sha256_hex[..12],
            slot.mem_id
        );
        let orig_equiv_chars = slot.vision_tokens.saturating_mul(3);
        let saved = orig_equiv_chars.saturating_sub(stub.len());
        let reason = if already_committed {
            "FoldedMonotonic"
        } else {
            "FoldedHistory"
        };
        let record = FoldedRecord {
            mem_id: slot.mem_id.clone(),
            kind: "media".to_string(),
            path: format!("media/{}", slot.mime),
            symbol: dims_label.clone(),
            line_start: 0,
            line_end: 0,
            reason: reason.to_string(),
            original_chars: orig_equiv_chars,
            saved_chars: saved,
        };

        let mut commit_key = None;
        let is_new_block = !already_committed && seen_new_commits.insert(slot.commit_key.clone());
        if is_new_block {
            commit_key = Some(slot.commit_key.clone());
            let meta_raw = if slot.caption.is_empty() {
                format!(
                    "media attachment {} ({}, ~{} vision tokens, sha256={})",
                    slot.mime, dims_label, slot.vision_tokens, slot.sha256_hex
                )
            } else {
                format!(
                    "media attachment {} ({}, ~{} vision tokens, sha256={})\ncontext: {}",
                    slot.mime, dims_label, slot.vision_tokens, slot.sha256_hex, slot.caption
                )
            };
            new_blocks.push(NewMemoryBlock {
                mem_id: slot.mem_id.clone(),
                project: ctx.project.to_string(),
                source_kind: "folded".to_string(),
                path: format!("media/{}", slot.mime),
                symbol: dims_label,
                line_start: 0,
                line_end: 0,
                raw_content: meta_raw,
                folded_summary: format!(
                    "{} {} (~{} vision tok)",
                    slot.mime,
                    if slot.width > 0 {
                        format!("{}x{}", slot.width, slot.height)
                    } else {
                        "image".to_string()
                    },
                    slot.vision_tokens
                ),
                content_sha256: slot.sha256_bytes.clone(),
                embedding: None,
                priority: 0.25,
                session_id: ctx.session.map(|s| s.id),
            });
        }

        mutations.push(VisualMutation {
            mi: slot.mi,
            pi: slot.pi,
            stub,
            mem_id: slot.mem_id.clone(),
            is_new_block,
            is_monotonic: already_committed,
            saved_chars: saved,
            record,
            commit_key,
        });
    }

    (mutations, new_blocks)
}

fn raw_mem_ids_from_committed(committed: &HashSet<String>, extra: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for key in committed.iter().chain(extra.iter()) {
        if let Some(rest) = key.strip_prefix("ep:") {
            let raw = rest.trim();
            if raw.starts_with("mem:") && seen.insert(raw.to_string()) {
                out.push(raw.to_string());
            }
            continue;
        }
        if let Some(rest) = key.strip_prefix("ndup:") {
            for part in rest.split('|') {
                let raw = part.split('#').next().unwrap_or(part).trim();
                if raw.starts_with("mem:") && seen.insert(raw.to_string()) {
                    out.push(raw.to_string());
                }
            }
            continue;
        }
        let raw = key.split('#').next().unwrap_or(key).trim();
        if raw.starts_with("mem:") && seen.insert(raw.to_string()) {
            out.push(raw.to_string());
        }
    }
    out
}

/// Extract `(path, written_code_or_patch)` from the most recent assistant
/// `write`/`edit`/`create`/`patch` tool calls right before trailing `tool`
/// outputs so deterministic syntax & identifier-drift checks can flag errors early.
fn latest_edit_payloads(messages: &[Value]) -> Vec<(Option<String>, String)> {
    let Some(last_assistant) = messages
        .iter()
        .rev()
        .skip_while(|m| m.get("role").and_then(|r| r.as_str()) == Some("tool"))
        .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("assistant"))
    else {
        return Vec::new();
    };
    let Some(calls) = last_assistant.get("tool_calls").and_then(|c| c.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for call in calls {
        let name = call
            .pointer("/function/name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !["write", "edit", "create", "patch", "replace", "save"]
            .iter()
            .any(|k| name.contains(k))
        {
            continue;
        }
        let args = match call.pointer("/function/arguments") {
            Some(Value::String(raw)) => serde_json::from_str::<Value>(raw).ok(),
            Some(v @ Value::Object(_)) => Some(v.clone()),
            _ => None,
        };
        let Some(map) = args.as_ref().and_then(|v| v.as_object()) else {
            continue;
        };
        let path = ["path", "file_path", "file", "filename"]
            .iter()
            .find_map(|k| map.get(*k).and_then(|v| v.as_str()))
            .map(str::to_string);
        for field in ["content", "newText", "new_text", "new_str", "code", "text"] {
            if let Some(payload) = map.get(field).and_then(|v| v.as_str()) {
                if !payload.trim().is_empty() && !payload.starts_with("[folded:") {
                    out.push((path.clone(), payload.to_string()));
                }
            }
        }
    }
    out
}

/// Merge newly folded records into an existing user turn's `folded_blocks`,
/// deduplicating by `mem_id` so multi-step tool loops never bloat or double-count.
pub fn merge_folded_records(existing: Option<&Value>, incoming: &[FoldedRecord]) -> Option<Value> {
    if incoming.is_empty() {
        return existing.cloned();
    }
    let mut merged: Vec<FoldedRecord> = existing
        .and_then(|v| serde_json::from_value::<Vec<FoldedRecord>>(v.clone()).ok())
        .unwrap_or_default();
    let mut idx_by_id: HashMap<String, usize> = merged
        .iter()
        .enumerate()
        .map(|(i, rec)| (rec.mem_id.clone(), i))
        .collect();
    for rec in incoming {
        if let Some(&pos) = idx_by_id.get(&rec.mem_id) {
            let cur = &mut merged[pos];
            cur.saved_chars = cur.saved_chars.max(rec.saved_chars);
            cur.original_chars = cur.original_chars.max(rec.original_chars);
            if cur.path.is_empty() && !rec.path.is_empty() {
                cur.path = rec.path.clone();
            }
        } else {
            idx_by_id.insert(rec.mem_id.clone(), merged.len());
            merged.push(rec.clone());
        }
    }
    serde_json::to_value(merged).ok()
}

/// Returns true when `name` refers to `recall_memory` or one of its namespaced
/// MCP variants (`mcp__sfoltire__recall_memory`, `sfoltire_recall_memory`,
/// `sfoltire-recall-memory`, `sfoltire.recall_memory`, etc.). Generic wrappers
/// like `codemode` intentionally return `false`.
pub(crate) fn is_recall_memory_tool_name(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "recall_memory" || lower == "recall-memory" {
        return true;
    }
    for sep in ["__", "_", "-", ".", "/", ":"] {
        if lower.ends_with(&format!("{sep}recall_memory"))
            || lower.ends_with(&format!("{sep}recall-memory"))
        {
            return true;
        }
    }
    false
}

/// Calibrate Rama B session semantic recall over distinct collapsed `block_id`
/// matches (`max-chunk` already collapsed per block by SQL).
///
/// Thresholds by `EmbedModelFamily`:
/// * `InstructQueryOnly`: `0.46` with `n >= 4` + `sim >= median + 0.06`, else `0.48` (`n < 4`).
/// * `NomicAsymmetric` / `E5Asymmetric`: `0.52` with `n >= 4` + `sim >= median + 0.06`, else `0.54` (`n < 4`).
/// * `Symmetric`: `0.58`.
/// * Explicit `override_min_sim` (`SFOLTIRE_SEMANTIC_RECALL_MIN_SIM`): overrides the family gate directly.
pub(crate) fn filter_session_semantic_matches(
    candidates: Vec<store::SessionSemanticMatch>,
    family: crate::embed::EmbedModelFamily,
    override_min_sim: Option<f64>,
    limit: usize,
) -> Vec<store::SessionSemanticMatch> {
    let session_blocks = candidates.len();
    if session_blocks == 0 || limit == 0 {
        tracing::debug!(
            session_blocks,
            top1 = 0.0f64,
            median = 0.0f64,
            min_floor = override_min_sim.unwrap_or(0.0),
            accepted = 0usize,
            family = family.as_str(),
            "session semantic recall gate evaluated"
        );
        return Vec::new();
    }

    let mut sims: Vec<f64> = candidates.iter().map(|c| c.sim).collect();
    sims.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = if session_blocks % 2 == 1 {
        sims[session_blocks / 2]
    } else {
        (sims[session_blocks / 2 - 1] + sims[session_blocks / 2]) / 2.0
    };
    let top1 = candidates[0].sim;

    let (min_floor, require_margin) = if let Some(ov) = override_min_sim.filter(|v| v.is_finite()) {
        (ov.clamp(0.0, 1.0), false)
    } else {
        match family {
            crate::embed::EmbedModelFamily::InstructQueryOnly => {
                if session_blocks >= 4 {
                    (0.46, true)
                } else {
                    (0.48, false)
                }
            }
            crate::embed::EmbedModelFamily::NomicAsymmetric
            | crate::embed::EmbedModelFamily::E5Asymmetric => {
                if session_blocks >= 4 {
                    (0.52, true)
                } else {
                    (0.54, false)
                }
            }
            crate::embed::EmbedModelFamily::Symmetric => (0.58, false),
        }
    };

    const RELATIVE_MARGIN: f64 = 0.06;
    let accepted: Vec<store::SessionSemanticMatch> = candidates
        .into_iter()
        .filter(|c| c.sim >= min_floor && (!require_margin || c.sim >= median + RELATIVE_MARGIN))
        .take(limit)
        .collect();

    tracing::debug!(
        session_blocks,
        top1,
        median,
        min_floor,
        accepted = accepted.len(),
        family = family.as_str(),
        "session semantic recall gate evaluated"
    );
    accepted
}

fn body_has_recall_tool(body: &Value) -> bool {
    let Some(tools) = body.get("tools").and_then(|t| t.as_array()) else {
        return false;
    };
    tools.iter().any(|tool| {
        let name = tool
            .pointer("/function/name")
            .and_then(|v| v.as_str())
            .or_else(|| tool.get("name").and_then(|v| v.as_str()))
            .unwrap_or("");
        name.contains("recall_memory")
    })
}

fn compute_occurrence_keys(
    inputs: &[RefoldInput],
    cfg: &sfoltire_core::refold::RefoldConfig,
) -> Vec<Option<String>> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::with_capacity(inputs.len());
    for inp in inputs {
        if inp.content.starts_with("[folded:") {
            out.push(None);
            continue;
        }
        let budget = inp.kind.inline_budget(cfg);
        let admission_eligible = cfg.admission_crush_chars > 0
            && inp.content.len() > cfg.admission_crush_chars
            && (inp.kind == BlockKind::Bash
                || (inp.kind == BlockKind::Tool
                    && inp.content.trim_start().starts_with('[')
                    && sfoltire_core::summarize_json_array(
                        &sfoltire_core::canonicalize_terminal(&inp.content),
                        cfg.summary_chars,
                    )
                    .is_some()));
        if !admission_eligible && inp.content.len() <= budget {
            out.push(None);
            continue;
        }
        let canonical = sfoltire_core::canonical::canonicalize_terminal(&inp.content);
        let mem_id = sfoltire_core::FoldedBlock::mem_id_for_salted(&canonical, &cfg.salt);
        let occ = *counts.get(&mem_id).unwrap_or(&0);
        counts.insert(mem_id.clone(), occ + 1);
        out.push(Some(sfoltire_core::refold::committed_occurrence_key(
            &mem_id, occ,
        )));
    }
    out
}

fn is_cjk_char(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF)
}

fn is_query_stopword(term: &str) -> bool {
    matches!(
        term,
        // English high-frequency functional stopwords (>= 3 chars)
        "the" | "and" | "for" | "are" | "but" | "not" | "you" | "all" | "can" | "had"
            | "her" | "was" | "one" | "our" | "out" | "has" | "his" | "how" | "its"
            | "may" | "now" | "see" | "she" | "two" | "way" | "who" | "did" | "him"
            | "old" | "too" | "any" | "been" | "from" | "have" | "into" | "more"
            | "most" | "much" | "must" | "only" | "over" | "said" | "same" | "some"
            | "such" | "than" | "that" | "them" | "then" | "they" | "this" | "very"
            | "what" | "when" | "will" | "with" | "does" | "were" | "your" | "about"
            | "after" | "again" | "being" | "could" | "every" | "first" | "other"
            | "shall" | "since" | "still" | "their" | "there" | "these" | "thing"
            | "think" | "those" | "under" | "where" | "which" | "while" | "would"
            | "should" | "through" | "between" | "because" | "before" | "during"
            | "without"
            // Spanish high-frequency functional stopwords (>= 3 chars)
            | "que" | "los" | "las" | "del" | "por" | "con" | "una" | "uno" | "unos"
            | "unas" | "para" | "como" | "cómo" | "pero" | "más" | "mas" | "este"
            | "esta" | "está" | "esto" | "estos" | "estas" | "ese" | "esa" | "eso"
            | "esos" | "esas" | "son" | "fue" | "era" | "ser" | "hay" | "sin"
            | "sobre" | "entre" | "desde" | "hasta" | "donde" | "dónde" | "cuando"
            | "cuándo" | "quien" | "quién" | "cual" | "cuál" | "cuales" | "cuáles"
            | "todo" | "toda" | "todos" | "todas" | "otro" | "otra" | "otros"
            | "otras" | "muy" | "también" | "tambien" | "porque" | "solo" | "sólo"
            | "tiene" | "tienen" | "hacer" | "puede" | "pueden" | "había" | "habia"
            | "están" | "estan"
    )
}

fn extract_raw_query_terms_utf8(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for part in query.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-') {
        let low = part.trim().to_lowercase();
        if low.is_empty() {
            continue;
        }
        let has_cjk = low.chars().any(is_cjk_char);
        if has_cjk {
            let chars: Vec<char> = low.chars().filter(|c| is_cjk_char(*c)).collect();
            if chars.len() >= 2 {
                for win in chars.windows(2) {
                    let bg: String = win.iter().collect();
                    if seen.insert(bg.clone()) {
                        out.push(bg);
                    }
                }
            } else if seen.insert(low.clone()) {
                out.push(low);
            }
        } else if low.chars().count() >= 3 && seen.insert(low.clone()) {
            out.push(low);
        }
    }
    out
}

/// Extract significant query terms with EN/ES stopwords removed (no fallback).
/// Used by disjunctive FTS fallback to require `>= 3` content-bearing terms.
pub(crate) fn extract_query_terms_filtered(query: &str) -> Vec<String> {
    extract_raw_query_terms_utf8(query)
        .into_iter()
        .filter(|t| !is_query_stopword(t))
        .collect()
}

fn extract_query_terms_utf8(query: &str) -> Vec<String> {
    let raw = extract_raw_query_terms_utf8(query);
    let filtered: Vec<String> = raw
        .iter()
        .filter(|t| !is_query_stopword(t))
        .cloned()
        .collect();
    if filtered.is_empty() {
        raw
    } else {
        filtered
    }
}

#[cfg(test)]
pub(crate) fn extract_relevant_snippet(raw: &str, query: &str, max_chars: usize) -> String {
    extract_relevant_snippet_with_span(raw, query, max_chars, None)
}

/// Extract a query- and span-aware snippet from `raw` within `max_chars`.
///
/// When `preferred_span` (`Some((line_start_1based, line_end_1based))` relative
/// to `raw`) is provided from a winning vector sub-chunk, those lines (and their
/// `±1` neighbours when budget permits) are reserved FIRST so non-literal vector
/// hits (`fts_score == 0`) still surface the exact needle paragraph instead of
/// falling back to the head of the file.
pub(crate) fn extract_relevant_snippet_with_span(
    raw: &str,
    query: &str,
    max_chars: usize,
    preferred_span: Option<(usize, usize)>,
) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let tokens = extract_query_terms_utf8(query);
    let lines: Vec<&str> = raw.lines().collect();
    if lines.is_empty() {
        return String::new();
    }
    let lowered: Vec<String> = lines.iter().map(|l| l.to_lowercase()).collect();
    let df: Vec<usize> = tokens
        .iter()
        .map(|tok| lowered.iter().filter(|l| l.contains(tok.as_str())).count())
        .collect();

    let mut line_scores: Vec<f64> = vec![0.0; lines.len()];
    let mut scored: Vec<(f64, usize)> = Vec::new();
    for (idx, low) in lowered.iter().enumerate() {
        let mut score = 0.0f64;
        for (ti, tok) in tokens.iter().enumerate() {
            if low.contains(tok.as_str()) {
                score += 10.0 / (1.0 + (df[ti] as f64) * 0.25);
            }
        }
        if sfoltire_core::is_error_signal_line(low.trim_start()) {
            score += 6.0;
        } else {
            let lt = low.trim_start();
            if lt.starts_with("pub fn ")
                || lt.starts_with("fn ")
                || lt.starts_with("def ")
                || lt.starts_with("class ")
                || lt.starts_with("struct ")
            {
                score += 1.2;
            }
        }
        line_scores[idx] = score;
        if score > 0.0 {
            scored.push((score, idx));
        }
    }
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.cmp(&b.1))
    });

    if scored.is_empty() && preferred_span.is_none() {
        return sfoltire_core::truncate_chars(raw.trim(), max_chars).to_string();
    }

    // Reserve budget for the winning sub-chunk span FIRST (if present), then
    // highest-scoring lexical centers, so noisy early lines never crowd out a
    // deep needle or FATAL line when `max_chars` is tight.
    // Value is an optional per-line char cap used to prevent a single oversized
    // unmatched prose paragraph inside a multi-line span from starving later
    // lines (such as a needle on the final line of the span).
    let mut selected_lines: std::collections::BTreeMap<usize, Option<usize>> =
        std::collections::BTreeMap::new();
    let mut used_chars = 0usize;

    let try_insert_line = |k: usize,
                           force_if_empty: bool,
                           line_cap: Option<usize>,
                           selected: &mut std::collections::BTreeMap<usize, Option<usize>>,
                           used: &mut usize|
     -> bool {
        if k >= lines.len() || selected.contains_key(&k) {
            return false;
        }
        let line = lines[k].trim_end();
        if line.trim().is_empty() {
            return false;
        }
        let raw_flen = format!("L{}: {}", k + 1, line).chars().count();
        let eff_flen = line_cap.map_or(raw_flen, |cap| raw_flen.min(cap)) + 1;
        if (!selected.is_empty() || !force_if_empty) && *used + eff_flen > max_chars {
            return false;
        }
        selected.insert(k, line_cap.filter(|&cap| raw_flen > cap));
        *used += eff_flen;
        true
    };

    if let Some((win_start, win_end)) = preferred_span {
        let s0 = win_start
            .saturating_sub(1)
            .min(lines.len().saturating_sub(1));
        let e0 = win_end
            .saturating_sub(1)
            .min(lines.len().saturating_sub(1))
            .max(s0);
        let span_lines: Vec<usize> = (s0..=e0).filter(|&k| !lines[k].trim().is_empty()).collect();
        let span_total_chars: usize = span_lines
            .iter()
            .map(|&k| {
                format!("L{}: {}", k + 1, lines[k].trim_end())
                    .chars()
                    .count()
                    + 1
            })
            .sum();

        if span_lines.len() >= 2 && span_total_chars > max_chars {
            // Prioritize highest-scoring lexical/error lines within the span first;
            // on ties (e.g. fts_score == 0), walk from the tail of the span toward
            // its head so leading overlap lines are dropped before the unique body
            // and tail lines of the winning sub-chunk.
            let mut span_order = span_lines;
            span_order.sort_by(|&a, &b| {
                line_scores[b]
                    .partial_cmp(&line_scores[a])
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| b.cmp(&a))
            });
            let unmatched_long_cap = (max_chars / 2).max(80).min(max_chars);
            for k in span_order {
                let raw_flen = format!("L{}: {}", k + 1, lines[k].trim_end())
                    .chars()
                    .count();
                let remaining = max_chars.saturating_sub(used_chars).saturating_sub(1);
                let cap = if line_scores[k] <= 0.0 && raw_flen > unmatched_long_cap {
                    let target = unmatched_long_cap.min(remaining);
                    if target >= 40 {
                        Some(target)
                    } else {
                        None
                    }
                } else {
                    None
                };
                try_insert_line(k, true, cap, &mut selected_lines, &mut used_chars);
            }
        } else {
            for k in s0..=e0 {
                try_insert_line(k, true, None, &mut selected_lines, &mut used_chars);
            }
        }
        if s0 > 0 {
            try_insert_line(s0 - 1, false, None, &mut selected_lines, &mut used_chars);
        }
        if e0 + 1 < lines.len() {
            try_insert_line(e0 + 1, false, None, &mut selected_lines, &mut used_chars);
        }
    }

    if !lines[0].trim().is_empty() && lines[0].chars().count() <= 120 {
        let h_len = format!("L1: {}", lines[0].trim_end()).chars().count();
        if h_len + 1 < max_chars / 3 {
            try_insert_line(0, false, None, &mut selected_lines, &mut used_chars);
        }
    }

    for &(_, idx) in scored.iter().take(5) {
        if used_chars >= max_chars {
            break;
        }
        // Add the exact hit line first, then its immediate +/-1 context lines.
        let offsets = [0isize, -1, 1, -2, 2];
        for off in offsets {
            let k_isize = idx as isize + off;
            if k_isize < 0 || k_isize >= lines.len() as isize {
                continue;
            }
            try_insert_line(
                k_isize as usize,
                true,
                None,
                &mut selected_lines,
                &mut used_chars,
            );
        }
    }

    if selected_lines.is_empty() {
        return sfoltire_core::truncate_chars(raw.trim(), max_chars).to_string();
    }

    let mut out = String::new();
    let mut out_chars = 0usize;
    for (idx, line_cap) in selected_lines {
        let line = lines[idx].trim_end();
        if line.trim().is_empty() {
            continue;
        }
        let mut formatted = format!("L{}: {}", idx + 1, line);
        if let Some(cap) = line_cap {
            if formatted.chars().count() > cap && cap >= 2 {
                let prefix = sfoltire_core::truncate_chars(&formatted, cap - 1);
                formatted = format!("{prefix}…");
            }
        }
        let fchars = formatted.chars().count();
        if !out.is_empty() && out_chars + fchars + 1 > max_chars {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
            out_chars += 1;
        }
        let slice = sfoltire_core::truncate_chars(&formatted, max_chars.saturating_sub(out_chars));
        out.push_str(slice);
        out_chars += slice.chars().count();
        if out_chars >= max_chars {
            break;
        }
    }
    out
}

/// Resolve the effective context window for one model against an upstream catalog (`JD-A-004`).
///
/// Rules:
/// - `ceiling` (`SFOLTIRE_UPSTREAM_<ALIAS>_MAX_CTX`) acts as a true upper bound
///   whenever `ceiling > 0` (`Some(0)` is treated as unset / auto-detect):
///   - Exact positive match in `catalog` -> `min(exact_catalog_ctx, ceiling)`
///     (never inflates a smaller `4K`/`8K`/`32K`/`128K` model up to `ceiling`).
///   - Absent (or non-positive) model in `catalog` -> conservative
///     `min(catalog_min, ceiling)` across positive entries (NEVER first-entry or `p99`).
/// - Without a positive `ceiling`, returns `exact_catalog_ctx` or `catalog_min`.
/// - When `catalog` has no positive entries, falls back to `ceiling` (`> 0`) if
///   configured, or `None` so callers preserve their cold-start fallback semantics.
pub fn resolve_model_ctx(
    catalog: &HashMap<String, usize>,
    model: Option<&str>,
    ceiling: Option<usize>,
) -> Option<usize> {
    let active_ceiling = ceiling.filter(|c| *c > 0);
    let catalog_ctx = model
        .and_then(|m| catalog.get(m).copied().filter(|c| *c > 0))
        .or_else(|| catalog.values().copied().filter(|c| *c > 0).min());
    match (catalog_ctx, active_ceiling) {
        (Some(cat), Some(ceil)) => Some(cat.min(ceil)),
        (Some(cat), None) => Some(cat),
        (None, Some(ceil)) => Some(ceil),
        (None, None) => None,
    }
}

/// Extract a per-model positive context window across OpenAI-compatible, vLLM,
/// TabbyAPI, and llama.cpp `/models` entries:
/// `context_length` -> `max_model_len` -> `/meta/n_ctx` -> `n_ctx`.
/// Unloaded entries (`null` or `0`) and embedding models are skipped cleanly.
pub fn parse_upstream_model_catalog(value: &Value) -> Option<HashMap<String, usize>> {
    let models = value.get("data").and_then(|d| d.as_array())?;
    let mut catalog = HashMap::new();
    for entry in models {
        let Some(id) = entry.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        if crate::embed::looks_like_embedding_model(id) {
            continue;
        }
        let candidates = [
            entry.get("context_length"),
            entry.get("max_model_len"),
            entry.pointer("/meta/n_ctx"),
            entry.get("n_ctx"),
        ];
        if let Some(ctx) = candidates
            .into_iter()
            .flatten()
            .find_map(|v| v.as_u64().filter(|n| *n > 0))
        {
            catalog.insert(id.to_string(), ctx as usize);
        }
    }
    (!catalog.is_empty()).then_some(catalog)
}

/// Fetch the upstream's OpenAI-compatible `/models` catalog under a single
/// end-to-end wall-clock timeout covering both headers and JSON body read (`JD-A-001`).
async fn fetch_upstream_model_catalog(
    gw: &Gateway,
    upstream: &ResolvedUpstream,
) -> Option<HashMap<String, usize>> {
    let value: Value = tokio::time::timeout(UPSTREAM_CATALOG_PROBE_TIMEOUT, async {
        let response = upstream
            .apply_auth(gw.http.get(upstream.models_url()))
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        response.json::<Value>().await.ok()
    })
    .await
    .ok()??;
    parse_upstream_model_catalog(&value)
}

async fn fetch_upstream_max_ctx_for(gw: &Gateway, upstream: &ResolvedUpstream) -> Option<usize> {
    let timeout = Duration::from_millis(1500);
    let root = upstream.upstream_root();
    // 1. TabbyAPI `/v1/model` -> `parameters.max_seq_len`
    if let Ok(resp) = upstream
        .apply_auth(gw.http.get(format!("{}/model", upstream.base_url)))
        .timeout(timeout)
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(val) = resp.json::<Value>().await {
                if let Some(ctx) = extract_runtime_ctx_from_json(&val) {
                    return Some(ctx);
                }
            }
        }
    }
    // 2. llama.cpp `/props` -> `default_generation_settings.n_ctx`
    if let Ok(resp) = upstream
        .apply_auth(gw.http.get(format!("{root}/props")))
        .timeout(timeout)
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(val) = resp.json::<Value>().await {
                if let Some(ctx) = extract_runtime_ctx_from_json(&val) {
                    return Some(ctx);
                }
            }
        }
    }
    // 3. LM Studio `/api/v0/models` (`loaded_context_length`). Ollama's OpenAI
    //    facade never reports the runtime window, so `/api/ps` is handled after
    //    the `/v1/models` scan below.
    if let Ok(resp) = upstream
        .apply_auth(gw.http.get(format!("{root}/api/v0/models")))
        .timeout(timeout)
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(val) = resp.json::<Value>().await {
                for arr_key in ["data", "models"] {
                    if let Some(arr) = val.get(arr_key).and_then(|v| v.as_array()) {
                        for item in arr {
                            if let Some(ctx) = extract_runtime_ctx_from_json(item) {
                                return Some(ctx);
                            }
                        }
                    }
                }
            }
        }
    }
    // 4. OpenAI-compatible / vLLM / Tabby `/v1/models` — scan all entries for a loaded runtime ctx
    //    before ever falling back to `meta.n_ctx_train` (which can be 1M on unloaded models).
    let mut model_name: Option<String> = None;
    let mut train_fallback: Option<usize> = None;
    if let Ok(resp) = upstream
        .apply_auth(gw.http.get(upstream.models_url()))
        .timeout(timeout)
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(val) = resp.json::<Value>().await {
                if let Some(arr) = val.get("data").and_then(|d| d.as_array()) {
                    for entry in arr {
                        if model_name.is_none() {
                            model_name = entry
                                .get("id")
                                .and_then(|v| v.as_str())
                                .or_else(|| entry.get("model").and_then(|v| v.as_str()))
                                .map(str::to_string);
                        }
                        if let Some(ctx) = extract_runtime_ctx_from_json(entry) {
                            return Some(ctx);
                        }
                        if train_fallback.is_none() {
                            train_fallback = entry
                                .pointer("/meta/n_ctx_train")
                                .and_then(|c| c.as_u64())
                                .filter(|n| *n > 0)
                                .map(|n| n as usize);
                        }
                    }
                }
            }
        }
    }
    // 5. Ollama `/api/ps` — loaded runtime window (`context_length`). Only runs
    //    when `/v1/models` above did not expose a max_context/n_ctx and no
    //    explicit override is configured (`upstream_max_ctx` returns early).
    let active_model = gw.upstream_model_cache.lock().ok().and_then(|guard| {
        guard
            .get(&upstream.alias)
            .and_then(|(_, model)| model.clone())
    });
    if let Some(ctx) = fetch_ollama_ps_context(
        &gw.http,
        &root,
        active_model.as_deref(),
        upstream.auth_header.as_deref(),
    )
    .await
    {
        return Some(ctx);
    }
    // 6. Ollama `/api/show`
    if let Some(name) = model_name {
        if let Ok(resp) = upstream
            .apply_auth(gw.http.post(format!("{root}/api/show")))
            .json(&serde_json::json!({ "name": name }))
            .timeout(timeout)
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(ctx) = extract_runtime_ctx_from_json(&val) {
                        return Some(ctx);
                    }
                    if let Some(info) = val.get("model_info").and_then(|v| v.as_object()) {
                        for (k, v) in info {
                            if k.ends_with(".context_length") {
                                if let Some(n) = v.as_u64().filter(|n| *n > 0) {
                                    return Some(n as usize);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    train_fallback
}

fn ollama_loaded_model_name(entry: &Value) -> Option<&str> {
    entry
        .get("name")
        .or_else(|| entry.get("model"))
        .or_else(|| entry.get("id"))
        .and_then(Value::as_str)
}

/// Cache lifetime for one upstream context-window probe result: a detected
/// window lives the full `UPSTREAM_CTX_TTL`; a missed probe (`None`) only the
/// short negative TTL, so a cold-starting Ollama model is picked up quickly.
fn upstream_ctx_cache_ttl(value: &Option<usize>) -> Duration {
    if value.is_some() {
        UPSTREAM_CTX_TTL
    } else {
        UPSTREAM_CTX_NEGATIVE_TTL
    }
}

/// Read the runtime context window from Ollama's native `GET /api/ps`.
///
/// `/v1/models` on `:11434/v1` does not expose a window, so without this the
/// gateway assumes 131K (watermark ~59K) and Ollama returns HTTP 400 long
/// before ReFold fires. Prefer the active/loaded chat model and ignore loaded
/// embedding models when it is not the active one.
async fn fetch_ollama_ps_context(
    http: &reqwest::Client,
    origin: &str,
    active_model: Option<&str>,
    auth_header: Option<&str>,
) -> Option<usize> {
    let mut req = http
        .get(format!("{origin}/api/ps"))
        .timeout(Duration::from_millis(1500));
    if let Some(auth) = auth_header {
        req = req.header(reqwest::header::AUTHORIZATION, auth);
    }
    let resp = req.send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let val = resp.json::<Value>().await.ok()?;
    let models = val
        .get("models")
        .or_else(|| val.get("data"))
        .and_then(Value::as_array)?;
    let entry_name = ollama_loaded_model_name;
    let matches_active = |entry: &Value| {
        let Some(active) = active_model else {
            return false;
        };
        entry_name(entry).is_some_and(|name| {
            name.eq_ignore_ascii_case(active)
                || name.starts_with(active)
                || active.starts_with(name)
        })
    };
    if let Some(ctx) = models
        .iter()
        .find(|entry| matches_active(entry))
        .and_then(extract_runtime_ctx_from_json)
    {
        return Some(ctx);
    }
    models
        .iter()
        .filter(|entry| {
            entry_name(entry).is_none_or(|name| !crate::embed::looks_like_embedding_model(name))
        })
        .find_map(extract_runtime_ctx_from_json)
}

fn extract_runtime_ctx_from_json(val: &Value) -> Option<usize> {
    let candidates = [
        val.pointer("/parameters/max_seq_len"),
        val.pointer("/default_generation_settings/n_ctx"),
        val.get("loaded_context_length"),
        val.get("max_seq_len"),
        val.get("n_ctx"),
        val.pointer("/meta/n_ctx"),
        val.get("max_model_len"),
        val.get("context_length"),
    ];
    for c in candidates.into_iter().flatten() {
        if let Some(n) = c.as_u64().filter(|n| *n > 0) {
            return Some(n as usize);
        }
    }
    None
}

fn extract_mem_id(stub: &str) -> Option<String> {
    let start = stub.find("mem:")?;
    let rest = &stub[start..];
    let end = rest
        .find(|c: char| !(c.is_ascii_hexdigit() || c == ':'))
        .unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

// ── response helpers ────────────────────────────────────────────────────────

/// Parse token telemetry from an OpenAI-compatible (TabbyAPI) response body.
///
/// Handles three shapes:
///   * `usage.prompt_tokens` / `usage.completion_tokens` (OpenAI),
///   * `usage.prompt_tokens_details.cached_tokens` (prefix cache hits),
///   * `timings.*` (exllamav2: `predicted_per_second`, `time_to_first_token`).
pub fn usage_from_json(body: &Value) -> UsageReport {
    let mut report = UsageReport::default();

    if let Some(usage) = body.get("usage") {
        report.prompt_tokens = usage
            .get("prompt_tokens")
            .and_then(|v| v.as_i64())
            .map(|v| v as i32);
        report.completion_tokens = usage
            .get("completion_tokens")
            .and_then(|v| v.as_i64())
            .map(|v| v as i32);
        report.cached_tokens = usage
            .get("prompt_tokens_details")
            .and_then(|d| d.get("cached_tokens"))
            .and_then(|v| v.as_i64())
            .map(|v| v as i32)
            .or_else(|| {
                usage
                    .get("cache_read_input_tokens")
                    .and_then(|v| v.as_i64())
                    .map(|v| v as i32)
            });
    }

    if let Some(timings) = body.get("timings") {
        if let Some(ttft) = timings.get("time_to_first_token").and_then(|v| v.as_f64()) {
            report.ttft_ms = Some((ttft * 1000.0).round() as i32);
        }
        if let Some(tps) = timings.get("predicted_per_second").and_then(|v| v.as_f64()) {
            report.tok_s = Some(tps as f32);
        }
        if report.prompt_tokens.is_none() {
            report.prompt_tokens = timings
                .get("prompt_n")
                .and_then(|v| v.as_i64())
                .map(|v| v as i32);
        }
        if report.completion_tokens.is_none() {
            report.completion_tokens = timings
                .get("predicted_n")
                .and_then(|v| v.as_i64())
                .map(|v| v as i32);
        }
    }

    if let Some(ttft) = body.get("ttft_ms").and_then(|v| v.as_f64()) {
        report.ttft_ms = Some(ttft.round() as i32);
    }

    report
}

/// Extract the assistant message from a non-streaming response.
///
/// Returns the text to store (including reasoning: raw history is preserved) and
/// the reasoning found, if any. When `strip` is true the JSON is also mutated to
/// remove the reasoning field/tags so the caller can forward a clean body.
pub fn extract_assistant_message(
    body: &mut Value,
    adapter: &dyn ReasoningAdapter,
    strip: bool,
) -> (String, Option<String>) {
    let Some(message) = body
        .get_mut("choices")
        .and_then(|c| c.get_mut(0))
        .and_then(|c| c.get_mut("message"))
    else {
        return (String::new(), None);
    };

    let mut original_text = message
        .get("content")
        .and_then(|c| c.as_str())
        .unwrap_or_default()
        .to_string();
    if original_text.trim().is_empty() {
        if let Some(arr) = message.get("tool_calls").and_then(|v| v.as_array()) {
            let pairs: Vec<(String, String)> = arr
                .iter()
                .map(|tc| {
                    let name = tc
                        .pointer("/function/name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let args = match tc.pointer("/function/arguments") {
                        Some(Value::String(s)) => s.clone(),
                        Some(other) if !other.is_null() => other.to_string(),
                        _ => String::new(),
                    };
                    (name, args)
                })
                .collect();
            let preview = crate::proxy::sse::format_tool_calls_preview(&pairs);
            if !preview.is_empty() {
                original_text = preview;
            }
        }
    }

    if strip {
        let extracted = adapter.extract_json(message);
        if let Some(extracted) = extracted {
            return (original_text, extracted.reasoning.filter(|r| !r.is_empty()));
        }
        return (original_text, None);
    }

    // Non-destructive path: inspect a clone, store the original content.
    let mut probe = message.clone();
    let extracted = adapter.extract_json(&mut probe);
    let reasoning = extracted.and_then(|e| {
        if e.style == ReasoningStyle::None {
            None
        } else {
            e.reasoning.filter(|r| !r.is_empty())
        }
    });
    (original_text, reasoning)
}

pub fn elapsed_tokens_per_second(completion_tokens: Option<i32>, elapsed: Duration) -> Option<f32> {
    let tokens = completion_tokens?;
    let secs = elapsed.as_secs_f32();
    if secs <= 0.0 {
        return None;
    }
    Some(tokens as f32 / secs)
}

const CODE_EXTENSIONS: &[&str] = &[
    "rs", "py", "ts", "tsx", "js", "jsx", "go", "java", "kt", "c", "h", "cpp", "hpp", "cs", "rb",
    "php", "swift", "scala", "sql", "toml", "json", "yaml", "yml", "md", "sh", "css", "html",
    "vue", "svelte", "lua", "zig",
];

/// Does the message plausibly name a source file? Keeps the graph lookup off
/// the hot path for ordinary chat messages.
fn mentions_code_path(query: &str) -> bool {
    query
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '.' | '/' | '_' | '-')))
        .any(|token| {
            token.contains('/')
                || token.rsplit_once('.').is_some_and(|(_, ext)| {
                    CODE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
                })
        })
}

fn path_is_referenced(path: &str, lower_query: &str) -> bool {
    if path.len() > 3 && lower_query.contains(&path.to_ascii_lowercase()) {
        return true;
    }
    let base = path.rsplit('/').next().unwrap_or(path);
    base.len() >= 5 && contains_word(lower_query, &base.to_ascii_lowercase())
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(needle) {
        let abs = start + pos;
        let before = haystack[..abs].chars().next_back();
        let after = haystack[abs + needle.len()..].chars().next();
        let boundary = |c: Option<char>| {
            c.is_none_or(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '/')))
        };
        if boundary(before) && boundary(after) {
            return true;
        }
        let step = haystack[abs..].chars().next().map_or(1, char::len_utf8);
        start = abs + step;
    }
    false
}

/// Persist a fact and mark dependent facts stale in one call: the indexer uses
/// this when a re-indexed file changes verified knowledge.
pub async fn report_and_propagate(
    gateway: &Gateway,
    fact: NewFact,
    changed_paths: &[String],
) -> Result<(TruthFact, Vec<i64>), GatewayError> {
    let fact = gateway.report_fact(fact).await?;
    let stale = truth::propagate_stale(&gateway.pool, &fact.project, changed_paths).await?;
    Ok((fact, stale))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use sqlx::PgPool;

    use super::{estimate_messages_prompt_chars, Config, Gateway};

    #[tokio::test]
    async fn ollama_ps_reports_loaded_context_and_skips_embedding_models() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/ps"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "models": [
                    {
                        "name": "nomic-embed-text:latest",
                        "model": "nomic-embed-text:latest",
                        "context_length": 2048
                    },
                    {
                        "name": "qwen3.5:4b",
                        "model": "qwen3.5:4b",
                        "context_length": 32768
                    }
                ]
            })))
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        assert_eq!(
            super::fetch_ollama_ps_context(&http, &server.uri(), Some("qwen3.5:4b"), None).await,
            Some(32768)
        );
        assert_eq!(
            super::fetch_ollama_ps_context(&http, &server.uri(), None, None).await,
            Some(32768),
            "without an active model the first non-embedding entry must win"
        );
    }

    #[tokio::test]
    async fn ollama_ps_embedding_only_payload_returns_none_not_2048() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/ps"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "models": [
                    {
                        "name": "nomic-embed-text:latest",
                        "model": "nomic-embed-text:latest",
                        "context_length": 2048
                    }
                ]
            })))
            .mount(&server)
            .await;

        let http = reqwest::Client::new();
        assert_eq!(
            super::fetch_ollama_ps_context(&http, &server.uri(), Some("qwen3.5:4b"), None).await,
            None,
            "an embedding-only /api/ps must not re-admit nomic-embed-text as the chat window"
        );
        assert_eq!(
            super::fetch_ollama_ps_context(&http, &server.uri(), None, None).await,
            None
        );
    }

    /// Counting responder so a cache test can tell a re-probe from a cache hit.
    struct CountingProbe {
        hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        response: wiremock::ResponseTemplate,
    }

    impl wiremock::Respond for CountingProbe {
        fn respond(&self, _req: &wiremock::Request) -> wiremock::ResponseTemplate {
            self.hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.response.clone()
        }
    }

    fn lazy_pool() -> PgPool {
        sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://nobody@127.0.0.1:1/nope")
            .expect("lazy pool builds without connecting")
    }

    /// Cold-start pin for `SFOLTIRE_UPSTREAM_MAX_CTX=0` (auto-detect): an
    /// explicit 0 means "probe later", never a hardcoded window. While the
    /// window is unknown (`max_ctx_tokens = 0`, `watermark_tokens = 0`,
    /// `preserve_prefix = false`), turn 1 must be untouched and early CoT
    /// must survive (capped only past the size thresholds), not be stripped.
    #[tokio::test]
    async fn cold_start_unknown_max_ctx_keeps_early_cot_instead_of_stripping() {
        let mut cfg = Config {
            upstream_max_ctx: Some(0),
            ..Config::default()
        };
        // Hermetic unit test: the CoT pruning under audit runs unconditionally,
        // while these guards only append notes via DB/upstream calls.
        cfg.tail_truth = false;
        cfg.contract_guard = false;
        cfg.syntax_alerts = false;
        let gw = Gateway::for_tests(cfg, lazy_pool());
        assert_eq!(
            gw.upstream_max_ctx().await,
            None,
            "explicit 0 must mean auto-detect (probe), never a hardcoded window"
        );

        // Turn 1: no assistant/CoT messages yet -> pruning must be a no-op.
        let mut turn1 = serde_json::json!({ "model": "qwen4", "messages": [
            { "role": "system", "content": "Be concise." },
            { "role": "user", "content": "Turn 1 question" }
        ]});
        let before = turn1.to_string();
        gw.prune_chat_request_session(&mut turn1, "cold-start", None, None)
            .await
            .unwrap();
        assert_eq!(
            turn1.to_string(),
            before,
            "turn 1 with no CoT yet must not be altered while max_ctx is unknown"
        );

        // Early turns with CoT while the window is unknown: the newest CoT
        // must be preserved verbatim (small CoT is under every threshold),
        // never stripped, and the visible answer kept.
        let mut body = serde_json::json!({ "model": "qwen4", "messages": [
            { "role": "system", "content": "Be concise." },
            { "role": "user", "content": "Turn 1 question" },
            {
                "role": "assistant",
                "reasoning_content": "Early CoT while the upstream window is unknown.",
                "content": "First answer"
            },
            { "role": "user", "content": "Turn 2 question" }
        ]});
        gw.prune_chat_request_session(&mut body, "cold-start", None, None)
            .await
            .unwrap();
        let out = body["messages"].as_array().unwrap();
        assert_eq!(
            out[2]["reasoning_content"].as_str(),
            Some("Early CoT while the upstream window is unknown."),
            "early CoT must be preserved while max_ctx is unknown"
        );
        assert_eq!(out[2]["content"].as_str(), Some("First answer"));
    }

    #[tokio::test]
    async fn upstream_ctx_negative_cache_expires_after_short_ttl_while_positive_stays() {
        use wiremock::matchers::{method, path};
        use wiremock::MockServer;
        use wiremock::ResponseTemplate;

        // Deterministic half of the contract: the TTL picked per cache shape.
        assert_eq!(super::upstream_ctx_cache_ttl(&None), Duration::from_secs(3));
        assert_eq!(
            super::upstream_ctx_cache_ttl(&Some(32768)),
            Duration::from_secs(60)
        );

        // Negative cache: a missed probe is re-probed once the 3s TTL lapses.
        let neg_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let neg_server = MockServer::start().await;
        wiremock::Mock::given(method("GET"))
            .and(path("/v1/model"))
            .respond_with(CountingProbe {
                hits: neg_hits.clone(),
                response: ResponseTemplate::new(404),
            })
            .mount(&neg_server)
            .await;
        let cfg = Config {
            upstream_url: format!("{}/v1", neg_server.uri()),
            ..Config::default()
        };
        let gw = Gateway::for_tests(cfg, lazy_pool());
        assert_eq!(gw.upstream_max_ctx().await, None);
        assert_eq!(neg_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(1_000)).await;
        assert_eq!(
            gw.upstream_max_ctx().await,
            None,
            "negative cache must hold under 3s"
        );
        assert_eq!(neg_hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        tokio::time::sleep(Duration::from_millis(2_300)).await;
        assert_eq!(gw.upstream_max_ctx().await, None);
        assert_eq!(
            neg_hits.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "the None entry must re-probe after the 3s negative TTL"
        );

        // Positive cache: a detected window survives well past 3s (60s TTL).
        let pos_hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let pos_server = MockServer::start().await;
        wiremock::Mock::given(method("GET"))
            .and(path("/v1/model"))
            .respond_with(CountingProbe {
                hits: pos_hits.clone(),
                response: ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "id": "qwen3.5:4b",
                    "parameters": { "max_seq_len": 32768 }
                })),
            })
            .mount(&pos_server)
            .await;
        let cfg = Config {
            upstream_url: format!("{}/v1", pos_server.uri()),
            ..Config::default()
        };
        let gw = Gateway::for_tests(cfg, lazy_pool());
        assert_eq!(gw.upstream_max_ctx().await, Some(32768));
        tokio::time::sleep(Duration::from_millis(3_500)).await;
        assert_eq!(gw.upstream_max_ctx().await, Some(32768));
        assert_eq!(
            pos_hits.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "a Some(ctx) entry must stay cached past the 3s negative TTL"
        );
    }

    #[test]
    fn extract_relevant_snippet_surfaces_deep_fatal_lines_and_cjk_crosslingual() {
        let mut lines = vec!["=== WAL AUDIT LOG ===".to_string()];
        for i in 1..=200 {
            if i == 142 {
                lines.push(
                    "2026-12-13T04:14:50Z FATAL err_code=WAL_ENOSPC_77 msg=\"No space left\""
                        .to_string(),
                );
            } else {
                lines.push(format!(
                    "2026-12-13 DEBUG wal_seg=0000{i:03} status=COMMITTED"
                ));
            }
        }
        let raw = lines.join("\n");
        let snip = super::extract_relevant_snippet(
            &raw,
            "disco lleno sin espacio al guardar el WAL clínico",
            500,
        );
        assert!(
            snip.contains("WAL_ENOSPC_77"),
            "missing WAL_ENOSPC_77 in excerpt: {snip}"
        );

        let cjk_doc = "INFO ok line\n".repeat(40)
            + "ERR: 磁盘空间不足 triggered\n"
            + &"INFO ok line\n".repeat(40);
        let cjk_snip = super::extract_relevant_snippet(&cjk_doc, "请检查磁盘空间不足错误", 400);
        assert!(
            cjk_snip.contains("磁盘空间不足"),
            "missing CJK match: {cjk_snip}"
        );
    }

    #[test]
    fn extract_query_terms_filters_en_es_stopwords_with_raw_fallback() {
        let terms = super::extract_query_terms_utf8(
            "Which character was in the Frankfurt para los datos donde esta Yuki?",
        );
        assert!(!terms.iter().any(|t| t == "which"));
        assert!(!terms.iter().any(|t| t == "the"));
        assert!(!terms.iter().any(|t| t == "was"));
        assert!(!terms.iter().any(|t| t == "para"));
        assert!(!terms.iter().any(|t| t == "donde"));
        assert!(terms.iter().any(|t| t == "frankfurt"));
        assert!(terms.iter().any(|t| t == "yuki"));

        let only_stops = super::extract_query_terms_utf8("which was the");
        assert_eq!(only_stops, vec!["which", "was", "the"]);
        assert!(super::extract_query_terms_filtered("which was the").is_empty());
    }

    #[test]
    fn extract_relevant_snippet_with_span_reserves_tail_span_when_fts_is_zero() {
        let mut lines = Vec::new();
        for i in 1..=90 {
            lines.push(format!(
                "Paragraph {i:02}: which was the routine historical chronicle note with ordinary details."
            ));
        }
        lines.push(
            "Actually, Yuki lives next to the European Central Bank in a quiet riverside flat."
                .to_string(),
        );
        lines.push("Final closing line of the long chapter archive.".to_string());
        let raw = lines.join("\n");
        assert!(raw.chars().count() > 5_500);

        let snip = super::extract_relevant_snippet_with_span(
            &raw,
            "Which character was in the Frankfurt?",
            700,
            Some((91, 92)),
        );
        assert!(
            snip.contains("Yuki lives next to the European Central Bank"),
            "tail span must survive stopwords and fts==0: {snip}"
        );
    }

    #[test]
    fn extract_relevant_snippet_with_span_prevents_long_line_starvation() {
        let mut lines = Vec::new();
        for i in 1..=31 {
            lines.push(format!(
                "Chapter filler line {i:02} without relevant terms."
            ));
        }
        // L32: oversized 700+ char single-line narrative paragraph with multi-byte UTF-8.
        let long_l32 = "Guttering clay lamps illuminate the dun-colored rock—staining the curved walls black with smoke trails. ".repeat(7);
        assert!(long_l32.chars().count() > 700);
        lines.push(long_l32);
        lines.push("L33 brief transitional pause.".to_string());
        lines.push("L34 another brief pause.".to_string());
        lines.push(
            "Actually, Yuki lives next to the European Central Bank. Actually, Stuart lives next to the Semper Opera House."
                .to_string(),
        );
        let raw = lines.join("\n");

        // 1. Paraphrase query (lexical match on L35): L35 must survive intact.
        let snip_para = super::extract_relevant_snippet_with_span(
            &raw,
            "What city does Yuki live in, near the European Central Bank?",
            600,
            Some((32, 35)),
        );
        assert!(
            snip_para.contains("Actually, Yuki lives next to the European Central Bank."),
            "L35 needle was starved by long L32 on paraphrase query: {snip_para}"
        );
        assert!(
            snip_para.chars().count() <= 600,
            "snippet exceeded max_chars=600: {}",
            snip_para.chars().count()
        );

        // 2. Non-literal query (fts == 0): L35 (final line of span) must STILL survive intact.
        let snip_nolima = super::extract_relevant_snippet_with_span(
            &raw,
            "Which character has been to Frankfurt?",
            600,
            Some((32, 35)),
        );
        assert!(
            snip_nolima.contains("Actually, Yuki lives next to the European Central Bank."),
            "L35 needle was starved by long L32 on fts==0 query: {snip_nolima}"
        );
        assert!(
            snip_nolima.chars().count() <= 600,
            "snippet exceeded max_chars=600: {}",
            snip_nolima.chars().count()
        );
    }

    #[test]
    fn recall_memory_tool_name_matches_variants_and_excludes_codemode() {
        for matched in [
            "recall_memory",
            "recall-memory",
            "mcp__sfoltire__recall_memory",
            "sfoltire_recall_memory",
            "sfoltire-recall-memory",
            "sfoltire.recall_memory",
            "SFOLTIRE:RECALL_MEMORY",
        ] {
            assert!(
                super::is_recall_memory_tool_name(matched),
                "expected recall_memory match for {matched}"
            );
        }
        for excluded in [
            "",
            "codemode",
            "bash",
            "read_file",
            "search_hybrid",
            "recall",
        ] {
            assert!(
                !super::is_recall_memory_tool_name(excluded),
                "must NOT exempt {excluded}"
            );
        }
    }

    #[test]
    fn session_semantic_gate_calibrates_by_family_median_and_override() {
        use crate::db::store::SessionSemanticMatch;
        use crate::embed::EmbedModelFamily;

        let mk = |id: &str, sim: f64| SessionSemanticMatch {
            mem_id: id.to_string(),
            path: format!("{id}.txt"),
            sim,
            chunk_line_start: 10,
            chunk_line_end: 20,
        };

        // InstructQueryOnly with n >= 4: 0.46 floor + median + 0.06 margin.
        let spike = vec![
            mk("m1", 0.50),
            mk("m2", 0.35),
            mk("m3", 0.34),
            mk("m4", 0.33),
            mk("m5", 0.32),
        ];
        let kept = super::filter_session_semantic_matches(
            spike,
            EmbedModelFamily::InstructQueryOnly,
            None,
            2,
        );
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].mem_id, "m1");

        // Flat noise above 0.46 fails median + 0.06 margin when n >= 4.
        let flat = vec![
            mk("m1", 0.49),
            mk("m2", 0.48),
            mk("m3", 0.47),
            mk("m4", 0.46),
            mk("m5", 0.45),
        ];
        assert!(super::filter_session_semantic_matches(
            flat,
            EmbedModelFamily::InstructQueryOnly,
            None,
            2,
        )
        .is_empty());

        // InstructQueryOnly with n < 4 uses 0.48 floor without margin.
        assert!(super::filter_session_semantic_matches(
            vec![mk("m1", 0.47), mk("m2", 0.30), mk("m3", 0.25)],
            EmbedModelFamily::InstructQueryOnly,
            None,
            2,
        )
        .is_empty());
        assert_eq!(
            super::filter_session_semantic_matches(
                vec![mk("m1", 0.49), mk("m2", 0.30), mk("m3", 0.25)],
                EmbedModelFamily::InstructQueryOnly,
                None,
                2,
            )
            .len(),
            1
        );

        // Asymmetric (0.52 / 0.54) and Symmetric (0.58).
        assert_eq!(
            super::filter_session_semantic_matches(
                vec![
                    mk("m1", 0.53),
                    mk("m2", 0.38),
                    mk("m3", 0.37),
                    mk("m4", 0.36),
                ],
                EmbedModelFamily::NomicAsymmetric,
                None,
                2,
            )
            .len(),
            1
        );
        assert!(super::filter_session_semantic_matches(
            vec![mk("m1", 0.56), mk("m2", 0.30)],
            EmbedModelFamily::Symmetric,
            None,
            2,
        )
        .is_empty());

        // Explicit SFOLTIRE_SEMANTIC_RECALL_MIN_SIM override wins directly.
        assert_eq!(
            super::filter_session_semantic_matches(
                vec![mk("m1", 0.42), mk("m2", 0.41)],
                EmbedModelFamily::Symmetric,
                Some(0.41),
                2,
            )
            .len(),
            2
        );
    }

    #[test]
    fn drift_guards_detect_syntax_errors_and_identifier_drift_without_db() {
        let messages = vec![
            serde_json::json!({"role": "user", "content": "patch parser"}),
            serde_json::json!({
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_edit_1",
                    "type": "function",
                    "function": {
                        "name": "write_file",
                        "arguments": serde_json::json!({
                            "path": "pkg/loader.py",
                            "content": "def parse_row(rec):\n    val = rec['date_1']\n    return (val\n"
                        }).to_string()
                    }
                }]
            }),
            serde_json::json!({"role": "tool", "tool_call_id": "call_edit_1", "content": "ok"}),
        ];

        let edits = super::latest_edit_payloads(&messages);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].0.as_deref(), Some("pkg/loader.py"));

        let refs = ["schema: date_01, date_02, active_port = 5433"];
        let notes = super::evaluate_drift_guards(&edits, &refs);
        assert!(
            notes
                .iter()
                .any(|n| n.contains("syntax") || n.contains("bracket") || n.contains("unclosed")),
            "expected Python syntax warning in {notes:?}"
        );
        assert!(
            notes
                .iter()
                .any(|n| n.contains("identifier drift") && n.contains("date_1")),
            "expected identifier drift warning for date_1 vs date_01 in {notes:?}"
        );
    }

    #[test]
    fn estimate_fixed_prefix_tokens_reads_system_and_tools_without_mutating() {
        let body = serde_json::json!({
            "model": "qwen4",
            "tools": [{"type": "function", "function": {"name": "bash", "description": "x".repeat(900)}}],
            "messages": [
                {"role": "system", "content": "y".repeat(600)},
                {"role": "developer", "content": "z".repeat(300)},
                {"role": "user", "content": "w".repeat(1200)}
            ]
        });
        let (fixed_tokens, tools_chars) = super::estimate_fixed_prefix_and_tools(&body);
        assert!(tools_chars >= 900);
        assert!(fixed_tokens >= 600);
        assert!(
            fixed_tokens < 900,
            "user turn must not be counted as fixed prefix"
        );
    }

    #[test]
    fn apply_prune_plan_skips_new_and_same_turn_duplicate_stubs_on_db_error_while_keeping_monotonic(
    ) {
        let mut messages = vec![
            serde_json::json!({"role": "tool", "content": "OLD_MONOTONIC_RAW"}),
            serde_json::json!({"role": "tool", "content": "NEW_BLOCK_RAW_0"}),
            serde_json::json!({"role": "tool", "content": "NEW_BLOCK_RAW_DUP"}),
        ];
        let mut new_block_ids = std::collections::HashSet::new();
        new_block_ids.insert("mem:new0001".to_string());

        let plan = super::PrunePlan {
            mutations: vec![
                super::PendingMutation {
                    slot: super::Slot::Content(0, usize::MAX),
                    replacement: "[folded:tool -> mem:old0001]".to_string(),
                    mem_id: Some("mem:old0001".to_string()),
                    is_new_block: false,
                    is_monotonic: true,
                    saved_chars: 10,
                    record: None,
                    commit_key: None,
                },
                super::PendingMutation {
                    slot: super::Slot::Content(1, usize::MAX),
                    replacement: "[folded:tool -> mem:new0001]".to_string(),
                    mem_id: Some("mem:new0001".to_string()),
                    is_new_block: true,
                    is_monotonic: false,
                    saved_chars: 10,
                    record: None,
                    commit_key: Some("mem:new0001".to_string()),
                },
                super::PendingMutation {
                    slot: super::Slot::Content(2, usize::MAX),
                    replacement: "[folded:tool -> mem:new0001]".to_string(),
                    mem_id: Some("mem:new0001".to_string()),
                    is_new_block: false,
                    is_monotonic: false,
                    saved_chars: 10,
                    record: None,
                    commit_key: Some("mem:new0001#1".to_string()),
                },
            ],
            ..Default::default()
        };

        let (_outcome, newly_committed) =
            super::apply_prune_plan(&mut messages, &plan, &new_block_ids, false);

        assert_eq!(messages[0]["content"], "[folded:tool -> mem:old0001]");
        assert_eq!(
            messages[1]["content"], "NEW_BLOCK_RAW_0",
            "new block must stay raw on DB error (zero orphan mem_id)"
        );
        assert_eq!(
            messages[2]["content"], "NEW_BLOCK_RAW_DUP",
            "same-turn duplicate of failed new block must also stay raw"
        );
        assert!(newly_committed.is_empty());
    }

    #[test]
    fn estimate_json_chars_never_panics_on_multibyte_boundary_96() {
        // Place '¿' (2 bytes) at bytes 95..97 and '•' (3 bytes) at bytes 95..98.
        let s_inverted_q = format!("{}¿qué pasó?", "a".repeat(95));
        assert_eq!(s_inverted_q.as_bytes()[95], 0xC2);
        let s_bullet = format!("{}• punto de prueba", "b".repeat(95));
        assert_eq!(s_bullet.as_bytes()[95], 0xE2);
        let s_fake_data_uri = format!("data:{}¿más texto", "x".repeat(90));
        assert_eq!(s_fake_data_uri.as_bytes()[95], 0xC2);

        let msgs = vec![
            serde_json::json!({ "role": "system", "content": s_inverted_q }),
            serde_json::json!({ "role": "user", "content": s_bullet }),
            serde_json::json!({ "role": "user", "content": s_fake_data_uri }),
            serde_json::json!({
                "role": "user",
                "content": [
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,AAAA" } },
                    { "type": "video_url", "video_url": { "url": "data:video/mp4;base64,BBBB" } }
                ]
            }),
        ];
        let total = estimate_messages_prompt_chars(&msgs);
        // Unknown-header image (~920 tok * 3 = 2760c) + video (~3600 tok * 3 = 10800c) + headers
        assert!(
            (13_500..20_000).contains(&total),
            "unexpected Qwen4 multimodal estimate: {total}"
        );
        // Valid 1920x1080 PNG header scales accurately to 2042 * 3 = 6126 chars.
        let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        png.extend_from_slice(&1920u32.to_be_bytes());
        png.extend_from_slice(&1080u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        let png_uri = format!(
            "data:image/png;base64,{}",
            crate::media::encode_base64(&png)
        );
        assert_eq!(
            super::estimate_json_chars(&serde_json::Value::String(png_uri)),
            2_042 * 3
        );
    }

    #[test]
    fn system_prompt_hash_separates_approval_from_coding_prompts() {
        use serde_json::json;
        let approval = json!([
            {"role": "system", "content": "You are a 2.5K Auto-Approval Judge. Reply with JSON."},
            {"role": "user", "content": "approve?"}
        ]);
        let coding = json!([
            {"role": "system", "content": "You are a senior Rust engineer."},
            {"role": "user", "content": "fix the bug"}
        ]);
        let a = super::system_prompt_hash(approval.as_array().unwrap());
        let b = super::system_prompt_hash(coding.as_array().unwrap());
        assert!(a.is_some() && b.is_some());
        assert_ne!(a, b);
        assert_eq!(a, super::system_prompt_hash(approval.as_array().unwrap()));
        assert_eq!(
            super::system_prompt_hash(&[json!({"role": "user", "content": "hi"})]),
            None
        );
    }

    #[test]
    fn system_prompt_hash_ignores_volatile_env_dates_and_clocks() {
        use serde_json::json;
        let day_one = json!([{
            "role": "system",
            "content": "You are OpenCode.\n<env>Today's date: 2026-12-16\nTime: 09:41\ncwd: /tmp/a</env>\nBe terse."
        }]);
        let day_two = json!([{
            "role": "system",
            "content": "You are OpenCode.\n<env>Today's date: 2026-12-17\nTime: 18:03\ncwd: /tmp/b</env>\nBe terse."
        }]);
        assert_eq!(
            super::system_prompt_hash(day_one.as_array().unwrap()),
            super::system_prompt_hash(day_two.as_array().unwrap())
        );

        // Inline dates and clocks outside <env> are scrubbed too.
        let inline_a = json!([{"role": "system", "content": "Persona. Now 2026-12-16 09:41."}]);
        let inline_b = json!([{"role": "system", "content": "Persona. Now 2026-12-17 18:03."}]);
        assert_eq!(
            super::system_prompt_hash(inline_a.as_array().unwrap()),
            super::system_prompt_hash(inline_b.as_array().unwrap())
        );

        // Volatility beyond the persona-bearing 512 chars must not fork it.
        let prefix = "Senior Rust engineer. ".repeat(30);
        let tail_a =
            json!([{"role": "system", "content": format!("{prefix}run 2026-12-16T09:41")}]);
        let tail_b =
            json!([{"role": "system", "content": format!("{prefix}run 2027-01-02T22:10")}]);
        assert_eq!(
            super::system_prompt_hash(tail_a.as_array().unwrap()),
            super::system_prompt_hash(tail_b.as_array().unwrap())
        );
    }

    #[test]
    fn small_window_tail_notes_are_capped_but_truth_ledger_survives() {
        assert_eq!(super::small_window_tail_budget(8_192), Some(2_457));
        assert_eq!(super::small_window_tail_budget(24_576), Some(7_371));
        assert_eq!(super::small_window_tail_budget(32_768), None);
        assert_eq!(super::small_window_tail_budget(0), None);

        let ledger = "[truth_ledger (VERIFIED_TRUE): auth.rs:88 — token TTL is 15 min]".to_string();
        let authoritative =
            "Authoritative truth_ledger: the migration must run before the server boots"
                .to_string();
        let mut user = vec![ledger.clone(), "u".repeat(1_000)];
        let mut step = vec![authoritative.clone(), "s".repeat(400), "t".repeat(1_000)];
        super::cap_all_tail_notes(&mut user, &mut step, Some(1_500));
        assert_eq!(user, vec![ledger, "u".repeat(1_000)]);
        // The user surface already spent 1,000 chars of the shared budget, so
        // only the 500 remaining are available to step notes.
        assert_eq!(step.len(), 2);
        assert_eq!(step[0], authoritative);
        assert_eq!(step[1], "s".repeat(400));
    }
}
