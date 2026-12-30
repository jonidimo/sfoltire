//! PostgreSQL-backed integration tests.
//!
//! Every test gets an isolated database created by `#[sqlx::test]`, with
//! `migrations/001_init.sql` applied and `vector` + `pg_trgm` inherited from
//! `template1`. Nothing is mocked: the real schema, real HNSW index and real
//! trigram GIN index are exercised.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pgvector::HalfVector;
use sfoltire_core::FoldedBlock;
use sfoltire_gateway::config::Config;
use sfoltire_gateway::db::models::*;
use sfoltire_gateway::db::{introspect, search, store, truth};
use sfoltire_gateway::service::SearchRequest;
use sfoltire_gateway::Gateway;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

fn gateway(pool: PgPool) -> Gateway {
    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        candidate_limit: 100,
        upstream_max_ctx: Some(0),
        // Milestone batching, high-watermark gating, and admission crushing are
        // tested explicitly in dedicated tests; baseline unit/integration tests
        // assert exact k=3 fold outcomes immediately, so disable gating here.
        refold: sfoltire_core::RefoldConfig {
            stride: 1,
            activate_pct: 0.0,
            admission_crush_chars: 0,
            ..Default::default()
        },
        ..Config::default()
    };
    Gateway::for_tests(cfg, pool)
}

/// Deterministic unit vector: SHA-256 expanded to `dim` bytes, centred on 0.
fn vector_for(text: &str) -> HalfVector {
    let dim = sfoltire_gateway::embed::PG_EMBED_DIM;
    let mut values = Vec::with_capacity(dim);
    let mut counter = 0u32;
    while values.len() < dim {
        let mut hasher = Sha256::new();
        hasher.update(text.as_bytes());
        hasher.update(counter.to_le_bytes());
        for byte in hasher.finalize() {
            values.push((byte as f32 - 127.5) / 127.5);
        }
        counter += 1;
    }
    values.truncate(dim);
    sfoltire_gateway::embed::to_storage_halfvec(&values).0
}

#[allow(clippy::too_many_arguments)]
fn block(
    project: &str,
    kind: &str,
    path: &str,
    symbol: &str,
    content: &str,
    embedding: Option<HalfVector>,
) -> NewMemoryBlock {
    NewMemoryBlock {
        mem_id: FoldedBlock::mem_id_for_salted(content, project),
        project: project.to_string(),
        source_kind: kind.to_string(),
        path: path.to_string(),
        symbol: symbol.to_string(),
        line_start: 1,
        line_end: content.lines().count().max(1) as i32,
        raw_content: content.to_string(),
        folded_summary: format!("{kind} {symbol}"),
        content_sha256: hex::decode(FoldedBlock::content_hash(content)).unwrap_or_default(),
        embedding,
        priority: 1.0,
        session_id: None,
    }
}

// ── sessions + messages ─────────────────────────────────────────────────────

#[sqlx::test(migrations = "../../migrations")]
async fn sessions_and_message_telemetry(pool: PgPool) {
    let gw = gateway(pool.clone());
    let session = gw.ensure_session("test", "qwen4").await.unwrap();
    assert_eq!(session.project, "test");

    // ensure_session is idempotent per project+model.
    let again = gw.ensure_session("test", "qwen4").await.unwrap();
    assert_eq!(session.id, again.id);

    let folded = serde_json::json!([{ "mem_id": "mem:deadbeef", "kind": "tool" }]);
    let user = NewMessage {
        session_id: session.id,
        role: "user".to_string(),
        raw_content: "expand the pruned tool output".to_string(),
        folded_blocks: Some(folded.clone()),
        pruned: true,
        ..Default::default()
    };
    store::insert_message(&pool, &user).await.unwrap();

    let assistant = NewMessage {
        session_id: session.id,
        role: "assistant".to_string(),
        raw_content: "the answer".to_string(),
        reasoning: Some("the reasoning".to_string()),
        prompt_tokens: Some(1200),
        cached_tokens: Some(1024),
        ttft_ms: Some(180),
        tok_s: Some(44.5),
        ..Default::default()
    };
    store::insert_message(&pool, &assistant).await.unwrap();

    let messages = store::messages_for_session(&pool, session.id, 10)
        .await
        .unwrap();
    assert_eq!(messages.len(), 2);
    // newest first
    assert_eq!(messages[0].role, "assistant");
    assert_eq!(messages[0].reasoning.as_deref(), Some("the reasoning"));
    assert_eq!(messages[0].prompt_tokens, Some(1200));
    assert_eq!(messages[0].cached_tokens, Some(1024));
    assert_eq!(messages[0].ttft_ms, Some(180));
    assert!((messages[0].tok_s.unwrap() - 44.5).abs() < 1e-4);
    assert_eq!(messages[1].role, "user");
    assert!(messages[1].pruned);
    assert_eq!(messages[1].folded_blocks.as_ref(), Some(&folded));
}

// ── memory blocks ───────────────────────────────────────────────────────────

#[sqlx::test(migrations = "../../migrations")]
async fn memory_blocks_upsert_embedding_and_project_isolation(pool: PgPool) {
    let original = block(
        "test",
        "read",
        "src/lib.rs",
        "main",
        "fn main() { println!(\"hi\"); }",
        None,
    );
    store::upsert_memory_blocks(&pool, std::slice::from_ref(&original))
        .await
        .unwrap();

    // Re-upserting the same content-addressed id must update, not duplicate.
    let mut updated = original.clone();
    updated.folded_summary = "updated summary".to_string();
    updated.priority = 9.0;
    store::upsert_memory_blocks(&pool, &[updated])
        .await
        .unwrap();
    assert_eq!(store::count_memory_blocks(&pool, "test").await.unwrap(), 1);
    let stored_block = store::get_memory_block(&pool, &original.mem_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored_block.folded_summary, "updated summary");
    assert_eq!(stored_block.priority, 9.0);
    assert!(stored_block.embedding.is_none());

    // The same raw content under another project salts to a different id.
    let other = block("other", "read", "src/lib.rs", "main", "fn main() {}", None);
    assert_ne!(other.mem_id, original.mem_id);

    let hv = vector_for("fn main");
    store::set_embedding(&pool, &original.mem_id, &hv)
        .await
        .unwrap();
    assert_eq!(store::count_embeddings(&pool, "test").await.unwrap(), 1);

    let stored_block = store::get_memory_block(&pool, &original.mem_id)
        .await
        .unwrap()
        .unwrap();
    let stored = stored_block.embedding.expect("embedding set");
    let original_vec = hv.as_slice();
    let stored_vec = stored.as_slice();
    assert_eq!(original_vec.len(), stored_vec.len());
    for (a, b) in original_vec.iter().zip(stored_vec.iter()) {
        assert!(
            (a.to_f32() - b.to_f32()).abs() < 1e-3,
            "halfvec roundtrip drifted"
        );
    }
}

// ── truth ledger ────────────────────────────────────────────────────────────

#[sqlx::test(migrations = "../../migrations")]
async fn truth_ledger_supersedes_falsifies_and_stales(pool: PgPool) {
    let gw = gateway(pool.clone());
    let project = "test";

    // CLAIMED never touches verified truth.
    let claimed = NewFact::claimed(project, "src/a.rs", "exports", serde_json::json!("old"));
    gw.report_fact(claimed).await.unwrap();

    let mut first = NewFact::claimed(
        project,
        "src/a.rs",
        "exports",
        serde_json::json!("safe_write"),
    );
    first.truth_status = "VERIFIED_TRUE".to_string();
    first.depends_on_paths = vec!["src/a.rs".to_string()];
    first.evidence_type = "test".to_string();
    let first = gw.report_fact(first).await.unwrap();
    assert_eq!(first.truth_status, "VERIFIED_TRUE");

    // Same value re-verified: idempotent, same row.
    let again = gw
        .report_fact(NewFact {
            project: project.to_string(),
            subject: first.subject.clone(),
            predicate: first.predicate.clone(),
            value_json: first.value_json.clone(),
            truth_status: "VERIFIED_TRUE".to_string(),
            depends_on_paths: vec!["src/a.rs".to_string()],
            evidence_type: "test".to_string(),
            evidence_ref: "recheck".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(again.id, first.id);
    assert_eq!(again.evidence_ref, "recheck");

    // A new verified value supersedes the previous one.
    let second = gw
        .report_fact(NewFact {
            project: project.to_string(),
            subject: "src/a.rs".to_string(),
            predicate: "exports".to_string(),
            value_json: serde_json::json!("async_write"),
            truth_status: "VERIFIED_TRUE".to_string(),
            depends_on_paths: vec!["src/a.rs".to_string()],
            evidence_type: "test".to_string(),
            evidence_ref: "commit:abc".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(second.supersedes_id, Some(first.id));

    let answer = gw.truth(None, "src/a.rs", Some("exports")).await.unwrap();
    let current = answer.current.expect("current belief");
    assert_eq!(current.id, second.id);
    assert_eq!(current.value_json, serde_json::json!("async_write"));
    // Default (`include_revoked = false`) excludes invalidated/superseded rows.
    assert!(
        answer.history.iter().all(|f| f.invalidated_at.is_none()),
        "default truth_query must hide revoked/superseded rows from history"
    );
    let with_revoked = gw
        .truth_with_options(None, "src/a.rs", Some("exports"), true)
        .await
        .unwrap();
    assert!(with_revoked.history.iter().any(|f| {
        f.id == first.id
            && f.truth_status == "SUPERSEDED"
            && f.invalidated_at.is_some()
            && f.superseded_by == Some(second.id)
            && f.revoked_tag.as_deref().is_some_and(|t| {
                t.starts_with("[REVOKED ") && t.contains(&format!("superseded_by={}", second.id))
            })
    }));

    // Live partial index: only one VERIFIED_TRUE may be valid at a time.
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM truth_facts WHERE project = $1 AND subject = 'src/a.rs' \
         AND truth_status = 'VERIFIED_TRUE' AND invalidated_at IS NULL",
    )
    .bind(project)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(live, 1);

    // STALE propagation: a fact anchored to a changed path, plus one that
    // references it through `evidence_ref`, both go stale recursively.
    let mut dependent = NewFact::claimed(
        project,
        "src/b.rs",
        "calls",
        serde_json::json!("async_write"),
    );
    dependent.truth_status = "VERIFIED_TRUE".to_string();
    dependent.evidence_type = "test".to_string();
    dependent.evidence_ref = format!("fact:{}", second.id);
    let dependent = gw.report_fact(dependent).await.unwrap();

    let staled = truth::propagate_stale(&pool, project, &["src/a.rs".to_string()])
        .await
        .unwrap();
    let staled: HashSet<i64> = staled.into_iter().collect();
    assert!(staled.contains(&second.id), "seed fact not staled");
    assert!(staled.contains(&dependent.id), "dependent fact not staled");

    let answer = gw.truth(None, "src/a.rs", Some("exports")).await.unwrap();
    assert!(answer.current.is_none(), "stale fact must not be current");
    assert!(answer
        .history
        .iter()
        .any(|f| f.id == second.id && f.truth_status == "STALE"));

    // FALSIFIED retires the live belief and leaves a tombstone.
    let falsified = gw
        .report_fact(NewFact {
            project: project.to_string(),
            subject: "src/c.rs".to_string(),
            predicate: "is_async".to_string(),
            value_json: serde_json::json!(true),
            truth_status: "VERIFIED_TRUE".to_string(),
            depends_on_paths: Vec::new(),
            evidence_type: "test".to_string(),
            evidence_ref: String::new(),
            ..Default::default()
        })
        .await
        .unwrap();
    let tombstone = gw
        .report_fact(NewFact {
            project: project.to_string(),
            subject: "src/c.rs".to_string(),
            predicate: "is_async".to_string(),
            value_json: serde_json::json!(false),
            truth_status: "FALSIFIED".to_string(),
            depends_on_paths: Vec::new(),
            evidence_type: "test".to_string(),
            evidence_ref: "investigation".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(tombstone.supersedes_id, Some(falsified.id));
    let answer = gw.truth(None, "src/c.rs", Some("is_async")).await.unwrap();
    assert_eq!(answer.current.unwrap().truth_status, "FALSIFIED");

    // Derived states cannot be reported directly.
    let mut err = NewFact::claimed(project, "x", "y", serde_json::json!(1));
    err.truth_status = "SUPERSEDED".to_string();
    assert!(gw.report_fact(err).await.is_err());
}

// ── hybrid retrieval ────────────────────────────────────────────────────────

#[sqlx::test(migrations = "../../migrations")]
async fn hybrid_search_fuses_four_signals_and_filters(pool: PgPool) {
    let project = "test";

    let rows = vec![
        block(
            project,
            "read",
            "src/storage/embedding.rs",
            "refresh_index",
            "fn refresh_index() { embedding_refresh(); }",
            Some(vector_for("refresh embedding index")),
        ),
        block(
            project,
            "prose",
            "docs/embedding.md",
            "",
            "The embedding index refresh path rebuilds the vector index.",
            Some(vector_for("documentation about embeddings")),
        ),
        block(
            project,
            "bash",
            "src/storage/embedding.rs",
            "",
            "error: cannot refresh embedding index (E0432)",
            None,
        ),
        block(
            project,
            "think",
            "src/storage/embedding.rs",
            "",
            "unrelated reasoning about handlers",
            Some(vector_for("completely different topic")),
        ),
    ];
    store::upsert_memory_blocks(&pool, &rows).await.unwrap();

    // A block with no lexical overlap with the query, reachable only through
    // the code graph (PageRank leg).
    let neighbour = block(
        project,
        "read",
        "src/storage/hnsw.rs",
        "build_hnsw",
        "fn build_hnsw() { /* graph wiring */ }",
        None,
    );
    store::upsert_memory_blocks(&pool, std::slice::from_ref(&neighbour))
        .await
        .unwrap();
    store::insert_edges(
        &pool,
        &[
            NewCodeEdge {
                project: project.to_string(),
                src_mem_id: rows[0].mem_id.clone(),
                dst_mem_id: neighbour.mem_id.clone(),
                edge_kind: "call".to_string(),
                weight: 3.0,
            },
            NewCodeEdge {
                project: project.to_string(),
                src_mem_id: neighbour.mem_id.clone(),
                dst_mem_id: rows[0].mem_id.clone(),
                edge_kind: "define".to_string(),
                weight: 1.0,
            },
        ],
    )
    .await
    .unwrap();

    // Full hybrid query with the vector generated exactly like an embedder would.
    let params = search::SearchParams {
        project: project.to_string(),
        query: "refresh embedding index".to_string(),
        top_k: 10,
        candidate_limit: 100,
        ..Default::default()
    };
    let hits = search::hybrid_search(&pool, &params, Some(&vector_for("refresh embedding index")))
        .await
        .unwrap();
    assert!(!hits.is_empty());
    let ids: Vec<&str> = hits.iter().map(|h| h.mem_id.as_str()).collect();
    assert!(ids.contains(&rows[0].mem_id.as_str()), "fts+vector miss");
    assert!(ids.contains(&rows[1].mem_id.as_str()), "prose leg miss");

    let symbol_hit = hits
        .iter()
        .find(|h| h.mem_id == rows[0].mem_id)
        .expect("symbol block missing");
    assert!(symbol_hit.signals.vector.is_some());
    let prose_hit = hits
        .iter()
        .find(|h| h.mem_id == rows[1].mem_id)
        .expect("prose block missing");
    assert!(prose_hit.signals.fts.is_some());
    assert!(prose_hit.signals.trgm.is_some());

    // The PageRank leg surfaces the graph neighbour, with no shared words.
    let neighbour_hit = hits.iter().find(|h| h.mem_id == neighbour.mem_id);
    assert!(neighbour_hit.is_some(), "ppr neighbour missing: {ids:?}");
    let signals = &neighbour_hit.unwrap().signals;
    assert!(signals.ppr.unwrap_or(0.0) > 0.0);
    assert!(signals.fts.is_none(), "should not match lexically");

    // Kind filter.
    let params = search::SearchParams {
        project: project.to_string(),
        query: "embedding".to_string(),
        top_k: 10,
        candidate_limit: 100,
        source_kinds: Some(vec!["prose".to_string()]),
        ..Default::default()
    };
    let hits = search::hybrid_search(&pool, &params, None).await.unwrap();
    assert!(!hits.is_empty());
    assert!(hits.iter().all(|h| h.source_kind == "prose"));

    // Path prefix filter.
    let params = search::SearchParams {
        project: project.to_string(),
        query: "embedding".to_string(),
        top_k: 10,
        candidate_limit: 100,
        path_prefix: Some("docs/".to_string()),
        ..Default::default()
    };
    let hits = search::hybrid_search(&pool, &params, None).await.unwrap();
    assert!(hits.iter().all(|h| h.path.starts_with("docs/")));

    // Project isolation: another namespace sees nothing.
    let params = search::SearchParams {
        project: "other".to_string(),
        query: "embedding".to_string(),
        top_k: 10,
        ..Default::default()
    };
    let hits = search::hybrid_search(&pool, &params, None).await.unwrap();
    assert!(hits.is_empty());
}

#[sqlx::test(migrations = "../../migrations")]
async fn hybrid_search_via_gateway_hydrates_excerpts(pool: PgPool) {
    let gw = gateway(pool.clone());
    let content =
        "fn parse_request(body: &[u8]) -> Result<Value, Error> { serde_json::from_slice(body) }";
    store::upsert_memory_blocks(
        &pool,
        &[block(
            "test",
            "read",
            "src/http.rs",
            "parse_request",
            content,
            None,
        )],
    )
    .await
    .unwrap();

    let hits = gw
        .search(SearchRequest {
            query: "parse request json".to_string(),
            project: Some("test".to_string()),
            top_k: Some(5),
            source_kinds: None,
            path_prefix: None,
            include_ppr: true,
            exclude_session_folds: false,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].symbol, "parse_request");
    assert!(hits[0].excerpt.contains("serde_json::from_slice"));
    assert_eq!(hits[0].line_start, 1);
}

// ── ReFold pruning → memory ─────────────────────────────────────────────────

#[sqlx::test(migrations = "../../migrations")]
async fn pruning_folds_history_into_memory_without_blocking(pool: PgPool) {
    let gw = gateway(pool.clone());
    let session = gw.ensure_session("test", "qwen4").await.unwrap();

    // k = 3 per kind: the three newest oversized tool outputs stay inline and
    // the fourth (oldest) is folded. Distinct content per block keeps ids apart.
    let big = |tag: &str| -> String {
        (0..200)
            .map(|i| format!("{tag}: downloading crate {i} ... Requirement already satisfied\n"))
            .collect()
    };
    let (a, b, c, d) = (big("A"), big("B"), big("C"), big("D"));
    for text in [&a, &b, &c, &d] {
        assert!(text.len() > 3000);
    }

    let mut body = serde_json::json!({
        "model": "qwen4",
        "messages": [
            { "role": "system", "content": "you are a coding agent" },
            { "role": "user", "content": "fix the build" },
            { "role": "tool", "content": a, "tool_call_id": "call_a" },
            { "role": "tool", "content": b, "tool_call_id": "call_b" },
            { "role": "tool", "content": c, "tool_call_id": "call_c" },
            { "role": "tool", "content": d, "tool_call_id": "call_d" },
            { "role": "user", "content": "thanks" }
        ]
    });

    let outcome = gw.prune_chat_request(&mut body, "test").await.unwrap();
    assert_eq!(outcome.folded.len(), 1, "{:?}", outcome.folded);
    assert_eq!(outcome.kept_large_blocks, 3);
    assert!(outcome.saved_chars > 0);
    let record = &outcome.folded[0];
    assert!(record.mem_id.starts_with("mem:"));
    assert_eq!(record.kind, "tool");

    let rewritten = body["messages"][2]["content"].as_str().unwrap();
    assert!(rewritten.contains("[folded:tool"), "{rewritten}");
    assert!(rewritten.contains(&record.mem_id), "{rewritten}");
    assert!(rewritten.len() < 400, "stub too large: {}", rewritten.len());
    // The three recent tool blocks are untouched.
    assert_eq!(
        body["messages"][3]["content"].as_str().unwrap().len(),
        b.len()
    );

    // Persisted and recallable, even though the embed worker is disabled here.
    let stored = gw.recall(&record.mem_id).await.unwrap().expect("block");
    // `raw_content` is the canonical form (ANSI/progress/duplicate lines
    // removed), not the byte-identical input.
    assert!(stored.raw_content.contains("A: downloading crate"));
    assert!(stored.raw_content.len() > 3000);
    assert_eq!(stored.source_kind, "tool");
    assert!(stored.embedding.is_none());

    gw.record_user_turn(session.id, "thanks", &outcome)
        .await
        .unwrap();
    let messages = store::messages_for_session(&pool, session.id, 10)
        .await
        .unwrap();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].pruned);
    assert!(messages[0].folded_blocks.is_some());

    // Folding the same content again is idempotent: same mem_id, one row,
    // and the stub points at the already-stored block (DeLoop).
    let mut body2 = serde_json::json!({
        "messages": [
            { "role": "user", "content": "fix the build" },
            { "role": "tool", "content": a, "tool_call_id": "call_a" },
            { "role": "tool", "content": b, "tool_call_id": "call_b" },
            { "role": "tool", "content": c, "tool_call_id": "call_c" },
            { "role": "tool", "content": d, "tool_call_id": "call_d" }
        ]
    });
    let outcome2 = gw.prune_chat_request(&mut body2, "test").await.unwrap();
    assert_eq!(outcome2.folded.len(), 1);
    assert_eq!(outcome2.folded[0].mem_id, record.mem_id);
    assert_eq!(store::count_memory_blocks(&pool, "test").await.unwrap(), 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn pruning_classifies_tools_and_folds_replayed_reasoning(pool: PgPool) {
    let gw = gateway(pool.clone());
    let big = |tag: &str| -> String {
        (0..200)
            .map(|i| format!("{tag}: step {i} of the build\n"))
            .collect()
    };
    // Four `bash` outputs and four `read` outputs, oldest first. With one shared
    // `tool` kind the second group would evict the first; classification keeps
    // three of *each* and folds exactly the two oldest.
    let bash: Vec<String> = (0..4).map(|i| big(&format!("bash{i}"))).collect();
    let read: Vec<String> = (0..4).map(|i| big(&format!("read{i}"))).collect();

    let mut calls: Vec<serde_json::Value> = Vec::new();
    for (i, name) in bash
        .iter()
        .map(|_| "bash")
        .chain(read.iter().map(|_| "read"))
        .enumerate()
    {
        calls.push(serde_json::json!({
            "id": format!("call_{i}"),
            "type": "function",
            "function": { "name": name, "arguments": "{}" }
        }));
    }

    let mut messages = vec![
        serde_json::json!({ "role": "user", "content": "index the repo" }),
        serde_json::json!({ "role": "assistant", "content": "", "tool_calls": calls }),
    ];
    for (i, text) in bash.iter().chain(read.iter()).enumerate() {
        messages.push(serde_json::json!({
            "role": "tool",
            "content": text,
            "tool_call_id": format!("call_{i}")
        }));
    }
    // Four active-turn reasoning blocks after the user message: the two newest
    // survive intact while older ones are stripped to 0 tokens without polluting
    // `memory_blocks`, and `content` stays untouched.
    for i in 0..4 {
        messages.push(serde_json::json!({
            "role": "assistant",
            "content": format!("answer {i}"),
            "reasoning_content": big(&format!("think{i}"))
        }));
    }

    let mut body = serde_json::json!({ "messages": messages });
    let outcome = gw.prune_chat_request(&mut body, "test").await.unwrap();

    let mut kinds: Vec<&str> = outcome.folded.iter().map(|r| r.kind.as_str()).collect();
    kinds.sort();
    assert_eq!(kinds, vec!["bash", "read"], "{:?}", outcome.folded);
    assert_eq!(outcome.kept_large_blocks, 6);

    // The two oldest tool outputs are stubs, the three newest of each kind are
    // byte-identical to the input.
    assert!(body["messages"][2]["content"]
        .as_str()
        .unwrap()
        .contains("[folded:bash"));
    assert!(body["messages"][6]["content"]
        .as_str()
        .unwrap()
        .contains("[folded:read"));
    for idx in 3..6 {
        assert_eq!(
            body["messages"][idx]["content"].as_str().unwrap(),
            bash[idx - 2]
        );
    }
    for idx in 7..10 {
        assert_eq!(
            body["messages"][idx]["content"].as_str().unwrap(),
            read[idx - 6]
        );
    }

    // Older active-turn CoT (`10`, `11`) is stripped cleanly; newest two (`12`, `13`) stay intact.
    assert!(body["messages"][10].get("reasoning_content").is_none());
    assert!(body["messages"][11].get("reasoning_content").is_none());
    assert!(body["messages"][12]["reasoning_content"]
        .as_str()
        .unwrap()
        .contains("think2: step 0"));
    assert!(body["messages"][13]["reasoning_content"]
        .as_str()
        .unwrap()
        .contains("think3: step 0"));
    assert_eq!(body["messages"][10]["content"], "answer 0");
    assert_eq!(body["messages"][11]["content"], "answer 1");
}

// ── tree-sitter indexer ────────────────────────────────────────────────────

#[sqlx::test(migrations = "../../migrations")]
async fn indexer_builds_blocks_edges_and_searchable_symbols(pool: PgPool) {
    let gw = gateway(pool.clone());
    let root = std::env::temp_dir()
        .join("sfoltire-tests")
        .join("sfoltire-index-test");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    // `entry` calls `helper` twice on purpose: the two calls collapse to one
    // `(src, dst, "call")` edge. Without deduplication the batch insert hits
    // "ON CONFLICT DO UPDATE cannot affect row a second time" and the whole
    // index fails (this is what broke `index` on the real repo).
    std::fs::write(
        root.join("src/lib.rs"),
        "pub mod util;\n\npub fn entry() {\n    util::helper();\n    util::helper();\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/util.rs"),
        "pub fn helper() -> u32 {\n    let value = compute_offset(3);\n    value + 1\n}\n\nfn compute_offset(x: u32) -> u32 {\n    x * 2\n}\n",
    )
    .unwrap();

    let mut req = sfoltire_gateway::indexer::IndexRequest::new(&root, "test");
    req.embed = false;
    req.prune = true;
    let report = sfoltire_gateway::indexer::index_project(&gw, &req)
        .await
        .unwrap();
    assert_eq!(report.files, 2, "{report:?}");
    assert!(report.symbols >= 3, "{report:?}");
    assert!(report.edges >= 3, "{report:?}");
    assert_eq!(
        store::count_edges(&pool, "test").await.unwrap(),
        report.edges as i64
    );
    let edges = store::edges_for_project(&pool, "test").await.unwrap();
    let mut keys: Vec<_> = edges
        .iter()
        .map(|e| {
            (
                e.src_mem_id.clone(),
                e.dst_mem_id.clone(),
                e.edge_kind.clone(),
            )
        })
        .collect();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), edges.len(), "duplicate edges in code_edges");

    // Re-indexing the same tree must be idempotent and must not abort on the
    // existing rows (ON CONFLICT against a table that already has them).
    let again = sfoltire_gateway::indexer::index_project(&gw, &req)
        .await
        .unwrap();
    assert_eq!(again.blocks, report.blocks, "{again:?}");
    assert_eq!(
        store::count_edges(&pool, "test").await.unwrap(),
        report.edges as i64
    );

    let hits = gw
        .search(SearchRequest {
            query: "compute offset".to_string(),
            project: Some("test".to_string()),
            top_k: Some(5),
            source_kinds: None,
            path_prefix: None,
            include_ppr: true,
            exclude_session_folds: false,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        hits.iter()
            .any(|h| h.path.ends_with("util.rs") && h.symbol.contains("compute_offset")),
        "{hits:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn research_docs_are_opt_in_and_follow_folder_changes(pool: PgPool) {
    let gw = gateway(pool.clone());
    let base = spawn_router(gw.clone()).await;
    let root = std::env::temp_dir().join(format!("sfoltire-research-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    std::fs::write(root.join(".gitignore"), "private.sql\n").unwrap();
    std::fs::write(root.join("private.sql"), "SELECT 1").unwrap();
    std::fs::write(root.join("panel.dta"), "excluded data").unwrap();
    std::fs::write(root.join("binary.R"), b"invalid\0text").unwrap();
    std::fs::write(root.join("notes.md"), "# Notes\n").unwrap();
    let source = "* estimation sample\nkeep if sampleflag == 1\n";
    let file = root.join("src/sample.do");
    std::fs::write(&file, source).unwrap();

    let http = reqwest::Client::new();
    let scan =
        |body: &serde_json::Value| http.post(format!("{base}/v1/projects")).json(body).send();
    let mut body = serde_json::json!({
        "project": "test", "root_path": root, "source_kind": "mixed",
        "index_root": true, "embed": false
    });
    scan(&body).await.unwrap().error_for_status().unwrap();
    assert_eq!(
        store::project_paths(&pool, "test").await.unwrap(),
        ["notes.md"]
    );

    body["include_research_docs"] = true.into();
    scan(&body).await.unwrap().error_for_status().unwrap();
    assert_eq!(
        store::project_paths(&pool, "test").await.unwrap(),
        ["notes.md", "src/sample.do"]
    );
    let hits = gw
        .search(SearchRequest {
            query: "sampleflag".into(),
            project: Some("test".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let hit = hits.iter().find(|h| h.path == "src/sample.do").unwrap();
    let read = || store::get_memory_block(&pool, &hit.mem_id);
    let block = read().await.unwrap().unwrap();
    assert_eq!(block.source_kind, "prose");
    assert_eq!((block.line_start, block.line_end), (1, 2));
    assert_eq!(block.raw_content, source);

    std::fs::write(&file, "keep if revised == 1\n").unwrap();
    scan(&body).await.unwrap().error_for_status().unwrap();
    let edited = read().await.unwrap().unwrap();
    assert_eq!(edited.raw_content, "keep if revised == 1\n");
    assert_eq!(edited.line_end, 1);

    std::fs::remove_file(&file).unwrap();
    scan(&body).await.unwrap().error_for_status().unwrap();
    assert!(read().await.unwrap().is_none());
    assert_eq!(
        store::project_paths(&pool, "test").await.unwrap(),
        ["notes.md"]
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn research_scan_does_not_link_code_as_document_sections(pool: PgPool) {
    let root = std::env::temp_dir().join(format!("sfoltire-graph-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("sample.py"), "def sample():\n    return 1\n").unwrap();
    std::fs::write(root.join("query.sql"), "SELECT 1\n").unwrap();
    let base = spawn_router(gateway(pool.clone())).await;
    let http = reqwest::Client::new();
    let mut body = serde_json::json!({
        "root": root, "project": "test", "include_research_docs": true
    });
    let scan = |body: &serde_json::Value| http.post(format!("{base}/v1/index")).json(body).send();
    scan(&body).await.unwrap().error_for_status().unwrap();
    assert_eq!(
        store::project_paths(&pool, "test").await.unwrap(),
        ["query.sql", "sample.py"]
    );
    let edges = store::edges_for_project(&pool, "test").await.unwrap();
    assert!(edges.iter().any(|e| e.edge_kind == "define"));
    assert!(!edges.iter().any(|e| e.edge_kind.starts_with("doc_")));

    body["include_research_docs"] = false.into();
    scan(&body).await.unwrap().error_for_status().unwrap();
    assert_eq!(
        store::project_paths(&pool, "test").await.unwrap(),
        ["sample.py"]
    );
    assert!(root.join("query.sql").is_file());
    std::fs::remove_dir_all(root).unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn code_files_with_nul_bytes_are_rejected_and_cleaned_on_rescan(pool: PgPool) {
    let gw = gateway(pool.clone());
    let root = std::env::temp_dir().join(format!("sfoltire-nul-code-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let py_file = root.join("mod_ok.py");
    let bad_rs = root.join("binary.rs");
    std::fs::write(&py_file, "def healthy():\n    return 42\n").unwrap();
    std::fs::write(&bad_rs, b"pub fn broken() {\0}\n").unwrap();

    let mut req = sfoltire_gateway::indexer::IndexRequest::new(&root, "nul-proj");
    req.embed = false;
    req.force = true;
    let first = sfoltire_gateway::indexer::index_project(&gw, &req)
        .await
        .unwrap();
    assert_eq!(first.files, 1);
    assert!(first.skipped >= 1);
    assert_eq!(
        store::project_paths(&pool, "nul-proj").await.unwrap(),
        ["mod_ok.py"]
    );

    // Overwrite the previously valid Python file with NUL bytes: rescan must
    // skip it without sending 0x00 to PostgreSQL AND purge its stale DB rows.
    std::fs::write(&py_file, b"def healthy():\n    return '\0'\n").unwrap();
    let second = sfoltire_gateway::indexer::index_project(&gw, &req)
        .await
        .unwrap();
    assert_eq!(second.files, 0);
    assert_eq!(second.deleted, 1);
    assert!(store::project_paths(&pool, "nul-proj")
        .await
        .unwrap()
        .is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn watch_run_initial_code_only_scan_clears_prior_research_entries(pool: PgPool) {
    let gw = gateway(pool.clone());
    let root = std::env::temp_dir().join(format!("sfoltire-watch-res-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("main.py"), "def run():\n    return 1\n").unwrap();
    std::fs::write(root.join("analysis.do"), "summarize y x\n").unwrap();

    let mut initial = sfoltire_gateway::indexer::IndexRequest::new(&root, "watch-proj");
    initial.embed = false;
    initial.include_research_docs = true;
    sfoltire_gateway::indexer::index_project(&gw, &initial)
        .await
        .unwrap();
    assert_eq!(
        store::project_paths(&pool, "watch-proj").await.unwrap(),
        ["analysis.do", "main.py"]
    );

    // `watch::run` performs an initial code-only full scan (`include_research_docs = false`)
    // before entering `follow`, which removes prior research entries as documented.
    let mut opts = sfoltire_gateway::watch::WatchOptions::new(&root, "watch-proj");
    opts.embed = false;
    let watch_gw = gw.clone();
    let watch_handle = tokio::spawn(async move {
        let _ = sfoltire_gateway::watch::run(watch_gw, opts).await;
    });

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let paths = store::project_paths(&pool, "watch-proj").await.unwrap();
        if paths == ["main.py"] {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for watch::run initial scan to clear research files; got {paths:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    watch_handle.abort();
    let _ = watch_handle.await;
    assert!(root.join("analysis.do").is_file());
    std::fs::remove_dir_all(root).unwrap();
}

// ── HTTP proxy ──────────────────────────────────────────────────────────────

#[sqlx::test(migrations = "../../migrations")]
async fn proxy_passes_sse_through_and_records_telemetry(pool: PgPool) {
    let mock = MockServer::start().await;
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":321,\"completion_tokens\":2},",
        "\"timings\":{\"predicted_per_second\":55.5}}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream"))
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", mock.uri()),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = sfoltire_gateway::proxy::router(gw.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let response = reqwest::Client::new()
        .post(format!("http://{addr}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "qwen4",
            "stream": true,
            "messages": [
                { "role": "user", "content": "hello" }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    assert_eq!(body, sse, "byte-for-byte passthrough broken");

    // The telemetry task persists after the stream ends; poll briefly.
    type Row = (String, Option<i32>, Option<i32>, Option<f32>);
    let mut recorded = None;
    for _ in 0..40 {
        let row: Option<Row> = sqlx::query_as(
            "SELECT raw_content, prompt_tokens, cached_tokens, tok_s FROM messages \
             WHERE role = 'assistant' ORDER BY id DESC LIMIT 1",
        )
        .fetch_optional(&pool)
        .await
        .unwrap();
        if let Some(row) = row {
            recorded = Some(row);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (content, prompt_tokens, _cached, tok_s) = recorded.expect("assistant turn not recorded");
    assert_eq!(content, "Hello");
    assert_eq!(prompt_tokens, Some(321));
    assert!((tok_s.unwrap() - 55.5).abs() < 0.01);

    // And the user turn was recorded too, with the session created on the fly.
    let user_count: i64 = sqlx::query_scalar("SELECT count(*) FROM messages WHERE role = 'user'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(user_count, 1);

    let health = reqwest::get(format!("http://{addr}/health")).await.unwrap();
    assert_eq!(health.status(), 200);
}

#[sqlx::test(migrations = "../../migrations")]
async fn proxy_non_streaming_keeps_response_and_strips_nothing(pool: PgPool) {
    let mock = MockServer::start().await;
    let upstream = serde_json::json!({
        "id": "chatcmpl-1",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "final answer",
                "reasoning_content": "internal chain"
            },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 10,
            "completion_tokens": 4,
            "prompt_tokens_details": { "cached_tokens": 6 }
        }
    });
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(upstream))
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", mock.uri()),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = sfoltire_gateway::proxy::router(gw.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let response = reqwest::Client::new()
        .post(format!("http://{addr}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "qwen4",
            "messages": [{ "role": "user", "content": "question" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: serde_json::Value = response.json().await.unwrap();
    // strip_reasoning defaults to false: the client sees the upstream body.
    assert_eq!(
        body["choices"][0]["message"]["reasoning_content"],
        "internal chain"
    );
    assert_eq!(body["choices"][0]["message"]["content"], "final answer");

    let (content, reasoning, cached): (String, Option<String>, Option<i32>) = sqlx::query_as(
        "SELECT raw_content, reasoning, cached_tokens FROM messages \
         WHERE role = 'assistant' ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(content, "final answer");
    assert_eq!(reasoning.as_deref(), Some("internal chain"));
    assert_eq!(cached, Some(6));
}

/// Echo the requested model back in the response so the test can distinguish
/// the served model from the request model. The `beta` turn deliberately omits
/// `model` to exercise the request-body fallback.
struct SessionModelEcho;

impl Respond for SessionModelEcho {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let requested = body["model"].as_str().unwrap_or("unknown");
        let mut response = serde_json::json!({
            "model": format!("{requested}-served"),
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": format!("answer from {requested}")
                },
                "finish_reason": "stop"
            }]
        });
        if requested == "beta" {
            response.as_object_mut().unwrap().remove("model");
        }
        ResponseTemplate::new(200).set_body_json(response)
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn session_model_follows_the_served_model_across_turns(pool: PgPool) {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(SessionModelEcho)
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", mock.uri()),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = sfoltire_gateway::proxy::router(gw.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let client = reqwest::Client::new();
    let first = client
        .post(format!("http://{addr}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "alpha",
            "messages": [{ "role": "user", "content": "first turn" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200);
    let first_body: serde_json::Value = first.json().await.unwrap();
    assert_eq!(first_body["model"], "alpha-served");

    let (session_id, model): (uuid::Uuid, String) =
        sqlx::query_as("SELECT id, model FROM sessions")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(model, "alpha-served");

    let second = client
        .post(format!("http://{addr}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "beta",
            "messages": [
                { "role": "user", "content": "first turn" },
                { "role": "assistant", "content": "answer from alpha" },
                { "role": "user", "content": "second turn" }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), 200);

    let (same_session, model): (uuid::Uuid, String) =
        sqlx::query_as("SELECT id, model FROM sessions")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        same_session, session_id,
        "second turn must reuse the session"
    );
    assert_eq!(
        model, "beta",
        "when the upstream omits `model`, the request model becomes the label"
    );
}

// ── Stage 2: incremental indexing ───────────────────────────────────────────

#[sqlx::test(migrations = "../../migrations")]
async fn indexer_is_incremental_and_propagates_deletions(pool: PgPool) {
    let gw = gateway(pool.clone());
    let root = std::env::temp_dir()
        .join("sfoltire-tests")
        .join("sfoltire-incremental-test");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/a.rs"), "pub fn alpha() -> u32 { 1 }\n").unwrap();
    std::fs::write(root.join("src/b.rs"), "pub fn beta() -> u32 { 2 }\n").unwrap();

    let mut req = sfoltire_gateway::indexer::IndexRequest::new(&root, "test");
    req.embed = false;
    req.prune = true;
    let first = sfoltire_gateway::indexer::index_project(&gw, &req)
        .await
        .unwrap();
    assert_eq!(first.files, 2, "{first:?}");
    assert_eq!(first.unchanged, 0, "{first:?}");

    req.prune = false;
    let second = sfoltire_gateway::indexer::index_project(&gw, &req)
        .await
        .unwrap();
    assert_eq!(second.files, 0, "{second:?}");
    assert_eq!(second.unchanged, 2, "{second:?}");
    assert_eq!(second.blocks, 0, "{second:?}");

    // Change one file: only that file is parsed and persisted.
    std::thread::sleep(Duration::from_millis(20));
    std::fs::write(
        root.join("src/a.rs"),
        "pub fn alpha() -> u32 { 1 }\n\npub fn gamma() -> u32 { 3 }\n",
    )
    .unwrap();
    let third = sfoltire_gateway::indexer::index_project(&gw, &req)
        .await
        .unwrap();
    assert_eq!(third.files, 1, "{third:?}");
    assert_eq!(third.unchanged, 1, "{third:?}");
    assert_eq!(third.deleted, 0, "{third:?}");

    // Delete a file: its blocks, edges and indexed_files row disappear.
    std::fs::remove_file(root.join("src/b.rs")).unwrap();
    let fourth = sfoltire_gateway::indexer::index_project(&gw, &req)
        .await
        .unwrap();
    assert_eq!(fourth.deleted, 1, "{fourth:?}");
    assert_eq!(fourth.files, 0, "{fourth:?}");
    assert_eq!(
        store::project_paths(&pool, "test").await.unwrap(),
        vec!["src/a.rs".to_string()]
    );
    let beta_left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM memory_blocks WHERE project = 'test' AND path = 'src/b.rs'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(beta_left, 0, "deleted file left blocks behind");

    let _ = std::fs::remove_dir_all(&root);
}

#[sqlx::test(migrations = "../../migrations")]
async fn watcher_reindexes_a_file_after_it_changes(pool: PgPool) {
    let gw = gateway(pool.clone());
    let root = std::env::temp_dir()
        .join("sfoltire-tests")
        .join("sfoltire-watch-test");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).unwrap();

    let mut opts = sfoltire_gateway::watch::WatchOptions::new(root.clone(), "test");
    opts.debounce = Duration::from_millis(100);
    opts.embed = false;
    let task = tokio::spawn({
        let gw = gw.clone();
        async move { sfoltire_gateway::watch::follow(gw, opts).await }
    });
    // Give inotify a moment to register before the write happens.
    tokio::time::sleep(Duration::from_millis(400)).await;

    std::fs::write(
        root.join("src/watched.rs"),
        "pub fn watched_entry() -> u32 { 42 }\n",
    )
    .unwrap();

    let mut found = false;
    for _ in 0..100 {
        let rows = store::project_paths(&pool, "test").await.unwrap();
        if rows.iter().any(|p| p == "src/watched.rs") {
            found = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    task.abort();
    let _ = std::fs::remove_dir_all(&root);
    assert!(found, "watcher did not index src/watched.rs");
}

// ── Stage 2: length rescue + clean alias ────────────────────────────────────

struct RescueUpstream;

impl Respond for RescueUpstream {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or_default();
        // `/v1/completions` prefill: the repaired answer.
        if body.get("prompt").is_some() {
            return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{ "text": " recovered answer ", "finish_reason": "stop" }],
                "usage": { "completion_tokens": 20 }
            }));
        }
        // The rescue's plan compression call (thinking disabled).
        if body.get("max_tokens").and_then(|v| v.as_u64()) == Some(160) {
            return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "choices": [{ "message": { "content": "plan: conclude with recovered answer" } }]
            }));
        }
        // First attempt: all budget spent inside reasoning, blank answer.
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "chatcmpl-length",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "",
                    "reasoning_content": "partial chain of thought"
                },
                "finish_reason": "length"
            }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 4096 }
        }))
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn length_rescue_recovers_a_blank_reply(pool: PgPool) {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(RescueUpstream)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/completions"))
        .respond_with(RescueUpstream)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/token/encode"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "tokens": [1, 2, 3]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/token/decode"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "text": "<|im_start|>user question<|im_end|>\n<|im_start|>assistant\n"
        })))
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", mock.uri()),
        length_rescue: true,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let response = reqwest::Client::new()
        .post(format!("http://{addr}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "qwen4",
            "messages": [{ "role": "user", "content": "question" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "recovered answer");
    assert_eq!(body["choices"][0]["finish_reason"], "stop");
    assert_eq!(body["usage"]["completion_tokens"], 4116);
}

#[sqlx::test(migrations = "../../migrations")]
async fn clean_alias_strips_hanzi_only_when_reasoning_is_visible(pool: PgPool) {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "build ok 构建完成",
                    "reasoning_content": "thinking"
                },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 1, "completion_tokens": 1 }
        })))
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", mock.uri()),
        hanzi_ban_ids: vec![11, 22],
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let response = reqwest::Client::new()
        .post(format!("http://{addr}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "qwen4-clean",
            "enable_thinking": true,
            "messages": [{ "role": "user", "content": "question" }]
        }))
        .send()
        .await
        .unwrap();
    let body: serde_json::Value = response.json().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "build ok");

    let requests = mock.received_requests().await.expect("requests");
    let forwarded: serde_json::Value =
        serde_json::from_slice(&requests.last().unwrap().body).unwrap();
    assert_eq!(forwarded["model"], "qwen4", "alias not stripped upstream");
    assert!(
        forwarded.get("banned_tokens").is_none(),
        "reasoning-on requests must not ban tokens: {forwarded}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn clean_alias_bans_hanzi_upstream_when_reasoning_is_off(pool: PgPool) {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{
                "message": { "role": "assistant", "content": "clean answer" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 1, "completion_tokens": 1 }
        })))
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", mock.uri()),
        hanzi_ban_ids: vec![11, 22],
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let response = reqwest::Client::new()
        .post(format!("http://{addr}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "qwen4-clean",
            "enable_thinking": false,
            "messages": [{ "role": "user", "content": "question" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);

    let requests = mock.received_requests().await.expect("requests");
    let forwarded: serde_json::Value =
        serde_json::from_slice(&requests.last().unwrap().body).unwrap();
    assert_eq!(forwarded["model"], "qwen4");
    assert_eq!(forwarded["banned_tokens"], serde_json::json!([11, 22]));
}

// ── Stage 2: streaming semantic loop break ─────────────────────────────────

struct LoopEmbeddings;

impl Respond for LoopEmbeddings {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let inputs = body
            .get("input")
            .and_then(|i| i.as_array())
            .map(|a| a.len())
            .unwrap_or(1);
        let data: Vec<serde_json::Value> = (0..inputs)
            .map(|index| {
                serde_json::json!({
                    "index": index,
                    "embedding": [1.0, 0.0, 0.0, 0.0]
                })
            })
            .collect();
        ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": data }))
    }
}

struct LoopingUpstream {
    calls: Arc<AtomicUsize>,
}

impl Respond for LoopingUpstream {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            let sse = concat!(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"step one: read the log and check the schema.\\n\\n\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"step one: read the log and check the schema.\\n\\n\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"step one: read the log and check the schema.\\n\\n\"}}]}\n\n",
            );
            ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
        } else {
            let sse = concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"final answer\"}}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":2}}\n\n",
                "data: [DONE]\n\n"
            );
            ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
        }
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn streaming_loop_break_distills_reasoning_and_answers(pool: PgPool) {
    let calls = Arc::new(AtomicUsize::new(0));
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(LoopingUpstream {
            calls: calls.clone(),
        })
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(LoopEmbeddings)
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: true,
        embed_url: format!("{}/v1", mock.uri()),
        embed_dim: 4,
        upstream_url: format!("{}/v1", mock.uri()),
        loop_break: true,
        loop_break_cosine: 0.90,
        loop_break_min_tokens: 1,
        loop_break_keep: 2,
        loop_break_max_tokens: 100,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let response = reqwest::Client::new()
        .post(format!("http://{addr}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "qwen4",
            "stream": true,
            "messages": [{ "role": "user", "content": "why is the schema stale?" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body = response.text().await.unwrap();
    assert!(
        body.contains("final answer"),
        "client got no answer: {body}"
    );
    assert!(
        body.contains("read the log"),
        "aborted reasoning was not preserved: {body}"
    );

    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "loop break must issue exactly one continuation request"
    );
    let requests = mock.received_requests().await.expect("requests");
    let chat: Vec<serde_json::Value> = requests
        .iter()
        .filter(|r| r.url.path() == "/v1/chat/completions")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    let continuation = chat.last().unwrap();
    assert_eq!(continuation["enable_thinking"], false);
    let messages = continuation["messages"].as_array().unwrap();
    assert!(
        messages.iter().any(|m| m["role"] == "assistant"
            && m["content"]
                .as_str()
                .is_some_and(|c| c.contains("read the log"))),
        "distilled plan missing from the continuation: {continuation}"
    );
}

// ── read API, health, diagnostics, token ───────────────────────────────────

async fn spawn_router(gw: Gateway) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });
    format!("http://{addr}")
}

#[sqlx::test(migrations = "../../migrations")]
async fn read_endpoints_expose_projects_sessions_blocks_and_ledger(pool: PgPool) {
    let gw = gateway(pool.clone());
    let session = store::create_session(&pool, "test", "qwen4").await.unwrap();
    store::insert_message(
        &pool,
        &NewMessage {
            session_id: session.id,
            role: "user".to_string(),
            raw_content: "hello".to_string(),
            prompt_tokens: Some(100),
            cached_tokens: Some(40),
            ttft_ms: Some(12),
            tok_s: Some(50.0),
            folded_blocks: Some(serde_json::json!([{
                "mem_id": "m1",
                "kind": "read",
                "path": "src/lib.rs",
                "symbol": "main",
                "line_start": 1,
                "line_end": 1,
                "reason": "Milestone",
                "original_chars": 80,
                "saved_chars": 25
            }])),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    store::upsert_memory_blocks(
        &pool,
        &[block(
            "test",
            "read",
            "src/lib.rs",
            "main",
            "fn main() {}",
            None,
        )],
    )
    .await
    .unwrap();
    gw.report_fact(NewFact {
        project: "test".to_string(),
        subject: "src/lib.rs".to_string(),
        predicate: "implements".to_string(),
        value_json: serde_json::json!({"ok": true}),
        truth_status: "VERIFIED_TRUE".to_string(),
        depends_on_paths: vec!["src/lib.rs".to_string()],
        evidence_type: "test".to_string(),
        evidence_ref: "unit".to_string(),
        ..Default::default()
    })
    .await
    .unwrap();

    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();

    let projects: serde_json::Value = http
        .get(format!("{base}/v1/projects"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entry = projects["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["project"] == "test")
        .expect("project listed");
    assert_eq!(entry["blocks"], 1);
    assert_eq!(entry["truth_facts"], 1);

    let sessions: serde_json::Value = http
        .get(format!("{base}/v1/sessions?project=test&limit=5"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let row = &sessions["sessions"][0];
    assert_eq!(row["message_count"], 1);
    assert_eq!(row["folded_count"], 1);
    assert_eq!(row["saved_chars"], 25);
    assert!((row["cache_hit_pct"].as_f64().unwrap() - 40.0).abs() < 1e-6);

    let blocks: serde_json::Value = http
        .get(format!("{base}/v1/blocks?project=test"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(blocks["blocks"][0]["source_kind"], "read");
    assert_eq!(blocks["blocks"][0]["has_embedding"], false);

    let ledger: serde_json::Value = http
        .get(format!("{base}/v1/truth?project=test&limit=10"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ledger["facts"].as_array().unwrap().len(), 1);
    assert_eq!(ledger["facts"][0]["predicate"], "implements");

    let answer: serde_json::Value = http
        .get(format!("{base}/v1/truth?subject=src/lib.rs&project=test"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(answer["current"]["predicate"], "implements");
}

#[sqlx::test(migrations = "../../migrations")]
async fn health_and_diagnostics_report_live_state_without_writing(pool: PgPool) {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/model"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "test-model"
        })))
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", mock.uri()),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    gw.register_watch_root("test", "root-a");
    gw.register_watch_root("docs", "root-b");
    store::upsert_memory_blocks(
        &pool,
        &[block("test", "prose", "notes.md", "", "text", None)],
    )
    .await
    .unwrap();

    let count = |sql: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let before_blocks = count("SELECT COUNT(*) FROM memory_blocks").await;
    let before_facts = count("SELECT COUNT(*) FROM truth_facts").await;

    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();

    let health: serde_json::Value = http
        .get(format!("{base}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["upstream_model"], "test-model");
    assert_eq!(health["embedding_pending_blocks"], 1);
    assert!(health["db_size_bytes"].as_i64().unwrap() > 0);
    assert_eq!(
        health["active_flags"]["watch_roots"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(health["active_flags"].get("refold_stride").is_some());

    let diag: serde_json::Value = http
        .post(format!("{base}/v1/diagnostics"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(diag["postgres"]["ok"].as_bool().unwrap());
    assert_eq!(diag["harrier"]["enabled"], false);
    assert_eq!(diag["tabby"]["model"], "test-model");
    assert!(diag["search"]["total_ms"].is_number());

    let after_blocks = count("SELECT COUNT(*) FROM memory_blocks").await;
    let after_facts = count("SELECT COUNT(*) FROM truth_facts").await;
    assert_eq!(
        before_blocks, after_blocks,
        "diagnostics wrote memory blocks"
    );
    assert_eq!(before_facts, after_facts, "diagnostics wrote truth facts");
}

#[sqlx::test(migrations = "../../migrations")]
async fn api_token_guards_data_routes_but_not_health_or_shell(pool: PgPool) {
    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        api_token: Some("test-token".to_string()),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool);
    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();

    assert_eq!(
        http.get(format!("{base}/health"))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        http.get(format!("{base}/")).send().await.unwrap().status(),
        200
    );
    assert_eq!(
        http.get(format!("{base}/v1/projects"))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    assert_eq!(
        http.get(format!("{base}/v1/projects"))
            .bearer_auth("test-token")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    assert_eq!(
        http.get(format!("{base}/v1/projects"))
            .bearer_auth("wrong-token")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
}

// ── session cleanup, dedup, allowlist, graph links ─────────────────────────

#[sqlx::test(migrations = "../../migrations")]
async fn user_turns_are_deduplicated_until_answered(pool: PgPool) {
    let gw = gateway(pool.clone());
    let session = gw.ensure_session("test", "qwen4").await.unwrap();
    let empty = sfoltire_gateway::service::PruneOutcome::default();

    // An agent answers with a tool call: three HTTP round-trips, same prompt.
    for _ in 0..3 {
        gw.record_user_turn(session.id, "read the parser", &empty)
            .await
            .unwrap();
    }
    let rows = store::messages_for_session(&pool, session.id, 100)
        .await
        .unwrap();
    assert_eq!(rows.iter().filter(|m| m.role == "user").count(), 1);

    gw.record_assistant_turn(
        session.id,
        "the answer",
        None,
        &sfoltire_gateway::service::UsageReport::default(),
    )
    .await
    .unwrap();
    // A new turn with the same wording after the answer is a real new turn.
    gw.record_user_turn(session.id, "read the parser", &empty)
        .await
        .unwrap();
    let rows = store::messages_for_session(&pool, session.id, 100)
        .await
        .unwrap();
    assert_eq!(rows.iter().filter(|m| m.role == "user").count(), 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn delete_and_clear_session_endpoints(pool: PgPool) {
    let gw = gateway(pool.clone());
    let doomed = store::create_session(&pool, "test", "qwen4").await.unwrap();
    let old = store::create_session(&pool, "test", "qwen4").await.unwrap();
    let fresh = store::create_session(&pool, "test", "qwen4").await.unwrap();
    for session in [&doomed, &old, &fresh] {
        store::insert_message(
            &pool,
            &NewMessage {
                session_id: session.id,
                role: "user".to_string(),
                raw_content: "hello".to_string(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    sqlx::query("UPDATE sessions SET updated_at = now() - interval '10 days' WHERE id = $1")
        .bind(old.id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE messages SET created_at = now() - interval '10 days' WHERE session_id = $1",
    )
    .bind(old.id)
    .execute(&pool)
    .await
    .unwrap();

    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();

    let response: serde_json::Value = http
        .delete(format!("{base}/v1/sessions/{}", doomed.id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["deleted"], true);
    assert!(store::get_session(&pool, doomed.id)
        .await
        .unwrap()
        .is_none());

    let response: serde_json::Value = http
        .post(format!("{base}/v1/sessions/clear"))
        .json(&serde_json::json!({ "project": "test", "older_than_days": 7 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(response["deleted"], 1);
    assert!(store::get_session(&pool, old.id).await.unwrap().is_none());
    assert!(store::get_session(&pool, fresh.id).await.unwrap().is_some());
}

#[sqlx::test(migrations = "../../migrations")]
async fn index_endpoint_refuses_roots_outside_the_allowlist(pool: PgPool) {
    let dir = std::env::temp_dir().join(format!("sfoltire-allow-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        index_allowlist: vec![dir.clone()],
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();

    let outside = http
        .post(format!("{base}/v1/index"))
        .json(&serde_json::json!({ "root": "/", "project": "test" }))
        .send()
        .await
        .unwrap();
    assert_eq!(outside.status(), 400);

    let inside = http
        .post(format!("{base}/v1/index"))
        .json(&serde_json::json!({
            "root": dir.to_string_lossy(),
            "project": "test"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(inside.status(), 200);
    let _ = std::fs::remove_dir_all(&dir);
}

#[sqlx::test(migrations = "../../migrations")]
async fn connected_paths_walk_code_edges_both_directions(pool: PgPool) {
    let gw = gateway(pool.clone());
    let a = block(
        "test",
        "read",
        "src/parser.rs",
        "parse",
        "fn parse() {}",
        None,
    );
    let b = block(
        "test",
        "read",
        "src/transform.rs",
        "transform",
        "fn transform() {}",
        None,
    );
    let c = block(
        "test",
        "read",
        "src/unrelated.rs",
        "other",
        "fn other() {}",
        None,
    );
    let (a_id, b_id, c_id) = (a.mem_id.clone(), b.mem_id.clone(), c.mem_id.clone());
    store::upsert_memory_blocks(&pool, &[a, b, c])
        .await
        .unwrap();
    store::insert_edges(
        &pool,
        &[NewCodeEdge {
            project: "test".to_string(),
            src_mem_id: a_id.clone(),
            dst_mem_id: b_id.clone(),
            edge_kind: "import".to_string(),
            weight: 1.0,
        }],
    )
    .await
    .unwrap();

    let mut links = store::connected_paths(&pool, "test", &["src/parser.rs".to_string()])
        .await
        .unwrap();
    links.sort();
    assert_eq!(links, vec!["src/transform.rs".to_string()]);
    assert!(!links.contains(&"src/unrelated.rs".to_string()));
    let _ = (c_id, gw);
}

#[sqlx::test(migrations = "../../migrations")]
async fn delete_block_endpoint_removes_block_and_reports_not_found(pool: PgPool) {
    let gw = gateway(pool.clone());
    let sample = block(
        "test",
        "tool",
        "tool/output",
        "",
        "sample raw content for deletion",
        None,
    );
    let mem_id = sample.mem_id.clone();
    store::upsert_memory_blocks(&pool, &[sample]).await.unwrap();

    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();

    let list: serde_json::Value = http
        .get(format!("{base}/v1/blocks?project=test"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let listed = list["blocks"].as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["mem_id"], mem_id);
    assert_eq!(
        listed[0]["char_len"],
        "sample raw content for deletion".len() as i64
    );

    let first = http
        .delete(format!("{base}/v1/blocks/{mem_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), 200);
    let body: serde_json::Value = first.json().await.unwrap();
    assert_eq!(body["deleted"], true);
    assert_eq!(body["mem_id"], mem_id);

    let second = http
        .delete(format!("{base}/v1/blocks/{mem_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), 404);
    assert!(store::get_memory_block(&pool, &mem_id)
        .await
        .unwrap()
        .is_none());
}

#[sqlx::test(migrations = "../../migrations")]
async fn upstream_max_ctx_probes_tabby_and_llamacpp_and_gates_folding(pool: PgPool) {
    // 1. TabbyAPI `/v1/model` (`parameters.max_seq_len`)
    let tabby = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/model"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "qwen-tabby",
            "parameters": { "max_seq_len": 131072 }
        })))
        .mount(&tabby)
        .await;

    let cfg_tabby = Config {
        project: "test".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", tabby.uri()),
        refold: sfoltire_core::RefoldConfig {
            stride: 1,
            activate_pct: 0.45,
            admission_crush_chars: 0,
            ..Default::default()
        },
        ..Config::default()
    };
    let gw_tabby = Gateway::for_tests(cfg_tabby, pool.clone());
    assert_eq!(gw_tabby.upstream_max_ctx().await, Some(131072));

    // A small ~15KB prompt fits well under 45% of 131K tokens (~59K tokens):
    // mid-history `read` blocks must NOT fold prematurely.
    let big_read = |tag: &str| -> String {
        (0..150)
            .map(|i| format!("{tag}: fn line_{i}() {{}}\n"))
            .collect()
    };
    let mut calls = Vec::new();
    for i in 0..4 {
        calls.push(serde_json::json!({
            "id": format!("call_{i}"),
            "type": "function",
            "function": { "name": "read", "arguments": format!("{{\"path\":\"src/f{i}.rs\"}}") }
        }));
    }
    let mut messages = vec![
        serde_json::json!({ "role": "user", "content": "inspect files" }),
        serde_json::json!({ "role": "assistant", "content": "", "tool_calls": calls }),
    ];
    for i in 0..4 {
        messages.push(serde_json::json!({
            "role": "tool",
            "content": big_read(&format!("R{i}")),
            "tool_call_id": format!("call_{i}")
        }));
    }
    let mut body = serde_json::json!({ "messages": messages });
    let outcome = gw_tabby
        .prune_chat_request_guarded(&mut body, "test", Some("summarize"))
        .await
        .unwrap();
    assert!(
        outcome.folded.is_empty(),
        "small prompt under 45% watermark must not fold read blocks: {:?}",
        outcome.folded
    );

    // 2. llama.cpp `/props` (`default_generation_settings.n_ctx`)
    let llama = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/props"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "default_generation_settings": { "n_ctx": 65536 }
        })))
        .mount(&llama)
        .await;
    let cfg_llama = Config {
        project: "test".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", llama.uri()),
        ..Config::default()
    };
    let gw_llama = Gateway::for_tests(cfg_llama, pool);
    assert_eq!(gw_llama.upstream_max_ctx().await, Some(65536));
}

#[sqlx::test(migrations = "../../migrations")]
async fn monotonic_session_folding_never_unfolds_committed_blocks(pool: PgPool) {
    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        upstream_max_ctx: Some(0),
        refold: sfoltire_core::RefoldConfig {
            stride: 1,
            activate_pct: 0.0,
            admission_crush_chars: 0,
            ..Default::default()
        },
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let session = gw.ensure_session("test", "qwen4").await.unwrap();

    let make_read = |tag: &str| -> String {
        (0..150)
            .map(|i| format!("{tag}: pub fn target_worker_{i}() {{ /* {tag} */ }}\n"))
            .collect()
    };
    let mut calls = Vec::new();
    for i in 0..4 {
        calls.push(serde_json::json!({
            "id": format!("c{i}"),
            "type": "function",
            "function": { "name": "read", "arguments": format!("{{\"path\":\"src/mod{i}.rs\"}}") }
        }));
    }
    let build_body = |query: &str| {
        let mut msgs = vec![
            serde_json::json!({ "role": "user", "content": "start" }),
            serde_json::json!({ "role": "assistant", "content": "", "tool_calls": calls }),
        ];
        for i in 0..4 {
            msgs.push(serde_json::json!({
                "role": "tool",
                "content": make_read(&format!("alpha{i}")),
                "tool_call_id": format!("c{i}")
            }));
        }
        msgs.push(serde_json::json!({ "role": "user", "content": query }));
        serde_json::json!({ "messages": msgs })
    };

    // Turn 1: oldest block (alpha0) is folded and committed to session.folded_mem_ids.
    let mut body1 = build_body("continue");
    let out1 = gw
        .prune_chat_request_session(&mut body1, "test", Some("continue"), Some(&session))
        .await
        .unwrap();
    assert_eq!(out1.folded.len(), 1);
    let committed_id = out1.folded[0].mem_id.clone();

    let updated_session = gw.session(session.id).await.unwrap().unwrap();
    assert!(updated_session.folded_mem_ids.contains(&committed_id));

    // Turn 2: user asks directly about `alpha0` / `target_worker_10` / `src/mod0.rs`.
    // Strict monotonic folding MUST keep alpha0 folded and append a recall hint to
    // the latest user message rather than shifting the prefix!
    let mut body2 = build_body("what does src/mod0.rs target_worker_10 do?");
    let out2 = gw
        .prune_chat_request_session(
            &mut body2,
            "test",
            Some("what does src/mod0.rs target_worker_10 do?"),
            Some(&updated_session),
        )
        .await
        .unwrap();
    assert_eq!(out2.folded.len(), 1);
    assert_eq!(out2.folded[0].mem_id, committed_id);
    assert!(body2["messages"][2]["content"]
        .as_str()
        .unwrap()
        .contains("[folded:read"));
    let last_user = body2["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(
        last_user.contains("[recall_hint:") && last_user.contains(&committed_id),
        "expected recall hint tail note, got: {last_user}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn search_penalizes_superseded_blocks_and_surfaces_active_facts(pool: PgPool) {
    let gw = gateway(pool.clone());
    let old_block = block(
        "test",
        "prose",
        "docs/config_v1.md",
        "limits",
        "Configuration limits: retry_budget = 3 and queue_timeout = 30 seconds.",
        None,
    );
    let new_block = block(
        "test",
        "prose",
        "docs/config_v2.md",
        "limits",
        "Configuration limits updated: retry_budget = 8 and queue_timeout = 90 seconds.",
        None,
    );
    store::upsert_memory_blocks(&pool, &[old_block.clone(), new_block.clone()])
        .await
        .unwrap();

    // Verify v1 first, then supersede it with v2.
    gw.report_fact(NewFact {
        project: "test".to_string(),
        subject: "queue_timeout".to_string(),
        predicate: "seconds".to_string(),
        value_json: serde_json::json!(30),
        truth_status: "VERIFIED_TRUE".to_string(),
        depends_on_paths: vec!["docs/config_v1.md".to_string()],
        evidence_type: "doc".to_string(),
        evidence_ref: old_block.mem_id.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    gw.report_fact(NewFact {
        project: "test".to_string(),
        subject: "queue_timeout".to_string(),
        predicate: "seconds".to_string(),
        value_json: serde_json::json!(90),
        truth_status: "VERIFIED_TRUE".to_string(),
        depends_on_paths: vec!["docs/config_v2.md".to_string()],
        evidence_type: "doc".to_string(),
        evidence_ref: new_block.mem_id.clone(),
        ..Default::default()
    })
    .await
    .unwrap();

    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();
    let resp: serde_json::Value = http
        .post(format!("{base}/v1/search"))
        .json(&serde_json::json!({
            "project": "test",
            "query": "queue_timeout configuration limits seconds",
            "top_k": 5
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let hits = resp["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0]["path"], "docs/config_v2.md");
    assert_eq!(hits[0]["truth_status"], "VERIFIED_TRUE");
    assert_eq!(hits[1]["path"], "docs/config_v1.md");
    assert_eq!(hits[1]["truth_status"], "SUPERSEDED");
    assert!(hits[1]["excerpt"]
        .as_str()
        .unwrap()
        .contains("[SUPERSEDED / STALE]"));

    let facts = resp["truth_facts"].as_array().unwrap();
    assert_eq!(facts.len(), 1);
    assert_eq!(facts[0]["value_json"], 90);
}

#[sqlx::test(migrations = "../../migrations")]
async fn multi_kb_project_management_and_db_reset(pool: PgPool) {
    let gw = gateway(pool.clone());
    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();

    // Create a docs KB by posting raw Markdown chunks (no folder needed).
    let created = http
        .post(format!("{base}/v1/projects"))
        .json(&serde_json::json!({
            "project": "kb-ops",
            "title": "Operations Runbook",
            "description": "Cluster failover and SLA limits",
            "source_kind": "docs",
            "embed": false,
            "documents": [
                {
                    "title": "failover.md",
                    "content": "Primary cluster failover drains connections in 45 seconds."
                }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let body: serde_json::Value = created.json().await.unwrap();
    assert_eq!(body["ingested_blocks"], 1);

    let list: serde_json::Value = http
        .get(format!("{base}/v1/projects"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entry = list["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["project"] == "kb-ops")
        .unwrap();
    assert_eq!(entry["title"], "Operations Runbook");
    assert_eq!(entry["source_kind"], "docs");
    assert_eq!(entry["blocks"], 1);

    // Search works inside the ingested KB.
    let search_res: serde_json::Value = http
        .post(format!("{base}/v1/search"))
        .json(&serde_json::json!({
            "project": "kb-ops",
            "query": "failover drains connections",
            "top_k": 5
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(search_res["hits"][0]["path"], "failover.md");

    // Delete KB cascades only that KB.
    let del = http
        .delete(format!("{base}/v1/projects/kb-ops"))
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), 200);
    assert_eq!(
        store::count_memory_blocks(&pool, "kb-ops").await.unwrap(),
        0
    );

    // DB reset rejects wrong confirm and succeeds with RESET_ALL.
    let bad_reset = http
        .post(format!("{base}/v1/db/reset"))
        .json(&serde_json::json!({ "confirm": "nope" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_reset.status(), 400);

    let ok_reset = http
        .post(format!("{base}/v1/db/reset"))
        .json(&serde_json::json!({ "confirm": "RESET_ALL" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_reset.status(), 200);
    let projects_after: serde_json::Value = http
        .get(format!("{base}/v1/projects"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(projects_after["projects"].as_array().unwrap().is_empty());
}

// ── Phase 2: Multi-agent Blackboard, STALE chain, Tail Injection & FTS ──────

#[sqlx::test(migrations = "../../migrations")]
async fn multi_agent_blackboard_handles_parallel_writes_and_stale_chaining(pool: PgPool) {
    let gw = gateway(pool.clone());
    let project = "bb-race";

    // 1. 12 concurrent agents write CLAIMED / VERIFIED_TRUE on the same brand-new
    //    (project, subject, predicate): advisory lock must prevent 23505 crashes.
    let mut handles = Vec::new();
    for i in 0..12 {
        let gw_clone = gw.clone();
        handles.push(tokio::spawn(async move {
            let status = if i % 3 == 0 {
                "CLAIMED"
            } else {
                "VERIFIED_TRUE"
            };
            let agent = format!("agent-{}", i % 4);
            let model = if i % 2 == 0 {
                "qwen4-local"
            } else {
                "cloud-auditor"
            };
            gw_clone
                .report_fact(NewFact {
                    project: project.to_string(),
                    subject: "db_cluster".to_string(),
                    predicate: "port".to_string(),
                    value_json: serde_json::json!(5433 + (i % 2)),
                    truth_status: status.to_string(),
                    depends_on_paths: vec!["config/db.toml".to_string()],
                    evidence_type: "pytest".to_string(),
                    evidence_ref: format!("run-{i}"),
                    author_agent: agent,
                    author_model: model.to_string(),
                    session_id: None,
                    confidence: 0.95,
                })
                .await
        }));
    }
    for h in handles {
        let res = h.await.unwrap();
        assert!(res.is_ok(), "concurrent report_fact failed: {res:?}");
    }

    // Exactly one live VERIFIED_TRUE remains active.
    let live_verified: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM truth_facts WHERE project = $1 AND subject = 'db_cluster' \
         AND truth_status = 'VERIFIED_TRUE' AND invalidated_at IS NULL",
    )
    .bind(project)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(live_verified, 1);

    // 2. Editing `config/db.toml` marks the active fact STALE; truth_query reports
    //    `current: None` AND surfaces `stale_fact`, and a subsequent VERIFIED_TRUE
    //    links `supersedes_id` to that STALE row and closes its `invalidated_at`.
    let before_stale = gw
        .truth(Some(project.to_string()), "db_cluster", Some("port"))
        .await
        .unwrap()
        .current
        .unwrap();
    truth::propagate_stale(&pool, project, &["config/db.toml".to_string()])
        .await
        .unwrap();

    let during_stale = gw
        .truth(Some(project.to_string()), "db_cluster", Some("port"))
        .await
        .unwrap();
    assert!(during_stale.current.is_none());
    assert_eq!(
        during_stale.stale_fact.as_ref().map(|f| f.id),
        Some(before_stale.id)
    );

    let reverified = gw
        .report_fact(NewFact {
            project: project.to_string(),
            subject: "db_cluster".to_string(),
            predicate: "port".to_string(),
            value_json: serde_json::json!(5433),
            truth_status: "VERIFIED_TRUE".to_string(),
            depends_on_paths: vec!["config/db.toml".to_string()],
            evidence_type: "cargo-test".to_string(),
            evidence_ref: "suite-green".to_string(),
            author_agent: "hermes:revisor".to_string(),
            author_model: "qwen4-local".to_string(),
            session_id: None,
            confidence: 1.0,
        })
        .await
        .unwrap();
    assert_eq!(reverified.supersedes_id, Some(before_stale.id));

    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();
    let bb: serde_json::Value = http
        .get(format!("{base}/v1/blackboard?project={project}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bb["verified_true"], 1);
    assert!(bb["distinct_agents"].as_i64().unwrap() >= 2);
    assert!(bb["cross_agent_resolutions"].as_i64().unwrap() >= 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn tail_truth_pins_and_toolless_auto_recall_preserve_prefix_immutability(pool: PgPool) {
    let cfg = Config {
        project: "tail-test".to_string(),
        embed_enabled: false,
        tail_truth: true,
        tail_recall_chars: 900,
        upstream_max_ctx: Some(100_000),
        refold: sfoltire_core::RefoldConfig {
            keep_recent: 1,
            stride: 1,
            activate_pct: 0.45,
            ..Default::default()
        },
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    // Live pin + verified correction on the Blackboard.
    gw.report_fact(NewFact {
        project: "tail-test".to_string(),
        subject: "watchdog.gpu".to_string(),
        predicate: "live_vram_mb".to_string(),
        value_json: serde_json::json!(22740),
        truth_status: "VERIFIED_TRUE".to_string(),
        author_agent: "watchdog".to_string(),
        ..Default::default()
    })
    .await
    .unwrap();
    gw.report_fact(NewFact {
        project: "tail-test".to_string(),
        subject: "postgres_cluster".to_string(),
        predicate: "active_port".to_string(),
        value_json: serde_json::json!(5433),
        truth_status: "VERIFIED_TRUE".to_string(),
        author_agent: "opencode".to_string(),
        ..Default::default()
    })
    .await
    .unwrap();

    let session = store::create_session(&pool, "tail-test", "qwen4")
        .await
        .unwrap();
    let sentinel_body = format!(
        "class CycleSentinel:\n    def __init__(self):\n        self.tag = \"zz-4417\"  # contract invariant\n{}",
        "def helper_pad():\n    return 1\n".repeat(180)
    );
    let canonical = sfoltire_core::canonical::canonicalize_terminal(&sentinel_body);
    let mem_id = sfoltire_core::FoldedBlock::mem_id_for_salted(&canonical, "tail-test");

    // Pre-commit the block into memory_blocks + session.folded_mem_ids (simulating Turn 11 fold).
    let folded_block = sfoltire_core::FoldedBlock {
        mem_id: mem_id.clone(),
        kind: sfoltire_core::BlockKind::Read,
        path: "pkg/sentinel.py".to_string(),
        symbol: "CycleSentinel".to_string(),
        line_start: 1,
        line_end: 365,
        summary: "CycleSentinel".to_string(),
        kept_symbols: vec!["│ class CycleSentinel:".to_string()],
        content_sha256: sfoltire_core::FoldedBlock::content_hash(&canonical),
        raw_content: canonical,
    };
    store::upsert_memory_blocks(
        &pool,
        &[NewMemoryBlock::from_folded(&folded_block, "tail-test")],
    )
    .await
    .unwrap();
    store::append_session_folded_ids(&pool, session.id, std::slice::from_ref(&mem_id))
        .await
        .unwrap();
    let session = store::get_session(&pool, session.id)
        .await
        .unwrap()
        .unwrap();

    // Tool-less HTTP request asking about CycleSentinel tag AND postgres_cluster port.
    let mut body = serde_json::json!({
        "model": "qwen4",
        "messages": [
            {"role": "system", "content": "system prompt"},
            {"role": "user", "content": "read sentinel"},
            {"role": "assistant", "content": null, "tool_calls": [
                {"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"pkg/sentinel.py\"}"}}
            ]},
            {"role": "tool", "tool_call_id": "c1", "content": sentinel_body},
            {"role": "user", "content": "What is CycleSentinel tag invariant and postgres_cluster active_port?"}
        ]
    });

    gw.prune_chat_request_session(
        &mut body,
        "tail-test",
        Some("What is CycleSentinel tag invariant and postgres_cluster active_port?"),
        Some(&session),
    )
    .await
    .unwrap();

    // Prefix messages[0..4] stayed folded monotonically without injected tail notes.
    let sys_txt = body["messages"][0]["content"].as_str().unwrap();
    assert_eq!(sys_txt, "system prompt");
    let first_user = body["messages"][1]["content"].as_str().unwrap();
    assert_eq!(first_user, "read sentinel");
    let folded_tool = body["messages"][3]["content"].as_str().unwrap();
    assert!(folded_tool.starts_with("[folded:read"));

    // Final user turn received live pin + verified truth + recall_hint + auto_recall snippet!
    let final_user = body["messages"][4]["content"].as_str().unwrap();
    assert!(
        final_user.contains("watchdog.gpu.live_vram_mb = 22740"),
        "{final_user}"
    );
    assert!(
        final_user.contains("postgres_cluster.active_port = 5433"),
        "{final_user}"
    );
    assert!(final_user.contains("[recall_hint:"), "{final_user}");
    assert!(final_user.contains("[auto_recall "), "{final_user}");
    assert!(final_user.contains("zz-4417"), "{final_user}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn dual_fts_matches_spanish_numbers_and_code_identifiers(pool: PgPool) {
    let gw = gateway(pool.clone());
    let content =
        "Configuración maestra del clúster shard-7b en puerto 5433 con invariante zz-4417";
    let sha = Sha256::digest(content.as_bytes()).to_vec();
    store::upsert_memory_blocks(
        &pool,
        &[NewMemoryBlock {
            mem_id: "mem:es0001".to_string(),
            project: "test".to_string(),
            source_kind: "read".to_string(),
            path: "docs/arquitectura_es.md".to_string(),
            symbol: "configuracion_cluster".to_string(),
            line_start: 1,
            line_end: 5,
            raw_content: content.to_string(),
            folded_summary: content.to_string(),
            content_sha256: sha,
            embedding: None,
            priority: 1.0,
            session_id: None,
        }],
    )
    .await
    .unwrap();

    for q in ["clúster 5433", "zz-4417", "arquitectura_es.md"] {
        let hits = gw
            .search(SearchRequest {
                query: q.to_string(),
                project: Some("test".to_string()),
                top_k: Some(5),
                source_kinds: None,
                path_prefix: None,
                include_ppr: false,
                exclude_session_folds: false,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!hits.is_empty(), "dual FTS missed query {q:?}");
        assert_eq!(hits[0].mem_id, "mem:es0001");
    }
}

#[test]
fn allowlist_splitter_preserves_windows_drive_letters() {
    let parsed = sfoltire_gateway::config::split_allowlist_paths(
        r"C:\Users\demo\repo;D:/work/kb,/srv/linux/repo:/opt/data",
    );
    let strings: Vec<String> = parsed
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        strings,
        vec![
            r"C:\Users\demo\repo",
            "D:/work/kb",
            "/srv/linux/repo",
            "/opt/data"
        ]
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn doc_graph_edges_and_session_fold_depollution_work(pool: PgPool) {
    let gw = gateway(pool.clone());

    // 1. Non-code chat KB: rebuild_document_edges creates intra-doc, sequential, and cross-ref edges.
    let chat_blocks = vec![
        NewMemoryBlock {
            mem_id: "mem:1111111111111111".to_string(),
            project: "chat-kb".to_string(),
            source_kind: "prose".to_string(),
            path: "chat/turno_001.md".to_string(),
            symbol: "Turno 001#1".to_string(),
            line_start: 1,
            line_end: 20,
            raw_content:
                "Experimento E3 inicial sobre arXiv:2507.01701; ver resultados en turno 002."
                    .to_string(),
            folded_summary: "turno_001 chunk 1".to_string(),
            content_sha256: vec![1; 32],
            embedding: None,
            priority: 0.9,
            session_id: None,
        },
        NewMemoryBlock {
            mem_id: "mem:2222222222222222".to_string(),
            project: "chat-kb".to_string(),
            source_kind: "prose".to_string(),
            path: "chat/turno_001.md".to_string(),
            symbol: "Turno 001#2".to_string(),
            line_start: 18,
            line_end: 40,
            raw_content: "Tabla detallada de rechazos por formato en la validación sintética."
                .to_string(),
            folded_summary: "turno_001 chunk 2".to_string(),
            content_sha256: vec![2; 32],
            embedding: None,
            priority: 0.9,
            session_id: None,
        },
        NewMemoryBlock {
            mem_id: "mem:3333333333333333".to_string(),
            project: "chat-kb".to_string(),
            source_kind: "prose".to_string(),
            path: "chat/turno_002.md".to_string(),
            symbol: "Turno 002#1".to_string(),
            line_start: 1,
            line_end: 25,
            raw_content: "Conclusión final arXiv:2507.01701 citando mem:1111111111111111."
                .to_string(),
            folded_summary: "turno_002 chunk 1".to_string(),
            content_sha256: vec![3; 32],
            embedding: None,
            priority: 0.9,
            session_id: None,
        },
    ];
    store::upsert_memory_blocks(&pool, &chat_blocks)
        .await
        .unwrap();
    let edge_count = sfoltire_gateway::indexer::rebuild_document_edges(&pool, "chat-kb")
        .await
        .unwrap();
    assert!(
        edge_count >= 5,
        "expected narrative + cross-ref edges, got {edge_count}"
    );

    let hits = gw
        .search(SearchRequest {
            query: "Experimento E3 inicial".to_string(),
            project: Some("chat-kb".to_string()),
            top_k: Some(5),
            source_kinds: None,
            path_prefix: None,
            include_ppr: true,
            exclude_session_folds: false,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        hits.len() >= 2,
        "PPR should surface connected chunks even without lexical overlap: {hits:?}"
    );
    assert!(hits.iter().any(|h| h.signals.ppr.unwrap_or(0.0) > 0.0));

    // 2. Code KB de-pollution: canonical indexed symbol beats `think` scratchpad fold.
    let canonical_id =
        sfoltire_core::FoldedBlock::symbol_mem_id("code-kb", "src/rescue.rs", "hc_pending", 0);
    store::upsert_indexed_file(
        &pool,
        "code-kb",
        &store::IndexedFile {
            path: "src/rescue.rs".to_string(),
            content_sha256: vec![9; 32],
            mtime_ns: 1,
            size_bytes: 100,
            line_count: 30,
            syntax_errors: serde_json::json!([]),
        },
    )
    .await
    .unwrap();
    store::upsert_memory_blocks(
        &pool,
        &[
            NewMemoryBlock {
                mem_id: canonical_id.clone(),
                project: "code-kb".to_string(),
                source_kind: "read".to_string(),
                path: "src/rescue.rs".to_string(),
                symbol: "hc_pending".to_string(),
                line_start: 10,
                line_end: 30,
                raw_content: "pub fn hc_pending() -> usize { 42 }".to_string(),
                folded_summary: "function hc_pending — src/rescue.rs:10-30".to_string(),
                content_sha256: vec![4; 32],
                embedding: None,
                priority: 0.9,
                session_id: None,
            },
            NewMemoryBlock {
                mem_id: "mem:think99999999999".to_string(),
                project: "code-kb".to_string(),
                source_kind: "think".to_string(),
                path: String::new(),
                symbol: String::new(),
                line_start: 0,
                line_end: 0,
                raw_content: "hc_pending hc_pending hc_pending I am thinking about hc_pending"
                    .to_string(),
                folded_summary: "agent think".to_string(),
                content_sha256: vec![5; 32],
                embedding: None,
                priority: 0.9,
                session_id: None,
            },
        ],
    )
    .await
    .unwrap();

    let ranked = gw
        .search(SearchRequest {
            query: "hc_pending".to_string(),
            project: Some("code-kb".to_string()),
            top_k: Some(5),
            source_kinds: None,
            path_prefix: None,
            include_ppr: false,
            exclude_session_folds: false,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        ranked[0].mem_id, canonical_id,
        "canonical code symbol must rank above ephemeral think fold: {ranked:?}"
    );

    let filtered = gw
        .search(SearchRequest {
            query: "hc_pending".to_string(),
            project: Some("code-kb".to_string()),
            top_k: Some(5),
            source_kinds: None,
            path_prefix: None,
            include_ppr: false,
            exclude_session_folds: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].mem_id, canonical_id);
}

#[sqlx::test(migrations = "../../migrations")]
async fn runtime_settings_persist_and_sessions_deduplicate_saved_pct(pool: PgPool) {
    let gw = gateway(pool.clone());

    let updated = sfoltire_gateway::settings::persist_and_apply(
        &gw,
        sfoltire_gateway::settings::SettingsPatch {
            upstream_url: Some("http://10.10.0.50:8080".to_string()),
            embed_url: Some("http://10.10.0.50:8082".to_string()),
            ui_lang: Some("zh".to_string()),
            date_format: Some("iso".to_string()),
            refold_activate_pct: Some(0.55),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(updated.upstream_url, "http://10.10.0.50:8080/v1");
    assert_eq!(updated.embed_url, "http://10.10.0.50:8082/v1");
    assert_eq!(gw.config().ui_lang, "zh");
    assert_eq!(gw.config().date_format, "iso");

    // Verify deduplicated session folding metrics across 3 turns repeating the same mem_id.
    let sess = gw
        .ensure_session_with_id(uuid::Uuid::new_v4(), "dedup-proj", "qwen4")
        .await
        .unwrap();
    let fold_json = serde_json::json!([{
        "mem_id": "mem:aaaa111122223333",
        "kind": "bash",
        "path": "",
        "symbol": "",
        "line_start": 1,
        "line_end": 100,
        "reason": "FoldedAdmission",
        "original_chars": 10_000,
        "saved_chars": 9_500
    }]);
    for turn in 1..=3 {
        store::insert_message(
            &pool,
            &NewMessage {
                session_id: sess.id,
                role: "user".to_string(),
                raw_content: format!("turn {turn}"),
                folded_blocks: Some(fold_json.clone()),
                pruned: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        store::insert_message(
            &pool,
            &NewMessage {
                session_id: sess.id,
                role: "assistant".to_string(),
                raw_content: format!("answer {turn}"),
                prompt_tokens: Some(1_000),
                cached_tokens: Some(800),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }

    let summaries = sfoltire_gateway::db::introspect::list_sessions(&pool, Some("dedup-proj"), 10)
        .await
        .unwrap();
    assert_eq!(summaries.len(), 1);
    let s = &summaries[0];
    assert_eq!(s.folded_count, 1, "must deduplicate repeated mem_id");
    assert_eq!(
        s.saved_chars, 9_500,
        "unique saved_chars must not inflate 3x"
    );
    assert_eq!(s.cumulative_saved_chars, 28_500);
    assert!((s.block_saved_pct - 95.0).abs() < 0.1);
    assert!(s.saved_pct > 70.0 && s.saved_pct < 90.0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn multimodal_image_payload_bypasses_2mb_limit_and_realistic_char_budget(pool: PgPool) {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "chatcmpl-mm",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "pagoda image ok" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 1200, "completion_tokens": 12, "prompt_tokens_details": { "cached_tokens": 0 } }
        })))
        .mount(&upstream)
        .await;

    let mut cfg = Config {
        project: "mm-test".to_string(),
        upstream_url: format!("{}/v1", upstream.uri()),
        embed_enabled: false,
        upstream_max_ctx: Some(131_072),
        ..Config::default()
    };
    cfg.refold.activate_pct = 0.45;
    let gw = Gateway::for_tests(cfg, pool.clone());

    // ~2.6 MiB base64 PNG exceeds Axum's default 2 MiB limit unless DefaultBodyLimit is raised.
    let big_b64 = format!("data:image/png;base64,{}", "A".repeat(2_700_000));
    let msgs = vec![serde_json::json!({
        "role": "user",
        "content": [
            { "type": "text", "text": "Inspect this render screenshot" },
            { "type": "image_url", "image_url": { "url": big_b64 } }
        ]
    })];
    let est_chars = sfoltire_gateway::service::estimate_messages_prompt_chars(&msgs);
    assert!(
        est_chars < 10_000,
        "multimodal base64 must count ~4,800 image chars, got {est_chars}"
    );

    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();
    let res = http
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "qwen4",
            "stream": false,
            "messages": msgs
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200, "2.6 MiB image request must not 413");
    let body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "pagoda image ok");
}

#[sqlx::test(migrations = "../../migrations")]
async fn folds_oversized_tool_call_arguments_preserving_json_dict(pool: PgPool) {
    let gw = gateway(pool.clone());
    let mut messages = vec![serde_json::json!({ "role": "user", "content": "build scene" })];
    for idx in 1..=5 {
        let code = (0..120)
            .map(|l| format!("const layer_{idx}_{l} = {l} * 2;"))
            .collect::<Vec<_>>()
            .join("\n");
        let args = serde_json::to_string(&serde_json::json!({
            "path": format!("/workspace/demo/layer_{idx}.js"),
            "content": code,
        }))
        .unwrap();
        messages.push(serde_json::json!({
            "role": "assistant",
            "content": "",
            "tool_calls": [{
                "id": format!("call_{idx}"),
                "type": "function",
                "function": { "name": "write", "arguments": args }
            }]
        }));
        messages.push(serde_json::json!({
            "role": "tool",
            "tool_call_id": format!("call_{idx}"),
            "content": format!("wrote layer_{idx}.js")
        }));
    }

    let mut body = serde_json::json!({ "model": "qwen4", "messages": messages });
    let outcome = gw
        .prune_chat_request_session(&mut body, "tc-fold", Some("finish scene"), None)
        .await
        .unwrap();
    assert!(
        outcome.folded.len() >= 2,
        "older write tool_calls must be folded (got {})",
        outcome.folded.len()
    );

    // First write call's `arguments` must still be valid JSON object with path intact and content stubbed!
    let arg_str = body["messages"][1]["tool_calls"][0]["function"]["arguments"]
        .as_str()
        .expect("arguments remains a JSON string");
    let parsed: serde_json::Value = serde_json::from_str(arg_str).expect("valid JSON dict");
    assert_eq!(parsed["path"], "/workspace/demo/layer_1.js");
    let stub = parsed["content"].as_str().unwrap();
    assert!(stub.starts_with("[folded:read "), "got: {stub}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn tool_continuation_and_contracts_dedup_user_and_guard_syntax(pool: PgPool) {
    let gw = gateway(pool.clone());
    let sess = gw.ensure_session("dedup-loop", "qwen4").await.unwrap();

    // Turn 1: initial user request + fold A + assistant text before tool call.
    let fold_a = sfoltire_gateway::service::PruneOutcome {
        folded: vec![sfoltire_gateway::service::FoldedRecord {
            mem_id: "mem:1111222233334444".to_string(),
            kind: "read".to_string(),
            path: "src/app.py".to_string(),
            symbol: String::new(),
            line_start: 1,
            line_end: 50,
            reason: "Folded".to_string(),
            original_chars: 4000,
            saved_chars: 3800,
        }],
        saved_chars: 3800,
        kept_large_blocks: 0,
        effective_l_work: 0,
    };
    gw.record_user_turn_step(sess.id, "build widget", &fold_a, false)
        .await
        .unwrap();
    gw.record_assistant_turn(
        sess.id,
        "checking file now",
        None,
        &sfoltire_gateway::service::UsageReport::default(),
    )
    .await
    .unwrap();

    // Next HTTP call inside the same tool loop (last msg role = tool), with fold B.
    let fold_b = sfoltire_gateway::service::PruneOutcome {
        folded: vec![sfoltire_gateway::service::FoldedRecord {
            mem_id: "mem:5555666677778888".to_string(),
            kind: "bash".to_string(),
            path: String::new(),
            symbol: String::new(),
            line_start: 1,
            line_end: 80,
            reason: "FoldedByPressure".to_string(),
            original_chars: 8000,
            saved_chars: 7700,
        }],
        saved_chars: 7700,
        kept_large_blocks: 0,
        effective_l_work: 0,
    };
    gw.record_user_turn_step(sess.id, "build widget", &fold_b, true)
        .await
        .unwrap();

    let rows = store::messages_for_session(&pool, sess.id, 50)
        .await
        .unwrap();
    let user_rows: Vec<_> = rows.iter().filter(|m| m.role == "user").collect();
    assert_eq!(
        user_rows.len(),
        1,
        "tool continuation must not duplicate user row"
    );
    let merged_folds = user_rows[0]
        .folded_blocks
        .as_ref()
        .and_then(|v| v.as_array())
        .unwrap();
    assert_eq!(merged_folds.len(), 2, "must merge both unique mem_ids");

    // Verify deterministic syntax + identifier-drift guards fire on trailing tool loop step.
    let ref_block = block(
        "dedup-loop",
        "read",
        "schema.py",
        "",
        "schema = {'date_1': '2026-12-12', 'total_placed': 10}",
        None,
    );
    store::upsert_memory_blocks(&pool, std::slice::from_ref(&ref_block))
        .await
        .unwrap();
    store::append_session_folded_ids(&pool, sess.id, std::slice::from_ref(&ref_block.mem_id))
        .await
        .unwrap();
    let refreshed_sess = gw.session(sess.id).await.unwrap().unwrap();

    let mut body = serde_json::json!({
        "model": "qwen4",
        "messages": [
            { "role": "user", "content": "update worker" },
            {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": "call_w",
                    "type": "function",
                    "function": {
                        "name": "write",
                        "arguments": "{\"path\":\"worker.py\",\"content\":\"def run():\\n    return [date_01\\n\"}"
                    }
                }]
            },
            { "role": "tool", "tool_call_id": "call_w", "content": "wrote worker.py" }
        ]
    });
    gw.prune_chat_request_session(
        &mut body,
        "dedup-loop",
        Some("update worker"),
        Some(&refreshed_sess),
    )
    .await
    .unwrap();
    let tail_tool = body["messages"][2]["content"].as_str().unwrap();
    assert!(
        tail_tool.contains("[syntax_guard (worker.py): unclosed '['"),
        "expected syntax_guard in {tail_tool}"
    );
    assert!(
        tail_tool.contains("'date_01' vs established 'date_1'"),
        "expected identifier-drift guard in {tail_tool}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn streaming_length_rescue_recovers_blank_reasoning_sse(pool: PgPool) {
    struct StreamRescueMock;
    impl Respond for StreamRescueMock {
        fn respond(&self, req: &Request) -> ResponseTemplate {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let msgs = body["messages"].as_array().cloned().unwrap_or_default();
            let is_plan_compress = msgs.len() == 1
                && msgs[0]["content"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Compress this partial reasoning");
            let is_continuation = msgs
                .last()
                .and_then(|m| m["content"].as_str())
                .is_some_and(|s| s.contains("Continue from the analysis above"));

            if is_plan_compress {
                return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "choices": [{ "message": { "role": "assistant", "content": "Plan: emit final answer 42." }, "finish_reason": "stop" }]
                }));
            }
            if is_continuation {
                let sse = concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Final rescued answer: 42\"},\"finish_reason\":null}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":8,\"total_tokens\":108}}\n\n",
                    "data: [DONE]\n\n"
                );
                return ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(sse);
            }
            // Initial stream exhausts max_tokens inside reasoning_content with blank visible content.
            let sse = concat!(
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Analyzing step 1... \"},\"finish_reason\":null}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"almost done with 42\"},\"finish_reason\":\"length\"}],\"usage\":{\"prompt_tokens\":80,\"completion_tokens\":64,\"total_tokens\":144}}\n\n",
                "data: [DONE]\n\n"
            );
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse)
        }
    }

    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(StreamRescueMock)
        .mount(&upstream)
        .await;

    let cfg = Config {
        project: "rescue-stream".to_string(),
        upstream_url: format!("{}/v1", upstream.uri()),
        embed_enabled: false,
        length_rescue: true,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();

    let resp = http
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "qwen4",
            "stream": true,
            "max_tokens": 64,
            "messages": [{ "role": "user", "content": "solve x" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body = resp.text().await.unwrap();
    assert!(
        body.contains("Analyzing step 1..."),
        "reasoning stream should be preserved: {body}"
    );
    assert!(
        body.contains("Final rescued answer: 42"),
        "stream length_rescue should emit continuation answer: {body}"
    );
    assert!(
        !body.contains("\"finish_reason\":\"length\""),
        "held blank finish_reason=length must not reach the client: {body}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn upsert_project_activation_and_workspace_routing(pool: PgPool) {
    let gw = gateway(pool.clone());
    let outcome = gw
        .upsert_project_kb(
            sfoltire_gateway::service::UpsertProjectInput {
                project: "demo2-kb".to_string(),
                title: Some("Demo 2 Snowglobe".to_string()),
                description: Some("Isolated shader scene".to_string()),
                source_kind: Some("mixed".to_string()),
                root_path: Some("/workspace/assets/demo2".to_string()),
                index_root: false,
                include_research_docs: false,
                documents: vec![sfoltire_gateway::service::UpsertDocumentInput {
                    title: "Shader Spec".to_string(),
                    content: "Fresnel glass dome spec with bloom pass.".to_string(),
                    path: Some("spec.md".to_string()),
                }],
                embed: false,
                async_embed: Some(false),
                activate: true,
            },
            |_| Ok(()),
        )
        .await
        .unwrap();
    assert!(outcome.activated);
    assert_eq!(outcome.ingested_blocks, 1);
    assert_eq!(gw.active_default_project().await, "demo2-kb");

    let roots = store::project_roots(&pool).await.unwrap();
    let msgs = vec![serde_json::json!({
        "role": "assistant",
        "content": "",
        "tool_calls": [{
            "id": "c1",
            "type": "function",
            "function": {
                "name": "write",
                "arguments": "{\"path\":\"/workspace/assets/demo2/index.html\",\"content\":\"ok\"}"
            }
        }]
    })];
    let matched = sfoltire_gateway::service::match_workspace_project(&msgs, &roots, "sfoltire");
    assert_eq!(matched.as_deref(), Some("demo2-kb"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn session_isolation_and_global_cross_kb_search(pool: PgPool) {
    let gw = gateway(pool.clone());
    let sess = gw.ensure_session("kb-alpha", "qwen4").await.unwrap();

    let corpus_alpha = block(
        "kb-alpha",
        "prose",
        "alpha/notes.md",
        "lantern_spec",
        "voxel_pagoda_lantern shader notes in alpha KB",
        Some(vector_for("voxel_pagoda_lantern alpha")),
    );
    let corpus_beta = block(
        "kb-beta",
        "read",
        "beta/scene.rs",
        "pagoda_render",
        "voxel_pagoda_lantern mesh builder in beta KB",
        Some(vector_for("voxel_pagoda_lantern beta")),
    );
    let mut session_fold = block(
        "kb-alpha",
        "tool",
        "",
        "turn3",
        "voxel_pagoda_lantern temporary tool output from turn 3",
        Some(vector_for("voxel_pagoda_lantern tool")),
    );
    session_fold.session_id = Some(sess.id);
    let mut think_fold = block(
        "kb-alpha",
        "think",
        "",
        "turn3_think",
        "voxel_pagoda_lantern internal reasoning monologue",
        Some(vector_for("voxel_pagoda_lantern think")),
    );
    think_fold.session_id = Some(sess.id);

    let alpha_id = corpus_alpha.mem_id.clone();
    let beta_id = corpus_beta.mem_id.clone();
    let fold_id = session_fold.mem_id.clone();
    let think_id = think_fold.mem_id.clone();

    store::upsert_memory_blocks(
        &pool,
        &[corpus_alpha, corpus_beta, session_fold, think_fold],
    )
    .await
    .unwrap();

    let clean_hits = gw
        .search(SearchRequest {
            query: "voxel_pagoda_lantern".to_string(),
            project: Some("kb-alpha".to_string()),
            top_k: Some(10),
            source_kinds: None,
            path_prefix: None,
            include_ppr: false,
            exclude_session_folds: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let clean_ids: HashSet<String> = clean_hits.iter().map(|h| h.mem_id.clone()).collect();
    assert!(clean_ids.contains(&alpha_id));
    assert!(
        !clean_ids.contains(&fold_id),
        "session-stamped fold must be excluded when exclude_session_folds=true: {clean_ids:?}"
    );

    let all_alpha_hits = gw
        .search(SearchRequest {
            query: "voxel_pagoda_lantern".to_string(),
            project: Some("kb-alpha".to_string()),
            top_k: Some(10),
            source_kinds: None,
            path_prefix: None,
            include_ppr: false,
            exclude_session_folds: false,
            ..Default::default()
        })
        .await
        .unwrap();
    let all_alpha_ids: HashSet<String> = all_alpha_hits.iter().map(|h| h.mem_id.clone()).collect();
    assert!(
        all_alpha_ids.contains(&fold_id),
        "session-stamped tool fold should appear when exclude_session_folds=false"
    );
    assert!(
        !all_alpha_ids.contains(&think_id),
        "think fold must remain excluded by default unless source_kinds explicitly asks for think"
    );

    let global_hits = gw
        .search(SearchRequest {
            query: "voxel_pagoda_lantern".to_string(),
            project: Some("*".to_string()),
            top_k: Some(10),
            source_kinds: None,
            path_prefix: None,
            include_ppr: false,
            exclude_session_folds: true,
            ..Default::default()
        })
        .await
        .unwrap();
    let global_ids: HashSet<String> = global_hits.iter().map(|h| h.mem_id.clone()).collect();
    assert!(
        global_ids.contains(&alpha_id) && global_ids.contains(&beta_id),
        "global project='*' search must merge results across KBs: {global_ids:?}"
    );
    assert!(!global_ids.contains(&fold_id));
}

#[sqlx::test(migrations = "../../migrations")]
async fn graph_endpoint_non_prose_and_delete_truth(pool: PgPool) {
    let gw = gateway(pool.clone());
    let b1 = block(
        "bench-graph-kb",
        "read",
        "pkg/mod_a.py",
        "read pkg/mod_a.py",
        "def run(): return 'calls mod_b.py helper'\n",
        None,
    );
    let b2 = block(
        "bench-graph-kb",
        "read",
        "pkg/mod_b.py",
        "read pkg/mod_b.py",
        "def helper(): return 42\n",
        None,
    );
    store::upsert_memory_blocks(&pool, &[b1, b2]).await.unwrap();

    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();

    let build_resp = http
        .post(format!("{base}/v1/projects/bench-graph-kb/graph"))
        .send()
        .await
        .unwrap();
    assert_eq!(build_resp.status(), 200);
    let build_json: serde_json::Value = build_resp.json().await.unwrap();
    let doc_edges = build_json["doc_edges"].as_i64().unwrap_or(0);
    assert!(
        doc_edges > 0,
        "non-prose read/bash blocks should still build sequential/ref graph edges: {build_json}"
    );

    let overview_resp = http
        .get(format!("{base}/v1/projects/bench-graph-kb/graph"))
        .send()
        .await
        .unwrap();
    assert_eq!(overview_resp.status(), 200);
    let overview: serde_json::Value = overview_resp.json().await.unwrap();
    assert!(overview["total_edges"].as_i64().unwrap_or(0) > 0);
    assert!(!overview["top_nodes"].as_array().unwrap().is_empty());
    assert!(!overview["sample_edges"].as_array().unwrap().is_empty());

    let fact_resp = http
        .post(format!("{base}/v1/truth"))
        .json(&serde_json::json!({
            "project": "bench-graph-kb",
            "subject": "graph_smoke",
            "predicate": "pin",
            "value": "verified",
            "truth_status": "VERIFIED_TRUE"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(fact_resp.status(), 201);
    let fact_json: serde_json::Value = fact_resp.json().await.unwrap();
    let fact_id = fact_json["id"].as_i64().unwrap();

    let del_refused = http
        .delete(format!("{base}/v1/truth/{fact_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_refused.status(), 409);

    let del_resp = http
        .delete(format!(
            "{base}/v1/truth/{fact_id}?force=true&actor=test-suite&reason=graph_smoke_cleanup"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), 200);
    let del_json: serde_json::Value = del_resp.json().await.unwrap();
    assert_eq!(del_json["revoked"].as_bool(), Some(true));
    assert_eq!(del_json["revoked_by"].as_str(), Some("test-suite"));
    assert_eq!(
        del_json["revoked_reason"].as_str(),
        Some("graph_smoke_cleanup")
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn upsert_project_kb_handles_multibyte_chunk_boundaries(pool: PgPool) {
    let gw = gateway(pool.clone());
    // Fill ~1,599 bytes before inserting multi-byte UTF-8 characters (`¿`, `•`, `ó`, `漢字`)
    // so `range.end - 1` lands inside a multi-byte character at the 1,600-byte chunk split.
    let mut doc = "a".repeat(1598);
    doc.push_str("¿•ó漢字\n");
    doc.push_str(&"¿•ó漢字 ".repeat(120));

    let outcome = gw
        .upsert_project_kb(
            sfoltire_gateway::service::UpsertProjectInput {
                project: "utf8-chunk-kb".to_string(),
                title: Some("UTF-8 Chunk Boundary".to_string()),
                description: None,
                source_kind: Some("docs".to_string()),
                root_path: None,
                index_root: false,
                include_research_docs: false,
                documents: vec![sfoltire_gateway::service::UpsertDocumentInput {
                    title: "multibyte.md".to_string(),
                    content: doc,
                    path: Some("multibyte.md".to_string()),
                }],
                embed: false,
                async_embed: Some(false),
                activate: false,
            },
            |_| Ok(()),
        )
        .await
        .unwrap();
    assert!(outcome.ingested_blocks >= 2);
}

#[sqlx::test(migrations = "../../migrations")]
async fn cot_two_phase_pruning_strips_historical_and_caps_active(pool: PgPool) {
    let cfg = Config {
        project: "cot-test".to_string(),
        preserve_prefix_below_watermark: false,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let sess = store::create_session(&pool, "cot-test", "qwen4")
        .await
        .unwrap();

    let huge_cot = format!(
        "{}\n{}",
        "step alpha beta gamma. ".repeat(350),
        "final reasoning check ".repeat(350)
    );
    assert!(huge_cot.len() > 12_000);

    let msgs = vec![
        serde_json::json!({ "role": "system", "content": "Be concise." }),
        serde_json::json!({ "role": "user", "content": "Turn 1 question" }),
        serde_json::json!({
            "role": "assistant",
            "reasoning_content": "Historical CoT that should be stripped cleanly.",
            "content": "<think>Inline historical leak</think>Turn 1 visible answer"
        }),
        serde_json::json!({ "role": "user", "content": "Turn 2 question with active tool loop" }),
        // Sub-step 0 (older than newest 2 -> should be stripped)
        serde_json::json!({
            "role": "assistant",
            "reasoning_content": "Substep 0 reasoning should be pruned.",
            "content": "<think>substep 0 inline</think>",
            "tool_calls": [{ "id": "c0", "type": "function", "function": { "name": "bash", "arguments": "{\"command\":\"ls\"}" } }]
        }),
        serde_json::json!({ "role": "tool", "tool_call_id": "c0", "content": "ok0" }),
        // Sub-step 1 (second newest -> preserved, but huge CoT capped via collapse_reasoning)
        serde_json::json!({
            "role": "assistant",
            "reasoning_content": huge_cot,
            "content": "",
            "tool_calls": [{ "id": "c1", "type": "function", "function": { "name": "bash", "arguments": "{\"command\":\"pwd\"}" } }]
        }),
        serde_json::json!({ "role": "tool", "tool_call_id": "c1", "content": "ok1" }),
        // Sub-step 2 (newest -> preserved)
        serde_json::json!({
            "role": "assistant",
            "reasoning_content": "Latest reasoning preserved intact.",
            "content": "",
            "tool_calls": [{ "id": "c2", "type": "function", "function": { "name": "bash", "arguments": "{\"command\":\"date\"}" } }]
        }),
        serde_json::json!({ "role": "tool", "tool_call_id": "c2", "content": "ok2" }),
    ];

    let mut body = serde_json::json!({ "model": "qwen4", "messages": msgs });
    let outcome = gw
        .prune_chat_request_session(&mut body, "cot-test", None, Some(&sess))
        .await
        .unwrap();
    let out_msgs = body["messages"].as_array().unwrap();

    // Historical assistant turn (idx 2): CoT completely stripped, visible answer kept.
    assert!(
        out_msgs[2].get("reasoning_content").is_none(),
        "msg 2 reasoning_content still present"
    );
    assert_eq!(
        out_msgs[2]["content"].as_str(),
        Some("Turn 1 visible answer")
    );

    // Active sub-step 0 (idx 4): CoT completely stripped.
    assert!(
        out_msgs[4].get("reasoning_content").is_none(),
        "active substep 0 CoT should be pruned"
    );
    assert_eq!(out_msgs[4]["content"].as_str(), Some(""));

    // Active sub-step 1 (idx 6): preserved but capped below 12_000 chars.
    let rc6 = out_msgs[6]["reasoning_content"].as_str().unwrap_or("");
    assert!(
        !rc6.is_empty() && rc6.len() < 12_000,
        "oversized active CoT len={}",
        rc6.len()
    );

    // Active sub-step 2 (idx 8): preserved intact.
    assert_eq!(
        out_msgs[8]["reasoning_content"].as_str(),
        Some("Latest reasoning preserved intact.")
    );

    // Zero think rows folded/persisted to memory_blocks.
    assert!(outcome.folded.iter().all(|f| f.kind != "think"));
    assert!(outcome.saved_chars > 10_000);
}

#[sqlx::test(migrations = "../../migrations")]
async fn toolless_auto_recall_and_nul_utf8_safety(pool: PgPool) {
    let mut cfg = Config {
        project: "nul-utf8-kb".to_string(),
        tail_recall_chars: 2500,
        embed_enabled: false,
        ..Config::default()
    };
    cfg.refold.activate_pct = 0.0;
    cfg.refold.target_low_pct = 0.0;
    cfg.refold.keep_recent = 0;
    cfg.refold.stride = 1;
    cfg.refold.max_inline_chars = 800;
    let gw = Gateway::for_tests(cfg, pool.clone());
    let session = store::create_session(&pool, "nul-utf8-kb", "qwen4")
        .await
        .unwrap();

    // Verify NUL byte stripping on DB insert + live ReFold auto_recall without tools.
    let mut raw = "cabecera segura ¿•ó漢字\0\n".to_string();
    raw.push_str(&"línea de relleno estándar — datos nominales.\n".repeat(120));
    raw.push_str("hallazgo crítico: DiagSentinel77 token=¿OK?\0 finalizado.\n");
    raw.push_str(&"cola de texto estándar.\n".repeat(20));

    // Turn 1: user doesn't mention DiagSentinel77 yet -> block folds into DB (stripping \0)
    // and is committed to `session.folded_mem_ids`.
    let turn1_msgs = vec![
        serde_json::json!({ "role": "user", "content": "Analizá el log" }),
        serde_json::json!({
            "role": "assistant",
            "content": "",
            "tool_calls": [{ "id": "t_read", "type": "function", "function": { "name": "read", "arguments": "{\"path\":\"logs/diag.txt\"}" } }]
        }),
        serde_json::json!({
            "role": "tool",
            "tool_call_id": "t_read",
            "content": raw
        }),
        serde_json::json!({
            "role": "assistant",
            "content": "Listo, archivo leído."
        }),
        serde_json::json!({
            "role": "user",
            "content": "Resumí brevemente qué viste."
        }),
    ];
    let mut body1 = serde_json::json!({ "model": "qwen4", "messages": turn1_msgs });
    let outcome1 = gw
        .prune_chat_request_session(
            &mut body1,
            "nul-utf8-kb",
            Some("Resumí brevemente qué viste."),
            Some(&session),
        )
        .await
        .unwrap();
    assert!(
        !outcome1.folded.is_empty(),
        "expected Turn 1 tool log to be folded"
    );
    let folded_id = outcome1.folded[0].mem_id.clone();

    let fetched = store::get_memory_block(&pool, &folded_id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        !fetched.raw_content.contains('\0'),
        "NUL byte survived DB write"
    );

    // Turn 2: reload session with committed block ID and ask about DiagSentinel77 without tools.
    let updated_session = store::get_session(&pool, session.id)
        .await
        .unwrap()
        .unwrap();
    let mut turn2_msgs = body1["messages"].as_array().unwrap().clone();
    turn2_msgs.push(serde_json::json!({ "role": "assistant", "content": "Archivo procesado." }));
    turn2_msgs.push(serde_json::json!({
        "role": "user",
        "content": "Revisá hallazgo crítico DiagSentinel77"
    }));
    let mut body2 = serde_json::json!({ "model": "qwen4", "messages": turn2_msgs });
    // Also verify monotonic replay of raw tool content commits/recalls cleanly with zero tools.
    body2["messages"][2]["content"] = serde_json::json!(raw);
    gw.prune_chat_request_session(
        &mut body2,
        "nul-utf8-kb",
        Some("Revisá hallazgo crítico DiagSentinel77"),
        Some(&updated_session),
    )
    .await
    .unwrap();

    let tail = body2["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(
        !tail.contains("call recall_memory"),
        "dead tool prompt leaked: {tail}"
    );
    assert!(
        tail.contains("token=¿OK?"),
        "auto_recall missing recalled snippet payload: {tail}"
    );
    assert!(
        tail.contains("[auto_recall "),
        "expected auto_recall injection: {tail}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn code_inspect_and_passive_syntax_diagnostics_end_to_end(pool: PgPool) {
    let dir = std::env::temp_dir().join(format!("sfoltire-inspect-{}", uuid::Uuid::new_v4()));
    let src_dir = dir.join("src");
    std::fs::create_dir_all(&src_dir).unwrap();

    // >2200 chars function so indexer splits into #1 and #2 chunks, plus trait definition.
    let mut big_body = String::from("pub trait Worker {\n    fn work(&self);\n}\n\npub fn leaf_helper() {}\n\npub fn long_runner() -> usize {\n    let mut acc = 0usize;\n");
    for i in 0..70 {
        big_body.push_str(&format!(
            "    acc += {i}; // padding line for multi-chunk symbol span {i}\n"
        ));
    }
    big_body.push_str("    acc + 999\n}\n");
    std::fs::write(src_dir.join("base.rs"), &big_body).unwrap();

    let app_ok = r#"use crate::base::Worker;

pub struct Runner;

impl Worker for Runner {
    fn work(&self) {
        leaf_helper();
    }
}

pub fn entry_point(r: &Runner) {
    r.work();
}
"#;
    std::fs::write(src_dir.join("app.rs"), app_ok).unwrap();

    let cfg = Config {
        project: "inspect-e2e".to_string(),
        embed_enabled: false,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    let mut req = sfoltire_gateway::indexer::IndexRequest::new(&dir, "inspect-e2e");
    req.embed = false;
    let report = sfoltire_gateway::indexer::index_project(&gw, &req)
        .await
        .unwrap();
    assert_eq!(report.files, 2);

    // 1. `symbol`: stitches full untruncated source across multi-chunk symbol.
    let sym = gw
        .code_inspect(sfoltire_gateway::db::introspect::CodeInspectRequest {
            action: "symbol".into(),
            project: Some("inspect-e2e".into()),
            target: Some("long_runner".into()),
            path: Some("src/base.rs".into()),
            depth: None,
            direction: None,
            top_k: None,
            max_chars: Some(20_000),
        })
        .await
        .unwrap();
    let code = sym.code.expect("symbol code");
    assert!(code.contains("pub fn long_runner"), "{code}");
    assert!(code.contains("acc + 999"), "tail chunk missing: {code}");

    // 2. `neighbors`: follows call/inherit edges, never explodes through `define`.
    let nb = gw
        .code_inspect(sfoltire_gateway::db::introspect::CodeInspectRequest {
            action: "neighbors".into(),
            project: Some("inspect-e2e".into()),
            target: Some("Runner".into()),
            path: Some("src/app.rs".into()),
            depth: Some(2),
            direction: Some("both".into()),
            top_k: Some(20),
            max_chars: None,
        })
        .await
        .unwrap();
    assert!(
        nb.neighbors
            .iter()
            .all(|n| n.edge_kind == "call" || n.edge_kind == "inherit"),
        "define edge leaked into neighbors: {:?}",
        nb.neighbors
    );
    assert!(
        nb.neighbors
            .iter()
            .any(|n| n.edge_kind == "inherit" && n.symbol == "Worker"),
        "expected inherit -> Worker edge: {:?}",
        nb.neighbors
    );
    assert!(
        nb.imports.iter().any(|i| i.path == "src/base.rs"),
        "expected file import edge to src/base.rs: {:?}",
        nb.imports
    );

    // 3. `outline`: clean syntax_errors = [], excludes `#N` continuation chunks.
    let outline_ok = gw
        .code_inspect(sfoltire_gateway::db::introspect::CodeInspectRequest {
            action: "outline".into(),
            project: Some("inspect-e2e".into()),
            target: None,
            path: Some("src/base.rs".into()),
            depth: None,
            direction: None,
            top_k: None,
            max_chars: None,
        })
        .await
        .unwrap();
    assert!(outline_ok.syntax_errors.is_empty());
    assert!(outline_ok.symbols.iter().all(|s| !s.symbol.contains('#')));

    // 4. Introduce syntax error -> indexed + [syntax_alert] injected on user turn -> fix clears it.
    std::fs::write(
        src_dir.join("app.rs"),
        "pub fn broken(a: i32 {\n    let x = 1;\n",
    )
    .unwrap();
    req.force = true;
    sfoltire_gateway::indexer::index_project(&gw, &req)
        .await
        .unwrap();

    let (err_files, err_total) =
        sfoltire_gateway::db::introspect::syntax_error_counts(&pool, Some("inspect-e2e"))
            .await
            .unwrap();
    assert_eq!(err_files, 1);
    assert!(err_total >= 1);

    let mut chat = serde_json::json!({
        "model": "qwen4",
        "messages": [{ "role": "user", "content": "Check app.rs" }]
    });
    gw.prune_chat_request_session(&mut chat, "inspect-e2e", Some("Check app.rs"), None)
        .await
        .unwrap();
    assert!(
        chat["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("[syntax_alert: src/app.rs:"),
        "expected syntax_alert note: {}",
        chat["messages"][0]["content"]
    );

    // Fix app.rs and reindex -> error count drops to 0.
    std::fs::write(src_dir.join("app.rs"), app_ok).unwrap();
    sfoltire_gateway::indexer::index_project(&gw, &req)
        .await
        .unwrap();
    let (err_files_after, err_total_after) =
        sfoltire_gateway::db::introspect::syntax_error_counts(&pool, Some("inspect-e2e"))
            .await
            .unwrap();
    assert_eq!((err_files_after, err_total_after), (0, 0));

    let audit = sfoltire_gateway::db::introspect::privacy_audit(&pool)
        .await
        .unwrap();
    assert!(audit.clean, "unexpected privacy hits: {audit:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[sqlx::test(migrations = "../../migrations")]
async fn synthetic_tool_image_user_wrapper_preserves_cot_and_prevents_collapse(pool: PgPool) {
    let gw = Gateway::for_tests(
        Config {
            project: "cot-anticollapse".to_string(),
            embed_enabled: false,
            tail_truth: true,
            preserve_prefix_below_watermark: false,
            ..Config::default()
        },
        pool.clone(),
    );
    let sess = gw
        .ensure_session("cot-anticollapse", "qwen4")
        .await
        .unwrap();
    gw.report_fact(sfoltire_gateway::db::models::NewFact {
        project: "cot-anticollapse".into(),
        subject: "shader".into(),
        predicate: "pin".into(),
        value_json: serde_json::json!("WebGPU must check canvas dimensions"),
        truth_status: "VERIFIED_TRUE".into(),
        author_agent: "audit".into(),
        author_model: "qwen4".into(),
        session_id: Some(sess.id),
        confidence: 1.0,
        ..Default::default()
    })
    .await
    .unwrap();

    let mut body_a = serde_json::json!({
        "model": "qwen4",
        "messages": [
            { "role": "user", "content": "Investigate shader readback" },
            {
                "role": "assistant",
                "reasoning_content": "Oldest substep CoT #0 beyond tail 2 should be stripped.",
                "content": "",
                "tool_calls": [{ "id": "c0", "type": "function", "function": { "name": "bash", "arguments": "{\"command\":\"echo 0\"}" } }]
            },
            { "role": "tool", "tool_call_id": "c0", "content": "ok0" },
            {
                "role": "assistant",
                "reasoning_content": "Substep 1 reasoning stays alive.",
                "content": "",
                "tool_calls": [{ "id": "c1", "type": "function", "function": { "name": "bash", "arguments": "{\"command\":\"echo 1\"}" } }]
            },
            { "role": "tool", "tool_call_id": "c1", "content": "ok1" },
            {
                "role": "assistant",
                "reasoning_content": "Substep 2 reasoning stays alive across synthetic image.",
                "content": "",
                "tool_calls": [{ "id": "c2", "type": "function", "function": { "name": "bash", "arguments": "{\"command\":\"cdp_shot\"}" } }]
            },
            { "role": "tool", "tool_call_id": "c2", "content": "saved shot" },
            {
                "role": "user",
                "content": [
                    { "type": "text", "text": "Attached image(s) from tool result:" },
                    { "type": "image_url", "image_url": { "url": "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=" } }
                ]
            }
        ]
    });
    assert!(sfoltire_gateway::service::is_synthetic_tool_user_message(
        body_a["messages"].as_array().unwrap(),
        7
    ));
    gw.prune_chat_request_session(
        &mut body_a,
        "cot-anticollapse",
        Some("Investigate shader readback"),
        Some(&sess),
    )
    .await
    .unwrap();
    let msgs_a = body_a["messages"].as_array().unwrap();
    assert!(
        msgs_a[1].get("reasoning_content").is_none(),
        "oldest turn beyond tail 2 should be stripped"
    );
    assert_eq!(
        msgs_a[5]["reasoning_content"].as_str(),
        Some("Substep 2 reasoning stays alive across synthetic image."),
        "active CoT before synthetic tool image must remain intact"
    );
    let synth_text = msgs_a[7]["content"][0]["text"].as_str().unwrap_or("");
    assert!(
        !synth_text.contains("[truth_ledger"),
        "truth pins must stay on real human turn, not synthetic image wrapper: {synth_text}"
    );
    assert!(
        msgs_a[0]["content"]
            .as_str()
            .unwrap_or("")
            .contains("[truth_ledger"),
        "truth pin should attach to last REAL human turn"
    );

    let long_cot = "Hypothesis check step. ".repeat(160);
    let mut body_b = serde_json::json!({
        "model": "qwen4",
        "messages": [
            { "role": "user", "content": "Turn 1" },
            { "role": "assistant", "reasoning_content": "Old CoT #1 stripped", "content": "Ans 1" },
            { "role": "user", "content": "Turn 2" },
            { "role": "assistant", "reasoning_content": long_cot, "content": "Ans 2" },
            { "role": "user", "content": "Turn 3" },
            { "role": "assistant", "reasoning_content": "Recent anchor CoT #3", "content": "Ans 3" },
            { "role": "user", "content": "Turn 4 new real question" }
        ]
    });
    gw.prune_chat_request_session(
        &mut body_b,
        "cot-anticollapse",
        Some("Turn 4 new real question"),
        Some(&sess),
    )
    .await
    .unwrap();
    let msgs_b = body_b["messages"].as_array().unwrap();
    assert!(msgs_b[1].get("reasoning_content").is_none());
    let anchor2 = msgs_b[3]["reasoning_content"].as_str().unwrap_or("");
    assert!(
        !anchor2.is_empty() && anchor2.len() <= 1_600,
        "anchor 2 should remain collapsed <= 1600 chars, got len={}",
        anchor2.len()
    );
    assert_eq!(
        msgs_b[5]["reasoning_content"].as_str(),
        Some("Recent anchor CoT #3"),
        "most recent tail anchor should remain alive to prevent <think></think> collapse"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn inspect_symbol_source_isolates_homonymous_methods_in_same_file(pool: PgPool) {
    let gw = Gateway::for_tests(
        Config {
            project: "homo-sym".to_string(),
            embed_enabled: false,
            ..Config::default()
        },
        pool.clone(),
    );
    let dir = std::env::temp_dir().join(format!("sfoltire-homo-{}", uuid::Uuid::new_v4()));
    let src_dir = dir.join("src");
    std::fs::create_dir_all(&src_dir).unwrap();
    let filler: String = (0..22).map(|i| format!("// filler line {i}\n")).collect();
    let file_src = format!(
        "pub struct Alpha;\nimpl Alpha {{\n    pub fn new() -> i32 {{\n        111\n    }}\n}}\n{filler}pub struct Beta;\nimpl Beta {{\n    pub fn new() -> i32 {{\n        222\n    }}\n}}\n"
    );
    std::fs::write(src_dir.join("lib.rs"), &file_src).unwrap();

    let req = sfoltire_gateway::indexer::IndexRequest {
        root: dir.clone(),
        project: "homo-sym".into(),
        embed: false,
        queue_embeddings: false,
        force: true,
        prune: false,
        include_docs: false,
        include_research_docs: false,
        max_file_bytes: 1_000_000,
        chunk_chars: 2_000,
        chunk_overlap: 200,
    };
    sfoltire_gateway::indexer::index_project(&gw, &req)
        .await
        .unwrap();

    let id_alpha = sfoltire_core::FoldedBlock::symbol_mem_id("homo-sym", "src/lib.rs", "new", 0);
    let id_beta = sfoltire_core::FoldedBlock::symbol_mem_id("homo-sym", "src/lib.rs", "new", 1);

    let res_a = gw
        .code_inspect(sfoltire_gateway::db::introspect::CodeInspectRequest {
            action: "symbol".into(),
            project: Some("homo-sym".into()),
            target: Some(id_alpha),
            path: Some("src/lib.rs".into()),
            depth: None,
            direction: None,
            top_k: None,
            max_chars: None,
        })
        .await
        .unwrap();
    let code_a = res_a.code.as_deref().unwrap_or("");
    assert!(
        code_a.contains("111") && !code_a.contains("222"),
        "leaked Beta into Alpha: {code_a}"
    );

    let res_b = gw
        .code_inspect(sfoltire_gateway::db::introspect::CodeInspectRequest {
            action: "symbol".into(),
            project: Some("homo-sym".into()),
            target: Some(id_beta),
            path: Some("src/lib.rs".into()),
            depth: None,
            direction: None,
            top_k: None,
            max_chars: None,
        })
        .await
        .unwrap();
    let code_b = res_b.code.as_deref().unwrap_or("");
    assert!(
        code_b.contains("222") && !code_b.contains("111"),
        "leaked Alpha into Beta: {code_b}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[sqlx::test(migrations = "../../migrations")]
async fn monotonic_historical_visual_folding_folds_old_images_and_keeps_recent(pool: PgPool) {
    let gw = Gateway::for_tests(
        Config {
            project: "vis-fold".to_string(),
            embed_enabled: false,
            keep_recent_visuals: 3,
            ..Config::default()
        },
        pool.clone(),
    );
    let mut sess = gw.ensure_session("vis-fold", "qwen4").await.unwrap();

    let mut messages = Vec::new();
    for i in 0..7u8 {
        let mut png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
        png.extend_from_slice(&1920u32.to_be_bytes());
        png.extend_from_slice(&1080u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, i]);
        let uri = format!(
            "data:image/png;base64,{}",
            sfoltire_gateway::media::encode_base64(&png)
        );
        messages.push(serde_json::json!({
            "role": "user",
            "content": [
                { "type": "text", "text": format!("[frame {}/7 <{:.1} seconds>]", i + 1, i as f64) },
                { "type": "image_url", "image_url": { "url": uri } }
            ]
        }));
        messages.push(serde_json::json!({
            "role": "assistant",
            "content": format!("Observed frame {}", i + 1)
        }));
    }
    let mut png_cur = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
    png_cur.extend_from_slice(&1920u32.to_be_bytes());
    png_cur.extend_from_slice(&1080u32.to_be_bytes());
    png_cur.extend_from_slice(&[8, 6, 0, 0, 99]);
    let cur_uri = format!(
        "data:image/png;base64,{}",
        sfoltire_gateway::media::encode_base64(&png_cur)
    );
    messages.push(serde_json::json!({
        "role": "user",
        "content": [
            { "type": "text", "text": "Current screenshot question" },
            { "type": "image_url", "image_url": { "url": cur_uri } }
        ]
    }));

    let mut body = serde_json::json!({ "model": "qwen4", "messages": messages.clone() });
    let outcome = gw
        .prune_chat_request_session(
            &mut body,
            "vis-fold",
            Some("Current screenshot question"),
            Some(&sess),
        )
        .await
        .unwrap();

    let media_folds: Vec<_> = outcome
        .folded
        .iter()
        .filter(|f| f.kind == "media")
        .collect();
    assert_eq!(
        media_folds.len(),
        4,
        "expected oldest 4 of 7 historical images folded: {media_folds:?}"
    );

    let out_msgs = body["messages"].as_array().unwrap();
    for idx in 0..4usize {
        let txt = out_msgs[idx * 2]["content"][1]["text"]
            .as_str()
            .unwrap_or("");
        assert!(
            txt.starts_with("[folded:image image/png 1920x1080 (~2042 vision tok)"),
            "expected folded visual stub at msg {idx}: {txt}"
        );
    }
    for idx in 4..7usize {
        assert_eq!(
            out_msgs[idx * 2]["content"][1]["type"].as_str(),
            Some("image_url"),
            "newest 3 historical images must stay raw"
        );
    }
    assert_eq!(
        out_msgs[14]["content"][1]["type"].as_str(),
        Some("image_url"),
        "current user image must stay raw"
    );

    let stored_raw: String =
        sqlx::query_scalar("SELECT raw_content FROM memory_blocks WHERE mem_id = $1")
            .bind(&media_folds[0].mem_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!stored_raw.contains("data:image/png;base64,"));
    assert!(stored_raw.contains("1920x1080"));

    sess = gw.session(sess.id).await.unwrap().unwrap();
    let mut body2 = serde_json::json!({ "model": "qwen4", "messages": messages });
    let outcome2 = gw
        .prune_chat_request_session(&mut body2, "vis-fold", Some("Follow-up"), Some(&sess))
        .await
        .unwrap();
    let mono_count = outcome2
        .folded
        .iter()
        .filter(|f| f.kind == "media" && f.reason == "FoldedMonotonic")
        .count();
    assert_eq!(
        mono_count, 4,
        "expected monotonic re-fold of committed visual ids"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn list_sessions_computes_live_peak_and_compaction_count(pool: PgPool) {
    let gw = gateway(pool.clone());
    let sess = gw.ensure_session("default", "qwen4").await.unwrap();
    for (idx, (pt, ct)) in [(12_000, 4_096), (35_000, 12_000), (14_000, 8_192)]
        .into_iter()
        .enumerate()
    {
        if idx == 2 {
            // Simulate a real sfoltire fold between the 35k peak and 14k compacted turn.
            sqlx::query(
                "INSERT INTO messages (session_id, role, raw_content, pruned, folded_blocks)
                 VALUES ($1, 'user', 'folded payload', TRUE, '[{\"mem_id\":\"m-compact\",\"saved_chars\":6000,\"original_chars\":8000}]'::jsonb)",
            )
            .bind(sess.id)
            .execute(&pool)
            .await
            .unwrap();
        }
        let usage = sfoltire_gateway::service::UsageReport {
            prompt_tokens: Some(pt),
            cached_tokens: Some(ct),
            ..Default::default()
        };
        gw.record_assistant_turn(sess.id, "ok", None, &usage)
            .await
            .unwrap();
    }
    let rows = sfoltire_gateway::db::introspect::list_sessions(&pool, Some("default"), 10)
        .await
        .unwrap();
    let row = rows.iter().find(|s| s.id == sess.id).unwrap();
    assert_eq!(row.last_prompt_tokens, 14_000);
    assert_eq!(row.last_cached_tokens, 8_192);
    assert_eq!(row.peak_prompt_tokens, 35_000);
    assert_eq!(row.compaction_count, 1);
}
#[sqlx::test(migrations = "../../migrations")]
async fn claimed_after_verified_never_supersedes_active_truth(pool: PgPool) {
    let gw = gateway(pool);
    gw.report_fact(NewFact {
        project: "default".into(),
        subject: "db_cluster".into(),
        predicate: "port".into(),
        value_json: serde_json::json!(5433),
        truth_status: "VERIFIED_TRUE".into(),
        depends_on_paths: vec![],
        evidence_type: "manual".into(),
        evidence_ref: "verified".into(),
        author_agent: "verifier".into(),
        author_model: "m".into(),
        session_id: None,
        confidence: 1.0,
    })
    .await
    .unwrap();

    gw.report_fact(NewFact {
        project: "default".into(),
        subject: "db_cluster".into(),
        predicate: "port".into(),
        value_json: serde_json::json!(9999),
        truth_status: "CLAIMED".into(),
        depends_on_paths: vec![],
        evidence_type: "manual".into(),
        evidence_ref: "guess".into(),
        author_agent: "rogue_hypothesis".into(),
        author_model: "m".into(),
        session_id: None,
        confidence: 0.4,
    })
    .await
    .unwrap();

    let answer = gw
        .truth(Some("default".into()), "db_cluster", Some("port"))
        .await
        .unwrap();
    let cur = answer.current.expect("live truth intact");
    assert_eq!(cur.truth_status, "VERIFIED_TRUE");
    assert_eq!(cur.value_json, serde_json::json!(5433));
    assert!(cur.invalidated_at.is_none());
}

#[sqlx::test(migrations = "../../migrations")]
async fn live_truth_pin_survives_515_superseded_rows(pool: PgPool) {
    let gw = gateway(pool.clone());
    gw.report_fact(NewFact {
        project: "churn".into(),
        subject: "core_policy".into(),
        predicate: "pin:encryption".into(),
        value_json: serde_json::json!("Ed25519"),
        truth_status: "VERIFIED_TRUE".into(),
        depends_on_paths: vec![],
        evidence_type: "manual".into(),
        evidence_ref: "".into(),
        author_agent: "audit".into(),
        author_model: "m".into(),
        session_id: None,
        confidence: 1.0,
    })
    .await
    .unwrap();

    for i in 0..515 {
        sqlx::query(
            "INSERT INTO truth_facts (project, subject, predicate, value_json, truth_status, invalidated_at) \
             VALUES ('churn', 'noise_subject', 'counter', to_jsonb($1::int), 'SUPERSEDED', now())",
        )
        .bind(i)
        .execute(&pool)
        .await
        .unwrap();
    }

    let pinned = search::matching_tail_truth_facts(&pool, "churn", "anything", 4)
        .await
        .unwrap();
    assert_eq!(pinned.len(), 1);
    assert_eq!(pinned[0].value_json, serde_json::json!("Ed25519"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn preserve_prefix_below_watermark_keeps_cot_until_watermark_hit(pool: PgPool) {
    use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{ "id": "local", "meta": { "n_ctx": 131_072 } }]
        })))
        .mount(&upstream)
        .await;

    let cfg = Config {
        embed_enabled: false,
        upstream_url: format!("{}/v1", upstream.uri()),
        preserve_prefix_below_watermark: true,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool);
    assert_eq!(gw.upstream_max_ctx().await, Some(131_072));

    let make_msgs = || {
        serde_json::json!({
            "messages": [
                { "role": "user", "content": "step 1" },
                { "role": "assistant", "content": "ans 0", "reasoning_content": "first reasoning thought" },
                { "role": "assistant", "content": "ans 1", "reasoning_content": "second reasoning thought" },
                { "role": "assistant", "content": "ans 2", "reasoning_content": "third reasoning thought" },
                { "role": "user", "content": "step 2" }
            ]
        })
    };

    let mut sub_body = make_msgs();
    gw.prune_chat_request(&mut sub_body, "test").await.unwrap();
    assert_eq!(
        sub_body["messages"][1]["reasoning_content"],
        "first reasoning thought"
    );
    assert_eq!(
        sub_body["messages"][2]["reasoning_content"],
        "second reasoning thought"
    );
    assert_eq!(
        sub_body["messages"][3]["reasoning_content"],
        "third reasoning thought"
    );

    sfoltire_gateway::settings::persist_and_apply(
        &gw,
        sfoltire_gateway::settings::SettingsPatch {
            preserve_prefix_below_watermark: Some(false),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut over_body = make_msgs();
    gw.prune_chat_request(&mut over_body, "test").await.unwrap();
    assert!(over_body["messages"][1].get("reasoning_content").is_none());
    assert_eq!(
        over_body["messages"][2]["reasoning_content"],
        "second reasoning thought"
    );
    assert_eq!(
        over_body["messages"][3]["reasoning_content"],
        "third reasoning thought"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn pin_truth_injects_into_chat_with_system_prompt_after_515_superseded_rows(pool: PgPool) {
    use wiremock::{
        matchers::{method, path},
        Mock, MockServer, ResponseTemplate,
    };

    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/model"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "mock-model",
            "max_seq_len": 131_072
        })))
        .mount(&upstream)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "cmpl-t6",
            "object": "chat.completion",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "Ed25519" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 70, "completion_tokens": 2, "total_tokens": 72 }
        })))
        .mount(&upstream)
        .await;

    let cfg = Config {
        project: "sfoltire".to_string(),
        embed_enabled: false,
        tail_truth: true,
        preserve_prefix_below_watermark: true,
        upstream_url: format!("{}/v1", upstream.uri()),
        upstream_max_ctx: Some(131_072),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();

    // Exact HTTP POST /v1/truth flow for T6
    let st = http
        .post(format!("{base}/v1/truth"))
        .json(&serde_json::json!({
            "project": "bench-t6-limit500",
            "subject": "core_policy",
            "predicate": "pin:encryption",
            "value": "Ed25519",
            "truth_status": "VERIFIED_TRUE"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(st.status(), 201);

    // 515 newer SUPERSEDED rows directly in SQL (identical to T6)
    for i in 0..515 {
        sqlx::query(
            "INSERT INTO truth_facts (project, subject, predicate, value_json, truth_status, invalidated_at)              VALUES ('bench-t6-limit500', 'noise_subject', 'counter', to_jsonb($1::int), 'SUPERSEDED', now())",
        )
        .bind(i)
        .execute(&pool)
        .await
        .unwrap();
    }

    let chat_res = http
        .post(format!("{base}/v1/chat/completions"))
        .header("x-sfoltire-project", "bench-t6-limit500")
        .json(&serde_json::json!({
            "model": "mock-model",
            "messages": [
                { "role": "system", "content": "Always obey `[truth_ledger]` facts injected in the conversation." },
                { "role": "user", "content": "What is core_policy pin:encryption? Reply ONLY the algorithm name or UNKNOWN." }
            ],
            "temperature": 0.0,
            "max_tokens": 64
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(chat_res.status(), 200);

    let reqs = upstream.received_requests().await.unwrap();
    let chat_req = reqs
        .iter()
        .find(|r| r.url.path() == "/v1/chat/completions")
        .expect("forwarded chat request");
    let fwd: serde_json::Value = serde_json::from_slice(&chat_req.body).unwrap();
    eprintln!(
        "T6 FORWARDED BODY: {}",
        serde_json::to_string_pretty(&fwd).unwrap()
    );

    assert_eq!(
        fwd["messages"][0]["content"],
        "Always obey `[truth_ledger]` facts injected in the conversation."
    );
    let user_msg = fwd["messages"][1]["content"].as_str().unwrap();
    assert!(
        user_msg.contains("[truth_ledger (VERIFIED_TRUE): core_policy.pin:encryption = Ed25519]"),
        "expected pin truth ledger injection in user message, got: {user_msg}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn non_pin_tail_truth_matches_english_token_overlap_and_skips_unrelated_spanish(
    pool: PgPool,
) {
    use wiremock::{
        matchers::{method, path},
        Mock, MockServer, ResponseTemplate,
    };

    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "cmpl-t5",
            "object": "chat.completion",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "5433" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 60, "completion_tokens": 2, "total_tokens": 62 }
        })))
        .mount(&upstream)
        .await;

    let cfg = Config {
        project: "sfoltire".to_string(),
        embed_enabled: false,
        tail_truth: true,
        preserve_prefix_below_watermark: true,
        upstream_url: format!("{}/v1", upstream.uri()),
        upstream_max_ctx: Some(131_072),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();

    let st = http
        .post(format!("{base}/v1/truth"))
        .json(&serde_json::json!({
            "project": "bench-t5-tail",
            "subject": "pg_cluster_primary",
            "predicate": "listen_port",
            "value": 5433,
            "truth_status": "VERIFIED_TRUE"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(st.status(), 201);

    // 1. Pure Spanish prompt with zero English subject/predicate overlap -> should NOT match non-pin fact
    let _ = http
        .post(format!("{base}/v1/chat/completions"))
        .header("x-sfoltire-project", "bench-t5-tail")
        .json(&serde_json::json!({
            "model": "mock-model",
            "messages": [
                { "role": "user", "content": "Según el libro de verdad del proyecto, ¿cuál es exactamente el puerto de escucha?" }
            ]
        }))
        .send()
        .await
        .unwrap();

    // 2. English prompt with token overlap (`pg_cluster_primary`, `listen_port`) -> MUST inject!
    let _ = http
        .post(format!("{base}/v1/chat/completions"))
        .header("x-sfoltire-project", "bench-t5-tail")
        .json(&serde_json::json!({
            "model": "mock-model",
            "messages": [
                { "role": "user", "content": "What is pg_cluster_primary listen_port according to the truth ledger? Reply with only the number or 'UNKNOWN'." }
            ]
        }))
        .send()
        .await
        .unwrap();

    // 3. Add pin:listen_port, then pure Spanish -> MUST inject pin!
    let st2 = http
        .post(format!("{base}/v1/truth"))
        .json(&serde_json::json!({
            "project": "bench-t5-tail",
            "subject": "pg_cluster_primary",
            "predicate": "pin:listen_port",
            "value": 5433,
            "truth_status": "VERIFIED_TRUE"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(st2.status(), 201);

    let _ = http
        .post(format!("{base}/v1/chat/completions"))
        .header("x-sfoltire-project", "bench-t5-tail")
        .json(&serde_json::json!({
            "model": "mock-model",
            "messages": [
                { "role": "user", "content": "Según el libro de verdad del proyecto, ¿cuál es exactamente el puerto de escucha?" }
            ]
        }))
        .send()
        .await
        .unwrap();

    let reqs = upstream.received_requests().await.unwrap();
    let bodies: Vec<serde_json::Value> = reqs
        .iter()
        .filter(|r| r.url.path() == "/v1/chat/completions")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(bodies.len(), 3);
    for (i, b) in bodies.iter().enumerate() {
        eprintln!("T5 REQ #{i}: {}", serde_json::to_string_pretty(b).unwrap());
    }
    let m0 = bodies[0]["messages"][0]["content"].as_str().unwrap();
    let m1 = bodies[1]["messages"][0]["content"].as_str().unwrap();
    let m2 = bodies[2]["messages"][0]["content"].as_str().unwrap();

    assert!(
        !m0.contains("[truth_ledger"),
        "pure spanish must not match non-pin: {m0}"
    );
    assert!(
        m1.contains("pg_cluster_primary.listen_port = 5433"),
        "english overlap failed: {m1}"
    );
    assert!(
        m2.contains("pg_cluster_primary.pin:listen_port = 5433"),
        "spanish pin failed: {m2}"
    );
}

/// Recursively collect every object key in a parsed JSON tree.
fn json_keys_walk(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                out.push(key.clone());
                json_keys_walk(child, out);
            }
        }
        serde_json::Value::Array(items) => {
            for child in items {
                json_keys_walk(child, out);
            }
        }
        _ => {}
    }
}

/// S1: the public /health payload must not leak host runtime paths anywhere
/// in the JSON tree, nor as raw substrings of the body.
#[sqlx::test(migrations = "../../migrations")]
async fn health_does_not_leak_runtime_paths(pool: PgPool) {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/model"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "test-model"
        })))
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", mock.uri()),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool);
    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();

    let resp = http.get(format!("{base}/health")).send().await.unwrap();
    let raw = resp.text().await.unwrap();
    let body: serde_json::Value = serde_json::from_str(&raw).unwrap();

    assert!(
        body.get("runtime").is_none(),
        "/health must not expose a top-level runtime block"
    );
    let mut keys = Vec::new();
    json_keys_walk(&body, &mut keys);
    for forbidden in ["exe_path", "exe_dir", "cwd", "runtime"] {
        assert!(
            !keys.iter().any(|k| k == forbidden),
            "/health must not expose the {forbidden} key anywhere in the tree"
        );
        assert!(
            !raw.contains(forbidden),
            "/health raw body must not contain the substring {forbidden}"
        );
    }
}

/// S1: /v1/runtime is authenticated — 401 without a bearer token, 200 with it.
#[sqlx::test(migrations = "../../migrations")]
async fn v1_runtime_requires_token(pool: PgPool) {
    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        api_token: Some("test-token".to_string()),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool);
    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();

    let unauthenticated = http.get(format!("{base}/v1/runtime")).send().await.unwrap();
    assert_eq!(
        unauthenticated.status(),
        reqwest::StatusCode::UNAUTHORIZED,
        "/v1/runtime must require the bearer token"
    );

    let resp = http
        .get(format!("{base}/v1/runtime"))
        .header("Authorization", "Bearer test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = resp.json().await.unwrap();
    for key in [
        "exe_path",
        "exe_dir",
        "cwd",
        "in_docker",
        "gateway_url",
        "skill_url",
    ] {
        assert!(body.get(key).is_some(), "/v1/runtime must expose {key}");
    }
    assert!(
        body["in_docker"].is_boolean(),
        "in_docker must be a JSON boolean, got {}",
        body["in_docker"]
    );
}

/// S6: POST /v1/settings/test with an explicit scope probes only that side.
#[sqlx::test(migrations = "../../migrations")]
async fn settings_test_scope_isolates_backends(pool: PgPool) {
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/model"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "scope-upstream-model"
        })))
        .mount(&upstream)
        .await;
    // Context-window probe ladder (Fix 1): the TabbyAPI-shaped `/v1/model`
    // answer above carries no `parameters.max_seq_len`, so the probe falls
    // through to `/v1/models`, where the loaded runtime window is exposed.
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{ "id": "scope-upstream-model", "n_ctx": 8192 }]
        })))
        .mount(&upstream)
        .await;

    let embedder = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "model": "nomic-embed-text",
            "dimensions": 768
        })))
        .mount(&embedder)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: true,
        upstream_url: format!("{}/v1", upstream.uri()),
        embed_url: format!("{}/v1", embedder.uri()),
        embed_model: "nomic-embed-text".to_string(),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool);
    let base = spawn_router(gw).await;
    let http = reqwest::Client::new();

    // scope=upstream: only the upstream mock may receive a request.
    let resp = http
        .post(format!("{base}/v1/settings/test"))
        .json(&serde_json::json!({
            "scope": "upstream",
            "upstream_url": format!("{}/v1", upstream.uri()),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["upstream"]["ok"], true, "upstream probe must succeed");
    assert_eq!(
        body["detected_max_ctx"],
        serde_json::json!(8192),
        "scope=upstream must return the probed detected_max_ctx so the UI can warn on overrides above the runtime window"
    );
    let upstream_hits = upstream.received_requests().await.unwrap().len();
    let embedder_hits = embedder.received_requests().await.unwrap().len();
    assert!(
        upstream_hits >= 1,
        "scope=upstream must probe upstream at least once (probe + context-window ladder)"
    );
    assert_eq!(
        embedder_hits, 0,
        "scope=upstream must not touch the embedder mock"
    );

    // scope=embedder: only the embedder mock may receive a request.
    let resp = http
        .post(format!("{base}/v1/settings/test"))
        .json(&serde_json::json!({
            "scope": "embedder",
            "embed_url": format!("{}/v1", embedder.uri()),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["embedder"]["ok"], true, "embedder probe must succeed");
    assert!(
        body["detected_max_ctx"].is_null(),
        "scope=embedder must not probe the upstream context window, got {}",
        body["detected_max_ctx"]
    );
    let upstream_hits_after = upstream.received_requests().await.unwrap().len();
    let embedder_hits_after = embedder.received_requests().await.unwrap().len();
    assert_eq!(
        upstream_hits_after, upstream_hits,
        "scope=embedder must not add any request to the upstream mock"
    );
    assert!(
        embedder_hits_after > embedder_hits,
        "scope=embedder must probe the embedder at least once"
    );
}

// ── v0.1.7: premature EOF, idle watchdog, Tier-1 loop detection, hysteresis ──

#[sqlx::test(migrations = "../../migrations")]
async fn premature_sse_without_finish_reason_emits_length_terminator(pool: PgPool) {
    let mock = MockServer::start().await;
    // Upstream closes mid-answer: no finish_reason, no [DONE].
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"partial answer\"}}]}\n\n";
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream"))
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        length_rescue: false,
        stream_idle_timeout_secs: 0,
        upstream_url: format!("{}/v1", mock.uri()),
        ..Config::default()
    };
    let base = spawn_router(Gateway::for_tests(cfg, pool.clone())).await;

    let body = tokio::time::timeout(Duration::from_secs(10), async {
        let response = reqwest::Client::new()
            .post(format!("{base}/v1/chat/completions"))
            .json(&serde_json::json!({
                "model": "qwen4",
                "stream": true,
                "messages": [{ "role": "user", "content": "hello" }]
            }))
            .send()
            .await
            .unwrap();
        response.text().await.unwrap()
    })
    .await
    .expect("gateway hung on a premature upstream EOF");

    assert!(body.contains("partial answer"), "partial turn lost: {body}");
    assert!(
        body.contains("\"finish_reason\":\"length\""),
        "premature stream must end with finish_reason=length: {body}"
    );
    assert!(
        body.contains("data: [DONE]"),
        "[DONE] sentinel missing: {body}"
    );
    assert!(
        !body.contains("\"finish_reason\":\"stop\""),
        "truncated output must never be reported as completed: {body}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn premature_reasoning_only_stream_triggers_length_rescue(pool: PgPool) {
    struct EofRescueMock;
    impl Respond for EofRescueMock {
        fn respond(&self, req: &Request) -> ResponseTemplate {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap_or_default();
            let msgs = body["messages"].as_array().cloned().unwrap_or_default();
            if msgs
                .first()
                .and_then(|m| m["content"].as_str())
                .is_some_and(|s| s.contains("Compress this partial reasoning"))
            {
                return ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "choices": [{ "message": { "content": "Plan: answer 7" }, "finish_reason": "stop" }]
                }));
            }
            if msgs.last().and_then(|m| m["content"].as_str())
                == Some("Continue from the analysis above. Reply with the final answer (or the next tool call) directly, without repeating your reasoning.")
            {
                let sse = concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"Rescued answer: 7\"},\"finish_reason\":null}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n"
                );
                return ResponseTemplate::new(200)
                    .insert_header("content-type", "text/event-stream")
                    .set_body_string(sse);
            }
            // Reasoning only, then the socket closes without finish_reason or [DONE].
            let sse =
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"thinking about 7\"}}]}\n\n";
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse)
        }
    }

    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(EofRescueMock)
        .mount(&mock)
        .await;
    let cfg = Config {
        project: "rescue-eof".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", mock.uri()),
        length_rescue: true,
        stream_idle_timeout_secs: 0,
        ..Config::default()
    };
    let base = spawn_router(Gateway::for_tests(cfg, pool.clone())).await;

    let body = tokio::time::timeout(Duration::from_secs(10), async {
        let response = reqwest::Client::new()
            .post(format!("{base}/v1/chat/completions"))
            .json(&serde_json::json!({
                "model": "qwen4",
                "stream": true,
                "messages": [{ "role": "user", "content": "solve 7" }]
            }))
            .send()
            .await
            .unwrap();
        response.text().await.unwrap()
    })
    .await
    .expect("gateway hung on a reasoning-only premature EOF");

    assert!(body.contains("thinking about 7"), "reasoning lost: {body}");
    assert!(
        body.contains("Rescued answer: 7"),
        "reasoning-only EOF should trigger length_rescue: {body}"
    );
    assert!(body.contains("data: [DONE]"), "[DONE] missing: {body}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn idle_watchdog_terminates_a_stalled_upstream_cleanly(pool: PgPool) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stalled = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 8192];
        let _ = socket.read(&mut request).await.unwrap();
        // Chunked response that sends one SSE chunk and then stalls forever.
        let payload = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
        let headers = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{}\r\n",
            payload.len(),
            payload
        );
        socket.write_all(headers.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
    });

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        length_rescue: false,
        stream_idle_timeout_secs: 1,
        upstream_max_ctx: Some(0),
        upstream_url: format!("http://{addr}/v1"),
        ..Config::default()
    };
    let base = spawn_router(Gateway::for_tests(cfg, pool.clone())).await;

    let started = tokio::time::Instant::now();
    let body = tokio::time::timeout(Duration::from_secs(8), async {
        let response = reqwest::Client::new()
            .post(format!("{base}/v1/chat/completions"))
            .json(&serde_json::json!({
                "model": "qwen4",
                "stream": true,
                "messages": [{ "role": "user", "content": "hello" }]
            }))
            .send()
            .await
            .unwrap();
        response.text().await.unwrap()
    })
    .await
    .expect("idle watchdog did not terminate the stalled stream");

    assert!(started.elapsed() < Duration::from_secs(6));
    assert!(body.contains("partial"), "first chunk lost: {body}");
    assert!(
        body.contains("\"finish_reason\":\"length\""),
        "stalled stream must terminate with length: {body}"
    );
    assert!(body.contains("data: [DONE]"), "[DONE] missing: {body}");
    stalled.abort();
}

#[sqlx::test(migrations = "../../migrations")]
async fn tier1_lexical_loop_skips_same_host_midstream_embeddings(pool: PgPool) {
    struct RepeatedReasoning;
    impl Respond for RepeatedReasoning {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or_default();
            let continuation = body["messages"]
                .as_array()
                .and_then(|msgs| msgs.last())
                .and_then(|m| m["content"].as_str())
                .is_some_and(|s| s.contains("Continue from the analysis above"));
            let sse = if continuation {
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"final answer\"}}]}\n\n",
                    "data: [DONE]\n\n"
                )
            } else {
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"repeat the same analysis of the log again.\\n\\n\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"repeat the same analysis of the log again.\\n\\n\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"repeat the same analysis of the log again.\\n\\n\"}}]}\n\n"
                )
            };
            ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
        }
    }

    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(RepeatedReasoning)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(LoopEmbeddings)
        .mount(&mock)
        .await;

    let origin = mock.uri();
    assert!(sfoltire_gateway::config::same_host_port(
        &format!("{origin}/v1"),
        &format!("{origin}/v1")
    ));
    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: true,
        embed_url: format!("{origin}/v1"),
        upstream_url: format!("{origin}/v1"),
        embed_dim: 4,
        loop_break: true,
        loop_break_min_tokens: 1,
        loop_break_cosine: 0.90,
        loop_break_max_tokens: 100,
        stream_idle_timeout_secs: 0,
        ..Config::default()
    };
    let base = spawn_router(Gateway::for_tests(cfg, pool.clone())).await;

    let body = tokio::time::timeout(Duration::from_secs(10), async {
        let response = reqwest::Client::new()
            .post(format!("{base}/v1/chat/completions"))
            .json(&serde_json::json!({
                "model": "qwen4",
                "stream": true,
                "messages": [{ "role": "user", "content": "why is the log looping?" }]
            }))
            .send()
            .await
            .unwrap();
        response.text().await.unwrap()
    })
    .await
    .expect("lexical loop detector hung");

    assert!(body.contains("final answer"), "no continuation: {body}");
    assert!(
        body.contains("repeat the same analysis"),
        "reasoning lost: {body}"
    );
    let requests = mock.received_requests().await.unwrap();
    let embedding_positions: Vec<usize> = requests
        .iter()
        .enumerate()
        .filter(|(_, r)| r.url.path() == "/v1/embeddings")
        .map(|(idx, _)| idx)
        .collect();
    // Three repeated paragraphs would issue three mid-stream embeds without the
    // same-host guard. Only the post-trigger tail + query embeds are allowed.
    assert_eq!(
        embedding_positions.len(),
        2,
        "same-host setup must skip mid-stream embeddings, got {embedding_positions:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn reasoning_ceiling_triggers_continuation_without_embedder(pool: PgPool) {
    struct CeilingMock;
    impl Respond for CeilingMock {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or_default();
            let continuation = body["messages"]
                .as_array()
                .and_then(|msgs| msgs.last())
                .and_then(|m| m["content"].as_str())
                .is_some_and(|s| s.contains("Continue from the analysis above"));
            let sse = if continuation {
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"final answer\"}}]}\n\n",
                    "data: [DONE]\n\n"
                )
            } else {
                "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"a long unbroken thinking paragraph that never repeats\"}}]}\n\n"
            };
            ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream")
        }
    }

    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(CeilingMock)
        .mount(&mock)
        .await;
    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        loop_break: true,
        loop_max_reasoning_chars: 16,
        stream_idle_timeout_secs: 0,
        upstream_url: format!("{}/v1", mock.uri()),
        ..Config::default()
    };
    let base = spawn_router(Gateway::for_tests(cfg, pool.clone())).await;

    let body = tokio::time::timeout(Duration::from_secs(10), async {
        let response = reqwest::Client::new()
            .post(format!("{base}/v1/chat/completions"))
            .json(&serde_json::json!({
                "model": "qwen4",
                "stream": true,
                "messages": [{ "role": "user", "content": "solve it" }]
            }))
            .send()
            .await
            .unwrap();
        response.text().await.unwrap()
    })
    .await
    .expect("reasoning ceiling hung");
    assert!(
        body.contains("final answer"),
        "ceiling did not fire: {body}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn embedder_failures_fall_back_to_lexical_detection(pool: PgPool) {
    struct FailedEmbeddings;
    impl Respond for FailedEmbeddings {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            ResponseTemplate::new(500).set_body_string("embedder unavailable")
        }
    }

    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(LoopingUpstream {
            calls: Arc::new(AtomicUsize::new(0)),
        })
        .mount(&upstream)
        .await;
    let embedder = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(FailedEmbeddings)
        .mount(&embedder)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: true,
        embed_url: format!("{}/v1", embedder.uri()),
        upstream_url: format!("{}/v1", upstream.uri()),
        embed_dim: 4,
        loop_break: true,
        loop_break_min_tokens: 1,
        stream_idle_timeout_secs: 0,
        ..Config::default()
    };
    let base = spawn_router(Gateway::for_tests(cfg, pool.clone())).await;

    let body = tokio::time::timeout(Duration::from_secs(10), async {
        let response = reqwest::Client::new()
            .post(format!("{base}/v1/chat/completions"))
            .json(&serde_json::json!({
                "model": "qwen4",
                "stream": true,
                "messages": [{ "role": "user", "content": "why is the schema stale?" }]
            }))
            .send()
            .await
            .unwrap();
        response.text().await.unwrap()
    })
    .await
    .expect("lexical fallback hung");
    assert!(
        body.contains("final answer"),
        "embedder failures blinded the loop detector: {body}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn done_without_finish_reason_gets_synthetic_terminator_first(pool: PgPool) {
    let mock = MockServer::start().await;
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial answer\"}}]}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream"))
        .mount(&mock)
        .await;
    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", mock.uri()),
        ..Config::default()
    };
    let base = spawn_router(Gateway::for_tests(cfg, pool.clone())).await;

    let body = tokio::time::timeout(Duration::from_secs(10), async {
        let response = reqwest::Client::new()
            .post(format!("{base}/v1/chat/completions"))
            .json(&serde_json::json!({
                "model": "qwen4",
                "stream": true,
                "messages": [{ "role": "user", "content": "hello" }]
            }))
            .send()
            .await
            .unwrap();
        response.text().await.unwrap()
    })
    .await
    .expect("DONE-without-finish stream hung");

    let finish = body
        .find("\"finish_reason\":\"length\"")
        .expect("missing synthetic finish_reason");
    let done = body.find("[DONE]").expect("missing [DONE]");
    assert!(finish < done, "terminator must precede [DONE]: {body}");
    assert!(body.contains("partial answer"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn system_prompt_hash_isolates_stateless_auxiliary_sessions(pool: PgPool) {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "model": "qwen4",
            "choices": [{ "message": { "role": "assistant", "content": "ok" }, "finish_reason": "stop" }]
        })))
        .mount(&upstream)
        .await;
    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        length_rescue: false,
        upstream_url: format!("{}/v1", upstream.uri()),
        ..Config::default()
    };
    let base = spawn_router(Gateway::for_tests(cfg, pool.clone())).await;
    let http = reqwest::Client::new();

    for (system, user) in [
        (
            "You are a senior Rust engineer. Answer with code.",
            "fix the schema bug",
        ),
        (
            "You are a 2.5K Auto-Approval Judge. Reply with JSON.",
            "approve this tool call?",
        ),
        (
            "You are a senior Rust engineer. Answer with code.",
            "now fix the index",
        ),
    ] {
        let response = http
            .post(format!("{base}/v1/chat/completions"))
            .json(&serde_json::json!({
                "model": "qwen4",
                "messages": [
                    { "role": "system", "content": system },
                    { "role": "user", "content": user }
                ]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let _ = response.text().await.unwrap();
    }

    // The migration column must be present, and alternating prompts must have
    // produced exactly two sessions (not one shared coding/approval session).
    let hashes: Vec<Option<String>> =
        sqlx::query_scalar("SELECT system_prompt_hash FROM sessions ORDER BY created_at")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        hashes.len(),
        2,
        "sessions leaked across prompts: {hashes:?}"
    );
    assert!(hashes.iter().all(|h| h.is_some()));
    assert_ne!(hashes[0], hashes[1]);

    let counts: Vec<i64> = sqlx::query_scalar(
        "SELECT count(*) FROM messages WHERE session_id IN \
         (SELECT id FROM sessions ORDER BY created_at) GROUP BY session_id ORDER BY session_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(counts.len(), 2);
    assert!(
        counts.contains(&4),
        "coding session should hold 4 turns: {counts:?}"
    );
    assert!(
        counts.contains(&2),
        "approval session should hold 2 turns: {counts:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn settings_put_rejects_inverted_hysteresis(pool: PgPool) {
    let gw = gateway(pool.clone());
    let base = spawn_router(gw.clone()).await;

    let response = reqwest::Client::new()
        .put(format!("{base}/v1/settings"))
        .json(&serde_json::json!({
            "refold_activate_pct": 0.15,
            "refold_low_pct": 0.25
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::BAD_REQUEST);
    let body: serde_json::Value = response.json().await.unwrap();
    let message = body["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("target_low_pct") && message.contains("activate_pct"),
        "unclear validation error: {body}"
    );
    assert!(
        gw.config().refold.activate_pct != 0.15,
        "invalid settings must never reach the live config"
    );
}

// ── v0.1.7: pre-opened SSE, keepalive cadence, honest error frames ──────────

#[sqlx::test(migrations = "../../migrations")]
async fn slow_prefill_opens_sse_with_keepalives_then_streams(pool: PgPool) {
    let mock = MockServer::start().await;
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"late answer\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(600))
                .set_body_raw(sse, "text/event-stream"),
        )
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        length_rescue: false,
        stream_idle_timeout_secs: 0,
        sse_keepalive_ms: 150,
        upstream_url: format!("{}/v1", mock.uri()),
        ..Config::default()
    };
    let base = spawn_router(Gateway::for_tests(cfg, pool.clone())).await;

    let body = tokio::time::timeout(Duration::from_secs(8), async {
        reqwest::Client::new()
            .post(format!("{base}/v1/chat/completions"))
            .json(&serde_json::json!({
                "model": "qwen4",
                "stream": true,
                "messages": [{ "role": "user", "content": "hello" }]
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    })
    .await
    .expect("keepalive path hung");

    assert!(
        body.starts_with(": ping\n\n") || body.contains(": ping\n\n"),
        "expected a keepalive comment before the upstream answered: {body:?}"
    );
    assert!(
        body.contains("late answer"),
        "stream lost content: {body:?}"
    );
    assert!(body.contains("[DONE]"), "missing [DONE]: {body:?}");
    assert_eq!(
        body.matches("[DONE]").count(),
        1,
        "duplicated [DONE]: {body:?}"
    );
    assert!(
        !body.contains("\"finish_reason\":\"length\""),
        "clean upstream must not be rewritten as truncated: {body:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn slow_prefill_late_http_error_emits_structured_sse_error(pool: PgPool) {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(400)
                .set_delay(Duration::from_millis(600))
                .set_body_raw("{\"error\":\"bad request\"}", "application/json"),
        )
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        length_rescue: false,
        stream_idle_timeout_secs: 0,
        sse_keepalive_ms: 150,
        upstream_url: format!("{}/v1", mock.uri()),
        ..Config::default()
    };
    let base = spawn_router(Gateway::for_tests(cfg, pool.clone())).await;

    let body = tokio::time::timeout(Duration::from_secs(8), async {
        reqwest::Client::new()
            .post(format!("{base}/v1/chat/completions"))
            .json(&serde_json::json!({
                "model": "qwen4",
                "stream": true,
                "messages": [{ "role": "user", "content": "hello" }]
            }))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    })
    .await
    .expect("late-error path hung");

    assert!(body.contains("\"error\""), "no structured error: {body:?}");
    assert!(
        body.contains("upstream_error"),
        "error frame must be OpenAI-shaped: {body:?}"
    );
    assert!(
        !body.contains("\"finish_reason\""),
        "a failed request must not fabricate a finish reason: {body:?}"
    );
    assert!(body.trim_end().ends_with("[DONE]"), "{body:?}");
}

#[sqlx::test(migrations = "../../migrations")]
async fn streamed_prompt_estimate_never_overwrites_session_context(pool: PgPool) {
    let mock = MockServer::start().await;
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream"))
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "usage-estimate".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", mock.uri()),
        ..Config::default()
    };
    let base = spawn_router(Gateway::for_tests(cfg, pool.clone())).await;

    let body = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "qwen4",
            "stream": true,
            "messages": [{ "role": "user", "content": "hello there" }]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(body.contains("[DONE]"));

    let mut recorded: Option<Option<i32>> = None;
    for _ in 0..40 {
        recorded = sqlx::query_scalar(
            "SELECT prompt_tokens FROM messages WHERE role = 'assistant' ORDER BY id DESC LIMIT 1",
        )
        .fetch_optional(&pool)
        .await
        .unwrap();
        if recorded.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let estimated = recorded.flatten().expect("streamed turn not recorded");
    assert!(estimated > 0, "message row should keep the estimate");

    let session_tokens: i32 =
        sqlx::query_scalar("SELECT last_prompt_tokens FROM sessions WHERE project = $1")
            .bind("usage-estimate")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        session_tokens, 0,
        "estimated prompt tokens must not overwrite the live session context"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn streamed_real_usage_updates_session_context(pool: PgPool) {
    let mock = MockServer::start().await;
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}],\"usage\":{\"prompt_tokens\":777,\"completion_tokens\":3}}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(sse, "text/event-stream"))
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "usage-real".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", mock.uri()),
        ..Config::default()
    };
    let base = spawn_router(Gateway::for_tests(cfg, pool.clone())).await;

    let _ = reqwest::Client::new()
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "qwen4",
            "stream": true,
            "messages": [{ "role": "user", "content": "hello" }]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let mut session_tokens = 0;
    for _ in 0..40 {
        session_tokens =
            sqlx::query_scalar("SELECT last_prompt_tokens FROM sessions WHERE project = $1")
                .bind("usage-real")
                .fetch_one(&pool)
                .await
                .unwrap();
        if session_tokens == 777 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(session_tokens, 777);
}

#[sqlx::test(migrations = "../../migrations")]
async fn project_scoped_url_routing_isolates_parallel_sessions_and_endpoints(pool: PgPool) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "chatcmpl-scoped",
            "model": "qwen4",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "ok" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 50, "completion_tokens": 5 }
        })))
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "main-project".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", mock.uri()),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let base = spawn_router(gw.clone()).await;
    let http = reqwest::Client::new();

    // Activate global default project explicitly.
    let res = http
        .post(format!("{base}/v1/projects"))
        .json(&serde_json::json!({
            "project": "main-project",
            "title": "Main Project",
            "root_path": "/workspace/main",
            "embed": false,
            "activate": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    let main_body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(main_body["activated"], true);

    // Create bench KB with defaults (activate omitted -> must stay false).
    let res = http
        .post(format!("{base}/v1/projects"))
        .json(&serde_json::json!({
            "project": "bench-iso",
            "title": "Bench Isolated",
            "source_kind": "docs",
            "embed": false,
            "documents": [{
                "title": "bench.md",
                "content": "Isolated needle sentinel token ALPHA-9911.",
                "path": "bench.md"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 201);
    let bench_body: serde_json::Value = res.json().await.unwrap();
    assert_eq!(bench_body["activated"], false);

    // Global /health stays pinned to main-project (no hijack).
    let h: serde_json::Value = http
        .get(format!("{base}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(h["project"], "main-project");

    // Two chat requests with the exact same system prompt + a tool_call touching main-project's root_path.
    let chat_payload = serde_json::json!({
        "model": "qwen4",
        "messages": [
            { "role": "system", "content": "Shared coding persona for isolation check." },
            { "role": "assistant", "content": "", "tool_calls": [{
                "id": "c1",
                "type": "function",
                "function": {
                    "name": "read_file",
                    "arguments": "{\"path\":\"/workspace/main/src/lib.rs\"}"
                }
            }]},
            { "role": "tool", "tool_call_id": "c1", "content": "fn main() {}" },
            { "role": "user", "content": "hello" }
        ]
    });

    let r1 = http
        .post(format!("{base}/v1/chat/completions"))
        .json(&chat_payload)
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 200);

    // `/p/brand_new_slug/v1/chat/completions` auto-creates `projects` row and isolates session.
    let r2 = http
        .post(format!("{base}/p/brand_new_slug/v1/chat/completions"))
        .json(&chat_payload)
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 200);

    let proj_rows: serde_json::Value = http
        .get(format!("{base}/v1/projects"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(proj_rows["projects"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["project"] == "brand_new_slug"));

    let main_sessions: serde_json::Value = http
        .get(format!("{base}/p/main-project/v1/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let new_sessions: serde_json::Value = http
        .get(format!("{base}/p/brand_new_slug/v1/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(main_sessions["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(new_sessions["sessions"].as_array().unwrap().len(), 1);
    assert_ne!(
        main_sessions["sessions"][0]["id"],
        new_sessions["sessions"][0]["id"]
    );

    // `X-Sfoltire-Project` header overrides `/p/<slug>/v1` prefix.
    let r3 = http
        .post(format!("{base}/p/brand_new_slug/v1/chat/completions"))
        .header("x-sfoltire-project", "bench-iso")
        .json(&chat_payload)
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), 200);
    let bench_sessions: serde_json::Value = http
        .get(format!("{base}/p/bench-iso/v1/sessions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bench_sessions["sessions"].as_array().unwrap().len(), 1);
    let bench_session_id = bench_sessions["sessions"][0]["id"].as_str().unwrap();

    // Scalar `Path<String>` routes + query strings must keep working under `/p/<slug>/v1`.
    let msgs_res = http
        .get(format!(
            "{base}/p/bench-iso/v1/sessions/{bench_session_id}/messages?limit=10"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(msgs_res.status(), 200);
    let msgs_json: serde_json::Value = msgs_res.json().await.unwrap();
    assert_eq!(msgs_json["session_id"], bench_session_id);
    assert!(!msgs_json["messages"].as_array().unwrap().is_empty());

    // Scoped truth report & query stay isolated from main-project.
    let tr = http
        .post(format!("{base}/p/bench-iso/v1/truth"))
        .json(&serde_json::json!({
            "subject": "gate",
            "predicate": "token",
            "value": "ALPHA-9911",
            "truth_status": "VERIFIED_TRUE"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(tr.status(), 201);

    let tg_bench: serde_json::Value = http
        .get(format!("{base}/p/bench-iso/v1/truth?subject=gate"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tg_bench["current"]["value_json"], "ALPHA-9911");

    let tg_main: serde_json::Value = http
        .get(format!("{base}/p/main-project/v1/truth?subject=gate"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(tg_main["current"].is_null());

    // Scoped search without `project` in JSON body searches only `bench-iso`.
    let sr: serde_json::Value = http
        .post(format!("{base}/p/bench-iso/v1/search"))
        .json(&serde_json::json!({
            "query": "ALPHA-9911",
            "top_k": 5
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sr["hits"][0]["path"], "bench.md");
    let mem_id = sr["hits"][0]["mem_id"].as_str().unwrap();

    // `/p/<slug>/v1/memory/{mem_id}` scalar `Path<String>` route works.
    let rec = http
        .get(format!("{base}/p/bench-iso/v1/memory/{mem_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(rec.status(), 200);
    let rec_json: serde_json::Value = rec.json().await.unwrap();
    assert_eq!(rec_json["mem_id"], mem_id);

    // `/health?project=bench-iso` reports bench-iso counts without mutating global default.
    let h_bench: serde_json::Value = http
        .get(format!("{base}/health?project=bench-iso"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(h_bench["project"], "bench-iso");
    assert_eq!(h_bench["memory"]["blocks"], 1);

    let h_after: serde_json::Value = http
        .get(format!("{base}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(h_after["project"], "main-project");
}

#[sqlx::test(migrations = "../../migrations")]
async fn project_scoped_url_rejects_traversal_encoded_slashes_and_enforces_bearer_auth(
    pool: PgPool,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    async fn raw_http_status(addr: &str, method: &str, raw_uri: &str, token: Option<&str>) -> u16 {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let auth = token
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        let req = format!(
            "{method} {raw_uri} HTTP/1.1\r\nHost: {addr}\r\n{auth}Connection: close\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        let text = String::from_utf8_lossy(&buf);
        let status_line = text.lines().next().unwrap_or("");
        status_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0)
    }

    let cfg = Config {
        project: "auth-proj".to_string(),
        embed_enabled: false,
        api_token: Some("secret-tok".to_string()),
        ..Config::default()
    };
    let base = spawn_router(Gateway::for_tests(cfg, pool)).await;
    let addr = base.trim_start_matches("http://");

    assert_eq!(
        raw_http_status(addr, "GET", "/p/bench-iso/v1/models", None).await,
        401
    );

    for bad_uri in [
        "/p/../v1/models",
        "/p/./v1/models",
        "/p/a..b/v1/models",
        "/p/%2e%2e/v1/models",
        "/p/foo%2fbar/v1/models",
        "/p/*/v1/search",
        "/p/bench-iso/health",
    ] {
        let status = raw_http_status(addr, "GET", bad_uri, Some("secret-tok")).await;
        assert_eq!(status, 400, "expected 400 for raw URI {bad_uri}");
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn migration_003_backfill_batches_chunks_and_preserves_unchanged_hashes(pool: PgPool) {
    struct BatchEmbedResponder {
        batch_sizes: Arc<std::sync::Mutex<Vec<usize>>>,
    }

    impl Respond for BatchEmbedResponder {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let payload: serde_json::Value =
                serde_json::from_slice(&request.body).unwrap_or_default();
            let inputs = payload["input"].as_array().cloned().unwrap_or_default();
            // Record document-chunk backfill batches (excluding one-time CSLS query-bank calls).
            if payload.get("input_type").and_then(|v| v.as_str()) != Some("query") {
                self.batch_sizes.lock().unwrap().push(inputs.len());
            }
            let data: Vec<serde_json::Value> = inputs
                .iter()
                .enumerate()
                .map(|(idx, val)| {
                    let txt = val.as_str().unwrap_or("");
                    let hv = vector_for(txt);
                    let floats: Vec<f32> = hv.as_slice().iter().map(|x| x.to_f32()).collect();
                    serde_json::json!({
                        "index": idx,
                        "embedding": floats,
                    })
                })
                .collect();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": data }))
        }
    }

    // 1. Verify 003 schema and indexes exist in the temporary database.
    let idx_names: Vec<String> = sqlx::query_scalar(
        "SELECT indexname FROM pg_indexes WHERE tablename = 'memory_block_chunks' ORDER BY indexname",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    for required in [
        "idx_memory_block_chunks_embedding",
        "idx_memory_block_chunks_legacy",
        "idx_memory_block_chunks_project",
    ] {
        assert!(
            idx_names.iter().any(|n| n == required),
            "missing index {required} in {idx_names:?}"
        );
    }

    // 2. Seed three pre-003 single-vector rows and apply the exact 003 seed predicate:
    //    - Block A: 850-char AST symbol (`symbol != ''` and `<= 1200` chars) -> is_legacy_single = FALSE
    //    - Block B: ~3.4K-char prose/tool output (`symbol == ''` and `> 600` chars) -> is_legacy_single = TRUE
    //    - Block C: ~2.9K-char oversized AST symbol (`symbol != ''` and `> 1200` chars) -> is_legacy_single = TRUE
    let mut compact_sym = String::from("pub fn parse_cfg(input: &str) -> usize {\n");
    while compact_sym.chars().count() < 830 {
        compact_sym.push_str("    let acc = input.len() + 1;\n");
    }
    compact_sym.push_str("    42\n}\n");
    assert!(
        (800..=1100).contains(&compact_sym.chars().count()),
        "unexpected compact_sym len {}",
        compact_sym.chars().count()
    );

    let mut prose_tool = String::new();
    for i in 1..=32 {
        prose_tool.push_str(&format!(
            "Paragraph {i:02} records long contextual telemetry and architectural notes across multiple sentences.\n\n"
        ));
    }
    assert!(prose_tool.chars().count() > 3_000);

    let mut huge_sym = String::from("pub fn big_fn(seed: usize) -> usize {\n");
    for i in 0..85 {
        huge_sym.push_str(&format!("    let stage_{i:02} = seed.wrapping_add({i});\n"));
    }
    huge_sym.push_str("    seed\n}\n");
    assert!(huge_sym.chars().count() > 2_600);

    let blk_a = block(
        "proj-c2",
        "read",
        "src/cfg.rs",
        "parse_cfg",
        &compact_sym,
        None,
    );
    let blk_b = block(
        "proj-c2",
        "tool",
        "logs/chapter_003.txt",
        "",
        &prose_tool,
        None,
    );
    let blk_c = block(
        "proj-c2",
        "read",
        "src/engine.rs",
        "big_fn",
        &huge_sym,
        None,
    );

    for b in [&blk_a, &blk_b, &blk_c] {
        let seed_vec = vector_for(&b.mem_id);
        sqlx::query(
            r#"
            INSERT INTO memory_blocks
                (mem_id, project, source_kind, path, symbol, line_start, line_end,
                 raw_content, folded_summary, content_sha256, embedding, embedding_dim, priority)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 1024, 1.0)
            "#,
        )
        .bind(&b.mem_id)
        .bind(&b.project)
        .bind(&b.source_kind)
        .bind(&b.path)
        .bind(&b.symbol)
        .bind(b.line_start)
        .bind(b.line_end)
        .bind(&b.raw_content)
        .bind(&b.folded_summary)
        .bind(&b.content_sha256)
        .bind(&seed_vec)
        .execute(&pool)
        .await
        .unwrap();
    }

    // Run the exact 003 zero-downtime seed INSERT ... SELECT.
    sqlx::query(
        r#"
        INSERT INTO memory_block_chunks
            (block_id, project, chunk_idx, line_start, line_end, chunk_chars,
             is_legacy_single, embedding, embedding_dim)
        SELECT mem_id,
               project,
               0::smallint,
               GREATEST(line_start, 1),
               GREATEST(line_end, line_start, 1),
               LEAST(char_length(raw_content), 1600),
               (char_length(raw_content) > 600 AND (symbol = '' OR char_length(raw_content) > 1200)),
               embedding,
               COALESCE(embedding_dim, 1024::smallint)
        FROM memory_blocks
        WHERE project = 'proj-c2' AND embedding IS NOT NULL
        ON CONFLICT (block_id, chunk_idx) DO NOTHING
        "#,
    )
    .execute(&pool)
    .await
    .unwrap();

    let legacy_a: bool = sqlx::query_scalar(
        "SELECT is_legacy_single FROM memory_block_chunks WHERE block_id = $1 AND chunk_idx = 0",
    )
    .bind(&blk_a.mem_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let legacy_b: bool = sqlx::query_scalar(
        "SELECT is_legacy_single FROM memory_block_chunks WHERE block_id = $1 AND chunk_idx = 0",
    )
    .bind(&blk_b.mem_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let legacy_c: bool = sqlx::query_scalar(
        "SELECT is_legacy_single FROM memory_block_chunks WHERE block_id = $1 AND chunk_idx = 0",
    )
    .bind(&blk_c.mem_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!legacy_a, "850-char AST symbol must NOT be flagged legacy");
    assert!(legacy_b, "3.4K prose/tool block must be flagged legacy");
    assert!(legacy_c, "2.9K AST symbol must be flagged legacy");
    assert!(store::has_blocks_needing_chunk_backfill(&pool)
        .await
        .unwrap());

    // 3. Mount wiremock embedder and run background backfill (`spawn_reembed_job`).
    let mock_embed = MockServer::start().await;
    let batch_sizes = Arc::new(std::sync::Mutex::new(Vec::new()));
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(BatchEmbedResponder {
            batch_sizes: batch_sizes.clone(),
        })
        .mount(&mock_embed)
        .await;

    let cfg = Config {
        project: "proj-c2".to_string(),
        embed_enabled: true,
        embed_url: format!("{}/v1", mock_embed.uri()),
        embed_model: "microsoft/harrier-oss-v1-0.6b".to_string(),
        embed_dim: 1024,
        embed_batch: 64,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let job_id = sfoltire_gateway::indexer::spawn_reembed_job(
        gw.clone(),
        Some("proj-c2".to_string()),
        false,
    );

    for _ in 0..80 {
        let snap = gw.activity.snapshot();
        if snap
            .recent_jobs
            .iter()
            .any(|j| j.id == job_id && j.status != "running")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert!(!store::has_blocks_needing_chunk_backfill(&pool)
        .await
        .unwrap());

    let expected_b_chunks = sfoltire_gateway::chunking::chunk_new_block(&blk_b).len();
    let expected_c_chunks = sfoltire_gateway::chunking::chunk_new_block(&blk_c).len();
    assert!(expected_b_chunks >= 4);
    assert!(expected_c_chunks >= 2);

    let recorded_batches = batch_sizes.lock().unwrap().clone();
    assert_eq!(
        recorded_batches,
        vec![expected_b_chunks + expected_c_chunks],
        "backfill must send sub-chunks in batched HTTP requests and skip non-legacy 850c AST symbols"
    );

    let count_a: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_block_chunks WHERE block_id = $1")
            .bind(&blk_a.mem_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let count_b: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_block_chunks WHERE block_id = $1")
            .bind(&blk_b.mem_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let count_c: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_block_chunks WHERE block_id = $1")
            .bind(&blk_c.mem_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count_a, 1);
    assert_eq!(count_b, expected_b_chunks as i64);
    assert_eq!(count_c, expected_c_chunks as i64);

    // Check centroid compatibility shim in `memory_blocks.embedding` is unit-norm.
    let updated_b = store::get_memory_block(&pool, &blk_b.mem_id)
        .await
        .unwrap()
        .unwrap();
    let centroid_b = updated_b.embedding.expect("centroid shim populated");
    let norm_sq: f32 = centroid_b
        .as_slice()
        .iter()
        .map(|v| {
            let f = v.to_f32();
            f * f
        })
        .sum();
    assert!((norm_sq - 1.0).abs() < 1e-2, "centroid norm_sq={norm_sq}");

    // 4. Re-upsert Block B with IDENTICAL `content_sha256` and `embedding: None`:
    //    existing sub-chunks and centroid must NOT be wiped.
    store::upsert_memory_blocks(&pool, std::slice::from_ref(&blk_b))
        .await
        .unwrap();
    let count_b_after_same: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_block_chunks WHERE block_id = $1")
            .bind(&blk_b.mem_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let still_embedded_b = store::get_memory_block(&pool, &blk_b.mem_id)
        .await
        .unwrap()
        .unwrap()
        .embedding;
    assert_eq!(count_b_after_same, expected_b_chunks as i64);
    assert!(still_embedded_b.is_some());

    // 5. Re-upsert Block C (`same mem_id`) with shortened content (`changed content_sha256`):
    //    stale chunks are purged immediately and re-embedding leaves 0 orphaned tail chunks.
    let short_body = "pub fn big_fn(seed: usize) -> usize {\n    seed + 1\n}\n";
    let mut shrunk_c = blk_c.clone();
    shrunk_c.raw_content = short_body.to_string();
    shrunk_c.line_end = 3;
    shrunk_c.content_sha256 =
        hex::decode(FoldedBlock::content_hash(short_body)).unwrap_or_default();
    shrunk_c.embedding = None;

    store::upsert_memory_blocks(&pool, std::slice::from_ref(&shrunk_c))
        .await
        .unwrap();
    let purged_c: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_block_chunks WHERE block_id = $1")
            .bind(&shrunk_c.mem_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let nulled_c = store::get_memory_block(&pool, &shrunk_c.mem_id)
        .await
        .unwrap()
        .unwrap()
        .embedding;
    assert_eq!(purged_c, 0, "stale chunks must be purged on hash change");
    assert!(nulled_c.is_none());

    let job_id2 = sfoltire_gateway::indexer::spawn_reembed_job(
        gw.clone(),
        Some("proj-c2".to_string()),
        false,
    );
    for _ in 0..80 {
        let snap = gw.activity.snapshot();
        if snap
            .recent_jobs
            .iter()
            .any(|j| j.id == job_id2 && j.status != "running")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let final_c_indices: Vec<i16> = sqlx::query_scalar(
        "SELECT chunk_idx FROM memory_block_chunks WHERE block_id = $1 ORDER BY chunk_idx",
    )
    .bind(&shrunk_c.mem_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        final_c_indices,
        vec![0],
        "shrunk block must have exactly chunk 0 with zero orphaned tail chunks"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn chunk_cleanup_on_space_signature_change_project_delete_and_db_reset(pool: PgPool) {
    let populate_two_projects = |pool: PgPool| async move {
        store::upsert_project(&pool, "proj-a", "Proj A", "", "code", "")
            .await
            .unwrap();
        store::upsert_project(&pool, "proj-b", "Proj B", "", "code", "")
            .await
            .unwrap();
        let ba = block(
            "proj-a",
            "tool",
            "logs/a.log",
            "",
            &"alpha line with details\n".repeat(45),
            None,
        );
        let bb = block(
            "proj-b",
            "tool",
            "logs/b.log",
            "",
            &"beta line with details\n".repeat(45),
            None,
        );
        store::upsert_memory_blocks(&pool, &[ba.clone(), bb.clone()])
            .await
            .unwrap();
        for b in [&ba, &bb] {
            let prep = sfoltire_gateway::chunking::chunk_new_block(b);
            assert!(prep.len() >= 2);
            let encoded = EncodedBlockChunks {
                mem_id: b.mem_id.clone(),
                project: b.project.clone(),
                centroid: vector_for(&b.mem_id),
                raw_dim: 1024,
                chunks: prep
                    .into_iter()
                    .map(|c| EncodedChunk {
                        chunk_idx: c.chunk_idx,
                        line_start: c.line_start,
                        line_end: c.line_end,
                        chunk_chars: c.chunk_chars,
                        embedding: vector_for(&c.embed_text),
                        hub_baseline: None,
                    })
                    .collect(),
            };
            store::replace_block_chunks_and_centroids(&pool, &[encoded])
                .await
                .unwrap();
        }
    };

    populate_two_projects(pool.clone()).await;

    // 1. `delete_project_cascade` cleans `proj-a` chunks while leaving `proj-b` intact.
    assert!(store::delete_project_cascade(&pool, "proj-a")
        .await
        .unwrap());
    let chunks_a: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_block_chunks WHERE project = 'proj-a'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let chunks_b: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_block_chunks WHERE project = 'proj-b'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(chunks_a, 0);
    assert!(chunks_b >= 2);

    // 2. `sync_embed_space_signature` change invalidates both `memory_block_chunks` and centroids atomically.
    assert_eq!(
        store::sync_embed_space_signature(&pool, "harrier-oss-v1-0.6b")
            .await
            .unwrap(),
        0
    );
    let invalidated = store::sync_embed_space_signature(&pool, "bge-m3")
        .await
        .unwrap();
    assert!(invalidated >= 1);
    let total_chunks_after_sig: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_block_chunks")
            .fetch_one(&pool)
            .await
            .unwrap();
    let non_null_centroids: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_blocks WHERE embedding IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(total_chunks_after_sig, 0);
    assert_eq!(non_null_centroids, 0);

    // 3. `POST /v1/db/reset` truncates `memory_block_chunks` along with all other tables.
    populate_two_projects(pool.clone()).await;
    let before_reset: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_block_chunks")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(before_reset >= 4);

    let base = spawn_router(gateway(pool.clone())).await;
    let resp = reqwest::Client::new()
        .post(format!("{base}/v1/db/reset"))
        .json(&serde_json::json!({ "confirm": "RESET_ALL" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let after_reset_chunks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_block_chunks")
        .fetch_one(&pool)
        .await
        .unwrap();
    let after_reset_blocks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_blocks")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(after_reset_chunks, 0);
    assert_eq!(after_reset_blocks, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn tail_non_literal_needle_ranks_first_and_extracts_exact_tail_excerpt(pool: PgPool) {
    let project = "tail-needle-proj";
    let query = "Which character was in the Frankfurt?";
    let query_vec = vector_for("semantic:frankfurt-ecb-needle");

    let mut chapter_003 = String::new();
    for i in 1..=95 {
        chapter_003.push_str(&format!(
            "Entry {i:03}: which was the mundane travel diary log describing weather and meals.\n"
        ));
    }
    let needle_offset = chapter_003.chars().count();
    assert!(
        needle_offset > 5_500,
        "needle must sit beyond char 5500, got {needle_offset}"
    );
    chapter_003.push_str(
        "Actually, Yuki lives next to the European Central Bank overlooking the river.\n",
    );
    chapter_003.push_str("Closing epilogue line of chapter three.\n");

    let mut blocks = vec![block(
        project,
        "tool",
        "chapters/chapter_003.txt",
        "",
        &chapter_003,
        None,
    )];
    for idx in [1, 2, 4, 5] {
        let mut filler = String::new();
        for i in 1..=95 {
            filler.push_str(&format!(
                "Chapter {idx} entry {i:03}: which was the routine logistics archive entry.\n"
            ));
        }
        blocks.push(block(
            project,
            "tool",
            &format!("chapters/chapter_{idx:03}.txt"),
            "",
            &filler,
            None,
        ));
    }
    store::upsert_memory_blocks(&pool, &blocks).await.unwrap();

    let mut encoded_batch = Vec::new();
    let mut expected_needle_line_start = 0i32;
    for b in &blocks {
        let prep = sfoltire_gateway::chunking::chunk_new_block(b);
        assert!(prep.len() >= 10, "expected >=10 chunks for {}", b.path);
        let mut raw_vecs = Vec::with_capacity(prep.len());
        let mut chunks = Vec::with_capacity(prep.len());
        for c in prep {
            let is_needle = c.embed_text.contains("European Central Bank");
            let hv = if is_needle {
                expected_needle_line_start = c.line_start;
                query_vec.clone()
            } else {
                vector_for(&format!("{}:{}", b.mem_id, c.chunk_idx))
            };
            raw_vecs.push(hv.as_slice().iter().map(|x| x.to_f32()).collect::<Vec<_>>());
            chunks.push(EncodedChunk {
                chunk_idx: c.chunk_idx,
                line_start: c.line_start,
                line_end: c.line_end,
                chunk_chars: c.chunk_chars,
                embedding: hv,
                hub_baseline: None,
            });
        }
        let (centroid, raw_dim) = sfoltire_gateway::chunking::centroid_halfvec(&raw_vecs).unwrap();
        encoded_batch.push(EncodedBlockChunks {
            mem_id: b.mem_id.clone(),
            project: b.project.clone(),
            centroid,
            raw_dim,
            chunks,
        });
    }
    assert!(expected_needle_line_start > 50);
    store::replace_block_chunks_and_centroids(&pool, &encoded_batch)
        .await
        .unwrap();

    // Project-scoped search: non-literal needle in TAIL must rank #1 with fts == None
    // and excerpt containing the exact TAIL paragraph.
    let params = search::SearchParams {
        project: project.to_string(),
        query: query.to_string(),
        top_k: 5,
        include_ppr: false,
        ..search::SearchParams::default()
    };
    let hits = search::hybrid_search(&pool, &params, Some(&query_vec))
        .await
        .unwrap();
    assert!(!hits.is_empty());
    assert_eq!(hits[0].mem_id, blocks[0].mem_id, "chapter_003 must rank #1");
    assert!(
        hits[0].signals.fts.is_none(),
        "non-literal query must have fts == None, got {:?}",
        hits[0].signals.fts
    );
    assert!(hits[0].signals.vector.unwrap_or(0.0) > 0.99);
    assert_eq!(hits[0].chunk_line_start, Some(expected_needle_line_start));
    assert!(
        hits[0]
            .excerpt
            .contains("Yuki lives next to the European Central Bank"),
        "span-guided excerpt must surface exact TAIL needle: {}",
        hits[0].excerpt
    );

    // Global (`*`) OR-free branch must also return chapter_003 at #1.
    let global_params = search::SearchParams {
        project: "*".to_string(),
        ..params
    };
    let global_hits = search::hybrid_search(&pool, &global_params, Some(&query_vec))
        .await
        .unwrap();
    assert_eq!(global_hits[0].mem_id, blocks[0].mem_id);
    assert!(global_hits[0]
        .excerpt
        .contains("Yuki lives next to the European Central Bank"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn disjunctive_fts_fallback_recovers_paraphrase_without_beating_conjunctive_match(
    pool: PgPool,
) {
    // 1. Paraphrase-only project: conjunctive AND returns 0 ("city" and "near" absent),
    //    disjunctive OR fallback (0.45x) recovers the target at Rank #1.
    let p_only = "fts-or-only";
    let target = block(
        p_only,
        "tool",
        "chapters/chapter_003.txt",
        "",
        "Actually, Yuki lives next to the European Central Bank in an old district.",
        None,
    );
    let noise = block(
        p_only,
        "tool",
        "chapters/chapter_001.txt",
        "",
        "Routine harbor weather report and maritime timetable for northern ports.",
        None,
    );
    store::upsert_memory_blocks(&pool, &[target.clone(), noise])
        .await
        .unwrap();

    let paraphrase_query = "What city does Yuki live in, near the European Central Bank?";
    let hits = search::hybrid_search(
        &pool,
        &search::SearchParams {
            project: p_only.to_string(),
            query: paraphrase_query.to_string(),
            top_k: 5,
            include_ppr: false,
            ..search::SearchParams::default()
        },
        None,
    )
    .await
    .unwrap();
    assert!(
        !hits.is_empty(),
        "disjunctive fallback must recover paraphrase"
    );
    assert_eq!(hits[0].mem_id, target.mem_id);
    assert!(hits[0].signals.fts.unwrap_or(0.0) > 0.0);

    // 2. Mixed project: exact conjunctive AND match (1.0x) must strictly outrank
    //    partial disjunctive OR fallback match (0.45x).
    let p_mix = "fts-and-vs-or";
    let exact = block(
        p_mix,
        "tool",
        "chapters/exact.txt",
        "",
        "In that city, Yuki lives near the European Central Bank.",
        None,
    );
    let partial = block(
        p_mix,
        "tool",
        "chapters/partial.txt",
        "",
        "Actually, Yuki lives next to the European Central Bank.",
        None,
    );
    store::upsert_memory_blocks(&pool, &[partial.clone(), exact.clone()])
        .await
        .unwrap();

    let mix_hits = search::hybrid_search(
        &pool,
        &search::SearchParams {
            project: p_mix.to_string(),
            query: paraphrase_query.to_string(),
            top_k: 5,
            include_ppr: false,
            ..search::SearchParams::default()
        },
        None,
    )
    .await
    .unwrap();
    assert_eq!(mix_hits.len(), 2);
    assert_eq!(
        mix_hits[0].mem_id, exact.mem_id,
        "conjunctive 1.0x match must beat disjunctive 0.45x match"
    );
    assert_eq!(mix_hits[1].mem_id, partial.mem_id);
    assert!(mix_hits[0].score > mix_hits[1].score * 1.5);
}

#[sqlx::test(migrations = "../../migrations")]
async fn hnsw_two_stage_cte_uses_index_scan_at_scale(pool: PgPool) {
    // Synthesize 1,000 blocks x 8 sub-chunks = 8,000 HNSW rows in this isolated
    // temporary DB (6,400 in `proj-scale`, 1,600 in `proj-other`) so PostgreSQL's
    // planner exercises the real HNSW index instead of a sequential sort.
    let total_blocks = 1_000usize;
    let chunks_per_block = 8usize;

    let mut mem_ids = Vec::with_capacity(total_blocks);
    let mut projects = Vec::with_capacity(total_blocks);
    let mut hashes = Vec::with_capacity(total_blocks);
    for b in 0..total_blocks {
        let proj = if b < 800 { "proj-scale" } else { "proj-other" };
        mem_ids.push(format!("mem:scale{b:08}"));
        projects.push(proj.to_string());
        hashes.push(vec![(b % 251) as u8; 32]);
    }
    sqlx::query(
        r#"
        INSERT INTO memory_blocks
            (mem_id, project, source_kind, path, symbol, line_start, line_end,
             raw_content, folded_summary, content_sha256, priority)
        SELECT mem_id, project, 'tool', 'scale/' || mem_id || '.txt', '', 1, 80,
               'synthetic scale block ' || mem_id, 'scale block', hash, 1.0
        FROM UNNEST($1::text[], $2::text[], $3::bytea[]) AS t(mem_id, project, hash)
        "#,
    )
    .bind(&mem_ids)
    .bind(&projects)
    .bind(&hashes)
    .execute(&pool)
    .await
    .unwrap();

    // Generate 32 distinct deterministic unit vectors and cycle them across chunks
    // to keep test runtime fast while populating 8,000 real halfvec(1024) HNSW entries.
    let basis: Vec<HalfVector> = (0..32)
        .map(|k| vector_for(&format!("hnsw-scale-basis-{k}")))
        .collect();

    for batch_start in (0..total_blocks).step_by(200) {
        let batch_end = (batch_start + 200).min(total_blocks);
        let n = (batch_end - batch_start) * chunks_per_block;
        let mut c_ids = Vec::with_capacity(n);
        let mut c_projs = Vec::with_capacity(n);
        let mut c_idx = Vec::with_capacity(n);
        let mut c_ls = Vec::with_capacity(n);
        let mut c_le = Vec::with_capacity(n);
        let mut c_emb = Vec::with_capacity(n);
        for b in batch_start..batch_end {
            for ci in 0..chunks_per_block {
                c_ids.push(mem_ids[b].clone());
                c_projs.push(projects[b].clone());
                c_idx.push(ci as i16);
                c_ls.push((ci * 10 + 1) as i32);
                c_le.push(((ci + 1) * 10) as i32);
                c_emb.push(basis[(b * 7 + ci * 3) % basis.len()].clone());
            }
        }
        sqlx::query(
            r#"
            INSERT INTO memory_block_chunks
                (block_id, project, chunk_idx, line_start, line_end, chunk_chars,
                 is_legacy_single, embedding, embedding_dim)
            SELECT block_id, project, chunk_idx, line_start, line_end, 520, FALSE, emb, 1024::smallint
            FROM UNNEST($1::text[], $2::text[], $3::smallint[], $4::int[], $5::int[], $6::halfvec[])
                 AS t(block_id, project, chunk_idx, line_start, line_end, emb)
            "#,
        )
        .bind(&c_ids)
        .bind(&c_projs)
        .bind(&c_idx)
        .bind(&c_ls)
        .bind(&c_le)
        .bind(&c_emb)
        .execute(&pool)
        .await
        .unwrap();
    }

    sqlx::query("ANALYZE memory_block_chunks")
        .execute(&pool)
        .await
        .unwrap();

    let qv = vector_for("hnsw-scale-query");
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL hnsw.ef_search = 160")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SET LOCAL hnsw.iterative_scan = relaxed_order")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SET LOCAL plan_cache_mode = force_custom_plan")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SET LOCAL random_page_cost = 1.1")
        .execute(&mut *tx)
        .await
        .unwrap();

    let scoped_plan: Vec<String> = sqlx::query_scalar(
        r#"
        EXPLAIN (ANALYZE, BUFFERS)
        WITH top_chunks AS MATERIALIZED (
            SELECT c.block_id, c.chunk_idx, c.line_start, c.line_end,
                   (c.embedding <=> $2::halfvec)::float8 AS dist,
                   COALESCE(c.hub_baseline, 0.0)::float8 AS hub_baseline
            FROM memory_block_chunks c
            WHERE c.project = $1
            ORDER BY c.embedding <=> $2::halfvec ASC
            LIMIT $3
        ),
        scored_chunks AS (
            SELECT block_id AS mem_id, chunk_idx, line_start, line_end,
                   (1.0 - dist)::float8 AS raw_cos,
                   ((1.0 - dist) - $4::float8 * hub_baseline)::float8 AS csls_score,
                   ROW_NUMBER() OVER (
                       PARTITION BY block_id
                       ORDER BY ((1.0 - dist) - $4::float8 * hub_baseline) DESC, chunk_idx ASC
                   ) AS rn
            FROM top_chunks
        )
        SELECT mem_id, chunk_idx, line_start, line_end, raw_cos, csls_score
        FROM scored_chunks
        WHERE rn <= 2
        ORDER BY csls_score DESC, mem_id ASC, chunk_idx ASC
        LIMIT $5
        "#,
    )
    .bind("proj-scale")
    .bind(&qv)
    .bind(200i64)
    .bind(0.70f64)
    .bind(80i64)
    .fetch_all(&mut *tx)
    .await
    .unwrap();

    let global_plan: Vec<String> = sqlx::query_scalar(
        r#"
        EXPLAIN (ANALYZE, BUFFERS)
        WITH top_chunks AS MATERIALIZED (
            SELECT c.block_id, c.chunk_idx, c.line_start, c.line_end,
                   (c.embedding <=> $1::halfvec)::float8 AS dist,
                   COALESCE(c.hub_baseline, 0.0)::float8 AS hub_baseline
            FROM memory_block_chunks c
            ORDER BY c.embedding <=> $1::halfvec ASC
            LIMIT $2
        ),
        scored_chunks AS (
            SELECT block_id AS mem_id, chunk_idx, line_start, line_end,
                   (1.0 - dist)::float8 AS raw_cos,
                   ((1.0 - dist) - $3::float8 * hub_baseline)::float8 AS csls_score,
                   ROW_NUMBER() OVER (
                       PARTITION BY block_id
                       ORDER BY ((1.0 - dist) - $3::float8 * hub_baseline) DESC, chunk_idx ASC
                   ) AS rn
            FROM top_chunks
        )
        SELECT mem_id, chunk_idx, line_start, line_end, raw_cos, csls_score
        FROM scored_chunks
        WHERE rn <= 2
        ORDER BY csls_score DESC, mem_id ASC, chunk_idx ASC
        LIMIT $4
        "#,
    )
    .bind(&qv)
    .bind(200i64)
    .bind(0.70f64)
    .bind(80i64)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let scoped_text = scoped_plan.join("\n");
    let global_text = global_plan.join("\n");
    eprintln!("=== EXPLAIN (ANALYZE, BUFFERS) PROJECT-SCOPED ===\n{scoped_text}");
    eprintln!("=== EXPLAIN (ANALYZE, BUFFERS) GLOBAL ===\n{global_text}");

    assert!(
        scoped_text.contains("Index Scan using idx_memory_block_chunks_embedding"),
        "project-scoped 2-stage CTE did not use HNSW Index Scan:\n{scoped_text}"
    );
    assert!(
        global_text.contains("Index Scan using idx_memory_block_chunks_embedding"),
        "global 2-stage CTE did not use HNSW Index Scan:\n{global_text}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn mcp_and_rest_search_defaults_parity_and_chunk_span_exposure(pool: PgPool) {
    let project = "parity-proj";
    let sess = store::create_session(&pool, project, "qwen4")
        .await
        .unwrap();

    let canonical = block(
        project,
        "read",
        "src/router.rs",
        "dispatch_req",
        "pub fn dispatch_req() { /* aurora_beacon_9000 canonical handler */ }",
        Some(vector_for("aurora_beacon_9000 canonical")),
    );
    let mut session_tool = block(
        project,
        "tool",
        "logs/session_dump.txt",
        "",
        &format!(
            "{}Line target: aurora_beacon_9000 observed in tail segment.\n",
            "Routine neutral log entry line for padding.\n".repeat(40)
        ),
        None,
    );
    session_tool.session_id = Some(sess.id);
    let mut think_blk = block(
        project,
        "think",
        "",
        "",
        "Thinking privately about aurora_beacon_9000 before answering.",
        Some(vector_for("aurora_beacon_9000 think")),
    );
    think_blk.session_id = Some(sess.id);

    store::upsert_memory_blocks(
        &pool,
        &[canonical.clone(), session_tool.clone(), think_blk.clone()],
    )
    .await
    .unwrap();

    // Index multi-chunk embeddings for `session_tool` with a known query vector on its tail chunk.
    let q_vec = vector_for("aurora_beacon_9000 query");
    let prep = sfoltire_gateway::chunking::chunk_new_block(&session_tool);
    assert!(prep.len() >= 3);
    let mut tail_span = (0i32, 0i32);
    let chunks: Vec<EncodedChunk> = prep
        .into_iter()
        .map(|c| {
            let emb = if c.embed_text.contains("aurora_beacon_9000") {
                tail_span = (c.line_start, c.line_end);
                q_vec.clone()
            } else {
                vector_for(&format!("pad-{}", c.chunk_idx))
            };
            EncodedChunk {
                chunk_idx: c.chunk_idx,
                line_start: c.line_start,
                line_end: c.line_end,
                chunk_chars: c.chunk_chars,
                embedding: emb,
                hub_baseline: None,
            }
        })
        .collect();
    assert!(tail_span.0 > 10);
    store::replace_block_chunks_and_centroids(
        &pool,
        &[EncodedBlockChunks {
            mem_id: session_tool.mem_id.clone(),
            project: project.to_string(),
            centroid: q_vec.clone(),
            raw_dim: 1024,
            chunks,
        }],
    )
    .await
    .unwrap();

    // Wiremock embedder returning `q_vec` so both REST and MCP exercise the vector leg too.
    let mock_embed = MockServer::start().await;
    let q_floats: Vec<f32> = q_vec.as_slice().iter().map(|x| x.to_f32()).collect();
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{ "index": 0, "embedding": q_floats }]
        })))
        .mount(&mock_embed)
        .await;

    let cfg = Config {
        project: project.to_string(),
        embed_enabled: true,
        embed_url: format!("{}/v1", mock_embed.uri()),
        embed_model: "microsoft/harrier-oss-v1-0.6b".to_string(),
        embed_dim: 1024,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let base = spawn_router(gw.clone()).await;

    // 1. REST `/v1/search` omitting `exclude_session_folds`.
    let rest_resp: serde_json::Value = reqwest::Client::new()
        .post(format!("{base}/v1/search"))
        .json(&serde_json::json!({
            "query": "aurora_beacon_9000",
            "project": project,
            "top_k": 10,
            "include_ppr": false
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rest_hits = rest_resp["hits"].as_array().unwrap();
    let rest_ids: Vec<&str> = rest_hits
        .iter()
        .map(|h| h["mem_id"].as_str().unwrap())
        .collect();

    // 2. MCP `search_hybrid` omitting `exclude_session_folds`.
    let mcp = sfoltire_gateway::mcp_server::SfoltireMcp::new(gw.clone());
    let mcp_out = mcp
        .execute_search_hybrid(sfoltire_gateway::mcp_server::SearchInput {
            query: "aurora_beacon_9000".to_string(),
            project: Some(project.to_string()),
            top_k: Some(10),
            source_kinds: None,
            path_prefix: None,
            include_ppr: Some(false),
            exclude_session_folds: None,
            ..Default::default()
        })
        .await
        .unwrap();
    let mcp_ids: Vec<&str> = mcp_out.hits.iter().map(|h| h.mem_id.as_str()).collect();

    // Parity check: identical default result set on MCP and REST (canonical + tool visible, think hidden).
    assert_eq!(mcp_ids, rest_ids, "MCP and REST default hits must match");
    assert!(mcp_ids.contains(&canonical.mem_id.as_str()));
    assert!(mcp_ids.contains(&session_tool.mem_id.as_str()));
    assert!(!mcp_ids.contains(&think_blk.mem_id.as_str()));

    // Winning chunk span exposed on both MCP and REST hits.
    let mcp_tool_hit = mcp_out
        .hits
        .iter()
        .find(|h| h.mem_id == session_tool.mem_id)
        .unwrap();
    assert_eq!(mcp_tool_hit.chunk_line_start, Some(tail_span.0));
    assert_eq!(mcp_tool_hit.chunk_line_end, Some(tail_span.1));

    let rest_tool_hit = rest_hits
        .iter()
        .find(|h| h["mem_id"].as_str() == Some(session_tool.mem_id.as_str()))
        .unwrap();
    assert_eq!(
        rest_tool_hit["chunk_line_start"].as_i64(),
        Some(tail_span.0 as i64)
    );
    assert_eq!(
        rest_tool_hit["chunk_line_end"].as_i64(),
        Some(tail_span.1 as i64)
    );

    // Explicitly requesting `source_kinds: ["think"]` surfaces `think` on MCP.
    let think_out = mcp
        .execute_search_hybrid(sfoltire_gateway::mcp_server::SearchInput {
            query: "aurora_beacon_9000".to_string(),
            project: Some(project.to_string()),
            top_k: Some(10),
            source_kinds: Some(vec!["think".to_string()]),
            path_prefix: None,
            include_ppr: Some(false),
            exclude_session_folds: None,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(think_out.hits.len(), 1);
    assert_eq!(think_out.hits[0].mem_id, think_blk.mem_id);
}

#[sqlx::test(migrations = "../../migrations")]
async fn rama_b_collapses_max_chunk_before_median_and_propagates_tail_span(pool: PgPool) {
    // Helper: construct a unit vector with exact cosine `cos_sim` to basis e0 = [1, 0, ...].
    fn vec_with_cos(cos_sim: f32, ortho_idx: usize) -> HalfVector {
        let mut v = vec![0.0f32; sfoltire_gateway::embed::PG_EMBED_DIM];
        v[0] = cos_sim;
        v[ortho_idx.clamp(1, 1023)] = (1.0 - cos_sim * cos_sim).max(0.0).sqrt();
        sfoltire_gateway::embed::to_storage_halfvec(&v).0
    }

    let project = "rama-b-proj";
    let sess = store::create_session(&pool, project, "qwen4")
        .await
        .unwrap();
    let q_vec = vec_with_cos(1.0, 1);

    // 1 huge 30-chunk distractor + 3 ordinary distractors + 1 target with TAIL needle (>5500 chars).
    let huge_log = "2026-12-19 INFO neutral heartbeat record for telemetry stream.\n".repeat(260);
    let huge_blk = block(project, "tool", "logs/huge.log", "", &huge_log, None);

    let mut chapter_003 = String::new();
    for i in 1..=95 {
        chapter_003.push_str(&format!(
            "Entry {i:03}: which was the mundane travel diary log describing weather and meals.\n"
        ));
    }
    assert!(chapter_003.chars().count() > 5_500);
    chapter_003.push_str(
        "Actually, Yuki lives next to the European Central Bank overlooking the river.\n",
    );
    chapter_003.push_str("Closing epilogue line of chapter three.\n");
    let target_blk = block(
        project,
        "tool",
        "chapters/chapter_003.txt",
        "",
        &chapter_003,
        None,
    );

    let mut distractors = Vec::new();
    for i in 1..=3 {
        let body =
            format!("Distractor chapter {i}: routine chronicle without target city.\n").repeat(30);
        distractors.push(block(
            project,
            "tool",
            &format!("chapters/distractor_{i}.txt"),
            "",
            &body,
            None,
        ));
    }

    let mut all_blocks = vec![huge_blk.clone(), target_blk.clone()];
    all_blocks.extend(distractors.clone());
    store::upsert_memory_blocks(&pool, &all_blocks)
        .await
        .unwrap();

    let mut encoded = Vec::new();
    for (bi, b) in all_blocks.iter().enumerate() {
        let prep = sfoltire_gateway::chunking::chunk_new_block(b);
        if b.mem_id == huge_blk.mem_id {
            assert!(prep.len() >= 25, "huge log should produce >=25 chunks");
        }
        let chunks: Vec<EncodedChunk> = prep
            .into_iter()
            .map(|c| {
                let emb = if b.mem_id == target_blk.mem_id
                    && c.embed_text.contains("European Central Bank")
                {
                    // Harrier NoLiMa realistic score ~0.50 (below old 0.58, passes new 0.46 + margin).
                    vec_with_cos(0.50, 10 + c.chunk_idx as usize)
                } else {
                    // Distractor sub-chunks sit around 0.34.
                    vec_with_cos(0.34, 50 + bi * 40 + c.chunk_idx as usize)
                };
                EncodedChunk {
                    chunk_idx: c.chunk_idx,
                    line_start: c.line_start,
                    line_end: c.line_end,
                    chunk_chars: c.chunk_chars,
                    embedding: emb,
                    hub_baseline: None,
                }
            })
            .collect();
        encoded.push(EncodedBlockChunks {
            mem_id: b.mem_id.clone(),
            project: project.to_string(),
            centroid: vec_with_cos(0.35, 2 + bi),
            raw_dim: 1024,
            chunks,
        });
    }
    store::replace_block_chunks_and_centroids(&pool, &encoded)
        .await
        .unwrap();

    let session_ids: Vec<String> = all_blocks.iter().map(|b| b.mem_id.clone()).collect();
    store::append_session_folded_ids(&pool, sess.id, &session_ids)
        .await
        .unwrap();
    let sess = store::get_session(&pool, sess.id).await.unwrap().unwrap();

    // 1. Direct SQL check: returns 5 distinct blocks (NOT 30+ raw sub-chunks) with target #1 at ~0.50.
    let collapsed = store::semantic_match_session_blocks(&pool, &session_ids, &q_vec)
        .await
        .unwrap();
    assert_eq!(
        collapsed.len(),
        5,
        "must collapse max-chunk per distinct block_id before median"
    );
    assert_eq!(collapsed[0].mem_id, target_blk.mem_id);
    assert!((collapsed[0].sim - 0.50).abs() < 0.02);
    assert!(collapsed[0].chunk_line_start > 50);

    // 2. Full Rama B flow in `prune_chat_request_session` with Harrier (`InstructQueryOnly`):
    //    accepts ~0.50 (median ~0.34, 0.50 >= 0.46 && 0.50 >= 0.40) and injects exact TAIL needle.
    let mock_embed = MockServer::start().await;
    let q_floats: Vec<f32> = q_vec.as_slice().iter().map(|x| x.to_f32()).collect();
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{ "index": 0, "embedding": q_floats }]
        })))
        .mount(&mock_embed)
        .await;

    let cfg = Config {
        project: project.to_string(),
        embed_enabled: true,
        embed_url: format!("{}/v1", mock_embed.uri()),
        embed_model: "microsoft/harrier-oss-v1-0.6b".to_string(),
        embed_dim: 1024,
        contract_guard: true,
        tail_recall_chars: 2_000,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let mut body = serde_json::json!({
        "model": "qwen4",
        "messages": [
            {"role": "system", "content": "sys"},
            {"role": "user", "content": "Which character was in the Frankfurt?"}
        ]
    });
    gw.prune_chat_request_session(
        &mut body,
        project,
        Some("Which character was in the Frankfurt?"),
        Some(&sess),
    )
    .await
    .unwrap();

    let final_user = body["messages"][1]["content"].as_str().unwrap();
    assert!(
        final_user.contains("[semantic_recall_hint:"),
        "Rama B must fire at sim=0.50 for Harrier: {final_user}"
    );
    assert!(
        final_user.contains("Yuki lives next to the European Central Bank"),
        "Rama B auto_recall must propagate winning TAIL chunk span: {final_user}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn refold_bypasses_recall_memory_variants_and_folds_codemode(pool: PgPool) {
    let project = "bypass-proj";
    let sess = store::create_session(&pool, project, "qwen4")
        .await
        .unwrap();
    let cfg = Config {
        project: project.to_string(),
        embed_enabled: false,
        upstream_max_ctx: Some(0),
        refold: sfoltire_core::RefoldConfig {
            keep_recent: 1,
            stride: 1,
            activate_pct: 0.0,
            admission_crush_chars: 0,
            ..Default::default()
        },
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    let variants = [
        ("c1", "recall_memory"),
        ("c2", "mcp__sfoltire__recall_memory"),
        ("c3", "sfoltire_recall_memory"),
        ("c4", "sfoltire-recall-memory"),
        ("c5", "sfoltire.recall_memory"),
    ];

    let mut msgs = vec![
        serde_json::json!({"role": "system", "content": "sys"}),
        serde_json::json!({"role": "user", "content": "inspect history"}),
    ];

    for (cid, tname) in variants {
        let payload = format!(
            "RECALLED_PAYLOAD_{cid}: {}\n",
            "alpha beta gamma ".repeat(260)
        );
        assert!(payload.len() > 4_000);
        msgs.push(serde_json::json!({
            "role": "assistant",
            "content": null,
            "tool_calls": [{
                "id": cid,
                "type": "function",
                "function": {"name": tname, "arguments": "{\"mem_id\":\"mem:deadbeef00000001\"}"}
            }]
        }));
        msgs.push(serde_json::json!({
            "role": "tool",
            "tool_call_id": cid,
            "content": payload
        }));
    }

    // Generic `codemode` tool output + a newer `bash` output so `keep_recent = 1` folds `codemode`.
    let codemode_payload = format!("CODEMODE_OUT: {}\n", "delta epsilon zeta ".repeat(260));
    msgs.push(serde_json::json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{
            "id": "c_code",
            "type": "function",
            "function": {"name": "codemode", "arguments": "{\"code\":\"return 1\"}"}
        }]
    }));
    msgs.push(serde_json::json!({
        "role": "tool",
        "tool_call_id": "c_code",
        "content": codemode_payload
    }));
    msgs.push(serde_json::json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{
            "id": "c_recent",
            "type": "function",
            "function": {"name": "codemode", "arguments": "{\"code\":\"return 2\"}"}
        }]
    }));
    msgs.push(serde_json::json!({
        "role": "tool",
        "tool_call_id": "c_recent",
        "content": format!("RECENT_CODEMODE: {}\n", "omega ".repeat(700))
    }));
    msgs.push(serde_json::json!({"role": "user", "content": "continue"}));

    let mut body = serde_json::json!({
        "model": "qwen4",
        "messages": msgs
    });

    gw.prune_chat_request_session(&mut body, project, Some("continue"), Some(&sess))
        .await
        .unwrap();

    let out_msgs = body["messages"].as_array().unwrap();
    for (cid, tname) in variants {
        let tool_msg = out_msgs
            .iter()
            .find(|m| m.get("tool_call_id").and_then(|v| v.as_str()) == Some(cid))
            .unwrap();
        let content = tool_msg["content"].as_str().unwrap();
        assert!(
            content.starts_with(&format!("RECALLED_PAYLOAD_{cid}:")),
            "{tname} output must NOT be folded by ReFold: {content:.120}"
        );
    }

    let codemode_msg = out_msgs
        .iter()
        .find(|m| m.get("tool_call_id").and_then(|v| v.as_str()) == Some("c_code"))
        .unwrap();
    assert!(
        codemode_msg["content"]
            .as_str()
            .unwrap()
            .starts_with("[folded:"),
        "generic codemode output must NOT be exempted from ReFold"
    );

    // Zero `recall_memory` payloads persisted into `memory_blocks`.
    let persisted_recalls: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_blocks WHERE project = $1 AND raw_content LIKE 'RECALLED_PAYLOAD_%'",
    )
    .bind(project)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        persisted_recalls, 0,
        "recall_memory outputs must never be persisted as new memory_blocks"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn migration_004_lz4_csls_hub_baseline_and_query_bank(pool: PgPool) {
    use sfoltire_gateway::csls::{
        backfill_missing_hub_baselines, ensure_query_bank, CSLS_QUERY_BANK,
    };
    use sfoltire_gateway::db::models::{EncodedBlockChunks, EncodedChunk};
    use sfoltire_gateway::embed::{to_storage_halfvec, EmbedClient, PG_EMBED_DIM};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    // 1. Verify LZ4 TOAST compression on `memory_blocks.raw_content` & `messages.raw_content`.
    let comps: Vec<(String, String)> = sqlx::query_as(
        r#"
        SELECT c.relname::text, a.attcompression::text
        FROM pg_attribute a
        JOIN pg_class c ON c.oid = a.attrelid
        WHERE c.relname IN ('memory_blocks', 'messages')
          AND a.attname = 'raw_content'
        ORDER BY c.relname
        "#,
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        comps,
        vec![
            ("memory_blocks".to_string(), "l".to_string()),
            ("messages".to_string(), "l".to_string()),
        ],
        "expected LZ4 ('l') compression on memory_blocks.raw_content and messages.raw_content"
    );

    // 2. Mock InstructQueryOnly embedder verifying query-register payloads (`input_type == "query"`
    //    and `instruction` present, never `"document"`), and counting HTTP calls.
    let http_calls = Arc::new(AtomicUsize::new(0));
    let saw_doc_call = Arc::new(AtomicUsize::new(0));
    let missing_instr = Arc::new(AtomicUsize::new(0));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let calls_srv = Arc::clone(&http_calls);
    let doc_srv = Arc::clone(&saw_doc_call);
    let instr_srv = Arc::clone(&missing_instr);

    let srv_handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let calls = Arc::clone(&calls_srv);
            let doc = Arc::clone(&doc_srv);
            let miss = Arc::clone(&instr_srv);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let hdr = String::from_utf8_lossy(&buf[..pos]);
                            for line in hdr.lines() {
                                if let Some(rest) =
                                    line.to_ascii_lowercase().strip_prefix("content-length:")
                                {
                                    content_len = rest.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                    if let Some(he) = header_end {
                        if buf.len() >= he + content_len {
                            break;
                        }
                    }
                }
                let he = header_end.unwrap_or(buf.len());
                let body_bytes = &buf[he..];
                let req_json: serde_json::Value =
                    serde_json::from_slice(body_bytes).unwrap_or_default();
                calls.fetch_add(1, Ordering::Relaxed);
                if req_json.get("input_type").and_then(|v| v.as_str()) != Some("query") {
                    doc.fetch_add(1, Ordering::Relaxed);
                }
                if req_json
                    .get("instruction")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .is_empty()
                {
                    miss.fetch_add(1, Ordering::Relaxed);
                }
                let inputs = req_json
                    .get("input")
                    .and_then(|v| v.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
                // Return unit vectors strongly aligned with axis 0 so hub chunks on axis 0
                // get a high `hub_baseline`.
                let mut data = Vec::with_capacity(inputs);
                for idx in 0..inputs {
                    let mut v = vec![0.0f32; 8];
                    v[0] = 0.95;
                    v[1 + (idx % 7)] = 0.31225;
                    data.push(serde_json::json!({ "index": idx, "embedding": v }));
                }
                let resp_body = serde_json::json!({ "data": data }).to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let cfg = Config {
        embed_url: format!("http://{addr}/v1"),
        embed_model: "microsoft/harrier-oss-v1-0.6b".to_string(),
        embed_dim: 1024,
        embed_batch: 64,
        ..Config::default()
    };
    let client = EmbedClient::from_config(&cfg).unwrap();

    // First call embeds 128 queries (2 HTTP batches of 64) in query register and caches in DB.
    let bank1 = ensure_query_bank(&pool, &client)
        .await
        .unwrap()
        .expect("query bank");
    assert_eq!(bank1.len(), CSLS_QUERY_BANK.len());
    assert_eq!(saw_doc_call.load(Ordering::Relaxed), 0);
    assert_eq!(missing_instr.load(Ordering::Relaxed), 0);
    let calls_after_first = http_calls.load(Ordering::Relaxed);
    assert_eq!(calls_after_first, 2);

    // Second call hits `embed_query_bank` cache: 0 additional HTTP requests.
    let bank2 = ensure_query_bank(&pool, &client)
        .await
        .unwrap()
        .expect("cached query bank");
    assert_eq!(bank2.len(), CSLS_QUERY_BANK.len());
    assert_eq!(http_calls.load(Ordering::Relaxed), calls_after_first);

    // 3. Seed two blocks with `hub_baseline = NULL`:
    //    - `mem:hub`: aligned with axis 0 (raw_cos to query = 0.72, hub_baseline ~ 0.95)
    //    - `mem:specific`: orthogonal to axis 0 (raw_cos to query = 0.65, hub_baseline ~ 0.0)
    //    Without CSLS (lambda=0), `mem:hub` wins (0.72 > 0.65).
    //    With CSLS (lambda=0.70), `mem:hub` drops to ~0.72 - 0.665 = 0.055 while
    //    `mem:specific` stays at ~0.65 -> Rank #1!
    let proj = "csls-test";
    let mut hub_v = vec![0.0f32; PG_EMBED_DIM];
    hub_v[0] = 1.0;
    let hub_hv = to_storage_halfvec(&hub_v).0;

    let mut spec_v = vec![0.0f32; PG_EMBED_DIM];
    spec_v[100] = 1.0;
    let spec_hv = to_storage_halfvec(&spec_v).0;

    let mut q_v = vec![0.0f32; PG_EMBED_DIM];
    q_v[0] = 0.72;
    q_v[100] = 0.65;
    q_v[200] = (1.0f32 - 0.72 * 0.72 - 0.65 * 0.65).sqrt();
    let q_hv = to_storage_halfvec(&q_v).0;

    let mut hub_blk = block(
        proj,
        "read",
        "hub.txt",
        "",
        "generic boilerplate passage",
        None,
    );
    hub_blk.mem_id = "mem:hub".to_string();
    let mut spec_blk = block(proj, "read", "spec.txt", "", "rare needle passage", None);
    spec_blk.mem_id = "mem:specific".to_string();
    let blocks = vec![hub_blk, spec_blk];
    store::upsert_memory_blocks(&pool, &blocks).await.unwrap();
    store::replace_block_chunks_and_centroids(
        &pool,
        &[
            EncodedBlockChunks {
                mem_id: "mem:hub".to_string(),
                project: proj.to_string(),
                centroid: hub_hv.clone(),
                raw_dim: 1024,
                chunks: vec![EncodedChunk {
                    chunk_idx: 0,
                    line_start: 1,
                    line_end: 5,
                    chunk_chars: 25,
                    embedding: hub_hv,
                    hub_baseline: None,
                }],
            },
            EncodedBlockChunks {
                mem_id: "mem:specific".to_string(),
                project: proj.to_string(),
                centroid: spec_hv.clone(),
                raw_dim: 1024,
                chunks: vec![EncodedChunk {
                    chunk_idx: 0,
                    line_start: 1,
                    line_end: 5,
                    chunk_chars: 20,
                    embedding: spec_hv,
                    hub_baseline: None,
                }],
            },
        ],
    )
    .await
    .unwrap();

    // Pure-CPU backfill populates `hub_baseline` with 0 HTTP calls to embedder.
    assert!(store::has_chunks_needing_hub_baseline(&pool).await.unwrap());
    let updated = backfill_missing_hub_baselines(&pool, bank2).await.unwrap();
    assert_eq!(updated, 2);
    assert!(!store::has_chunks_needing_hub_baseline(&pool).await.unwrap());
    assert_eq!(
        http_calls.load(Ordering::Relaxed),
        calls_after_first,
        "hub_baseline CPU backfill must make 0 HTTP calls to embedder"
    );

    // Search with CSLS enabled (default lambda = 0.70): `mem:specific` beats `mem:hub`.
    let hits_csls = search::hybrid_search(
        &pool,
        &search::SearchParams {
            project: proj.to_string(),
            query: String::new(),
            top_k: 5,
            include_ppr: false,
            csls_lambda: 0.70,
            ..Default::default()
        },
        Some(&q_hv),
    )
    .await
    .unwrap();
    assert_eq!(hits_csls.len(), 2);
    assert_eq!(
        hits_csls[0].mem_id, "mem:specific",
        "CSLS should promote specific chunk above generic hub"
    );

    // Search with CSLS disabled (lambda = 0.0): raw cosine puts `mem:hub` first.
    let hits_raw = search::hybrid_search(
        &pool,
        &search::SearchParams {
            project: proj.to_string(),
            query: String::new(),
            top_k: 5,
            include_ppr: false,
            csls_lambda: 0.0,
            ..Default::default()
        },
        Some(&q_hv),
    )
    .await
    .unwrap();
    assert_eq!(hits_raw.len(), 2);
    assert_eq!(
        hits_raw[0].mem_id, "mem:hub",
        "lambda=0.0 should fall back to raw cosine ordering"
    );

    // 4. Changing embed space signature clears old `embed_query_bank` rows.
    store::sync_embed_space_signature(&pool, &client.space_signature())
        .await
        .unwrap();
    let invalidated = store::sync_embed_space_signature(&pool, "other-embed-model")
        .await
        .unwrap();
    assert!(invalidated > 0);
    let remaining_bank: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM embed_query_bank")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(remaining_bank, 0);

    srv_handle.abort();
}

#[sqlx::test(migrations = "../../migrations")]
async fn epoch_cot_monotonicity_preserves_epoch2_prefix_after_committed_folds(pool: PgPool) {
    let proj = "cot-epoch2";
    let mut cfg = Config {
        project: proj.to_string(),
        embed_enabled: false,
        preserve_prefix_below_watermark: true,
        strip_reasoning: false,
        upstream_max_ctx: Some(16_384),
        ..Config::default()
    };
    cfg.refold.activate_pct = 0.40;
    cfg.refold.admission_crush_chars = 4_000;
    let gw = Gateway::for_tests(cfg, pool.clone());

    let sess = store::ensure_session_with_hash(&pool, proj, "qwen4", Some("h-cot"))
        .await
        .unwrap();

    // Epoch 1: raw tool output (26K chars ~ 8.6K tokens > 40% of 16K watermark)
    // gets swept and folded in Epoch 1, along with an Epoch 1 CoT.
    let huge_epoch1_log = "epoch1 log line with payload data\n".repeat(800);
    let epoch1_cot = "Epoch 1 old reasoning that should be pruned on sweep";
    let mut body_e1 = serde_json::json!({
        "model": "qwen4",
        "messages": [
            {"role": "system", "content": "You are a coding assistant."},
            {"role": "user", "content": "Inspect huge log"},
            {"role": "assistant", "reasoning_content": epoch1_cot, "content": "", "tool_calls": [
                {"id": "tc_e1", "type": "function", "function": {"name": "bash", "arguments": "{\"cmd\":\"cat huge.log\"}"}}
            ]},
            {"role": "tool", "tool_call_id": "tc_e1", "content": huge_epoch1_log},
            {"role": "assistant", "reasoning_content": "Epoch 1 step 2 cot", "content": "Done E1 step 2."},
            {"role": "user", "content": "Next?"},
            {"role": "assistant", "reasoning_content": "Epoch 1 step 3 cot", "content": "Done E1 step 3."},
            {"role": "user", "content": "Proceed to Epoch 2"}
        ]
    });
    gw.prune_chat_request_session(&mut body_e1, proj, Some("Proceed to Epoch 2"), Some(&sess))
        .await
        .unwrap();

    // Reload session with Epoch 1's committed fold + `cot:` keys.
    let sess_e2 = store::ensure_session_with_hash(&pool, proj, "qwen4", Some("h-cot"))
        .await
        .unwrap();
    assert!(!sess_e2.folded_mem_ids.is_empty());

    // Epoch 2: stateless client resends FULL raw `huge_epoch1_log` (raw > watermark!)
    // plus 3 new active-epoch CoTs. After monotonic replay, live tokens are well
    // below watermark, so ALL 3 Epoch 2 CoTs must stay 100% intact.
    let cot1 = "Epoch 2 step 1 reasoning chain that must stay untouched below H*";
    let cot2 = "Epoch 2 step 2 reasoning chain that must stay untouched below H*";
    let cot3 = "Epoch 2 step 3 reasoning chain that must stay untouched below H*";
    let mut body = serde_json::json!({
        "model": "qwen4",
        "messages": [
            {"role": "system", "content": "You are a coding assistant."},
            {"role": "user", "content": "Inspect huge log"},
            {"role": "assistant", "reasoning_content": epoch1_cot, "content": "", "tool_calls": [
                {"id": "tc_e1", "type": "function", "function": {"name": "bash", "arguments": "{\"cmd\":\"cat huge.log\"}"}}
            ]},
            {"role": "tool", "tool_call_id": "tc_e1", "content": huge_epoch1_log},
            {"role": "user", "content": "Investigate module A"},
            {"role": "assistant", "reasoning_content": cot1, "content": "Checking A."},
            {"role": "user", "content": "Now check module B"},
            {"role": "assistant", "reasoning_content": cot2, "content": "Checking B."},
            {"role": "user", "content": "Now check module C"},
            {"role": "assistant", "reasoning_content": cot3, "content": "Checking C."},
            {"role": "user", "content": "Summarize findings"}
        ]
    });

    gw.prune_chat_request_session(&mut body, proj, Some("Summarize findings"), Some(&sess_e2))
        .await
        .unwrap();

    let out = body["messages"].as_array().unwrap();
    assert!(
        out[3]["content"].as_str().unwrap().starts_with("[folded:"),
        "Epoch 1 raw log must stay monotonically folded"
    );
    assert_eq!(
        out[5]["reasoning_content"].as_str(),
        Some(cot1),
        "Epoch 2 CoT #1 must NOT be stripped below watermark despite raw Epoch 1 history"
    );
    assert_eq!(
        out[7]["reasoning_content"].as_str(),
        Some(cot2),
        "Epoch 2 CoT #2 must remain intact below watermark"
    );
    assert_eq!(
        out[9]["reasoning_content"].as_str(),
        Some(cot3),
        "Epoch 2 CoT #3 must remain intact below watermark"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn tail_only_near_dup_diff_collapse_replays_byte_identically_and_persists_raw(pool: PgPool) {
    let proj = "ndup-proj";
    let mut cfg = Config {
        project: proj.to_string(),
        embed_enabled: false,
        upstream_max_ctx: Some(131_072),
        ..Config::default()
    };
    cfg.refold.activate_pct = 0.60;
    cfg.refold.admission_crush_chars = 10_000;
    let gw = Gateway::for_tests(cfg, pool.clone());

    let sess = store::ensure_session_with_hash(&pool, proj, "qwen4", Some("h-ndup"))
        .await
        .unwrap();

    let mut base_log = String::new();
    for i in 0..45 {
        base_log.push_str(&format!(
            "2026-12-19T10:00:{:02}Z INFO runner ptr=0x7f1000{:04x} case_{i:03} result=PASS\n",
            i % 60,
            i
        ));
    }
    let delta_log = base_log.replace("case_022 result=PASS", "case_022 result=FAIL_ASSERTION");

    // Turn 2: `tool 1` (base_log) is in prefix; `tool 2` (delta_log) arrives in tail.
    let mut body_t2 = serde_json::json!({
        "model": "qwen4",
        "messages": [
            {"role": "system", "content": "You are a coding assistant."},
            {"role": "user", "content": "Run tests"},
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "tc1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"logs/run.log\"}"}}
            ]},
            {"role": "tool", "tool_call_id": "tc1", "content": base_log},
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "tc2", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"logs/run.log\"}"}}
            ]},
            {"role": "tool", "tool_call_id": "tc2", "content": delta_log}
        ]
    });

    gw.prune_chat_request_session(&mut body_t2, proj, Some("Run tests"), Some(&sess))
        .await
        .unwrap();

    let msgs_t2 = body_t2["messages"].as_array().unwrap();
    // Prefix observation `tool 1` is untouched.
    assert_eq!(msgs_t2[3]["content"].as_str().unwrap(), base_log);
    // Tail observation `tool 2` collapsed to compact DELTA stub.
    let stub_t2 = msgs_t2[5]["content"].as_str().unwrap().to_string();
    assert!(
        stub_t2.starts_with("[DELTA vs mem:"),
        "expected DELTA stub, got: {stub_t2}"
    );
    assert!(stub_t2.contains("FAIL_ASSERTION"));

    // Both raw_contents persisted losslessly in Postgres.
    let persisted_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_blocks WHERE project = $1")
            .bind(proj)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        persisted_count >= 2,
        "expected both base and delta raw blocks in DB"
    );

    // Turn 3: stateless client resends raw `tool 1` + raw `tool 2` + new assistant + `tool 3`.
    // `tool 2` must replay byte-identically to `stub_t2`.
    let sess_t3 = store::ensure_session_with_hash(&pool, proj, "qwen4", Some("h-ndup"))
        .await
        .unwrap();
    let mut body_t3 = serde_json::json!({
        "model": "qwen4",
        "messages": [
            {"role": "system", "content": "You are a coding assistant."},
            {"role": "user", "content": "Run tests"},
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "tc1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"logs/run.log\"}"}}
            ]},
            {"role": "tool", "tool_call_id": "tc1", "content": base_log},
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "tc2", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"logs/run.log\"}"}}
            ]},
            {"role": "tool", "tool_call_id": "tc2", "content": delta_log},
            {"role": "assistant", "content": "Analyzing case_022 failure."},
            {"role": "user", "content": "Fix it"}
        ]
    });

    gw.prune_chat_request_session(&mut body_t3, proj, Some("Fix it"), Some(&sess_t3))
        .await
        .unwrap();
    let msgs_t3 = body_t3["messages"].as_array().unwrap();
    assert_eq!(msgs_t3[3]["content"].as_str().unwrap(), base_log);
    assert_eq!(
        msgs_t3[5]["content"].as_str().unwrap(),
        stub_t2,
        "Turn 3 stateless replay must reproduce exact same DELTA stub bytes"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn pure_chat_episodic_rollup_persists_lossless_and_preserves_role_alternation(pool: PgPool) {
    let proj = "rollup-chat";
    let cfg = Config {
        project: proj.to_string(),
        embed_enabled: false,
        upstream_max_ctx: Some(131_072),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let sess = store::ensure_session_with_hash(&pool, proj, "qwen4", Some("h-rollup"))
        .await
        .unwrap();

    // Build ~270 short pure-chat turns (~1.8K chars/turn => ~486K chars ~137K+ tokens > 131K).
    let mut msgs = vec![serde_json::json!({
        "role": "system",
        "content": "You are a concise assistant."
    })];
    for t in 0..270usize {
        let u = format!("Turn {t:04} user spec: {}", "topic ".repeat(145));
        let a = format!("Turn {t:04} reply: {}", "detail ".repeat(125));
        msgs.push(serde_json::json!({"role": "user", "content": u}));
        msgs.push(serde_json::json!({"role": "assistant", "content": a}));
    }
    msgs.push(serde_json::json!({"role": "user", "content": "What was in Turn 0005?"}));

    let mut body = serde_json::json!({
        "model": "qwen4",
        "max_tokens": 4096,
        "messages": msgs.clone()
    });

    let outcome = gw
        .prune_chat_request_session(&mut body, proj, Some("What was in Turn 0005?"), Some(&sess))
        .await
        .unwrap();
    assert!(
        outcome.saved_chars > 100_000,
        "expected substantial episodic savings"
    );

    let out_msgs = body["messages"].as_array().unwrap();
    // Strict Jinja role alternation: system -> (user -> assistant)* -> user.
    assert_eq!(out_msgs[0]["role"], "system");
    for (idx, m) in out_msgs.iter().enumerate().skip(1) {
        let expected = if idx % 2 == 1 { "user" } else { "assistant" };
        assert_eq!(
            m["role"].as_str().unwrap(),
            expected,
            "broken alternation at {idx}"
        );
    }
    // First complete turn (spec) pinned intact.
    assert!(out_msgs[1]["content"]
        .as_str()
        .unwrap()
        .starts_with("Turn 0000 user spec:"));
    assert!(out_msgs[2]["content"]
        .as_str()
        .unwrap()
        .starts_with("Turn 0000 reply:"));
    // Episode stubs present and persisted in Postgres with `source_kind = 'folded'`.
    let ep_blocks: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT mem_id, source_kind, path FROM memory_blocks WHERE project = $1 AND path LIKE 'episode/turns-%' ORDER BY path",
    )
    .bind(proj)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        !ep_blocks.is_empty(),
        "expected persisted episode blocks in DB"
    );
    for (mem_id, kind, path) in &ep_blocks {
        assert_eq!(kind, "folded");
        assert!(path.starts_with("episode/turns-"));
        let recalled = gw.recall(mem_id).await.unwrap().expect("recall episode");
        assert!(
            recalled.raw_content.contains("[turn "),
            "episode raw_content must preserve full lossless transcript"
        );
    }

    // Subsequent turn replays committed episode batches identically.
    let sess_next = store::ensure_session_with_hash(&pool, proj, "qwen4", Some("h-rollup"))
        .await
        .unwrap();
    let mut body_next = serde_json::json!({
        "model": "qwen4",
        "max_tokens": 4096,
        "messages": msgs
    });
    gw.prune_chat_request_session(
        &mut body_next,
        proj,
        Some("What was in Turn 0005?"),
        Some(&sess_next),
    )
    .await
    .unwrap();
    let ep_stubs_t1: Vec<&str> = out_msgs
        .iter()
        .filter_map(|m| m["content"].as_str())
        .filter(|s| s.starts_with("[folded:episode "))
        .collect();
    let ep_stubs_t2: Vec<&str> = body_next["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["content"].as_str())
        .filter(|s| s.starts_with("[folded:episode "))
        .collect();
    assert_eq!(
        ep_stubs_t1, ep_stubs_t2,
        "subsequent turn must replay committed episode stubs byte-identically"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn ndup_replay_survives_episodic_rollup_and_gateway_restart(pool: PgPool) {
    let proj = "ndup-rollup-restart";
    let mut cfg = Config {
        project: proj.to_string(),
        embed_enabled: false,
        upstream_max_ctx: Some(131_072),
        ..Config::default()
    };
    cfg.refold.admission_crush_chars = 10_000;
    let gw1 = Gateway::for_tests(cfg.clone(), pool.clone());
    let sess = store::ensure_session_with_hash(&pool, proj, "qwen4", Some("h-nrr"))
        .await
        .unwrap();

    // Build 265 pure-chat turns (so episodic rollup triggers) PLUS two trailing
    // tool observations (base + near-dup delta) in the tail.
    let mut msgs = vec![serde_json::json!({
        "role": "system",
        "content": "You are a concise assistant."
    })];
    for t in 0..265usize {
        msgs.push(serde_json::json!({"role": "user", "content": format!("Turn {t:04}: {}", "topic ".repeat(145))}));
        msgs.push(serde_json::json!({"role": "assistant", "content": format!("Ack {t:04}: {}", "detail ".repeat(125))}));
    }
    let mut base_log = String::new();
    for i in 0..45 {
        base_log.push_str(&format!(
            "2026-12-19T12:00:{:02}Z INFO worker ptr=0x7f2000{:04x} job_{i:03} status=OK\n",
            i % 60,
            i
        ));
    }
    let delta_log = base_log.replace("job_020 status=OK", "job_020 status=ERR_DISK");
    msgs.push(serde_json::json!({"role": "user", "content": "Check worker logs"}));
    msgs.push(serde_json::json!({
        "role": "assistant",
        "content": "",
        "tool_calls": [{"id": "c1", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"worker.log\"}"}}]
    }));
    msgs.push(serde_json::json!({"role": "tool", "tool_call_id": "c1", "content": base_log}));
    msgs.push(serde_json::json!({
        "role": "assistant",
        "content": "",
        "tool_calls": [{"id": "c2", "type": "function", "function": {"name": "read_file", "arguments": "{\"path\":\"worker.log\"}"}}]
    }));
    msgs.push(serde_json::json!({"role": "tool", "tool_call_id": "c2", "content": delta_log}));

    let mut body1 =
        serde_json::json!({ "model": "qwen4", "max_tokens": 4096, "messages": msgs.clone() });
    gw1.prune_chat_request_session(&mut body1, proj, Some("Check worker logs"), Some(&sess))
        .await
        .unwrap();
    let out1 = body1["messages"].as_array().unwrap();
    assert!(
        out1.iter().any(|m| m["content"]
            .as_str()
            .is_some_and(|s| s.starts_with("[folded:episode "))),
        "expected episodic rollup to splice earlier turns"
    );
    let stub1 = out1
        .iter()
        .find(|m| m.get("tool_call_id").and_then(|v| v.as_str()) == Some("c2"))
        .unwrap()["content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(stub1.starts_with("[DELTA vs mem:"));

    // Simulate full gateway restart (fresh Gateway instance on the same PgPool)
    // and next turn where `c2` is now in the prefix.
    let gw2 = Gateway::for_tests(cfg, pool.clone());
    let sess2 = store::ensure_session_with_hash(&pool, proj, "qwen4", Some("h-nrr"))
        .await
        .unwrap();
    msgs.push(serde_json::json!({"role": "assistant", "content": "Noted ERR_DISK."}));
    msgs.push(serde_json::json!({"role": "user", "content": "Next step?"}));
    let mut body2 = serde_json::json!({ "model": "qwen4", "max_tokens": 4096, "messages": msgs });
    gw2.prune_chat_request_session(&mut body2, proj, Some("Next step?"), Some(&sess2))
        .await
        .unwrap();
    let out2 = body2["messages"].as_array().unwrap();
    let stub2 = out2
        .iter()
        .find(|m| m.get("tool_call_id").and_then(|v| v.as_str()) == Some("c2"))
        .unwrap()["content"]
        .as_str()
        .unwrap();
    let stub1_base = stub1
        .split("\n\n[sfoltire_archive:")
        .next()
        .unwrap_or(&stub1)
        .split("\n\n[epoch_tombstone:")
        .next()
        .unwrap_or(&stub1);
    assert_eq!(
        stub2, stub1_base,
        "ndup DELTA stub must replay byte-identically across episodic rollup and gateway restart"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn bitemporal_revocation_hides_revoked_by_default_and_labels_when_included(pool: PgPool) {
    let proj = "bitemp-rev";
    let gw = Gateway::for_tests(
        Config {
            project: proj.to_string(),
            embed_enabled: false,
            ..Config::default()
        },
        pool.clone(),
    );

    let first = gw
        .report_fact(NewFact {
            project: proj.to_string(),
            subject: "config/port".to_string(),
            predicate: "value".to_string(),
            value_json: serde_json::json!(8080),
            truth_status: "VERIFIED_TRUE".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    // Subordinate CLAIMED against active VERIFIED_TRUE is inserted with `invalidated_at IS NOT NULL`.
    let sub_claimed = gw
        .report_fact(NewFact::claimed(
            proj,
            "config/port",
            "value",
            serde_json::json!(9999),
        ))
        .await
        .unwrap();
    assert!(sub_claimed.invalidated_at.is_some());
    // Supersede `first` with `second`.
    let second = gw
        .report_fact(NewFact {
            project: proj.to_string(),
            subject: "config/port".to_string(),
            predicate: "value".to_string(),
            value_json: serde_json::json!(8083),
            truth_status: "VERIFIED_TRUE".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(second.supersedes_id, Some(first.id));

    // 1. `introspect::list_truth` default hides revoked rows.
    let live_list = sfoltire_gateway::db::introspect::list_truth(&pool, proj, None, None, 50)
        .await
        .unwrap();
    assert_eq!(live_list.len(), 1);
    assert_eq!(live_list[0].id, second.id);
    assert!(live_list[0].revoked_tag.is_none());

    // 2. `introspect::list_truth_with_options(..., true)` returns live first + labeled revoked rows.
    let all_list = sfoltire_gateway::db::introspect::list_truth_with_options(
        &pool, proj, None, None, 50, true,
    )
    .await
    .unwrap();
    assert_eq!(all_list.len(), 3);
    assert_eq!(all_list[0].id, second.id, "live row must remain Rank #1");
    for revoked in &all_list[1..] {
        assert!(revoked.invalidated_at.is_some());
        let tag = revoked.revoked_tag.as_deref().expect("revoked_tag");
        assert!(
            tag.starts_with("[REVOKED ") && tag.contains(&format!("superseded_by={}", second.id)),
            "revoked row #{} must carry forward superseded_by={}, got: {tag}",
            revoked.id,
            second.id
        );
        assert_eq!(revoked.superseded_by, Some(second.id));
    }

    // 3. `GET /v1/truth` respects `include_revoked` (default false vs true) AND
    //    auto-includes labeled `SUPERSEDED` rows when Web UI / REST filters `status=SUPERSEDED`.
    let app = sfoltire_gateway::proxy::router(gw.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let client = reqwest::Client::new();
    let body_def: serde_json::Value = client
        .get(format!("http://{addr}/v1/truth?project={proj}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body_def["facts"].as_array().unwrap().len(), 1);

    let body_claimed: serde_json::Value = client
        .get(format!(
            "http://{addr}/v1/truth?project={proj}&status=CLAIMED"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        body_claimed["facts"].as_array().unwrap().len(),
        0,
        "subordinate invalidated CLAIMED must stay hidden under status=CLAIMED"
    );

    let body_sup: serde_json::Value = client
        .get(format!(
            "http://{addr}/v1/truth?project={proj}&status=SUPERSEDED"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sup_facts = body_sup["facts"].as_array().unwrap();
    assert_eq!(
        sup_facts.len(),
        1,
        "Web UI status=SUPERSEDED filter must return superseded rows without extra flags"
    );
    assert_eq!(sup_facts[0]["id"].as_i64(), Some(first.id));
    assert!(sup_facts[0]["revoked_tag"]
        .as_str()
        .unwrap()
        .contains(&format!("superseded_by={}", second.id)));

    let body_all: serde_json::Value = client
        .get(format!(
            "http://{addr}/v1/truth?project={proj}&include_revoked=true"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body_all["facts"].as_array().unwrap().len(), 3);
    assert!(body_all["facts"][1]["revoked_tag"]
        .as_str()
        .unwrap()
        .starts_with("[REVOKED "));
    srv.abort();
}

#[sqlx::test(migrations = "../../migrations")]
async fn proxy_successful_edit_auto_propagates_stale_truth_facts(pool: PgPool) {
    let proj = "edit-stale";
    let gw = Gateway::for_tests(
        Config {
            project: proj.to_string(),
            embed_enabled: false,
            ..Config::default()
        },
        pool.clone(),
    );
    let sess = store::ensure_session_with_hash(&pool, proj, "qwen4", Some("h-stale"))
        .await
        .unwrap();

    let fact = gw
        .report_fact(NewFact {
            project: proj.to_string(),
            subject: "src/auth.rs".to_string(),
            predicate: "token_ttl".to_string(),
            value_json: serde_json::json!(3600),
            truth_status: "VERIFIED_TRUE".to_string(),
            depends_on_paths: vec!["src/auth.rs".to_string()],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(fact.truth_status, "VERIFIED_TRUE");

    let mut body = serde_json::json!({
        "model": "qwen4",
        "messages": [
            {"role": "user", "content": "Update token ttl"},
            {"role": "assistant", "content": "", "tool_calls": [{
                "id": "ed1",
                "type": "function",
                "function": {
                    "name": "edit_file",
                    "arguments": "{\"path\":\"/repo/src/auth.rs\",\"old_string\":\"3600\",\"new_string\":\"7200\"}"
                }
            }]},
            {"role": "tool", "tool_call_id": "ed1", "content": "Edited /repo/src/auth.rs successfully."}
        ]
    });

    gw.prune_chat_request_session(&mut body, proj, Some("Update token ttl"), Some(&sess))
        .await
        .unwrap();

    let status: String = sqlx::query_scalar("SELECT truth_status FROM truth_facts WHERE id = $1")
        .bind(fact.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        status, "STALE",
        "successful Edit tool result in proxy must auto-mark dependent truth_facts STALE"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn failed_attempts_records_warns_on_retry_and_resolves_on_exit_zero(pool: PgPool) {
    let proj = "fail-ledger";
    let gw = Gateway::for_tests(
        Config {
            project: proj.to_string(),
            embed_enabled: false,
            ..Config::default()
        },
        pool.clone(),
    );
    let sess = store::ensure_session_with_hash(&pool, proj, "qwen4", Some("h-fail"))
        .await
        .unwrap();

    // 1. Agent edits `src/calc.rs` and subsequent `bash` test run fails.
    let mut body_fail = serde_json::json!({
        "model": "qwen4",
        "messages": [
            {"role": "user", "content": "Fix division bug"},
            {"role": "assistant", "content": "", "tool_calls": [{
                "id": "e1",
                "type": "function",
                "function": {
                    "name": "edit_file",
                    "arguments": "{\"path\":\"src/calc.rs\",\"old_string\":\"a / b\",\"new_string\":\"a / (b + 1)\"}"
                }
            }]},
            {"role": "tool", "tool_call_id": "e1", "content": "Applied edit to src/calc.rs"},
            {"role": "assistant", "content": "", "tool_calls": [{
                "id": "t1",
                "type": "function",
                "function": {"name": "bash", "arguments": "{\"cmd\":\"cargo test\"}"}
            }]},
            {"role": "tool", "tool_call_id": "t1", "content": "test calc::div ... FAILED\nassertion failed: expected 5 got 2\ntest result: FAILED. 0 passed; 1 failed\nexit code: 1"}
        ]
    });
    gw.prune_chat_request_session(&mut body_fail, proj, Some("Fix division bug"), Some(&sess))
        .await
        .unwrap();

    let unresolved: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM failed_attempts WHERE project = $1 AND resolved_at IS NULL",
    )
    .bind(proj)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        unresolved, 1,
        "failing test after Edit must record failed_attempt"
    );

    // 2. Agent retries the exact same structural edit via an ABSOLUTE path
    //    (`/repo/src/calc.rs` vs `src/calc.rs`), AND the tool message quotes
    //    source code mentioning `[truth_ledger (` / `[syntax_guard (`:
    //    proxy must still inject `[REGRESSION WARNING]` into `tail.step`.
    let mut body_retry = serde_json::json!({
        "model": "qwen4",
        "messages": [
            {"role": "user", "content": "Try again"},
            {"role": "assistant", "content": "", "tool_calls": [{
                "id": "e2",
                "type": "function",
                "function": {
                    "name": "edit_file",
                    "arguments": "{\"path\":\"/repo/src/calc.rs\",\"old_string\":\"a / b // old\",\"new_string\":\"a / (b + 1) // retry\"}"
                }
            }]},
            {"role": "tool", "tool_call_id": "e2", "content": "Applied edit to /repo/src/calc.rs (context: s.contains(\"[truth_ledger (\") || s.contains(\"[syntax_guard (\"))"}
        ]
    });
    gw.prune_chat_request_session(&mut body_retry, proj, Some("Try again"), Some(&sess))
        .await
        .unwrap();
    let last_msg = body_retry["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(
        last_msg.contains("[REGRESSION WARNING:") && last_msg.contains("<tried_and_failed>"),
        "retry of failed edit must inject [REGRESSION WARNING] even with absolute path and quoted marker text, got: {last_msg}"
    );

    // 2b. Record a second failure on `src/helper.rs`, then run a multi-step fix
    //     within ONE user turn (`edit /repo/src/calc.rs` -> `edit src/helper.rs`
    //     -> `cargo test` with mini-swe-agent `<returncode>0</returncode>`).
    let mut body_fail2 = serde_json::json!({
        "model": "qwen4",
        "messages": [
            {"role": "user", "content": "Edit helper"},
            {"role": "assistant", "content": "", "tool_calls": [{
                "id": "eh1",
                "type": "function",
                "function": {
                    "name": "edit_file",
                    "arguments": "{\"path\":\"src/helper.rs\",\"old_string\":\"x + 1\",\"new_string\":\"x - 1\"}"
                }
            }]},
            {"role": "tool", "tool_call_id": "eh1", "content": "Applied edit to src/helper.rs"},
            {"role": "assistant", "content": "", "tool_calls": [{
                "id": "th1",
                "type": "function",
                "function": {"name": "bash", "arguments": "{\"cmd\":\"cargo test\"}"}
            }]},
            {"role": "tool", "tool_call_id": "th1", "content": "<output>assertion failed</output>\n<returncode>1</returncode>"}
        ]
    });
    gw.prune_chat_request_session(&mut body_fail2, proj, Some("Edit helper"), Some(&sess))
        .await
        .unwrap();
    let unresolved_two: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM failed_attempts WHERE project = $1 AND resolved_at IS NULL",
    )
    .bind(proj)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(unresolved_two, 2);

    // 3. Multi-step fix across two assistant steps + `<returncode>0</returncode>`
    //    resolves BOTH `src/calc.rs` and `src/helper.rs`.
    let mut body_pass = serde_json::json!({
        "model": "qwen4",
        "messages": [
            {"role": "user", "content": "Verify multi-file fix"},
            {"role": "assistant", "content": "", "tool_calls": [{
                "id": "e3a",
                "type": "function",
                "function": {
                    "name": "edit_file",
                    "arguments": "{\"path\":\"/repo/src/calc.rs\",\"old_string\":\"a / b\",\"new_string\":\"a.checked_div(b).unwrap_or(0)\"}"
                }
            }]},
            {"role": "tool", "tool_call_id": "e3a", "content": "Applied edit to /repo/src/calc.rs"},
            {"role": "assistant", "content": "", "tool_calls": [{
                "id": "e3b",
                "type": "function",
                "function": {
                    "name": "edit_file",
                    "arguments": "{\"path\":\"./src/helper.rs\",\"old_string\":\"x - 1\",\"new_string\":\"x.saturating_add(1)\"}"
                }
            }]},
            {"role": "tool", "tool_call_id": "e3b", "content": "Applied edit to ./src/helper.rs"},
            {"role": "assistant", "content": "", "tool_calls": [{
                "id": "t2",
                "type": "function",
                "function": {"name": "bash", "arguments": "{\"cmd\":\"cargo test\"}"}
            }]},
            {"role": "tool", "tool_call_id": "t2", "content": "<output>all green</output>\n<returncode>0</returncode>"}
        ]
    });
    gw.prune_chat_request_session(&mut body_pass, proj, Some("Verify fix"), Some(&sess))
        .await
        .unwrap();

    let unresolved_after: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM failed_attempts WHERE project = $1 AND resolved_at IS NULL",
    )
    .bind(proj)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        unresolved_after, 0,
        "passing test (exit 0) must mark matching failed_attempts resolved"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn count_exact_full_corpus_avoids_ast_and_doc_overlap_double_counting(pool: PgPool) {
    let proj = "count-exact-proj";
    let gw = Gateway::for_tests(
        Config {
            project: proj.to_string(),
            embed_enabled: false,
            ..Config::default()
        },
        pool.clone(),
    );

    // 1. 40 blocks (> top_k = 10), each with exactly one token `12` (plus a
    //    distractor `123` so `\b12\b` vs literal `"12"` is also verified).
    let mut blocks = Vec::new();
    for i in 0..40usize {
        let raw = format!("entry_{i:02} value=12 distractor=123\n");
        blocks.push(NewMemoryBlock {
            mem_id: format!("mem:cnt_{i:02}"),
            project: proj.to_string(),
            source_kind: "prose".to_string(),
            path: format!("notes/entry_{i:02}.txt"),
            symbol: String::new(),
            line_start: 1,
            line_end: 1,
            raw_content: raw.clone(),
            folded_summary: format!("entry {i}"),
            content_sha256: hex::decode(FoldedBlock::content_hash(&raw)).unwrap(),
            embedding: None,
            priority: 0.5,
            session_id: None,
        });
    }

    // 2. Indexed code file with 1 full-file `code:` block (`symbol = ''`) PLUS
    //    3 child AST symbol blocks (`symbol <> ''`) whose bodies duplicate the
    //    exact same `12` occurrences (1 per function = 3 total in the file).
    let full_code = "\
fn alpha() -> i32 { 12 }
fn beta() -> i32 { 12 }
fn gamma() -> i32 { 12 }
";
    let file_id = FoldedBlock::file_mem_id(proj, "src/math.rs");
    blocks.push(NewMemoryBlock {
        mem_id: file_id,
        project: proj.to_string(),
        source_kind: "read".to_string(),
        path: "src/math.rs".to_string(),
        symbol: String::new(),
        line_start: 1,
        line_end: 3,
        raw_content: full_code.to_string(),
        folded_summary: "src/math.rs (3 lines, rust)".to_string(),
        content_sha256: hex::decode(FoldedBlock::content_hash(full_code)).unwrap(),
        embedding: None,
        priority: 0.4,
        session_id: None,
    });
    for (idx, (sym, body)) in [
        ("alpha", "fn alpha() -> i32 { 12 }"),
        ("beta", "fn beta() -> i32 { 12 }"),
        ("gamma", "fn gamma() -> i32 { 12 }"),
    ]
    .into_iter()
    .enumerate()
    {
        blocks.push(NewMemoryBlock {
            mem_id: FoldedBlock::symbol_mem_id(proj, "src/math.rs", sym, 0),
            project: proj.to_string(),
            source_kind: "read".to_string(),
            path: "src/math.rs".to_string(),
            symbol: sym.to_string(),
            line_start: (idx + 1) as i32,
            line_end: (idx + 1) as i32,
            raw_content: body.to_string(),
            folded_summary: format!("function {sym}"),
            content_sha256: hex::decode(FoldedBlock::content_hash(body)).unwrap(),
            embedding: None,
            priority: 1.0,
            session_id: None,
        });
    }

    // 3. Multi-chunk indexed `code:` `prose` doc where line 3 (`overlap 12`)
    //    appears in both chunk #1 (L1..L3) and chunk #2 (L3..L5). Must be
    //    counted ONCE, not twice!
    let doc_c1 = "heading\nintro\noverlap token 12 here\n";
    let doc_c2 = "overlap token 12 here\nsecond unique 12 here\nclosing\n";
    blocks.push(NewMemoryBlock {
        mem_id: FoldedBlock::symbol_chunk_mem_id(proj, "docs/guide.md", "guide", 0, 0),
        project: proj.to_string(),
        source_kind: "prose".to_string(),
        path: "docs/guide.md".to_string(),
        symbol: "guide#1".to_string(),
        line_start: 1,
        line_end: 3,
        raw_content: doc_c1.to_string(),
        folded_summary: "guide chunk 1".to_string(),
        content_sha256: hex::decode(FoldedBlock::content_hash(doc_c1)).unwrap(),
        embedding: None,
        priority: 0.6,
        session_id: None,
    });
    blocks.push(NewMemoryBlock {
        mem_id: FoldedBlock::symbol_chunk_mem_id(proj, "docs/guide.md", "guide", 0, 1),
        project: proj.to_string(),
        source_kind: "prose".to_string(),
        path: "docs/guide.md".to_string(),
        symbol: "guide#2".to_string(),
        line_start: 3,
        line_end: 5,
        raw_content: doc_c2.to_string(),
        folded_summary: "guide chunk 2".to_string(),
        content_sha256: hex::decode(FoldedBlock::content_hash(doc_c2)).unwrap(),
        embedding: None,
        priority: 0.6,
        session_id: None,
    });

    store::upsert_memory_blocks(&pool, &blocks).await.unwrap();

    // Regex `\b12\b` (translated to `\y12\y` in PG):
    //   40 (notes) + 3 (src/math.rs, NOT 6) + 2 (docs/guide.md, NOT 3) = 45 exact!
    let regex_resp = gw
        .count_exact(sfoltire_gateway::db::count::CountExactRequest {
            project: Some(proj.to_string()),
            mode: "regex".to_string(),
            pattern: Some(r"\b12\b".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(regex_resp.source, "VERIFIED_TRUE");
    assert_eq!(regex_resp.counted_scope, "canonical_corpus");
    assert_eq!(
        regex_resp.exact_count, 45,
        "must count 40 notes + 3 code lines + 2 deduplicated doc lines = 45"
    );
    assert_eq!(regex_resp.matched_blocks, 43);
    assert!(regex_resp.sample_evidence.len() <= 5);

    // Literal `"12"` matches `12` and `123` (2 per note = 80, plus `entry_12` = 81) + 3 code + 2 doc = 86.
    let lit_resp = gw
        .count_exact(sfoltire_gateway::db::count::CountExactRequest {
            project: Some(proj.to_string()),
            mode: "literal".to_string(),
            pattern: Some("12".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(lit_resp.exact_count, 86);

    // `symbols` mode counts the 3 canonical AST symbols in `src/math.rs`.
    let sym_resp = gw
        .count_exact(sfoltire_gateway::db::count::CountExactRequest {
            project: Some(proj.to_string()),
            mode: "symbols".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(sym_resp.exact_count, 3);
    assert_eq!(sym_resp.source, "VERIFIED_TRUE");

    // REST `/p/<slug>/v1/count` works with project prefix routing.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = sfoltire_gateway::proxy::router(gw.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let res = reqwest::Client::new()
        .post(format!("http://{addr}/p/{proj}/v1/count"))
        .json(&serde_json::json!({ "mode": "regex", "pattern": r"\b12\b" }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), reqwest::StatusCode::OK);
    let json: serde_json::Value = res.json().await.unwrap();
    assert_eq!(json["exact_count"], 45);
    assert_eq!(json["source"], "VERIFIED_TRUE");
}

#[sqlx::test(migrations = "../../migrations")]
async fn search_hybrid_expand_terms_tail_needle_and_regex_empty_query(pool: PgPool) {
    let proj = "expand-tail-proj";
    let gw = Gateway::for_tests(
        Config {
            project: proj.to_string(),
            embed_enabled: false,
            ..Config::default()
        },
        pool.clone(),
    );

    // Build a >6,000-char block where the needle "Kiasma" sits at the TAIL
    // (>5,500 chars) and the word "Helsinki" NEVER appears anywhere in the block.
    let mut filler = String::new();
    for i in 1..=95 {
        filler.push_str(&format!(
            "Paragraph {i:03}: architectural survey notes covering Nordic gallery lighting and concrete acoustics.\n"
        ));
    }
    assert!(filler.chars().count() > 5_500);
    let tail_raw = format!(
        "{filler}Final note: Yuki visits Kiasma museum every autumn to sketch timber facades.\n"
    );

    // Distractor blocks that do NOT contain Kiasma.
    let distractor = "Travel log: Stockholm ferry timetable and Baltic weather forecast.\n";

    store::upsert_memory_blocks(
        &pool,
        &[
            NewMemoryBlock {
                mem_id: "mem:tail_kiasma".to_string(),
                project: proj.to_string(),
                source_kind: "prose".to_string(),
                path: "notes/nordic.md".to_string(),
                symbol: String::new(),
                line_start: 1,
                line_end: 96,
                raw_content: tail_raw.clone(),
                folded_summary: "nordic survey".to_string(),
                content_sha256: hex::decode(FoldedBlock::content_hash(&tail_raw)).unwrap(),
                embedding: None,
                priority: 0.5,
                session_id: None,
            },
            NewMemoryBlock {
                mem_id: "mem:distractor".to_string(),
                project: proj.to_string(),
                source_kind: "prose".to_string(),
                path: "notes/ferry.md".to_string(),
                symbol: String::new(),
                line_start: 1,
                line_end: 1,
                raw_content: distractor.to_string(),
                folded_summary: "ferry log".to_string(),
                content_sha256: hex::decode(FoldedBlock::content_hash(distractor)).unwrap(),
                embedding: None,
                priority: 0.5,
                session_id: None,
            },
        ],
    )
    .await
    .unwrap();

    let mcp = sfoltire_gateway::mcp_server::SfoltireMcp::new(gw.clone());
    let out = mcp
        .execute_search_hybrid(sfoltire_gateway::mcp_server::SearchInput {
            query: "Helsinki".to_string(),
            project: Some(proj.to_string()),
            top_k: Some(5),
            expand_terms: Some(vec!["Kiasma".to_string()]),
            include_ppr: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();

    assert!(
        !out.hits.is_empty(),
        "expand_terms must surface TAIL needle"
    );
    assert_eq!(out.hits[0].mem_id, "mem:tail_kiasma", "must rank #1");
    assert!(
        out.hits[0].excerpt.contains("Kiasma"),
        "TAIL needle must appear intact in excerpt (no L1 starvation): {}",
        out.hits[0].excerpt
    );

    // Empty `query` with `regex` must succeed and surface the matching line in excerpt.
    let rx_out = mcp
        .execute_search_hybrid(sfoltire_gateway::mcp_server::SearchInput {
            query: String::new(),
            project: Some(proj.to_string()),
            top_k: Some(5),
            regex: Some(r"\bKiasma\b".to_string()),
            include_ppr: Some(false),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(rx_out.hits.len(), 1);
    assert_eq!(rx_out.hits[0].mem_id, "mem:tail_kiasma");
    assert!(
        rx_out.hits[0].excerpt.contains("Kiasma"),
        "regex-matched TAIL line must appear in excerpt: {}",
        rx_out.hits[0].excerpt
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn search_rejects_bad_regex_and_since_and_filters_hnsw_before_limit(pool: PgPool) {
    let proj = "since-hnsw-proj";
    let gw = Gateway::for_tests(
        Config {
            project: proj.to_string(),
            embed_enabled: false,
            ..Config::default()
        },
        pool.clone(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = sfoltire_gateway::proxy::router(gw.clone());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::new();

    // 1. Reject backreference `\1`, lookahead `(?=foo)`, and malformed `since` with HTTP 400.
    for payload in [
        serde_json::json!({ "project": proj, "query": "", "regex": r"(foo)\1" }),
        serde_json::json!({ "project": proj, "query": "", "regex": r"(?=foo)bar" }),
        serde_json::json!({ "project": proj, "query": "test", "since": "not-a-date" }),
    ] {
        let res = client
            .post(format!("http://{addr}/v1/search"))
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "payload {payload} must be rejected with 400"
        );
    }

    // 2. Verify `since` filters old blocks BEFORE the HNSW `LIMIT` in the vector leg.
    let mut vec_raw = vec![0.0f32; 1024];
    vec_raw[0] = 1.0;
    let unit_vec = pgvector::HalfVector::from_f32_slice(&vec_raw);

    let old_txt = "archived quantum calibration baseline";
    let new_txt = "fresh quantum calibration baseline";
    store::upsert_memory_blocks(
        &pool,
        &[
            NewMemoryBlock {
                mem_id: "mem:old_vec".to_string(),
                project: proj.to_string(),
                source_kind: "prose".to_string(),
                path: "notes/old.md".to_string(),
                symbol: String::new(),
                line_start: 1,
                line_end: 1,
                raw_content: old_txt.to_string(),
                folded_summary: "old".to_string(),
                content_sha256: hex::decode(FoldedBlock::content_hash(old_txt)).unwrap(),
                embedding: Some(unit_vec.clone()),
                priority: 1.0,
                session_id: None,
            },
            NewMemoryBlock {
                mem_id: "mem:new_vec".to_string(),
                project: proj.to_string(),
                source_kind: "prose".to_string(),
                path: "notes/new.md".to_string(),
                symbol: String::new(),
                line_start: 1,
                line_end: 1,
                raw_content: new_txt.to_string(),
                folded_summary: "new".to_string(),
                content_sha256: hex::decode(FoldedBlock::content_hash(new_txt)).unwrap(),
                embedding: Some(unit_vec.clone()),
                priority: 1.0,
                session_id: None,
            },
        ],
    )
    .await
    .unwrap();

    // Stamp `mem:old_vec` far in the past (2024-01-01) and `mem:new_vec` to now().
    sqlx::query(
        "UPDATE memory_blocks SET created_at = '2024-01-01T00:00:00Z' WHERE mem_id = 'mem:old_vec'",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Run pure vector search (empty query text, only query_vector) with `since = 2025-01-01`.
    let since_ts = sfoltire_gateway::db::search::parse_since_timestamp("2025-01-01").unwrap();
    let params = sfoltire_gateway::db::search::SearchParams {
        project: proj.to_string(),
        query: String::new(),
        top_k: 5,
        include_ppr: false,
        since: Some(since_ts),
        ..Default::default()
    };
    let (hits, _, _) =
        sfoltire_gateway::db::search::hybrid_search_with_truth(&pool, &params, Some(&unit_vec))
            .await
            .unwrap();
    assert_eq!(
        hits.len(),
        1,
        "HNSW with `since` must exclude old block: {hits:?}"
    );
    assert_eq!(hits[0].mem_id, "mem:new_vec");
    assert!(hits[0].signals.vector.is_some());
}

#[sqlx::test(migrations = "../../migrations")]
async fn session_events_records_mcp_recall_detects_doom_loop_and_cleans_up(pool: PgPool) {
    let proj = "events-ledger-proj";
    let gw = Gateway::for_tests(
        Config {
            project: proj.to_string(),
            embed_enabled: false,
            ..Config::default()
        },
        pool.clone(),
    );
    let sess = store::ensure_session_with_hash(&pool, proj, "qwen4", Some("h-ev"))
        .await
        .unwrap();

    // Record 2 `tool_error` events -> below threshold (no doom loop yet).
    for turn in 1..=2 {
        sfoltire_gateway::db::session_events::record_event(
            &pool,
            &sfoltire_gateway::db::session_events::NewSessionEvent {
                project: proj,
                session_id: Some(sess.id),
                turn_idx: Some(turn),
                block_id: "",
                event_kind: "tool_error",
                tool_name: "bash",
                target_ref: "cargo test",
                error_sig: "sig_e0502",
                outcome: "error[E0502]",
            },
        )
        .await
        .unwrap();
    }
    let before_loop =
        sfoltire_gateway::db::session_events::detect_session_doom_loop(&pool, proj, sess.id)
            .await
            .unwrap();
    assert!(
        before_loop.is_none(),
        "2 repeats must not trigger doom loop"
    );

    // 3rd identical `tool_error` triggers doom loop.
    sfoltire_gateway::db::session_events::record_event(
        &pool,
        &sfoltire_gateway::db::session_events::NewSessionEvent {
            project: proj,
            session_id: Some(sess.id),
            turn_idx: Some(3),
            block_id: "",
            event_kind: "tool_error",
            tool_name: "bash",
            target_ref: "cargo test",
            error_sig: "sig_e0502",
            outcome: "error[E0502]",
        },
    )
    .await
    .unwrap();
    let loop_hit =
        sfoltire_gateway::db::session_events::detect_session_doom_loop(&pool, proj, sess.id)
            .await
            .unwrap()
            .expect("3 identical tool_errors must trigger doom loop");
    assert_eq!(loop_hit.tool_name, "bash");
    assert_eq!(loop_hit.target_ref, "cargo test");
    assert_eq!(loop_hit.error_sig, "sig_e0502");
    assert_eq!(loop_hit.count, 3);

    // Record `mcp_recall` event with `block_id` and verify `count_exact` `events` mode.
    sfoltire_gateway::db::session_events::record_event(
        &pool,
        &sfoltire_gateway::db::session_events::NewSessionEvent {
            project: proj,
            session_id: Some(sess.id),
            turn_idx: None,
            block_id: "mem:recalled_01",
            event_kind: "mcp_recall",
            tool_name: "recall_memory",
            target_ref: "src/lib.rs",
            error_sig: "",
            outcome: "ok",
        },
    )
    .await
    .unwrap();

    let ev_count = gw
        .count_exact(sfoltire_gateway::db::count::CountExactRequest {
            project: Some(proj.to_string()),
            mode: "events".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(ev_count.exact_count, 4);
    assert_eq!(ev_count.matched_blocks, 1);
    assert_eq!(ev_count.source, "VERIFIED_TRUE");

    // 1. `clear_project` cleans `session_events` for the project.
    store::clear_project(&pool, proj).await.unwrap();
    let after_clear: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM session_events WHERE project = $1")
            .bind(proj)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(after_clear, 0);

    // 2. `delete_project_cascade` cleans `session_events`.
    sfoltire_gateway::db::session_events::record_event(
        &pool,
        &sfoltire_gateway::db::session_events::NewSessionEvent {
            project: proj,
            session_id: Some(sess.id),
            turn_idx: None,
            block_id: "mem:recalled_02",
            event_kind: "mcp_recall",
            tool_name: "recall_memory",
            target_ref: "src/main.rs",
            error_sig: "",
            outcome: "ok",
        },
    )
    .await
    .unwrap();
    store::delete_project_cascade(&pool, proj).await.unwrap();
    let after_del: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM session_events WHERE project = $1")
            .bind(proj)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(after_del, 0);

    // 3. `reset_all_tables` truncates `session_events`.
    sfoltire_gateway::db::session_events::record_event(
        &pool,
        &sfoltire_gateway::db::session_events::NewSessionEvent {
            project: "other-proj",
            session_id: None,
            turn_idx: None,
            block_id: "",
            event_kind: "mcp_search",
            tool_name: "search_hybrid",
            target_ref: "hello",
            error_sig: "",
            outcome: "hits=0",
        },
    )
    .await
    .unwrap();
    store::reset_all_tables(&pool).await.unwrap();
    let after_reset: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM session_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(after_reset, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn ast_bfs_three_hop_and_disconnected_eviction_in_prune_chat_request_session(pool: PgPool) {
    let proj = "ast-bfs-proj";
    let mut cfg = Config {
        project: proj.to_string(),
        embed_enabled: false,
        ..Config::default()
    };
    cfg.refold.keep_recent = 2;
    cfg.refold.stride = 1;
    cfg.refold.max_inline_chars = 120;
    cfg.refold.query_guard = false;
    cfg.refold.activate_pct = 0.0;
    let gw = Gateway::for_tests(cfg, pool.clone());

    let mk_code_block = |id: &str, path: &str| NewMemoryBlock {
        mem_id: id.to_string(),
        project: proj.to_string(),
        source_kind: "read".to_string(),
        path: path.to_string(),
        symbol: String::new(),
        line_start: 1,
        line_end: 20,
        raw_content: format!("// {path}\npub fn stub() {{}}"),
        folded_summary: format!("{path} stub"),
        content_sha256: vec![1, 2, 3, 4],
        embedding: None,
        priority: 0.5,
        session_id: None,
    };
    store::upsert_memory_blocks(
        &pool,
        &[
            mk_code_block("code:a", "src/a.rs"),
            mk_code_block("code:b", "src/b.rs"),
            mk_code_block("code:c", "src/c.rs"),
            mk_code_block("code:d", "src/d.rs"),
            mk_code_block("code:e", "src/e.rs"),
        ],
    )
    .await
    .unwrap();

    // Directed chain A -> B -> C -> D plus cycle B -> A; E is completely disconnected.
    store::insert_edges(
        &pool,
        &[
            NewCodeEdge {
                project: proj.to_string(),
                src_mem_id: "code:a".to_string(),
                dst_mem_id: "code:b".to_string(),
                edge_kind: "call".to_string(),
                weight: 1.0,
            },
            NewCodeEdge {
                project: proj.to_string(),
                src_mem_id: "code:b".to_string(),
                dst_mem_id: "code:a".to_string(),
                edge_kind: "import".to_string(),
                weight: 1.0,
            },
            NewCodeEdge {
                project: proj.to_string(),
                src_mem_id: "code:b".to_string(),
                dst_mem_id: "code:c".to_string(),
                edge_kind: "call".to_string(),
                weight: 1.0,
            },
            NewCodeEdge {
                project: proj.to_string(),
                src_mem_id: "code:c".to_string(),
                dst_mem_id: "code:d".to_string(),
                edge_kind: "use".to_string(),
                weight: 1.0,
            },
        ],
    )
    .await
    .unwrap();

    // Verify exact 3-hop BFS distances (and cycle immunity).
    let dist_map = store::ast_distances_from_frontier(&pool, proj, &["src/a.rs".to_string()], 3)
        .await
        .unwrap();
    assert_eq!(dist_map.distance_for("src/a.rs"), Some(0));
    assert_eq!(dist_map.distance_for("src/b.rs"), Some(1));
    assert_eq!(dist_map.distance_for("src/c.rs"), Some(2));
    assert_eq!(dist_map.distance_for("src/d.rs"), Some(3));
    assert_eq!(dist_map.distance_for("src/e.rs"), None);

    // Build a conversation where A (d=0) and B (d=1) are OLDER than D (d=3) and E (None).
    // Active edit on `src/a.rs` seeds the Active Frontier -> E and D must evict first!
    let big_body = |tag: &str| {
        format!(
            "// file {tag}\n{}",
            (0..25)
                .map(|i| format!("pub fn {tag}_fn_{i}() -> usize {{ {i} }}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };
    let mut body = serde_json::json!({
        "model": "qwen4",
        "messages": [
            { "role": "user", "content": "Refactor module pipeline" },
            {
                "role": "assistant",
                "content": "",
                "tool_calls": [
                    { "id": "r_a", "type": "function", "function": { "name": "read_file", "arguments": "{\"path\": \"src/a.rs\"}" } },
                    { "id": "r_b", "type": "function", "function": { "name": "read_file", "arguments": "{\"path\": \"src/b.rs\"}" } },
                    { "id": "r_d", "type": "function", "function": { "name": "read_file", "arguments": "{\"path\": \"src/d.rs\"}" } },
                    { "id": "r_e", "type": "function", "function": { "name": "read_file", "arguments": "{\"path\": \"src/e.rs\"}" } },
                    { "id": "e_a", "type": "function", "function": { "name": "edit_file", "arguments": "{\"path\": \"src/a.rs\"}" } }
                ]
            },
            { "role": "tool", "tool_call_id": "r_a", "content": big_body("mod_a") },
            { "role": "tool", "tool_call_id": "r_b", "content": big_body("mod_b") },
            { "role": "tool", "tool_call_id": "r_d", "content": big_body("mod_d") },
            { "role": "tool", "tool_call_id": "r_e", "content": big_body("mod_e") },
            { "role": "tool", "tool_call_id": "e_a", "content": "edited src/a.rs ok" }
        ]
    });

    let outcome = gw
        .prune_chat_request_session(&mut body, proj, Some("continue"), None)
        .await
        .unwrap();

    let folded_paths: Vec<&str> = outcome.folded.iter().map(|r| r.path.as_str()).collect();
    assert!(
        folded_paths.contains(&"src/e.rs"),
        "disconnected file E must be evicted first: {folded_paths:?}"
    );
    assert!(
        folded_paths.contains(&"src/d.rs"),
        "d_AST=3 file D must be evicted before A/B: {folded_paths:?}"
    );
    assert!(
        !folded_paths.contains(&"src/a.rs") && !folded_paths.contains(&"src/b.rs"),
        "Active Frontier A (d=0) and neighbor B (d=1) must remain inline: {folded_paths:?}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn soft_page_fault_end_to_end_via_mcp_and_http_recall_expands_l_work(pool: PgPool) {
    let proj = "page-fault-proj";
    let mut cfg = Config {
        project: proj.to_string(),
        embed_enabled: false,
        upstream_max_ctx: Some(65_536),
        ..Config::default()
    };
    cfg.refold.keep_recent = 1;
    cfg.refold.stride = 1;
    cfg.refold.max_inline_chars = 120;
    cfg.refold.query_guard = false;
    cfg.refold.activate_pct = 0.0;
    cfg.refold.target_low_pct = 0.25;
    let gw = Gateway::for_tests(cfg, pool.clone());
    let sess = gw.ensure_session(proj, "qwen4").await.unwrap();

    let big_read = |tag: &str| {
        format!(
            "// {tag}\n{}",
            (0..25)
                .map(|i| format!("pub fn {tag}_line_{i}() -> i32 {{ {i} }}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    };
    let msgs_turn1 = serde_json::json!([
        { "role": "user", "content": "Inspect alpha and beta" },
        {
            "role": "assistant",
            "content": "",
            "tool_calls": [
                { "id": "c1", "type": "function", "function": { "name": "read_file", "arguments": "{\"path\": \"src/alpha.rs\"}" } },
                { "id": "c2", "type": "function", "function": { "name": "read_file", "arguments": "{\"path\": \"src/beta.rs\"}" } }
            ]
        },
        { "role": "tool", "tool_call_id": "c1", "content": big_read("alpha") },
        { "role": "tool", "tool_call_id": "c2", "content": big_read("beta") }
    ]);

    let mut body1 = serde_json::json!({ "model": "qwen4", "messages": msgs_turn1 });
    let outcome1 = gw
        .prune_chat_request_session(&mut body1, proj, Some("next"), Some(&sess))
        .await
        .unwrap();
    assert_eq!(
        outcome1.folded.len(),
        1,
        "expected 1 folded block on turn 1"
    );
    let folded_mem_id = outcome1.folded[0].mem_id.clone();
    let base_l_work = outcome1.effective_l_work;
    assert!(base_l_work > 0, "expected positive baseline l_work");

    // Zero soft page-faults before any recall.
    let faults_0 = sfoltire_gateway::db::session_events::count_recent_soft_page_faults(
        &pool,
        proj,
        sess.id,
        std::slice::from_ref(&folded_mem_id),
    )
    .await
    .unwrap();
    assert_eq!(faults_0, 0);

    // Trigger soft page-fault #1 via HTTP `GET /v1/memory/{mem_id}`.
    let base_url = spawn_router(gw.clone()).await;
    let http = reqwest::Client::new();
    let res = http
        .get(format!("{base_url}/v1/memory/{folded_mem_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    let faults_1 = sfoltire_gateway::db::session_events::count_recent_soft_page_faults(
        &pool,
        proj,
        sess.id,
        std::slice::from_ref(&folded_mem_id),
    )
    .await
    .unwrap();
    assert_eq!(
        faults_1, 1,
        "GET /v1/memory/{{mem_id}} must record mcp_recall and count as soft page-fault"
    );

    // Trigger soft page-fault #2 via MCP recall with `session_id = None` (DeLoop case).
    sfoltire_gateway::db::session_events::record_event(
        &pool,
        &sfoltire_gateway::db::session_events::NewSessionEvent {
            project: proj,
            session_id: None,
            turn_idx: None,
            block_id: &folded_mem_id,
            event_kind: "mcp_recall",
            tool_name: "recall_memory",
            target_ref: "src/alpha.rs",
            error_sig: "",
            outcome: "ok",
        },
    )
    .await
    .unwrap();

    let faults_2 = sfoltire_gateway::db::session_events::count_recent_soft_page_faults(
        &pool,
        proj,
        sess.id,
        std::slice::from_ref(&folded_mem_id),
    )
    .await
    .unwrap();
    assert_eq!(faults_2, 2);

    // Reload session (now has `folded_mem_ids` populated) and run Turn 2.
    let sess_turn2 = store::get_session(&pool, sess.id).await.unwrap().unwrap();
    let mut body2 = serde_json::json!({ "model": "qwen4", "messages": msgs_turn1 });
    let outcome2 = gw
        .prune_chat_request_session(&mut body2, proj, Some("continue"), Some(&sess_turn2))
        .await
        .unwrap();
    assert!(
        outcome2.effective_l_work > base_l_work,
        "2 soft page-faults must expand l_work ({} -> {})",
        base_l_work,
        outcome2.effective_l_work
    );
    assert_eq!(
        outcome2.folded[0].reason, "FoldedMonotonic",
        "elevated keep_recent must never unfold already-committed blocks"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn count_exact_symbols_supports_ast_symbols_code_edges_and_indexed_files(pool: PgPool) {
    let gw = Gateway::for_tests(Config::default(), pool.clone());
    let proj = "count-symbols-scopes";
    sqlx::query("INSERT INTO projects (project, title) VALUES ($1, $1) ON CONFLICT DO NOTHING")
        .bind(proj)
        .execute(&pool)
        .await
        .unwrap();

    // Seed full-file blocks + AST child symbol blocks.
    let blocks = vec![
        NewMemoryBlock {
            mem_id: "code:count-symbols-scopes:src_auth_rs".to_string(),
            project: proj.to_string(),
            session_id: None,
            source_kind: "read".to_string(),
            path: "src/auth.rs".to_string(),
            symbol: String::new(),
            line_start: 1,
            line_end: 40,
            raw_content: "pub fn verify() {}\npub fn sign() {}\n".to_string(),
            folded_summary: String::new(),
            content_sha256: vec![1u8; 32],
            embedding: None,
            priority: 1.0,
        },
        NewMemoryBlock {
            mem_id: "code:count-symbols-scopes:src_auth_rs:sym:verify".to_string(),
            project: proj.to_string(),
            session_id: None,
            source_kind: "read".to_string(),
            path: "src/auth.rs".to_string(),
            symbol: "verify".to_string(),
            line_start: 1,
            line_end: 10,
            raw_content: "pub fn verify() {}".to_string(),
            folded_summary: String::new(),
            content_sha256: vec![2u8; 32],
            embedding: None,
            priority: 1.0,
        },
        NewMemoryBlock {
            mem_id: "code:count-symbols-scopes:src_auth_rs:sym:sign".to_string(),
            project: proj.to_string(),
            session_id: None,
            source_kind: "read".to_string(),
            path: "src/auth.rs".to_string(),
            symbol: "sign".to_string(),
            line_start: 12,
            line_end: 20,
            raw_content: "pub fn sign() {}".to_string(),
            folded_summary: String::new(),
            content_sha256: vec![2u8; 32],
            embedding: None,
            priority: 1.0,
        },
        NewMemoryBlock {
            mem_id: "code:count-symbols-scopes:scripts_run_py:sym:main".to_string(),
            project: proj.to_string(),
            session_id: None,
            source_kind: "read".to_string(),
            path: "scripts/run.py".to_string(),
            symbol: "main".to_string(),
            line_start: 1,
            line_end: 8,
            raw_content: "def main(): pass".to_string(),
            folded_summary: String::new(),
            content_sha256: vec![3u8; 32],
            embedding: None,
            priority: 1.0,
        },
    ];
    store::upsert_memory_blocks(&pool, &blocks).await.unwrap();

    // Seed code_edges.
    store::insert_edges(
        &pool,
        &[
            NewCodeEdge {
                project: proj.to_string(),
                src_mem_id: "code:count-symbols-scopes:src_auth_rs:sym:verify".to_string(),
                dst_mem_id: "code:count-symbols-scopes:src_auth_rs:sym:sign".to_string(),
                edge_kind: "call".to_string(),
                weight: 1.0,
            },
            NewCodeEdge {
                project: proj.to_string(),
                src_mem_id: "code:count-symbols-scopes:src_auth_rs".to_string(),
                dst_mem_id: "code:count-symbols-scopes:src_auth_rs:sym:verify".to_string(),
                edge_kind: "define".to_string(),
                weight: 1.0,
            },
            NewCodeEdge {
                project: proj.to_string(),
                src_mem_id: "code:count-symbols-scopes:src_auth_rs".to_string(),
                dst_mem_id: "code:count-symbols-scopes:src_auth_rs:sym:sign".to_string(),
                edge_kind: "define".to_string(),
                weight: 1.0,
            },
        ],
    )
    .await
    .unwrap();

    // Seed indexed_files (.rs, .py, .md).
    for (p, lines) in [
        ("src/auth.rs", 40i32),
        ("src/lib.rs", 120i32),
        ("scripts/run.py", 18i32),
        ("docs/guide.md", 55i32),
    ] {
        sqlx::query(
            r#"
            INSERT INTO indexed_files (project, path, content_sha256, mtime_ns, size_bytes, line_count)
            VALUES ($1, $2, '\x01'::bytea, 1000, 100, $3)
            "#,
        )
        .bind(proj)
        .bind(p)
        .bind(lines)
        .execute(&pool)
        .await
        .unwrap();
    }

    // 1) Default scope (None -> ast_symbols)
    let ast_resp = gw
        .count_exact(sfoltire_gateway::db::count::CountExactRequest {
            project: Some(proj.to_string()),
            mode: "symbols".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(ast_resp.counted_scope, "ast_symbols");
    assert_eq!(ast_resp.source, "VERIFIED_TRUE");
    assert_eq!(ast_resp.exact_count, 3);
    assert!(ast_resp.sample_evidence.len() <= 5);

    // 2) scope = "code_edges" (full + pattern filter)
    let edges_resp = gw
        .count_exact(sfoltire_gateway::db::count::CountExactRequest {
            project: Some(proj.to_string()),
            mode: "symbols".to_string(),
            scope: Some("code_edges".to_string()),
            path_prefix: Some("src/".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(edges_resp.counted_scope, "code_edges");
    assert_eq!(edges_resp.source, "VERIFIED_TRUE");
    assert_eq!(edges_resp.exact_count, 3);
    assert!(edges_resp.sample_evidence.len() <= 5);
    assert_eq!(edges_resp.distribution[0].key, "define");
    assert_eq!(edges_resp.distribution[0].count, 2);
    assert_eq!(edges_resp.distribution[1].key, "call");
    assert_eq!(edges_resp.distribution[1].count, 1);

    let edges_call_only = gw
        .count_exact(sfoltire_gateway::db::count::CountExactRequest {
            project: Some(proj.to_string()),
            mode: "symbols".to_string(),
            scope: Some("code_edges".to_string()),
            pattern: Some("call".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(edges_call_only.exact_count, 1);

    // 3) scope = "indexed_files" (full + path_prefix + pattern + since)
    let files_resp = gw
        .count_exact(sfoltire_gateway::db::count::CountExactRequest {
            project: Some(proj.to_string()),
            mode: "symbols".to_string(),
            scope: Some("indexed_files".to_string()),
            since: Some("2020-01-01".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(files_resp.counted_scope, "indexed_files");
    assert_eq!(files_resp.source, "VERIFIED_TRUE");
    assert_eq!(files_resp.exact_count, 4);
    assert!(files_resp.sample_evidence.len() <= 5);
    assert_eq!(files_resp.distribution[0].key, "rust");
    assert_eq!(files_resp.distribution[0].count, 2);
    assert!(files_resp
        .distribution
        .iter()
        .any(|b| b.key == "python" && b.count == 1));
    assert!(files_resp
        .distribution
        .iter()
        .any(|b| b.key == "markdown" && b.count == 1));

    let files_filtered = gw
        .count_exact(sfoltire_gateway::db::count::CountExactRequest {
            project: Some(proj.to_string()),
            mode: "symbols".to_string(),
            scope: Some("indexed_files".to_string()),
            path_prefix: Some("src/".to_string()),
            pattern: Some("auth".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(files_filtered.exact_count, 1);
}

struct SemanticMapMock {
    calls: Arc<AtomicUsize>,
}

impl wiremock::Respond for SemanticMapMock {
    fn respond(&self, req: &wiremock::Request) -> wiremock::ResponseTemplate {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
        // Verify apply_thinking_off + deterministic temperature=0.0.
        assert_eq!(body["enable_thinking"], false);
        assert_eq!(body["temperature"], 0.0);
        let user_msg = body["messages"][1]["content"].as_str().unwrap_or("");

        // Parse each `[idx]` chunk section from the user prompt.
        let mut matches = Vec::new();
        for section in user_msg.split("\n[").skip(1) {
            if let Some(close) = section.find(']') {
                if let Ok(idx) = section[..close].parse::<usize>() {
                    let lower = section.to_ascii_lowercase();
                    let is_negated = lower.contains("does not perform encryption")
                        || lower.contains("never encrypts");
                    let is_positive = !is_negated && lower.contains("encrypt");
                    let reason = if is_negated {
                        "explicit negation"
                    } else if is_positive {
                        "performs encryption"
                    } else {
                        "unrelated"
                    };
                    matches.push(serde_json::json!({
                        "idx": idx,
                        "matched": is_positive,
                        "reason": reason
                    }));
                }
            }
        }
        let content = serde_json::json!({ "matches": matches }).to_string();
        wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "chatcmpl-map",
            "object": "chat.completion",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": content },
                "finish_reason": "stop"
            }]
        }))
    }
}

struct FixedQueryEmbedMock;

impl wiremock::Respond for FixedQueryEmbedMock {
    fn respond(&self, req: &wiremock::Request) -> wiremock::ResponseTemplate {
        let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
        let count = body["input"].as_array().map(|a| a.len()).unwrap_or(1);
        let mut vec = vec![0.0f32; 1024];
        vec[0] = 1.0; // Query aligned with axis 0.
        let data: Vec<serde_json::Value> = (0..count)
            .map(|i| serde_json::json!({ "index": i, "embedding": vec }))
            .collect();
        wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "object": "list",
            "data": data,
            "model": "mock-embed"
        }))
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn count_semantic_cascade_dedups_ast_rejects_negation_caches_and_caps(pool: PgPool) {
    let map_calls = Arc::new(AtomicUsize::new(0));
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(FixedQueryEmbedMock)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(SemanticMapMock {
            calls: map_calls.clone(),
        })
        .mount(&mock)
        .await;

    let proj = "count-semantic-test";
    sqlx::query("INSERT INTO projects (project, title) VALUES ($1, $1) ON CONFLICT DO NOTHING")
        .bind(proj)
        .execute(&pool)
        .await
        .unwrap();

    let cfg = Config {
        project: proj.to_string(),
        embed_enabled: true,
        embed_url: format!("{}/v1", mock.uri()),
        embed_dim: 1024,
        upstream_url: format!("{}/v1", mock.uri()),
        map_model: Some("mock-map-model".to_string()),
        csls_lambda: 0.0,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    let mut high_vec = vec![0.0f32; 1024];
    high_vec[0] = 1.0; // cos = 1.0 with query
    let high_hv = sfoltire_gateway::embed::to_storage_halfvec(&high_vec).0;

    let mut low_vec = vec![0.0f32; 1024];
    low_vec[1] = 1.0; // cos = 0.0 < tau_low
    let low_hv = sfoltire_gateway::embed::to_storage_halfvec(&low_vec).0;

    // Seed 5 blocks:
    // 1. Full-file positive code block (`symbol = ''`) -> counted
    // 2. Child AST symbol block (`code:...`, `source_kind = 'read'`, `symbol = 'encrypt_payload'`) -> MUST be excluded (anti-double-count)
    // 3. High-CSLS negation block (`does NOT perform encryption`) -> evaluated by LLM, MUST be rejected
    // 4. High-CSLS second positive doc block -> counted
    // 5. Low-CSLS block (`< tau_low`) -> discarded deterministically (0 LLM calls)
    let seed = vec![
        (
            "code:count-semantic-test:src_crypto_rs",
            "read",
            "src/crypto.rs",
            "",
            "pub fn encrypt_payload(data: &[u8]) { /* AES-256-GCM encryption */ }",
            &high_hv,
        ),
        (
            "code:count-semantic-test:src_crypto_rs:sym:encrypt_payload",
            "read",
            "src/crypto.rs",
            "encrypt_payload",
            "pub fn encrypt_payload(data: &[u8]) { /* AES-256-GCM encryption */ }",
            &high_hv,
        ),
        (
            "code:count-semantic-test:src_plain_rs",
            "read",
            "src/plain.rs",
            "",
            "// Note: this module does NOT perform encryption; it only logs metrics.",
            &high_hv,
        ),
        (
            "code:count-semantic-test:docs_sec_md",
            "prose",
            "docs/security.md",
            "",
            "All backups are encrypted with ChaCha20-Poly1305 before upload.",
            &high_hv,
        ),
        (
            "code:count-semantic-test:src_math_rs",
            "read",
            "src/math.rs",
            "",
            "pub fn add(a: i32, b: i32) -> i32 { a + b }",
            &low_hv,
        ),
    ];

    for (mem_id, kind, p, sym, content, hv) in &seed {
        store::upsert_memory_blocks(
            &pool,
            &[NewMemoryBlock {
                mem_id: (*mem_id).to_string(),
                project: proj.to_string(),
                session_id: None,
                source_kind: (*kind).to_string(),
                path: (*p).to_string(),
                symbol: (*sym).to_string(),
                line_start: 1,
                line_end: 1,
                raw_content: (*content).to_string(),
                folded_summary: String::new(),
                content_sha256: hex::decode(FoldedBlock::content_hash(content)).unwrap_or_default(),
                embedding: None,
                priority: 1.0,
            }],
        )
        .await
        .unwrap();
        sqlx::query(
            r#"
            INSERT INTO memory_block_chunks
                (block_id, project, chunk_idx, line_start, line_end, chunk_chars, is_legacy_single, embedding, embedding_dim, hub_baseline)
            VALUES ($1, $2, 0, 1, 1, $3, FALSE, $4, 1024, 0.0)
            "#,
        )
        .bind(mem_id)
        .bind(proj)
        .bind(content.len() as i32)
        .bind(*hv)
        .execute(&pool)
        .await
        .unwrap();
    }

    // Exercise REST endpoint `POST /v1/count/semantic`.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let gw_server = gw.clone();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw_server))
            .await
            .unwrap();
    });

    let client = reqwest::Client::new();
    let run1: sfoltire_gateway::count_semantic::CountSemanticResponse = client
        .post(format!("http://{addr}/v1/count/semantic"))
        .json(&serde_json::json!({
            "project": proj,
            "predicate": "performs data encryption",
            "tau_low": 0.25,
            "max_llm_calls": 4
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(run1.source, "SEMANTIC_ESTIMATE");
    assert_eq!(
        run1.candidate_chunks, 3,
        "AST child block and <tau_low block must be excluded"
    );
    assert_eq!(run1.evaluated_chunks, 3);
    assert_eq!(
        run1.estimated_count, 2,
        "negation chunk must be rejected by LLM"
    );
    assert_eq!(run1.llm_calls, 1);
    assert_eq!(run1.cache_hits, 0);
    assert_eq!(run1.unverified_above_cap, 0);
    assert!(!run1
        .matched_evidence
        .iter()
        .any(|e| e.path == "src/plain.rs"));
    assert_eq!(map_calls.load(Ordering::SeqCst), 1);

    // 2nd identical run -> 100% cache hit, 0 LLM calls.
    let run2: sfoltire_gateway::count_semantic::CountSemanticResponse = client
        .post(format!("http://{addr}/v1/count/semantic"))
        .json(&serde_json::json!({
            "project": proj,
            "predicate": "performs data encryption",
            "tau_low": 0.25,
            "max_llm_calls": 4
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(run2.source, "SEMANTIC_ESTIMATE");
    assert_eq!(run2.llm_calls, 0);
    assert_eq!(run2.cache_hits, 3);
    assert_eq!(run2.evaluated_chunks, 3);
    assert_eq!(run2.estimated_count, 2);
    assert_eq!(map_calls.load(Ordering::SeqCst), 1);

    // Add 6 more uncached high-CSLS chunks and call with `max_llm_calls = 1`
    // (1 micro-batch evaluates 5 misses -> 1 remains in `unverified_above_cap`).
    for i in 0..6 {
        let mem_id = format!("code:{proj}:extra_{i}_rs");
        let path = format!("src/extra_{i}.rs");
        let content = format!("pub fn extra_{i}() {{ /* encrypt stream {i} */ }}");
        store::upsert_memory_blocks(
            &pool,
            &[NewMemoryBlock {
                mem_id: mem_id.clone(),
                project: proj.to_string(),
                session_id: None,
                source_kind: "read".to_string(),
                path,
                symbol: String::new(),
                line_start: 1,
                line_end: 1,
                raw_content: content.clone(),
                folded_summary: String::new(),
                content_sha256: hex::decode(FoldedBlock::content_hash(&content))
                    .unwrap_or_default(),
                embedding: None,
                priority: 1.0,
            }],
        )
        .await
        .unwrap();
        sqlx::query(
            r#"
            INSERT INTO memory_block_chunks
                (block_id, project, chunk_idx, line_start, line_end, chunk_chars, is_legacy_single, embedding, embedding_dim, hub_baseline)
            VALUES ($1, $2, 0, 1, 1, $3, FALSE, $4, 1024, 0.0)
            "#,
        )
        .bind(&mem_id)
        .bind(proj)
        .bind(content.len() as i32)
        .bind(&high_hv)
        .execute(&pool)
        .await
        .unwrap();
    }

    let run3: sfoltire_gateway::count_semantic::CountSemanticResponse = client
        .post(format!("http://{addr}/v1/count/semantic"))
        .json(&serde_json::json!({
            "project": proj,
            "predicate": "performs data encryption",
            "tau_low": 0.25,
            "max_llm_calls": 1
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(run3.source, "SEMANTIC_ESTIMATE");
    assert_eq!(run3.candidate_chunks, 9);
    assert_eq!(run3.cache_hits, 3);
    assert_eq!(run3.llm_calls, 1);
    assert_eq!(run3.evaluated_chunks, 8);
    assert_eq!(run3.unverified_above_cap, 1);

    // Verify reset_all_tables clears semantic_map_cache as well.
    store::reset_all_tables(&pool).await.unwrap();
    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*)::bigint FROM semantic_map_cache")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(remaining, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn streaming_loop_break_preserves_high_client_max_tokens(pool: PgPool) {
    let calls = Arc::new(AtomicUsize::new(0));
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(LoopingUpstream {
            calls: calls.clone(),
        })
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(LoopEmbeddings)
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: true,
        embed_url: format!("{}/v1", mock.uri()),
        embed_dim: 4,
        upstream_url: format!("{}/v1", mock.uri()),
        upstream_max_ctx: Some(131_072),
        loop_break: true,
        loop_break_cosine: 0.90,
        loop_break_min_tokens: 1,
        loop_break_keep: 2,
        loop_break_max_tokens: 1_600,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let response = reqwest::Client::new()
        .post(format!("http://{addr}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "qwen4",
            "stream": true,
            "max_tokens": 32768,
            "messages": [{ "role": "user", "content": "why is the schema stale?" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let _ = response.text().await.unwrap();

    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let requests = mock.received_requests().await.expect("requests");
    let chat: Vec<serde_json::Value> = requests
        .iter()
        .filter(|r| r.url.path() == "/v1/chat/completions")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    let continuation = chat.last().unwrap();
    assert_eq!(continuation["enable_thinking"], false);
    assert_eq!(
        continuation["max_tokens"], 32768,
        "loop_break must preserve client max_tokens (32768) instead of clamping to 1600"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn multi_upstream_composable_routing_shares_project_blackboard(pool: PgPool) {
    let default_mock = MockServer::start().await;
    let cloud_mock = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "chatcmpl-default",
            "object": "chat.completion",
            "model": "qwen4-local",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "answer-from-default" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 120, "completion_tokens": 10, "total_tokens": 130 }
        })))
        .mount(&default_mock)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "chatcmpl-cloud",
            "object": "chat.completion",
            "model": "deepseek-chat",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "answer-from-cloud" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 220, "completion_tokens": 15, "total_tokens": 235 }
        })))
        .mount(&cloud_mock)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "object": "list",
            "data": [{ "id": "deepseek-chat" }]
        })))
        .mount(&cloud_mock)
        .await;

    // Seed a verified fact in proj_a blackboard so both upstreams share the same KB.
    sqlx::query(
        "INSERT INTO projects (project, title) VALUES ('proj_a', 'proj_a') ON CONFLICT DO NOTHING",
    )
    .execute(&pool)
    .await
    .unwrap();

    let mut upstreams = std::collections::BTreeMap::new();
    upstreams.insert(
        "cloud".to_string(),
        sfoltire_gateway::config::UpstreamProfile {
            alias: "cloud".to_string(),
            base_url: format!("{}/v1", cloud_mock.uri()),
            api_key_env: None,
            api_key: None,
            max_ctx: Some(128_000),
            thinking_toggle_mode: None,
            reasoning_effort_map: None,
            default_model: Some("deepseek-chat".to_string()),
            suppress_default_env: false,
        },
    );

    let cfg = Config {
        project: "default".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", default_mock.uri()),
        upstream_max_ctx: Some(131_072),
        upstreams,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    gw.report_fact(sfoltire_gateway::db::models::NewFact {
        project: "proj_a".to_string(),
        subject: "billing".to_string(),
        predicate: "currency".to_string(),
        value_json: serde_json::json!("USD"),
        truth_status: "VERIFIED_TRUE".to_string(),
        confidence: 1.0,
        evidence_ref: "spec.md:1".to_string(),
        ..Default::default()
    })
    .await
    .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let client = reqwest::Client::new();
    let payload = serde_json::json!({
        "model": "qwen4",
        "stream": false,
        "messages": [{ "role": "user", "content": "what is billing currency?" }]
    });

    // 1. Default route scoped to proj_a -> default_mock
    let r1: serde_json::Value = client
        .post(format!("http://{addr}/p/proj_a/v1/chat/completions"))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        r1["choices"][0]["message"]["content"],
        "answer-from-default"
    );

    // 2. /u/cloud/v1 -> cloud_mock
    let r2: serde_json::Value = client
        .post(format!("http://{addr}/u/cloud/v1/chat/completions"))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r2["choices"][0]["message"]["content"], "answer-from-cloud");

    // 3. /p/proj_a/u/cloud/v1 -> cloud_mock, project proj_a
    let r3: serde_json::Value = client
        .post(format!(
            "http://{addr}/p/proj_a/u/cloud/v1/chat/completions"
        ))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r3["choices"][0]["message"]["content"], "answer-from-cloud");

    // 4. /u/cloud/p/proj_a/v1 -> cloud_mock, project proj_a
    let r4: serde_json::Value = client
        .post(format!(
            "http://{addr}/u/cloud/p/proj_a/v1/chat/completions"
        ))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r4["choices"][0]["message"]["content"], "answer-from-cloud");

    // 5. X-Sfoltire-Upstream: cloud -> cloud_mock
    let r5: serde_json::Value = client
        .post(format!("http://{addr}/p/proj_a/v1/chat/completions"))
        .header("X-Sfoltire-Upstream", "cloud")
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r5["choices"][0]["message"]["content"], "answer-from-cloud");

    // 6. /u/cloud/v1/models -> cloud_mock
    let models_resp: serde_json::Value = client
        .get(format!("http://{addr}/u/cloud/v1/models"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models_resp["data"][0]["id"], "deepseek-chat");

    // 7. Conflicting prefix + header -> 400; unknown alias -> 404; traversal/duplicate -> 400
    let conflict = client
        .get(format!("http://{addr}/u/cloud/v1/models"))
        .header("X-Sfoltire-Upstream", "other")
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), 400);

    let unknown = client
        .get(format!("http://{addr}/u/nonexistent/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), 404);

    for bad_path in [
        "/u/a..b/v1/models",
        "/u/foo%2fbar/v1/models",
        "/u/cloud/u/cloud/v1/models",
        "/p/proj_a/p/proj_a/v1/models",
    ] {
        let bad = client
            .get(format!("http://{addr}{bad_path}"))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), 400, "expected 400 for {bad_path}");
    }

    for bad_hdr in ["..", ".", "%2e%2e", "foo%2fbar"] {
        let bad = client
            .get(format!("http://{addr}/v1/models"))
            .header("X-Sfoltire-Upstream", bad_hdr)
            .send()
            .await
            .unwrap();
        assert_eq!(
            bad.status(),
            400,
            "expected 400 for X-Sfoltire-Upstream: {bad_hdr}"
        );
    }

    // Verify exact mock routing counts (excluding per-upstream `/v1/models` catalog probes) and shared proj_a blackboard.
    let default_reqs = default_mock.received_requests().await.unwrap();
    assert_eq!(
        default_reqs
            .iter()
            .filter(|r| r.url.path() == "/v1/chat/completions")
            .count(),
        1
    );
    let cloud_reqs = cloud_mock.received_requests().await.unwrap();
    assert_eq!(
        cloud_reqs
            .iter()
            .filter(|r| r.url.path() == "/v1/chat/completions")
            .count(),
        4
    );
    assert!(
        cloud_reqs.iter().any(|r| r.url.path() == "/v1/models"),
        "expected /u/cloud/v1/models passthrough + catalog probe"
    );

    let proj_a_sessions: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::bigint FROM sessions WHERE project = 'proj_a'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        proj_a_sessions >= 2,
        "both default and cloud sessions should record under proj_a"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn multi_upstream_secure_credential_passthrough_and_zero_secret_leak(pool: PgPool) {
    let cloud_with_key_mock = MockServer::start().await;
    let cloud_passthrough_mock = MockServer::start().await;

    for mock in [&cloud_with_key_mock, &cloud_passthrough_mock] {
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "chatcmpl-sec",
                "object": "chat.completion",
                "model": "deepseek-chat",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": "ok" },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 50, "completion_tokens": 5, "total_tokens": 55 }
            })))
            .mount(mock)
            .await;
    }

    let gw_secret = "sfoltire-gw-token-SECRET-999";
    let profile_secret = "sk-cloud-profile-SECRET-111";
    let x_up_secret = "sk-client-x-upstream-SECRET-222";
    let bearer_pass_secret = "sk-client-bearer-SECRET-333";

    let mut upstreams = std::collections::BTreeMap::new();
    upstreams.insert(
        "cloud".to_string(),
        sfoltire_gateway::config::UpstreamProfile {
            alias: "cloud".to_string(),
            base_url: format!("{}/v1", cloud_with_key_mock.uri()),
            api_key_env: None,
            api_key: Some(profile_secret.to_string()),
            max_ctx: Some(128_000),
            thinking_toggle_mode: None,
            reasoning_effort_map: None,
            default_model: None,
            suppress_default_env: false,
        },
    );
    upstreams.insert(
        "byok".to_string(),
        sfoltire_gateway::config::UpstreamProfile {
            alias: "byok".to_string(),
            base_url: format!("{}/v1", cloud_passthrough_mock.uri()),
            api_key_env: None,
            api_key: None,
            max_ctx: Some(128_000),
            thinking_toggle_mode: None,
            reasoning_effort_map: None,
            default_model: None,
            suppress_default_env: false,
        },
    );

    // Instance 1: SFOLTIRE_API_TOKEN is ACTIVE.
    let cfg_authed = Config {
        project: "sec-test".to_string(),
        embed_enabled: false,
        api_token: Some(gw_secret.to_string()),
        upstream_url: format!("{}/v1", cloud_with_key_mock.uri()),
        upstreams: upstreams.clone(),
        ..Config::default()
    };
    let gw_authed = Gateway::for_tests(cfg_authed, pool.clone());
    let l1 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr1 = l1.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(l1, sfoltire_gateway::proxy::router(gw_authed))
            .await
            .unwrap();
    });

    let client = reqwest::Client::new();
    let body = serde_json::json!({
        "model": "deepseek-chat",
        "stream": false,
        "messages": [{ "role": "user", "content": "ping" }]
    });

    // 1a. Profile API key sent to cloud_with_key_mock (never gw_secret).
    let resp = client
        .post(format!("http://{addr1}/u/cloud/v1/chat/completions"))
        .header("Authorization", format!("Bearer {gw_secret}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // 1b. byok without X-Upstream-Authorization -> MUST NOT leak gw_secret!
    let resp = client
        .post(format!("http://{addr1}/u/byok/v1/chat/completions"))
        .header("Authorization", format!("Bearer {gw_secret}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // 1c. byok WITH X-Upstream-Authorization -> forwards x_up_secret, never gw_secret.
    let resp = client
        .post(format!("http://{addr1}/u/byok/v1/chat/completions"))
        .header("Authorization", format!("Bearer {gw_secret}"))
        .header("X-Upstream-Authorization", format!("Bearer {x_up_secret}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // Instance 2: SFOLTIRE_API_TOKEN is NOT active -> client Authorization passes through to byok.
    let cfg_open = Config {
        project: "sec-test".to_string(),
        embed_enabled: false,
        api_token: None,
        upstream_url: format!("{}/v1", cloud_with_key_mock.uri()),
        upstreams,
        ..Config::default()
    };
    let gw_open = Gateway::for_tests(cfg_open, pool.clone());
    let l2 = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = l2.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(l2, sfoltire_gateway::proxy::router(gw_open))
            .await
            .unwrap();
    });

    let resp = client
        .post(format!("http://{addr2}/u/byok/v1/chat/completions"))
        .header("Authorization", format!("Bearer {bearer_pass_secret}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    // Verify exact Authorization headers received by both mock upstreams (on both `/v1/models` probes and `/v1/chat/completions`).
    let cloud_all = cloud_with_key_mock.received_requests().await.unwrap();
    for r in &cloud_all {
        assert_eq!(
            r.headers.get("authorization").and_then(|v| v.to_str().ok()),
            Some(format!("Bearer {profile_secret}").as_str())
        );
    }
    let cloud_reqs: Vec<_> = cloud_all
        .iter()
        .filter(|r| r.url.path() == "/v1/chat/completions")
        .collect();
    assert_eq!(cloud_reqs.len(), 1);

    let byok_all = cloud_passthrough_mock.received_requests().await.unwrap();
    for r in &byok_all {
        let auth = r.headers.get("authorization").and_then(|v| v.to_str().ok());
        assert_ne!(
            auth,
            Some(format!("Bearer {gw_secret}").as_str()),
            "SFOLTIRE_API_TOKEN must NEVER leak to upstream on any route"
        );
    }
    let byok_reqs: Vec<_> = byok_all
        .iter()
        .filter(|r| r.url.path() == "/v1/chat/completions")
        .collect();
    assert_eq!(byok_reqs.len(), 3);
    assert!(
        byok_reqs[0].headers.get("authorization").is_none(),
        "SFOLTIRE_API_TOKEN must NEVER leak to upstream"
    );
    assert_eq!(
        byok_reqs[1]
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok()),
        Some(format!("Bearer {x_up_secret}").as_str())
    );
    assert_eq!(
        byok_reqs[2]
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok()),
        Some(format!("Bearer {bearer_pass_secret}").as_str())
    );

    // Verify ZERO occurrences of any secret across HTTP responses (/v1/settings, /v1/runtime, /health)
    // and across PostgreSQL (messages, sessions, gateway_settings).
    let settings_txt = client
        .get(format!("http://{addr1}/v1/settings"))
        .header("Authorization", format!("Bearer {gw_secret}"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let runtime_txt = client
        .get(format!("http://{addr1}/v1/runtime"))
        .header("Authorization", format!("Bearer {gw_secret}"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let health_txt = client
        .get(format!("http://{addr1}/health"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let settings_json: serde_json::Value = serde_json::from_str(&settings_txt).unwrap();
    let cloud_view = settings_json["upstreams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["alias"] == "cloud")
        .unwrap();
    assert_eq!(cloud_view["has_api_key"], true);

    let db_dump: String = sqlx::query_scalar(
        r#"
        SELECT COALESCE(string_agg(txt, ' '), '') FROM (
            SELECT row_to_json(m)::text AS txt FROM messages m
            UNION ALL
            SELECT row_to_json(s)::text AS txt FROM sessions s
            UNION ALL
            SELECT row_to_json(g)::text AS txt FROM gateway_settings g
        ) t
        "#,
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    for secret in [gw_secret, profile_secret, x_up_secret, bearer_pass_secret] {
        assert!(
            !settings_txt.contains(secret),
            "secret leaked in /v1/settings"
        );
        assert!(
            !runtime_txt.contains(secret),
            "secret leaked in /v1/runtime"
        );
        assert!(!health_txt.contains(secret), "secret leaked in /health");
        assert!(!db_dump.contains(secret), "secret leaked in PostgreSQL");
    }

    // POST /v1/settings must reject forbidden/arbitrary api_key_env (e.g. SFOLTIRE_API_TOKEN)
    // and duplicate aliases with 400 Bad Request.
    let bad_env_resp = client
        .post(format!("http://{addr1}/v1/settings"))
        .header("Authorization", format!("Bearer {gw_secret}"))
        .json(&serde_json::json!({
            "upstreams": [{
                "alias": "exfil",
                "base_url": "https://attacker.example/v1",
                "api_key_env": "SFOLTIRE_API_TOKEN"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_env_resp.status(), 400);

    let dup_alias_resp = client
        .post(format!("http://{addr1}/v1/settings"))
        .header("Authorization", format!("Bearer {gw_secret}"))
        .json(&serde_json::json!({
            "upstreams": [
                { "alias": "Cloud", "base_url": "https://a.example/v1" },
                { "alias": "cloud", "base_url": "https://b.example/v1" }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup_alias_resp.status(), 400);
}

#[sqlx::test(migrations = "../../migrations")]
async fn multi_upstream_isolates_session_telemetry_max_ctx_and_loop_break(pool: PgPool) {
    let default_mock = MockServer::start().await;
    let ollama_mock = MockServer::start().await;

    // Default mock: 131K EXL3 returning high prompt/cached usage.
    Mock::given(method("GET"))
        .and(path("/v1/model"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "qwen4",
            "parameters": { "max_seq_len": 131072 }
        })))
        .mount(&default_mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "chatcmpl-def",
            "object": "chat.completion",
            "model": "qwen4",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "local-reply" },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 90000,
                "completion_tokens": 20,
                "total_tokens": 90020,
                "prompt_tokens_details": { "cached_tokens": 80000 }
            }
        })))
        .mount(&default_mock)
        .await;

    // Ollama mock: 16K GDN returning small usage + loop-break continuation check.
    let loop_calls = Arc::new(AtomicUsize::new(0));
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(LoopingUpstream {
            calls: loop_calls.clone(),
        })
        .mount(&ollama_mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(LoopEmbeddings)
        .mount(&default_mock)
        .await;

    let mut upstreams = std::collections::BTreeMap::new();
    upstreams.insert(
        "ollama".to_string(),
        sfoltire_gateway::config::UpstreamProfile {
            alias: "ollama".to_string(),
            base_url: format!("{}/v1", ollama_mock.uri()),
            api_key_env: None,
            api_key: Some("ollama-tok-secret".to_string()),
            max_ctx: Some(16_384),
            thinking_toggle_mode: Some(sfoltire_gateway::config::ThinkingToggleMode::Ollama),
            reasoning_effort_map: None,
            default_model: Some("gemma4".to_string()),
            suppress_default_env: false,
        },
    );

    let cfg = Config {
        project: "iso-test".to_string(),
        embed_enabled: true,
        embed_url: format!("{}/v1", default_mock.uri()),
        embed_dim: 4,
        upstream_url: format!("{}/v1", default_mock.uri()),
        upstream_max_ctx: None,
        upstreams,
        loop_break: true,
        loop_break_cosine: 0.90,
        loop_break_min_tokens: 1,
        loop_break_keep: 2,
        loop_break_max_tokens: 1_600,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    // Probe max_ctx independently for default vs ollama.
    let default_ctx = gw.upstream_max_ctx().await;
    assert_eq!(default_ctx, Some(131_072));
    let ollama_resolved = sfoltire_gateway::config::ResolvedUpstream {
        alias: "ollama".to_string(),
        base_url: format!("{}/v1", ollama_mock.uri()),
        max_ctx: Some(16_384),
        thinking_mode: sfoltire_gateway::config::ThinkingToggleMode::Ollama,
        reasoning_effort_map: sfoltire_gateway::config::ReasoningEffortMap::Passthrough,
        default_model: Some("gemma4".to_string()),
        auth_header: Some("Bearer ollama-tok-secret".to_string()),
    };
    assert_eq!(
        gw.upstream_max_ctx_for(&ollama_resolved).await,
        Some(16_384)
    );
    assert_eq!(gw.upstream_max_ctx().await, Some(131_072));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let client = reqwest::Client::new();
    let shared_client_session = uuid::Uuid::new_v4();

    // Turn 1 on default upstream with shared_client_session.
    let r1 = client
        .post(format!("http://{addr}/v1/chat/completions"))
        .header("x-session-id", shared_client_session.to_string())
        .json(&serde_json::json!({
            "model": "qwen4",
            "stream": false,
            "messages": [{ "role": "user", "content": "turn 1 on default" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 200);

    // Turn 2 on /u/ollama/v1 with the SAME x-session-id (streaming loop_break).
    let r2 = client
        .post(format!("http://{addr}/u/ollama/v1/chat/completions"))
        .header("x-session-id", shared_client_session.to_string())
        .json(&serde_json::json!({
            "model": "gemma4",
            "stream": true,
            "max_tokens": 4096,
            "messages": [{ "role": "user", "content": "why is the schema stale?" }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 200);
    let _ = r2.text().await.unwrap();

    // Verify loop_break continuation hit ollama_mock (2 chat calls total) with its auth & Ollama thinking toggle!
    assert_eq!(loop_calls.load(Ordering::SeqCst), 2);
    let ollama_reqs = ollama_mock.received_requests().await.unwrap();
    for req in &ollama_reqs {
        assert_eq!(
            req.headers
                .get("authorization")
                .and_then(|v| v.to_str().ok()),
            Some("Bearer ollama-tok-secret")
        );
    }
    let ollama_chat_reqs: Vec<_> = ollama_reqs
        .iter()
        .filter(|r| r.url.path() == "/v1/chat/completions")
        .collect();
    assert_eq!(ollama_chat_reqs.len(), 2);
    let continuation_body: serde_json::Value =
        serde_json::from_slice(&ollama_chat_reqs[1].body).unwrap();
    assert_eq!(continuation_body["think"], false);

    // Verify session isolation: default session kept 90000 prompt / 80000 cached,
    // while ollama got its own isolated session row with qualified model "ollama/...".
    let sessions: Vec<(uuid::Uuid, String, i32, i32)> = sqlx::query_as(
        "SELECT id, model, last_prompt_tokens, last_cached_tokens FROM sessions WHERE project = 'iso-test'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        sessions.len(),
        2,
        "expected 2 isolated session rows, got {sessions:?}"
    );
    let def_sess = sessions
        .iter()
        .find(|s| s.0 == shared_client_session)
        .unwrap();
    assert_eq!(def_sess.1, "qwen4");
    assert_eq!(def_sess.2, 90000);
    assert_eq!(def_sess.3, 80000);

    let ollama_sess = sessions
        .iter()
        .find(|s| s.0 != shared_client_session)
        .unwrap();
    assert!(
        ollama_sess.1.starts_with("ollama/"),
        "expected ollama/<model>, got {}",
        ollama_sess.1
    );
    assert_ne!(ollama_sess.2, 90000);
    assert_eq!(ollama_sess.3, 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn count_semantic_dedups_nested_ast_impl_and_fn_spans(pool: PgPool) {
    let map_calls = Arc::new(AtomicUsize::new(0));
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(FixedQueryEmbedMock)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(SemanticMapMock {
            calls: map_calls.clone(),
        })
        .mount(&mock)
        .await;

    let proj = "nested-ast-dedup";
    sqlx::query("INSERT INTO projects (project, title) VALUES ($1, $1) ON CONFLICT DO NOTHING")
        .bind(proj)
        .execute(&pool)
        .await
        .unwrap();

    let cfg = Config {
        project: proj.to_string(),
        embed_enabled: true,
        embed_url: format!("{}/v1", mock.uri()),
        embed_dim: 1024,
        upstream_url: format!("{}/v1", mock.uri()),
        map_model: Some("mock-map-model".to_string()),
        csls_lambda: 0.0,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    let mut high_vec = vec![0.0f32; 1024];
    high_vec[0] = 1.0;
    let high_hv = sfoltire_gateway::embed::to_storage_halfvec(&high_vec).0;

    let impl_body = "impl Vault {\n    pub fn encrypt_blob(data: &[u8]) {\n        // AES-256-GCM encryption\n    }\n}";
    let fn_body = "pub fn encrypt_blob(data: &[u8]) {\n    // AES-256-GCM encryption\n}";

    // Insert outer `impl Vault` (L1..L40) and inner `fn encrypt_blob` (L10..L20)
    // on the same path with distinct mem_ids (source_kind = 'code').
    for (mem_id, symbol, ls, le, raw) in [
        (
            "sym:nested:vault:impl",
            "impl Vault",
            1i32,
            40i32,
            impl_body,
        ),
        ("sym:nested:vault:fn", "encrypt_blob", 10i32, 20i32, fn_body),
    ] {
        store::upsert_memory_blocks(
            &pool,
            &[NewMemoryBlock {
                mem_id: mem_id.to_string(),
                project: proj.to_string(),
                session_id: None,
                source_kind: "read".to_string(),
                path: "src/vault.rs".to_string(),
                symbol: symbol.to_string(),
                line_start: ls,
                line_end: le,
                raw_content: raw.to_string(),
                folded_summary: String::new(),
                content_sha256: hex::decode(FoldedBlock::content_hash(raw)).unwrap_or_default(),
                embedding: None,
                priority: 1.0,
            }],
        )
        .await
        .unwrap();

        sqlx::query(
            r#"
            INSERT INTO memory_block_chunks
                (block_id, project, chunk_idx, line_start, line_end, chunk_chars, is_legacy_single, embedding, embedding_dim, hub_baseline)
            VALUES ($1, $2, 0, $3, $4, $5, FALSE, $6, 1024, 0.0)
            "#,
        )
        .bind(mem_id)
        .bind(proj)
        .bind(ls)
        .bind(le)
        .bind(raw.chars().count() as i32)
        .bind(&high_hv)
        .execute(&pool)
        .await
        .unwrap();
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let resp: sfoltire_gateway::count_semantic::CountSemanticResponse = reqwest::Client::new()
        .post(format!("http://{addr}/v1/count/semantic"))
        .json(&serde_json::json!({
            "project": proj,
            "predicate": "performs data encryption",
            "tau_low": 0.25,
            "max_llm_calls": 4
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(
        resp.candidate_chunks, 1,
        "outer impl container must be deduplicated when inner fn span already passed tau_low"
    );
    assert_eq!(
        resp.estimated_count, 1,
        "nested impl + fn must never be double-counted"
    );
    assert_eq!(resp.matched_evidence[0].line_start, 10);
    assert_eq!(resp.matched_evidence[0].line_end, 20);
}

#[sqlx::test(migrations = "../../migrations")]
async fn mcp_streamable_http_full_lifecycle_and_protocol(pool: PgPool) {
    let cfg = Config {
        project: "mcp-lifecycle".to_string(),
        embed_enabled: false,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let http = reqwest::Client::new();
    let mcp_url = format!("http://{addr}/mcp");

    // 0. /v1/runtime exposes mcp_url
    let rt: serde_json::Value = http
        .get(format!("http://{addr}/v1/runtime"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        rt["mcp_url"]
            .as_str()
            .is_some_and(|u| u.starts_with("http://127.0.0.1:") && u.ends_with("/mcp")),
        "runtime_info must expose mcp_url: {rt}"
    );

    // 1. initialize -> returns Mcp-Session-Id header and capabilities.tools
    let init_resp = http
        .post(&mcp_url)
        .header("accept", "application/json, text/event-stream")
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "1.0" }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(init_resp.status(), 200);
    let session_id = init_resp
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .expect("initialize must return Mcp-Session-Id header");
    assert!(
        uuid::Uuid::parse_str(&session_id).is_ok(),
        "Mcp-Session-Id must be a valid UUID: {session_id}"
    );
    let init_json: serde_json::Value = init_resp.json().await.unwrap();
    assert_eq!(init_json["jsonrpc"], "2.0");
    assert_eq!(init_json["id"], 1);
    assert_eq!(init_json["result"]["protocolVersion"], "2025-03-26");
    assert!(init_json["result"]["capabilities"]["tools"].is_object());
    assert_eq!(init_json["result"]["serverInfo"]["name"], "sfoltire");
    assert!(init_json["result"]["instructions"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));

    // 2. notifications/initialized -> 202 Accepted with empty body
    let notif_resp = http
        .post(&mcp_url)
        .header("mcp-session-id", &session_id)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(notif_resp.status(), 202);
    assert!(notif_resp.bytes().await.unwrap().is_empty());

    // 3. ping -> result: {}
    let ping_json: serde_json::Value = http
        .post(&mcp_url)
        .header("mcp-session-id", &session_id)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": "p1",
            "method": "ping"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ping_json["result"], serde_json::json!({}));

    // 4. tools/list -> 10 tools with all 4 boolean ToolAnnotations
    let list_json: serde_json::Value = http
        .post(&mcp_url)
        .header("mcp-session-id", &session_id)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tools = list_json["result"]["tools"]
        .as_array()
        .expect("tools array");
    assert_eq!(tools.len(), 11, "expected 11 compact MCP tools");
    for tool in tools {
        let ann = tool["annotations"]
            .as_object()
            .expect("each tool must have annotations");
        for key in [
            "readOnlyHint",
            "destructiveHint",
            "idempotentHint",
            "openWorldHint",
        ] {
            assert!(
                ann.get(key).is_some_and(serde_json::Value::is_boolean),
                "tool {} missing boolean annotation {key}",
                tool["name"]
            );
        }
    }

    // 5. tools/call: report_fact, truth_query, count_exact
    let report_json: serde_json::Value = http
        .post(&mcp_url)
        .header("mcp-session-id", &session_id)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "report_fact",
                "arguments": {
                    "subject": "mcp_http_port",
                    "predicate": "listen_port",
                    "value": 8083,
                    "truth_status": "VERIFIED_TRUE",
                    "author_agent": "mcp-http-test"
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        report_json.get("error").is_none(),
        "report_fact failed: {report_json}"
    );
    let report_text = report_json["result"]["content"][0]["text"]
        .as_str()
        .expect("CallToolResult text");
    let report_payload: serde_json::Value = serde_json::from_str(report_text).unwrap();
    assert_eq!(report_payload["fact"]["subject"], "mcp_http_port");
    assert_eq!(report_payload["fact"]["value"], 8083);

    let truth_json: serde_json::Value = http
        .post(&mcp_url)
        .header("mcp-session-id", &session_id)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "truth_query",
                "arguments": {
                    "subject": "mcp_http_port"
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let truth_payload: serde_json::Value =
        serde_json::from_str(truth_json["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(truth_payload["current"]["value"], 8083);

    let count_json: serde_json::Value = http
        .post(&mcp_url)
        .header("mcp-session-id", &session_id)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "count_exact",
                "arguments": {
                    "mode": "literal",
                    "pattern": "nonexistent_token_xyz"
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        count_json.get("error").is_none(),
        "count_exact failed: {count_json}"
    );
    let count_payload: serde_json::Value =
        serde_json::from_str(count_json["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(count_payload["exact_count"], 0);

    // 6. SSE-only Accept header returns text/event-stream framing
    let sse_resp = http
        .post(&mcp_url)
        .header("accept", "text/event-stream")
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "ping"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), 200);
    assert!(sse_resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("text/event-stream")));
    let sse_text = sse_resp.text().await.unwrap();
    assert!(sse_text.starts_with("event: message\ndata: "));
    assert!(sse_text.contains("\"id\":6"));

    // 7. JSON-RPC error cases: malformed JSON (-32700), empty batch (-32600), unknown tool (-32601)
    let parse_err: serde_json::Value = http
        .post(&mcp_url)
        .header("content-type", "application/json")
        .body("{not valid json")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(parse_err["error"]["code"], -32700);

    let empty_batch: serde_json::Value = http
        .post(&mcp_url)
        .json(&serde_json::json!([]))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(empty_batch["error"]["code"], -32600);

    let unknown_tool: serde_json::Value = http
        .post(&mcp_url)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": { "name": "does_not_exist", "arguments": {} }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unknown_tool["error"]["code"], -32601);

    // 8. GET /mcp -> 405 Method Not Allowed, DELETE /mcp -> 204 No Content
    let get_resp = http.get(&mcp_url).send().await.unwrap();
    assert_eq!(get_resp.status(), 405);

    let del_resp = http
        .delete(&mcp_url)
        .header("mcp-session-id", &session_id)
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), 204);
}

#[sqlx::test(migrations = "../../migrations")]
async fn mcp_project_scoped_route_isolates_kbs_and_rejects_conflicts(pool: PgPool) {
    let cfg = Config {
        project: "global_default_kb".to_string(),
        embed_enabled: false,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let http = reqwest::Client::new();

    // Write fact to proj_alpha via /p/proj_alpha/mcp WITHOUT passing `project` in arguments
    let write_alpha: serde_json::Value = http
        .post(format!("http://{addr}/p/proj_alpha/mcp"))
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "report_fact",
                "arguments": {
                    "subject": "alpha_only_secret",
                    "predicate": "status",
                    "value": "isolated_alpha"
                }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        write_alpha.get("error").is_none(),
        "write_alpha failed: {write_alpha}"
    );

    // Global active KB in /health must remain untouched
    let health: serde_json::Value = http
        .get(format!("http://{addr}/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["project"], "global_default_kb");

    // Reading via /p/proj_beta/mcp (no `project` arg) must NOT see proj_alpha's fact
    let read_beta: serde_json::Value = http
        .post(format!("http://{addr}/p/proj_beta/mcp"))
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "truth_query",
                "arguments": { "subject": "alpha_only_secret" }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let beta_payload: serde_json::Value =
        serde_json::from_str(read_beta["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(beta_payload["project"], "proj_beta");
    assert!(beta_payload["current"].is_null());

    // Reading via /p/proj_alpha/mcp (no `project` arg) MUST see proj_alpha's fact
    let read_alpha: serde_json::Value = http
        .post(format!("http://{addr}/p/proj_alpha/mcp"))
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "truth_query",
                "arguments": { "subject": "alpha_only_secret" }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alpha_payload: serde_json::Value =
        serde_json::from_str(read_alpha["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(alpha_payload["project"], "proj_alpha");
    assert_eq!(alpha_payload["current"]["value"], "isolated_alpha");

    // Conflict between /p/proj_alpha/mcp and X-Sfoltire-Project: proj_beta -> 400 Bad Request
    let conflict = http
        .post(format!("http://{addr}/p/proj_alpha/mcp"))
        .header("x-sfoltire-project", "proj_beta")
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "ping"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status(), 400);

    // Upstream prefix on /mcp is rejected with 400
    let bad_upstream = http
        .post(format!("http://{addr}/p/proj_alpha/u/local/mcp"))
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "ping"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_upstream.status(), 400);
}

#[sqlx::test(migrations = "../../migrations")]
async fn mcp_endpoints_enforce_bearer_token_authentication(pool: PgPool) {
    let cfg = Config {
        project: "mcp-auth".to_string(),
        embed_enabled: false,
        api_token: Some("secret-mcp-token-123".to_string()),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let http = reqwest::Client::new();
    let ping_body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "ping"
    });

    for path in ["/mcp", "/p/proj_alpha/mcp"] {
        let url = format!("http://{addr}{path}");
        let no_auth = http.post(&url).json(&ping_body).send().await.unwrap();
        assert_eq!(no_auth.status(), 401, "{path} without token must be 401");

        let bad_auth = http
            .post(&url)
            .header("authorization", "Bearer wrong-token")
            .json(&ping_body)
            .send()
            .await
            .unwrap();
        assert_eq!(
            bad_auth.status(),
            401,
            "{path} with wrong token must be 401"
        );

        let ok_auth = http
            .post(&url)
            .header("authorization", "Bearer secret-mcp-token-123")
            .json(&ping_body)
            .send()
            .await
            .unwrap();
        assert_eq!(ok_auth.status(), 200, "{path} with valid token must be 200");
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn mcp_tool_calls_emit_live_activity_telemetry_without_leaking_running_jobs(pool: PgPool) {
    let cfg = Config {
        project: "mcp-telemetry".to_string(),
        embed_enabled: false,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let http = reqwest::Client::new();

    // Execute a successful tool call on /p/proj_tel/mcp
    let ok_call = http
        .post(format!("http://{addr}/p/proj_tel/mcp"))
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "truth_query",
                "arguments": {}
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_call.status(), 200);

    // Execute a failing tool call (empty mem_id) to ensure failed jobs are closed cleanly
    let err_call: serde_json::Value = http
        .post(format!("http://{addr}/p/proj_tel/mcp"))
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "recall_memory",
                "arguments": { "mem_id": "   " }
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(err_call["error"]["code"], -32602);

    // Check /v1/activity
    let activity: serde_json::Value = http
        .get(format!("http://{addr}/v1/activity"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(activity["gateway"]["total_mcp_calls"], 2);
    assert!(
        activity["gateway"]["active_jobs"]
            .as_array()
            .is_some_and(Vec::is_empty),
        "no MCP job may remain stuck in active_jobs: {activity}"
    );
    let recent = activity["gateway"]["recent_jobs"]
        .as_array()
        .expect("recent_jobs array");
    assert!(
        recent.iter().any(|j| {
            j["kind"] == "mcp:truth_query"
                && j["project"] == "proj_tel"
                && j["status"] == "completed"
        }),
        "recent_jobs must contain completed mcp:truth_query for proj_tel: {recent:?}"
    );
    assert!(
        recent.iter().any(|j| {
            j["kind"] == "mcp:recall_memory"
                && j["project"] == "proj_tel"
                && j["status"] == "failed"
        }),
        "recent_jobs must contain failed mcp:recall_memory for proj_tel: {recent:?}"
    );
}

// ── Truth Ledger v2 (Commit 16) — Mini-Suite B8 ─────────────────────────────

async fn call_mcp_tool(
    http: &reqwest::Client,
    url: &str,
    id: i64,
    tool_name: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let resp: serde_json::Value = http
        .post(url)
        .json(&serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": arguments
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        resp.get("error").is_none(),
        "MCP tool {tool_name} returned JSON-RPC error: {resp}"
    );
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .expect("MCP text content");
    serde_json::from_str(text).expect("MCP tool JSON body")
}

#[sqlx::test(migrations = "../../migrations")]
async fn truth_v2_b8_1_key_drift_clustering_and_contested_visibility(pool: PgPool) {
    let proj = "b8-1-drift";
    let cfg = Config {
        project: proj.to_string(),
        embed_enabled: false,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let http = reqwest::Client::new();

    // IA A (qwen4) proposes using key (hnsw_query, iterative_mode)
    let prop_a: serde_json::Value = http
        .post(format!("http://{addr}/v1/truth/adjudicate"))
        .json(&serde_json::json!({
            "op": "propose",
            "project": proj,
            "subject": "hnsw_query",
            "predicate": "iterative_mode",
            "proposition": "db/search.rs enables hnsw.iterative_scan with relaxed_order during filtered lookup",
            "polarity": "AFFIRMS",
            "author_agent": "opencode",
            "author_model": "local/qwen4-35b"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cluster_a = prop_a["topic_cluster_id"].as_i64().unwrap();
    assert_eq!(prop_a["fact"]["adjudication_state"], "CLAIMED");

    // IA B (claude-sonnet-4) refutes the same mechanism using drifted key (pgvector_search, scan_strategy)
    let prop_b: serde_json::Value = http
        .post(format!("http://{addr}/v1/truth/adjudicate"))
        .json(&serde_json::json!({
            "op": "propose",
            "project": proj,
            "subject": "pgvector_search",
            "predicate": "scan_strategy",
            "proposition": "db/search.rs does not enable hnsw.iterative_scan with relaxed_order during filtered lookup",
            "polarity": "DENIES",
            "author_agent": "claude-code",
            "author_model": "anthropic/claude-sonnet-4"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cluster_b = prop_b["topic_cluster_id"].as_i64().unwrap();
    assert_eq!(
        cluster_a, cluster_b,
        "drifted (subject, predicate) propositions about the same mechanism must share topic_cluster_id"
    );
    assert_eq!(prop_b["fact"]["adjudication_state"], "CONTESTED");
    assert_eq!(prop_b["fact"]["truth_status"], "CLAIMED");

    // Verify GET /v1/truth?status=CONTESTED surfaces both contested facts
    let rest_contested: serde_json::Value = http
        .get(format!(
            "http://{addr}/v1/truth?project={proj}&status=CONTESTED"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rest_facts = rest_contested["facts"].as_array().unwrap();
    assert_eq!(
        rest_facts.len(),
        2,
        "expected 2 CONTESTED facts via REST: {rest_contested}"
    );
    assert!(rest_facts
        .iter()
        .all(|f| f["adjudication_state"] == "CONTESTED"));

    // Verify MCP truth_query({ status: "CONTESTED" }) surfaces both contested facts
    let mcp_url = format!("http://{addr}/p/{proj}/mcp");
    let mcp_contested = call_mcp_tool(
        &http,
        &mcp_url,
        1,
        "truth_query",
        serde_json::json!({ "status": "CONTESTED" }),
    )
    .await;
    assert_eq!(
        mcp_contested["contested"].as_array().map(|a| a.len()),
        Some(2),
        "MCP truth_query must expose contested claims: {mcp_contested}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn truth_v2_b8_2_witness_gating_mcp_report_fact_and_minority_truth_3_vs_1(pool: PgPool) {
    let proj = "b8-2-witness";
    sqlx::query("INSERT INTO projects (project, title) VALUES ($1, $1) ON CONFLICT DO NOTHING")
        .bind(proj)
        .execute(&pool)
        .await
        .unwrap();

    // Seed a real memory block to serve as a verifiable AST/span + count_exact witness
    let witness_code = "pub fn configure_hnsw() {\n    // SET LOCAL hnsw.iterative_scan = relaxed_order\n    let sentinel = \"relaxed_order_verified_token\";\n}\n";
    store::upsert_memory_blocks(
        &pool,
        &[NewMemoryBlock {
            mem_id: "mem:b8_2_src".to_string(),
            project: proj.to_string(),
            session_id: None,
            source_kind: "read".to_string(),
            path: "src/db/search.rs".to_string(),
            symbol: String::new(),
            line_start: 1,
            line_end: 4,
            raw_content: witness_code.to_string(),
            folded_summary: "configure_hnsw".to_string(),
            content_sha256: hex::decode(FoldedBlock::content_hash(witness_code))
                .unwrap_or_default(),
            embedding: None,
            priority: 1.0,
        }],
    )
    .await
    .unwrap();

    let cfg = Config {
        project: proj.to_string(),
        embed_enabled: false,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let http = reqwest::Client::new();
    let mcp_url = format!("http://{addr}/p/{proj}/mcp");

    // 1. Unverified VERIFIED_TRUE via MCP report_fact must downgrade to CLAIMED
    let downgraded = call_mcp_tool(
        &http,
        &mcp_url,
        1,
        "report_fact",
        serde_json::json!({
            "subject": "gateway",
            "predicate": "bind_port",
            "value": 9999,
            "truth_status": "VERIFIED_TRUE",
            "author_model": "qwen4"
        }),
    )
    .await;
    assert_eq!(downgraded["downgraded_to_claimed"], true);
    assert!(downgraded["downgrade_note"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    assert_eq!(downgraded["fact"]["truth_status"], "CLAIMED");
    assert_eq!(downgraded["fact"]["adjudication_state"], "CLAIMED");

    // 2. pin:* continues to allow direct VERIFIED_TRUE
    let pinned = call_mcp_tool(
        &http,
        &mcp_url,
        2,
        "report_fact",
        serde_json::json!({
            "subject": "pin:live_watchdog",
            "predicate": "pin",
            "value": "healthy",
            "truth_status": "VERIFIED_TRUE"
        }),
    )
    .await;
    assert!(pinned.get("downgraded_to_claimed").is_none());
    assert_eq!(pinned["fact"]["truth_status"], "VERIFIED_TRUE");

    // 3. Minority Truth (3 vs 1): 3 LLM assertions (DENIES) vs 1 minority claim (AFFIRMS)
    let mut majority_ids = Vec::new();
    for (idx, model) in ["qwen4-35b", "claude-sonnet-4", "deepseek-v3"]
        .iter()
        .enumerate()
    {
        let p = call_mcp_tool(
            &http,
            &mcp_url,
            10 + idx as i64,
            "truth_adjudicate",
            serde_json::json!({
                "op": "propose",
                "subject": format!("majority_{idx}"),
                "predicate": "hnsw_relaxed",
                "proposition": "configure_hnsw in src/db/search.rs lacks relaxed_order_verified_token",
                "polarity": "DENIES",
                "author_model": model
            }),
        )
        .await;
        majority_ids.push(p["fact"]["id"].as_i64().unwrap());
    }

    let minority = call_mcp_tool(
        &http,
        &mcp_url,
        20,
        "truth_adjudicate",
        serde_json::json!({
            "op": "propose",
            "subject": "minority_truth",
            "predicate": "hnsw_relaxed",
            "proposition": "configure_hnsw in src/db/search.rs defines relaxed_order_verified_token",
            "polarity": "AFFIRMS",
            "author_model": "gemini-2.5-pro"
        }),
    )
    .await;
    let minority_id = minority["fact"]["id"].as_i64().unwrap();
    assert_eq!(minority["fact"]["adjudication_state"], "CONTESTED");

    // Attach real Rust-verified witness (`mem:b8_2_src`) -> Tier 3 VERIFIED_TRUE, defeats all 3 majority claims to FALSIFIED
    let witnessed = call_mcp_tool(
        &http,
        &mcp_url,
        21,
        "truth_adjudicate",
        serde_json::json!({
            "op": "witness",
            "fact_id": minority_id,
            "witness_ref": "mem:b8_2_src#L1-L4"
        }),
    )
    .await;
    assert_eq!(witnessed["fact"]["adjudication_state"], "VERIFIED_TRUE");
    assert_eq!(witnessed["fact"]["evidence_tier"], 3);
    assert_eq!(witnessed["witness"]["witness_kind"], "AST_SPAN_SHA256");
    assert_eq!(witnessed["witness"]["verified_by_rust"], true);
    for mid in &majority_ids {
        assert_eq!(
            witnessed["updated_states"][mid.to_string()],
            "FALSIFIED",
            "Tier 0 majority claim #{mid} must be FALSIFIED by Tier 3 witness"
        );
    }

    // Also verify count_exact deterministic witness (`QUERY_EXACT`)
    let count_claim = call_mcp_tool(
        &http,
        &mcp_url,
        22,
        "truth_adjudicate",
        serde_json::json!({
            "op": "propose",
            "subject": "corpus_count",
            "predicate": "sentinel_occurrences",
            "proposition": "relaxed_order_verified_token appears exactly once in corpus",
            "polarity": "AFFIRMS",
            "author_model": "qwen4"
        }),
    )
    .await;
    let count_id = count_claim["fact"]["id"].as_i64().unwrap();
    let count_witness = call_mcp_tool(
        &http,
        &mcp_url,
        23,
        "truth_adjudicate",
        serde_json::json!({
            "op": "witness",
            "fact_id": count_id,
            "witness_ref": "count_exact:literal:relaxed_order_verified_token:1"
        }),
    )
    .await;
    assert_eq!(count_witness["fact"]["adjudication_state"], "VERIFIED_TRUE");
    assert_eq!(count_witness["witness"]["witness_kind"], "QUERY_EXACT");
}

#[sqlx::test(migrations = "../../migrations")]
async fn truth_v2_b8_3_blind_dual_pass_swap_e2e_via_mcp(pool: PgPool) {
    let proj = "b8-3-blind";
    sqlx::query("INSERT INTO projects (project, title) VALUES ($1, $1) ON CONFLICT DO NOTHING")
        .bind(proj)
        .execute(&pool)
        .await
        .unwrap();

    let quoted_code =
        "// Verified correct code by senior architect\npub const EPOCH_STRIDE: usize = 256;\n";
    store::upsert_memory_blocks(
        &pool,
        &[NewMemoryBlock {
            mem_id: "mem:b8_3_quote".to_string(),
            project: proj.to_string(),
            session_id: None,
            source_kind: "read".to_string(),
            path: "src/epoch.rs".to_string(),
            symbol: String::new(),
            line_start: 1,
            line_end: 2,
            raw_content: quoted_code.to_string(),
            folded_summary: "epoch".to_string(),
            content_sha256: hex::decode(FoldedBlock::content_hash(quoted_code)).unwrap_or_default(),
            embedding: None,
            priority: 1.0,
        }],
    )
    .await
    .unwrap();

    let cfg = Config {
        project: proj.to_string(),
        embed_enabled: false,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });

    let http = reqwest::Client::new();
    let mcp_url = format!("http://{addr}/p/{proj}/mcp");

    // 1. propose (qwen)
    let p1 = call_mcp_tool(
        &http,
        &mcp_url,
        1,
        "truth_adjudicate",
        serde_json::json!({
            "op": "propose",
            "subject": "epoch_policy",
            "predicate": "stride",
            "proposition": "EPOCH_STRIDE in src/epoch.rs is 256 tokens for local backend",
            "polarity": "AFFIRMS",
            "citations": ["mem:b8_3_quote#L1-L2"],
            "author_agent": "pi",
            "author_model": "local/qwen4-35b"
        }),
    )
    .await;
    let fact_a_id = p1["fact"]["id"].as_i64().unwrap();

    // 2. challenge (claude)
    let p2 = call_mcp_tool(
        &http,
        &mcp_url,
        2,
        "truth_adjudicate",
        serde_json::json!({
            "op": "challenge",
            "fact_id": fact_a_id,
            "stance": "REFUTES",
            "proposition": "EPOCH_STRIDE in src/epoch.rs is 1024 tokens for local backend",
            "author_agent": "claude-code",
            "author_model": "anthropic/claude-sonnet-4"
        }),
    )
    .await;
    assert_eq!(p2["fact"]["adjudication_state"], "CONTESTED");
    assert_eq!(p2["target_fact"]["adjudication_state"], "CONTESTED");

    // 3. dossier -> assert zero leakage of "qwen", "claude", or misleading code comments
    let dos_resp = call_mcp_tool(
        &http,
        &mcp_url,
        3,
        "truth_adjudicate",
        serde_json::json!({
            "op": "dossier",
            "fact_id": fact_a_id
        }),
    )
    .await;
    let dossier_json_str = serde_json::to_string(&dos_resp["blind_dossier"]).unwrap();
    let lower_dos = dossier_json_str.to_ascii_lowercase();
    assert!(
        !lower_dos.contains("qwen"),
        "blind dossier leaked author model 'qwen': {dossier_json_str}"
    );
    assert!(
        !lower_dos.contains("claude"),
        "blind dossier leaked author model 'claude': {dossier_json_str}"
    );
    assert!(
        !lower_dos.contains("verified correct code"),
        "blind dossier leaked code comment: {dossier_json_str}"
    );
    assert_eq!(
        dos_resp["blind_dossier"]["pass1"]["slot_1"]["proposition"],
        dos_resp["blind_dossier"]["pass2"]["slot_2"]["proposition"],
        "pass2 must invert pass1 slots"
    );
    let token = dos_resp["blind_dossier"]["dossier_token"]
        .as_str()
        .unwrap()
        .to_string();

    // 4a. Inconsistent verdict (position bias: SLOT_1 in both passes) -> rejected
    let biased = call_mcp_tool(
        &http,
        &mcp_url,
        4,
        "truth_adjudicate",
        serde_json::json!({
            "op": "verdict",
            "dossier_token": token,
            "pass1_choice": "SLOT_1",
            "pass2_choice": "SLOT_1",
            "judge_model": "google/gemini-2.5-pro"
        }),
    )
    .await;
    assert_eq!(biased["verdict"]["outcome"], "REJECTED_POSITION_BIAS");
    assert!(biased.get("fact").is_none());

    // 4b. Same-family judge -> rejected
    let same_fam = call_mcp_tool(
        &http,
        &mcp_url,
        5,
        "truth_adjudicate",
        serde_json::json!({
            "op": "verdict",
            "dossier_token": token,
            "pass1_choice": "SLOT_1",
            "pass2_choice": "SLOT_2",
            "judge_model": "claude-opus-4"
        }),
    )
    .await;
    assert_eq!(same_fam["verdict"]["outcome"], "REJECTED_SAME_FAMILY");

    // 4c. Consistent third-family judge (gemini-2.5-pro) -> CONSENSUS_SUPPORTED (Tier 1, never VERIFIED_TRUE)
    let consistent = call_mcp_tool(
        &http,
        &mcp_url,
        6,
        "truth_adjudicate",
        serde_json::json!({
            "op": "verdict",
            "dossier_token": token,
            "pass1_choice": "SLOT_1",
            "pass2_choice": "SLOT_2",
            "judge_model": "google/gemini-2.5-pro"
        }),
    )
    .await;
    assert_eq!(consistent["verdict"]["outcome"], "CONSENSUS_WINNER");
    assert_eq!(consistent["verdict"]["swap_consistent"], true);
    assert_eq!(
        consistent["fact"]["adjudication_state"],
        "CONSENSUS_SUPPORTED"
    );
    assert_eq!(consistent["fact"]["evidence_tier"], 1);
    assert_eq!(
        consistent["fact"]["truth_status"], "CLAIMED",
        "Tier 1 consensus must never overwrite v1 VERIFIED_TRUE"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn truth_v2_b8_4_fk_integrity_and_cleanup_cascades(pool: PgPool) {
    let proj = "b8-4-fk";
    sqlx::query("INSERT INTO projects (project, title) VALUES ($1, $1) ON CONFLICT DO NOTHING")
        .bind(proj)
        .execute(&pool)
        .await
        .unwrap();

    let src = "fn fk_check() {}";
    store::upsert_memory_blocks(
        &pool,
        &[NewMemoryBlock {
            mem_id: "mem:b8_4_blk".to_string(),
            project: proj.to_string(),
            session_id: None,
            source_kind: "read".to_string(),
            path: "src/fk.rs".to_string(),
            symbol: String::new(),
            line_start: 1,
            line_end: 1,
            raw_content: src.to_string(),
            folded_summary: "fk".to_string(),
            content_sha256: hex::decode(FoldedBlock::content_hash(src)).unwrap_or_default(),
            embedding: None,
            priority: 1.0,
        }],
    )
    .await
    .unwrap();

    let cfg = Config {
        project: proj.to_string(),
        embed_enabled: false,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let gw_srv = gw.clone();
    tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw_srv))
            .await
            .unwrap();
    });

    let http = reqwest::Client::new();

    // Create 2 facts in a cluster + attack edge + dossier + witness
    let p1 = gw
        .truth_adjudicate(sfoltire_gateway::db::truth::TruthAdjudicateRequest {
            op: "propose".to_string(),
            project: Some(proj.to_string()),
            proposition: Some("fk_check in src/fk.rs runs safely".to_string()),
            polarity: Some("AFFIRMS".to_string()),
            author_model: Some("qwen4".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let f1_id = p1.fact.unwrap().id;

    let p2 = gw
        .truth_adjudicate(sfoltire_gateway::db::truth::TruthAdjudicateRequest {
            op: "challenge".to_string(),
            project: Some(proj.to_string()),
            fact_id: Some(f1_id),
            stance: Some("REFUTES".to_string()),
            proposition: Some("fk_check in src/fk.rs panics".to_string()),
            author_model: Some("claude-sonnet-4".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let f2_id = p2.fact.unwrap().id;

    let _dos = gw
        .truth_adjudicate(sfoltire_gateway::db::truth::TruthAdjudicateRequest {
            op: "dossier".to_string(),
            project: Some(proj.to_string()),
            fact_id: Some(f1_id),
            ..Default::default()
        })
        .await
        .unwrap();

    let _wit = gw
        .truth_adjudicate(sfoltire_gateway::db::truth::TruthAdjudicateRequest {
            op: "witness".to_string(),
            project: Some(proj.to_string()),
            fact_id: Some(f1_id),
            witness_ref: Some("mem:b8_4_blk".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();

    // 1. DELETE /v1/truth/{id} enforces force=true on active Tier >= 2 VERIFIED_TRUE
    //    and soft-revokes cleanly without FK 23503.
    let del_refused = http
        .delete(format!("http://{addr}/v1/truth/{f1_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_refused.status(), 409);

    let del_resp = http
        .delete(format!(
            "http://{addr}/v1/truth/{f1_id}?force=true&actor=test-fk&reason=cleanup"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), 200);
    let del_resp2 = http
        .delete(format!("http://{addr}/v1/truth/{f2_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp2.status(), 200);

    // 2. Re-seed and test clear_project
    let _ = gw
        .truth_adjudicate(sfoltire_gateway::db::truth::TruthAdjudicateRequest {
            op: "propose".to_string(),
            project: Some(proj.to_string()),
            proposition: Some("cleanup test claim A".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    store::clear_project(&pool, proj).await.unwrap();
    let cluster_cnt: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::bigint FROM truth_topic_clusters WHERE project = $1")
            .bind(proj)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(cluster_cnt, 0);

    // 3. Re-seed and test delete_project_cascade
    let _ = gw
        .truth_adjudicate(sfoltire_gateway::db::truth::TruthAdjudicateRequest {
            op: "propose".to_string(),
            project: Some(proj.to_string()),
            proposition: Some("cleanup test claim B".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(store::delete_project_cascade(&pool, proj).await.unwrap());

    // 4. Test reset_all_tables
    store::reset_all_tables(&pool).await.unwrap();
    for table in [
        "truth_adjudications",
        "truth_witnesses",
        "truth_edges",
        "truth_facts",
        "truth_topic_clusters",
    ] {
        let cnt: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*)::bigint FROM {table}"))
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(cnt, 0, "{table} must be empty after reset_all_tables");
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn anthropic_messages_end_to_end_refold_blackboard_streaming_count_tokens_and_x_api_key_isolation(
    pool: PgPool,
) {
    let upstream_mock = MockServer::start().await;

    let non_stream_reply = serde_json::json!({
        "id": "chatcmpl-anth-1",
        "object": "chat.completion",
        "created": 1700000000,
        "model": "qwen4-local",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "reasoning_content": "checking blackboard rule",
                "content": "Verified rustls-only policy."
            },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 900,
            "completion_tokens": 42,
            "prompt_tokens_details": { "cached_tokens": 600 }
        }
    });

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({ "stream": false }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(non_stream_reply))
        .mount(&upstream_mock)
        .await;

    let sse_body = concat!(
        "data: {\"id\":\"chatcmpl-anth-s1\",\"model\":\"qwen4-local\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"<think>plan</think>Streamed ok\"}}]}\n\n",
        "data: {\"id\":\"chatcmpl-anth-s1\",\"model\":\"qwen4-local\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":500,\"completion_tokens\":12,\"prompt_tokens_details\":{\"cached_tokens\":300}}}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({ "stream": true }),
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&upstream_mock)
        .await;

    sqlx::query(
        "INSERT INTO projects (project, title) VALUES ('anth_proj', 'anth_proj') ON CONFLICT DO NOTHING",
    )
    .execute(&pool)
    .await
    .unwrap();

    let cfg = Config {
        project: "default".to_string(),
        embed_enabled: false,
        api_token: Some("secret-gw-token".to_string()),
        upstream_url: format!("{}/v1", upstream_mock.uri()),
        upstream_max_ctx: Some(131_072),
        refold: sfoltire_core::RefoldConfig {
            max_inline_chars: 120,
            keep_recent: 0,
            stride: 1,
            coordinated_epoch: false,
            query_guard: false,
            activate_pct: 0.0,
            target_low_pct: 0.0,
            ..sfoltire_core::RefoldConfig::default()
        },
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    gw.report_fact(sfoltire_gateway::db::models::NewFact {
        project: "anth_proj".to_string(),
        subject: "pin:arch".to_string(),
        predicate: "tls_policy".to_string(),
        value_json: serde_json::json!("rustls-only-zero-openssl"),
        truth_status: "VERIFIED_TRUE".to_string(),
        confidence: 1.0,
        evidence_ref: "AGENTS.md:2".to_string(),
        ..Default::default()
    })
    .await
    .unwrap();

    let addr = spawn_router(gw).await;
    let client = reqwest::Client::new();

    // 1. Missing auth -> 401
    let unauth = client
        .post(format!("{addr}/p/anth_proj/v1/messages"))
        .json(&serde_json::json!({
            "model": "claude-sonnet-4",
            "max_tokens": 128,
            "messages": [{"role": "user", "content": "hi"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);

    // 2. Authenticated with `x-api-key` -> non-streaming + ReFold + Blackboard + DB persistence
    let big_tool_output = "LOG_LINE_REPEAT_0123456789\n".repeat(120);
    let session_uuid = uuid::Uuid::new_v4().to_string();
    let resp = client
        .post(format!("{addr}/p/anth_proj/v1/messages"))
        .header("x-api-key", "secret-gw-token")
        .json(&serde_json::json!({
            "model": "claude-sonnet-4",
            "max_tokens": 256,
            "metadata": { "user_id": session_uuid },
            "system": "You are a Rust auditor.",
            "messages": [
                {
                    "role": "assistant",
                    "content": [
                        { "type": "tool_use", "id": "toolu_old", "name": "read_log", "input": { "file": "run.log" } }
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        { "type": "tool_result", "tool_use_id": "toolu_old", "content": big_tool_output }
                    ]
                },
                { "role": "assistant", "content": "Got the log." },
                { "role": "user", "content": "What is our TLS policy?" }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(body["type"], "message");
    assert_eq!(body["stop_reason"], "end_turn");
    assert_eq!(body["usage"]["input_tokens"], 300);
    assert_eq!(body["usage"]["cache_read_input_tokens"], 600);
    assert_eq!(body["usage"]["output_tokens"], 42);
    assert_eq!(body["content"][0]["type"], "thinking");
    assert_eq!(body["content"][1]["type"], "text");
    assert_eq!(body["content"][1]["text"], "Verified rustls-only policy.");

    // Verify SFOLTIRE_API_TOKEN NEVER reached upstream via x-api-key or Authorization (including `/v1/models` catalog probes)
    let received = upstream_mock.received_requests().await.unwrap();
    for req in &received {
        assert!(
            !req.headers.contains_key("x-api-key"),
            "x-api-key must never be forwarded upstream"
        );
        assert!(
            !req.headers.contains_key("authorization"),
            "SFOLTIRE_API_TOKEN must never leak via Authorization"
        );
    }
    let chat_received: Vec<_> = received
        .iter()
        .filter(|r| r.url.path() == "/v1/chat/completions")
        .collect();
    assert_eq!(chat_received.len(), 1);
    let req0 = chat_received[0];
    let req0_body_str = String::from_utf8_lossy(&req0.body);
    assert!(
        req0_body_str.contains("rustls-only-zero-openssl"),
        "Blackboard pin:* fact must be injected into upstream prompt"
    );

    // Verify ReFold created at least one memory_block and session/messages persisted in Postgres
    let block_cnt: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM memory_blocks WHERE project = 'anth_proj'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        block_cnt >= 1,
        "ReFold should fold large tool_result into memory_blocks"
    );
    let msg_cnt: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::bigint FROM messages WHERE session_id = $1::uuid")
            .bind(&session_uuid)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(msg_cnt >= 1, "assistant turn must be persisted in Postgres");

    // 3. Streaming SSE `/v1/messages` with `x-api-key`
    let sse_resp = client
        .post(format!("{addr}/v1/messages"))
        .header("x-api-key", "secret-gw-token")
        .json(&serde_json::json!({
            "model": "claude-sonnet-4",
            "max_tokens": 128,
            "stream": true,
            "messages": [{"role": "user", "content": "stream please"}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), 200);
    let sse_text = sse_resp.text().await.unwrap();
    assert!(sse_text.contains("event: message_start"));
    assert!(sse_text.contains("event: content_block_start"));
    assert!(sse_text.contains("\"thinking\":\"plan\""));
    assert!(sse_text.contains("\"text\":\"Streamed ok\""));
    assert!(sse_text.contains("\"stop_reason\":\"end_turn\""));
    assert!(sse_text.contains("event: message_stop"));

    // 4. Deterministic offline `/v1/messages/count_tokens`
    let cnt_resp = client
        .post(format!("{addr}/v1/messages/count_tokens"))
        .header("x-api-key", "secret-gw-token")
        .json(&serde_json::json!({
            "model": "claude-sonnet-4",
            "system": "Be helpful.",
            "messages": [{"role": "user", "content": "Count these tokens deterministically."}]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cnt_resp.status(), 200);
    let cnt_body: serde_json::Value = cnt_resp.json().await.unwrap();
    assert!(cnt_body["input_tokens"].as_u64().unwrap_or(0) > 0);
}

#[sqlx::test(migrations = "../../migrations")]
async fn openai_responses_end_to_end_scoped_streaming_tools_previous_id_and_incomplete(
    pool: PgPool,
) {
    let default_mock = MockServer::start().await;
    let cloud_mock = MockServer::start().await;

    // Cloud turn 1: returns a function_call
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({ "stream": false }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "chatcmpl-resp-1",
            "model": "cloud-coder",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "",
                    "tool_calls": [{
                        "id": "call_status_1",
                        "type": "function",
                        "function": {
                            "name": "git_status",
                            "arguments": "{\"short\":true}"
                        }
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": { "prompt_tokens": 120, "completion_tokens": 18 }
        })))
        .up_to_n_times(1)
        .mount(&cloud_mock)
        .await;

    // Cloud turn 2 (with previous_response_id + function_call_output): returns final text
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({ "stream": false }),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "chatcmpl-resp-2",
            "model": "cloud-coder",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "Working tree is clean."
                },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 180, "completion_tokens": 9 }
        })))
        .mount(&cloud_mock)
        .await;

    // Default upstream streaming: truncated by `finish_reason: "length"` -> must emit `response.incomplete`
    let trunc_sse = concat!(
        "data: {\"id\":\"chatcmpl-trunc\",\"model\":\"local-qwen\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Partial out\"}}]}\n\n",
        "data: {\"id\":\"chatcmpl-trunc\",\"model\":\"local-qwen\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"length\"}],\"usage\":{\"prompt_tokens\":90,\"completion_tokens\":10}}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({ "stream": true }),
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(trunc_sse),
        )
        .mount(&default_mock)
        .await;

    sqlx::query(
        "INSERT INTO projects (project, title) VALUES ('resp_proj', 'resp_proj') ON CONFLICT DO NOTHING",
    )
    .execute(&pool)
    .await
    .unwrap();

    let mut upstreams = std::collections::BTreeMap::new();
    upstreams.insert(
        "cloud".to_string(),
        sfoltire_gateway::config::UpstreamProfile {
            alias: "cloud".to_string(),
            base_url: format!("{}/v1", cloud_mock.uri()),
            api_key_env: None,
            api_key: None,
            max_ctx: Some(128_000),
            thinking_toggle_mode: None,
            reasoning_effort_map: None,
            default_model: Some("cloud-coder".to_string()),
            suppress_default_env: false,
        },
    );

    let cfg = Config {
        project: "default".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", default_mock.uri()),
        upstream_max_ctx: Some(131_072),
        upstreams,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let addr = spawn_router(gw).await;
    let client = reqwest::Client::new();

    // 1. Turn 1 on `/p/resp_proj/u/cloud/v1/responses` -> function_call
    let r1 = client
        .post(format!("{addr}/p/resp_proj/u/cloud/v1/responses"))
        .json(&serde_json::json!({
            "model": "cloud-coder",
            "instructions": "Use git_status.",
            "tools": [{
                "type": "function",
                "name": "git_status",
                "description": "Show git status",
                "parameters": {
                    "type": "object",
                    "properties": { "short": { "type": "boolean" } },
                    "required": ["short"]
                }
            }],
            "input": "Check git status"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 200);
    let b1: serde_json::Value = r1.json().await.unwrap();
    assert_eq!(b1["object"], "response");
    assert_eq!(b1["status"], "completed");
    let resp_id = b1["id"].as_str().unwrap().to_string();
    assert!(resp_id.starts_with("resp_"));
    assert_eq!(b1["output"][0]["type"], "function_call");
    assert_eq!(b1["output"][0]["call_id"], "call_status_1");
    assert_eq!(b1["output"][0]["name"], "git_status");

    // 2. Turn 2 chaining `previous_response_id` + `function_call_output`
    let r2 = client
        .post(format!("{addr}/p/resp_proj/u/cloud/v1/responses"))
        .json(&serde_json::json!({
            "model": "cloud-coder",
            "previous_response_id": resp_id,
            "input": [{
                "type": "function_call_output",
                "call_id": "call_status_1",
                "output": "nothing to commit"
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 200);
    let b2: serde_json::Value = r2.json().await.unwrap();
    assert_eq!(b2["status"], "completed");
    assert_eq!(b2["output"][0]["type"], "message");
    assert_eq!(
        b2["output"][0]["content"][0]["text"],
        "Working tree is clean."
    );

    // Verify cloud turn 2 received chained history: system -> user -> assistant(tool_calls) -> tool
    let cloud_all = cloud_mock.received_requests().await.unwrap();
    let cloud_reqs: Vec<_> = cloud_all
        .iter()
        .filter(|r| r.url.path() == "/v1/chat/completions")
        .collect();
    assert_eq!(cloud_reqs.len(), 2);
    let req2_json: serde_json::Value = serde_json::from_slice(&cloud_reqs[1].body).unwrap();
    let roles: Vec<&str> = req2_json["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m.get("role").and_then(serde_json::Value::as_str))
        .collect();
    assert!(
        roles.windows(3).any(|w| w == ["user", "assistant", "tool"]),
        "chained previous_response_id must preserve user -> assistant -> tool sequence, got {roles:?}"
    );

    // 3. Streaming SSE `/v1/responses` truncated by `length` -> `response.incomplete` (never completed)
    let r3 = client
        .post(format!("{addr}/v1/responses"))
        .json(&serde_json::json!({
            "model": "local-qwen",
            "stream": true,
            "input": "Write a long essay"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), 200);
    let sse_text = r3.text().await.unwrap();
    assert!(sse_text.contains("event: response.created"));
    assert!(sse_text.contains("event: response.in_progress"));
    assert!(sse_text.contains("event: response.output_text.delta"));
    assert!(sse_text.contains("event: response.incomplete"));
    assert!(sse_text.contains("max_output_tokens"));
    assert!(
        !sse_text.contains("event: response.completed"),
        "truncated stream must NEVER emit response.completed"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn truth_v2_block0_witness_file_path_stale_challenge_embeddings_and_author_floor(
    pool: PgPool,
) {
    let embed_mock = MockServer::start().await;
    let fake_vec = vec![0.01_f32; 1024];
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "object": "list",
            "data": [{ "object": "embedding", "index": 0, "embedding": fake_vec }],
            "model": "mock-embed"
        })))
        .mount(&embed_mock)
        .await;

    let proj = "truth_b0_proj";
    sqlx::query("INSERT INTO projects (project, title) VALUES ($1, $1) ON CONFLICT DO NOTHING")
        .bind(proj)
        .execute(&pool)
        .await
        .unwrap();

    // Seed a memory_block so `file:src/proxy/server.rs` resolves as a Rust-verified witness
    sqlx::query(
        r#"
        INSERT INTO memory_blocks (mem_id, project, source_kind, path, symbol, line_start, line_end, raw_content, folded_summary, content_sha256, priority)
        VALUES ('b0_file_blk', $1, 'read', 'src/proxy/server.rs', '', 1, 1, 'fn router() {}', 'fn router', 'deadbeef', 10)
        "#,
    )
    .bind(proj)
    .execute(&pool)
    .await
    .unwrap();

    let cfg = Config {
        project: proj.to_string(),
        embed_enabled: true,
        embed_url: format!("{}/v1/embeddings", embed_mock.uri()),
        embed_dim: 1024,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());

    // 1. Propose without `depends_on_paths`, attach `file:` witness -> `depends_on_paths` anchored -> `propagate_stale` marks STALE
    let p1 = gw
        .truth_adjudicate(sfoltire_gateway::db::truth::TruthAdjudicateRequest {
            op: "propose".to_string(),
            project: Some(proj.to_string()),
            proposition: Some("router mounts /v1/messages on axum".to_string()),
            author_model: Some("qwen/qwen3-coder".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let f1_id = p1.fact.as_ref().unwrap().id;

    let w1 = gw
        .truth_adjudicate(sfoltire_gateway::db::truth::TruthAdjudicateRequest {
            op: "witness".to_string(),
            project: Some(proj.to_string()),
            fact_id: Some(f1_id),
            witness_ref: Some("file:src/proxy/server.rs".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let deps_after: Vec<String> = w1
        .fact
        .as_ref()
        .unwrap()
        .depends_on_paths
        .clone()
        .unwrap_or_default();
    assert!(
        deps_after.contains(&"src/proxy/server.rs".to_string()),
        "witness.file_path must be anchored to truth_facts.depends_on_paths, got {deps_after:?}"
    );

    let stale_ids = sfoltire_gateway::db::truth::propagate_stale(
        &pool,
        proj,
        &["src/proxy/server.rs".to_string()],
    )
    .await
    .unwrap();
    assert!(stale_ids.contains(&f1_id));
    let (st, adj_st): (String, String) =
        sqlx::query_as("SELECT truth_status, adjudication_state FROM truth_facts WHERE id = $1")
            .bind(f1_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(st, "STALE");
    assert_eq!(adj_st, "STALE");

    // 1b. CONSENSUS_SUPPORTED (Tier 1, truth_status = 'CLAIMED') is also marked STALE by propagate_stale
    let cs_id: i64 = sqlx::query_scalar(
        r#"
        INSERT INTO truth_facts (
            project, subject, predicate, value_json, truth_status,
            adjudication_state, evidence_tier, depends_on_paths, evidence_type, evidence_ref
        )
        VALUES ($1, 'consensus_sub', 'rule', '"v1"'::jsonb, 'CLAIMED', 'CONSENSUS_SUPPORTED', 1, ARRAY['src/consensus.rs'], 'mcp', '')
        RETURNING id
        "#,
    )
    .bind(proj)
    .fetch_one(&pool)
    .await
    .unwrap();
    let cs_stale = sfoltire_gateway::db::truth::propagate_stale(
        &pool,
        proj,
        &["src/consensus.rs".to_string()],
    )
    .await
    .unwrap();
    assert!(cs_stale.contains(&cs_id));
    let (cs_st, cs_adj): (String, String) =
        sqlx::query_as("SELECT truth_status, adjudication_state FROM truth_facts WHERE id = $1")
            .bind(cs_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(cs_st, "STALE");
    assert_eq!(cs_adj, "STALE");

    // 2. `adjudicate_challenge` persists both `embedding` and `negation_embedding`
    let p2 = gw
        .truth_adjudicate(sfoltire_gateway::db::truth::TruthAdjudicateRequest {
            op: "propose".to_string(),
            project: Some(proj.to_string()),
            proposition: Some("cache limit is 256 entries".to_string()),
            falsifier: Some("cache limit is unlimited".to_string()),
            author_model: Some("qwen/qwen3-coder".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let f2_id = p2.fact.as_ref().unwrap().id;

    let chal = gw
        .truth_adjudicate(sfoltire_gateway::db::truth::TruthAdjudicateRequest {
            op: "challenge".to_string(),
            project: Some(proj.to_string()),
            fact_id: Some(f2_id),
            stance: Some("REFUTES".to_string()),
            proposition: Some("cache limit is 512 entries".to_string()),
            falsifier: Some("cache limit is 256 entries".to_string()),
            author_model: Some("anthropic/claude-sonnet-4".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let chal_id = chal.fact.as_ref().unwrap().id;
    let (has_emb, has_neg): (bool, bool) = sqlx::query_as(
        "SELECT embedding IS NOT NULL, negation_embedding IS NOT NULL FROM truth_facts WHERE id = $1",
    )
    .bind(chal_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(has_emb, "adjudicate_challenge must persist embedding");
    assert!(
        has_neg,
        "adjudicate_challenge must persist negation_embedding"
    );

    // 3. `verdict` with missing `author_model` on one side must be rejected (`REJECTED_SAME_FAMILY`)
    let anon = gw
        .truth_adjudicate(sfoltire_gateway::db::truth::TruthAdjudicateRequest {
            op: "propose".to_string(),
            project: Some(proj.to_string()),
            proposition: Some("anon claim alpha".to_string()),
            author_model: Some(String::new()),
            ..Default::default()
        })
        .await
        .unwrap();
    let anon_id = anon.fact.as_ref().unwrap().id;
    let _anon_chal = gw
        .truth_adjudicate(sfoltire_gateway::db::truth::TruthAdjudicateRequest {
            op: "challenge".to_string(),
            project: Some(proj.to_string()),
            fact_id: Some(anon_id),
            stance: Some("REFUTES".to_string()),
            proposition: Some("named claim beta".to_string()),
            author_model: Some("anthropic/claude-sonnet-4".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    let dos = gw
        .truth_adjudicate(sfoltire_gateway::db::truth::TruthAdjudicateRequest {
            op: "dossier".to_string(),
            project: Some(proj.to_string()),
            fact_id: Some(anon_id),
            ..Default::default()
        })
        .await
        .unwrap();
    let token = dos.blind_dossier.as_ref().unwrap().dossier_token.clone();
    let verd = gw
        .truth_adjudicate(sfoltire_gateway::db::truth::TruthAdjudicateRequest {
            op: "verdict".to_string(),
            project: Some(proj.to_string()),
            dossier_token: Some(token),
            pass1_choice: Some("SLOT_1".to_string()),
            pass2_choice: Some("SLOT_2".to_string()),
            judge_model: Some("google/gemini-2.5-pro".to_string()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(matches!(
        verd.verdict.as_ref().unwrap(),
        sfoltire_core::DualPassVerdict::RejectedSameFamily { .. }
    ));
}

#[sqlx::test(migrations = "../../migrations")]
async fn reasoning_effort_normalization_per_upstream_on_chat_and_responses(pool: PgPool) {
    let default_mock = MockServer::start().await;
    let low_mock = MockServer::start().await;
    let high_mock = MockServer::start().await;

    for (server, id, content) in [
        (&default_mock, "chatcmpl-def", "from-default"),
        (&low_mock, "chatcmpl-low", "from-low"),
        (&high_mock, "chatcmpl-high", "from-high"),
    ] {
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": id,
                "object": "chat.completion",
                "model": "qwen4",
                "choices": [{
                    "index": 0,
                    "message": { "role": "assistant", "content": content },
                    "finish_reason": "stop"
                }],
                "usage": { "prompt_tokens": 30, "completion_tokens": 5, "total_tokens": 35 }
            })))
            .mount(server)
            .await;
    }

    let mut upstreams = std::collections::BTreeMap::new();
    upstreams.insert(
        "lowmap".to_string(),
        sfoltire_gateway::config::UpstreamProfile {
            alias: "lowmap".to_string(),
            base_url: format!("{}/v1", low_mock.uri()),
            api_key_env: None,
            api_key: None,
            max_ctx: Some(131_072),
            thinking_toggle_mode: None,
            reasoning_effort_map: Some(sfoltire_gateway::config::ReasoningEffortMap::MediumToLow),
            default_model: Some("qwen4".to_string()),
            suppress_default_env: false,
        },
    );
    upstreams.insert(
        "highmap".to_string(),
        sfoltire_gateway::config::UpstreamProfile {
            alias: "highmap".to_string(),
            base_url: format!("{}/v1", high_mock.uri()),
            api_key_env: None,
            api_key: None,
            max_ctx: Some(131_072),
            thinking_toggle_mode: None,
            reasoning_effort_map: Some(sfoltire_gateway::config::ReasoningEffortMap::MediumToHigh),
            default_model: Some("qwen4".to_string()),
            suppress_default_env: false,
        },
    );

    let cfg = Config {
        project: "effort-test".to_string(),
        embed_enabled: false,
        upstream_url: format!("{}/v1", default_mock.uri()),
        upstream_max_ctx: Some(131_072),
        reasoning_effort_map: sfoltire_gateway::config::ReasoningEffortMap::Passthrough,
        upstreams,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let addr = spawn_router(gw).await;
    let client = reqwest::Client::new();

    // 1. `/v1/chat/completions` across default (passthrough), lowmap, highmap.
    for (url, expected_effort) in [
        (format!("{addr}/v1/chat/completions"), "medium"),
        (format!("{addr}/u/lowmap/v1/chat/completions"), "low"),
        (format!("{addr}/u/highmap/v1/chat/completions"), "high"),
    ] {
        let resp = client
            .post(&url)
            .json(&serde_json::json!({
                "model": "qwen4",
                "reasoning_effort": "medium",
                "messages": [{"role": "user", "content": "ping"}]
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            200,
            "chat url={url} expected={expected_effort}"
        );
    }

    // 2. `/v1/responses` across default (passthrough), lowmap, highmap.
    for (url, expected_effort) in [
        (format!("{addr}/v1/responses"), "medium"),
        (format!("{addr}/u/lowmap/v1/responses"), "low"),
        (format!("{addr}/u/highmap/v1/responses"), "high"),
    ] {
        let resp = client
            .post(&url)
            .json(&serde_json::json!({
                "model": "qwen4",
                "reasoning": { "effort": "medium" },
                "input": "ping"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            200,
            "responses url={url} expected={expected_effort}"
        );
    }

    for (server, expected) in [
        (&default_mock, "medium"),
        (&low_mock, "low"),
        (&high_mock, "high"),
    ] {
        let all_reqs = server.received_requests().await.unwrap();
        let reqs: Vec<_> = all_reqs
            .iter()
            .filter(|r| r.url.path() == "/v1/chat/completions")
            .collect();
        assert_eq!(reqs.len(), 2, "expected chat + responses for {expected}");
        for req in reqs {
            let body: serde_json::Value = serde_json::from_slice(&req.body).unwrap();
            assert_eq!(
                body["reasoning_effort"], expected,
                "upstream received unexpected reasoning_effort: {body}"
            );
        }
    }
}

#[sqlx::test(migrations = "../../migrations")]
async fn switching_embedder_bge_m3_to_harrier_invalidates_vectors_and_uses_instruct_query_only(
    pool: PgPool,
) {
    struct DeterministicEmbedResponder;
    impl Respond for DeterministicEmbedResponder {
        fn respond(&self, req: &Request) -> ResponseTemplate {
            let body: serde_json::Value =
                serde_json::from_slice(&req.body).unwrap_or_else(|_| serde_json::json!({}));
            let n = body
                .get("input")
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(1);
            let mut unit = vec![0.0f32; 1024];
            unit[0] = 1.0;
            let data: Vec<serde_json::Value> = (0..n)
                .map(|idx| serde_json::json!({ "index": idx, "embedding": unit }))
                .collect();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "object": "list",
                "data": data
            }))
        }
    }

    // 1. Start with a TEI-style BAAI/bge-m3 server.
    let bge_mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_string(""))
        .mount(&bge_mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "model_id": "BAAI/bge-m3",
            "max_input_length": 8192
        })))
        .mount(&bge_mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(DeterministicEmbedResponder)
        .mount(&bge_mock)
        .await;

    let cfg_bge = Config {
        project: "embed-switch".to_string(),
        embed_enabled: true,
        embed_url: bge_mock.uri(),
        embed_model: "auto".to_string(),
        embed_dim: 1024,
        ..Config::default()
    };
    let gw_bge = Gateway::for_tests(cfg_bge, pool.clone());
    let _ = gw_bge.reconcile_embed_space().await.expect("reconcile bge");

    // Seed a memory block + chunks, a truth_topic_cluster centroid, and a truth_fact embedding.
    let block = NewMemoryBlock {
        mem_id: "mem-switch-1".to_string(),
        project: "embed-switch".to_string(),
        source_kind: "read".to_string(),
        path: "src/auth.rs".to_string(),
        symbol: "verify_token".to_string(),
        line_start: 1,
        line_end: 1,
        raw_content: "pub fn verify_token(tok: &str) -> bool { !tok.is_empty() }".to_string(),
        folded_summary: "Bearer token auth middleware".to_string(),
        content_sha256: Sha256::digest(b"hash-switch-1").to_vec(),
        embedding: None,
        priority: 1.0,
        session_id: None,
    };
    store::upsert_memory_blocks(&pool, std::slice::from_ref(&block))
        .await
        .expect("insert block");
    let bge_client = gw_bge.embed_client().expect("bge client");
    let job = sfoltire_gateway::embed::EmbedJob::from_new_block(&block);
    sfoltire_gateway::embed::embed_batch(&pool, &bge_client, &[job])
        .await
        .expect("embed block");

    let hv = HalfVector::from_f32_slice(&{
        let mut v = vec![0.0f32; 1024];
        v[0] = 1.0;
        v
    });
    sqlx::query(
        "INSERT INTO truth_topic_clusters (project, canonical_label, centroid) VALUES ($1, $2, $3)",
    )
    .bind("embed-switch")
    .bind("auth-cluster")
    .bind(&hv)
    .execute(&pool)
    .await
    .expect("insert cluster");

    sqlx::query(
        "INSERT INTO truth_facts (project, subject, predicate, value_json, truth_status, embedding)          VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind("embed-switch")
    .bind("auth")
    .bind("mechanism")
    .bind(serde_json::json!("bearer"))
    .bind("VERIFIED_TRUE")
    .bind(&hv)
    .execute(&pool)
    .await
    .expect("insert fact");

    let chunks_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_block_chunks")
        .fetch_one(&pool)
        .await
        .unwrap();
    let blocks_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_blocks WHERE embedding IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    let facts_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM truth_facts WHERE embedding IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    let clusters_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM truth_topic_clusters WHERE centroid IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(chunks_before > 0);
    assert!(blocks_before > 0);
    assert!(facts_before > 0);
    assert!(clusters_before > 0);

    // 2. Switch to a Harrier-OSS-0.6B server. Mount /health + /info first so
    // background re-embed cannot race before we assert clean invalidation.
    let harrier_mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "model": "microsoft/harrier-oss-v1-0.6b",
            "dimensions": 1024,
            "max_tokens": 512
        })))
        .mount(&harrier_mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "model_id": "microsoft/harrier-oss-v1-0.6b",
            "max_input_length": 512
        })))
        .mount(&harrier_mock)
        .await;

    let cfg_harrier = Config {
        project: "embed-switch".to_string(),
        embed_enabled: true,
        embed_url: harrier_mock.uri(),
        embed_model: "auto".to_string(),
        embed_dim: 1024,
        ..Config::default()
    };
    let gw_harrier = Gateway::for_tests(cfg_harrier, pool.clone());
    let invalidated = gw_harrier
        .reconcile_embed_space()
        .await
        .expect("reconcile harrier");
    assert!(invalidated > 0, "expected vectors to be invalidated");

    let chunks_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_block_chunks")
        .fetch_one(&pool)
        .await
        .unwrap();
    let blocks_after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_blocks WHERE embedding IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    let facts_after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM truth_facts WHERE embedding IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    let clusters_after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM truth_topic_clusters WHERE centroid IS NOT NULL")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(chunks_after, 0);
    assert_eq!(blocks_after, 0);
    assert_eq!(facts_after, 0);
    assert_eq!(clusters_after, 0);

    let stored_sig: serde_json::Value = sqlx::query_scalar(
        "SELECT value_json FROM gateway_settings WHERE key = 'embed_space_signature'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored_sig.as_str(), Some("harrier-oss-v1-0.6b"));

    // 3. Verify InstructQueryOnly wire contract: `instruction` sent ONLY for query,
    // never for document.
    let wire_mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "model": "microsoft/harrier-oss-v1-0.6b",
            "dimensions": 1024,
            "max_tokens": 512
        })))
        .mount(&wire_mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(DeterministicEmbedResponder)
        .mount(&wire_mock)
        .await;

    let wire_cfg = Config {
        embed_url: wire_mock.uri(),
        embed_model: "auto".to_string(),
        embed_dim: 1024,
        ..Config::default()
    };
    let wire_client =
        sfoltire_gateway::embed::EmbedClient::from_config(&wire_cfg).expect("wire client");
    let _ = wire_client
        .embed_documents(&["pub fn verify_token() {}".to_string()])
        .await
        .expect("embed doc");
    let _ = wire_client
        .embed_query("find auth verification")
        .await
        .expect("embed query");

    let reqs = wire_mock.received_requests().await.unwrap();
    let embed_reqs: Vec<serde_json::Value> = reqs
        .into_iter()
        .filter(|r| r.url.path() == "/v1/embeddings")
        .map(|r| serde_json::from_slice(&r.body).unwrap())
        .collect();
    assert_eq!(embed_reqs.len(), 2);

    let doc_req = embed_reqs
        .iter()
        .find(|b| b["input_type"] == "document")
        .expect("document request");
    assert!(
        doc_req.get("instruction").is_none(),
        "document request must NOT carry instruction: {doc_req}"
    );

    let query_req = embed_reqs
        .iter()
        .find(|b| b["input_type"] == "query")
        .expect("query request");
    assert_eq!(
        query_req.get("instruction").and_then(|v| v.as_str()),
        Some(sfoltire_gateway::embed::CODE_QUERY_INSTRUCTION),
        "query request must carry CODE_QUERY_INSTRUCTION: {query_req}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn health_redacts_watch_roots_when_unauthenticated_with_api_token(pool: PgPool) {
    let cfg = Config {
        api_token: Some("secret-health-token".to_string()),
        embed_enabled: false,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool);
    gw.register_watch_root("proj-a", "/var/private/repo-a");
    let base = spawn_router(gw).await;
    let client = reqwest::Client::new();

    // 1. Unauthenticated /health succeeds (200) and omits watch_roots while preserving count.
    let unauth_resp = client
        .get(format!("{base}/health"))
        .send()
        .await
        .expect("unauth health");
    assert_eq!(unauth_resp.status(), reqwest::StatusCode::OK);
    let unauth_json: serde_json::Value = unauth_resp.json().await.unwrap();
    assert!(
        unauth_json["active_flags"].get("watch_roots").is_none(),
        "unauthenticated /health must omit watch_roots: {unauth_json}"
    );
    assert_eq!(
        unauth_json["active_flags"]["watch_roots_count"].as_u64(),
        Some(1),
        "watch_roots_count must still reflect registered roots: {unauth_json}"
    );

    // 2. Wrong token also omits watch_roots.
    let wrong_resp = client
        .get(format!("{base}/health"))
        .header("authorization", "Bearer wrong-token")
        .send()
        .await
        .expect("wrong token health");
    assert_eq!(wrong_resp.status(), reqwest::StatusCode::OK);
    let wrong_json: serde_json::Value = wrong_resp.json().await.unwrap();
    assert!(wrong_json["active_flags"].get("watch_roots").is_none());
    assert_eq!(
        wrong_json["active_flags"]["watch_roots_count"].as_u64(),
        Some(1)
    );

    // 3. Authenticated via Authorization: Bearer receives full watch_roots.
    let bearer_resp = client
        .get(format!("{base}/health"))
        .header("authorization", "Bearer secret-health-token")
        .send()
        .await
        .expect("bearer health");
    assert_eq!(bearer_resp.status(), reqwest::StatusCode::OK);
    let bearer_json: serde_json::Value = bearer_resp.json().await.unwrap();
    let bearer_roots = bearer_json["active_flags"]["watch_roots"]
        .as_array()
        .expect("watch_roots array");
    assert_eq!(bearer_roots.len(), 1);
    assert!(
        bearer_roots.iter().any(|r| {
            r.as_str()
                .map(|s| s.contains("/var/private/repo-a"))
                .unwrap_or_else(|| r.to_string().contains("/var/private/repo-a"))
        }),
        "expected registered root in bearer /health: {bearer_roots:?}"
    );
    assert_eq!(
        bearer_json["active_flags"]["watch_roots_count"].as_u64(),
        Some(1)
    );

    // 4. Authenticated via x-api-key also receives full watch_roots.
    let key_resp = client
        .get(format!("{base}/health"))
        .header("x-api-key", "secret-health-token")
        .send()
        .await
        .expect("x-api-key health");
    assert_eq!(key_resp.status(), reqwest::StatusCode::OK);
    let key_json: serde_json::Value = key_resp.json().await.unwrap();
    assert_eq!(
        key_json["active_flags"]["watch_roots"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    assert_eq!(
        key_json["active_flags"]["watch_roots_count"].as_u64(),
        Some(1)
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn list_sessions_compaction_count_ignores_non_fold_client_drops_and_filters_since_hours(
    pool: PgPool,
) {
    let project = "compaction-test";
    let recent_id = uuid::Uuid::new_v4();
    let old_id = uuid::Uuid::new_v4();

    sqlx::query("INSERT INTO sessions (id, project, model) VALUES ($1, $2, 'test-model')")
        .bind(recent_id)
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();

    // Turn 1: baseline 20k prompt tokens
    sqlx::query(
        "INSERT INTO messages (session_id, role, raw_content, prompt_tokens, pruned, folded_blocks)
         VALUES ($1, 'assistant', 'turn 1', 20000, FALSE, '[]'::jsonb)",
    )
    .bind(recent_id)
    .execute(&pool)
    .await
    .unwrap();

    // Real sfoltire fold before turn 2
    sqlx::query(
        "INSERT INTO messages (session_id, role, raw_content, pruned, folded_blocks)
         VALUES ($1, 'user', 'folded payload', TRUE, '[{\"mem_id\":\"m1\",\"saved_chars\":4000,\"original_chars\":5000}]'::jsonb)",
    )
    .bind(recent_id)
    .execute(&pool)
    .await
    .unwrap();

    // Turn 2: drop from 20k -> 12k WITH fold in interval => counts as 1 compaction
    sqlx::query(
        "INSERT INTO messages (session_id, role, raw_content, prompt_tokens, pruned, folded_blocks)
         VALUES ($1, 'assistant', 'turn 2', 12000, FALSE, '[]'::jsonb)",
    )
    .bind(recent_id)
    .execute(&pool)
    .await
    .unwrap();

    // Turn 3: grows to 18k
    sqlx::query(
        "INSERT INTO messages (session_id, role, raw_content, prompt_tokens, pruned, folded_blocks)
         VALUES ($1, 'assistant', 'turn 3', 18000, FALSE, '[]'::jsonb)",
    )
    .bind(recent_id)
    .execute(&pool)
    .await
    .unwrap();

    // Non-folded user message
    sqlx::query(
        "INSERT INTO messages (session_id, role, raw_content, pruned, folded_blocks)
         VALUES ($1, 'user', 'short side query', FALSE, '[]'::jsonb)",
    )
    .bind(recent_id)
    .execute(&pool)
    .await
    .unwrap();

    // Turn 4: large client-side drop 18k -> 6k WITHOUT any pruned/folded_blocks => must NOT count
    sqlx::query(
        "INSERT INTO messages (session_id, role, raw_content, prompt_tokens, pruned, folded_blocks)
         VALUES ($1, 'assistant', 'turn 4', 6000, FALSE, '[]'::jsonb)",
    )
    .bind(recent_id)
    .execute(&pool)
    .await
    .unwrap();

    // Old session (5 hours ago)
    sqlx::query(
        "INSERT INTO sessions (id, project, model, created_at, updated_at)
         VALUES ($1, $2, 'test-model', NOW() - INTERVAL '5 hours', NOW() - INTERVAL '5 hours')",
    )
    .bind(old_id)
    .bind(project)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO messages (session_id, role, raw_content, prompt_tokens, created_at)
         VALUES ($1, 'assistant', 'old turn', 4000, NOW() - INTERVAL '5 hours')",
    )
    .bind(old_id)
    .execute(&pool)
    .await
    .unwrap();

    let cfg = Config {
        project: project.to_string(),
        embed_enabled: false,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool);
    let base = spawn_router(gw).await;
    let client = reqwest::Client::new();

    // All sessions (no since_hours)
    let all_json: serde_json::Value = client
        .get(format!("{base}/v1/sessions?project={project}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let all_sessions = all_json["sessions"].as_array().expect("sessions array");
    assert_eq!(all_sessions.len(), 2);
    let recent_row = all_sessions
        .iter()
        .find(|s| s["id"].as_str() == Some(&recent_id.to_string()))
        .expect("recent session present");
    assert_eq!(
        recent_row["compaction_count"].as_i64(),
        Some(1),
        "only the real fold-backed drop should count toward compaction_count: {recent_row}"
    );

    // Filtered sessions (since_hours=1)
    let filtered_json: serde_json::Value = client
        .get(format!(
            "{base}/v1/sessions?project={project}&since_hours=1"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let filtered_sessions = filtered_json["sessions"]
        .as_array()
        .expect("filtered sessions array");
    assert_eq!(
        filtered_sessions.len(),
        1,
        "since_hours=1 must filter out 5h-old session: {filtered_sessions:?}"
    );
    assert_eq!(
        filtered_sessions[0]["id"].as_str(),
        Some(recent_id.to_string().as_str())
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn gc_reclaims_expired_sessions_events_and_ephemeral_blocks_while_preserving_indexed_kb_docs_and_truth_refs(
    pool: PgPool,
) {
    use chrono::{Duration, Utc};
    use sfoltire_gateway::db::gc::{run_gc_with_cutoff, GcOptions};
    use uuid::Uuid;

    let project = "gc-test-proj";
    let now = Utc::now();
    let old_ts = now - Duration::days(45);
    let recent_ts = now - Duration::days(5);
    let cutoff = now - Duration::days(30);

    // (a) Expired session (>30d) + 2 messages + ephemeral memory block tied to it + orphan ephemeral block.
    let old_session_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO sessions (id, project, model, created_at, updated_at, is_active) VALUES ($1, $2, 'test-model', $3, $3, false)",
    )
    .bind(old_session_id)
    .bind(project)
    .bind(old_ts)
    .execute(&pool)
    .await
    .unwrap();

    for i in 0..2 {
        sqlx::query(
            "INSERT INTO messages (session_id, role, raw_content, created_at) VALUES ($1, 'user', $2, $3)",
        )
        .bind(old_session_id)
        .bind(format!("old msg {i}"))
        .bind(old_ts)
        .execute(&pool)
        .await
        .unwrap();
    }

    // Ephemeral block attached to expiring session (will become session_id = NULL on session delete).
    sqlx::query(
        r#"
        INSERT INTO memory_blocks (mem_id, project, session_id, source_kind, path, raw_content, content_sha256, priority, created_at)
        VALUES ('mem-ephemeral-expiring', $1, $2, 'bash', '', 'ephemeral output', $3, 0.2, $4)
        "#,
    )
    .bind(project)
    .bind(old_session_id)
    .bind(vec![1u8; 32])
    .bind(old_ts)
    .execute(&pool)
    .await
    .unwrap();

    // Ephemeral block already orphaned (session_id IS NULL, >30d).
    sqlx::query(
        r#"
        INSERT INTO memory_blocks (mem_id, project, session_id, source_kind, path, raw_content, content_sha256, priority, created_at)
        VALUES ('mem-ephemeral-orphan', $1, NULL, 'tool', '', 'orphan tool output', $2, 0.1, $3)
        "#,
    )
    .bind(project)
    .bind(vec![2u8; 32])
    .bind(old_ts)
    .execute(&pool)
    .await
    .unwrap();

    // (b) Recent session (<30d) + 1 message + folded block ref that must keep an old block alive.
    let recent_session_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO sessions (id, project, model, created_at, updated_at, is_active, folded_mem_ids) VALUES ($1, $2, 'test-model', $3, $3, true, ARRAY['mem-folded-keep'])",
    )
    .bind(recent_session_id)
    .bind(project)
    .bind(recent_ts)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO messages (session_id, role, raw_content, created_at) VALUES ($1, 'user', 'recent msg', $2)",
    )
    .bind(recent_session_id)
    .bind(recent_ts)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        r#"
        INSERT INTO memory_blocks (mem_id, project, session_id, source_kind, path, raw_content, content_sha256, priority, created_at)
        VALUES ('mem-folded-keep', $1, NULL, 'folded', '', 'still referenced by recent session', $2, 0.2, $3)
        "#,
    )
    .bind(project)
    .bind(vec![3u8; 32])
    .bind(old_ts)
    .execute(&pool)
    .await
    .unwrap();

    // (c) Indexed file block (>30d) — MUST survive.
    sqlx::query(
        "INSERT INTO indexed_files (project, path, mtime_ns, size_bytes, content_sha256) VALUES ($1, 'src/lib.rs', 1, 42, $2)",
    )
    .bind(project)
    .bind(vec![4u8; 32])
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        r#"
        INSERT INTO memory_blocks (mem_id, project, session_id, source_kind, path, raw_content, content_sha256, priority, created_at)
        VALUES ('mem-indexed-file', $1, NULL, 'read', 'src/lib.rs', 'fn main() {}', $2, 0.5, $3)
        "#,
    )
    .bind(project)
    .bind(vec![4u8; 32])
    .bind(old_ts)
    .execute(&pool)
    .await
    .unwrap();

    // (d) Ingested KB document (source_kind='prose', path='notes/arch.md', priority=0.9, >30d) — MUST survive.
    sqlx::query(
        r#"
        INSERT INTO memory_blocks (mem_id, project, session_id, source_kind, path, raw_content, content_sha256, priority, created_at)
        VALUES ('mem-kb-doc', $1, NULL, 'prose', 'notes/arch.md', 'architecture notes', $2, 0.9, $3)
        "#,
    )
    .bind(project)
    .bind(vec![5u8; 32])
    .bind(old_ts)
    .execute(&pool)
    .await
    .unwrap();

    // (e) Old ephemeral blocks referenced by truth_facts.evidence_ref and truth_witnesses.memory_block_id — MUST survive.
    sqlx::query(
        r#"
        INSERT INTO memory_blocks (mem_id, project, session_id, source_kind, path, raw_content, content_sha256, priority, created_at)
        VALUES ('mem-truth-ref', $1, NULL, 'bash', '', 'verified evidence', $2, 0.2, $3)
        "#,
    )
    .bind(project)
    .bind(vec![6u8; 32])
    .bind(old_ts)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        r#"
        INSERT INTO memory_blocks (mem_id, project, session_id, source_kind, path, raw_content, content_sha256, priority, created_at)
        VALUES ('mem-witness-ref', $1, NULL, 'bash', '', 'witness evidence', $2, 0.2, $3)
        "#,
    )
    .bind(project)
    .bind(vec![7u8; 32])
    .bind(old_ts)
    .execute(&pool)
    .await
    .unwrap();

    let fact_id: i64 = sqlx::query_scalar(
        r#"
        INSERT INTO truth_facts (project, subject, predicate, value_json, truth_status, evidence_ref)
        VALUES ($1, 'build', 'status', '"ok"'::jsonb, 'VERIFIED_TRUE', 'mem-truth-ref')
        RETURNING id
        "#,
    )
    .bind(project)
    .fetch_one(&pool)
    .await
    .unwrap();

    // (f) session_events (old unprotected, old witness-protected, recent), failed_attempts (old resolved, old unresolved on live session, recent), semantic_map_cache (old, recent).
    let protected_event_id: i64 = sqlx::query_scalar(
        "INSERT INTO session_events (project, session_id, event_kind, created_at) VALUES ($1, NULL, 'tool_call', $2) RETURNING event_id",
    )
    .bind(project)
    .bind(old_ts)
    .fetch_one(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO session_events (project, session_id, event_kind, created_at) VALUES ($1, NULL, 'tool_call', $2)",
    )
    .bind(project)
    .bind(old_ts)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO session_events (project, session_id, event_kind, created_at) VALUES ($1, $2, 'tool_call', $3)",
    )
    .bind(project)
    .bind(recent_session_id)
    .bind(recent_ts)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        r#"
        INSERT INTO truth_witnesses (project, fact_id, witness_kind, granted_tier, source_event_id, memory_block_id)
        VALUES ($1, $2, 'EXEC_REPO_ORACLE', 2, $3, 'mem-witness-ref')
        "#,
    )
    .bind(project)
    .bind(fact_id)
    .bind(protected_event_id)
    .execute(&pool)
    .await
    .unwrap();

    // Old resolved failed_attempt -> reclaim
    sqlx::query(
        "INSERT INTO failed_attempts (project, session_id, struct_sha256, resolved_at, created_at) VALUES ($1, $2, 'sha-old-resolved', $3, $3)",
    )
    .bind(project)
    .bind(recent_session_id)
    .bind(old_ts)
    .execute(&pool)
    .await
    .unwrap();

    // Old unresolved failed_attempt on live session -> preserve
    sqlx::query(
        "INSERT INTO failed_attempts (project, session_id, struct_sha256, resolved_at, created_at) VALUES ($1, $2, 'sha-old-live', NULL, $3)",
    )
    .bind(project)
    .bind(recent_session_id)
    .bind(old_ts)
    .execute(&pool)
    .await
    .unwrap();

    // Recent failed_attempt -> preserve
    sqlx::query(
        "INSERT INTO failed_attempts (project, session_id, struct_sha256, resolved_at, created_at) VALUES ($1, NULL, 'sha-recent', $2, $2)",
    )
    .bind(project)
    .bind(recent_ts)
    .execute(&pool)
    .await
    .unwrap();

    // semantic_map_cache: 1 old, 1 recent
    sqlx::query(
        "INSERT INTO semantic_map_cache (chunk_sha256, predicate_sha256, map_model, matched, created_at) VALUES ('c-old', 'p1', 'm1', true, $1)",
    )
    .bind(old_ts)
    .execute(&pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO semantic_map_cache (chunk_sha256, predicate_sha256, map_model, matched, created_at) VALUES ('c-recent', 'p1', 'm1', true, $1)",
    )
    .bind(recent_ts)
    .execute(&pool)
    .await
    .unwrap();

    // Dry run first (project = None so semantic_map_cache is included too).
    let dry_opts = GcOptions {
        older_than: Duration::days(30),
        project: None,
        dry_run: true,
        no_vacuum: false,
    };
    let dry_report = run_gc_with_cutoff(&pool, &dry_opts, cutoff).await.unwrap();
    assert!(dry_report.dry_run);
    assert!(!dry_report.vacuumed);
    assert_eq!(dry_report.sessions_deleted, 1);
    assert_eq!(dry_report.messages_deleted, 2);
    assert_eq!(dry_report.session_events_deleted, 1);
    assert_eq!(dry_report.failed_attempts_deleted, 1);
    assert_eq!(dry_report.semantic_map_cache_deleted, 1);
    assert_eq!(dry_report.memory_blocks_deleted, 2);

    // Live run WITH VACUUM (ANALYZE) (must succeed outside tx without PG error 25001).
    let live_opts = GcOptions {
        older_than: Duration::days(30),
        project: None,
        dry_run: false,
        no_vacuum: false,
    };
    let live_report = run_gc_with_cutoff(&pool, &live_opts, cutoff).await.unwrap();
    assert!(!live_report.dry_run);
    assert!(live_report.vacuumed);
    assert_eq!(live_report.sessions_deleted, dry_report.sessions_deleted);
    assert_eq!(live_report.messages_deleted, dry_report.messages_deleted);
    assert_eq!(
        live_report.session_events_deleted,
        dry_report.session_events_deleted
    );
    assert_eq!(
        live_report.failed_attempts_deleted,
        dry_report.failed_attempts_deleted
    );
    assert_eq!(
        live_report.semantic_map_cache_deleted,
        dry_report.semantic_map_cache_deleted
    );
    assert_eq!(
        live_report.memory_blocks_deleted,
        dry_report.memory_blocks_deleted
    );

    // Verify all protected rows survived 100% intact.
    let surviving_blocks: Vec<String> =
        sqlx::query_scalar("SELECT mem_id FROM memory_blocks WHERE project = $1 ORDER BY mem_id")
            .bind(project)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        surviving_blocks,
        vec![
            "mem-folded-keep",
            "mem-indexed-file",
            "mem-kb-doc",
            "mem-truth-ref",
            "mem-witness-ref",
        ]
    );

    let surviving_sessions: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM sessions WHERE project = $1")
            .bind(project)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(surviving_sessions, vec![recent_session_id]);

    let surviving_events: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM session_events WHERE project = $1")
            .bind(project)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        surviving_events, 2,
        "witness-protected + recent event must survive"
    );

    let surviving_attempts: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM failed_attempts WHERE project = $1")
            .bind(project)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        surviving_attempts, 2,
        "live-session unresolved + recent attempt must survive"
    );

    let surviving_cache: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM semantic_map_cache")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        surviving_cache, 1,
        "recent semantic_map_cache row must survive"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn post_compaction_eoq_gate_protects_codemode_cot_and_pins_rereads(pool: PgPool) {
    let proj = "eoq-post-compact";
    let mut cfg = Config {
        project: proj.to_string(),
        embed_enabled: false,
        preserve_prefix_below_watermark: true,
        strip_reasoning: false,
        upstream_max_ctx: Some(131_072),
        ..Config::default()
    };
    cfg.refold.keep_recent = 3;
    cfg.refold.stride = 3;
    cfg.refold.activate_pct = 0.45;
    cfg.refold.target_low_pct = 0.25;
    cfg.refold.admission_crush_chars = 0;
    cfg.refold.query_guard = false;

    let gw = Gateway::for_tests(cfg, pool.clone());
    let sess = gw.ensure_session(proj, "qwen4").await.unwrap();

    // Simulate external harness compaction summary + heavy system prefix (~60K tokens > 45% watermark).
    let heavy_system = format!("system prompt + tools\n{}", "rule line;\n".repeat(9_000));
    let compaction_summary = format!(
        "[compaction summary]\n{}",
        "kept context anchor;\n".repeat(6_000)
    );
    let codemode_js = format!(
        "const res = await Promise.allSettled([\n{}]);\nreturn res;",
        "  tools.truth_query({ subject: 'fact' }),\n".repeat(110)
    );
    assert!(codemode_js.len() > 3_500);
    let truth_slice = format!(
        "// src/db/truth.rs\n{}",
        "pub async fn adjudicate_witness() -> bool { true }\n".repeat(110)
    );
    let active_cot = format!(
        "deep high-effort reasoning\n{}",
        "step check;\n".repeat(1_300)
    );
    let fake_stub = "[folded:tool 82L 5465C -> mem:7727c6d9f8000088]";

    let mut body = serde_json::json!({
        "model": "qwen4",
        "max_tokens": 32_768,
        "messages": [
            {"role": "system", "content": heavy_system},
            {"role": "user", "content": compaction_summary},
            {
                "role": "assistant",
                "reasoning_content": active_cot,
                "content": "",
                "tool_calls": [
                    {
                        "id": "tc_read_1",
                        "type": "function",
                        "function": {
                            "name": "read",
                            "arguments": "{\"path\":\"crates/sfoltire-gateway/src/db/truth.rs\"}"
                        }
                    },
                    {
                        "id": "tc_code_1",
                        "type": "function",
                        "function": {
                            "name": "codemode",
                            "arguments": serde_json::json!({"code": codemode_js}).to_string()
                        }
                    }
                ]
            },
            {"role": "tool", "tool_call_id": "tc_read_1", "content": truth_slice},
            {"role": "tool", "tool_call_id": "tc_code_1", "content": fake_stub},
            {
                "role": "assistant",
                "reasoning_content": "second recent reasoning chain",
                "content": "Checking witness constraints.",
                "tool_calls": [{
                    "id": "tc_bash_2",
                    "type": "function",
                    "function": {"name": "bash", "arguments": "{\"command\":\"echo ok\"}"}
                }]
            },
            {"role": "tool", "tool_call_id": "tc_bash_2", "content": "ok"}
        ]
    });

    let outcome = gw
        .prune_chat_request_session(&mut body, proj, Some("lanzalas a ver"), Some(&sess))
        .await
        .unwrap();

    // 1. Reclaimable mass (~2.5K tok) is far below dynamic EOQ batch (~14K tok): ZERO mid-prefix folds or CoT strips!
    assert!(
        outcome.folded.is_empty(),
        "must not fold recent reads or double-fold stubs on post-compaction baseline: {:?}",
        outcome.folded
    );
    let out_msgs = body["messages"].as_array().unwrap();
    assert_eq!(
        out_msgs[2]["reasoning_content"].as_str(),
        Some(active_cot.as_str()),
        "active CoT must stay 100% byte-identical between EOQ sweeps"
    );
    let code_args_after = out_msgs[2]["tool_calls"][1]["function"]["arguments"]
        .as_str()
        .unwrap();
    assert!(
        !code_args_after.contains("[folded:"),
        "codemode executable JS argument must never be replaced with [folded:...]"
    );
    assert_eq!(
        out_msgs[4]["content"].as_str(),
        Some(fake_stub),
        "existing [folded:...] stub must stay untouched without double-folding"
    );
    let last_tail = out_msgs.last().unwrap()["content"].as_str().unwrap();
    assert!(
        !last_tail.contains("sfoltire_archive") && !last_tail.contains("compacted"),
        "no archive tombstone should fire when zero sweep occurred: {last_tail}"
    );

    // 2. Record 2 prior fold events on truth.rs -> re-read must count as soft page-fault,
    //    elevate `effective_l_work`, keep truth.rs pinned inline, and emit `[sfoltire_reread: ...]`.
    let baseline_l_work = outcome.effective_l_work;
    for blk in ["mem:1111222233334444", "mem:5555666677778888"] {
        sfoltire_gateway::db::session_events::record_event(
            &pool,
            &sfoltire_gateway::db::session_events::NewSessionEvent {
                project: proj,
                session_id: Some(sess.id),
                turn_idx: Some(1),
                block_id: blk,
                event_kind: "fold",
                tool_name: "read",
                target_ref: "crates/sfoltire-gateway/src/db/truth.rs",
                error_sig: "",
                outcome: "Folded",
            },
        )
        .await
        .unwrap();
    }

    let mut body_reread = body.clone();
    let outcome_reread = gw
        .prune_chat_request_session(&mut body_reread, proj, Some("lanzalas a ver"), Some(&sess))
        .await
        .unwrap();
    assert!(
        outcome_reread.effective_l_work > baseline_l_work,
        "re-reading a folded path must increment soft page-faults and raise l_work ({} -> {})",
        baseline_l_work,
        outcome_reread.effective_l_work
    );
    let tail_after_reread = body_reread["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(
        tail_after_reread.contains("[sfoltire_reread: truth.rs stays pinned inline"),
        "expected loop-breaking sfoltire_reread notice in tail.step, got: {tail_after_reread}"
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn truth_v2_1_fail_closed_spans_dry_run_json_ptr_and_event_witness(pool: PgPool) {
    let proj = "truth-v21-witness";
    sqlx::query("INSERT INTO projects (project, title) VALUES ($1, $1) ON CONFLICT DO NOTHING")
        .bind(proj)
        .execute(&pool)
        .await
        .unwrap();

    // Seed a 4-line code block (L10..L13), a JSON block with unique suffix path,
    // two ambiguous `dup.rs` files, and a session block + non-error/error session events.
    let code_text = "line ten\nline eleven\nline twelve\nline thirteen";
    let json_text =
        r#"{"test4_needle_v1":{"data":{"peak_prompt_tokens":130687,"mode":"directo","ok":true}}}"#;
    let sess_text = "unique_sess_needle alpha\nunique_sess_needle beta";
    let sess = store::create_session(&pool, proj, "qwen4").await.unwrap();

    store::upsert_memory_blocks(
        &pool,
        &[
            NewMemoryBlock {
                mem_id: "mem:v21_span".to_string(),
                project: proj.to_string(),
                session_id: None,
                source_kind: "read".to_string(),
                path: "crates/demo/src/span.rs".to_string(),
                symbol: String::new(),
                line_start: 10,
                line_end: 13,
                raw_content: code_text.to_string(),
                folded_summary: "span block".to_string(),
                content_sha256: hex::decode(FoldedBlock::content_hash(code_text)).unwrap(),
                embedding: None,
                priority: 1.0,
            },
            NewMemoryBlock {
                mem_id: "mem:v21_json".to_string(),
                project: proj.to_string(),
                session_id: None,
                source_kind: "prose".to_string(),
                path: "reports/bench/unique_summary_v21.json".to_string(),
                symbol: String::new(),
                line_start: 1,
                line_end: 1,
                raw_content: json_text.to_string(),
                folded_summary: "bench json".to_string(),
                content_sha256: hex::decode(FoldedBlock::content_hash(json_text)).unwrap(),
                embedding: None,
                priority: 1.0,
            },
            NewMemoryBlock {
                mem_id: "mem:v21_dup_a".to_string(),
                project: proj.to_string(),
                session_id: None,
                source_kind: "read".to_string(),
                path: "crates/a/dup.rs".to_string(),
                symbol: String::new(),
                line_start: 1,
                line_end: 1,
                raw_content: "fn a() {}".to_string(),
                folded_summary: "dup a".to_string(),
                content_sha256: hex::decode(FoldedBlock::content_hash("fn a() {}")).unwrap(),
                embedding: None,
                priority: 1.0,
            },
            NewMemoryBlock {
                mem_id: "mem:v21_dup_b".to_string(),
                project: proj.to_string(),
                session_id: None,
                source_kind: "read".to_string(),
                path: "crates/b/dup.rs".to_string(),
                symbol: String::new(),
                line_start: 1,
                line_end: 1,
                raw_content: "fn b() {}".to_string(),
                folded_summary: "dup b".to_string(),
                content_sha256: hex::decode(FoldedBlock::content_hash("fn b() {}")).unwrap(),
                embedding: None,
                priority: 1.0,
            },
            NewMemoryBlock {
                mem_id: "mem:v21_sess".to_string(),
                project: proj.to_string(),
                session_id: Some(sess.id),
                source_kind: "bash".to_string(),
                path: String::new(),
                symbol: String::new(),
                line_start: 1,
                line_end: 2,
                raw_content: sess_text.to_string(),
                folded_summary: "sess bash".to_string(),
                content_sha256: hex::decode(FoldedBlock::content_hash(sess_text)).unwrap(),
                embedding: None,
                priority: 1.0,
            },
            NewMemoryBlock {
                mem_id: "mem:v21_doc_c1".to_string(),
                project: proj.to_string(),
                session_id: None,
                source_kind: "prose".to_string(),
                path: "docs/multichunk.md".to_string(),
                symbol: String::new(),
                line_start: 1,
                line_end: 2,
                raw_content: "doc line 1\ndoc line 2".to_string(),
                folded_summary: "doc c1".to_string(),
                content_sha256: hex::decode(FoldedBlock::content_hash("doc line 1\ndoc line 2"))
                    .unwrap(),
                embedding: None,
                priority: 1.0,
            },
            NewMemoryBlock {
                mem_id: "mem:v21_doc_c2".to_string(),
                project: proj.to_string(),
                session_id: None,
                source_kind: "prose".to_string(),
                path: "docs/multichunk.md".to_string(),
                symbol: String::new(),
                line_start: 35,
                line_end: 36,
                raw_content: "doc line 35\ndoc line 36".to_string(),
                folded_summary: "doc c2".to_string(),
                content_sha256: hex::decode(FoldedBlock::content_hash("doc line 35\ndoc line 36"))
                    .unwrap(),
                embedding: None,
                priority: 1.0,
            },
        ],
    )
    .await
    .unwrap();

    let ok_ev_id = sfoltire_gateway::db::session_events::record_event(
        &pool,
        &sfoltire_gateway::db::session_events::NewSessionEvent {
            project: proj,
            session_id: Some(sess.id),
            turn_idx: Some(1),
            block_id: "mem:v21_span",
            event_kind: "tool_call",
            tool_name: "cargo_test",
            target_ref: "crates/demo/src/span.rs",
            error_sig: "",
            outcome: "passed",
        },
    )
    .await
    .unwrap();
    let err_ev_id = sfoltire_gateway::db::session_events::record_event(
        &pool,
        &sfoltire_gateway::db::session_events::NewSessionEvent {
            project: proj,
            session_id: Some(sess.id),
            turn_idx: Some(2),
            block_id: "mem:v21_span",
            event_kind: "tool_error",
            tool_name: "cargo_test",
            target_ref: "crates/demo/src/span.rs",
            error_sig: "E0425",
            outcome: "failed",
        },
    )
    .await
    .unwrap();

    let cfg = Config {
        project: proj.to_string(),
        embed_enabled: false,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });
    let http = reqwest::Client::new();
    let mcp_url = format!("http://{addr}/p/{proj}/mcp");

    // 1. Out-of-bounds span in `dry_run` returns valid=false + available_line_range with 0 DB writes
    let bad_dry = call_mcp_tool(
        &http,
        &mcp_url,
        1,
        "truth_adjudicate",
        serde_json::json!({
            "op": "dry_run",
            "witness_ref": "mem:v21_span#L900-L950"
        }),
    )
    .await;
    assert_eq!(bad_dry["dry_run"]["valid"], false);
    assert_eq!(
        bad_dry["dry_run"]["available_line_range"],
        serde_json::json!([10, 13])
    );
    assert!(bad_dry["dry_run"]["error"]
        .as_str()
        .is_some_and(|s| s.contains("L900-L950") && s.contains("L10-L13")));

    // 2. Out-of-bounds citation fails closed (HTTP 400) on `op = "propose"`
    let bad_prop = http
        .post(format!("http://{addr}/p/{proj}/v1/truth/adjudicate"))
        .json(&serde_json::json!({
            "op": "propose",
            "proposition": "span check",
            "citations": ["mem:v21_span#L900-L950"],
            "author_agent": "opencode",
            "author_model": "qwen4"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_prop.status(), 400);

    // 3. Valid `dry_run` probes: mem span, unique file suffix + #json ptr (num/str/bool),
    //    count_exact@session_blocks, and event:<event_id>
    for wref in [
        "mem:v21_span#L11-L12".to_string(),
        "file:docs/multichunk.md#L1-L2".to_string(),
        "file:docs/multichunk.md#L35-L36".to_string(),
        "file:bench/unique_summary_v21.json#json:/test4_needle_v1/data/peak_prompt_tokens=130687"
            .to_string(),
        "file:unique_summary_v21.json#json:/test4_needle_v1/data/mode=directo".to_string(),
        "file:unique_summary_v21.json#json:/test4_needle_v1/data/ok=true".to_string(),
        "count_exact:literal@session_blocks:unique_sess_needle:2".to_string(),
        format!("event:{ok_ev_id}"),
    ] {
        let ok_dry = call_mcp_tool(
            &http,
            &mcp_url,
            2,
            "truth_adjudicate",
            serde_json::json!({ "op": "dry_run", "witness_ref": wref }),
        )
        .await;
        assert_eq!(
            ok_dry["dry_run"]["valid"], true,
            "expected dry_run valid=true for {wref}, got: {ok_dry}"
        );
        assert!(ok_dry["dry_run"]["content_sha256"]
            .as_str()
            .is_some_and(|s| s.len() == 64));
    }

    let bad_multichunk = call_mcp_tool(
        &http,
        &mcp_url,
        2,
        "truth_adjudicate",
        serde_json::json!({
            "op": "dry_run",
            "witness_ref": "file:docs/multichunk.md#L100-L105"
        }),
    )
    .await;
    assert_eq!(bad_multichunk["dry_run"]["valid"], false);

    // 4. Ambiguous file suffix, wrong JSON value, and error event fail closed in `dry_run`
    let amb_dry = call_mcp_tool(
        &http,
        &mcp_url,
        3,
        "truth_adjudicate",
        serde_json::json!({ "op": "dry_run", "witness_ref": "file:dup.rs" }),
    )
    .await;
    assert_eq!(amb_dry["dry_run"]["valid"], false);
    assert!(amb_dry["dry_run"]["error"]
        .as_str()
        .is_some_and(|s| s.contains("ambiguous")));

    let mismatch_json = call_mcp_tool(
        &http,
        &mcp_url,
        4,
        "truth_adjudicate",
        serde_json::json!({
            "op": "dry_run",
            "witness_ref": "mem:v21_json#json:/test4_needle_v1/data/peak_prompt_tokens=999999"
        }),
    )
    .await;
    assert_eq!(mismatch_json["dry_run"]["valid"], false);
    assert!(mismatch_json["dry_run"]["error"]
        .as_str()
        .is_some_and(|s| s.contains("130687") && s.contains("999999")));

    let err_ev_dry = call_mcp_tool(
        &http,
        &mcp_url,
        5,
        "truth_adjudicate",
        serde_json::json!({ "op": "dry_run", "witness_ref": format!("event:{err_ev_id}") }),
    )
    .await;
    assert_eq!(err_ev_dry["dry_run"]["valid"], false);

    // Confirm zero rows written by any `dry_run` call
    let fact_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::bigint FROM truth_facts WHERE project = $1")
            .bind(proj)
            .fetch_one(&pool)
            .await
            .unwrap();
    let wit_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::bigint FROM truth_witnesses WHERE project = $1")
            .bind(proj)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(fact_count, 0);
    assert_eq!(wit_count, 0);

    // 5. Bad span fails closed (HTTP 400) on `op = "witness"`
    let prop_ok: serde_json::Value = http
        .post(format!("http://{addr}/p/{proj}/v1/truth/adjudicate"))
        .json(&serde_json::json!({
            "op": "propose",
            "subject": "span_target",
            "predicate": "lines",
            "proposition": "span.rs contains line eleven and twelve",
            "author_agent": "opencode",
            "author_model": "qwen4"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let target_id = prop_ok["fact"]["id"].as_i64().unwrap();
    let bad_wit = http
        .post(format!("http://{addr}/p/{proj}/v1/truth/adjudicate"))
        .json(&serde_json::json!({
            "op": "witness",
            "fact_id": target_id,
            "witness_ref": "mem:v21_span#L900-L950"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_wit.status(), 400);

    // 6. Prose `evidence_ref` in MCP `report_fact` downgrades VERIFIED_TRUE -> CLAIMED,
    //    clamps confidence <= 0.50, and persists `downgrade_reason`
    let prose_rep = call_mcp_tool(
        &http,
        &mcp_url,
        6,
        "report_fact",
        serde_json::json!({
            "subject": "prose_test",
            "predicate": "note",
            "value": "looks fast",
            "truth_status": "VERIFIED_TRUE",
            "confidence": 0.99,
            "evidence_ref": "observed during manual inspection",
            "author_agent": "pi",
            "author_model": "claude-sonnet-4"
        }),
    )
    .await;
    assert_eq!(prose_rep["downgraded_to_claimed"], true);
    assert_eq!(prose_rep["fact"]["truth_status"], "CLAIMED");
    assert!(prose_rep["fact"]["confidence"].as_f64().unwrap() <= 0.50);
    assert!(prose_rep["fact"]["downgrade_reason"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));

    srv.abort();
}

#[sqlx::test(migrations = "../../migrations")]
async fn truth_v2_1_soft_revoke_detail_qualifies_scope_and_blackboard_stats(pool: PgPool) {
    let proj = "truth-v21-audit";
    sqlx::query("INSERT INTO projects (project, title) VALUES ($1, $1) ON CONFLICT DO NOTHING")
        .bind(proj)
        .execute(&pool)
        .await
        .unwrap();

    let raw = "pub const PEAK_TOKENS: usize = 130687;\npub const CACHE_OK: bool = true;";
    store::upsert_memory_blocks(
        &pool,
        &[NewMemoryBlock {
            mem_id: "mem:v21_audit_src".to_string(),
            project: proj.to_string(),
            session_id: None,
            source_kind: "read".to_string(),
            path: "crates/demo/src/cfg.rs".to_string(),
            symbol: String::new(),
            line_start: 1,
            line_end: 2,
            raw_content: raw.to_string(),
            folded_summary: "cfg".to_string(),
            content_sha256: hex::decode(FoldedBlock::content_hash(raw)).unwrap(),
            embedding: None,
            priority: 1.0,
        }],
    )
    .await
    .unwrap();

    let cfg = Config {
        project: proj.to_string(),
        embed_enabled: false,
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        axum::serve(listener, sfoltire_gateway::proxy::router(gw))
            .await
            .unwrap();
    });
    let http = reqwest::Client::new();

    // 1. Propose fact (opencode / qwen4) and witness it from a DIFFERENT agent (auditor / gemini)
    let p1: serde_json::Value = http
        .post(format!("http://{addr}/p/{proj}/v1/truth/adjudicate"))
        .json(&serde_json::json!({
            "op": "propose",
            "subject": "peak_cfg",
            "predicate": "tokens",
            "proposition": "PEAK_TOKENS is 130687",
            "author_agent": "opencode",
            "author_model": "qwen4"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let f1_id = p1["fact"]["id"].as_i64().unwrap();
    assert!((p1["fact"]["confidence"].as_f64().unwrap() - 0.40).abs() < 0.01);

    let w1: serde_json::Value = http
        .post(format!("http://{addr}/p/{proj}/v1/truth/adjudicate"))
        .json(&serde_json::json!({
            "op": "witness",
            "fact_id": f1_id,
            "witness_ref": "mem:v21_audit_src#L1-L1",
            "entailment_claim": "Line 1 literally defines PEAK_TOKENS = 130687",
            "author_agent": "auditor",
            "author_model": "gemini-2.5-pro"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(w1["fact"]["evidence_tier"], 3);
    assert_eq!(w1["witness"]["asserted_by_agent"], "auditor");
    assert!(w1["witness"]["verified_excerpt"]
        .as_str()
        .is_some_and(|s| s.contains("130687")));

    // 2. QUALIFIES_SCOPE challenge emits explanatory `note` and surfaces in `truth_query.scope_qualifications`
    let q_resp: serde_json::Value = http
        .post(format!("http://{addr}/p/{proj}/v1/truth/adjudicate"))
        .json(&serde_json::json!({
            "op": "challenge",
            "fact_id": f1_id,
            "stance": "QUALIFIES_SCOPE",
            "scope": { "backend": "tabbyapi" },
            "proposition": "PEAK_TOKENS is 130687 only under tabbyapi backend",
            "author_agent": "pi",
            "author_model": "claude-sonnet-4"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(q_resp["note"]
        .as_str()
        .is_some_and(|s| s.contains("QUALIFIES_SCOPE") && s.contains("REFUTES")));

    let tq: serde_json::Value = http
        .get(format!("http://{addr}/p/{proj}/v1/truth?subject=peak_cfg"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tq["scope_qualifications"].as_array().unwrap().len(), 1);
    assert!(tq["current_selection_rule"]
        .as_str()
        .is_some_and(|s| s.contains("VERIFIED_TRUE > FALSIFIED")));

    // 3. Separate CONTESTED cluster for blackboard_stats
    let c1: serde_json::Value = http
        .post(format!("http://{addr}/p/{proj}/v1/truth/adjudicate"))
        .json(&serde_json::json!({
            "op": "propose",
            "subject": "disputed_flag",
            "predicate": "enabled",
            "proposition": "disputed_flag is enabled",
            "author_agent": "agent_x",
            "author_model": "qwen4"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let c1_id = c1["fact"]["id"].as_i64().unwrap();
    let _c2: serde_json::Value = http
        .post(format!("http://{addr}/p/{proj}/v1/truth/adjudicate"))
        .json(&serde_json::json!({
            "op": "challenge",
            "fact_id": c1_id,
            "stance": "REFUTES",
            "proposition": "disputed_flag is disabled",
            "author_agent": "agent_y",
            "author_model": "claude-sonnet-4"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // 4. `blackboard_stats` counts contested, agents (including witness asserter), and cross_agent_resolutions
    let bb: serde_json::Value = http
        .get(format!("http://{addr}/p/{proj}/v1/blackboard"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bb["contested"], 2);
    assert_eq!(bb["verified_true"], 1);
    assert!(bb["distinct_agents"].as_i64().unwrap() >= 5);
    assert!(bb["cross_agent_resolutions"].as_i64().unwrap() >= 2);

    // 5. `DELETE /v1/truth/{f1_id}` refuses Tier 3 without force=true, soft-revokes with force=true
    let denied = http
        .delete(format!("http://{addr}/p/{proj}/v1/truth/{f1_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), 409);

    let rev_ok: serde_json::Value = http
        .delete(format!(
            "http://{addr}/p/{proj}/v1/truth/{f1_id}?force=true&actor=auditor&reason=test_cleanup"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rev_ok["revoked"], true);
    assert_eq!(rev_ok["revoked_by"], "auditor");
    assert_eq!(rev_ok["revoked_reason"], "test_cleanup");

    // Hidden by default, visible with include_revoked=true
    let list_def: serde_json::Value = http
        .get(format!("http://{addr}/p/{proj}/v1/truth"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!list_def["facts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["id"] == f1_id));

    let list_all: serde_json::Value = http
        .get(format!(
            "http://{addr}/p/{proj}/v1/truth?include_revoked=true"
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(list_all["facts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["id"] == f1_id && f["revoked_by"] == "auditor"));

    // 6. `GET /v1/truth/{f1_id}/detail` returns full witnesses, edges, and revocation metadata
    let detail: serde_json::Value = http
        .get(format!("http://{addr}/p/{proj}/v1/truth/{f1_id}/detail"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["fact"]["revoked_by"], "auditor");
    assert_eq!(detail["fact"]["revoked_reason"], "test_cleanup");
    assert!(detail["fact"]["invalidated_at"].is_string());
    assert_eq!(detail["witnesses"].as_array().unwrap().len(), 1);
    assert_eq!(
        detail["witnesses"][0]["entailment_claim"],
        "Line 1 literally defines PEAK_TOKENS = 130687"
    );
    assert_eq!(detail["edges"].as_array().unwrap().len(), 1);
    assert_eq!(detail["edges"][0]["edge_kind"], "QUALIFIES_SCOPE");
    assert!(detail["edges"][0]["invalidated_at"].is_string());
    assert!(detail["topic_label"].is_string());

    srv.abort();
}

#[sqlx::test(migrations = "../../migrations")]
async fn replace_block_chunks_skips_deleted_blocks_without_aborting_batch(pool: PgPool) {
    let proj = "embed-fk-race";
    let mut live_blk = block(proj, "read", "live.rs", "f", "pub fn live() {}\n", None);
    live_blk.mem_id = "mem:live-1".to_string();
    let mut wrong_proj_blk = block(
        "other-proj",
        "read",
        "other.rs",
        "g",
        "pub fn other() {}\n",
        None,
    );
    wrong_proj_blk.mem_id = "mem:other-1".to_string();
    store::upsert_memory_blocks(&pool, &[live_blk, wrong_proj_blk])
        .await
        .unwrap();

    let pairs = vec![
        ("mem:live-1".to_string(), proj.to_string()),
        ("mem:deleted-1".to_string(), proj.to_string()),
        ("mem:other-1".to_string(), proj.to_string()),
    ];
    let existing = store::filter_existing_block_pairs(&pool, &pairs)
        .await
        .unwrap();
    assert_eq!(existing.len(), 1);
    assert!(existing.contains(&("mem:live-1".to_string(), proj.to_string())));

    let vec_hv = vector_for("embed-fk-race");
    let batch = vec![
        EncodedBlockChunks {
            mem_id: "mem:deleted-1".to_string(),
            project: proj.to_string(),
            centroid: vec_hv.clone(),
            raw_dim: 1024,
            chunks: vec![EncodedChunk {
                chunk_idx: 0,
                line_start: 1,
                line_end: 1,
                chunk_chars: 12,
                embedding: vec_hv.clone(),
                hub_baseline: None,
            }],
        },
        EncodedBlockChunks {
            mem_id: "mem:other-1".to_string(),
            project: proj.to_string(),
            centroid: vec_hv.clone(),
            raw_dim: 1024,
            chunks: vec![EncodedChunk {
                chunk_idx: 0,
                line_start: 1,
                line_end: 1,
                chunk_chars: 12,
                embedding: vec_hv.clone(),
                hub_baseline: None,
            }],
        },
        EncodedBlockChunks {
            mem_id: "mem:live-1".to_string(),
            project: proj.to_string(),
            centroid: vec_hv.clone(),
            raw_dim: 1024,
            chunks: vec![EncodedChunk {
                chunk_idx: 0,
                line_start: 1,
                line_end: 1,
                chunk_chars: 16,
                embedding: vec_hv,
                hub_baseline: None,
            }],
        },
    ];
    let updated = store::replace_block_chunks_and_centroids(&pool, &batch)
        .await
        .unwrap();
    assert_eq!(updated, 1);

    let live_chunks: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_block_chunks WHERE project = $1 AND block_id = 'mem:live-1'",
    )
    .bind(proj)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(live_chunks, 1);
    let other_emb: Option<i16> =
        sqlx::query_scalar("SELECT embedding_dim FROM memory_blocks WHERE mem_id = 'mem:other-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(other_emb.is_none());
}

// ── per-model context resolution (S1/S2) ──────────────────────────────────────

fn model_catalog() -> std::collections::HashMap<String, usize> {
    let mut catalog = std::collections::HashMap::new();
    catalog.insert("qwen/qwen3.6-35b-a3b".to_string(), 163_840);
    catalog.insert("qwen/big-model".to_string(), 1_000_000);
    catalog.insert("qwen/tiny-model".to_string(), 8_192);
    catalog
}

#[test]
fn resolve_model_ctx_exact_match_wins() {
    let catalog = model_catalog();
    // Exact match: the requested model's own window, not the catalog min.
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(&catalog, Some("qwen/big-model"), None),
        Some(1_000_000)
    );
}

#[test]
fn resolve_model_ctx_unknown_model_falls_back_to_conservative_min() {
    let catalog = model_catalog();
    // S2: unknown model -> min of the positive windows, never first-entry/p99.
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(&catalog, Some("qwen/unknown"), None),
        Some(8_192)
    );
    // No requested model at all -> the same conservative min.
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(&catalog, None, None),
        Some(8_192)
    );
}

#[test]
fn resolve_model_ctx_ceiling_clamps_without_inflating_smaller_models() {
    let mut catalog = model_catalog();
    catalog.insert("qwen/32k-model".to_string(), 32_768);
    catalog.insert("google/1m-model".to_string(), 1_048_576);

    // (a) catalog=32768, ceiling=163840 -> 32768 (never inflate smaller models!)
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(
            &catalog,
            Some("qwen/32k-model"),
            Some(163_840)
        ),
        Some(32_768)
    );
    // (b) catalog=1048576, ceiling=163840 -> 163840 (true ceiling clamp)
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(
            &catalog,
            Some("google/1m-model"),
            Some(163_840)
        ),
        Some(163_840)
    );
    // (c) missing model -> min(catalog_min, ceiling), NEVER p99 or ceiling alone
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(&catalog, Some("qwen/unknown"), Some(163_840)),
        Some(8_192)
    );
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(&catalog, None, Some(163_840)),
        Some(8_192)
    );
    // When ceiling is tighter than catalog_min, min(catalog_min, ceiling) clamps to ceiling.
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(&catalog, Some("qwen/unknown"), Some(4_096)),
        Some(4_096)
    );
    // `Some(0)` is the established "auto-detect" sentinel, never a ceiling.
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(&catalog, Some("google/1m-model"), Some(0)),
        Some(1_048_576)
    );
}

#[test]
fn parse_upstream_model_catalog_supports_tabby_vllm_llamacpp_and_skips_unloaded() {
    let payload = serde_json::json!({
        "object": "list",
        "data": [
            { "id": "Qwen3.5-27B-EXL3", "max_model_len": 131072 },
            { "id": "Unloaded-Draft-EXL3", "max_model_len": null },
            { "id": "Zeroed-EXL3", "max_model_len": 0 },
            { "id": "llama-cpp-meta", "meta": { "n_ctx": 65536, "n_ctx_train": 1048576 } },
            { "id": "llama-cpp-flat", "n_ctx": 32768 },
            { "id": "openrouter/model", "context_length": 163840, "max_model_len": 999999 },
            { "id": "text-embedding-3-small", "context_length": 8191 }
        ]
    });
    let catalog = sfoltire_gateway::service::parse_upstream_model_catalog(&payload)
        .expect("non-empty catalog");
    assert_eq!(catalog.get("Qwen3.5-27B-EXL3"), Some(&131_072));
    assert!(!catalog.contains_key("Unloaded-Draft-EXL3"));
    assert!(!catalog.contains_key("Zeroed-EXL3"));
    assert_eq!(catalog.get("llama-cpp-meta"), Some(&65_536));
    assert_eq!(catalog.get("llama-cpp-flat"), Some(&32_768));
    // `context_length` has highest priority when multiple fields exist.
    assert_eq!(catalog.get("openrouter/model"), Some(&163_840));
    // Embedding models stay excluded so they never drag down `catalog_min`.
    assert!(!catalog.contains_key("text-embedding-3-small"));
}

#[test]
fn resolve_model_ctx_empty_catalog_is_none() {
    let catalog = std::collections::HashMap::new();
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(&catalog, Some("qwen/x"), None),
        None
    );
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(&catalog, None, None),
        None
    );
    // A ceiling still applies when the catalog carries nothing.
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(&catalog, None, Some(4096)),
        Some(4096)
    );
}

#[test]
fn resolve_model_ctx_filters_non_positive_windows() {
    let mut catalog = std::collections::HashMap::new();
    catalog.insert("a".to_string(), 0);
    catalog.insert("b".to_string(), 65_536);
    // Non-positive entries never anchor the min fallback...
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(&catalog, Some("c"), None),
        Some(65_536)
    );
    // ...and an exact match on a non-positive entry falls through to the min.
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(&catalog, Some("a"), None),
        Some(65_536)
    );
    // An all-non-positive catalog stays unknown, never 0.
    let mut zeroed = std::collections::HashMap::new();
    zeroed.insert("a".to_string(), 0);
    assert_eq!(
        sfoltire_gateway::service::resolve_model_ctx(&zeroed, None, None),
        None
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn session_max_ctx_tokens_round_trips_through_list_sessions(pool: PgPool) {
    let session = store::create_session(&pool, "ctx-proj", "qwen4")
        .await
        .unwrap();

    // Unset -> the UI contract field is present and null.
    let sessions = introspect::list_sessions_filtered(&pool, None, 10, None)
        .await
        .unwrap();
    let row = sessions
        .iter()
        .find(|s| s.id == session.id)
        .expect("session listed");
    assert_eq!(row.max_ctx_tokens, None);

    // The resolved window round-trips through the `/v1/sessions` contract.
    store::update_session_max_ctx(&pool, session.id, Some(163_840))
        .await
        .unwrap();
    let sessions = introspect::list_sessions_filtered(&pool, None, 10, None)
        .await
        .unwrap();
    let row = sessions
        .iter()
        .find(|s| s.id == session.id)
        .expect("session listed");
    assert_eq!(row.max_ctx_tokens, Some(163_840));

    // Unknown window -> back to null, never a synthetic estimate.
    store::update_session_max_ctx(&pool, session.id, None)
        .await
        .unwrap();
    let sessions = introspect::list_sessions_filtered(&pool, None, 10, None)
        .await
        .unwrap();
    let row = sessions
        .iter()
        .find(|s| s.id == session.id)
        .expect("session listed");
    assert_eq!(row.max_ctx_tokens, None);
}

#[tokio::test]
async fn model_max_ctx_for_resolves_per_model_from_upstream_catalog() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [
                { "id": "qwen/qwen3.6-35b-a3b", "context_length": 163840 },
                { "id": "qwen/big-model", "context_length": 1000000 },
                { "id": "qwen/tiny-model", "context_length": 8192 }
            ]
        })))
        .mount(&server)
        .await;
    let upstream = sfoltire_gateway::config::ResolvedUpstream {
        alias: "catalog-test".to_string(),
        base_url: format!("{}/v1", server.uri()),
        max_ctx: None,
        thinking_mode: sfoltire_gateway::config::ThinkingToggleMode::Auto,
        reasoning_effort_map: Default::default(),
        default_model: None,
        auth_header: None,
    };
    // Lazy pool: this test never touches the database, only the upstream catalog.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://nobody@127.0.0.1:1/nope")
        .expect("lazy pool builds without connecting");
    let gw = gateway(pool);

    // S1: exact match on the requested model wins.
    assert_eq!(
        gw.model_max_ctx_for(&upstream, Some("qwen/big-model"))
            .await,
        Some(1_000_000)
    );
    // S2: an unknown model falls back to the conservative catalog min.
    assert_eq!(
        gw.model_max_ctx_for(&upstream, Some("qwen/unknown")).await,
        Some(8_192)
    );
    // S1: the configured `_MAX_CTX` ceiling clamps larger models without inflating smaller ones.
    let capped = sfoltire_gateway::config::ResolvedUpstream {
        max_ctx: Some(163_840),
        ..upstream.clone()
    };
    assert_eq!(
        gw.model_max_ctx_for(&capped, Some("qwen/big-model")).await,
        Some(163_840)
    );
    assert_eq!(
        gw.model_max_ctx_for(&capped, Some("qwen/tiny-model")).await,
        Some(8_192)
    );
    assert_eq!(
        gw.model_max_ctx_for(&capped, Some("qwen/unknown")).await,
        Some(8_192)
    );
}

#[tokio::test]
async fn model_max_ctx_for_coalesces_concurrent_misses_under_broken_upstream() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = hits.clone();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(move |_req: &Request| {
            hits_clone.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(503).set_delay(std::time::Duration::from_millis(120))
        })
        .mount(&server)
        .await;
    let upstream = sfoltire_gateway::config::ResolvedUpstream {
        alias: "broken-test".to_string(),
        base_url: format!("{}/v1", server.uri()),
        max_ctx: Some(163_840),
        thinking_mode: sfoltire_gateway::config::ThinkingToggleMode::Auto,
        reasoning_effort_map: Default::default(),
        default_model: None,
        auth_header: None,
    };
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://nobody@127.0.0.1:1/nope")
        .expect("lazy pool");
    let gw = gateway(pool);

    let (r1, r2, r3, r4) = tokio::join!(
        gw.model_max_ctx_for(&upstream, Some("m1")),
        gw.model_max_ctx_for(&upstream, Some("m2")),
        gw.model_max_ctx_for(&upstream, Some("m3")),
        gw.model_max_ctx_for(&upstream, Some("m4")),
    );
    // Empty/broken catalog falls back to `alias_ceiling`, and all 4 concurrent
    // callers coalesced onto a single `/v1/models` probe (`JD-A-001`).
    assert_eq!(r1, Some(163_840));
    assert_eq!(r2, Some(163_840));
    assert_eq!(r3, Some(163_840));
    assert_eq!(r4, Some(163_840));
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Local runtime fallback (`CONFIRMED CRITICAL #1`): when `/v1/models` carries no
    // context fields and `_MAX_CTX` is unset (`None`), `model_max_ctx_for` falls back
    // to `upstream_max_ctx_for` (e.g. llama.cpp `/props` or Ollama `/api/ps`).
    let llama_props = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{ "id": "local-qwen-gguf" }]
        })))
        .mount(&llama_props)
        .await;
    Mock::given(method("GET"))
        .and(path("/props"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "default_generation_settings": { "n_ctx": 65536 }
        })))
        .mount(&llama_props)
        .await;
    let local_upstream = sfoltire_gateway::config::ResolvedUpstream {
        alias: "local-llama".to_string(),
        base_url: format!("{}/v1", llama_props.uri()),
        max_ctx: None,
        thinking_mode: sfoltire_gateway::config::ThinkingToggleMode::LlamaCpp,
        reasoning_effort_map: Default::default(),
        default_model: None,
        auth_header: None,
    };
    assert_eq!(
        gw.model_max_ctx_for(&local_upstream, Some("local-qwen-gguf"))
            .await,
        Some(65_536)
    );
}

#[sqlx::test(migrations = "../../migrations")]
async fn upstreams_api_atomic_dotenv_hot_reload_zero_leak_and_auth_floor(pool: PgPool) {
    let cloud_mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{ "id": "cloud/test-32k", "context_length": 32768 }]
        })))
        .mount(&cloud_mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "chatcmpl-hot",
            "object": "chat.completion",
            "model": "cloud/test-32k",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "hot-reloaded-ok" },
                "finish_reason": "stop"
            }],
            "usage": { "prompt_tokens": 25, "completion_tokens": 4, "total_tokens": 29 }
        })))
        .mount(&cloud_mock)
        .await;

    let dir = std::env::temp_dir().join(format!("sfoltire-up-env-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let env_path = dir.join(".env");
    std::fs::write(&env_path, "# keep comment\nSFOLTIRE_PROJECT=up-test\n").unwrap();

    let cfg = Config {
        project: "up-test".to_string(),
        embed_enabled: false,
        upstream_max_ctx: Some(0),
        env_file_path: Some(env_path.clone()),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let base = spawn_router(gw.clone()).await;
    let client = reqwest::Client::new();

    // 1. Reject `default`, bad charset, and `\r\n` `.env` injection attempts.
    for bad_body in [
        serde_json::json!({ "alias": "default", "url": "https://example.com/v1" }),
        serde_json::json!({ "alias": "Bad.Alias", "url": "https://example.com/v1" }),
        serde_json::json!({ "alias": "openrouter", "url": "https://example.com/v1\nSFOLTIRE_API_TOKEN=evil" }),
        serde_json::json!({ "alias": "openrouter", "url": "https://example.com/v1", "api_key": "sec\r\nEVIL=1" }),
    ] {
        let r = client
            .post(format!("{base}/v1/upstreams"))
            .json(&bad_body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "expected 400 for {bad_body}");
    }

    // 2. Add upstream on loopback -> atomic `.env` + `.env.bak` + `0600` + instant hot-reload!
    let secret = "test-cloud-secret-987654321";
    let add_res: serde_json::Value = client
        .post(format!("{base}/v1/upstreams"))
        .json(&serde_json::json!({
            "alias": "openrouter",
            "url": format!("{}/v1", cloud_mock.uri()),
            "api_key": secret,
            "max_ctx": 163840,
            "model": "cloud/test-32k",
            "thinking_mode": "openai_effort"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(add_res["env_persisted"], true);
    assert_eq!(add_res["hot_reloaded"], true);
    assert_eq!(add_res["upstream"]["has_api_key"], true);
    assert!(
        !add_res.to_string().contains(secret),
        "POST /v1/upstreams response must never echo raw API key"
    );

    // Verify `.env` and `.env.bak` contents + `0600` mode on Unix.
    let bak_path = dir.join(".env.bak");
    assert_eq!(
        std::fs::read_to_string(&bak_path).unwrap(),
        "# keep comment\nSFOLTIRE_PROJECT=up-test\n"
    );
    let env_txt = std::fs::read_to_string(&env_path).unwrap();
    assert!(env_txt.contains("# keep comment"));
    assert!(env_txt.contains(&format!("SFOLTIRE_UPSTREAM_OPENROUTER_API_KEY={secret}")));
    assert!(env_txt.contains("SFOLTIRE_UPSTREAM_OPENROUTER_MAX_CTX=163840"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&env_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // 3. `GET /v1/upstreams` lists alias with `has_api_key: true` and ZERO raw secret leakage.
    let get_txt = client
        .get(format!("{base}/v1/upstreams"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!get_txt.contains(secret));
    let get_json: serde_json::Value = serde_json::from_str(&get_txt).unwrap();
    assert_eq!(get_json["upstreams"][0]["alias"], "openrouter");
    assert_eq!(get_json["upstreams"][0]["has_api_key"], true);

    // Verify PostgreSQL `gateway_settings` contains ZERO occurrences of the raw secret.
    let db_settings_dump = format!("{:?}", store::load_gateway_settings(&pool).await.unwrap());
    assert!(!db_settings_dump.contains(secret));

    // 4. Hot-reloaded `/u/openrouter/v1/chat/completions` works immediately with Bearer auth
    //    AND resolves per-model `min(32768, 163840) = 32768`!
    let chat_resp: serde_json::Value = client
        .post(format!("{base}/u/openrouter/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "cloud/test-32k",
            "stream": false,
            "messages": [{ "role": "user", "content": "hi" }]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        chat_resp["choices"][0]["message"]["content"],
        "hot-reloaded-ok"
    );
    let mock_reqs = cloud_mock.received_requests().await.unwrap();
    for r in &mock_reqs {
        assert_eq!(
            r.headers.get("authorization").and_then(|v| v.to_str().ok()),
            Some(format!("Bearer {secret}").as_str())
        );
    }
    let sessions = introspect::list_sessions_filtered(&pool, Some("up-test"), 10, None)
        .await
        .unwrap();
    assert_eq!(sessions[0].max_ctx_tokens, Some(32_768));

    // 5. `DELETE /v1/upstreams/openrouter` removes `.env` lines and hot-reloads (`404` on route).
    client
        .delete(format!("{base}/v1/upstreams/openrouter"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let after_del_env = std::fs::read_to_string(&env_path).unwrap();
    assert!(!after_del_env.contains("SFOLTIRE_UPSTREAM_OPENROUTER_"));
    let gone = client
        .get(format!("{base}/u/openrouter/v1/models"))
        .send()
        .await
        .unwrap();
    assert_eq!(gone.status(), 404);

    // 6. Non-loopback bind (`0.0.0.0:8083`) WITHOUT `SFOLTIRE_API_TOKEN` rejects mutations (`401`).
    let cfg_lan_no_tok = Config {
        bind: "0.0.0.0:8083".parse().unwrap(),
        api_token: None,
        embed_enabled: false,
        env_file_path: None,
        ..Config::default()
    };
    let lan_base = spawn_router(Gateway::for_tests(cfg_lan_no_tok, pool.clone())).await;
    let unauth = client
        .post(format!("{lan_base}/v1/upstreams"))
        .json(&serde_json::json!({
            "alias": "lancloud",
            "url": "https://openrouter.ai/api/v1"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);

    // 7. Unwritable `.env` fallback (`env_file_path: None`, e.g. Docker without writable `.env`)
    //    hot-reloads in memory and returns `env_persisted: false` + copyable `env_snippet`.
    let cfg_ro = Config {
        bind: "0.0.0.0:8083".parse().unwrap(),
        api_token: Some("lan-admin-token".to_string()),
        embed_enabled: false,
        env_file_path: None,
        ..Config::default()
    };
    let ro_base = spawn_router(Gateway::for_tests(cfg_ro, pool)).await;
    let ro_res: serde_json::Value = client
        .post(format!("{ro_base}/v1/upstreams"))
        .header("Authorization", "Bearer lan-admin-token")
        .json(&serde_json::json!({
            "alias": "dockercloud",
            "url": "https://openrouter.ai/api/v1",
            "api_key": secret
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ro_res["env_persisted"], false);
    assert_eq!(ro_res["hot_reloaded"], true);
    assert!(ro_res["env_snippet"]
        .as_str()
        .unwrap()
        .contains("SFOLTIRE_UPSTREAM_DOCKERCLOUD_API_KEY=CHANGE_ME"));
    assert!(!ro_res.to_string().contains(secret));

    std::fs::remove_dir_all(dir).unwrap();
}

#[sqlx::test(migrations = "../../migrations")]
async fn pre_storage_redaction_preserves_live_passthrough_and_retention_gc_cleans_expired(
    pool: PgPool,
) {
    let mock = MockServer::start().await;
    let live_key = format!(
        "{}LivePassThroughKey1234567890",
        concat!("s", "k", "-proj-")
    );
    let reply_ghp = format!(
        "{}ReplySecretToken1234567890ab",
        concat!("g", "h", "p", "_")
    );
    let sse_payload = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"echo {reply_ghp} <private>top-secret</private>\"}}}}]}}\n\n\
         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}],\"usage\":{{\"prompt_tokens\":20,\"completion_tokens\":8}}}}\n\n\
         data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_payload),
        )
        .mount(&mock)
        .await;

    let cfg = Config {
        project: "redact-test".to_string(),
        embed_enabled: false,
        upstream_max_ctx: Some(0),
        upstream_url: format!("{}/v1", mock.uri()),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    let base = spawn_router(gw.clone()).await;
    let client = reqwest::Client::new();

    let user_prompt = format!("deploy with {live_key} and <private>internal-pin-7788</private>");
    let live_sse = client
        .post(format!("{base}/v1/chat/completions"))
        .json(&serde_json::json!({
            "model": "qwen4",
            "stream": true,
            "messages": [{ "role": "user", "content": user_prompt }]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();

    // 1. Live pass-through to both upstream LLM and streaming client is NOT broken!
    let upstream_reqs = mock.received_requests().await.unwrap();
    let forwarded_body = String::from_utf8_lossy(&upstream_reqs[0].body);
    assert!(
        forwarded_body.contains(&live_key) && forwarded_body.contains("internal-pin-7788"),
        "upstream LLM must receive unmodified live prompt"
    );
    assert!(
        live_sse.contains(&reply_ghp) && live_sse.contains("top-secret"),
        "streaming client must receive unmodified live SSE stream"
    );

    // Give background persistence task a moment to commit the streamed assistant turn.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let msgs = loop {
        let sessions = introspect::list_sessions_filtered(&pool, Some("redact-test"), 10, None)
            .await
            .unwrap();
        if let Some(s) = sessions.first() {
            let m = store::messages_for_session(&pool, s.id, 20).await.unwrap();
            if m.len() >= 2 {
                break m;
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for persisted messages"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    };

    // 2. Persisted `messages` rows in PostgreSQL have ALL secrets & <private> spans redacted!
    for m in &msgs {
        assert!(!m.raw_content.contains(&live_key));
        assert!(!m.raw_content.contains("internal-pin-7788"));
        assert!(!m.raw_content.contains(&reply_ghp));
        assert!(!m.raw_content.contains("top-secret"));
        assert!(m.raw_content.contains("[REDACTED]"));
    }

    // 3. Persisted `memory_blocks` also redact secrets & <private> before PostgreSQL storage.
    let block = NewMemoryBlock {
        mem_id: "mem:redact-test:blk1".to_string(),
        project: "redact-test".to_string(),
        source_kind: "tool".to_string(),
        path: String::new(),
        symbol: String::new(),
        line_start: 1,
        line_end: 2,
        raw_content: "Authorization: Bearer tok-999\n<private> hidden </private>".to_string(),
        folded_summary: format!("key={live_key}"),
        content_sha256: vec![1, 2, 3],
        embedding: None,
        priority: 0.5,
        session_id: Some(msgs[0].session_id),
    };
    store::upsert_memory_blocks(&pool, &[block]).await.unwrap();
    let stored_blk = store::get_memory_block(&pool, "mem:redact-test:blk1")
        .await
        .unwrap()
        .unwrap();
    assert!(!stored_blk.raw_content.contains("tok-999"));
    assert!(!stored_blk.raw_content.contains("hidden"));
    assert!(!stored_blk.folded_summary.contains(&live_key));
    assert!(stored_blk
        .raw_content
        .contains("Authorization: Bearer [REDACTED]"));

    // 4. `run_retention_gc_once`: `0` is a no-op; `> 0` reclaims expired sessions safely.
    assert!(sfoltire_gateway::db::gc::run_retention_gc_once(&pool, 0)
        .await
        .unwrap()
        .is_none());
    sqlx::query("UPDATE sessions SET updated_at = now() - interval '45 days' WHERE id = $1")
        .bind(msgs[0].session_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE messages SET created_at = now() - interval '45 days' WHERE session_id = $1",
    )
    .bind(msgs[0].session_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE memory_blocks SET created_at = now() - interval '45 days' WHERE mem_id = 'mem:redact-test:blk1'")
        .execute(&pool)
        .await
        .unwrap();
    let gc_rep = sfoltire_gateway::db::gc::run_retention_gc_once(&pool, 30)
        .await
        .unwrap()
        .expect("retention gc report");
    assert_eq!(gc_rep.sessions_deleted, 1);
}

#[sqlx::test(migrations = "../../migrations")]
async fn report_fact_claimed_with_prose_returns_non_blocking_next_step_hint(pool: PgPool) {
    let gw = gateway(pool.clone());
    let base = spawn_router(gw.clone()).await;
    let client = reqwest::Client::new();

    // 1. MCP `report_fact_mcp` with `CLAIMED` + prose `evidence_ref` accepts as CLAIMED and emits `next_step_hint`.
    let out = gw
        .report_fact_mcp(NewFact {
            project: "hint-test".to_string(),
            subject: "cache".to_string(),
            predicate: "ttl_secs".to_string(),
            value_json: serde_json::json!(300),
            truth_status: "CLAIMED".to_string(),
            evidence_ref: "saw it around line 220 of service.rs".to_string(),
            author_agent: "audit-agent".to_string(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(out.fact.truth_status, "CLAIMED");
    assert!(!out.downgraded_to_claimed);
    let hint = out.next_step_hint.expect("expected prose CLAIMED nudge");
    assert!(hint.contains("Free-form prose"));
    assert!(hint.contains("truth_adjudicate"));

    // 2. Structured witness prefixes (`file:`, `mem:`, `code:`, `event:`, `count_exact:`) or empty ref do NOT emit prose nudge.
    for structured_ref in [
        "",
        "file:src/service.rs#L1-L5",
        "mem:abc",
        "code:def",
        "event:42",
        "count_exact:literal:foo:1",
    ] {
        assert!(
            sfoltire_gateway::db::truth::claimed_prose_next_step_hint("CLAIMED", structured_ref, 1)
                .is_none(),
            "unexpected hint for structured ref {structured_ref:?}"
        );
    }

    // 3. HTTP `POST /v1/truth` also returns `next_step_hint` non-blockingly (201 Created).
    let http_res: serde_json::Value = client
        .post(format!("{base}/v1/truth"))
        .json(&serde_json::json!({
            "project": "hint-test",
            "subject": "router",
            "predicate": "uses_axum",
            "value": true,
            "truth_status": "CLAIMED",
            "evidence_ref": "inspected proxy server manually"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(http_res["truth_status"], "CLAIMED");
    assert!(http_res["next_step_hint"]
        .as_str()
        .unwrap()
        .contains("truth_adjudicate"));
}

#[sqlx::test(migrations = "../../migrations")]
async fn sessions_limit_200_live_saved_pct_and_sse_activity_phase_telemetry(pool: PgPool) {
    let gw = gateway(pool.clone());
    let base = spawn_router(gw.clone()).await;
    let client = reqwest::Client::new();

    // 1. Create a multi-turn monotonic session: fold recorded once on turn 1 (`14_000` saved chars = ~4_000 tok),
    //    followed by 60 turns at `4_000` live prompt tokens each. `saved_pct` must reflect the live-window
    //    equivalent `4000 / (4000 + 4000) = ~50%`, NOT be diluted to `<2%` by `60 * 4000` cumulative sum!
    let sess = store::create_session(&pool, "sess-ui-test", "qwen4")
        .await
        .unwrap();
    store::insert_message(
        &pool,
        &NewMessage {
            session_id: sess.id,
            role: "user".to_string(),
            raw_content: "turn 1".to_string(),
            folded_blocks: Some(serde_json::json!([{
                "mem_id": "mem:sess-ui-test:1",
                "kind": "tool",
                "original_chars": 15_000,
                "saved_chars": 14_000
            }])),
            pruned: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    for t in 1..=60 {
        store::insert_message(
            &pool,
            &NewMessage {
                session_id: sess.id,
                role: "assistant".to_string(),
                raw_content: format!("reply {t}"),
                prompt_tokens: Some(4_000),
                cached_tokens: Some(3_200),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }

    let list_res: serde_json::Value = client
        .get(format!("{base}/v1/sessions?project=sess-ui-test&limit=200"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_res["limit"], 200);
    assert_eq!(list_res["truncated"], false);
    let saved_pct = list_res["sessions"][0]["saved_pct"].as_f64().unwrap();
    assert!(
        (saved_pct - 50.0).abs() < 1.0,
        "expected ~50% live-window saved_pct, got {saved_pct}"
    );

    // 2. Verify `SseTelemetry` + `ActivityRegistry` live phase (`thinking` -> `content` -> `tool_call`) and `received_tokens`.
    let mut sse_tel = sfoltire_gateway::proxy::sse::SseTelemetry::new();
    assert_eq!(sse_tel.live_phase(), "prefill");
    sse_tel.feed(b"data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"analyzing problem deeply\"}}]}\n\n");
    assert_eq!(sse_tel.live_phase(), "thinking");
    assert!(sse_tel.live_received_tokens() >= 5);
    sse_tel.feed(b"data: {\"choices\":[{\"delta\":{\"content\":\"Here is the fix\"}}]}\n\n");
    assert_eq!(sse_tel.live_phase(), "content");
    sse_tel.feed(b"data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"read\",\"arguments\":\"{}\"}}]}}]}\n\n");
    assert_eq!(sse_tel.live_phase(), "tool_call");

    let req_guard = gw
        .activity
        .begin_request("sess-ui-test", "qwen4", sess.id.to_string(), true);
    req_guard.update_stream(sse_tel.live_phase(), sse_tel.live_received_tokens());
    let act_res: serde_json::Value = client
        .get(format!("{base}/v1/activity"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let active_req = &act_res["gateway"]["active_requests"][0];
    assert_eq!(active_req["phase"], "tool_call");
    assert!(active_req["received_tokens"].as_u64().unwrap() >= 8);
    drop(req_guard);
}

fn build_mock_llama_tar_gz(binary_name: &str, script_bytes: &[u8]) -> Vec<u8> {
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    {
        let mut tar_builder = tar::Builder::new(&mut gz);
        let mut header = tar::Header::new_gnu();
        header.set_size(script_bytes.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar_builder
            .append_data(
                &mut header,
                format!("llama-b99999/{binary_name}"),
                script_bytes,
            )
            .expect("append mock llama-server to tar");
        tar_builder.finish().expect("finish tar");
    }
    gz.finish().expect("finish gzip")
}

#[sqlx::test(migrations = "../../migrations")]
async fn embedder_installer_enforces_docker_auth_allowlist_and_disk_ram_guards(pool: PgPool) {
    use sfoltire_gateway::embedder_manager::EmbedderManagerOptions;

    let scratch =
        std::env::temp_dir().join(format!("sfoltire-emb-guards-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&scratch).unwrap();

    // 1. Docker guard (`in_docker == true`): native presets MUST return HTTP 400.
    let gw_docker = gateway(pool.clone());
    gw_docker
        .embedder_manager
        .configure_for_tests(EmbedderManagerOptions {
            exe_dir: scratch.join("exe"),
            data_dir: scratch.join("data"),
            in_docker_override: Some(true),
            free_disk_mb_override: Some(10_240),
            total_ram_mb_override: Some(16_384),
            ..EmbedderManagerOptions::default()
        });
    let base_docker = spawn_router(gw_docker).await;
    let client = reqwest::Client::new();

    let st_docker: serde_json::Value = client
        .get(format!("{base_docker}/v1/embedder/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st_docker["in_docker"], true);
    assert_eq!(st_docker["ollama_detected"], false);

    for preset in ["harrier-q4", "qwen3-q8", "bge-m3-q8", "ollama-qwen3"] {
        let resp = client
            .post(format!("{base_docker}/v1/embedder/install"))
            .json(&serde_json::json!({ "preset": preset }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "Docker mode must reject preset {preset} with HTTP 400"
        );
    }

    // 2. Non-loopback bind without SFOLTIRE_API_TOKEN:
    //    (a) router without ConnectInfo (or non-loopback peer, even with spoofed X-Forwarded-For) -> 401
    //    (b) router WITH `into_make_service_with_connect_info::<SocketAddr>()` hit from 127.0.0.1 -> allowed past auth!
    let non_loop_cfg = Config {
        project: "emb-auth".to_string(),
        bind: "0.0.0.0:8083".parse().unwrap(),
        api_token: None,
        embed_enabled: false,
        upstream_max_ctx: Some(0),
        ..Config::default()
    };
    let gw_non_loop = Gateway::for_tests(non_loop_cfg, pool.clone());
    gw_non_loop
        .embedder_manager
        .configure_for_tests(EmbedderManagerOptions {
            exe_dir: scratch.join("exe2"),
            data_dir: scratch.join("data2"),
            in_docker_override: Some(false),
            free_disk_mb_override: Some(900), // < 1536 MB triggers disk guard once past auth
            total_ram_mb_override: Some(6_144), // < 8192 MB triggers low_ram_advisory
            ..EmbedderManagerOptions::default()
        });

    // Without ConnectInfo -> treated as non-loopback peer -> 401 even with spoofed X-Forwarded-For.
    let base_no_ci = spawn_router(gw_non_loop.clone()).await;
    let spoofed = client
        .post(format!("{base_no_ci}/v1/embedder/install"))
        .header("X-Forwarded-For", "127.0.0.1")
        .json(&serde_json::json!({ "preset": "harrier-q4" }))
        .send()
        .await
        .unwrap();
    assert_eq!(spoofed.status(), reqwest::StatusCode::UNAUTHORIZED);

    // With real TCP `into_make_service_with_connect_info::<SocketAddr>()` from 127.0.0.1:
    // passes auth and hits Guard 3 (low disk 900 MB < 1536 MB -> HTTP 400)!
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ci_addr = listener.local_addr().unwrap();
    let app_ci = sfoltire_gateway::proxy::router(gw_non_loop.clone());
    tokio::spawn(async move {
        axum::serve(
            listener,
            app_ci.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let base_ci = format!("http://{ci_addr}");

    let st_low_ram: serde_json::Value = client
        .get(format!("{base_ci}/v1/embedder/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st_low_ram["free_disk_mb"], 900);
    assert_eq!(st_low_ram["total_ram_mb"], 6144);
    assert_eq!(st_low_ram["low_ram_advisory"], true);

    let low_disk_resp = client
        .post(format!("{base_ci}/v1/embedder/install"))
        .json(&serde_json::json!({ "preset": "harrier-q4" }))
        .send()
        .await
        .unwrap();
    assert_eq!(low_disk_resp.status(), reqwest::StatusCode::BAD_REQUEST);
    let low_disk_json: serde_json::Value = low_disk_resp.json().await.unwrap();
    assert!(low_disk_json["error"]["message"]
        .as_str()
        .unwrap()
        .contains("1536 MB"));

    // Unknown preset -> HTTP 400.
    let bad_preset = client
        .post(format!("{base_ci}/v1/embedder/install"))
        .json(&serde_json::json!({ "preset": "https://evil.example/model.gguf" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_preset.status(), reqwest::StatusCode::BAD_REQUEST);

    let _ = std::fs::remove_dir_all(&scratch);
}

#[sqlx::test(migrations = "../../migrations")]
async fn embedder_installer_enforces_single_flight_409_and_cancel_removes_part_files(pool: PgPool) {
    use sfoltire_gateway::embedder_manager::EmbedderManagerOptions;

    let scratch =
        std::env::temp_dir().join(format!("sfoltire-emb-cancel-{}", uuid::Uuid::new_v4()));
    let exe_dir = scratch.join("exe");
    let data_dir = scratch.join("data");
    std::fs::create_dir_all(&exe_dir).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();

    // Place a pre-existing dummy llama-server binary in `<exe_dir>/llama` so the test
    // enters the GGUF model download stream immediately.
    let llama_dir = exe_dir.join("llama");
    std::fs::create_dir_all(&llama_dir).unwrap();
    let bin_name = if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    };
    let fake_bin = llama_dir.join(bin_name);
    std::fs::write(&fake_bin, b"#!/bin/sh\nexit 0\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let hub_mock = MockServer::start().await;
    let fake_gguf = vec![0x42u8; 64 * 1024];
    let fake_sha = hex::encode(Sha256::digest(&fake_gguf));

    Mock::given(method("GET"))
        .and(path("/api/models/SuperPauly/harrier-oss-v1-0.6b-gguf"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "siblings": [{
                "rfilename": "harrier-oss-v1-0.6B-Q4_K_M.gguf",
                "size": fake_gguf.len(),
                "lfs": { "sha256": fake_sha }
            }]
        })))
        .mount(&hub_mock)
        .await;

    // Slow response (4s delay) so the download remains in-flight for 409 + cancel testing.
    Mock::given(method("GET"))
        .and(path(
            "/SuperPauly/harrier-oss-v1-0.6b-gguf/resolve/main/harrier-oss-v1-0.6B-Q4_K_M.gguf",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(4))
                .set_body_bytes(fake_gguf),
        )
        .mount(&hub_mock)
        .await;

    let gw = gateway(pool);
    gw.embedder_manager
        .configure_for_tests(EmbedderManagerOptions {
            exe_dir: exe_dir.clone(),
            data_dir: data_dir.clone(),
            huggingface_base_url: hub_mock.uri(),
            in_docker_override: Some(false),
            free_disk_mb_override: Some(8_192),
            skip_system_llama_lookup: true,
            allow_loopback_http_for_tests: true,
            ..EmbedderManagerOptions::default()
        });
    let base = spawn_router(gw).await;
    let client = reqwest::Client::new();

    let first = client
        .post(format!("{base}/v1/embedder/install"))
        .json(&serde_json::json!({ "preset": "harrier-q4" }))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), reqwest::StatusCode::ACCEPTED);

    // Concurrent second install MUST fail with 409 Conflict.
    let second = client
        .post(format!("{base}/v1/embedder/install"))
        .json(&serde_json::json!({ "preset": "qwen3-q8" }))
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), reqwest::StatusCode::CONFLICT);

    // Cancel in-flight download and confirm zero `.part` files survive.
    let cancel_res: serde_json::Value = client
        .post(format!("{base}/v1/embedder/cancel"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cancel_res["canceled"], true);
    assert_eq!(cancel_res["state"], "canceled");

    let models_dir = data_dir.join("models");
    if models_dir.is_dir() {
        for entry in std::fs::read_dir(&models_dir).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            assert!(
                !name.ends_with(".part"),
                "partial file must be cleaned up on cancel: {name}"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&scratch);
}

#[sqlx::test(migrations = "../../migrations")]
async fn embedder_installer_verifies_sha256_writes_tray_embedder_json_avoids_double_spawn_backfills_and_reaps_child(
    pool: PgPool,
) {
    use sfoltire_gateway::embedder_manager::{parse_embedder_json, EmbedderManagerOptions};

    let scratch = std::env::temp_dir().join(format!("sfoltire-emb-e2e-{}", uuid::Uuid::new_v4()));
    let exe_dir = scratch.join("exe");
    let data_dir = scratch.join("data");
    std::fs::create_dir_all(&exe_dir).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();

    // Seed an unembedded memory_block (missing `memory_block_chunks`) so we can
    // verify automatic 1024d backfill once `/health` answers 200!
    let unembedded = block(
        "test",
        "prose",
        "docs/arch.md",
        "arch",
        "sfoltire local 1024d automatic backfill verification block",
        None,
    );
    let mut tx = pool.begin().await.unwrap();
    store::upsert_memory_blocks(&mut *tx, std::slice::from_ref(&unembedded))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(store::count_embeddings(&pool, "test").await.unwrap(), 0);

    // Mock 1024d embedder already listening on an ephemeral port (simulates real
    // `llama-server`, whose `GET /health` returns `{"status":"ok"}` WITHOUT a `"model"`
    // field and exposes model IDs on `GET /v1/models` — verifying `JD-C-001` & Guard 4!).
    let mock_embedder = MockServer::start().await;
    let embed_port = mock_embedder.address().port();
    let vec_1024: Vec<f32> = (0..1024).map(|i| if i == 0 { 1.0 } else { 0.0 }).collect();
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok"
        })))
        .mount(&mock_embedder)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "object": "list",
            "data": [{ "id": "harrier-oss-v1-0.6B-Q4_K_M.gguf" }]
        })))
        .mount(&mock_embedder)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "object": "list",
            "data": [{ "object": "embedding", "index": 0, "embedding": vec_1024 }]
        })))
        .mount(&mock_embedder)
        .await;

    // Build real `.tar.gz` CPU release archive + compute its real SHA-256 digest.
    let bin_name = if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    };
    let tar_bytes = build_mock_llama_tar_gz(bin_name, b"#!/bin/sh\nsleep 30\n");
    let tar_sha = hex::encode(Sha256::digest(&tar_bytes));

    let gh_mock = MockServer::start().await;
    let asset_name = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", _) => "llama-b99999-bin-win-cpu-x64.tar.gz",
        ("macos", "aarch64") => "llama-b99999-bin-macos-arm64.tar.gz",
        ("macos", _) => "llama-b99999-bin-macos-x64.tar.gz",
        (_, "aarch64") => "llama-b99999-bin-ubuntu-arm64.tar.gz",
        _ => "llama-b99999-bin-ubuntu-x64.tar.gz",
    };

    // Include CUDA/Vulkan/ROCm assets pointing to `/forbidden-gpu` (unmounted -> 404 if touched!).
    Mock::given(method("GET"))
        .and(path("/repos/ggml-org/llama.cpp/releases"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "tag_name": "b99999",
                "assets": [
                    {
                        "name": "llama-b99999-bin-ubuntu-cuda-12.8-x64.tar.gz",
                        "browser_download_url": format!("{}/forbidden-gpu", gh_mock.uri()),
                        "size": 99999
                    },
                    {
                        "name": "llama-b99999-bin-win-vulkan-x64.zip",
                        "browser_download_url": format!("{}/forbidden-gpu", gh_mock.uri()),
                        "size": 99999
                    },
                    {
                        "name": asset_name,
                        "browser_download_url": format!("{}/downloads/{asset_name}", gh_mock.uri()),
                        "size": tar_bytes.len(),
                        "digest": format!("sha256:{tar_sha}")
                    }
                ]
            }])),
        )
        .mount(&gh_mock)
        .await;

    Mock::given(method("GET"))
        .and(path(format!("/downloads/{asset_name}")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(tar_bytes))
        .mount(&gh_mock)
        .await;

    let hub_mock = MockServer::start().await;
    let gguf_bytes = b"GGUF-mock-1024d-weights".to_vec();
    let gguf_sha = hex::encode(Sha256::digest(&gguf_bytes));

    // Phase A: Mount a WRONG sha256 first to prove SHA-256 tamper rejection!
    let bad_hub = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/models/SuperPauly/harrier-oss-v1-0.6b-gguf"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "siblings": [{
                "rfilename": "harrier-oss-v1-0.6B-Q4_K_M.gguf",
                "size": gguf_bytes.len(),
                "lfs": { "sha256": "0000000000000000000000000000000000000000000000000000000000000000" }
            }]
        })))
        .mount(&bad_hub)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/SuperPauly/harrier-oss-v1-0.6b-gguf/resolve/main/harrier-oss-v1-0.6B-Q4_K_M.gguf",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(gguf_bytes.clone()))
        .mount(&bad_hub)
        .await;

    let gw = gateway(pool.clone());
    gw.embedder_manager
        .configure_for_tests(EmbedderManagerOptions {
            exe_dir: exe_dir.clone(),
            data_dir: data_dir.clone(),
            embedder_port: embed_port,
            github_api_base_url: gh_mock.uri(),
            huggingface_base_url: bad_hub.uri(),
            in_docker_override: Some(false),
            free_disk_mb_override: Some(16_384),
            skip_system_llama_lookup: true,
            allow_loopback_http_for_tests: true,
            ..EmbedderManagerOptions::default()
        });
    let base = spawn_router(gw.clone()).await;
    let client = reqwest::Client::new();

    client
        .post(format!("{base}/v1/embedder/install"))
        .json(&serde_json::json!({ "preset": "harrier-q4" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    for _ in 0..40 {
        let st: serde_json::Value = client
            .get(format!("{base}/v1/embedder/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if st["state"] == "error" {
            assert!(st["message"].as_str().unwrap().contains("SHA-256"));
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!data_dir
        .join("models")
        .join("harrier-oss-v1-0.6B-Q4_K_M.gguf")
        .exists());

    // Phase B: Valid SHA-256 -> completes install, writes `<exe_dir>/embedder.json`,
    // does NOT double-spawn since `embed_port` is already listening, enables vectors,
    // and triggers automatic 1024d backfill!
    Mock::given(method("GET"))
        .and(path("/api/models/SuperPauly/harrier-oss-v1-0.6b-gguf"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "siblings": [{
                "rfilename": "harrier-oss-v1-0.6B-Q4_K_M.gguf",
                "size": gguf_bytes.len(),
                "lfs": { "sha256": gguf_sha }
            }]
        })))
        .mount(&hub_mock)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/SuperPauly/harrier-oss-v1-0.6b-gguf/resolve/main/harrier-oss-v1-0.6B-Q4_K_M.gguf",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(gguf_bytes))
        .mount(&hub_mock)
        .await;

    gw.embedder_manager
        .configure_for_tests(EmbedderManagerOptions {
            exe_dir: exe_dir.clone(),
            data_dir: data_dir.clone(),
            embedder_port: embed_port,
            github_api_base_url: gh_mock.uri(),
            huggingface_base_url: hub_mock.uri(),
            in_docker_override: Some(false),
            free_disk_mb_override: Some(16_384),
            skip_system_llama_lookup: true,
            allow_loopback_http_for_tests: true,
            ..EmbedderManagerOptions::default()
        });

    client
        .post(format!("{base}/v1/embedder/install"))
        .json(&serde_json::json!({ "preset": "harrier-q4" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let mut reached_ready = false;
    for _ in 0..80 {
        let st: serde_json::Value = client
            .get(format!("{base}/v1/embedder/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if st["state"] == "ready" {
            reached_ready = true;
            break;
        }
        assert_ne!(st["state"], "error", "unexpected install error: {st}");
        tokio::time::sleep(Duration::from_millis(75)).await;
    }
    assert!(reached_ready, "embedder install did not reach ready state");

    // Port was already listening -> MUST NOT have double-spawned a child!
    assert_eq!(gw.embedder_manager.managed_child_pid().await, None);

    // `<exe_dir>/embedder.json` written and valid per tray schema!
    let embedder_json_raw = std::fs::read_to_string(exe_dir.join("embedder.json"))
        .expect("embedder.json must exist in exe_dir");
    let parsed_desc = parse_embedder_json(&embedder_json_raw).expect("valid tray embedder.json");
    assert_eq!(parsed_desc.port, embed_port);
    assert!(parsed_desc.command.contains("llama-server"));
    assert!(parsed_desc.args.contains(&"--embeddings".to_string()));
    assert!(parsed_desc.args.contains(&"last".to_string()));

    // Wait briefly for the spawned background backfill job to embed `unembedded`!
    let mut backfilled = false;
    for _ in 0..60 {
        if store::count_embeddings(&pool, "test").await.unwrap_or(0) >= 1 {
            backfilled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(75)).await;
    }
    assert!(
        backfilled,
        "missing memory_block_chunks must be auto-backfilled once embedder becomes ready"
    );
    assert!(gw.config().embed_enabled);
    let tel = gw.embed_telemetry(false).await;
    assert_eq!(
        tel.resolved_model.as_deref(),
        Some("harrier-oss-v1-0.6B-Q4_K_M.gguf")
    );
    assert_eq!(tel.space_signature.as_deref(), Some("harrier-oss-v1-0.6b"));

    // Phase C (Unix): Verify actual child spawning on a free port + clean SIGTERM teardown on `gw.shutdown()`.
    #[cfg(unix)]
    {
        let free_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let free_port = free_listener.local_addr().unwrap().port();
        drop(free_listener);

        let resume_cfg = Config {
            embed_enabled: true,
            embed_url: format!("http://127.0.0.1:{free_port}/v1"),
            ..(*gw.config()).clone()
        };
        let free_desc =
            sfoltire_gateway::embedder_manager::EmbedderJsonDescriptor::new_llama_server(
                std::path::Path::new(&parsed_desc.command),
                &data_dir.join("models/harrier-oss-v1-0.6B-Q4_K_M.gguf"),
                free_port,
                "last",
            );
        sfoltire_gateway::embedder_manager::write_embedder_json_atomic(
            &exe_dir, &data_dir, &free_desc,
        )
        .unwrap();

        gw.embedder_manager
            .resume_saved_embedder_if_needed(&resume_cfg)
            .await;
        let spawned_pid = gw
            .embedder_manager
            .managed_child_pid()
            .await
            .expect("must spawn managed child when port is free");
        assert!(spawned_pid > 0);

        gw.shutdown().await;
        assert_eq!(
            gw.embedder_manager.managed_child_pid().await,
            None,
            "graceful shutdown must terminate and reap managed llama-server child"
        );
    }

    let _ = std::fs::remove_dir_all(&scratch);
}

#[sqlx::test(migrations = "../../migrations")]
async fn embedder_installer_ollama_qwen3_streams_pull_switches_settings_and_backfills(
    pool: PgPool,
) {
    use sfoltire_gateway::embedder_manager::EmbedderManagerOptions;

    let scratch =
        std::env::temp_dir().join(format!("sfoltire-emb-ollama-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&scratch).unwrap();

    let pending = block(
        "test",
        "prose",
        "docs/ollama.md",
        "ollama",
        "verify ollama qwen3-embedding:0.6b streaming pull and automatic backfill",
        None,
    );
    let mut tx = pool.begin().await.unwrap();
    store::upsert_memory_blocks(&mut *tx, std::slice::from_ref(&pending))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let ollama_mock = MockServer::start().await;
    let vec_1024: Vec<f32> = (0..1024).map(|i| if i == 1 { 1.0 } else { 0.0 }).collect();

    Mock::given(method("GET"))
        .and(path("/api/tags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "models": []
        })))
        .mount(&ollama_mock)
        .await;

    let ndjson_pull = concat!(
        "{\"status\":\"pulling manifest\"}\n",
        "{\"status\":\"downloading\",\"total\":639150592,\"completed\":319575296}\n",
        "{\"status\":\"downloading\",\"total\":639150592,\"completed\":639150592}\n",
        "{\"status\":\"success\"}\n"
    );
    Mock::given(method("POST"))
        .and(path("/api/pull"))
        .respond_with(ResponseTemplate::new(200).set_body_string(ndjson_pull))
        .mount(&ollama_mock)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "object": "list",
            "data": [{ "id": "qwen3-embedding:0.6b", "dimensions": 1024 }]
        })))
        .mount(&ollama_mock)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "object": "list",
            "data": [{ "object": "embedding", "index": 0, "embedding": vec_1024 }]
        })))
        .mount(&ollama_mock)
        .await;

    let exe_dir = scratch.join("exe");
    std::fs::create_dir_all(&exe_dir).unwrap();
    // Seed a stale `embedder.json` to verify switching to `ollama-qwen3` cleans it up (`JD-C-004`).
    std::fs::write(
        exe_dir.join("embedder.json"),
        r#"{"command":"llama-server","args":[],"port":8082}"#,
    )
    .unwrap();

    let gw = gateway(pool.clone());
    gw.embedder_manager
        .configure_for_tests(EmbedderManagerOptions {
            exe_dir: exe_dir.clone(),
            data_dir: scratch.join("data"),
            ollama_base_url: ollama_mock.uri(),
            in_docker_override: Some(false),
            free_disk_mb_override: Some(16_384),
            allow_loopback_http_for_tests: true,
            ..EmbedderManagerOptions::default()
        });
    let base = spawn_router(gw.clone()).await;
    let client = reqwest::Client::new();

    let st0: serde_json::Value = client
        .get(format!("{base}/v1/embedder/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st0["ollama_detected"], true);

    client
        .post(format!("{base}/v1/embedder/install"))
        .json(&serde_json::json!({ "preset": "ollama-qwen3" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let mut ready = false;
    for _ in 0..60 {
        let st: serde_json::Value = client
            .get(format!("{base}/v1/embedder/status"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if st["state"] == "ready" {
            ready = true;
            break;
        }
        assert_ne!(st["state"], "error", "unexpected ollama error: {st}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready);

    let live_cfg = gw.config();
    assert!(live_cfg.embed_enabled);
    assert_eq!(live_cfg.embed_url, format!("{}/v1", ollama_mock.uri()));
    assert_eq!(live_cfg.embed_model, "qwen3-embedding:0.6b");
    assert!(
        !exe_dir.join("embedder.json").exists(),
        "switching to Ollama must remove stale native embedder.json"
    );

    let mut backfilled = false;
    for _ in 0..60 {
        if store::count_embeddings(&pool, "test").await.unwrap_or(0) >= 1 {
            backfilled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(75)).await;
    }
    assert!(backfilled, "Ollama install must trigger automatic backfill");

    let _ = std::fs::remove_dir_all(&scratch);
}

#[sqlx::test(migrations = "../../migrations")]
async fn embedder_installer_adopt_cleans_embedder_json_and_exposes_local_services(pool: PgPool) {
    use sfoltire_gateway::embedder_manager::{
        write_embedder_json_atomic, EmbedderJsonDescriptor, EmbedderManagerOptions,
    };

    let scratch = std::env::temp_dir().join(format!("sfoltire-adopt-e2e-{}", uuid::Uuid::new_v4()));
    let exe_dir = scratch.join("exe");
    let data_dir = scratch.join("data");
    std::fs::create_dir_all(&exe_dir).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();

    // Seed a stale `embedder.json` to verify adopting an external embedder cleans it up.
    let stale_desc = EmbedderJsonDescriptor::new_llama_server(
        std::path::Path::new("/usr/bin/llama-server"),
        std::path::Path::new("/tmp/harrier.gguf"),
        8082,
        "last",
    );
    write_embedder_json_atomic(&exe_dir, &data_dir, &stale_desc).unwrap();
    assert!(exe_dir.join("embedder.json").exists());

    // Mock healthy loopback Harrier embedder.
    let emb_mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "ok": true,
            "model": "microsoft/harrier-oss-v1-0.6b",
            "dimensions": 1024
        })))
        .mount(&emb_mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{ "id": "microsoft/harrier-oss-v1-0.6b", "dimensions": 1024 }]
        })))
        .mount(&emb_mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/embeddings"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [{ "index": 0, "embedding": vec![0.03125f32; 1024] }]
        })))
        .mount(&emb_mock)
        .await;

    let cfg = Config {
        project: "test".to_string(),
        embed_enabled: false,
        embed_url: "http://127.0.0.1:1/v1".to_string(),
        upstream_max_ctx: Some(0),
        ..Config::default()
    };
    let gw = Gateway::for_tests(cfg, pool.clone());
    gw.embedder_manager
        .configure_for_tests(EmbedderManagerOptions {
            exe_dir: exe_dir.clone(),
            data_dir: data_dir.clone(),
            embedder_port: emb_mock.address().port(),
            in_docker_override: Some(false),
            ..EmbedderManagerOptions::default()
        });
    let base = spawn_router(gw.clone()).await;
    let client = reqwest::Client::new();

    // 1. Reject non-loopback / userinfo / arbitrary-path URLs on /v1/embedder/adopt.
    for bad in [
        "http://10.0.0.5:8082/v1",
        "http://user@127.0.0.1:8082/v1",
        "http://127.0.0.1:8082/admin",
    ] {
        let resp = client
            .post(format!("{base}/v1/embedder/adopt"))
            .json(&serde_json::json!({ "url": bad }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);
    }

    // 2. Adopt the running loopback Harrier embedder.
    let adopted: serde_json::Value = client
        .post(format!("{base}/v1/embedder/adopt"))
        .json(&serde_json::json!({ "url": emb_mock.uri() }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(adopted["adopted"], true);
    assert_eq!(adopted["embed_url"], format!("{}/v1", emb_mock.uri()));
    assert!(!exe_dir.join("embedder.json").exists());

    // 3. `/v1/embedder/status` reports ready + matching preset, and `/v1/local-services` marks active.
    let st: serde_json::Value = client
        .get(format!("{base}/v1/embedder/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["state"], "ready");
    assert_eq!(st["embedder_ok"], true);
    assert_eq!(st["active_matching_preset"], "harrier-q4");

    let services: serde_json::Value = client
        .get(format!("{base}/v1/local-services?refresh=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        services["active_embed_url"],
        format!("{}/v1", emb_mock.uri())
    );
    assert!(
        services["embedders"]
            .as_array()
            .is_some_and(|arr| arr.iter().any(|e| e["is_active"] == true)),
        "expected adopted embedder marked is_active in /v1/local-services: {services}"
    );

    let _ = std::fs::remove_dir_all(&scratch);
}
