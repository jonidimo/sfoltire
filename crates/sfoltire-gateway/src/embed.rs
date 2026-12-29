//! CPU/GPU embedding client + universal 1024d cosine-invariant storage +
//! model-agnostic family adapters + self-healing auto-discovery +
//! asynchronous backfill worker + live embedder `/health` telemetry.
//!
//! Storage geometry (`PG_EMBED_DIM = 1024`):
//! * Native 1024d models (Harrier-OSS-0.6B, Qwen3-Embedding-0.6B, BGE-M3) store
//!   100% of their L2 energy with zero CPU inference overhead over 512d slicing.
//! * Smaller models (e.g. 384d MiniLM, 512d legacy, 768d `nomic-embed-text`) are
//!   L2-normalised first and zero-padded to 1024d, preserving exact cosine
//!   similarity: `<[u, 0], [v, 0]> / (||[u, 0]|| ||[v, 0]||) == <u, v> / (||u|| ||v||)`.
//! * Larger models (>1024d) are sliced to 1024d and L2-renormalised.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use pgvector::HalfVector;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use tokio::sync::mpsc;

use crate::config::{normalize_v1_base_url, Config};
use crate::db::store;
use crate::error::GatewayError;

/// Canonical PostgreSQL `halfvec(1024)` column width.
pub const PG_EMBED_DIM: usize = 1024;

/// Task instruction passed to instruct-capable query encoders (e.g. Harrier)
/// when searching code, symbols, and technical documentation.
pub const CODE_QUERY_INSTRUCTION: &str =
    "Given a code search query, retrieve relevant code snippets, symbols, and technical documentation.";

/// Task instruction for general cross-lingual conversational or prose recall.
pub const GENERAL_QUERY_INSTRUCTION: &str =
    "Given a search or conversation query, retrieve relevant passages that answer or provide context for the query.";

/// Wire/prompt convention expected by common embedding model families.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedModelFamily {
    /// Harrier, Qwen3-Embedding, GTE-Qwen, E5-Mistral, SFR: task instruction
    /// applied on `query` only; documents remain raw.
    InstructQueryOnly,
    /// Nomic Embed (`search_query:` / `search_document:`).
    NomicAsymmetric,
    /// Classic E5 (`query:` / `passage:`).
    E5Asymmetric,
    /// Symmetric bi-encoders (`bge-*`, `MiniLM`, `arctic-embed`, `jina`, OpenAI).
    Symmetric,
}

impl EmbedModelFamily {
    pub fn from_model_id(model: &str) -> Self {
        let m = model.to_ascii_lowercase();
        if m.contains("nomic-embed") {
            Self::NomicAsymmetric
        } else if m.contains("harrier")
            || m.contains("qwen3-embedding")
            || m.contains("instruct")
            || m.contains("e5-mistral")
            || m.contains("gte-qwen")
            || m.contains("sfr-embedding")
        {
            Self::InstructQueryOnly
        } else if m.contains("multilingual-e5")
            || m.contains("e5-base")
            || m.contains("e5-large")
            || m.contains("e5-small")
            || m.ends_with("/e5")
        {
            Self::E5Asymmetric
        } else {
            Self::Symmetric
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::InstructQueryOnly => "instruct-query-only",
            Self::NomicAsymmetric => "nomic-asymmetric",
            Self::E5Asymmetric => "e5-asymmetric",
            Self::Symmetric => "symmetric",
        }
    }
}

/// Returns true when the configured embedding model accepts task-aware
/// query instructions without distorting asymmetric document embeddings.
pub fn supports_task_instruction(model: &str) -> bool {
    matches!(
        EmbedModelFamily::from_model_id(model),
        EmbedModelFamily::InstructQueryOnly
    )
}

/// True when an OpenAI `/v1/models` id looks like an embedding model instead of
/// a chat LLM. Multi-model servers (Ollama, LM Studio, vLLM) list chat models
/// first, so `auto` discovery must prefer these patterns.
pub fn looks_like_embedding_model(id: &str) -> bool {
    let m = id.to_ascii_lowercase();
    [
        "embed",
        "bge",
        "harrier",
        "e5-",
        "nomic",
        "minilm",
        "gte-",
        "gte_",
        "arctic-embed",
        "jina-embed",
        "sfr-embedding",
    ]
    .iter()
    .any(|pattern| m.contains(pattern))
}

/// Pick the entry that represents the embedder from a `/v1/models` list.
///
/// * Explicit configuration: the entry matching the configured id (or its
///   quantization-invariant signature) when present, otherwise the first one
///   (kept only for dimensions; its id never replaces the configured model).
/// * `auto`: the first id that looks like an embedding model, falling back to
///   the first entry on all-chat servers.
fn select_models_entry<'a>(data: &'a [Value], configured: &str) -> Option<&'a Value> {
    let id = |entry: &'a Value| {
        entry
            .get("id")
            .or_else(|| entry.get("model"))
            .and_then(Value::as_str)
    };
    let auto = configured.is_empty() || configured.eq_ignore_ascii_case("auto");
    if auto {
        data.iter()
            .find(|entry| id(entry).is_some_and(looks_like_embedding_model))
            .or_else(|| data.first())
    } else {
        data.iter()
            .find(|entry| {
                id(entry).is_some_and(|served| {
                    served.eq_ignore_ascii_case(configured)
                        || embed_space_signature(served) == embed_space_signature(configured)
                })
            })
            .or_else(|| data.first())
    }
}

/// Canonical, quantization-invariant vector-space signature for an embedding
/// model id. Same model across ONNX / INT8 / FP16 / GGUF quantizations keeps
/// the same signature; switching to a different model or parameter size changes
/// the signature so PostgreSQL invalidates incompatible stored vectors cleanly.
pub fn embed_space_signature(model_id: &str) -> String {
    let trimmed = model_id.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        return "auto".to_string();
    }
    let tail = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let mut s = tail.to_ascii_lowercase();
    const QUANT_SUFFIXES: &[&str] = &[
        ".gguf",
        ".onnx",
        ":latest",
        ":fp16",
        ":bf16",
        ":fp32",
        ":int8",
        ":q8_0",
        ":q4_k_m",
        ":q5_k_m",
        ":q6_k",
        ":q4",
        ":q8",
        "-quantized",
        "_quantized",
        "-onnx",
        "_onnx",
        "-gguf",
        "_gguf",
        "-int8",
        "_int8",
        "-uint8",
        "_uint8",
        "-int4",
        "_int4",
        "-fp16",
        "_fp16",
        "-bf16",
        "_bf16",
        "-fp32",
        "_fp32",
        "-q4_k_m",
        "-q5_k_m",
        "-q6_k",
        "-q8_0",
        "-q4",
        "-q8",
    ];
    loop {
        let mut changed = false;
        for suf in QUANT_SUFFIXES {
            if let Some(rest) = s.strip_suffix(suf) {
                s = rest.to_string();
                changed = true;
                break;
            }
        }
        if !changed {
            break;
        }
    }
    s
}

/// Normalize any non-empty vector to a unit-norm `HalfVector` of width
/// `PG_EMBED_DIM` (`1024`), returning `(halfvec, raw_source_dim)`.
pub fn to_storage_halfvec(raw: &[f32]) -> (HalfVector, i16) {
    let raw_dim = raw.len().min(i16::MAX as usize) as i16;
    let mut out = vec![0.0f32; PG_EMBED_DIM];
    if raw.is_empty() {
        return (HalfVector::from_f32_slice(&out), 0);
    }

    let copy_len = raw.len().min(PG_EMBED_DIM);
    out[..copy_len].copy_from_slice(&raw[..copy_len]);
    let norm = out[..copy_len].iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-8 && norm.is_finite() {
        for x in &mut out[..copy_len] {
            *x /= norm;
        }
    }
    (HalfVector::from_f32_slice(&out), raw_dim)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EmbedderTelemetry {
    pub ok: bool,
    pub url: String,
    pub requested_dim: usize,
    pub storage_dim: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configured_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub space_signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threads: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rss_mb: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_dim: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uptime_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_entries: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_hits: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_memory_hits: Option<u64>,
    pub gateway_embedded_total: u64,
    pub gateway_failed_batches: u64,
    pub gateway_inflight_batches: u64,
}

#[derive(Default)]
struct ClientCounters {
    embedded_total: AtomicU64,
    failed_batches: AtomicU64,
    inflight_batches: AtomicU64,
    native_dim: AtomicU64,
    strict_openai_only: AtomicBool,
    resolved_model: RwLock<String>,
    last_error: RwLock<Option<String>>,
}

#[derive(Clone)]
pub struct EmbedClient {
    http: reqwest::Client,
    url: String,
    root_url: String,
    configured_model: String,
    dim: usize,
    batch: usize,
    counters: Arc<ClientCounters>,
}

impl EmbedClient {
    pub fn from_config(cfg: &Config) -> Result<Self, GatewayError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()?;
        let base_v1 = normalize_v1_base_url(&cfg.embed_url);
        let root_url = base_v1
            .strip_suffix("/v1")
            .unwrap_or(&base_v1)
            .trim_end_matches('/')
            .to_string();
        let configured_model = cfg.embed_model.trim().to_string();
        let initial_resolved = if configured_model.is_empty() {
            "auto".to_string()
        } else {
            configured_model.clone()
        };
        Ok(Self {
            http,
            url: format!("{base_v1}/embeddings"),
            root_url,
            configured_model,
            dim: cfg.embed_dim.max(1),
            batch: cfg.embed_batch.max(1),
            counters: Arc::new(ClientCounters {
                resolved_model: RwLock::new(initial_resolved),
                ..Default::default()
            }),
        })
    }

    pub fn dimension(&self) -> usize {
        self.dim
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn configured_model_name(&self) -> &str {
        &self.configured_model
    }

    pub fn resolved_model_name(&self) -> String {
        self.counters
            .resolved_model
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| self.configured_model.clone())
    }

    pub fn space_signature(&self) -> String {
        embed_space_signature(&self.resolved_model_name())
    }

    pub fn embedded_total(&self) -> u64 {
        self.counters.embedded_total.load(Ordering::Relaxed)
    }

    pub fn failed_batches(&self) -> u64 {
        self.counters.failed_batches.load(Ordering::Relaxed)
    }

    pub fn inflight_batches(&self) -> u64 {
        self.counters.inflight_batches.load(Ordering::Relaxed)
    }

    pub fn last_error(&self) -> Option<String> {
        self.counters.last_error.read().ok().and_then(|g| g.clone())
    }

    fn set_resolved_model(&self, model: &str) {
        if let Ok(mut g) = self.counters.resolved_model.write() {
            *g = model.to_string();
        }
    }

    fn set_last_error(&self, err: Option<String>) {
        if let Ok(mut g) = self.counters.last_error.write() {
            *g = err;
        }
    }

    fn clear_transient_cold_start_error(&self, tel: &mut EmbedderTelemetry) {
        let is_transient = tel.last_error.as_deref().is_some_and(|msg| {
            msg.starts_with("request failed:")
                || msg.starts_with("status 5")
                || msg == "embedding request failed"
        });
        if is_transient {
            self.set_last_error(None);
            tel.last_error = None;
        }
    }

    /// Embed a batch, preserving input order and chunking by the service's
    /// configured max batch size.
    pub async fn embed(
        &self,
        inputs: &[String],
        input_type: &str,
    ) -> Result<Vec<Vec<f32>>, GatewayError> {
        self.embed_with_instruction(inputs, input_type, None).await
    }

    /// Embed a batch with an optional query task instruction (applied according to
    /// the resolved embedding model family).
    pub async fn embed_with_instruction(
        &self,
        inputs: &[String],
        input_type: &str,
        instruction: Option<&str>,
    ) -> Result<Vec<Vec<f32>>, GatewayError> {
        let mut out = Vec::with_capacity(inputs.len());
        for chunk in inputs.chunks(self.batch.max(1)) {
            let mut vectors = self.embed_chunk(chunk, input_type, instruction).await?;
            out.append(&mut vectors);
        }
        Ok(out)
    }

    pub async fn embed_query(&self, text: &str) -> Result<Vec<f32>, GatewayError> {
        let mut v = self
            .embed_with_instruction(&[text.to_string()], "query", Some(CODE_QUERY_INSTRUCTION))
            .await?;
        v.pop()
            .ok_or_else(|| GatewayError::Embed("empty embedding response".into()))
    }

    /// Embed a conversational/prose recall query with a general retrieval instruction.
    pub async fn embed_query_general(&self, text: &str) -> Result<Vec<f32>, GatewayError> {
        let mut v = self
            .embed_with_instruction(
                &[text.to_string()],
                "query",
                Some(GENERAL_QUERY_INSTRUCTION),
            )
            .await?;
        v.pop()
            .ok_or_else(|| GatewayError::Embed("empty embedding response".into()))
    }

    pub async fn embed_documents(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, GatewayError> {
        self.embed_with_instruction(texts, "document", None).await
    }

    /// Embed a batch of queries through the *query* register (applying
    /// model-family query instructions such as `Instruct: ...\nQuery: ` for
    /// `InstructQueryOnly`, `search_query:` for Nomic, `query:` for E5).
    /// Used by the CSLS query-bank initializer so query-bank vectors live in
    /// the exact same vector register as live search queries.
    pub async fn embed_queries(&self, queries: &[String]) -> Result<Vec<Vec<f32>>, GatewayError> {
        self.embed_with_instruction(queries, "query", Some(CODE_QUERY_INSTRUCTION))
            .await
    }

    pub fn build_request_body(
        &self,
        inputs: &[String],
        input_type: &str,
        instruction: Option<&str>,
    ) -> Value {
        let active = self.resolved_model_name();
        let strict = self.counters.strict_openai_only.load(Ordering::Relaxed);
        self.build_request_body_for(&active, inputs, input_type, instruction, strict)
    }

    fn build_request_body_for(
        &self,
        active_model: &str,
        inputs: &[String],
        input_type: &str,
        instruction: Option<&str>,
        strict_openai_only: bool,
    ) -> Value {
        let family = EmbedModelFamily::from_model_id(active_model);
        let instr = instruction
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(CODE_QUERY_INSTRUCTION);

        let prepared_inputs: Vec<String> = inputs
            .iter()
            .map(|text| match (family, input_type, strict_openai_only) {
                (EmbedModelFamily::NomicAsymmetric, "query", _)
                    if !text.starts_with("search_query:") =>
                {
                    format!("search_query: {text}")
                }
                (EmbedModelFamily::NomicAsymmetric, _, _)
                    if !text.starts_with("search_document:") =>
                {
                    format!("search_document: {text}")
                }
                (EmbedModelFamily::E5Asymmetric, "query", _) if !text.starts_with("query:") => {
                    format!("query: {text}")
                }
                (EmbedModelFamily::E5Asymmetric, _, _) if !text.starts_with("passage:") => {
                    format!("passage: {text}")
                }
                (EmbedModelFamily::InstructQueryOnly, "query", true)
                    if !text.starts_with("Instruct:") =>
                {
                    format!("Instruct: {instr}\nQuery: {text}")
                }
                _ => text.clone(),
            })
            .collect();

        if strict_openai_only {
            return serde_json::json!({
                "model": active_model,
                "input": prepared_inputs,
                "encoding_format": "float",
            });
        }

        let known_native = self.counters.native_dim.load(Ordering::Relaxed) as usize;
        let requested_dim = if known_native > 0 && self.dim > known_native {
            known_native
        } else {
            self.dim
        };

        let mut body = serde_json::json!({
            "model": active_model,
            "input": prepared_inputs,
            "dimensions": requested_dim,
            "encoding_format": "float",
            "input_type": input_type,
        });
        if input_type == "query" && family == EmbedModelFamily::InstructQueryOnly {
            if let Some(obj) = body.as_object_mut() {
                obj.insert("instruction".to_string(), Value::String(instr.to_string()));
            }
        }
        body
    }

    /// HuggingFace TEI has no `/v1/models`; it serves `GET /info` with `model_id`
    /// and optional `max_input_length`.
    async fn probe_tei_info(&self) -> Option<(String, Option<usize>)> {
        let resp = self
            .http
            .get(format!("{}/info", self.root_url))
            .timeout(Duration::from_millis(1500))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let v = resp.json::<Value>().await.ok()?;
        let model_id = v
            .get("model_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_string();
        let max_input_length = v
            .get("max_input_length")
            .and_then(Value::as_u64)
            .map(|n| n as usize);
        Some((model_id, max_input_length))
    }

    async fn discover_remote_model(&self) -> Option<(String, Option<usize>)> {
        let health_url = format!("{}/health", self.root_url);
        if let Ok(resp) = self
            .http
            .get(&health_url)
            .timeout(Duration::from_millis(1500))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(model) = v.get("model").and_then(Value::as_str) {
                        let dim = v
                            .get("dimensions")
                            .or_else(|| v.get("dim"))
                            .and_then(Value::as_u64)
                            .map(|n| n as usize);
                        if let Some(d) = dim {
                            self.counters.native_dim.store(d as u64, Ordering::Relaxed);
                        }
                        return Some((model.to_string(), dim));
                    }
                }
            }
        }

        let models_url = format!("{}/models", self.url.trim_end_matches("/embeddings"));
        if let Ok(resp) = self
            .http
            .get(&models_url)
            .timeout(Duration::from_millis(1500))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(entry) = v
                        .get("data")
                        .and_then(Value::as_array)
                        .and_then(|a| select_models_entry(a, &self.configured_model))
                    {
                        if let Some(id) = entry
                            .get("id")
                            .or_else(|| entry.get("model"))
                            .and_then(Value::as_str)
                        {
                            let dim = entry
                                .get("dimensions")
                                .or_else(|| entry.get("dim"))
                                .and_then(Value::as_u64)
                                .map(|n| n as usize);
                            if let Some(d) = dim {
                                self.counters.native_dim.store(d as u64, Ordering::Relaxed);
                            }
                            return Some((id.to_string(), dim));
                        }
                    }
                }
            }
        }
        self.probe_tei_info().await.map(|(m, _)| (m, None))
    }

    async fn embed_chunk(
        &self,
        inputs: &[String],
        input_type: &str,
        instruction: Option<&str>,
    ) -> Result<Vec<Vec<f32>>, GatewayError> {
        struct InflightGuard<'a>(&'a AtomicU64);
        impl Drop for InflightGuard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Relaxed);
            }
        }
        self.counters
            .inflight_batches
            .fetch_add(1, Ordering::Relaxed);
        let _guard = InflightGuard(&self.counters.inflight_batches);

        let mut active_model = self.resolved_model_name();
        if active_model.is_empty() || active_model.eq_ignore_ascii_case("auto") {
            if let Some((remote, _)) = self.discover_remote_model().await {
                self.set_resolved_model(&remote);
                active_model = remote;
            }
        }

        let mut tried_discover = false;
        let mut tried_strict = self.counters.strict_openai_only.load(Ordering::Relaxed);
        let mut last_err: Option<String> = None;

        for attempt in 0..4u32 {
            if attempt > 0 && last_err.is_some() {
                tokio::time::sleep(Duration::from_millis(120 * attempt as u64)).await;
            }
            let body = self.build_request_body_for(
                &active_model,
                inputs,
                input_type,
                instruction,
                tried_strict,
            );
            let response = match self.http.post(&self.url).json(&body).send().await {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(format!("request failed: {e}"));
                    continue;
                }
            };
            let status = response.status();
            let raw_text = response.text().await.unwrap_or_default();

            if status == reqwest::StatusCode::NOT_FOUND && !tried_discover {
                tried_discover = true;
                if let Some((served, _)) = self.discover_remote_model().await {
                    if !served.is_empty() && served != active_model {
                        tracing::warn!(
                            configured = %active_model,
                            resolved = %served,
                            "embedding model not served upstream; auto-resolving"
                        );
                        self.set_resolved_model(&served);
                        active_model = served;
                        last_err = None;
                        continue;
                    }
                }
            }

            if (status == reqwest::StatusCode::BAD_REQUEST
                || status == reqwest::StatusCode::UNPROCESSABLE_ENTITY)
                && !tried_strict
            {
                tried_strict = true;
                self.counters
                    .strict_openai_only
                    .store(true, Ordering::Relaxed);
                tracing::info!(
                    model = %active_model,
                    status = %status,
                    "embedder rejected extended parameters; switching to strict OpenAI /v1/embeddings payload"
                );
                last_err = None;
                continue;
            }

            if status.is_server_error() {
                last_err = Some(format!("status {status}"));
                continue;
            }

            if !status.is_success() {
                let err_msg = format!("embedding service returned {status}: {raw_text}");
                self.counters.failed_batches.fetch_add(1, Ordering::Relaxed);
                self.set_last_error(Some(err_msg.clone()));
                return Err(GatewayError::Embed(err_msg));
            }

            let payload: Value = serde_json::from_str(&raw_text)?;
            let parsed = parse_embeddings(&payload)?;
            if let Some(first) = parsed.first() {
                if !first.is_empty() && self.counters.native_dim.load(Ordering::Relaxed) == 0 {
                    self.counters
                        .native_dim
                        .store(first.len() as u64, Ordering::Relaxed);
                }
            }
            self.set_last_error(None);
            self.counters
                .embedded_total
                .fetch_add(parsed.len() as u64, Ordering::Relaxed);
            return Ok(parsed);
        }

        let final_err = last_err.unwrap_or_else(|| "embedding request failed".into());
        self.counters.failed_batches.fetch_add(1, Ordering::Relaxed);
        self.set_last_error(Some(final_err.clone()));
        Err(GatewayError::Embed(final_err))
    }

    /// Cheap readiness probe (no model inference).
    pub async fn ping(&self) -> bool {
        self.probe_telemetry().await.ok
    }

    /// Rich embedder telemetry probe: queries `<root>/health` first (capturing
    /// Harrier ONNX CPU RSS, threads, device, native dimension, and cache stats)
    /// and falls back to OpenAI-compatible `<base>/models`.
    pub async fn probe_telemetry(&self) -> EmbedderTelemetry {
        let resolved_now = self.resolved_model_name();
        let explicit = !self.configured_model.is_empty()
            && !self.configured_model.eq_ignore_ascii_case("auto");
        let last_err = self.last_error();
        let mut tel = EmbedderTelemetry {
            ok: false,
            url: self.url.clone(),
            requested_dim: self.dim,
            storage_dim: PG_EMBED_DIM,
            // Keep `model` unresolved under `auto` so the TEI `/info` and
            // `/v1/models` fallbacks below can fill it in.
            model: if explicit {
                Some(resolved_now.clone())
            } else {
                None
            },
            configured_model: Some(self.configured_model.clone()),
            resolved_model: Some(resolved_now.clone()),
            model_family: Some(
                EmbedModelFamily::from_model_id(&resolved_now)
                    .as_str()
                    .to_string(),
            ),
            space_signature: Some(embed_space_signature(&resolved_now)),
            last_error: last_err.clone(),
            gateway_embedded_total: self.embedded_total(),
            gateway_failed_batches: self.failed_batches(),
            gateway_inflight_batches: self.inflight_batches(),
            ..Default::default()
        };

        let health_url = format!("{}/health", self.root_url);
        if let Ok(resp) = self
            .http
            .get(&health_url)
            .timeout(Duration::from_millis(1500))
            .send()
            .await
        {
            if resp.status().is_success() {
                tel.ok = true;
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(m) = v.get("model").and_then(Value::as_str) {
                        // An explicit model id always wins: multi-model servers
                        // (Ollama/LM Studio) answer `/health` with their default
                        // chat LLM, which must never become the embedder.
                        if !explicit {
                            self.set_resolved_model(m);
                            tel.resolved_model = Some(m.to_string());
                            tel.model_family =
                                Some(EmbedModelFamily::from_model_id(m).as_str().to_string());
                            tel.space_signature = Some(embed_space_signature(m));
                            tel.model = Some(m.to_string());
                        }
                    }
                    tel.runtime = v.get("runtime").and_then(Value::as_str).map(str::to_string);
                    tel.device = v.get("device").and_then(Value::as_str).map(str::to_string);
                    tel.threads = v.get("threads").and_then(Value::as_u64).map(|n| n as u32);
                    tel.rss_mb = v.get("rss_mb").and_then(Value::as_f64);
                    tel.native_dim = v
                        .get("dimensions")
                        .or_else(|| v.get("dim"))
                        .and_then(Value::as_u64)
                        .map(|n| n as usize);
                    if let Some(nd) = tel.native_dim {
                        self.counters.native_dim.store(nd as u64, Ordering::Relaxed);
                    }
                    tel.max_tokens = v
                        .get("max_tokens")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize);
                    tel.uptime_seconds = v.get("uptime_seconds").and_then(Value::as_f64);
                    if let Some(cache) = v.get("cache").and_then(Value::as_object) {
                        tel.cache_entries = cache.get("entries").and_then(Value::as_u64);
                        tel.cache_hits = cache.get("hits").and_then(Value::as_u64);
                        tel.cache_memory_hits = cache.get("memory_hits").and_then(Value::as_u64);
                    }
                }
                if tel.model.is_none() {
                    let models_url = format!("{}/models", self.url.trim_end_matches("/embeddings"));
                    if let Ok(m_resp) = self
                        .http
                        .get(&models_url)
                        .timeout(Duration::from_millis(1500))
                        .send()
                        .await
                    {
                        if m_resp.status().is_success() {
                            if let Ok(mv) = m_resp.json::<Value>().await {
                                if let Some(entry) = mv
                                    .get("data")
                                    .and_then(Value::as_array)
                                    .and_then(|a| select_models_entry(a, &self.configured_model))
                                {
                                    if let Some(id) = entry
                                        .get("id")
                                        .or_else(|| entry.get("model"))
                                        .and_then(Value::as_str)
                                    {
                                        if !explicit {
                                            self.set_resolved_model(id);
                                            tel.model = Some(id.to_string());
                                            tel.resolved_model = Some(id.to_string());
                                            tel.model_family = Some(
                                                EmbedModelFamily::from_model_id(id)
                                                    .as_str()
                                                    .to_string(),
                                            );
                                            tel.space_signature = Some(embed_space_signature(id));
                                        }
                                    }
                                    if tel.native_dim.is_none() {
                                        if let Some(nd) = entry
                                            .get("dimensions")
                                            .or_else(|| entry.get("dim"))
                                            .and_then(Value::as_u64)
                                            .map(|n| n as usize)
                                        {
                                            tel.native_dim = Some(nd);
                                            self.counters
                                                .native_dim
                                                .store(nd as u64, Ordering::Relaxed);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if tel.model.is_none() {
                    if let Some((m, max_tok)) = self.probe_tei_info().await {
                        tel.max_tokens = tel.max_tokens.or(max_tok);
                        if !explicit {
                            self.set_resolved_model(&m);
                            tel.resolved_model = Some(m.clone());
                            tel.model_family =
                                Some(EmbedModelFamily::from_model_id(&m).as_str().to_string());
                            tel.space_signature = Some(embed_space_signature(&m));
                            tel.model = Some(m);
                        }
                    }
                }
                self.clear_transient_cold_start_error(&mut tel);
                if tel.last_error.is_some() {
                    tel.ok = false;
                }
                return tel;
            }
        }

        let models_url = format!("{}/models", self.url.trim_end_matches("/embeddings"));
        if let Ok(resp) = self
            .http
            .get(&models_url)
            .timeout(Duration::from_millis(1500))
            .send()
            .await
        {
            if resp.status().is_success() {
                tel.ok = true;
                if let Ok(v) = resp.json::<Value>().await {
                    if let Some(entry) = v
                        .get("data")
                        .and_then(Value::as_array)
                        .and_then(|a| select_models_entry(a, &self.configured_model))
                    {
                        if let Some(id) = entry
                            .get("id")
                            .or_else(|| entry.get("model"))
                            .and_then(Value::as_str)
                        {
                            if !explicit {
                                self.set_resolved_model(id);
                                tel.model = Some(id.to_string());
                                tel.resolved_model = Some(id.to_string());
                                tel.model_family =
                                    Some(EmbedModelFamily::from_model_id(id).as_str().to_string());
                                tel.space_signature = Some(embed_space_signature(id));
                            }
                        }
                        if let Some(nd) = entry
                            .get("dimensions")
                            .or_else(|| entry.get("dim"))
                            .and_then(Value::as_u64)
                            .map(|n| n as usize)
                        {
                            tel.native_dim = Some(nd);
                            self.counters.native_dim.store(nd as u64, Ordering::Relaxed);
                        }
                    }
                }
                self.clear_transient_cold_start_error(&mut tel);
                if tel.last_error.is_some() {
                    tel.ok = false;
                }
            }
        }
        if !tel.ok {
            if let Some((m, max_tok)) = self.probe_tei_info().await {
                self.clear_transient_cold_start_error(&mut tel);
                tel.ok = tel.last_error.is_none();
                tel.max_tokens = tel.max_tokens.or(max_tok);
                if !explicit {
                    self.set_resolved_model(&m);
                    tel.resolved_model = Some(m.clone());
                    tel.model_family =
                        Some(EmbedModelFamily::from_model_id(&m).as_str().to_string());
                    tel.space_signature = Some(embed_space_signature(&m));
                    tel.model = Some(m);
                }
            }
        }
        tel
    }
}

fn parse_embeddings(payload: &Value) -> Result<Vec<Vec<f32>>, GatewayError> {
    let data = payload
        .get("data")
        .and_then(|d| d.as_array())
        .ok_or_else(|| GatewayError::Embed(format!("missing data array: {payload}")))?;

    let mut indexed: Vec<(usize, Vec<f32>)> = Vec::with_capacity(data.len());
    let mut expected_len: Option<usize> = None;
    for (fallback, item) in data.iter().enumerate() {
        let index = item
            .get("index")
            .and_then(|i| i.as_u64())
            .map(|i| i as usize)
            .unwrap_or(fallback);
        let embedding = item
            .get("embedding")
            .and_then(|e| e.as_array())
            .ok_or_else(|| GatewayError::Embed("missing embedding array".into()))?;
        if embedding.is_empty() {
            return Err(GatewayError::Embed("empty embedding vector".into()));
        }
        let mut v = Vec::with_capacity(embedding.len());
        for x in embedding {
            v.push(
                x.as_f64()
                    .ok_or_else(|| GatewayError::Embed("non-numeric embedding value".into()))?
                    as f32,
            );
        }
        if let Some(exp) = expected_len {
            if v.len() != exp {
                return Err(GatewayError::Embed(format!(
                    "inconsistent batch embedding dims: {} vs {exp}",
                    v.len()
                )));
            }
        } else {
            expected_len = Some(v.len());
        }
        indexed.push((index, v));
    }
    indexed.sort_by_key(|(i, _)| *i);
    Ok(indexed.into_iter().map(|(_, v)| v).collect())
}

// ── async backfill ──────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct EmbedJob {
    pub mem_id: String,
    pub project: String,
    pub chunks: Vec<crate::chunking::PreparedChunk>,
}

impl EmbedJob {
    pub fn from_new_block(block: &crate::db::models::NewMemoryBlock) -> Self {
        Self::from_new_block_with_target(block, crate::chunking::DEFAULT_PROSE_CHUNK_TARGET_CHARS)
    }

    pub fn from_new_block_with_target(
        block: &crate::db::models::NewMemoryBlock,
        prose_target_chars: usize,
    ) -> Self {
        Self {
            mem_id: block.mem_id.clone(),
            project: block.project.clone(),
            chunks: crate::chunking::chunk_new_block_with_target(block, prose_target_chars),
        }
    }

    pub fn from_memory_block(block: &crate::db::models::MemoryBlock) -> Self {
        Self::from_memory_block_with_target(
            block,
            crate::chunking::DEFAULT_PROSE_CHUNK_TARGET_CHARS,
        )
    }

    pub fn from_memory_block_with_target(
        block: &crate::db::models::MemoryBlock,
        prose_target_chars: usize,
    ) -> Self {
        Self {
            mem_id: block.mem_id.clone(),
            project: block.project.clone(),
            chunks: crate::chunking::chunk_memory_block_with_target(block, prose_target_chars),
        }
    }
}

/// Defer background embedding batches when an LLM request is active on a
/// shared single-process server (e.g. Ollama / LM Studio), reading `embed_defer_secs`
/// live so runtime Settings changes apply immediately.
pub(crate) async fn defer_while_llm_active(
    activity: &crate::activity::ActivityRegistry,
    runtime: &Arc<std::sync::RwLock<Arc<Config>>>,
) {
    let live = runtime.read().ok().map(|g| Arc::clone(&g));
    let Some(cfg) = live else {
        return;
    };
    let defer_secs = cfg.embed_defer_secs;
    if defer_secs > 0 && crate::config::same_host_port(&cfg.embed_url, &cfg.upstream_url) {
        let limit = Duration::from_secs(defer_secs);
        let mut waited = Duration::ZERO;
        let mut logged = false;
        while activity.active_request_count() > 0 && waited < limit {
            if !logged {
                logged = true;
                tracing::debug!(
                    defer_secs,
                    "embedding batch deferred while an LLM request is active"
                );
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            waited += Duration::from_millis(250);
        }
    }
}

/// Spawn the background embedder. Returns the bounded sender: `try_send` never
/// blocks the request path, and a full queue drops work (the block stays
/// lexically searchable, and a later `reindex --embed` or backfill fills it in).
pub fn spawn_embed_worker(
    pool: PgPool,
    client: Arc<std::sync::RwLock<Option<EmbedClient>>>,
    capacity: usize,
    activity: crate::activity::ActivityRegistry,
    runtime: Arc<std::sync::RwLock<Arc<Config>>>,
) -> mpsc::Sender<EmbedJob> {
    let (tx, rx) = mpsc::channel::<EmbedJob>(capacity);
    tokio::spawn(async move {
        embed_worker_loop(pool, client, rx, activity, runtime).await;
    });
    tx
}

async fn embed_worker_loop(
    pool: PgPool,
    client_slot: Arc<std::sync::RwLock<Option<EmbedClient>>>,
    mut rx: mpsc::Receiver<EmbedJob>,
    activity: crate::activity::ActivityRegistry,
    runtime: Arc<std::sync::RwLock<Arc<Config>>>,
) {
    let batch_size = 16;
    let mut cached_bank: Option<Arc<crate::csls::QueryBank>> = None;
    let mut last_synced_sig: Option<String> = None;
    while let Some(first) = rx.recv().await {
        let mut jobs = vec![first];
        while jobs.len() < batch_size {
            match rx.try_recv() {
                Ok(job) => jobs.push(job),
                Err(_) => break,
            }
        }
        let active_client = client_slot.read().ok().and_then(|g| g.clone());
        let Some(client) = active_client else {
            continue;
        };
        defer_while_llm_active(&activity, &runtime).await;
        let current_sig = client.space_signature();
        if current_sig != "auto" && last_synced_sig.as_deref() != Some(current_sig.as_str()) {
            match store::sync_embed_space_signature(&pool, &current_sig).await {
                Ok(_) => last_synced_sig = Some(current_sig.clone()),
                Err(err) => tracing::warn!(
                    error = %err,
                    sig = %current_sig,
                    "failed to sync embed space signature; will retry on next batch"
                ),
            }
        }
        let need_refresh = cached_bank
            .as_ref()
            .is_none_or(|b| b.space_signature() != current_sig);
        if need_refresh {
            match crate::csls::ensure_query_bank(&pool, &client).await {
                Ok(bank) => cached_bank = bank,
                Err(e) => {
                    tracing::debug!(error = %e, "CSLS query bank unavailable during worker batch; leaving hub_baseline NULL");
                }
            }
        }
        let bank_ref = cached_bank.as_deref();
        if let Err(e) = embed_batch_with_bank(&pool, &client, &jobs, bank_ref).await {
            tracing::warn!(error = %e, count = jobs.len(), "embedding batch failed; retrying once");
            tokio::time::sleep(Duration::from_millis(400)).await;
            if let Err(e) = embed_batch_with_bank(&pool, &client, &jobs, bank_ref).await {
                tracing::warn!(error = %e, count = jobs.len(), "embedding batch dropped");
            }
        }
    }
    tracing::debug!("embed worker stopped");
}

/// Flatten all sub-chunks across `jobs` into batched HTTP `embed_documents`
/// calls and assemble per-block `EncodedBlockChunks` + compatibility L2 centroids.
pub async fn encode_jobs_with_client(
    client: &EmbedClient,
    jobs: &[EmbedJob],
) -> Result<Vec<crate::db::models::EncodedBlockChunks>, GatewayError> {
    encode_jobs_with_client_and_bank(client, jobs, None).await
}

/// Same as [`encode_jobs_with_client`], computing per-chunk `hub_baseline` on
/// the fly when a CSLS [`crate::csls::QueryBank`] is available.
pub async fn encode_jobs_with_client_and_bank(
    client: &EmbedClient,
    jobs: &[EmbedJob],
    query_bank: Option<&crate::csls::QueryBank>,
) -> Result<Vec<crate::db::models::EncodedBlockChunks>, GatewayError> {
    if jobs.is_empty() {
        return Ok(Vec::new());
    }
    let total_chunks: usize = jobs.iter().map(|j| j.chunks.len()).sum();
    let mut flat_texts = Vec::with_capacity(total_chunks);
    for job in jobs {
        for ch in &job.chunks {
            flat_texts.push(ch.embed_text.clone());
        }
    }
    if flat_texts.is_empty() {
        return Ok(Vec::new());
    }

    let vectors = client.embed_documents(&flat_texts).await?;
    if vectors.len() != flat_texts.len() {
        return Err(GatewayError::Embed(format!(
            "embedding count mismatch: sent {}, received {}",
            flat_texts.len(),
            vectors.len()
        )));
    }

    let mut out = Vec::with_capacity(jobs.len());
    let mut offset = 0usize;
    for job in jobs {
        let count = job.chunks.len();
        if count == 0 {
            continue;
        }
        let slice = &vectors[offset..offset + count];
        offset += count;

        let Some((centroid, raw_dim)) = crate::chunking::centroid_halfvec(slice) else {
            continue;
        };
        let encoded_chunks = job
            .chunks
            .iter()
            .zip(slice.iter())
            .map(|(ch, raw_vec)| {
                let embedding = to_storage_halfvec(raw_vec).0;
                let hub_baseline = query_bank.map(|b| b.hub_baseline_halfvec(&embedding));
                crate::db::models::EncodedChunk {
                    chunk_idx: ch.chunk_idx,
                    line_start: ch.line_start,
                    line_end: ch.line_end,
                    chunk_chars: ch.chunk_chars,
                    embedding,
                    hub_baseline,
                }
            })
            .collect();

        out.push(crate::db::models::EncodedBlockChunks {
            mem_id: job.mem_id.clone(),
            project: job.project.clone(),
            centroid,
            raw_dim,
            chunks: encoded_chunks,
        });
    }
    Ok(out)
}

pub async fn embed_batch(
    pool: &PgPool,
    client: &EmbedClient,
    jobs: &[EmbedJob],
) -> Result<(), GatewayError> {
    embed_batch_with_bank(pool, client, jobs, None).await
}

pub async fn embed_batch_with_bank(
    pool: &PgPool,
    client: &EmbedClient,
    jobs: &[EmbedJob],
    query_bank: Option<&crate::csls::QueryBank>,
) -> Result<(), GatewayError> {
    if jobs.is_empty() {
        return Ok(());
    }
    let pairs: Vec<(String, String)> = jobs
        .iter()
        .map(|j| (j.mem_id.clone(), j.project.clone()))
        .collect();
    let live = store::filter_existing_block_pairs(pool, &pairs).await?;
    let live_jobs: Vec<EmbedJob> = jobs
        .iter()
        .filter(|j| {
            live.contains(&(
                sfoltire_core::strip_nul(&j.mem_id),
                sfoltire_core::strip_nul(&j.project),
            ))
        })
        .cloned()
        .collect();
    let skipped = jobs.len() - live_jobs.len();
    if skipped > 0 {
        tracing::debug!(
            skipped,
            remaining = live_jobs.len(),
            "dropped orphaned embedding jobs for deleted blocks"
        );
    }
    if live_jobs.is_empty() {
        return Ok(());
    }
    let encoded = encode_jobs_with_client_and_bank(client, &live_jobs, query_bank).await?;
    if encoded.is_empty() {
        return Ok(());
    }
    store::replace_block_chunks_and_centroids(pool, &encoded).await?;
    tracing::debug!(
        blocks = encoded.len(),
        "embedded memory blocks and sub-chunks"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn zero_padding_preserves_exact_cosine_similarity() {
        let a = vec![0.6f32, 0.8, -0.5, 0.2];
        let b = vec![-0.3f32, 0.9, 0.1, 0.4];
        let norm_a = a.iter().map(|x| x * x).sum::<f32>().sqrt();
        let norm_b = b.iter().map(|x| x * x).sum::<f32>().sqrt();
        let cos_orig: f32 =
            a.iter().zip(b.iter()).map(|(x, y)| x * y).sum::<f32>() / (norm_a * norm_b);

        let (ha, dim_a) = to_storage_halfvec(&a);
        let (hb, dim_b) = to_storage_halfvec(&b);
        assert_eq!(dim_a, 4);
        assert_eq!(dim_b, 4);
        assert_eq!(ha.as_slice().len(), PG_EMBED_DIM);
        assert_eq!(hb.as_slice().len(), PG_EMBED_DIM);

        let dot_padded: f32 = ha
            .as_slice()
            .iter()
            .zip(hb.as_slice().iter())
            .map(|(x, y)| x.to_f32() * y.to_f32())
            .sum();
        assert!(
            (dot_padded - cos_orig).abs() < 2e-3,
            "padded cosine {dot_padded} != original {cos_orig}"
        );
    }

    #[test]
    fn task_instruction_and_model_family_adapters_work_across_families() {
        assert!(supports_task_instruction("microsoft/harrier-oss-v1-0.6b"));
        assert!(supports_task_instruction("Qwen/Qwen3-Embedding-0.6B"));
        assert!(!supports_task_instruction("nomic-embed-text"));
        assert_eq!(
            EmbedModelFamily::from_model_id("nomic-ai/nomic-embed-text-v1.5"),
            EmbedModelFamily::NomicAsymmetric
        );
        assert_eq!(
            EmbedModelFamily::from_model_id("intfloat/multilingual-e5-large"),
            EmbedModelFamily::E5Asymmetric
        );
        assert_eq!(
            EmbedModelFamily::from_model_id("BAAI/bge-m3"),
            EmbedModelFamily::Symmetric
        );

        let mut cfg = Config {
            embed_model: "microsoft/harrier-oss-v1-0.6b".to_string(),
            ..Config::default()
        };
        let harrier = EmbedClient::from_config(&cfg).expect("harrier client");

        let q_body = harrier.build_request_body(
            &["find fn".to_string()],
            "query",
            Some(CODE_QUERY_INSTRUCTION),
        );
        assert_eq!(
            q_body.get("instruction").and_then(|v| v.as_str()),
            Some(CODE_QUERY_INSTRUCTION)
        );

        let doc_body = harrier.build_request_body(
            &["fn foo() {}".to_string()],
            "document",
            Some(CODE_QUERY_INSTRUCTION),
        );
        assert!(doc_body.get("instruction").is_none());

        cfg.embed_model = "nomic-embed-text".to_string();
        let nomic = EmbedClient::from_config(&cfg).expect("nomic client");
        let nomic_q = nomic.build_request_body(&["find fn".to_string()], "query", None);
        assert!(nomic_q.get("instruction").is_none());
        assert_eq!(nomic_q["input"][0].as_str(), Some("search_query: find fn"));
        let nomic_d = nomic.build_request_body(&["fn foo()".to_string()], "document", None);
        assert_eq!(
            nomic_d["input"][0].as_str(),
            Some("search_document: fn foo()")
        );
    }

    #[test]
    fn space_signature_is_invariant_across_quantizations_but_distinct_across_models() {
        assert_eq!(
            embed_space_signature("microsoft/harrier-oss-v1-0.6b"),
            embed_space_signature("onnx-community/harrier-oss-v1-0.6b-ONNX-int8")
        );
        assert_eq!(
            embed_space_signature("BAAI/bge-m3-FP16"),
            embed_space_signature("bge-m3-q4_k_m-gguf")
        );
        assert_ne!(
            embed_space_signature("microsoft/harrier-oss-v1-0.6b"),
            embed_space_signature("onnx-community/harrier-oss-v1-270m-ONNX")
        );
        assert_ne!(
            embed_space_signature("microsoft/harrier-oss-v1-0.6b"),
            embed_space_signature("nomic-embed-text-v1.5")
        );
    }

    #[tokio::test]
    async fn self_heals_on_404_and_falls_back_to_strict_openai_and_pads_768d() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
        let addr = listener.local_addr().expect("addr");

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let body = req.split("\r\n\r\n").nth(1).unwrap_or("");

                    let (status, json_body) = if first_line.starts_with("GET /health ") {
                        ("404 Not Found", r#"{"detail":"no health"}"#.to_string())
                    } else if first_line.starts_with("GET /v1/models ") {
                        (
                            "200 OK",
                            r#"{"object":"list","data":[{"id":"nomic-embed-text","dimensions":768}]}"#
                                .to_string(),
                        )
                    } else if first_line.starts_with("POST /v1/embeddings ") {
                        if body.contains("\"wrong-model\"") {
                            (
                                "404 Not Found",
                                r#"{"detail":"model 'wrong-model' not served"}"#.to_string(),
                            )
                        } else if body.contains("input_type") || body.contains("dimensions") {
                            (
                                "422 Unprocessable Entity",
                                r#"{"detail":"extra fields forbidden"}"#.to_string(),
                            )
                        } else {
                            let vec_str = vec!["0.1"; 768].join(",");
                            (
                                "200 OK",
                                format!(r#"{{"data":[{{"index":0,"embedding":[{vec_str}]}}]}}"#),
                            )
                        }
                    } else {
                        ("404 Not Found", "{}".to_string())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json_body}",
                        json_body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });

        let cfg = Config {
            embed_url: format!("http://{addr}/v1"),
            embed_model: "wrong-model".to_string(),
            embed_dim: 1024,
            ..Config::default()
        };
        let client = EmbedClient::from_config(&cfg).expect("client");
        let vec = client
            .embed_query("check clinical wal")
            .await
            .expect("auto-healed embed");
        assert_eq!(vec.len(), 768);
        assert_eq!(client.resolved_model_name(), "nomic-embed-text");
        assert_eq!(client.failed_batches(), 0);
        assert!(client.last_error().is_none());
        let (hv, raw_dim) = to_storage_halfvec(&vec);
        assert_eq!(raw_dim, 768);
        assert_eq!(hv.as_slice().len(), PG_EMBED_DIM);
    }

    async fn spawn_ollama_models_mock(
        models: &'static str,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let (status, json_body) = if first_line.starts_with("GET /v1/models ") {
                        ("200 OK", models.to_string())
                    } else {
                        ("404 Not Found", r#"{"detail":"not found"}"#.to_string())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json_body}",
                        json_body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (format!("http://{addr}/v1"), handle)
    }

    #[tokio::test]
    async fn probe_telemetry_preserves_an_explicit_model_on_a_mixed_ollama_endpoint() {
        let (embed_url, server) = spawn_ollama_models_mock(
            r#"{"object":"list","data":[{"id":"qwen3.5:4b"},{"id":"nomic-embed-text"},{"id":"mxbai-embed-large"}]}"#,
        )
        .await;
        let cfg = Config {
            embed_url,
            embed_model: "BAAI/bge-m3".to_string(),
            embed_dim: 1024,
            ..Config::default()
        };
        let client = EmbedClient::from_config(&cfg).expect("client");
        let tel = client.probe_telemetry().await;
        server.abort();

        assert!(tel.ok);
        assert_eq!(tel.resolved_model.as_deref(), Some("BAAI/bge-m3"));
        assert_eq!(tel.model.as_deref(), Some("BAAI/bge-m3"));
        assert_eq!(tel.model_family.as_deref(), Some("symmetric"));
        assert_eq!(
            tel.space_signature.as_deref(),
            Some(embed_space_signature("BAAI/bge-m3").as_str())
        );
        assert_eq!(client.resolved_model_name(), "BAAI/bge-m3");
    }

    #[tokio::test]
    async fn probe_telemetry_auto_selects_the_embedding_model_from_a_mixed_list() {
        let (embed_url, server) = spawn_ollama_models_mock(
            r#"{"object":"list","data":[{"id":"qwen3.5:4b"},{"id":"nomic-embed-text","dimensions":768},{"id":"mxbai-embed-large"}]}"#,
        )
        .await;
        let cfg = Config {
            embed_url,
            embed_model: "auto".to_string(),
            embed_dim: 1024,
            ..Config::default()
        };
        let client = EmbedClient::from_config(&cfg).expect("client");
        let tel = client.probe_telemetry().await;
        server.abort();

        assert!(tel.ok);
        assert_eq!(tel.resolved_model.as_deref(), Some("nomic-embed-text"));
        assert_eq!(tel.model_family.as_deref(), Some("nomic-asymmetric"));
        assert_eq!(client.resolved_model_name(), "nomic-embed-text");
        assert_eq!(tel.native_dim, Some(768));
    }

    #[test]
    fn space_signature_normalizes_quantized_suffixes_and_ollama_tags() {
        assert_eq!(
            embed_space_signature("microsoft/harrier-oss-v1-0.6b"),
            "harrier-oss-v1-0.6b"
        );
        assert_eq!(
            embed_space_signature("onnx-community/harrier-oss-v1-0.6b-ONNX-quantized"),
            "harrier-oss-v1-0.6b"
        );
        assert_eq!(
            embed_space_signature("harrier-oss-v1-0.6b:latest"),
            "harrier-oss-v1-0.6b"
        );
        assert_eq!(
            embed_space_signature("harrier-oss-v1-0.6b:q8_0"),
            "harrier-oss-v1-0.6b"
        );
        assert_eq!(embed_space_signature("bge-m3_quantized:fp16"), "bge-m3");
        assert_eq!(
            embed_space_signature("harrier-oss-v1-0.6B-Q4_K_M.gguf"),
            "harrier-oss-v1-0.6b"
        );
        assert_eq!(
            embed_space_signature("Qwen3-Embedding-0.6B-Q8_0.gguf"),
            "qwen3-embedding-0.6b"
        );
        assert_eq!(embed_space_signature("bge-m3-q8_0.gguf"), "bge-m3");
    }

    #[tokio::test]
    async fn tei_style_empty_health_falls_back_to_info_for_telemetry_and_discovery() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/health"))
            .respond_with(ResponseTemplate::new(200).set_body_string(""))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "model_id": "BAAI/bge-m3",
                "max_input_length": 8192
            })))
            .mount(&server)
            .await;

        let cfg = Config {
            embed_url: server.uri(),
            embed_model: "auto".to_string(),
            embed_dim: 1024,
            ..Config::default()
        };
        let client = EmbedClient::from_config(&cfg).expect("client");

        let tel = client.probe_telemetry().await;
        assert!(tel.ok);
        assert_eq!(tel.model.as_deref(), Some("BAAI/bge-m3"));
        assert_eq!(tel.resolved_model.as_deref(), Some("BAAI/bge-m3"));
        assert_eq!(tel.model_family.as_deref(), Some("symmetric"));
        assert_eq!(tel.space_signature.as_deref(), Some("bge-m3"));
        assert_eq!(tel.max_tokens, Some(8192));

        let discovered = client.discover_remote_model().await;
        assert_eq!(discovered, Some(("BAAI/bge-m3".to_string(), None)));
    }

    #[tokio::test]
    async fn info_only_endpoint_recovers_telemetry_when_health_and_models_404() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/health"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/info"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "model_id": "microsoft/harrier-oss-v1-0.6b",
                "max_input_length": 512
            })))
            .mount(&server)
            .await;

        let cfg = Config {
            embed_url: server.uri(),
            embed_model: "auto".to_string(),
            embed_dim: 1024,
            ..Config::default()
        };
        let client = EmbedClient::from_config(&cfg).expect("client");

        let tel = client.probe_telemetry().await;
        assert!(tel.ok);
        assert_eq!(tel.model.as_deref(), Some("microsoft/harrier-oss-v1-0.6b"));
        assert_eq!(tel.model_family.as_deref(), Some("instruct-query-only"));
        assert_eq!(tel.space_signature.as_deref(), Some("harrier-oss-v1-0.6b"));
        assert_eq!(tel.max_tokens, Some(512));
    }

    #[tokio::test]
    async fn probe_telemetry_reports_not_ok_when_info_returns_error() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        for status in [404u16, 500u16] {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/health"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/v1/models"))
                .respond_with(ResponseTemplate::new(404))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/info"))
                .respond_with(ResponseTemplate::new(status))
                .mount(&server)
                .await;

            let cfg = Config {
                embed_url: server.uri(),
                embed_model: "auto".to_string(),
                embed_dim: 1024,
                ..Config::default()
            };
            let client = EmbedClient::from_config(&cfg).expect("client");
            let tel = client.probe_telemetry().await;
            assert!(
                !tel.ok,
                "status {status} on /info must keep tel.ok == false"
            );
        }
    }
}
