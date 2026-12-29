//! Bi-temporal epistemic ledger (v1 + Truth Ledger v2 adjudication).
//!
//! Invariants enforced here (not just by the schema):
//!
//! * at most one live `VERIFIED_TRUE` per `(project, subject, predicate)`; a new
//!   verified value supersedes the previous one instead of overwriting it,
//! * `CLAIMED` facts never touch verified truth — they are hypotheses,
//! * `FALSIFIED` retires the live verified fact and leaves a tombstone,
//! * a change to a file listed in `depends_on_paths` marks facts `STALE`
//!   recursively, following path dependencies, `evidence_ref = 'fact:<id>'`,
//!   and `truth_edges` (`edge_kind = 'DEPENDS_ON'`),
//! * Truth Ledger v2: strict Witness Gating (`u.tier >= v.tier`), bounded ATMS
//!   scope isolation, hybrid anti-drift topic clustering, Rust-verified
//!   deterministic witnesses (`Tier 3`), and blind dual-pass swap adjudication.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;

use chrono::Utc;
use pgvector::HalfVector;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use sfoltire_core::truth_adjudication::{
    adjudicate_cluster_graph, build_blind_dossier, detect_contradiction,
    evaluate_dual_pass_verdict, extract_trgm_tokens, infer_model_family, normalize_scope_map,
    scope_hash_prefix, scope_map_from_json, scope_map_to_json, scopes_compatible,
    AdjudicationState, BlindCandidateInput, BlindDossier, DualPassVerdict, EvidenceTier, FactNode,
    Polarity, PropositionSnapshot, SlotMapping, TruthEdgeKind, TruthGraphEdge, VerifiedQuoteInput,
};

use crate::db::count::{execute_count_exact, CountExactRequest};
use crate::db::models::{BlackboardAuthorStat, BlackboardStats, NewFact, TruthAnswer, TruthFact};
use crate::embed::{to_storage_halfvec, EmbedClient};
use crate::error::GatewayError;

const ALLOWED: &[&str] = &[
    "VERIFIED_TRUE",
    "FALSIFIED",
    "SUPERSEDED",
    "CLAIMED",
    "STALE",
];

const TOPIC_EMBED_INSTRUCTION: &str = "Identify technical propositions about the same code mechanism, invariant, or failure mode regardless of affirmation or negation";

const TRUTH_FACT_COLUMNS: &str = "id, project, subject, predicate, value_json, truth_status, \
     supersedes_id, depends_on_paths, evidence_type, evidence_ref, \
     author_agent, author_model, session_id, confidence, \
     valid_from, invalidated_at, created_at, \
     adjudication_state, evidence_tier, scope_json, \
     topic_cluster_id, proposition_text, polarity, \
     falsifier_text, crux_cmd, author_family, \
     downgrade_reason, revoked_by, revoked_reason";

const TRUTH_FACT_COLUMNS_F: &str =
    "f.id, f.project, f.subject, f.predicate, f.value_json, f.truth_status, \
     f.supersedes_id, f.depends_on_paths, f.evidence_type, f.evidence_ref, \
     f.author_agent, f.author_model, f.session_id, f.confidence, \
     f.valid_from, f.invalidated_at, f.created_at, \
     f.adjudication_state, f.evidence_tier, f.scope_json, \
     f.topic_cluster_id, f.proposition_text, f.polarity, \
     f.falsifier_text, f.crux_cmd, f.author_family, \
     f.downgrade_reason, f.revoked_by, f.revoked_reason";

const WITNESS_COLUMNS: &str = "id, fact_id, witness_kind, granted_tier, source_event_id, \
     memory_block_id, file_path, span_start_line, span_end_line, \
     content_sha256, exit_code, verified_by_rust, \
     entailment_claim, asserted_by_agent, asserted_by_family, \
     verified_excerpt, verified_at";

const MAX_VERIFIED_EXCERPT_CHARS: usize = 1200;
const MAX_DRY_RUN_EXCERPT_CHARS: usize = 600;
const CURRENT_SELECTION_RULE: &str =
    "highest_active_tier: VERIFIED_TRUE > FALSIFIED > CONSENSUS_SUPPORTED > CLAIMED";

/// Calibrate confidence strictly against the epistemic `EvidenceTier`.
/// Callers omitting confidence pass the legacy sentinel `1.0`.
pub fn calibrate_confidence_for_tier(tier: i16, requested: f32) -> f32 {
    let is_sentinel_default =
        !requested.is_finite() || requested <= 0.0 || (requested - 1.0).abs() < f32::EPSILON;
    match tier {
        0 => {
            if is_sentinel_default {
                0.40
            } else {
                requested.clamp(0.0, 0.50)
            }
        }
        1 => {
            if is_sentinel_default {
                0.75
            } else {
                requested.clamp(0.55, 0.80)
            }
        }
        2 => {
            if is_sentinel_default {
                0.90
            } else {
                requested.clamp(0.70, 0.95)
            }
        }
        _ => {
            if is_sentinel_default {
                1.00
            } else {
                requested.clamp(0.95, 1.00)
            }
        }
    }
}

pub async fn report_fact(pool: &PgPool, fact: NewFact) -> Result<TruthFact, GatewayError> {
    let status = fact.truth_status.to_ascii_uppercase();
    if !ALLOWED.contains(&status.as_str()) {
        return Err(GatewayError::bad_request(format!(
            "invalid truth_status {status:?}; expected one of {ALLOWED:?}"
        )));
    }
    match status.as_str() {
        "SUPERSEDED" | "STALE" => {
            return Err(GatewayError::bad_request(
                "SUPERSEDED and STALE are derived states; report CLAIMED, VERIFIED_TRUE or FALSIFIED",
            ));
        }
        _ => {}
    }
    let evidence_tier: i16 = match status.as_str() {
        "VERIFIED_TRUE" | "FALSIFIED" => EvidenceTier::HumanAdjudicated.as_i16(),
        _ => EvidenceTier::LlmAssertion.as_i16(),
    };
    let confidence = calibrate_confidence_for_tier(evidence_tier, fact.confidence);
    let author_family = infer_model_family(&fact.author_model);
    let proposition_text = format!("{} {} = {}", fact.subject, fact.predicate, fact.value_json);
    let trgm_tokens = extract_trgm_tokens(&fact.subject, &fact.predicate, &proposition_text);

    let mut tx = pool.begin().await?;

    // Serialize concurrent multi-agent writes on the exact same
    // `(project, subject, predicate)` key even when no row exists yet (preventing
    // `idx_truth_active` unique violations under parallel Blackboard writers).
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1), hashtext($2 || ':' || $3))")
        .bind(&fact.project)
        .bind(&fact.subject)
        .bind(&fact.predicate)
        .execute(&mut *tx)
        .await?;

    let active_sql = format!(
        "SELECT {TRUTH_FACT_COLUMNS} \
         FROM truth_facts \
         WHERE project = $1 AND subject = $2 AND predicate = $3 \
           AND truth_status = 'VERIFIED_TRUE' AND invalidated_at IS NULL \
         ORDER BY created_at DESC \
         LIMIT 1 \
         FOR UPDATE"
    );
    let active = sqlx::query_as::<_, TruthFact>(&active_sql)
        .bind(&fact.project)
        .bind(&fact.subject)
        .bind(&fact.predicate)
        .fetch_optional(&mut *tx)
        .await?;

    // Idempotent re-verification: same value, same status → keep the existing
    // row and refresh evidence + optional author attribution.
    if let Some(existing) = &active {
        if status == "VERIFIED_TRUE" && existing.value_json == fact.value_json {
            let author_agent = if fact.author_agent.is_empty() {
                &existing.author_agent
            } else {
                &fact.author_agent
            };
            let author_model = if fact.author_model.is_empty() {
                &existing.author_model
            } else {
                &fact.author_model
            };
            let refreshed_family = infer_model_family(author_model);
            let session_id = fact.session_id.or(existing.session_id);
            let eff_tier = existing.evidence_tier.max(evidence_tier);
            let refreshed_confidence = calibrate_confidence_for_tier(eff_tier, fact.confidence);
            let update_sql = format!(
                "UPDATE truth_facts \
                 SET evidence_type = $2, evidence_ref = $3, \
                     depends_on_paths = $4, \
                     author_agent = $5, author_model = $6, author_family = $9, \
                     session_id = $7, confidence = $8, \
                     evidence_tier = GREATEST(evidence_tier, $10), \
                     adjudication_state = 'VERIFIED_TRUE' \
                 WHERE id = $1 \
                 RETURNING {TRUTH_FACT_COLUMNS}"
            );
            let refreshed = sqlx::query_as::<_, TruthFact>(&update_sql)
                .bind(existing.id)
                .bind(&fact.evidence_type)
                .bind(&fact.evidence_ref)
                .bind(&fact.depends_on_paths)
                .bind(author_agent)
                .bind(author_model)
                .bind(session_id)
                .bind(refreshed_confidence)
                .bind(&refreshed_family)
                .bind(evidence_tier)
                .fetch_one(&mut *tx)
                .await?;
            tx.commit().await?;
            return Ok(refreshed);
        }
    }

    // If a verified fact previously turned STALE (due to a file edit) and is now
    // being re-verified or falsified, link `supersedes_id` to that STALE row and
    // close its `invalidated_at` timestamp so the causal chain stays unbroken.
    let latest_stale_id =
        if active.is_none() && (status == "VERIFIED_TRUE" || status == "FALSIFIED") {
            sqlx::query_scalar::<_, i64>(
                r#"
                SELECT id
                FROM truth_facts
                WHERE project = $1 AND subject = $2 AND predicate = $3
                  AND truth_status = 'STALE' AND invalidated_at IS NULL
                ORDER BY created_at DESC, id DESC
                LIMIT 1
                "#,
            )
            .bind(&fact.project)
            .bind(&fact.subject)
            .bind(&fact.predicate)
            .fetch_optional(&mut *tx)
            .await?
        } else {
            None
        };

    // A verified value or a tombstone retires live hypotheses and unclosed STALE
    // rows for the same key.
    if status == "VERIFIED_TRUE" || status == "FALSIFIED" {
        sqlx::query(
            r#"
            UPDATE truth_facts
            SET truth_status = CASE WHEN truth_status = 'CLAIMED' THEN 'SUPERSEDED' ELSE truth_status END,
                adjudication_state = CASE WHEN truth_status = 'CLAIMED' THEN 'SUPERSEDED' ELSE adjudication_state END,
                invalidated_at = now()
            WHERE project = $1 AND subject = $2 AND predicate = $3
              AND truth_status IN ('CLAIMED', 'STALE') AND invalidated_at IS NULL
            "#,
        )
        .bind(&fact.project)
        .bind(&fact.subject)
        .bind(&fact.predicate)
        .execute(&mut *tx)
        .await?;
    }

    // Only VERIFIED_TRUE and FALSIFIED retire an active verified truth;
    // CLAIMED hypotheses coexist without touching live verified facts.
    let mutates_truth = matches!(status.as_str(), "VERIFIED_TRUE" | "FALSIFIED");
    let supersedes = if mutates_truth {
        active.as_ref().map(|f| f.id).or(latest_stale_id)
    } else {
        None
    };

    if mutates_truth {
        if let Some(existing) = &active {
            sqlx::query(
                r#"
                UPDATE truth_facts
                SET truth_status = 'SUPERSEDED',
                    adjudication_state = 'SUPERSEDED',
                    invalidated_at = now()
                WHERE id = $1
                "#,
            )
            .bind(existing.id)
            .execute(&mut *tx)
            .await?;
        }
    }

    let subordinate_claimed = status == "CLAIMED" && active.is_some();
    let initial_invalidated_at = if subordinate_claimed {
        Some(Utc::now())
    } else {
        None
    };
    let insert_sql = format!(
        "INSERT INTO truth_facts \
            (project, subject, predicate, predicate_base, proposition_text, value_json, \
             truth_status, adjudication_state, evidence_tier, supersedes_id, \
             depends_on_paths, evidence_type, evidence_ref, \
             author_agent, author_model, author_family, session_id, confidence, \
             trgm_tokens, valid_from, invalidated_at) \
         VALUES ($1, $2, $3, $3, $4, $5, $6, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, now(), $18) \
         RETURNING {TRUTH_FACT_COLUMNS}"
    );
    let inserted = sqlx::query_as::<_, TruthFact>(&insert_sql)
        .bind(&fact.project)
        .bind(&fact.subject)
        .bind(&fact.predicate)
        .bind(&proposition_text)
        .bind(&fact.value_json)
        .bind(&status)
        .bind(evidence_tier)
        .bind(supersedes)
        .bind(&fact.depends_on_paths)
        .bind(&fact.evidence_type)
        .bind(&fact.evidence_ref)
        .bind(&fact.author_agent)
        .bind(&fact.author_model)
        .bind(&author_family)
        .bind(fact.session_id)
        .bind(confidence)
        .bind(&trgm_tokens)
        .bind(initial_invalidated_at)
        .fetch_one(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(inserted)
}

/// Explicit revocation label for rows returned when revoked rows are included.
/// `superseded_by` points forward to the newer fact that retired this row
/// (unlike `fact.supersedes_id`, which points backward to an older row).
pub fn format_revoked_tag(fact: &TruthFact, superseded_by: Option<i64>) -> Option<String> {
    let ts = fact.invalidated_at?;
    let sup = superseded_by.map_or_else(|| "none".to_string(), |id| id.to_string());
    Some(format!(
        "[REVOKED {} | superseded_by={sup}]",
        ts.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    ))
}

/// Resolve forward `superseded_by` pointers and populate `revoked_tag` in one
/// batched query for any revoked rows (`invalidated_at.is_some()`) in `rows`.
pub async fn annotate_revoked_facts(
    pool: &PgPool,
    rows: &mut [TruthFact],
) -> Result<(), GatewayError> {
    let revoked_ids: Vec<i64> = rows
        .iter()
        .filter(|r| r.invalidated_at.is_some())
        .map(|r| r.id)
        .collect();
    if revoked_ids.is_empty() {
        return Ok(());
    }

    let pairs: Vec<(i64, Option<i64>)> = sqlx::query_as(
        r#"
        SELECT f.id,
               COALESCE(
                   (SELECT c.id FROM truth_facts c
                    WHERE c.supersedes_id = f.id
                    ORDER BY c.id DESC LIMIT 1),
                   (SELECT a.id FROM truth_facts a
                    WHERE a.project = f.project
                      AND a.subject = f.subject
                      AND a.predicate = f.predicate
                      AND a.invalidated_at IS NULL
                      AND a.truth_status IN ('VERIFIED_TRUE', 'FALSIFIED')
                      AND a.id <> f.id
                    ORDER BY a.id DESC LIMIT 1)
               ) AS superseded_by_id
        FROM truth_facts f
        WHERE f.id = ANY($1::bigint[])
        "#,
    )
    .bind(&revoked_ids)
    .fetch_all(pool)
    .await?;

    let map: HashMap<i64, Option<i64>> = pairs.into_iter().collect();
    for fact in rows.iter_mut() {
        if fact.invalidated_at.is_some() {
            let sup_by = map.get(&fact.id).copied().flatten();
            fact.superseded_by = sup_by;
            fact.revoked_tag = format_revoked_tag(fact, sup_by);
        }
    }
    Ok(())
}

/// Current belief plus live history (`invalidated_at IS NULL` by default).
pub async fn truth_query(
    pool: &PgPool,
    project: &str,
    subject: &str,
    predicate: Option<&str>,
) -> Result<TruthAnswer, GatewayError> {
    truth_query_with_options(pool, project, subject, predicate, false).await
}

/// Current belief plus history and contested claims, filtering `invalidated_at IS NULL`
/// by default.
pub async fn truth_query_with_options(
    pool: &PgPool,
    project: &str,
    subject: &str,
    predicate: Option<&str>,
    include_revoked: bool,
) -> Result<TruthAnswer, GatewayError> {
    let query_sql = format!(
        "SELECT {TRUTH_FACT_COLUMNS} \
         FROM truth_facts \
         WHERE project = $1 AND subject = $2 \
           AND ($3::text IS NULL OR predicate = $3 OR predicate_base = $3) \
           AND ($4::bool OR invalidated_at IS NULL) \
         ORDER BY (invalidated_at IS NULL) DESC, evidence_tier DESC, created_at DESC, id DESC"
    );
    let mut rows = sqlx::query_as::<_, TruthFact>(&query_sql)
        .bind(project)
        .bind(subject)
        .bind(predicate)
        .bind(include_revoked)
        .fetch_all(pool)
        .await?;

    if include_revoked {
        annotate_revoked_facts(pool, &mut rows).await?;
    }

    let contested: Vec<TruthFact> = rows
        .iter()
        .filter(|f| {
            f.invalidated_at.is_none() && f.adjudication_state.eq_ignore_ascii_case("CONTESTED")
        })
        .cloned()
        .collect();

    let current = rows
        .iter()
        .find(|f| f.invalidated_at.is_none() && f.truth_status == "VERIFIED_TRUE")
        .or_else(|| {
            rows.iter()
                .find(|f| f.invalidated_at.is_none() && f.truth_status == "FALSIFIED")
        })
        .or_else(|| {
            rows.iter().find(|f| {
                f.invalidated_at.is_none()
                    && f.adjudication_state
                        .eq_ignore_ascii_case("CONSENSUS_SUPPORTED")
            })
        })
        .or_else(|| {
            rows.iter()
                .find(|f| f.invalidated_at.is_none() && f.truth_status == "CLAIMED")
        })
        .cloned();

    let stale_fact = if current.is_none() {
        rows.iter()
            .find(|f| f.invalidated_at.is_none() && f.truth_status == "STALE")
            .cloned()
    } else {
        None
    };

    let active_ids: Vec<i64> = rows
        .iter()
        .filter(|f| f.invalidated_at.is_none())
        .map(|f| f.id)
        .collect();
    let scope_qualifications = if active_ids.is_empty() {
        Vec::new()
    } else {
        let qual_sql = format!(
            "SELECT DISTINCT {TRUTH_FACT_COLUMNS_F} \
             FROM truth_facts f \
             JOIN truth_edges e ON e.src_fact_id = f.id \
             WHERE e.project = $1 \
               AND e.dst_fact_id = ANY($2::bigint[]) \
               AND e.edge_kind = 'QUALIFIES_SCOPE' \
               AND e.invalidated_at IS NULL \
               AND f.invalidated_at IS NULL \
             ORDER BY f.evidence_tier DESC, f.created_at DESC, f.id DESC"
        );
        sqlx::query_as::<_, TruthFact>(&qual_sql)
            .bind(project)
            .bind(&active_ids)
            .fetch_all(pool)
            .await?
    };

    let history = rows
        .into_iter()
        .filter(|f| Some(f.id) != current.as_ref().map(|c| c.id))
        .collect();

    Ok(TruthAnswer {
        current,
        stale_fact,
        history,
        contested,
        scope_qualifications,
        current_selection_rule: Some(CURRENT_SELECTION_RULE.to_string()),
    })
}

/// Mark every live fact that depends (directly or transitively) on any of
/// `changed_paths` as `STALE` (following `depends_on_paths`, `evidence_ref =
/// 'fact:<id>'`, and `truth_edges` `DEPENDS_ON`), syncing both `truth_status`
/// and `adjudication_state`. Returns the affected fact ids.
pub async fn propagate_stale(
    pool: &PgPool,
    project: &str,
    changed_paths: &[String],
) -> Result<Vec<i64>, GatewayError> {
    if changed_paths.is_empty() {
        return Ok(Vec::new());
    }

    let ids = sqlx::query_scalar::<_, i64>(
        r#"
        WITH RECURSIVE seeds AS (
            SELECT id, subject
            FROM truth_facts
            WHERE project = $1
              AND (truth_status = 'VERIFIED_TRUE' OR adjudication_state = 'CONSENSUS_SUPPORTED')
              AND invalidated_at IS NULL
              AND (
                    depends_on_paths && $2::text[]
                 OR EXISTS (
                        SELECT 1
                        FROM unnest(COALESCE(depends_on_paths, '{}'::text[])) AS dp(p),
                             unnest($2::text[]) AS cp(p)
                        WHERE dp.p <> '' AND cp.p <> ''
                          AND (
                                dp.p = cp.p
                             OR right(cp.p, length(dp.p) + 1) = '/' || dp.p
                             OR right(dp.p, length(cp.p) + 1) = '/' || cp.p
                          )
                    )
                 OR EXISTS (
                        SELECT 1
                        FROM truth_witnesses w,
                             unnest($2::text[]) AS cp(p)
                        WHERE w.project = $1
                          AND w.fact_id = truth_facts.id
                          AND w.invalidated_at IS NULL
                          AND w.file_path IS NOT NULL
                          AND w.file_path <> ''
                          AND cp.p <> ''
                          AND (
                                w.file_path = cp.p
                             OR right(cp.p, length(w.file_path) + 1) = '/' || w.file_path
                             OR right(w.file_path, length(cp.p) + 1) = '/' || cp.p
                          )
                    )
              )
        ), cascade AS (
            SELECT id, subject FROM seeds
            UNION
            SELECT f.id, f.subject
            FROM truth_facts f
            JOIN cascade c
              ON f.project = $1
             AND f.invalidated_at IS NULL
             AND (
                   ((f.truth_status = 'VERIFIED_TRUE' OR f.adjudication_state = 'CONSENSUS_SUPPORTED') AND (
                       f.depends_on_paths && ARRAY[c.subject]
                    OR f.evidence_ref = 'fact:' || c.id::text
                   ))
                OR EXISTS (
                       SELECT 1
                       FROM truth_edges e
                       WHERE e.project = $1
                         AND e.invalidated_at IS NULL
                         AND e.edge_kind = 'DEPENDS_ON'
                         AND e.src_fact_id = c.id
                         AND e.dst_fact_id = f.id
                   )
             )
        )
        UPDATE truth_facts
        SET truth_status = 'STALE',
            adjudication_state = 'STALE'
        WHERE id IN (SELECT id FROM cascade)
        RETURNING id
        "#,
    )
    .bind(project)
    .bind(changed_paths)
    .fetch_all(pool)
    .await?;

    Ok(ids)
}

/// Explicitly retire a fact (e.g. the whole project was re-indexed).
pub async fn invalidate_fact(
    pool: &PgPool,
    id: i64,
    status: &str,
) -> Result<Option<TruthFact>, GatewayError> {
    let status = status.to_ascii_uppercase();
    if !matches!(status.as_str(), "FALSIFIED" | "SUPERSEDED" | "STALE") {
        return Err(GatewayError::bad_request(
            "invalidate_fact accepts FALSIFIED, SUPERSEDED or STALE",
        ));
    }
    let sql = format!(
        "UPDATE truth_facts \
         SET truth_status = $2, adjudication_state = $2, invalidated_at = now() \
         WHERE id = $1 \
         RETURNING {TRUTH_FACT_COLUMNS}"
    );
    let fact = sqlx::query_as::<_, TruthFact>(&sql)
        .bind(id)
        .bind(&status)
        .fetch_optional(pool)
        .await?;
    Ok(fact)
}

/// Multi-agent Blackboard telemetry rollup for a project (`LbMAS` / `Blackboard`).
pub async fn blackboard_stats(
    pool: &PgPool,
    project: &str,
) -> Result<BlackboardStats, GatewayError> {
    let counts = sqlx::query_as::<_, (i64, i64, i64, i64, i64, i64, i64, i64)>(
        r#"
        SELECT
            COUNT(*)::bigint AS total_facts,
            COUNT(*) FILTER (WHERE truth_status = 'VERIFIED_TRUE' AND invalidated_at IS NULL)::bigint AS verified_true,
            COUNT(*) FILTER (WHERE truth_status = 'CLAIMED' AND invalidated_at IS NULL)::bigint AS claimed,
            COUNT(*) FILTER (WHERE adjudication_state = 'CONTESTED' AND invalidated_at IS NULL)::bigint AS contested,
            COUNT(*) FILTER (WHERE adjudication_state = 'CONSENSUS_SUPPORTED' AND invalidated_at IS NULL)::bigint AS consensus_supported,
            COUNT(*) FILTER (WHERE truth_status = 'FALSIFIED' AND invalidated_at IS NULL)::bigint AS falsified,
            COUNT(*) FILTER (WHERE truth_status = 'SUPERSEDED')::bigint AS superseded,
            COUNT(*) FILTER (WHERE truth_status = 'STALE')::bigint AS stale
        FROM truth_facts
        WHERE project = $1
        "#,
    )
    .bind(project)
    .fetch_one(pool)
    .await?;

    let distinct_agents = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT COUNT(DISTINCT agent)::bigint
        FROM (
            SELECT NULLIF(author_agent, '') AS agent FROM truth_facts WHERE project = $1
            UNION
            SELECT NULLIF(asserted_by_agent, '') AS agent FROM truth_witnesses WHERE project = $1
        ) a
        WHERE agent IS NOT NULL
        "#,
    )
    .bind(project)
    .fetch_one(pool)
    .await?;

    let distinct_models = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT COUNT(DISTINCT model)::bigint
        FROM (
            SELECT NULLIF(author_model, '') AS model FROM truth_facts WHERE project = $1
            UNION
            SELECT NULLIF(judge_model, '') AS model FROM truth_adjudications WHERE project = $1
        ) m
        WHERE model IS NOT NULL
        "#,
    )
    .bind(project)
    .fetch_one(pool)
    .await?;

    let cross_agent_resolutions = sqlx::query_scalar::<_, i64>(
        r#"
        SELECT COUNT(DISTINCT fact_id)::bigint
        FROM (
            SELECT cur.id AS fact_id
            FROM truth_facts cur
            WHERE cur.project = $1
              AND cur.truth_status IN ('VERIFIED_TRUE', 'FALSIFIED')
              AND cur.author_agent <> ''
              AND EXISTS (
                  SELECT 1
                  FROM truth_facts prev
                  WHERE prev.project = cur.project
                    AND prev.id <> cur.id
                    AND (
                          (prev.subject = cur.subject AND prev.predicate = cur.predicate AND prev.id < cur.id)
                       OR (cur.topic_cluster_id IS NOT NULL AND prev.topic_cluster_id = cur.topic_cluster_id)
                    )
                    AND prev.author_agent <> ''
                    AND prev.author_agent <> cur.author_agent
              )
            UNION
            SELECT w.fact_id
            FROM truth_witnesses w
            JOIN truth_facts f ON f.id = w.fact_id
            WHERE w.project = $1
              AND w.invalidated_at IS NULL
              AND f.author_agent <> ''
              AND w.asserted_by_agent <> ''
              AND w.asserted_by_agent <> f.author_agent
            UNION
            SELECT unnest(a.candidate_fact_ids) AS fact_id
            FROM truth_adjudications a
            WHERE a.project = $1
              AND a.swap_consistent IS NOT NULL
            UNION
            SELECT e.dst_fact_id AS fact_id
            FROM truth_edges e
            JOIN truth_facts src ON src.id = e.src_fact_id
            JOIN truth_facts dst ON dst.id = e.dst_fact_id
            WHERE e.project = $1
              AND e.invalidated_at IS NULL
              AND e.edge_kind IN ('ATTACKS', 'SUPPORTS', 'QUALIFIES_SCOPE')
              AND (
                    (src.author_agent <> '' AND dst.author_agent <> '' AND src.author_agent <> dst.author_agent)
                 OR (src.author_family <> '' AND dst.author_family <> '' AND src.author_family <> dst.author_family)
              )
        ) r
        "#,
    )
    .bind(project)
    .fetch_one(pool)
    .await?;

    let authors = sqlx::query_as::<_, BlackboardAuthorStat>(
        r#"
        SELECT
            author_agent,
            author_model,
            COUNT(*)::bigint AS total_facts,
            COUNT(*) FILTER (WHERE truth_status = 'VERIFIED_TRUE')::bigint AS verified_true,
            COUNT(*) FILTER (WHERE truth_status = 'CLAIMED')::bigint AS claimed,
            COUNT(*) FILTER (WHERE truth_status = 'FALSIFIED')::bigint AS falsified
        FROM truth_facts
        WHERE project = $1 AND (author_agent <> '' OR author_model <> '')
        GROUP BY author_agent, author_model
        ORDER BY total_facts DESC, author_agent, author_model
        LIMIT 50
        "#,
    )
    .bind(project)
    .fetch_all(pool)
    .await?;

    Ok(BlackboardStats {
        project: project.to_string(),
        total_facts: counts.0,
        verified_true: counts.1,
        claimed: counts.2,
        contested: counts.3,
        consensus_supported: counts.4,
        falsified: counts.5,
        superseded: counts.6,
        stale: counts.7,
        distinct_agents,
        distinct_models,
        cross_agent_resolutions,
        authors,
    })
}

/// Convenience used by the indexer: a fact whose validity is anchored to files.
pub fn paths_for_project(root: &std::path::Path, files: &[String]) -> Vec<String> {
    files
        .iter()
        .map(|f| {
            root.join(f)
                .to_string_lossy()
                .trim_start_matches("./")
                .to_string()
        })
        .collect()
}

pub fn now() -> chrono::DateTime<Utc> {
    Utc::now()
}

// ── Truth Ledger v2: Witnesses, Anti-Drift Clustering & Adjudication ────────

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct WitnessRecord {
    pub id: i64,
    pub fact_id: i64,
    pub witness_kind: String,
    pub granted_tier: i16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_event_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_block_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span_start_line: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span_end_line: Option<i32>,
    pub content_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub verified_by_rust: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entailment_claim: Option<String>,
    #[serde(default)]
    pub asserted_by_agent: String,
    #[serde(default)]
    pub asserted_by_family: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_excerpt: Option<String>,
    pub verified_at: chrono::DateTime<Utc>,
}

#[derive(Debug, Clone, Default)]
pub struct WitnessMeta<'a> {
    pub entailment_claim: Option<&'a str>,
    pub asserted_by_agent: &'a str,
    pub asserted_by_family: &'a str,
}

#[derive(Debug, Clone)]
pub struct McpReportOutcome {
    pub fact: TruthFact,
    pub downgraded_to_claimed: bool,
    pub downgrade_note: Option<String>,
    pub witness: Option<WitnessRecord>,
    pub next_step_hint: Option<String>,
}

/// Non-blocking guidance when a `CLAIMED` fact carries free-form prose in
/// `evidence_ref` instead of a deterministic witness prefix (`mem:`, `code:`,
/// `file:`, `event:`, `count_exact:`).
pub fn claimed_prose_next_step_hint(
    truth_status: &str,
    evidence_ref: &str,
    fact_id: i64,
) -> Option<String> {
    if !truth_status.trim().eq_ignore_ascii_case("CLAIMED") {
        return None;
    }
    let ev = evidence_ref.trim();
    if ev.is_empty() {
        return None;
    }
    let lower = ev.to_ascii_lowercase();
    let is_structured_witness = ["mem:", "code:", "file:", "event:", "count_exact:"]
        .iter()
        .any(|prefix| lower.starts_with(prefix));
    if is_structured_witness {
        return None;
    }
    Some(format!(
        "Free-form prose in evidence_ref does not verify fact #{fact_id}; it remains CLAIMED (Tier 0). \
         Next step: call truth_adjudicate(op=\"dry_run\" | \"witness\" | \"challenge\") with fact_id={fact_id} \
         and a deterministic witness (mem:<id>, code:<id>, file:<path>[#Lx-Ly], event:<id>, or count_exact:<mode>:<pattern>:<N>)."
    ))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WitnessFragment {
    None,
    LineSpan(i32, i32),
    JsonPointer {
        pointer: String,
        expected: Option<String>,
    },
}

fn parse_witness_fragment(frag: Option<&str>) -> Result<WitnessFragment, String> {
    let Some(raw) = frag.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(WitnessFragment::None);
    };
    if let Some(rest) = raw
        .strip_prefix("json:")
        .or_else(|| raw.strip_prefix("JSON:"))
    {
        let (ptr_raw, expected) = match rest.split_once('=') {
            Some((p, exp)) => (p.trim(), Some(exp.trim().to_string())),
            None => (rest.trim(), None),
        };
        if !ptr_raw.starts_with('/') {
            return Err(format!(
                "invalid JSON pointer '#{raw}'; expected RFC 6901 pointer starting with '/' (e.g. #json:/path/to/field[=expected])"
            ));
        }
        return Ok(WitnessFragment::JsonPointer {
            pointer: ptr_raw.to_string(),
            expected,
        });
    }
    let cleaned = raw.trim_start_matches(['L', 'l']);
    let parsed = if let Some((a, b)) = cleaned.split_once('-') {
        let s = a.trim().trim_start_matches(['L', 'l']).parse::<i32>().ok();
        let e = b.trim().trim_start_matches(['L', 'l']).parse::<i32>().ok();
        match (s, e) {
            (Some(start), Some(end)) => Some((start, end)),
            _ => None,
        }
    } else {
        cleaned.parse::<i32>().ok().map(|s| (s, s))
    };
    match parsed {
        Some((s, e)) if s >= 1 && e >= 1 && s <= e => Ok(WitnessFragment::LineSpan(s, e)),
        Some((s, e)) => Err(format!(
            "invalid line span L{s}-L{e}; expected 1 <= start <= end"
        )),
        None => Err(format!(
            "invalid fragment '#{raw}'; expected #L<start>[-L<end>] or #json:/pointer[=expected]"
        )),
    }
}

/// Parse `mem:<id>` / `code:<id>` with optional `#L<start>[-L<end>]` or `#json:/ptr[=expected]`.
/// Returns `Ok(None)` when `raw` does not start with `mem:` or `code:`.
fn parse_mem_citation_checked(raw: &str) -> Result<Option<(String, WitnessFragment)>, String> {
    let trimmed = raw.trim();
    if !(trimmed.starts_with("mem:") || trimmed.starts_with("code:")) {
        return Ok(None);
    }
    let (id_part, frag_part) = match trimmed.split_once('#') {
        Some((id, sp)) => (id.trim(), Some(sp.trim())),
        None => (trimmed, None),
    };
    let prefix_len = if id_part.starts_with("code:") { 5 } else { 4 };
    if id_part.len() <= prefix_len {
        return Err(format!(
            "invalid citation '{trimmed}'; expected non-empty id after mem:/code:"
        ));
    }
    let frag = parse_witness_fragment(frag_part)?;
    Ok(Some((id_part.to_string(), frag)))
}

/// Fail-closed line-span slicer. Never returns the full block when a requested
/// `#Lx-Ly` span falls outside `[base, base + line_count - 1]`.
pub fn slice_lines_for_span_checked(
    raw: &str,
    base_line: i32,
    start: Option<i32>,
    end: Option<i32>,
) -> Result<(String, i32, i32), String> {
    let base = base_line.max(1);
    let line_count = raw.lines().count().max(1) as i32;
    let block_end = base + line_count - 1;
    let (s, e) = match (start, end) {
        (None, None) => return Ok((raw.to_string(), base, block_end)),
        (Some(s), Some(e)) => (s, e),
        (Some(s), None) => (s, s),
        (None, Some(_)) => {
            return Err(format!(
                "invalid line span: missing start line for block covering L{base}-L{block_end}"
            ));
        }
    };
    if s < 1 || e < 1 || s > e {
        return Err(format!(
            "invalid line span L{s}-L{e}; expected 1 <= start <= end for block covering L{base}-L{block_end}"
        ));
    }
    if s < base || e > block_end {
        return Err(format!(
            "requested span L{s}-L{e} is out of bounds for block covering L{base}-L{block_end}"
        ));
    }
    let selected: Vec<&str> = raw
        .lines()
        .enumerate()
        .filter_map(|(idx, line)| {
            let abs = base + idx as i32;
            if abs >= s && abs <= e {
                Some(line)
            } else {
                None
            }
        })
        .collect();
    if selected.is_empty() {
        return Err(format!(
            "requested span L{s}-L{e} is out of bounds for block covering L{base}-L{block_end}"
        ));
    }
    Ok((selected.join("\n"), s, e))
}

fn eval_json_pointer(
    raw: &str,
    pointer: &str,
    expected: Option<&str>,
) -> Result<(String, String), String> {
    let doc: serde_json::Value = serde_json::from_str(raw)
        .map_err(|e| format!("content is not valid JSON for selector '#json:{pointer}': {e}"))?;
    let Some(val) = doc.pointer(pointer) else {
        return Err(format!("JSON pointer '{pointer}' not found in content"));
    };
    let canonical = match val {
        serde_json::Value::String(s) => s.clone(),
        _ => serde_json::to_string(val).unwrap_or_else(|_| val.to_string()),
    };
    if let Some(exp) = expected {
        let matched = val.as_str().is_some_and(|s| s == exp)
            || serde_json::to_string(val).ok().as_deref() == Some(exp);
        if !matched {
            return Err(format!(
                "JSON pointer '{pointer}' value mismatch: actual={canonical}, expected={exp}"
            ));
        }
    }
    let hash_payload = format!("{pointer}={canonical}");
    let sha = hex::encode(Sha256::digest(hash_payload.as_bytes()));
    let excerpt =
        sfoltire_core::truncate_chars(&format!("{pointer} = {canonical}"), 800).to_string();
    Ok((sha, excerpt))
}

fn block_line_bounds(raw: &str, base_line: i32) -> (i32, i32) {
    let base = base_line.max(1);
    let line_count = raw.lines().count().max(1) as i32;
    (base, base + line_count - 1)
}

enum VerifiedProbe {
    Witness {
        witness_kind: &'static str,
        granted_tier: i16,
        source_event_id: Option<i64>,
        memory_block_id: Option<String>,
        file_path: Option<String>,
        available_line_range: Option<(i32, i32)>,
        span_start_line: Option<i32>,
        span_end_line: Option<i32>,
        content_sha256: String,
        exit_code: Option<i32>,
        verified_excerpt: String,
    },
    VerifiedParentFact {
        parent_fact_id: i64,
    },
}

enum ProbeResult {
    Verified(VerifiedProbe),
    NotWitnessSyntax,
    Failed {
        reason: String,
        resolved_block_id: Option<String>,
        resolved_file_path: Option<String>,
        available_line_range: Option<(i32, i32)>,
    },
}

fn apply_fragment_to_block(
    found_id: String,
    path: String,
    line_start: i32,
    raw_content: &str,
    fragment: &WitnessFragment,
) -> ProbeResult {
    let (base, block_end) = block_line_bounds(raw_content, line_start);
    let file_path = if path.is_empty() { None } else { Some(path) };
    match fragment {
        WitnessFragment::None => {
            let sha = hex::encode(Sha256::digest(raw_content.as_bytes()));
            let excerpt =
                sfoltire_core::truncate_chars(raw_content, MAX_VERIFIED_EXCERPT_CHARS).to_string();
            ProbeResult::Verified(VerifiedProbe::Witness {
                witness_kind: "AST_SPAN_SHA256",
                granted_tier: EvidenceTier::DeterministicWitness.as_i16(),
                source_event_id: None,
                memory_block_id: Some(found_id),
                file_path,
                available_line_range: Some((base, block_end)),
                span_start_line: Some(base),
                span_end_line: Some(block_end),
                content_sha256: sha,
                exit_code: None,
                verified_excerpt: excerpt,
            })
        }
        WitnessFragment::LineSpan(s, e) => {
            match slice_lines_for_span_checked(raw_content, line_start, Some(*s), Some(*e)) {
                Ok((sliced, sel_s, sel_e)) => {
                    let sha = hex::encode(Sha256::digest(sliced.as_bytes()));
                    let excerpt =
                        sfoltire_core::truncate_chars(&sliced, MAX_VERIFIED_EXCERPT_CHARS)
                            .to_string();
                    ProbeResult::Verified(VerifiedProbe::Witness {
                        witness_kind: "AST_SPAN_SHA256",
                        granted_tier: EvidenceTier::DeterministicWitness.as_i16(),
                        source_event_id: None,
                        memory_block_id: Some(found_id),
                        file_path,
                        available_line_range: Some((base, block_end)),
                        span_start_line: Some(sel_s),
                        span_end_line: Some(sel_e),
                        content_sha256: sha,
                        exit_code: None,
                        verified_excerpt: excerpt,
                    })
                }
                Err(reason) => ProbeResult::Failed {
                    reason,
                    resolved_block_id: Some(found_id),
                    resolved_file_path: file_path,
                    available_line_range: Some((base, block_end)),
                },
            }
        }
        WitnessFragment::JsonPointer { pointer, expected } => {
            match eval_json_pointer(raw_content, pointer, expected.as_deref()) {
                Ok((sha, excerpt)) => ProbeResult::Verified(VerifiedProbe::Witness {
                    witness_kind: "AST_SPAN_SHA256",
                    granted_tier: EvidenceTier::DeterministicWitness.as_i16(),
                    source_event_id: None,
                    memory_block_id: Some(found_id),
                    file_path,
                    available_line_range: Some((base, block_end)),
                    span_start_line: Some(base),
                    span_end_line: Some(block_end),
                    content_sha256: sha,
                    exit_code: None,
                    verified_excerpt: excerpt,
                }),
                Err(reason) => ProbeResult::Failed {
                    reason,
                    resolved_block_id: Some(found_id),
                    resolved_file_path: file_path,
                    available_line_range: Some((base, block_end)),
                },
            }
        }
    }
}

async fn resolve_canonical_file_path(
    pool: &PgPool,
    project: &str,
    raw_path: &str,
) -> Result<Result<String, String>, GatewayError> {
    let query_norm = sfoltire_core::ast_eviction::normalize_ast_path(raw_path);
    if query_norm.is_empty() {
        return Ok(Err(format!("invalid empty file witness path '{raw_path}'")));
    }
    let candidates: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT DISTINCT path FROM (
            SELECT path FROM memory_blocks WHERE project = $1 AND path <> '' AND symbol = ''
            UNION
            SELECT path FROM indexed_files WHERE project = $1 AND path <> ''
        ) p
        ORDER BY path ASC
        "#,
    )
    .bind(project)
    .fetch_all(pool)
    .await?;

    let mut by_norm: BTreeMap<String, String> = BTreeMap::new();
    for cand in candidates {
        let cand_norm = sfoltire_core::ast_eviction::normalize_ast_path(&cand);
        if sfoltire_core::refold::ends_with_segments(&cand_norm, &query_norm) {
            by_norm.entry(cand_norm).or_insert(cand);
        }
    }

    match by_norm.len() {
        0 => Ok(Err(format!(
            "file witness '{raw_path}' not found in project '{project}'"
        ))),
        1 => Ok(Ok(by_norm.into_values().next().expect("single match"))),
        n => {
            let sample = by_norm.into_values().take(5).collect::<Vec<_>>().join(", ");
            Ok(Err(format!(
                "ambiguous file witness '{raw_path}' matched {n} files: {sample}; specify a longer path suffix"
            )))
        }
    }
}

fn parse_count_exact_witness(raw: &str) -> Result<(String, Option<String>, String, i64), String> {
    let Some((mode_and_pat, expected_str)) = raw.rsplit_once(':') else {
        return Err(
            "invalid count_exact witness; expected count_exact:<mode>[@<scope>]:<pattern>:<expected_int>"
                .to_string(),
        );
    };
    let expected_count = expected_str
        .trim()
        .parse::<i64>()
        .map_err(|_| format!("invalid expected integer '{expected_str}' in count_exact witness"))?;
    let Some((mode_and_scope, pattern)) = mode_and_pat.split_once(':') else {
        return Err(
            "invalid count_exact witness; expected count_exact:<mode>[@<scope>]:<pattern>:<expected_int>"
                .to_string(),
        );
    };
    let (mode, scope) = match mode_and_scope.split_once('@') {
        Some((m, sc)) => {
            let sc_trim = sc.trim();
            if !matches!(
                sc_trim,
                "canonical_corpus"
                    | "session_blocks"
                    | "ast_symbols"
                    | "code_edges"
                    | "indexed_files"
            ) {
                return Err(format!(
                    "invalid count_exact scope '{sc_trim}'; expected canonical_corpus, session_blocks, ast_symbols, code_edges, or indexed_files"
                ));
            }
            (m.trim().to_string(), Some(sc_trim.to_string()))
        }
        None => (mode_and_scope.trim().to_string(), None),
    };
    if mode.is_empty() {
        return Err("invalid count_exact witness: mode must not be empty".to_string());
    }
    Ok((mode, scope, pattern.to_string(), expected_count))
}

/// Deterministically verify a witness reference against PostgreSQL state.
async fn probe_witness_ref(
    pool: &PgPool,
    project: &str,
    witness_ref: &str,
    allow_fact_inheritance: bool,
) -> Result<ProbeResult, GatewayError> {
    let trimmed = witness_ref.trim();
    if trimmed.is_empty() {
        return Ok(ProbeResult::NotWitnessSyntax);
    }

    // 1. AST_SPAN_SHA256 via `mem:<id>[#Lx-Ly | #json:/ptr[=expected]]` or `code:<id>[...]`
    if trimmed.starts_with("mem:") || trimmed.starts_with("code:") {
        let (mem_id, fragment) = match parse_mem_citation_checked(trimmed) {
            Ok(Some(pair)) => pair,
            Ok(None) => return Ok(ProbeResult::NotWitnessSyntax),
            Err(reason) => {
                return Ok(ProbeResult::Failed {
                    reason,
                    resolved_block_id: None,
                    resolved_file_path: None,
                    available_line_range: None,
                });
            }
        };
        let row: Option<(String, String, i32, i32, String)> = sqlx::query_as(
            r#"
            SELECT mem_id, path, line_start, line_end, raw_content
            FROM memory_blocks
            WHERE project = $1 AND mem_id = $2
            LIMIT 1
            "#,
        )
        .bind(project)
        .bind(&mem_id)
        .fetch_optional(pool)
        .await?;

        return match row {
            Some((found_id, path, line_start, _line_end, raw_content)) => Ok(
                apply_fragment_to_block(found_id, path, line_start, &raw_content, &fragment),
            ),
            None => Ok(ProbeResult::Failed {
                reason: format!("memory block '{mem_id}' not found in project '{project}'"),
                resolved_block_id: None,
                resolved_file_path: None,
                available_line_range: None,
            }),
        };
    }

    // 2. AST_SPAN_SHA256 via `file:<path>[#Lx-Ly | #json:/ptr[=expected]]`
    if let Some(rest) = trimmed.strip_prefix("file:") {
        let rest = rest.trim();
        let (raw_path, frag_str) = match rest.split_once('#') {
            Some((p, f)) => (p.trim(), Some(f.trim())),
            None => (rest, None),
        };
        if raw_path.is_empty() {
            return Ok(ProbeResult::Failed {
                reason: "invalid file witness: path must not be empty".to_string(),
                resolved_block_id: None,
                resolved_file_path: None,
                available_line_range: None,
            });
        }
        let fragment = match parse_witness_fragment(frag_str) {
            Ok(f) => f,
            Err(reason) => {
                return Ok(ProbeResult::Failed {
                    reason,
                    resolved_block_id: None,
                    resolved_file_path: None,
                    available_line_range: None,
                });
            }
        };

        let exact_blocks: Vec<(String, String, i32, String)> = sqlx::query_as(
            r#"
            SELECT mem_id, path, line_start, raw_content
            FROM memory_blocks
            WHERE project = $1 AND path = $2
            ORDER BY (symbol = '') DESC, (line_start = 1) DESC, line_start ASC, created_at DESC
            "#,
        )
        .bind(project)
        .bind(raw_path)
        .fetch_all(pool)
        .await?;

        if !exact_blocks.is_empty() {
            let mut first_fail: Option<ProbeResult> = None;
            for (mem_id, path, line_start, raw_content) in exact_blocks {
                let res =
                    apply_fragment_to_block(mem_id, path, line_start, &raw_content, &fragment);
                if matches!(res, ProbeResult::Verified(_)) {
                    return Ok(res);
                }
                if first_fail.is_none() {
                    first_fail = Some(res);
                }
            }
            if let Some(fail) = first_fail {
                return Ok(fail);
            }
        }

        if matches!(fragment, WitnessFragment::None) {
            let exact_idx: Option<(String, Vec<u8>)> = sqlx::query_as(
                r#"
                SELECT path, content_sha256
                FROM indexed_files
                WHERE project = $1 AND path = $2
                LIMIT 1
                "#,
            )
            .bind(project)
            .bind(raw_path)
            .fetch_optional(pool)
            .await?;

            if let Some((path, sha_bytes)) = exact_idx {
                let excerpt = format!("file:{path} (indexed_files sha256)");
                return Ok(ProbeResult::Verified(VerifiedProbe::Witness {
                    witness_kind: "AST_SPAN_SHA256",
                    granted_tier: EvidenceTier::DeterministicWitness.as_i16(),
                    source_event_id: None,
                    memory_block_id: None,
                    file_path: Some(path),
                    available_line_range: None,
                    span_start_line: None,
                    span_end_line: None,
                    content_sha256: hex::encode(sha_bytes),
                    exit_code: None,
                    verified_excerpt: excerpt,
                }));
            }
        }

        let canonical_path = match resolve_canonical_file_path(pool, project, raw_path).await? {
            Ok(p) => p,
            Err(reason) => {
                return Ok(ProbeResult::Failed {
                    reason,
                    resolved_block_id: None,
                    resolved_file_path: None,
                    available_line_range: None,
                });
            }
        };

        let block_rows: Vec<(String, String, i32, String)> = sqlx::query_as(
            r#"
            SELECT mem_id, path, line_start, raw_content
            FROM memory_blocks
            WHERE project = $1 AND path = $2
            ORDER BY (symbol = '') DESC, (line_start = 1) DESC, line_start ASC, created_at DESC
            "#,
        )
        .bind(project)
        .bind(&canonical_path)
        .fetch_all(pool)
        .await?;

        if !block_rows.is_empty() {
            let mut first_fail: Option<ProbeResult> = None;
            for (mem_id, path, line_start, raw_content) in block_rows {
                let res =
                    apply_fragment_to_block(mem_id, path, line_start, &raw_content, &fragment);
                if matches!(res, ProbeResult::Verified(_)) {
                    return Ok(res);
                }
                if first_fail.is_none() {
                    first_fail = Some(res);
                }
            }
            if let Some(fail) = first_fail {
                return Ok(fail);
            }
        }

        if matches!(fragment, WitnessFragment::None) {
            let idx_row: Option<(String, Vec<u8>)> = sqlx::query_as(
                r#"
                SELECT path, content_sha256
                FROM indexed_files
                WHERE project = $1 AND path = $2
                LIMIT 1
                "#,
            )
            .bind(project)
            .bind(&canonical_path)
            .fetch_optional(pool)
            .await?;

            if let Some((path, sha_bytes)) = idx_row {
                let excerpt = format!("file:{path} (indexed_files sha256)");
                return Ok(ProbeResult::Verified(VerifiedProbe::Witness {
                    witness_kind: "AST_SPAN_SHA256",
                    granted_tier: EvidenceTier::DeterministicWitness.as_i16(),
                    source_event_id: None,
                    memory_block_id: None,
                    file_path: Some(path),
                    available_line_range: None,
                    span_start_line: None,
                    span_end_line: None,
                    content_sha256: hex::encode(sha_bytes),
                    exit_code: None,
                    verified_excerpt: excerpt,
                }));
            }
        }

        return Ok(ProbeResult::Failed {
            reason: format!(
                "file witness '{canonical_path}' exists in indexed_files but has no raw_content in memory_blocks; use mem:<id> or re-index"
            ),
            resolved_block_id: None,
            resolved_file_path: Some(canonical_path),
            available_line_range: None,
        });
    }

    // 3. EXEC_REPO_ORACLE via `event:<event_id>`
    if let Some(ev_str) = trimmed.strip_prefix("event:").map(str::trim) {
        let Ok(event_id) = ev_str.parse::<i64>() else {
            return Ok(ProbeResult::Failed {
                reason: format!(
                    "invalid event witness '{trimmed}'; expected numeric event:<event_id>"
                ),
                resolved_block_id: None,
                resolved_file_path: None,
                available_line_range: None,
            });
        };
        let row: Option<(i64, String, String, String, String, String)> = sqlx::query_as(
            r#"
            SELECT event_id, event_kind, tool_name, target_ref, error_sig, outcome
            FROM session_events
            WHERE project = $1 AND event_id = $2
            LIMIT 1
            "#,
        )
        .bind(project)
        .bind(event_id)
        .fetch_optional(pool)
        .await?;

        return match row {
            Some((id, event_kind, tool_name, target_ref, error_sig, outcome)) => {
                if event_kind == "tool_error" || !error_sig.trim().is_empty() {
                    Ok(ProbeResult::Failed {
                        reason: format!(
                            "event:{id} is an error event (kind={event_kind}, error_sig={error_sig}) and cannot serve as a positive witness"
                        ),
                        resolved_block_id: None,
                        resolved_file_path: if target_ref.is_empty() {
                            None
                        } else {
                            Some(target_ref)
                        },
                        available_line_range: None,
                    })
                } else {
                    let payload = format!("{id}|{event_kind}|{tool_name}|{target_ref}|{outcome}");
                    let sha = hex::encode(Sha256::digest(payload.as_bytes()));
                    let excerpt_raw = format!(
                        "event:{id} kind={event_kind} tool={tool_name} target={target_ref} outcome={outcome}"
                    );
                    let excerpt = sfoltire_core::truncate_chars(&excerpt_raw, 600).to_string();
                    Ok(ProbeResult::Verified(VerifiedProbe::Witness {
                        witness_kind: "EXEC_REPO_ORACLE",
                        granted_tier: EvidenceTier::DeterministicWitness.as_i16(),
                        source_event_id: Some(id),
                        memory_block_id: None,
                        file_path: if target_ref.is_empty() {
                            None
                        } else {
                            Some(target_ref)
                        },
                        available_line_range: None,
                        span_start_line: None,
                        span_end_line: None,
                        content_sha256: sha,
                        exit_code: Some(0),
                        verified_excerpt: excerpt,
                    }))
                }
            }
            None => Ok(ProbeResult::Failed {
                reason: format!(
                    "event:{event_id} not found in session_events for project '{project}'"
                ),
                resolved_block_id: None,
                resolved_file_path: None,
                available_line_range: None,
            }),
        };
    }

    // 4. QUERY_EXACT via `count_exact:<mode>[@<scope>]:<pattern>:<expected_count>`
    if let Some(rest) = trimmed.strip_prefix("count_exact:") {
        let (mode, scope, pattern, expected_count) = match parse_count_exact_witness(rest) {
            Ok(parsed) => parsed,
            Err(reason) => {
                return Ok(ProbeResult::Failed {
                    reason,
                    resolved_block_id: None,
                    resolved_file_path: None,
                    available_line_range: None,
                });
            }
        };
        let req = CountExactRequest {
            project: Some(project.to_string()),
            mode,
            pattern: Some(pattern.clone()),
            scope,
            ..CountExactRequest::default()
        };
        return match execute_count_exact(pool, project, &req).await {
            Ok(resp) if resp.exact_count == expected_count => {
                let digest_src = format!(
                    "{}:{}:{}:{}:{}",
                    project, resp.mode, resp.counted_scope, pattern, resp.exact_count
                );
                let sha = hex::encode(Sha256::digest(digest_src.as_bytes()));
                let excerpt = sfoltire_core::truncate_chars(
                    &format!(
                        "count_exact mode={} scope={} pattern={} exact_count={}",
                        resp.mode, resp.counted_scope, pattern, resp.exact_count
                    ),
                    MAX_VERIFIED_EXCERPT_CHARS,
                )
                .to_string();
                Ok(ProbeResult::Verified(VerifiedProbe::Witness {
                    witness_kind: "QUERY_EXACT",
                    granted_tier: EvidenceTier::DeterministicWitness.as_i16(),
                    source_event_id: None,
                    memory_block_id: None,
                    file_path: None,
                    available_line_range: None,
                    span_start_line: None,
                    span_end_line: None,
                    content_sha256: sha,
                    exit_code: Some(0),
                    verified_excerpt: excerpt,
                }))
            }
            Ok(resp) => Ok(ProbeResult::Failed {
                reason: format!(
                    "count_exact mismatch for mode={} scope={} pattern='{}': actual={}, expected={}",
                    resp.mode, resp.counted_scope, pattern, resp.exact_count, expected_count
                ),
                resolved_block_id: None,
                resolved_file_path: None,
                available_line_range: None,
            }),
            Err(e) => Ok(ProbeResult::Failed {
                reason: format!("count_exact failed: {e}"),
                resolved_block_id: None,
                resolved_file_path: None,
                available_line_range: None,
            }),
        };
    }

    // 5. Inherited verified parent fact (`fact:<id>`) for MCP `report_fact`
    // Only non-`pin:*` Tier 3 deterministic witnesses may back a derived fact.
    if allow_fact_inheritance {
        if let Some(fid_str) = trimmed.strip_prefix("fact:").map(str::trim) {
            let Ok(parent_id) = fid_str.parse::<i64>() else {
                return Ok(ProbeResult::Failed {
                    reason: format!("invalid parent fact witness '{trimmed}'; expected fact:<id>"),
                    resolved_block_id: None,
                    resolved_file_path: None,
                    available_line_range: None,
                });
            };
            let exists: bool = sqlx::query_scalar(
                r#"
                SELECT EXISTS(
                    SELECT 1 FROM truth_facts
                    WHERE project = $1 AND id = $2
                      AND invalidated_at IS NULL
                      AND truth_status = 'VERIFIED_TRUE'
                      AND evidence_tier >= 3
                      AND subject NOT LIKE 'pin:%'
                )
                "#,
            )
            .bind(project)
            .bind(parent_id)
            .fetch_one(pool)
            .await?;
            return if exists {
                Ok(ProbeResult::Verified(VerifiedProbe::VerifiedParentFact {
                    parent_fact_id: parent_id,
                }))
            } else {
                Ok(ProbeResult::Failed {
                    reason: format!(
                        "parent fact:{parent_id} is not an active non-pin Tier 3 VERIFIED_TRUE fact in project '{project}'"
                    ),
                    resolved_block_id: None,
                    resolved_file_path: None,
                    available_line_range: None,
                })
            };
        }
    } else if trimmed.starts_with("fact:") {
        return Ok(ProbeResult::Failed {
            reason: "fact:<id> inheritance is not accepted for op='witness'; attach a direct mem:, code:, file:, event:, or count_exact: witness".to_string(),
            resolved_block_id: None,
            resolved_file_path: None,
            available_line_range: None,
        });
    }

    Ok(ProbeResult::NotWitnessSyntax)
}

async fn insert_witness_row(
    pool: &PgPool,
    project: &str,
    fact_id: i64,
    probe: VerifiedProbe,
    meta: WitnessMeta<'_>,
) -> Result<Option<WitnessRecord>, GatewayError> {
    let VerifiedProbe::Witness {
        witness_kind,
        granted_tier,
        source_event_id,
        memory_block_id,
        file_path,
        span_start_line,
        span_end_line,
        content_sha256,
        exit_code,
        verified_excerpt,
        ..
    } = probe
    else {
        return Ok(None);
    };

    let clean_entailment = meta
        .entailment_claim
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sfoltire_core::truncate_chars(s, MAX_VERIFIED_EXCERPT_CHARS).to_string());
    let clean_excerpt = if verified_excerpt.is_empty() {
        None
    } else {
        Some(
            sfoltire_core::truncate_chars(&verified_excerpt, MAX_VERIFIED_EXCERPT_CHARS)
                .to_string(),
        )
    };

    let sql = format!(
        "INSERT INTO truth_witnesses ( \
            project, fact_id, witness_kind, granted_tier, source_event_id, \
            memory_block_id, file_path, span_start_line, span_end_line, \
            content_sha256, exit_code, verified_by_rust, \
            entailment_claim, asserted_by_agent, asserted_by_family, verified_excerpt \
         ) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, TRUE, $12, $13, $14, $15) \
         RETURNING {WITNESS_COLUMNS}"
    );
    let rec = sqlx::query_as::<_, WitnessRecord>(&sql)
        .bind(project)
        .bind(fact_id)
        .bind(witness_kind)
        .bind(granted_tier)
        .bind(source_event_id)
        .bind(memory_block_id)
        .bind(file_path)
        .bind(span_start_line)
        .bind(span_end_line)
        .bind(content_sha256)
        .bind(exit_code)
        .bind(clean_entailment)
        .bind(meta.asserted_by_agent.trim())
        .bind(meta.asserted_by_family.trim())
        .bind(clean_excerpt)
        .fetch_one(pool)
        .await?;

    Ok(Some(rec))
}

async fn append_witness_file_path_dep(
    pool: &PgPool,
    fact_id: i64,
    witness: Option<&WitnessRecord>,
) -> Result<(), GatewayError> {
    if let Some(path) = witness
        .and_then(|w| w.file_path.as_deref())
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        sqlx::query(
            r#"
            UPDATE truth_facts
            SET depends_on_paths = CASE
                WHEN $2 = ANY(COALESCE(depends_on_paths, '{}'::text[])) THEN COALESCE(depends_on_paths, '{}'::text[])
                ELSE array_append(COALESCE(depends_on_paths, '{}'::text[]), $2)
            END
            WHERE id = $1
            "#,
        )
        .bind(fact_id)
        .bind(path)
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// Deterministically verify `witness_ref` against PostgreSQL and persist a
/// `Tier 3` witness row in `truth_witnesses`.
pub async fn verify_and_record_witness(
    pool: &PgPool,
    project: &str,
    fact_id: i64,
    witness_ref: &str,
) -> Result<WitnessRecord, GatewayError> {
    verify_and_record_witness_with_meta(pool, project, fact_id, witness_ref, WitnessMeta::default())
        .await
}

async fn verify_and_record_witness_with_meta(
    pool: &PgPool,
    project: &str,
    fact_id: i64,
    witness_ref: &str,
    meta: WitnessMeta<'_>,
) -> Result<WitnessRecord, GatewayError> {
    let probe = match probe_witness_ref(pool, project, witness_ref, false).await? {
        ProbeResult::Verified(p) => p,
        ProbeResult::Failed { reason, .. } => return Err(GatewayError::bad_request(reason)),
        ProbeResult::NotWitnessSyntax => {
            return Err(GatewayError::bad_request(format!(
                "unverifiable witness_ref '{witness_ref}'; expected mem:<id>[#Lx-Ly|#json:/ptr[=expected]], code:<id>[#Lx-Ly], file:<path>[#Lx-Ly|#json:/ptr[=expected]], ok event:<event_id>, or count_exact:<mode>[@<scope>]:<pattern>:<expected>"
            )));
        }
    };
    insert_witness_row(pool, project, fact_id, probe, meta)
        .await?
        .ok_or_else(|| {
            GatewayError::bad_request("witness_ref did not yield a deterministic witness")
        })
}

async fn persist_downgraded_claimed(
    pool: &PgPool,
    mut fact: NewFact,
    reason: String,
) -> Result<McpReportOutcome, GatewayError> {
    fact.truth_status = "CLAIMED".to_string();
    fact.confidence = calibrate_confidence_for_tier(0, fact.confidence);
    let stored = report_fact(pool, fact).await?;
    let sql = format!(
        "UPDATE truth_facts SET downgrade_reason = $2 WHERE id = $1 RETURNING {TRUTH_FACT_COLUMNS}"
    );
    let updated = sqlx::query_as::<_, TruthFact>(&sql)
        .bind(stored.id)
        .bind(&reason)
        .fetch_one(pool)
        .await?;
    Ok(McpReportOutcome {
        fact: updated,
        downgraded_to_claimed: true,
        downgrade_note: Some(reason),
        witness: None,
        next_step_hint: None,
    })
}

/// Witness-gated MCP wrapper around `report_fact`:
/// - Unverified `VERIFIED_TRUE` (except `pin:*`) is automatically downgraded to
///   `CLAIMED` (`evidence_tier = 0`, `confidence <= 0.50`) with `downgrade_reason` persisted.
/// - Unverified `FALSIFIED` attempting to overwrite an active `Tier >= 2`
///   `VERIFIED_TRUE` is also downgraded to `CLAIMED` so no `Tier 0` LLM can
///   defeat a verified witness via MCP.
pub async fn report_fact_mcp(
    pool: &PgPool,
    fact: NewFact,
) -> Result<McpReportOutcome, GatewayError> {
    let status = fact.truth_status.trim().to_ascii_uppercase();
    let is_pin = fact.subject.trim().starts_with("pin:");
    let author_agent = fact.author_agent.clone();
    let author_family = infer_model_family(&fact.author_model);

    if status == "VERIFIED_TRUE" && !is_pin {
        match probe_witness_ref(pool, &fact.project, &fact.evidence_ref, true).await? {
            ProbeResult::NotWitnessSyntax => {
                return persist_downgraded_claimed(
                    pool,
                    fact,
                    "VERIFIED_TRUE requires a Rust-verified witness (mem:<id>[#Lx-Ly|#json:/ptr[=expected]], code:<id>[#Lx-Ly], file:<path>[#Lx-Ly|#json:/ptr[=expected]], event:<event_id>, count_exact:<mode>[@<scope>]:<pattern>:<expected>, or verified fact:<id>); downgraded to CLAIMED. Attach a witness via truth_adjudicate(op='witness').".to_string(),
                )
                .await;
            }
            ProbeResult::Failed { reason, .. } => {
                return persist_downgraded_claimed(
                    pool,
                    fact,
                    format!("witness verification failed: {reason}; downgraded to CLAIMED."),
                )
                .await;
            }
            ProbeResult::Verified(VerifiedProbe::VerifiedParentFact { parent_fact_id }) => {
                // Never allow a derived `fact:<id>` claim to supersede an existing
                // active Tier 2/3 VERIFIED_TRUE fact on the same key.
                let has_higher_active: bool = sqlx::query_scalar(
                    r#"
                    SELECT EXISTS(
                        SELECT 1 FROM truth_facts
                        WHERE project = $1 AND subject = $2 AND predicate = $3
                          AND invalidated_at IS NULL
                          AND truth_status = 'VERIFIED_TRUE'
                          AND evidence_tier >= 2
                    )
                    "#,
                )
                .bind(&fact.project)
                .bind(&fact.subject)
                .bind(&fact.predicate)
                .fetch_one(pool)
                .await?;
                if has_higher_active {
                    return persist_downgraded_claimed(
                        pool,
                        fact,
                        "Cannot supersede an active Tier 2/3 VERIFIED_TRUE fact using only fact:<id> inheritance; attach a direct Rust-verified witness.".to_string(),
                    )
                    .await;
                }
                let stored = report_fact(pool, fact).await?;
                if stored.id != parent_fact_id {
                    let _ = insert_truth_edge(
                        pool,
                        &NewTruthEdge {
                            project: &stored.project,
                            src_fact_id: parent_fact_id,
                            dst_fact_id: stored.id,
                            kind: TruthEdgeKind::DependsOn,
                            detector_kind: "EXPLICIT_MCP",
                            detector_score: 1.0,
                            scope_compatible: true,
                        },
                    )
                    .await;
                }
                return Ok(McpReportOutcome {
                    fact: stored,
                    downgraded_to_claimed: false,
                    downgrade_note: None,
                    witness: None,
                    next_step_hint: None,
                });
            }
            ProbeResult::Verified(witness_probe) => {
                let stored = report_fact(pool, fact).await?;
                let witness = insert_witness_row(
                    pool,
                    &stored.project,
                    stored.id,
                    witness_probe,
                    WitnessMeta {
                        entailment_claim: None,
                        asserted_by_agent: &author_agent,
                        asserted_by_family: &author_family,
                    },
                )
                .await?;
                append_witness_file_path_dep(pool, stored.id, witness.as_ref()).await?;
                let updated_sql = format!(
                    "UPDATE truth_facts \
                     SET evidence_tier = GREATEST(evidence_tier, 3), \
                         confidence = GREATEST(confidence, 0.95) \
                     WHERE id = $1 \
                     RETURNING {TRUTH_FACT_COLUMNS}"
                );
                let updated = sqlx::query_as::<_, TruthFact>(&updated_sql)
                    .bind(stored.id)
                    .fetch_one(pool)
                    .await?;
                return Ok(McpReportOutcome {
                    fact: updated,
                    downgraded_to_claimed: false,
                    downgrade_note: None,
                    witness,
                    next_step_hint: None,
                });
            }
        }
    }

    if status == "FALSIFIED" && !is_pin {
        match probe_witness_ref(pool, &fact.project, &fact.evidence_ref, false).await? {
            ProbeResult::NotWitnessSyntax => {
                return persist_downgraded_claimed(
                    pool,
                    fact,
                    "FALSIFIED via MCP requires a Rust-verified witness (mem:<id>[#Lx-Ly|#json:/ptr[=expected]], code:<id>[#Lx-Ly], file:<path>[#Lx-Ly|#json:/ptr[=expected]], event:<event_id>, or count_exact:<mode>[@<scope>]:<pattern>:<expected>); downgraded to CLAIMED.".to_string(),
                )
                .await;
            }
            ProbeResult::Failed { reason, .. } => {
                return persist_downgraded_claimed(
                    pool,
                    fact,
                    format!("witness verification failed: {reason}; downgraded to CLAIMED."),
                )
                .await;
            }
            ProbeResult::Verified(witness_probe) => {
                let stored = report_fact(pool, fact).await?;
                let witness = insert_witness_row(
                    pool,
                    &stored.project,
                    stored.id,
                    witness_probe,
                    WitnessMeta {
                        entailment_claim: None,
                        asserted_by_agent: &author_agent,
                        asserted_by_family: &author_family,
                    },
                )
                .await?;
                append_witness_file_path_dep(pool, stored.id, witness.as_ref()).await?;
                let updated_sql = format!(
                    "UPDATE truth_facts \
                     SET evidence_tier = GREATEST(evidence_tier, 3), \
                         confidence = GREATEST(confidence, 0.95) \
                     WHERE id = $1 \
                     RETURNING {TRUTH_FACT_COLUMNS}"
                );
                let updated = sqlx::query_as::<_, TruthFact>(&updated_sql)
                    .bind(stored.id)
                    .fetch_one(pool)
                    .await?;
                return Ok(McpReportOutcome {
                    fact: updated,
                    downgraded_to_claimed: false,
                    downgrade_note: None,
                    witness,
                    next_step_hint: None,
                });
            }
        }
    }

    let stored = report_fact(pool, fact).await?;
    let next_step_hint =
        claimed_prose_next_step_hint(&stored.truth_status, &stored.evidence_ref, stored.id);
    Ok(McpReportOutcome {
        fact: stored,
        downgraded_to_claimed: false,
        downgrade_note: None,
        witness: None,
        next_step_hint,
    })
}

/// Audited bi-temporal soft-revocation for `DELETE /v1/truth/{id}`.
/// Never physically removes rows; active `VERIFIED_TRUE` (`Tier >= 2`) facts
/// require `force = true` and return `409 Conflict` otherwise.
pub async fn revoke_truth_fact_audited(
    pool: &PgPool,
    project_opt: Option<&str>,
    id: i64,
    actor: &str,
    reason: &str,
    force: bool,
) -> Result<TruthFact, GatewayError> {
    let actor_clean = {
        let s = actor.trim();
        if s.is_empty() {
            "web-ui"
        } else {
            s
        }
    };
    let reason_clean = {
        let s = reason.trim();
        if s.is_empty() {
            "manual_revoke"
        } else {
            s
        }
    };

    let fetch_sql = format!(
        "SELECT {TRUTH_FACT_COLUMNS} FROM truth_facts \
         WHERE id = $1 AND ($2::text IS NULL OR project = $2)"
    );
    let existing = sqlx::query_as::<_, TruthFact>(&fetch_sql)
        .bind(id)
        .bind(project_opt)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| GatewayError::NotFound(format!("truth fact #{id}")))?;

    if existing.invalidated_at.is_none()
        && existing.truth_status == "VERIFIED_TRUE"
        && existing.evidence_tier >= 2
        && !force
    {
        return Err(GatewayError::Conflict(format!(
            "Refusing to revoke active VERIFIED_TRUE (Tier >= 2) fact #{id} without force=true"
        )));
    }

    let mut tx = pool.begin().await?;
    let update_sql = format!(
        "UPDATE truth_facts \
         SET truth_status = 'SUPERSEDED', \
             adjudication_state = 'SUPERSEDED', \
             invalidated_at = COALESCE(invalidated_at, NOW()), \
             revoked_by = $2, \
             revoked_reason = $3 \
         WHERE id = $1 \
         RETURNING {TRUTH_FACT_COLUMNS}"
    );
    let updated = sqlx::query_as::<_, TruthFact>(&update_sql)
        .bind(id)
        .bind(actor_clean)
        .bind(reason_clean)
        .fetch_one(&mut *tx)
        .await?;

    sqlx::query(
        r#"
        UPDATE truth_edges
        SET invalidated_at = NOW()
        WHERE (src_fact_id = $1 OR dst_fact_id = $1)
          AND invalidated_at IS NULL
        "#,
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    if let Some(cid) = updated.topic_cluster_id {
        recompute_cluster_adjudication(pool, &updated.project, cid).await?;
    }

    tracing::info!(
        fact_id = id,
        project = %updated.project,
        actor = actor_clean,
        reason = reason_clean,
        force,
        "audited soft-revocation of truth_fact"
    );

    Ok(updated)
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct TruthEdgeView {
    pub id: i64,
    pub direction: String,
    pub edge_kind: String,
    pub detector_kind: String,
    pub detector_score: f32,
    pub scope_compatible: bool,
    pub peer_fact_id: i64,
    pub peer_subject: String,
    pub peer_proposition: String,
    pub peer_state: String,
    pub peer_tier: i16,
    pub peer_agent: String,
    pub peer_model: String,
    pub peer_family: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalidated_at: Option<chrono::DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, FromRow)]
pub struct AdjudicationSummaryView {
    pub dossier_token: String,
    pub candidate_fact_ids: Vec<i64>,
    pub judge_model: String,
    pub judge_family: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pass1_winner_fact_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pass2_winner_fact_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swap_consistent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposed_crux_cmd: Option<String>,
    pub created_at: chrono::DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<chrono::DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TruthFactDetail {
    pub fact: TruthFact,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic_label: Option<String>,
    pub witnesses: Vec<WitnessRecord>,
    pub edges: Vec<TruthEdgeView>,
    pub adjudications: Vec<AdjudicationSummaryView>,
}

/// Load the complete explainability dossier for a single `truth_facts` row.
pub async fn get_truth_fact_detail(
    pool: &PgPool,
    project_opt: Option<&str>,
    id: i64,
) -> Result<TruthFactDetail, GatewayError> {
    let fetch_sql = format!(
        "SELECT {TRUTH_FACT_COLUMNS} FROM truth_facts \
         WHERE id = $1 AND ($2::text IS NULL OR project = $2)"
    );
    let mut fact = sqlx::query_as::<_, TruthFact>(&fetch_sql)
        .bind(id)
        .bind(project_opt)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| GatewayError::NotFound(format!("truth fact #{id}")))?;

    if fact.invalidated_at.is_some() {
        let mut slice = [fact];
        annotate_revoked_facts(pool, &mut slice).await?;
        let [annotated] = slice;
        fact = annotated;
    }

    let topic_label = match fact.topic_cluster_id {
        Some(cid) => {
            sqlx::query_scalar::<_, String>(
                "SELECT canonical_label FROM truth_topic_clusters WHERE id = $1",
            )
            .bind(cid)
            .fetch_optional(pool)
            .await?
        }
        None => None,
    };

    let wit_sql = format!(
        "SELECT {WITNESS_COLUMNS} FROM truth_witnesses \
         WHERE project = $1 AND fact_id = $2 \
         ORDER BY granted_tier DESC, id DESC"
    );
    let witnesses = sqlx::query_as::<_, WitnessRecord>(&wit_sql)
        .bind(&fact.project)
        .bind(fact.id)
        .fetch_all(pool)
        .await?;

    let edges = sqlx::query_as::<_, TruthEdgeView>(
        r#"
        SELECT
            e.id,
            CASE WHEN e.src_fact_id = $2 THEN 'outgoing' ELSE 'incoming' END AS direction,
            e.edge_kind,
            e.detector_kind,
            e.detector_score,
            e.scope_compatible,
            peer.id AS peer_fact_id,
            peer.subject AS peer_subject,
            COALESCE(peer.proposition_text, peer.subject || ' ' || peer.predicate || ' = ' || peer.value_json::text) AS peer_proposition,
            peer.adjudication_state AS peer_state,
            peer.evidence_tier AS peer_tier,
            peer.author_agent AS peer_agent,
            peer.author_model AS peer_model,
            peer.author_family AS peer_family,
            e.invalidated_at
        FROM truth_edges e
        JOIN truth_facts peer
          ON peer.id = CASE WHEN e.src_fact_id = $2 THEN e.dst_fact_id ELSE e.src_fact_id END
        WHERE e.project = $1
          AND (e.src_fact_id = $2 OR e.dst_fact_id = $2)
        ORDER BY (e.invalidated_at IS NULL) DESC, e.id DESC
        "#,
    )
    .bind(&fact.project)
    .bind(fact.id)
    .fetch_all(pool)
    .await?;

    let adjudications = sqlx::query_as::<_, AdjudicationSummaryView>(
        r#"
        SELECT
            dossier_token,
            candidate_fact_ids,
            judge_model,
            judge_family,
            pass1_winner_fact_id,
            pass2_winner_fact_id,
            swap_consistent,
            proposed_crux_cmd,
            created_at,
            resolved_at
        FROM truth_adjudications
        WHERE project = $1
          AND $2 = ANY(candidate_fact_ids)
        ORDER BY id DESC
        "#,
    )
    .bind(&fact.project)
    .bind(fact.id)
    .fetch_all(pool)
    .await?;

    Ok(TruthFactDetail {
        fact,
        topic_label,
        witnesses,
        edges,
        adjudications,
    })
}

struct NewTruthEdge<'a> {
    project: &'a str,
    src_fact_id: i64,
    dst_fact_id: i64,
    kind: TruthEdgeKind,
    detector_kind: &'a str,
    detector_score: f32,
    scope_compatible: bool,
}

async fn insert_truth_edge(pool: &PgPool, edge: &NewTruthEdge<'_>) -> Result<(), GatewayError> {
    if edge.src_fact_id == edge.dst_fact_id {
        return Ok(());
    }
    sqlx::query(
        r#"
        INSERT INTO truth_edges (
            project, src_fact_id, dst_fact_id, edge_kind,
            detector_kind, detector_score, scope_compatible
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        ON CONFLICT (project, src_fact_id, dst_fact_id, edge_kind)
            WHERE invalidated_at IS NULL
        DO UPDATE SET
            detector_score = GREATEST(truth_edges.detector_score, EXCLUDED.detector_score),
            scope_compatible = EXCLUDED.scope_compatible
        "#,
    )
    .bind(edge.project)
    .bind(edge.src_fact_id)
    .bind(edge.dst_fact_id)
    .bind(edge.kind.as_str())
    .bind(edge.detector_kind)
    .bind(edge.detector_score)
    .bind(edge.scope_compatible)
    .execute(pool)
    .await?;
    Ok(())
}

fn token_overlap_dice(a: &str, b: &str) -> (f32, usize) {
    let sa: BTreeSet<&str> = a.split_whitespace().filter(|t| t.len() >= 4).collect();
    let sb: BTreeSet<&str> = b.split_whitespace().filter(|t| t.len() >= 4).collect();
    if sa.is_empty() || sb.is_empty() {
        return (0.0, 0);
    }
    let inter = sa.intersection(&sb).count();
    let dice = (2.0 * inter as f32) / (sa.len() + sb.len()) as f32;
    (dice, inter)
}

fn merge_trgm_tokens(existing: &str, incoming: &str) -> String {
    let mut set: BTreeSet<&str> = existing.split_whitespace().collect();
    for tok in incoming.split_whitespace() {
        if set.len() >= 64 {
            break;
        }
        set.insert(tok);
    }
    set.into_iter().collect::<Vec<_>>().join(" ")
}

async fn try_embed_text(embed: Option<&EmbedClient>, text: &str) -> Option<(HalfVector, Vec<f32>)> {
    let client = embed?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let res = tokio::time::timeout(
        Duration::from_secs(2),
        client.embed_with_instruction(
            &[trimmed.to_string()],
            "query",
            Some(TOPIC_EMBED_INSTRUCTION),
        ),
    )
    .await;
    match res {
        Ok(Ok(mut vecs)) => {
            let raw = vecs.pop()?;
            if raw.is_empty() {
                return None;
            }
            let (hv, _) = to_storage_halfvec(&raw);
            Some((hv, raw))
        }
        _ => None,
    }
}

/// Hybrid anti-drift topic clustering:
/// - When the embedder is enabled and responds within 2s, combines `halfvec`
///   cosine/CSLS similarity with `pg_trgm` `word_similarity`.
/// - When `embed_enabled == false` (or embedder unavailable), falls back 100%
///   offline to exact `(subject, predicate_base)` match or `pg_trgm` / technical
///   identifier overlap (`>= 0.55` trgm or `>= 2` shared technical tokens with
///   Dice `>= 0.40`).
pub async fn assign_or_create_topic_cluster(
    pool: &PgPool,
    embed: Option<&EmbedClient>,
    project: &str,
    subject: &str,
    predicate_base: &str,
    proposition: &str,
    falsifier: Option<&str>,
) -> Result<(i64, Option<HalfVector>, Option<HalfVector>, String), GatewayError> {
    let trgm_tokens = extract_trgm_tokens(subject, predicate_base, proposition);
    let embedded = try_embed_text(embed, proposition).await;
    let neg_embedded = match falsifier.map(str::trim).filter(|s| !s.is_empty()) {
        Some(f) => try_embed_text(embed, f).await.map(|(hv, _)| hv),
        None => None,
    };

    // 1. Exact `(subject, predicate_base)` match on an active clustered fact
    let exact_cluster: Option<(i64, String)> = sqlx::query_as(
        r#"
        SELECT c.id, c.trgm_tokens
        FROM truth_facts f
        JOIN truth_topic_clusters c ON c.id = f.topic_cluster_id
        WHERE f.project = $1
          AND f.invalidated_at IS NULL
          AND lower(f.subject) = lower($2)
          AND lower(COALESCE(f.predicate_base, f.predicate)) = lower($3)
        ORDER BY f.created_at DESC
        LIMIT 1
        "#,
    )
    .bind(project)
    .bind(subject.trim())
    .bind(predicate_base.trim())
    .fetch_optional(pool)
    .await?;

    let mut chosen: Option<(i64, String)> = exact_cluster;

    // 2. Hybrid vector + pg_trgm cluster search when embedding is available
    if chosen.is_none() {
        if let Some((ref hv, _)) = embedded {
            let row: Option<(i64, String, f64)> = sqlx::query_as(
                r#"
                SELECT id,
                       trgm_tokens,
                       (0.75 * GREATEST(0.0, LEAST(1.0, (1.0 - (centroid <=> $2::halfvec(1024)))))
                        + 0.25 * GREATEST(word_similarity($3, trgm_tokens), similarity($3, trgm_tokens)))::float8 AS score
                FROM truth_topic_clusters
                WHERE project = $1 AND centroid IS NOT NULL
                ORDER BY score DESC
                LIMIT 1
                "#,
            )
            .bind(project)
            .bind(hv)
            .bind(&trgm_tokens)
            .fetch_optional(pool)
            .await?;

            if let Some((cid, c_tokens, score)) = row {
                if score >= 0.62 {
                    chosen = Some((cid, c_tokens));
                }
            }
        }
    }

    // 3. Offline fallback: pg_trgm + deterministic technical token overlap
    if chosen.is_none() && !trgm_tokens.is_empty() {
        let candidates: Vec<(i64, String, f64)> = sqlx::query_as(
            r#"
            SELECT id,
                   trgm_tokens,
                   GREATEST(word_similarity($2, trgm_tokens), similarity($2, trgm_tokens))::float8 AS trgm_sim
            FROM truth_topic_clusters
            WHERE project = $1
            ORDER BY trgm_sim DESC, updated_at DESC
            LIMIT 20
            "#,
        )
        .bind(project)
        .bind(&trgm_tokens)
        .fetch_all(pool)
        .await?;

        let mut best: Option<(i64, String, f32)> = None;
        for (cid, c_tokens, trgm_sim) in candidates {
            let (dice, shared) = token_overlap_dice(&trgm_tokens, &c_tokens);
            let combined = (trgm_sim as f32).max(dice);
            let matched = trgm_sim >= 0.55 || (shared >= 2 && dice >= 0.40);
            if matched && best.as_ref().is_none_or(|b| combined > b.2) {
                best = Some((cid, c_tokens, combined));
            }
        }
        if let Some((cid, c_tokens, _)) = best {
            chosen = Some((cid, c_tokens));
        }
    }

    let emb_hv = embedded.map(|(hv, _)| hv);

    if let Some((cluster_id, existing_tokens)) = chosen {
        let merged_tokens = merge_trgm_tokens(&existing_tokens, &trgm_tokens);
        sqlx::query(
            r#"
            UPDATE truth_topic_clusters
            SET member_count = member_count + 1,
                trgm_tokens = $2,
                centroid = COALESCE(centroid, $3),
                updated_at = NOW()
            WHERE id = $1
            "#,
        )
        .bind(cluster_id)
        .bind(&merged_tokens)
        .bind(&emb_hv)
        .execute(pool)
        .await?;
        return Ok((cluster_id, emb_hv, neg_embedded, trgm_tokens));
    }

    let label = if !subject.trim().is_empty() && !predicate_base.trim().is_empty() {
        format!("{}:{}", subject.trim(), predicate_base.trim())
    } else {
        sfoltire_core::truncate_chars(proposition.trim(), 80).to_string()
    };

    let cluster_id: i64 = sqlx::query_scalar(
        r#"
        INSERT INTO truth_topic_clusters (project, canonical_label, centroid, trgm_tokens)
        VALUES ($1, $2, $3, $4)
        RETURNING id
        "#,
    )
    .bind(project)
    .bind(&label)
    .bind(&emb_hv)
    .bind(&trgm_tokens)
    .fetch_one(pool)
    .await?;

    Ok((cluster_id, emb_hv, neg_embedded, trgm_tokens))
}

#[derive(FromRow)]
struct ClusterFactRow {
    id: i64,
    subject: String,
    predicate: String,
    predicate_base: Option<String>,
    value_json: serde_json::Value,
    truth_status: String,
    adjudication_state: String,
    evidence_tier: i16,
    scope_json: serde_json::Value,
    depends_on_paths: Option<Vec<String>>,
    invalidated_at: Option<chrono::DateTime<Utc>>,
    polarity: String,
    proposition_text: Option<String>,
    embedding: Option<HalfVector>,
    negation_embedding: Option<HalfVector>,
}

/// Recompute `adjudication_state` and v1 `truth_status` for every fact in
/// `cluster_id` using the linear-time `O(|V| + |E|)` solver in `sfoltire-core`.
pub async fn recompute_cluster_adjudication(
    pool: &PgPool,
    project: &str,
    cluster_id: i64,
) -> Result<HashMap<i64, AdjudicationState>, GatewayError> {
    let rows = sqlx::query_as::<_, ClusterFactRow>(
        r#"
        SELECT id, subject, predicate, predicate_base, value_json, truth_status,
               adjudication_state, evidence_tier, scope_json, depends_on_paths,
               invalidated_at, polarity, proposition_text, embedding, negation_embedding
        FROM truth_facts
        WHERE project = $1 AND topic_cluster_id = $2
        ORDER BY id ASC
        "#,
    )
    .bind(project)
    .bind(cluster_id)
    .fetch_all(pool)
    .await?;

    if rows.is_empty() {
        return Ok(HashMap::new());
    }

    let fact_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let id_to_idx: HashMap<i64, usize> = rows.iter().enumerate().map(|(i, r)| (r.id, i)).collect();

    let edge_rows: Vec<(i64, i64, String)> = sqlx::query_as(
        r#"
        SELECT src_fact_id, dst_fact_id, edge_kind
        FROM truth_edges
        WHERE project = $1
          AND invalidated_at IS NULL
          AND src_fact_id = ANY($2::bigint[])
          AND dst_fact_id = ANY($2::bigint[])
        "#,
    )
    .bind(project)
    .bind(&fact_ids)
    .fetch_all(pool)
    .await?;

    let nodes: Vec<FactNode> = rows
        .iter()
        .map(|r| {
            let is_superseded = r.truth_status == "SUPERSEDED"
                || r.adjudication_state == "SUPERSEDED"
                || (r.invalidated_at.is_some() && r.truth_status != "FALSIFIED");
            let is_stale = r.truth_status == "STALE" || r.adjudication_state == "STALE";
            FactNode {
                fact_id: r.id,
                tier: EvidenceTier::from_i16(r.evidence_tier),
                scope: scope_map_from_json(&r.scope_json),
                depends_on_paths: r.depends_on_paths.clone().unwrap_or_default(),
                witness_hash_valid: true,
                is_superseded,
                is_stale,
            }
        })
        .collect();

    let edges: Vec<TruthGraphEdge> = edge_rows
        .iter()
        .filter_map(|(src, dst, kind_str)| {
            let src_idx = *id_to_idx.get(src)?;
            let dst_idx = *id_to_idx.get(dst)?;
            let kind = TruthEdgeKind::parse(kind_str)?;
            Some(TruthGraphEdge {
                src_idx,
                dst_idx,
                kind,
            })
        })
        .collect();

    let new_states = adjudicate_cluster_graph(&nodes, &edges, &HashSet::new());

    let mut tx = pool.begin().await?;
    let mut updates_non_verified = Vec::new();
    let mut updates_verified = Vec::new();
    let mut result_map = HashMap::with_capacity(rows.len());

    for (row, &st) in rows.iter().zip(new_states.iter()) {
        result_map.insert(row.id, st);
        let new_adj = st.as_str();
        let new_v1 = st.to_v1_truth_status();
        if row.adjudication_state != new_adj || row.truth_status != new_v1 {
            if st == AdjudicationState::VerifiedTrue {
                updates_verified.push((
                    row.id,
                    row.subject.as_str(),
                    row.predicate.as_str(),
                    new_adj,
                    new_v1,
                ));
            } else {
                updates_non_verified.push((row.id, new_adj, new_v1));
            }
        }
    }

    // Apply non-VERIFIED_TRUE transitions first to free `idx_truth_active`.
    for (id, new_adj, new_v1) in updates_non_verified {
        sqlx::query(
            r#"
            UPDATE truth_facts
            SET adjudication_state = $2,
                truth_status = $3
            WHERE id = $1
            "#,
        )
        .bind(id)
        .bind(new_adj)
        .bind(new_v1)
        .execute(&mut *tx)
        .await?;
    }

    // Apply VERIFIED_TRUE transitions, retiring any conflicting live row on the
    // exact same `(project, subject, predicate)` key first.
    for (id, subject, predicate, new_adj, new_v1) in updates_verified {
        sqlx::query(
            r#"
            UPDATE truth_facts
            SET truth_status = 'SUPERSEDED',
                adjudication_state = 'SUPERSEDED',
                invalidated_at = now()
            WHERE project = $1 AND subject = $2 AND predicate = $3
              AND truth_status = 'VERIFIED_TRUE'
              AND invalidated_at IS NULL
              AND id <> $4
            "#,
        )
        .bind(project)
        .bind(subject)
        .bind(predicate)
        .bind(id)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            r#"
            UPDATE truth_facts
            SET adjudication_state = $2,
                truth_status = $3,
                invalidated_at = NULL
            WHERE id = $1
            "#,
        )
        .bind(id)
        .bind(new_adj)
        .bind(new_v1)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(result_map)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WitnessDryRunResult {
    pub valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub witness_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub witness_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub granted_tier: Option<i16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_block_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_file_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub available_line_range: Option<(i32, i32)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_line_range: Option<(i32, i32)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excerpt_preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub validated_citations: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TruthAdjudicateRequest {
    pub op: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub fact_id: Option<i64>,
    #[serde(default)]
    pub topic_cluster_id: Option<i64>,
    #[serde(default)]
    pub proposition: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub predicate: Option<String>,
    #[serde(default)]
    pub value: Option<serde_json::Value>,
    #[serde(default)]
    pub polarity: Option<String>,
    #[serde(default)]
    pub scope: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub stance: Option<String>,
    #[serde(default)]
    pub citations: Option<Vec<String>>,
    #[serde(default)]
    pub falsifier: Option<String>,
    #[serde(default)]
    pub crux_cmd: Option<String>,
    #[serde(default)]
    pub witness_ref: Option<String>,
    #[serde(default)]
    pub entailment_claim: Option<String>,
    #[serde(default, alias = "dossier_id")]
    pub dossier_token: Option<String>,
    #[serde(default)]
    pub pass1_choice: Option<String>,
    #[serde(default)]
    pub pass2_choice: Option<String>,
    #[serde(default)]
    pub judge_model: Option<String>,
    #[serde(default)]
    pub author_agent: Option<String>,
    #[serde(default)]
    pub author_model: Option<String>,
    #[serde(default)]
    pub depends_on_paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TruthAdjudicateResponse {
    pub op: String,
    pub project: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fact: Option<TruthFact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_fact: Option<TruthFact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic_cluster_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cluster_neighbors: Vec<TruthFact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blind_dossier: Option<BlindDossier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verdict: Option<DualPassVerdict>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub witness: Option<WitnessRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<WitnessDryRunResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub updated_states: HashMap<i64, String>,
}

async fn validate_citations(
    pool: &PgPool,
    project: &str,
    citations: &[String],
) -> Result<Vec<String>, GatewayError> {
    if citations.len() > 6 {
        return Err(GatewayError::bad_request("at most 6 citations are allowed"));
    }
    let mut validated = Vec::with_capacity(citations.len());
    for raw in citations {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some((mem_id, fragment)) =
            parse_mem_citation_checked(trimmed).map_err(GatewayError::bad_request)?
        else {
            return Err(GatewayError::bad_request(format!(
                "invalid citation '{trimmed}'; expected mem:<id>[#Lx-Ly|#json:/ptr[=expected]] or code:<id>[#Lx-Ly]"
            )));
        };
        let row: Option<(i32, i32, String)> = sqlx::query_as(
            "SELECT line_start, line_end, raw_content FROM memory_blocks WHERE project = $1 AND mem_id = $2 LIMIT 1",
        )
        .bind(project)
        .bind(&mem_id)
        .fetch_optional(pool)
        .await?;
        let Some((line_start, _line_end, raw_content)) = row else {
            return Err(GatewayError::bad_request(format!(
                "citation '{trimmed}' not found in memory_blocks for project '{project}'"
            )));
        };
        match fragment {
            WitnessFragment::None => {}
            WitnessFragment::LineSpan(s, e) => {
                slice_lines_for_span_checked(&raw_content, line_start, Some(s), Some(e)).map_err(
                    |msg| GatewayError::bad_request(format!("citation '{trimmed}': {msg}")),
                )?;
            }
            WitnessFragment::JsonPointer { pointer, expected } => {
                eval_json_pointer(&raw_content, &pointer, expected.as_deref()).map_err(|msg| {
                    GatewayError::bad_request(format!("citation '{trimmed}': {msg}"))
                })?;
            }
        }
        validated.push(trimmed.to_string());
    }
    Ok(validated)
}

async fn load_verified_quotes_for_fact(
    pool: &PgPool,
    project: &str,
    evidence_ref: &str,
) -> Result<Vec<VerifiedQuoteInput>, GatewayError> {
    let mut quotes = Vec::new();
    for raw in evidence_ref
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let Ok(Some((mem_id, fragment))) = parse_mem_citation_checked(raw) else {
            continue;
        };
        let row: Option<(String, String, i32, String)> = sqlx::query_as(
            "SELECT path, source_kind, line_start, raw_content FROM memory_blocks WHERE project = $1 AND mem_id = $2 LIMIT 1",
        )
        .bind(project)
        .bind(&mem_id)
        .fetch_optional(pool)
        .await?;
        if let Some((path, source_kind, line_start, raw_content)) = row {
            let (excerpt, sha256) = match fragment {
                WitnessFragment::None => {
                    let sha = hex::encode(Sha256::digest(raw_content.as_bytes()));
                    (raw_content, sha)
                }
                WitnessFragment::LineSpan(s, e) => {
                    let Ok((sliced, _, _)) =
                        slice_lines_for_span_checked(&raw_content, line_start, Some(s), Some(e))
                    else {
                        continue;
                    };
                    let sha = hex::encode(Sha256::digest(sliced.as_bytes()));
                    (sliced, sha)
                }
                WitnessFragment::JsonPointer { pointer, expected } => {
                    let Ok((sha, exc)) =
                        eval_json_pointer(&raw_content, &pointer, expected.as_deref())
                    else {
                        continue;
                    };
                    (exc, sha)
                }
            };
            quotes.push(VerifiedQuoteInput {
                citation_ref: raw.to_string(),
                path: if path.is_empty() { None } else { Some(path) },
                is_code: source_kind == "read",
                raw_excerpt: excerpt,
                sha256,
            });
        }
    }
    Ok(quotes)
}

async fn fetch_fact_by_id(
    pool: &PgPool,
    project: &str,
    id: i64,
) -> Result<Option<TruthFact>, GatewayError> {
    let sql =
        format!("SELECT {TRUTH_FACT_COLUMNS} FROM truth_facts WHERE project = $1 AND id = $2");
    Ok(sqlx::query_as::<_, TruthFact>(&sql)
        .bind(project)
        .bind(id)
        .fetch_optional(pool)
        .await?)
}

fn derive_subject_and_predicate(
    subject: Option<&str>,
    predicate: Option<&str>,
    proposition: &str,
) -> (String, String) {
    let prop_hash = hex::encode(Sha256::digest(proposition.as_bytes()));
    let subj = subject
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("prop:{}", &prop_hash[..8]));
    let pred = predicate
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "claim".to_string());
    (subj, pred)
}

/// Execute one of the Truth Ledger v2.1 adjudication operations:
/// `dry_run`, `propose`, `challenge`, `dossier`, `verdict`, `witness`.
pub async fn truth_adjudicate(
    pool: &PgPool,
    embed: Option<&EmbedClient>,
    project: &str,
    req: TruthAdjudicateRequest,
) -> Result<TruthAdjudicateResponse, GatewayError> {
    let op = req.op.trim().to_ascii_lowercase();
    match op.as_str() {
        "dry_run" => adjudicate_dry_run(pool, project, req).await,
        "propose" => adjudicate_propose(pool, embed, project, req).await,
        "challenge" => adjudicate_challenge(pool, embed, project, req).await,
        "dossier" => adjudicate_dossier(pool, project, req).await,
        "verdict" => adjudicate_verdict(pool, project, req).await,
        "witness" => adjudicate_witness(pool, project, req).await,
        _ => Err(GatewayError::bad_request(format!(
            "invalid truth_adjudicate op '{}'; expected one of: dry_run, propose, challenge, dossier, verdict, witness",
            req.op
        ))),
    }
}

/// Zero-write witness & citation preflight for LLMs (`op = "dry_run"`).
/// Always returns HTTP 200 / non-error payload with `valid: false` and an
/// actionable `error` message when validation fails.
async fn adjudicate_dry_run(
    pool: &PgPool,
    project: &str,
    req: TruthAdjudicateRequest,
) -> Result<TruthAdjudicateResponse, GatewayError> {
    let witness_ref = req
        .witness_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let citations = req.citations.as_deref().unwrap_or(&[]);

    if witness_ref.is_none() && citations.is_empty() {
        return Ok(TruthAdjudicateResponse {
            op: "dry_run".to_string(),
            project: project.to_string(),
            fact: None,
            target_fact: None,
            topic_cluster_id: None,
            cluster_neighbors: Vec::new(),
            blind_dossier: None,
            verdict: None,
            witness: None,
            dry_run: Some(WitnessDryRunResult {
                valid: false,
                witness_ref: None,
                witness_kind: None,
                granted_tier: None,
                resolved_block_id: None,
                resolved_file_path: None,
                available_line_range: None,
                selected_line_range: None,
                excerpt_preview: None,
                content_sha256: None,
                validated_citations: Vec::new(),
                error: Some("op='dry_run' requires `witness_ref` and/or `citations`".to_string()),
            }),
            note: None,
            updated_states: HashMap::new(),
        });
    }

    let mut result = WitnessDryRunResult {
        valid: true,
        witness_ref: witness_ref.map(str::to_string),
        witness_kind: None,
        granted_tier: None,
        resolved_block_id: None,
        resolved_file_path: None,
        available_line_range: None,
        selected_line_range: None,
        excerpt_preview: None,
        content_sha256: None,
        validated_citations: Vec::new(),
        error: None,
    };

    let mut errors = Vec::new();

    if let Some(wref) = witness_ref {
        match probe_witness_ref(pool, project, wref, false).await? {
            ProbeResult::Verified(VerifiedProbe::Witness {
                witness_kind,
                granted_tier,
                memory_block_id,
                file_path,
                available_line_range,
                span_start_line,
                span_end_line,
                content_sha256,
                verified_excerpt,
                ..
            }) => {
                result.witness_kind = Some(witness_kind.to_string());
                result.granted_tier = Some(granted_tier);
                result.resolved_block_id = memory_block_id;
                result.resolved_file_path = file_path;
                result.available_line_range = available_line_range;
                result.selected_line_range = span_start_line.zip(span_end_line);
                result.excerpt_preview = Some(
                    sfoltire_core::truncate_chars(&verified_excerpt, MAX_DRY_RUN_EXCERPT_CHARS)
                        .to_string(),
                );
                result.content_sha256 = Some(content_sha256);
            }
            ProbeResult::Verified(VerifiedProbe::VerifiedParentFact { parent_fact_id }) => {
                result.witness_kind = Some("DERIVED_FACT".to_string());
                result.granted_tier = Some(EvidenceTier::DeterministicWitness.as_i16());
                result.excerpt_preview = Some(format!("fact:{parent_fact_id}"));
            }
            ProbeResult::Failed {
                reason,
                resolved_block_id,
                resolved_file_path,
                available_line_range,
            } => {
                result.valid = false;
                result.resolved_block_id = resolved_block_id;
                result.resolved_file_path = resolved_file_path;
                result.available_line_range = available_line_range;
                errors.push(reason);
            }
            ProbeResult::NotWitnessSyntax => {
                result.valid = false;
                errors.push(format!(
                    "unrecognized witness_ref '{wref}'; expected mem:<id>[#Lx-Ly|#json:/ptr[=expected]], code:<id>[#Lx-Ly], file:<path>[#Lx-Ly|#json:/ptr[=expected]], ok event:<event_id>, or count_exact:<mode>[@<scope>]:<pattern>:<expected>"
                ));
            }
        }
    }

    if citations.len() > 6 {
        result.valid = false;
        errors.push("at most 6 citations are allowed".to_string());
    } else {
        for raw in citations {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            match validate_citations(pool, project, &[trimmed.to_string()]).await {
                Ok(mut ok) => result.validated_citations.append(&mut ok),
                Err(e) => {
                    result.valid = false;
                    errors.push(e.to_string());
                }
            }
        }
    }

    if !errors.is_empty() {
        result.error = Some(errors.join(" | "));
    }

    Ok(TruthAdjudicateResponse {
        op: "dry_run".to_string(),
        project: project.to_string(),
        fact: None,
        target_fact: None,
        topic_cluster_id: None,
        cluster_neighbors: Vec::new(),
        blind_dossier: None,
        verdict: None,
        witness: None,
        dry_run: Some(result),
        note: None,
        updated_states: HashMap::new(),
    })
}

async fn adjudicate_propose(
    pool: &PgPool,
    embed: Option<&EmbedClient>,
    project: &str,
    req: TruthAdjudicateRequest,
) -> Result<TruthAdjudicateResponse, GatewayError> {
    let proposition = req
        .proposition
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            GatewayError::bad_request("op='propose' requires non-empty `proposition`")
        })?;
    if proposition.chars().count() > 600 {
        return Err(GatewayError::bad_request(
            "`proposition` exceeds 600 characters",
        ));
    }

    let polarity = match req.polarity.as_deref() {
        Some(raw) => Polarity::parse(raw).ok_or_else(|| {
            GatewayError::bad_request(format!(
                "invalid polarity '{raw}'; expected AFFIRMS or DENIES"
            ))
        })?,
        None => Polarity::Affirms,
    };

    let scope_map = req
        .scope
        .as_ref()
        .map(|m| normalize_scope_map(m.iter()))
        .unwrap_or_default();
    let scope_json = scope_map_to_json(&scope_map);

    let (subject, predicate_base) = derive_subject_and_predicate(
        req.subject.as_deref(),
        req.predicate.as_deref(),
        proposition,
    );
    let predicate = match scope_hash_prefix(&scope_map) {
        Some(h) => format!("{predicate_base}@{h}"),
        None => predicate_base.clone(),
    };

    let citations = match req.citations.as_deref() {
        Some(c) => validate_citations(pool, project, c).await?,
        None => Vec::new(),
    };
    let evidence_ref = citations.join(",");
    let value_json = req
        .value
        .unwrap_or_else(|| serde_json::Value::String(proposition.to_string()));
    let author_agent = req.author_agent.unwrap_or_else(|| "mcp".to_string());
    let author_model = req.author_model.unwrap_or_default();
    let author_family = infer_model_family(&author_model);
    let depends_on_paths = req.depends_on_paths.unwrap_or_default();

    let (cluster_id, emb_hv, neg_hv, trgm_tokens) = assign_or_create_topic_cluster(
        pool,
        embed,
        project,
        &subject,
        &predicate_base,
        proposition,
        req.falsifier.as_deref(),
    )
    .await?;

    let insert_sql = format!(
        "INSERT INTO truth_facts ( \
            project, subject, predicate, predicate_base, proposition_text, value_json, \
            truth_status, adjudication_state, evidence_tier, confidence, polarity, scope_json, \
            topic_cluster_id, falsifier_text, crux_cmd, depends_on_paths, \
            evidence_type, evidence_ref, author_agent, author_model, author_family, \
            embedding, negation_embedding, trgm_tokens \
         ) \
         VALUES ($1, $2, $3, $4, $5, $6, 'CLAIMED', 'CLAIMED', 0, 0.40, $7, $8, $9, $10, $11, $12, 'mcp', $13, $14, $15, $16, $17, $18, $19) \
         RETURNING {TRUTH_FACT_COLUMNS}"
    );
    let inserted = sqlx::query_as::<_, TruthFact>(&insert_sql)
        .bind(project)
        .bind(&subject)
        .bind(&predicate)
        .bind(&predicate_base)
        .bind(proposition)
        .bind(&value_json)
        .bind(polarity.as_str())
        .bind(&scope_json)
        .bind(cluster_id)
        .bind(req.falsifier.as_deref())
        .bind(req.crux_cmd.as_deref())
        .bind(&depends_on_paths)
        .bind(&evidence_ref)
        .bind(&author_agent)
        .bind(&author_model)
        .bind(&author_family)
        .bind(&emb_hv)
        .bind(&neg_hv)
        .bind(&trgm_tokens)
        .fetch_one(pool)
        .await?;

    // Run deterministic contradiction detection against active neighbors in the cluster
    let neighbors = sqlx::query_as::<_, ClusterFactRow>(
        r#"
        SELECT id, subject, predicate, predicate_base, value_json, truth_status,
               adjudication_state, evidence_tier, scope_json, depends_on_paths,
               invalidated_at, polarity, proposition_text, embedding, negation_embedding
        FROM truth_facts
        WHERE project = $1 AND topic_cluster_id = $2
          AND id <> $3 AND invalidated_at IS NULL
          AND adjudication_state NOT IN ('STALE', 'SUPERSEDED')
        ORDER BY id ASC
        LIMIT 25
        "#,
    )
    .bind(project)
    .bind(cluster_id)
    .bind(inserted.id)
    .fetch_all(pool)
    .await?;

    let new_emb_vec: Option<Vec<f32>> = emb_hv
        .as_ref()
        .map(|h| h.to_vec().into_iter().map(f32::from).collect());
    let new_neg_vec: Option<Vec<f32>> = neg_hv
        .as_ref()
        .map(|h| h.to_vec().into_iter().map(f32::from).collect());
    let new_snap = PropositionSnapshot {
        subject: &subject,
        predicate_base: &predicate_base,
        value_json: &value_json,
        polarity,
        scope: &scope_map,
        proposition_text: proposition,
        embedding: new_emb_vec.as_deref(),
        negation_embedding: new_neg_vec.as_deref(),
    };

    for nb in &neighbors {
        let nb_scope = scope_map_from_json(&nb.scope_json);
        let nb_pol = Polarity::parse(&nb.polarity).unwrap_or(Polarity::Affirms);
        let nb_pred_base = nb.predicate_base.as_deref().unwrap_or(&nb.predicate);
        let nb_prop = nb.proposition_text.as_deref().unwrap_or("");
        let nb_emb: Option<Vec<f32>> = nb
            .embedding
            .as_ref()
            .map(|h| h.to_vec().into_iter().map(f32::from).collect());
        let nb_neg: Option<Vec<f32>> = nb
            .negation_embedding
            .as_ref()
            .map(|h| h.to_vec().into_iter().map(f32::from).collect());
        let nb_snap = PropositionSnapshot {
            subject: &nb.subject,
            predicate_base: nb_pred_base,
            value_json: &nb.value_json,
            polarity: nb_pol,
            scope: &nb_scope,
            proposition_text: nb_prop,
            embedding: nb_emb.as_deref(),
            negation_embedding: nb_neg.as_deref(),
        };

        if let Some(cm) = detect_contradiction(&new_snap, &nb_snap) {
            insert_truth_edge(
                pool,
                &NewTruthEdge {
                    project,
                    src_fact_id: inserted.id,
                    dst_fact_id: nb.id,
                    kind: TruthEdgeKind::Attacks,
                    detector_kind: cm.detector_kind,
                    detector_score: cm.score,
                    scope_compatible: true,
                },
            )
            .await?;
            insert_truth_edge(
                pool,
                &NewTruthEdge {
                    project,
                    src_fact_id: nb.id,
                    dst_fact_id: inserted.id,
                    kind: TruthEdgeKind::Attacks,
                    detector_kind: cm.detector_kind,
                    detector_score: cm.score,
                    scope_compatible: true,
                },
            )
            .await?;
        } else if scopes_compatible(&scope_map, &nb_scope) && polarity == nb_pol {
            insert_truth_edge(
                pool,
                &NewTruthEdge {
                    project,
                    src_fact_id: inserted.id,
                    dst_fact_id: nb.id,
                    kind: TruthEdgeKind::Supports,
                    detector_kind: "RULE_POLARITY",
                    detector_score: 1.0,
                    scope_compatible: true,
                },
            )
            .await?;
        }
    }

    let state_map = recompute_cluster_adjudication(pool, project, cluster_id).await?;
    let updated = fetch_fact_by_id(pool, project, inserted.id)
        .await?
        .unwrap_or(inserted);

    let nb_sql = format!(
        "SELECT {TRUTH_FACT_COLUMNS} FROM truth_facts \
         WHERE project = $1 AND topic_cluster_id = $2 AND id <> $3 AND invalidated_at IS NULL \
         ORDER BY evidence_tier DESC, id DESC LIMIT 10"
    );
    let cluster_neighbors = sqlx::query_as::<_, TruthFact>(&nb_sql)
        .bind(project)
        .bind(cluster_id)
        .bind(updated.id)
        .fetch_all(pool)
        .await?;

    Ok(TruthAdjudicateResponse {
        op: "propose".to_string(),
        project: project.to_string(),
        fact: Some(updated),
        target_fact: None,
        topic_cluster_id: Some(cluster_id),
        cluster_neighbors,
        blind_dossier: None,
        verdict: None,
        witness: None,
        dry_run: None,
        note: None,
        updated_states: state_map
            .into_iter()
            .map(|(k, v)| (k, v.as_str().to_string()))
            .collect(),
    })
}

async fn adjudicate_challenge(
    pool: &PgPool,
    embed: Option<&EmbedClient>,
    project: &str,
    req: TruthAdjudicateRequest,
) -> Result<TruthAdjudicateResponse, GatewayError> {
    let target_id = req
        .fact_id
        .ok_or_else(|| GatewayError::bad_request("op='challenge' requires `fact_id`"))?;
    let proposition = req
        .proposition
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            GatewayError::bad_request("op='challenge' requires non-empty `proposition`")
        })?;
    let stance = req
        .stance
        .as_deref()
        .unwrap_or("REFUTES")
        .trim()
        .to_ascii_uppercase();
    if !matches!(stance.as_str(), "REFUTES" | "QUALIFIES_SCOPE" | "SUPPORTS") {
        return Err(GatewayError::bad_request(format!(
            "invalid stance '{stance}'; expected REFUTES, QUALIFIES_SCOPE, or SUPPORTS"
        )));
    }

    let target = fetch_fact_by_id(pool, project, target_id)
        .await?
        .ok_or_else(|| GatewayError::NotFound(format!("truth fact #{target_id}")))?;

    // Ensure target belongs to a cluster
    let cluster_id = match target.topic_cluster_id {
        Some(cid) => cid,
        None => {
            let t_prop = target
                .proposition_text
                .as_deref()
                .unwrap_or(&target.subject);
            let (cid, _, _, _) = assign_or_create_topic_cluster(
                pool,
                embed,
                project,
                &target.subject,
                &target.predicate,
                t_prop,
                None,
            )
            .await?;
            sqlx::query("UPDATE truth_facts SET topic_cluster_id = $2 WHERE id = $1")
                .bind(target.id)
                .bind(cid)
                .execute(pool)
                .await?;
            cid
        }
    };

    let target_pol = target
        .polarity
        .as_deref()
        .and_then(Polarity::parse)
        .unwrap_or(Polarity::Affirms);
    let polarity = match req.polarity.as_deref() {
        Some(raw) => Polarity::parse(raw)
            .ok_or_else(|| GatewayError::bad_request(format!("invalid polarity '{raw}'")))?,
        None => match stance.as_str() {
            "REFUTES" => match target_pol {
                Polarity::Affirms => Polarity::Denies,
                Polarity::Denies => Polarity::Affirms,
            },
            _ => target_pol,
        },
    };

    let scope_map = req
        .scope
        .as_ref()
        .map(|m| normalize_scope_map(m.iter()))
        .unwrap_or_default();
    let scope_json = scope_map_to_json(&scope_map);
    let target_scope = scope_map_from_json(&target.scope_json);
    let compatible = scopes_compatible(&scope_map, &target_scope);

    let (subject, predicate_base) = derive_subject_and_predicate(
        req.subject.as_deref().or(Some(&target.subject)),
        req.predicate.as_deref().or(Some(&target.predicate)),
        proposition,
    );
    let predicate = match scope_hash_prefix(&scope_map) {
        Some(h) => format!("{predicate_base}@{h}"),
        None => predicate_base.clone(),
    };

    let citations = match req.citations.as_deref() {
        Some(c) => validate_citations(pool, project, c).await?,
        None => Vec::new(),
    };
    let evidence_ref = citations.join(",");
    let value_json = req
        .value
        .unwrap_or_else(|| serde_json::Value::String(proposition.to_string()));
    let author_agent = req.author_agent.unwrap_or_else(|| "mcp".to_string());
    let author_model = req.author_model.unwrap_or_default();
    let author_family = infer_model_family(&author_model);
    let trgm_tokens = extract_trgm_tokens(&subject, &predicate_base, proposition);
    let depends_on_paths = req.depends_on_paths.unwrap_or_default();
    let emb_hv = try_embed_text(embed, proposition).await.map(|(hv, _)| hv);
    let neg_hv = match req.falsifier.as_deref() {
        Some(f) if !f.trim().is_empty() => try_embed_text(embed, f).await.map(|(hv, _)| hv),
        _ => None,
    };

    let insert_sql = format!(
        "INSERT INTO truth_facts ( \
            project, subject, predicate, predicate_base, proposition_text, value_json, \
            truth_status, adjudication_state, evidence_tier, confidence, polarity, scope_json, \
            topic_cluster_id, falsifier_text, crux_cmd, depends_on_paths, \
            evidence_type, evidence_ref, author_agent, author_model, author_family, \
            embedding, negation_embedding, trgm_tokens \
         ) \
         VALUES ($1, $2, $3, $4, $5, $6, 'CLAIMED', 'CLAIMED', 0, 0.40, $7, $8, $9, $10, $11, $12, 'mcp', $13, $14, $15, $16, $17, $18, $19) \
         RETURNING {TRUTH_FACT_COLUMNS}"
    );
    let inserted = sqlx::query_as::<_, TruthFact>(&insert_sql)
        .bind(project)
        .bind(&subject)
        .bind(&predicate)
        .bind(&predicate_base)
        .bind(proposition)
        .bind(&value_json)
        .bind(polarity.as_str())
        .bind(&scope_json)
        .bind(cluster_id)
        .bind(req.falsifier.as_deref())
        .bind(req.crux_cmd.as_deref())
        .bind(&depends_on_paths)
        .bind(&evidence_ref)
        .bind(&author_agent)
        .bind(&author_model)
        .bind(&author_family)
        .bind(&emb_hv)
        .bind(&neg_hv)
        .bind(&trgm_tokens)
        .fetch_one(pool)
        .await?;

    let mut note: Option<String> = None;
    match stance.as_str() {
        "QUALIFIES_SCOPE" => {
            insert_truth_edge(
                pool,
                &NewTruthEdge {
                    project,
                    src_fact_id: inserted.id,
                    dst_fact_id: target.id,
                    kind: TruthEdgeKind::QualifiesScope,
                    detector_kind: "EXPLICIT_MCP",
                    detector_score: 1.0,
                    scope_compatible: compatible,
                },
            )
            .await?;
            note = Some(
                "QUALIFIES_SCOPE recorded: narrows conditional ATMS scope of target fact without contesting its truth value inside its original scope. Use stance='REFUTES' if you intend to contest/attack the target fact.".to_string(),
            );
        }
        "SUPPORTS" => {
            insert_truth_edge(
                pool,
                &NewTruthEdge {
                    project,
                    src_fact_id: inserted.id,
                    dst_fact_id: target.id,
                    kind: TruthEdgeKind::Supports,
                    detector_kind: "EXPLICIT_MCP",
                    detector_score: 1.0,
                    scope_compatible: compatible,
                },
            )
            .await?;
        }
        "REFUTES" => {
            if compatible {
                insert_truth_edge(
                    pool,
                    &NewTruthEdge {
                        project,
                        src_fact_id: inserted.id,
                        dst_fact_id: target.id,
                        kind: TruthEdgeKind::Attacks,
                        detector_kind: "EXPLICIT_MCP",
                        detector_score: 1.0,
                        scope_compatible: true,
                    },
                )
                .await?;
                insert_truth_edge(
                    pool,
                    &NewTruthEdge {
                        project,
                        src_fact_id: target.id,
                        dst_fact_id: inserted.id,
                        kind: TruthEdgeKind::Attacks,
                        detector_kind: "EXPLICIT_MCP",
                        detector_score: 1.0,
                        scope_compatible: true,
                    },
                )
                .await?;
            } else {
                insert_truth_edge(
                    pool,
                    &NewTruthEdge {
                        project,
                        src_fact_id: inserted.id,
                        dst_fact_id: target.id,
                        kind: TruthEdgeKind::QualifiesScope,
                        detector_kind: "EXPLICIT_MCP",
                        detector_score: 1.0,
                        scope_compatible: false,
                    },
                )
                .await?;
                note = Some(
                    "Scopes are disjoint, so REFUTES was recorded as QUALIFIES_SCOPE without contesting the target inside its original scope.".to_string(),
                );
            }
        }
        _ => {}
    }

    let state_map = recompute_cluster_adjudication(pool, project, cluster_id).await?;
    let updated_new = fetch_fact_by_id(pool, project, inserted.id)
        .await?
        .unwrap_or(inserted);
    let updated_target = fetch_fact_by_id(pool, project, target.id).await?;

    Ok(TruthAdjudicateResponse {
        op: "challenge".to_string(),
        project: project.to_string(),
        fact: Some(updated_new),
        target_fact: updated_target,
        topic_cluster_id: Some(cluster_id),
        cluster_neighbors: Vec::new(),
        blind_dossier: None,
        verdict: None,
        witness: None,
        dry_run: None,
        note,
        updated_states: state_map
            .into_iter()
            .map(|(k, v)| (k, v.as_str().to_string()))
            .collect(),
    })
}

async fn adjudicate_dossier(
    pool: &PgPool,
    project: &str,
    req: TruthAdjudicateRequest,
) -> Result<TruthAdjudicateResponse, GatewayError> {
    let cluster_id = if let Some(cid) = req.topic_cluster_id {
        cid
    } else if let Some(fid) = req.fact_id {
        let f = fetch_fact_by_id(pool, project, fid)
            .await?
            .ok_or_else(|| GatewayError::NotFound(format!("truth fact #{fid}")))?;
        f.topic_cluster_id.ok_or_else(|| {
            GatewayError::bad_request(format!("fact #{fid} has no topic_cluster_id"))
        })?
    } else {
        return Err(GatewayError::bad_request(
            "op='dossier' requires `fact_id` or `topic_cluster_id`",
        ));
    };

    let topic_label: String = sqlx::query_scalar(
        "SELECT canonical_label FROM truth_topic_clusters WHERE project = $1 AND id = $2",
    )
    .bind(project)
    .bind(cluster_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| GatewayError::NotFound(format!("topic cluster #{cluster_id}")))?;

    // Find a pair of competing facts in the cluster (preferring an active ATTACKS pair).
    let pair: Option<(i64, i64)> = if let Some(fid) = req.fact_id {
        sqlx::query_as(
            r#"
            SELECT e.src_fact_id, e.dst_fact_id
            FROM truth_edges e
            JOIN truth_facts a ON a.id = e.src_fact_id AND a.invalidated_at IS NULL
            JOIN truth_facts b ON b.id = e.dst_fact_id AND b.invalidated_at IS NULL
            WHERE e.project = $1 AND e.invalidated_at IS NULL AND e.edge_kind = 'ATTACKS'
              AND (e.src_fact_id = $2 OR e.dst_fact_id = $2)
            ORDER BY e.id DESC
            LIMIT 1
            "#,
        )
        .bind(project)
        .bind(fid)
        .fetch_optional(pool)
        .await?
    } else {
        sqlx::query_as(
            r#"
            SELECT e.src_fact_id, e.dst_fact_id
            FROM truth_edges e
            JOIN truth_facts a ON a.id = e.src_fact_id AND a.topic_cluster_id = $2 AND a.invalidated_at IS NULL
            JOIN truth_facts b ON b.id = e.dst_fact_id AND b.topic_cluster_id = $2 AND b.invalidated_at IS NULL
            WHERE e.project = $1 AND e.invalidated_at IS NULL AND e.edge_kind = 'ATTACKS'
            ORDER BY e.id DESC
            LIMIT 1
            "#,
        )
        .bind(project)
        .bind(cluster_id)
        .fetch_optional(pool)
        .await?
    };

    let (id_a, id_b) = match pair {
        Some(p) => p,
        None => {
            let ids: Vec<i64> = sqlx::query_scalar(
                r#"
                SELECT id FROM truth_facts
                WHERE project = $1 AND topic_cluster_id = $2 AND invalidated_at IS NULL
                ORDER BY (adjudication_state = 'CONTESTED') DESC, id ASC
                LIMIT 2
                "#,
            )
            .bind(project)
            .bind(cluster_id)
            .fetch_all(pool)
            .await?;
            if ids.len() < 2 {
                return Err(GatewayError::bad_request(
                    "need at least 2 competing active facts in the cluster to build a blind dossier",
                ));
            }
            (ids[0], ids[1])
        }
    };

    let fa = fetch_fact_by_id(pool, project, id_a)
        .await?
        .ok_or_else(|| GatewayError::NotFound(format!("truth fact #{id_a}")))?;
    let fb = fetch_fact_by_id(pool, project, id_b)
        .await?
        .ok_or_else(|| GatewayError::NotFound(format!("truth fact #{id_b}")))?;

    let crux_a: Option<String> =
        sqlx::query_scalar("SELECT crux_cmd FROM truth_facts WHERE id = $1")
            .bind(fa.id)
            .fetch_one(pool)
            .await?;
    let crux_b: Option<String> =
        sqlx::query_scalar("SELECT crux_cmd FROM truth_facts WHERE id = $1")
            .bind(fb.id)
            .fetch_one(pool)
            .await?;

    let cand_a = BlindCandidateInput {
        fact_id: fa.id,
        proposition: fa
            .proposition_text
            .clone()
            .unwrap_or_else(|| format!("{} {} = {}", fa.subject, fa.predicate, fa.value_json)),
        polarity: fa
            .polarity
            .as_deref()
            .and_then(Polarity::parse)
            .unwrap_or(Polarity::Affirms),
        scope: scope_map_from_json(&fa.scope_json),
        verified_quotes: load_verified_quotes_for_fact(pool, project, &fa.evidence_ref).await?,
        crux_cmd: crux_a,
    };
    let cand_b = BlindCandidateInput {
        fact_id: fb.id,
        proposition: fb
            .proposition_text
            .clone()
            .unwrap_or_else(|| format!("{} {} = {}", fb.subject, fb.predicate, fb.value_json)),
        polarity: fb
            .polarity
            .as_deref()
            .and_then(Polarity::parse)
            .unwrap_or(Polarity::Affirms),
        scope: scope_map_from_json(&fb.scope_json),
        verified_quotes: load_verified_quotes_for_fact(pool, project, &fb.evidence_ref).await?,
        crux_cmd: crux_b,
    };

    let dossier_token = format!("dos_{}", Uuid::new_v4().simple());
    let built = build_blind_dossier(&dossier_token, &topic_label, &cand_a, &cand_b);
    let slot_mapping_json = serde_json::to_value(&built.slot_mapping)?;

    sqlx::query(
        r#"
        INSERT INTO truth_adjudications (
            project, topic_cluster_id, dossier_token, candidate_fact_ids,
            slot_mapping_json, dossier_sha256
        )
        VALUES ($1, $2, $3, $4, $5, $6)
        "#,
    )
    .bind(project)
    .bind(cluster_id)
    .bind(&dossier_token)
    .bind(vec![fa.id, fb.id])
    .bind(&slot_mapping_json)
    .bind(&built.dossier.dossier_sha256)
    .execute(pool)
    .await?;

    Ok(TruthAdjudicateResponse {
        op: "dossier".to_string(),
        project: project.to_string(),
        fact: None,
        target_fact: None,
        topic_cluster_id: Some(cluster_id),
        cluster_neighbors: Vec::new(),
        blind_dossier: Some(built.dossier),
        verdict: None,
        witness: None,
        dry_run: None,
        note: None,
        updated_states: HashMap::new(),
    })
}

async fn adjudicate_verdict(
    pool: &PgPool,
    project: &str,
    req: TruthAdjudicateRequest,
) -> Result<TruthAdjudicateResponse, GatewayError> {
    let token = req
        .dossier_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GatewayError::bad_request("op='verdict' requires `dossier_token`"))?;
    let pass1_choice = req
        .pass1_choice
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GatewayError::bad_request("op='verdict' requires `pass1_choice`"))?;
    let pass2_choice = req
        .pass2_choice
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GatewayError::bad_request("op='verdict' requires `pass2_choice`"))?;
    let judge_model = req
        .judge_model
        .as_deref()
        .or(req.author_model.as_deref())
        .map(str::trim)
        .unwrap_or("");

    let row: Option<(i64, i64, Vec<i64>, serde_json::Value)> = sqlx::query_as(
        r#"
        SELECT id, topic_cluster_id, candidate_fact_ids, slot_mapping_json
        FROM truth_adjudications
        WHERE project = $1 AND dossier_token = $2
        "#,
    )
    .bind(project)
    .bind(token)
    .fetch_optional(pool)
    .await?;

    let (adj_id, cluster_id, candidate_ids, mapping_json) =
        row.ok_or_else(|| GatewayError::NotFound(format!("dossier '{token}'")))?;
    let mapping: SlotMapping = serde_json::from_value(mapping_json)?;

    let author_rows: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT id, author_family, author_model FROM truth_facts WHERE project = $1 AND id = ANY($2::bigint[])",
    )
    .bind(project)
    .bind(&candidate_ids)
    .fetch_all(pool)
    .await?;

    let mut fam_a = Vec::new();
    let mut fam_b = Vec::new();
    for (fid, af, am) in author_rows {
        let fam = if !af.is_empty() {
            af
        } else {
            infer_model_family(&am)
        };
        if fid == mapping.pass1_slot_1_fact_id {
            fam_a.push(fam);
        } else {
            fam_b.push(fam);
        }
    }

    let verdict = evaluate_dual_pass_verdict(
        &mapping,
        &fam_a,
        &fam_b,
        judge_model,
        pass1_choice,
        pass2_choice,
    );

    let (judge_family, p1_win, p2_win, swap_consistent) = match &verdict {
        DualPassVerdict::ConsensusWinner {
            winner_fact_id,
            judge_family,
            swap_consistent,
            ..
        } => (
            judge_family.clone(),
            Some(*winner_fact_id),
            Some(*winner_fact_id),
            Some(*swap_consistent),
        ),
        DualPassVerdict::ScopeSplit {
            judge_family,
            swap_consistent,
        } => (judge_family.clone(), None, None, Some(*swap_consistent)),
        DualPassVerdict::RejectedPositionBias {
            judge_family,
            pass1_winner_fact_id,
            pass2_winner_fact_id,
            ..
        } => (
            judge_family.clone(),
            *pass1_winner_fact_id,
            *pass2_winner_fact_id,
            Some(false),
        ),
        DualPassVerdict::RejectedSameFamily { judge_family, .. }
        | DualPassVerdict::Insufficient { judge_family, .. } => {
            (judge_family.clone(), None, None, Some(false))
        }
    };

    sqlx::query(
        r#"
        UPDATE truth_adjudications
        SET judge_family = $2,
            judge_model = $3,
            pass1_winner_fact_id = $4,
            pass2_winner_fact_id = $5,
            swap_consistent = $6,
            proposed_crux_cmd = COALESCE($7, proposed_crux_cmd),
            resolved_at = NOW()
        WHERE id = $1
        "#,
    )
    .bind(adj_id)
    .bind(&judge_family)
    .bind(judge_model)
    .bind(p1_win)
    .bind(p2_win)
    .bind(swap_consistent)
    .bind(req.crux_cmd.as_deref())
    .execute(pool)
    .await?;

    let mut winner_fact = None;
    let updated_states = if let DualPassVerdict::ConsensusWinner { winner_fact_id, .. } = &verdict {
        // Promote only up to Tier 1 (`BlindCrossFamilyConsensus`), never overriding Tier 2/3.
        sqlx::query(
            "UPDATE truth_facts \
             SET confidence = CASE WHEN evidence_tier < 1 THEN 0.75 ELSE confidence END, \
                 evidence_tier = GREATEST(evidence_tier, 1) \
             WHERE id = $1 AND project = $2",
        )
        .bind(*winner_fact_id)
        .bind(project)
        .execute(pool)
        .await?;

        let states = recompute_cluster_adjudication(pool, project, cluster_id).await?;
        winner_fact = fetch_fact_by_id(pool, project, *winner_fact_id).await?;
        states
            .into_iter()
            .map(|(k, v)| (k, v.as_str().to_string()))
            .collect()
    } else {
        HashMap::new()
    };

    Ok(TruthAdjudicateResponse {
        op: "verdict".to_string(),
        project: project.to_string(),
        fact: winner_fact,
        target_fact: None,
        topic_cluster_id: Some(cluster_id),
        cluster_neighbors: Vec::new(),
        blind_dossier: None,
        verdict: Some(verdict),
        witness: None,
        dry_run: None,
        note: None,
        updated_states,
    })
}

async fn adjudicate_witness(
    pool: &PgPool,
    project: &str,
    req: TruthAdjudicateRequest,
) -> Result<TruthAdjudicateResponse, GatewayError> {
    let fact_id = req
        .fact_id
        .ok_or_else(|| GatewayError::bad_request("op='witness' requires `fact_id`"))?;
    let witness_ref = req
        .witness_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GatewayError::bad_request("op='witness' requires `witness_ref`"))?;

    let fact = fetch_fact_by_id(pool, project, fact_id)
        .await?
        .ok_or_else(|| GatewayError::NotFound(format!("truth fact #{fact_id}")))?;

    let asserted_by_agent = req.author_agent.as_deref().unwrap_or("");
    let asserted_by_family = req
        .author_model
        .as_deref()
        .map(infer_model_family)
        .unwrap_or_default();
    let witness = verify_and_record_witness_with_meta(
        pool,
        project,
        fact_id,
        witness_ref,
        WitnessMeta {
            entailment_claim: req.entailment_claim.as_deref(),
            asserted_by_agent,
            asserted_by_family: &asserted_by_family,
        },
    )
    .await?;
    append_witness_file_path_dep(pool, fact_id, Some(&witness)).await?;

    sqlx::query(
        r#"
        UPDATE truth_facts
        SET confidence = CASE WHEN evidence_tier < 3 THEN 1.00 ELSE LEAST(GREATEST(confidence, 0.95), 1.00) END,
            evidence_tier = GREATEST(evidence_tier, 3),
            evidence_ref = CASE WHEN evidence_ref = '' THEN $2 ELSE evidence_ref END
        WHERE id = $1
        "#,
    )
    .bind(fact_id)
    .bind(witness_ref)
    .execute(pool)
    .await?;

    let updated_states = if let Some(cluster_id) = fact.topic_cluster_id {
        let _ = sqlx::query(
            r#"
            UPDATE truth_adjudications
            SET resolved_witness_id = $2,
                resolved_at = COALESCE(resolved_at, NOW())
            WHERE project = $1 AND topic_cluster_id = $3 AND resolved_witness_id IS NULL
            "#,
        )
        .bind(project)
        .bind(witness.id)
        .bind(cluster_id)
        .execute(pool)
        .await;

        recompute_cluster_adjudication(pool, project, cluster_id)
            .await?
            .into_iter()
            .map(|(k, v)| (k, v.as_str().to_string()))
            .collect()
    } else {
        // Standalone fact without cluster: retire conflicting VERIFIED_TRUE on exact key
        let mut tx = pool.begin().await?;
        sqlx::query(
            r#"
            UPDATE truth_facts
            SET truth_status = 'SUPERSEDED',
                adjudication_state = 'SUPERSEDED',
                invalidated_at = now()
            WHERE project = $1 AND subject = $2 AND predicate = $3
              AND truth_status = 'VERIFIED_TRUE'
              AND invalidated_at IS NULL
              AND id <> $4
            "#,
        )
        .bind(project)
        .bind(&fact.subject)
        .bind(&fact.predicate)
        .bind(fact_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            r#"
            UPDATE truth_facts
            SET truth_status = 'VERIFIED_TRUE',
                adjudication_state = 'VERIFIED_TRUE',
                invalidated_at = NULL
            WHERE id = $1
            "#,
        )
        .bind(fact_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let mut map = HashMap::new();
        map.insert(fact_id, "VERIFIED_TRUE".to_string());
        map
    };

    let updated_fact = fetch_fact_by_id(pool, project, fact_id).await?;

    Ok(TruthAdjudicateResponse {
        op: "witness".to_string(),
        project: project.to_string(),
        fact: updated_fact,
        target_fact: None,
        topic_cluster_id: fact.topic_cluster_id,
        cluster_neighbors: Vec::new(),
        blind_dossier: None,
        verdict: None,
        witness: Some(witness),
        dry_run: None,
        note: None,
        updated_states,
    })
}
