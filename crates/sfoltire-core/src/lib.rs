//! `sfoltire-core` — pure, I/O-free domain logic.
//!
//! Everything in this crate is deterministic, synchronous and free of database or
//! network access, which makes it cheap to unit-test exhaustively. The gateway
//! crate composes these pieces around PostgreSQL and the local model services.

pub mod adapters;
pub mod ast_eviction;
pub mod canonical;
pub mod contracts;
pub mod epoch;
pub mod failed_attempts;
pub mod fusion;
pub mod graph;
pub mod neardup;
pub mod redact;
pub mod refold;
pub mod regex_guard;
pub mod rollup;
pub mod selroute;
pub mod semantic;
pub mod truth_adjudication;
pub mod types;

pub use adapters::{ReasoningAdapter, ReasoningStyle};
pub use ast_eviction::{
    analyze_subtasks, compute_l_work_with_page_faults, detect_subtask_boundary,
    extract_recent_tool_call_paths, format_subtask_tombstone, AstDistanceMap, SubtaskAnalysis,
    SubtaskBoundary,
};
pub use canonical::{
    canonicalize_terminal, sanitize_json_nuls, strip_hanzi, strip_nul, summarize_json_array,
    truncate_chars, CanonicalOptions,
};
pub use contracts::{
    check_code_syntax, collapse_box_runs, detect_identifier_drift, expand_live_macros,
    identifier_skeleton,
};
pub use epoch::{BackendKind, EpochPolicy};
pub use fusion::{dbsf_fuse, rrf_fuse, WeightedRanking};
pub use graph::{personalized_pagerank, CodeGraph, PprConfig};
pub use redact::{redact_json_secrets, redact_secrets, redact_secrets_cow, REDACTED_MARKER};
pub use refold::{
    compute_watermark_tokens, is_error_signal_line, is_folded_stub, plan_refold, FoldingDecision,
    RefoldConfig, RefoldInput,
};
pub use semantic::{cosine, estimate_tokens, mmr_select, LexicalLoop, Segmenter, SemanticLoop};
pub use truth_adjudication::{
    adjudicate_cluster_graph, build_blind_dossier, detect_contradiction,
    evaluate_dual_pass_verdict, extract_trgm_tokens, infer_model_family, normalize_scope_map,
    scope_hash_prefix, scope_map_from_json, scope_map_to_json, scopes_compatible,
    AdjudicationState, BlindCandidateInput, BlindDossier, BlindPassView, BlindQuote, BlindSlot,
    BuiltBlindDossier, ContradictionMatch, DualPassVerdict, EvidenceTier, FactNode, Polarity,
    PropositionSnapshot, SlotMapping, TruthEdgeKind, TruthGraphEdge, VerifiedQuoteInput,
};
pub use types::{BlockKind, FoldedBlock};
