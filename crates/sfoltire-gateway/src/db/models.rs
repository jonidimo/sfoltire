use chrono::{DateTime, Utc};
use pgvector::HalfVector;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct Session {
    pub id: Uuid,
    pub project: String,
    pub model: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub is_active: bool,
    #[serde(default)]
    pub folded_mem_ids: Vec<String>,
    #[serde(default)]
    pub last_prompt_chars: i32,
    #[serde(default)]
    pub last_prompt_tokens: i32,
    #[serde(default)]
    pub last_cached_tokens: i32,
    /// Resolved context window for this session's current upstream+model
    /// (S3). NULL = not resolved yet; never a synthetic estimate.
    #[serde(default)]
    pub max_ctx_tokens: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct ProjectRecord {
    pub project: String,
    pub title: String,
    pub description: String,
    pub source_kind: String,
    pub root_path: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct Message {
    pub id: i64,
    pub session_id: Uuid,
    pub role: String,
    pub raw_content: String,
    pub reasoning: Option<String>,
    pub prompt_tokens: Option<i32>,
    pub cached_tokens: Option<i32>,
    pub ttft_ms: Option<i32>,
    pub tok_s: Option<f32>,
    pub folded_blocks: Option<serde_json::Value>,
    pub pruned: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default)]
pub struct NewMessage {
    pub session_id: Uuid,
    pub role: String,
    pub raw_content: String,
    pub reasoning: Option<String>,
    pub prompt_tokens: Option<i32>,
    pub cached_tokens: Option<i32>,
    pub ttft_ms: Option<i32>,
    pub tok_s: Option<f32>,
    pub folded_blocks: Option<serde_json::Value>,
    pub pruned: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct MemoryBlock {
    pub mem_id: String,
    pub project: String,
    pub source_kind: String,
    pub path: String,
    pub symbol: String,
    pub line_start: i32,
    pub line_end: i32,
    pub raw_content: String,
    pub folded_summary: String,
    #[serde(skip)]
    pub content_sha256: Vec<u8>,
    /// Compatibility L2-normalized centroid across this block's sub-chunks
    /// (retained for `/health` counters, diagnostics, and legacy callers).
    /// `memory_block_chunks` is the authoritative vector index.
    #[serde(skip)]
    pub embedding: Option<HalfVector>,
    pub priority: f32,
    #[sqlx(default)]
    #[serde(default)]
    pub session_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct NewMemoryBlock {
    pub mem_id: String,
    pub project: String,
    pub source_kind: String,
    pub path: String,
    pub symbol: String,
    pub line_start: i32,
    pub line_end: i32,
    pub raw_content: String,
    pub folded_summary: String,
    pub content_sha256: Vec<u8>,
    /// Optional inline single-vector embedding (used by synthetic benchmarks/tests)
    /// or compatibility L2-normalized chunk centroid shim.
    pub embedding: Option<HalfVector>,
    pub priority: f32,
    pub session_id: Option<Uuid>,
}

impl NewMemoryBlock {
    pub fn from_folded(block: &sfoltire_core::FoldedBlock, project: &str) -> Self {
        Self {
            mem_id: block.mem_id.clone(),
            project: project.to_string(),
            source_kind: block.kind.as_str().to_string(),
            path: block.path.clone(),
            symbol: block.symbol.clone(),
            line_start: block.line_start,
            line_end: block.line_end,
            raw_content: block.raw_content.clone(),
            folded_summary: block.summary.clone(),
            content_sha256: hex::decode(&block.content_sha256).unwrap_or_default(),
            embedding: None,
            priority: 0.0,
            session_id: None,
        }
    }

    pub fn text_for_embedding(&self) -> String {
        let mut s = String::with_capacity(
            self.path.len() + self.symbol.len() + self.folded_summary.len() + 64,
        );
        let summary = self.folded_summary.trim();
        let include_path = !self.path.is_empty() && !summary.contains(&self.path);
        let include_symbol = !self.symbol.is_empty()
            && !summary.starts_with(&self.symbol)
            && !summary.contains(&format!(" {}", self.symbol));
        if include_path {
            s.push_str(&self.path);
            s.push('\n');
        }
        if include_symbol {
            s.push_str(&self.symbol);
            s.push('\n');
        }
        if !summary.is_empty() {
            s.push_str(summary);
            s.push('\n');
        }
        s.push_str(self.raw_content.as_str());
        // The CPU embedder caps input at 512 tokens; code tokenises near 3.5
        // chars/token, so 1 600 chars stays comfortably below the limit.
        sfoltire_core::truncate_chars(&s, EMBED_TEXT_MAX_CHARS).to_string()
    }
}

/// Character cap for `text_for_embedding` (~400 tokens of mixed prose/code).
pub const EMBED_TEXT_MAX_CHARS: usize = 1_600;

#[derive(Debug, Clone)]
pub struct EncodedChunk {
    pub chunk_idx: i16,
    pub line_start: i32,
    pub line_end: i32,
    pub chunk_chars: i32,
    pub embedding: HalfVector,
    pub hub_baseline: Option<f32>,
}

/// Prepared sub-chunks + compatibility L2 centroid for atomic persistence into
/// `memory_block_chunks` and `memory_blocks.embedding`.
#[derive(Debug, Clone)]
pub struct EncodedBlockChunks {
    pub mem_id: String,
    pub project: String,
    pub centroid: HalfVector,
    pub raw_dim: i16,
    pub chunks: Vec<EncodedChunk>,
}

#[derive(Debug, Clone)]
pub struct NewCodeEdge {
    pub project: String,
    pub src_mem_id: String,
    pub dst_mem_id: String,
    pub edge_kind: String,
    pub weight: f32,
}

#[derive(Debug, Clone, FromRow)]
pub struct CodeEdge {
    pub src_mem_id: String,
    pub dst_mem_id: String,
    pub edge_kind: String,
    pub weight: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct TruthFact {
    pub id: i64,
    pub project: String,
    pub subject: String,
    pub predicate: String,
    pub value_json: serde_json::Value,
    pub truth_status: String,
    pub supersedes_id: Option<i64>,
    pub depends_on_paths: Option<Vec<String>>,
    pub evidence_type: String,
    pub evidence_ref: String,
    #[serde(default)]
    pub author_agent: String,
    #[serde(default)]
    pub author_model: String,
    #[serde(default)]
    pub session_id: Option<Uuid>,
    #[serde(default = "default_confidence")]
    pub confidence: f32,
    pub valid_from: DateTime<Utc>,
    pub invalidated_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// Forward causal pointer (`id` of the newer fact that superseded/revoked
    /// this row), populated when `include_revoked` is active.
    #[sqlx(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<i64>,
    /// Explicit `[REVOKED <ts> | superseded_by=<id>]` label populated when
    /// `include_revoked` is active and `invalidated_at.is_some()`.
    #[sqlx(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_tag: Option<String>,
    /// Truth Ledger v2 adjudication state (`VERIFIED_TRUE`, `FALSIFIED`,
    /// `SUPERSEDED`, `CLAIMED`, `STALE`, `CONTESTED`, `CONSENSUS_SUPPORTED`).
    #[sqlx(default)]
    #[serde(default = "default_adjudication_state")]
    pub adjudication_state: String,
    /// Evidence lattice tier (`0` = LLM assertion .. `3` = deterministic witness).
    #[sqlx(default)]
    #[serde(default)]
    pub evidence_tier: i16,
    /// Bounded ATMS conditional scope JSON object.
    #[sqlx(default)]
    #[serde(
        default = "default_scope_json",
        skip_serializing_if = "is_empty_scope_json"
    )]
    pub scope_json: serde_json::Value,
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic_cluster_id: Option<i64>,
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposition_text: Option<String>,
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polarity: Option<String>,
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub falsifier_text: Option<String>,
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crux_cmd: Option<String>,
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub author_family: String,
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downgrade_reason: Option<String>,
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_by: Option<String>,
    #[sqlx(default)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_reason: Option<String>,
}

fn default_confidence() -> f32 {
    1.0
}

fn default_adjudication_state() -> String {
    "CLAIMED".to_string()
}

fn default_scope_json() -> serde_json::Value {
    serde_json::json!({})
}

pub fn is_empty_scope_json(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Null => true,
        serde_json::Value::Object(m) => m.is_empty(),
        _ => false,
    }
}

#[derive(Debug, Clone)]
pub struct NewFact {
    pub project: String,
    pub subject: String,
    pub predicate: String,
    pub value_json: serde_json::Value,
    pub truth_status: String,
    pub depends_on_paths: Vec<String>,
    pub evidence_type: String,
    pub evidence_ref: String,
    pub author_agent: String,
    pub author_model: String,
    pub session_id: Option<Uuid>,
    pub confidence: f32,
}

impl Default for NewFact {
    fn default() -> Self {
        Self {
            project: String::new(),
            subject: String::new(),
            predicate: String::new(),
            value_json: serde_json::Value::Null,
            truth_status: "CLAIMED".to_string(),
            depends_on_paths: Vec::new(),
            evidence_type: "manual".to_string(),
            evidence_ref: String::new(),
            author_agent: String::new(),
            author_model: String::new(),
            session_id: None,
            confidence: 1.0,
        }
    }
}

impl NewFact {
    pub fn claimed(
        project: impl Into<String>,
        subject: impl Into<String>,
        predicate: impl Into<String>,
        value_json: serde_json::Value,
    ) -> Self {
        Self {
            project: project.into(),
            subject: subject.into(),
            predicate: predicate.into(),
            value_json,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TruthAnswer {
    pub current: Option<TruthFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_fact: Option<TruthFact>,
    pub history: Vec<TruthFact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contested: Vec<TruthFact>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scope_qualifications: Vec<TruthFact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_selection_rule: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct BlackboardAuthorStat {
    pub author_agent: String,
    pub author_model: String,
    pub total_facts: i64,
    pub verified_true: i64,
    pub claimed: i64,
    pub falsified: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BlackboardStats {
    pub project: String,
    pub total_facts: i64,
    pub verified_true: i64,
    pub claimed: i64,
    pub contested: i64,
    pub consensus_supported: i64,
    pub falsified: i64,
    pub superseded: i64,
    pub stale: i64,
    pub distinct_agents: i64,
    pub distinct_models: i64,
    pub cross_agent_resolutions: i64,
    pub authors: Vec<BlackboardAuthorStat>,
}

/// Per-signal ranks/scores attached to a fused hit.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Signals {
    pub fts: Option<f64>,
    pub trgm: Option<f64>,
    pub vector: Option<f64>,
    pub ppr: Option<f64>,
    pub rrf: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHit {
    pub mem_id: String,
    pub project: String,
    pub source_kind: String,
    pub path: String,
    pub symbol: String,
    pub line_start: i32,
    pub line_end: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_line_start: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_line_end: Option<i32>,
    pub folded_summary: String,
    pub excerpt: String,
    pub priority: f32,
    pub score: f64,
    pub signals: Signals,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truth_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truth_note: Option<String>,
}

/// Candidate row: just id + raw score, before hydration.
#[derive(Debug, Clone, FromRow)]
pub struct Candidate {
    pub mem_id: String,
    pub score: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(content: &str) -> NewMemoryBlock {
        NewMemoryBlock {
            mem_id: "mem:x".into(),
            project: "p".into(),
            source_kind: "read".into(),
            path: "src/lib.rs".into(),
            symbol: "f".into(),
            line_start: 1,
            line_end: 1,
            raw_content: content.into(),
            folded_summary: "summary".into(),
            content_sha256: vec![0; 32],
            embedding: None,
            priority: 1.0,
            session_id: None,
        }
    }

    #[test]
    fn embedding_text_is_capped_below_the_service_limit() {
        let text = block(&"x".repeat(20_000)).text_for_embedding();
        assert!(text.chars().count() <= EMBED_TEXT_MAX_CHARS);
        assert!(text.starts_with("src/lib.rs\nf\nsummary\nxxx"));
    }

    #[test]
    fn embedding_text_is_unchanged_when_short() {
        assert_eq!(
            block("fn main() {}").text_for_embedding(),
            "src/lib.rs\nf\nsummary\nfn main() {}"
        );
    }

    #[test]
    fn embedding_text_avoids_redundant_path_and_symbol_headers() {
        let mut blk = block("pub fn prune_chat() {}");
        blk.path = "src/service.rs".into();
        blk.symbol = "prune_chat".into();
        blk.folded_summary = "function prune_chat — src/service.rs:10-20".into();
        let txt = blk.text_for_embedding();
        assert!(txt.starts_with("function prune_chat — src/service.rs:10-20\n"));
        assert_eq!(txt.matches("src/service.rs").count(), 1);
        assert_eq!(txt.matches("prune_chat").count(), 2);
    }
}
