//! Safe garbage collection (`sfoltire gc`) and `VACUUM (ANALYZE)` maintenance.
//!
//! Reclaims expired sessions (and their cascaded messages), old session events,
//! resolved/orphaned failed attempts, stale semantic-map cache rows, and
//! unreferenced ephemeral memory blocks while strictly preserving:
//! - indexed files (`indexed_files`),
//! - ingested knowledge-base documents (`source_kind = 'prose'` with non-empty `path` or `priority >= 0.85`),
//! - blocks referenced by remaining `sessions.folded_mem_ids` or `messages.folded_blocks`,
//! - blocks or events referenced by `truth_facts` or `truth_witnesses`.

use std::time::Instant;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::error::GatewayError;

const MIN_RETENTION_HOURS: i64 = 1;
const MAX_RETENTION_DAYS: i64 = 36_500;
const MAX_RETENTION_HOURS: i64 = MAX_RETENTION_DAYS * 24;

/// Parse a retention spec (`<N>h`, `<N>d`, `<N>w`, case-insensitive, `N > 0`)
/// enforcing the safety bounds `[1 hour, 36500 days]`.
pub fn parse_retention_duration(spec: &str) -> Result<Duration, GatewayError> {
    let trimmed = spec.trim();
    if !trimmed.is_ascii() || trimmed.len() < 2 {
        return Err(GatewayError::Config(format!(
            "invalid --older-than duration {spec:?}: expected <N>h, <N>d, or <N>w (minimum 1h)"
        )));
    }
    let split_idx = trimmed.len() - 1;
    let (num_str, unit_str) = trimmed.split_at(split_idx);
    if !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(GatewayError::Config(format!(
            "invalid --older-than duration {spec:?}: expected positive integer followed by h, d, or w"
        )));
    }
    let value: i64 = num_str.parse().map_err(|_| {
        GatewayError::Config(format!(
            "invalid --older-than duration {spec:?}: number out of range"
        ))
    })?;
    if value <= 0 {
        return Err(GatewayError::Config(format!(
            "invalid --older-than duration {spec:?}: duration must be >= 1h"
        )));
    }

    let multiplier_hours: i64 = match unit_str.to_ascii_lowercase().as_str() {
        "h" => 1,
        "d" => 24,
        "w" => 24 * 7,
        _ => {
            return Err(GatewayError::Config(format!(
                "invalid --older-than duration {spec:?}: unsupported unit {unit_str:?} (use h, d, or w; minimum 1h)"
            )));
        }
    };

    let total_hours = value.checked_mul(multiplier_hours).ok_or_else(|| {
        GatewayError::Config(format!(
            "invalid --older-than duration {spec:?}: exceeds maximum of {MAX_RETENTION_DAYS}d"
        ))
    })?;

    if total_hours < MIN_RETENTION_HOURS {
        return Err(GatewayError::Config(format!(
            "invalid --older-than duration {spec:?}: minimum allowed retention is 1h"
        )));
    }
    if total_hours > MAX_RETENTION_HOURS {
        return Err(GatewayError::Config(format!(
            "invalid --older-than duration {spec:?}: exceeds maximum of {MAX_RETENTION_DAYS}d"
        )));
    }

    Ok(Duration::hours(total_hours))
}

#[derive(Debug, Clone)]
pub struct GcOptions {
    pub older_than: Duration,
    pub project: Option<String>,
    pub dry_run: bool,
    pub no_vacuum: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GcReport {
    pub cutoff: DateTime<Utc>,
    pub project: Option<String>,
    pub dry_run: bool,
    pub sessions_deleted: u64,
    pub messages_deleted: u64,
    pub session_events_deleted: u64,
    pub failed_attempts_deleted: u64,
    pub semantic_map_cache_deleted: u64,
    pub memory_blocks_deleted: u64,
    pub vacuumed: bool,
    pub elapsed_ms: u64,
}

impl GcReport {
    pub fn total_rows(&self) -> u64 {
        self.sessions_deleted
            + self.messages_deleted
            + self.session_events_deleted
            + self.failed_attempts_deleted
            + self.semantic_map_cache_deleted
            + self.memory_blocks_deleted
    }
}

async fn table_exists(
    tx: &mut Transaction<'_, Postgres>,
    name: &str,
) -> Result<bool, GatewayError> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(name)
        .fetch_one(&mut **tx)
        .await?;
    Ok(exists)
}

/// Run garbage collection against `pool` using `opts`.
pub async fn run_gc(pool: &PgPool, opts: &GcOptions) -> Result<GcReport, GatewayError> {
    let cutoff = Utc::now() - opts.older_than;
    run_gc_with_cutoff(pool, opts, cutoff).await
}

/// Execute one automatic retention pass (`SFOLTIRE_RETENTION_DAYS`).
/// When `retention_days == 0`, automatic retention is disabled and returns `Ok(None)`.
pub async fn run_retention_gc_once(
    pool: &PgPool,
    retention_days: u64,
) -> Result<Option<GcReport>, GatewayError> {
    if retention_days == 0 {
        return Ok(None);
    }
    let clamped_days = (retention_days.min(MAX_RETENTION_DAYS as u64)).max(1) as i64;
    let opts = GcOptions {
        older_than: Duration::days(clamped_days),
        project: None,
        dry_run: false,
        no_vacuum: false,
    };
    run_gc(pool, &opts).await.map(Some)
}

/// Spawn the periodic retention worker (runs once at startup and every 24h)
/// when `retention_days > 0`.
pub fn spawn_periodic_retention_gc(
    pool: PgPool,
    retention_days: u64,
) -> Option<tokio::task::JoinHandle<()>> {
    if retention_days == 0 {
        return None;
    }
    Some(tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(86_400));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            match run_retention_gc_once(&pool, retention_days).await {
                Ok(Some(report)) => {
                    tracing::info!(
                        retention_days,
                        sessions = report.sessions_deleted,
                        messages = report.messages_deleted,
                        blocks = report.memory_blocks_deleted,
                        total_rows = report.total_rows(),
                        elapsed_ms = report.elapsed_ms,
                        "periodic retention gc completed"
                    );
                }
                Ok(None) => break,
                Err(err) => {
                    tracing::warn!(retention_days, error = %err, "periodic retention gc failed");
                }
            }
        }
    }))
}

/// Run garbage collection with an explicit `cutoff` timestamp (useful for deterministic tests).
pub async fn run_gc_with_cutoff(
    pool: &PgPool,
    opts: &GcOptions,
    cutoff: DateTime<Utc>,
) -> Result<GcReport, GatewayError> {
    let started = Instant::now();
    let project = opts
        .project
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let mut tx = pool.begin().await?;
    let has_truth_witnesses = table_exists(&mut tx, "public.truth_witnesses").await?;
    let has_semantic_map_cache = table_exists(&mut tx, "public.semantic_map_cache").await?;

    let (
        sessions_deleted,
        messages_deleted,
        session_events_deleted,
        failed_attempts_deleted,
        semantic_map_cache_deleted,
        memory_blocks_deleted,
    ) = if opts.dry_run {
        run_dry_run_counts(
            &mut tx,
            cutoff,
            project.as_deref(),
            has_truth_witnesses,
            has_semantic_map_cache,
        )
        .await?
    } else {
        run_live_deletes(
            &mut tx,
            cutoff,
            project.as_deref(),
            has_truth_witnesses,
            has_semantic_map_cache,
        )
        .await?
    };

    if opts.dry_run {
        tx.rollback().await?;
    } else {
        tx.commit().await?;
    }

    let mut vacuumed = false;
    if !opts.dry_run && !opts.no_vacuum {
        // VACUUM (ANALYZE) must run outside any transaction block (otherwise PG raises 25001).
        let mut tables = vec![
            "sessions",
            "messages",
            "session_events",
            "failed_attempts",
            "memory_blocks",
            "memory_block_chunks",
            "code_edges",
            "truth_facts",
        ];
        if has_semantic_map_cache {
            tables.push("semantic_map_cache");
        }
        if has_truth_witnesses {
            tables.push("truth_witnesses");
        }
        let vacuum_sql = format!("VACUUM (ANALYZE) {}", tables.join(", "));
        sqlx::raw_sql(&vacuum_sql).execute(pool).await?;
        vacuumed = true;
    }

    Ok(GcReport {
        cutoff,
        project,
        dry_run: opts.dry_run,
        sessions_deleted,
        messages_deleted,
        session_events_deleted,
        failed_attempts_deleted,
        semantic_map_cache_deleted,
        memory_blocks_deleted,
        vacuumed,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

async fn run_dry_run_counts(
    tx: &mut Transaction<'_, Postgres>,
    cutoff: DateTime<Utc>,
    project: Option<&str>,
    has_truth_witnesses: bool,
    has_semantic_map_cache: bool,
) -> Result<(u64, u64, u64, u64, u64, u64), GatewayError> {
    // 1. Expired sessions and their cascaded messages.
    let expired_session_ids: Vec<Uuid> = sqlx::query_scalar(
        r#"
        SELECT s.id
        FROM sessions s
        WHERE GREATEST(
            s.updated_at,
            COALESCE((SELECT MAX(m.created_at) FROM messages m WHERE m.session_id = s.id), s.updated_at)
        ) < $1
          AND ($2::text IS NULL OR s.project = $2)
        "#,
    )
    .bind(cutoff)
    .bind(project)
    .fetch_all(&mut **tx)
    .await?;

    let sessions_deleted = expired_session_ids.len() as u64;
    let messages_deleted: i64 = if expired_session_ids.is_empty() {
        0
    } else {
        sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE session_id = ANY($1)")
            .bind(&expired_session_ids)
            .fetch_one(&mut **tx)
            .await?
    };

    // 2. Old session_events (protecting any event referenced by truth_witnesses).
    let session_events_deleted: i64 = if has_truth_witnesses {
        sqlx::query_scalar(
            r#"
            SELECT COUNT(*)
            FROM session_events se
            WHERE se.created_at < $1
              AND ($2::text IS NULL OR se.project = $2)
              AND NOT EXISTS (
                  SELECT 1 FROM truth_witnesses tw WHERE tw.source_event_id = se.event_id
              )
            "#,
        )
        .bind(cutoff)
        .bind(project)
        .fetch_one(&mut **tx)
        .await?
    } else {
        sqlx::query_scalar(
            r#"
            SELECT COUNT(*)
            FROM session_events se
            WHERE se.created_at < $1
              AND ($2::text IS NULL OR se.project = $2)
            "#,
        )
        .bind(cutoff)
        .bind(project)
        .fetch_one(&mut **tx)
        .await?
    };

    // 3. Old resolved or orphaned failed_attempts (including those whose session is expiring).
    let failed_attempts_deleted: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*)
        FROM failed_attempts fa
        WHERE fa.created_at < $1
          AND (
              fa.resolved_at IS NOT NULL
              OR fa.session_id IS NULL
              OR fa.session_id = ANY($3)
          )
          AND ($2::text IS NULL OR fa.project = $2)
        "#,
    )
    .bind(cutoff)
    .bind(project)
    .bind(&expired_session_ids)
    .fetch_one(&mut **tx)
    .await?;

    // 4. Old semantic_map_cache (global cache; only when --project is not set).
    let semantic_map_cache_deleted: i64 = if has_semantic_map_cache && project.is_none() {
        sqlx::query_scalar("SELECT COUNT(*) FROM semantic_map_cache WHERE created_at < $1")
            .bind(cutoff)
            .fetch_one(&mut **tx)
            .await?
    } else {
        0
    };

    // 5. Unreferenced ephemeral memory_blocks (simulating ON DELETE SET NULL from expiring sessions).
    let memory_blocks_deleted: i64 = if has_truth_witnesses {
        sqlx::query_scalar(
            r#"
            SELECT COUNT(*)
            FROM memory_blocks mb
            WHERE mb.created_at < $1
              AND ($2::text IS NULL OR mb.project = $2)
              AND (mb.session_id IS NULL OR mb.session_id = ANY($3))
              AND NOT EXISTS (
                  SELECT 1 FROM indexed_files i
                  WHERE i.project = mb.project AND i.path = mb.path
              )
              AND mb.priority < 0.85
              AND NOT (mb.source_kind = 'prose' AND mb.path <> '')
              AND NOT EXISTS (
                  SELECT 1 FROM sessions s
                  WHERE s.project = mb.project
                    AND NOT (s.id = ANY($3))
                    AND mb.mem_id = ANY(s.folded_mem_ids)
              )
              AND NOT EXISTS (
                  SELECT 1 FROM messages m
                  WHERE (m.session_id IS NULL OR NOT (m.session_id = ANY($3)))
                    AND m.folded_blocks IS NOT NULL
                    AND jsonb_typeof(m.folded_blocks) = 'array'
                    AND EXISTS (
                        SELECT 1 FROM jsonb_array_elements(m.folded_blocks) AS elem
                        WHERE elem->>'mem_id' = mb.mem_id
                           OR (jsonb_typeof(elem) = 'string' AND elem #>> '{}' = mb.mem_id)
                    )
              )
              AND NOT EXISTS (
                  SELECT 1 FROM truth_facts tf
                  WHERE tf.project = mb.project
                    AND tf.evidence_ref <> ''
                    AND (tf.evidence_ref = mb.mem_id OR position(mb.mem_id in tf.evidence_ref) > 0)
              )
              AND NOT EXISTS (
                  SELECT 1 FROM truth_witnesses tw
                  WHERE tw.memory_block_id = mb.mem_id
              )
            "#,
        )
        .bind(cutoff)
        .bind(project)
        .bind(&expired_session_ids)
        .fetch_one(&mut **tx)
        .await?
    } else {
        sqlx::query_scalar(
            r#"
            SELECT COUNT(*)
            FROM memory_blocks mb
            WHERE mb.created_at < $1
              AND ($2::text IS NULL OR mb.project = $2)
              AND (mb.session_id IS NULL OR mb.session_id = ANY($3))
              AND NOT EXISTS (
                  SELECT 1 FROM indexed_files i
                  WHERE i.project = mb.project AND i.path = mb.path
              )
              AND mb.priority < 0.85
              AND NOT (mb.source_kind = 'prose' AND mb.path <> '')
              AND NOT EXISTS (
                  SELECT 1 FROM sessions s
                  WHERE s.project = mb.project
                    AND NOT (s.id = ANY($3))
                    AND mb.mem_id = ANY(s.folded_mem_ids)
              )
              AND NOT EXISTS (
                  SELECT 1 FROM messages m
                  WHERE (m.session_id IS NULL OR NOT (m.session_id = ANY($3)))
                    AND m.folded_blocks IS NOT NULL
                    AND jsonb_typeof(m.folded_blocks) = 'array'
                    AND EXISTS (
                        SELECT 1 FROM jsonb_array_elements(m.folded_blocks) AS elem
                        WHERE elem->>'mem_id' = mb.mem_id
                           OR (jsonb_typeof(elem) = 'string' AND elem #>> '{}' = mb.mem_id)
                    )
              )
              AND NOT EXISTS (
                  SELECT 1 FROM truth_facts tf
                  WHERE tf.project = mb.project
                    AND tf.evidence_ref <> ''
                    AND (tf.evidence_ref = mb.mem_id OR position(mb.mem_id in tf.evidence_ref) > 0)
              )
            "#,
        )
        .bind(cutoff)
        .bind(project)
        .bind(&expired_session_ids)
        .fetch_one(&mut **tx)
        .await?
    };

    Ok((
        sessions_deleted,
        messages_deleted.max(0) as u64,
        session_events_deleted.max(0) as u64,
        failed_attempts_deleted.max(0) as u64,
        semantic_map_cache_deleted.max(0) as u64,
        memory_blocks_deleted.max(0) as u64,
    ))
}

async fn run_live_deletes(
    tx: &mut Transaction<'_, Postgres>,
    cutoff: DateTime<Utc>,
    project: Option<&str>,
    has_truth_witnesses: bool,
    has_semantic_map_cache: bool,
) -> Result<(u64, u64, u64, u64, u64, u64), GatewayError> {
    // 1. Expired sessions + their messages.
    let expired_session_ids: Vec<Uuid> = sqlx::query_scalar(
        r#"
        SELECT s.id
        FROM sessions s
        WHERE GREATEST(
            s.updated_at,
            COALESCE((SELECT MAX(m.created_at) FROM messages m WHERE m.session_id = s.id), s.updated_at)
        ) < $1
          AND ($2::text IS NULL OR s.project = $2)
        "#,
    )
    .bind(cutoff)
    .bind(project)
    .fetch_all(&mut **tx)
    .await?;

    let (sessions_deleted, messages_deleted) = if expired_session_ids.is_empty() {
        (0u64, 0u64)
    } else {
        let msgs = sqlx::query("DELETE FROM messages WHERE session_id = ANY($1)")
            .bind(&expired_session_ids)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        let sess = sqlx::query("DELETE FROM sessions WHERE id = ANY($1)")
            .bind(&expired_session_ids)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        (sess, msgs)
    };

    // 2. Old session_events (protecting truth_witnesses.source_event_id when table exists).
    let session_events_deleted = if has_truth_witnesses {
        sqlx::query(
            r#"
            DELETE FROM session_events se
            WHERE se.created_at < $1
              AND ($2::text IS NULL OR se.project = $2)
              AND NOT EXISTS (
                  SELECT 1 FROM truth_witnesses tw WHERE tw.source_event_id = se.event_id
              )
            "#,
        )
        .bind(cutoff)
        .bind(project)
        .execute(&mut **tx)
        .await?
        .rows_affected()
    } else {
        sqlx::query(
            r#"
            DELETE FROM session_events se
            WHERE se.created_at < $1
              AND ($2::text IS NULL OR se.project = $2)
            "#,
        )
        .bind(cutoff)
        .bind(project)
        .execute(&mut **tx)
        .await?
        .rows_affected()
    };

    // 3. Old resolved or orphaned failed_attempts (sessions deleted in step 1 already set session_id = NULL).
    let failed_attempts_deleted = sqlx::query(
        r#"
        DELETE FROM failed_attempts fa
        WHERE fa.created_at < $1
          AND (fa.resolved_at IS NOT NULL OR fa.session_id IS NULL)
          AND ($2::text IS NULL OR fa.project = $2)
        "#,
    )
    .bind(cutoff)
    .bind(project)
    .execute(&mut **tx)
    .await?
    .rows_affected();

    // 4. Old semantic_map_cache (global cache; only when --project is not set).
    let semantic_map_cache_deleted = if has_semantic_map_cache && project.is_none() {
        sqlx::query("DELETE FROM semantic_map_cache WHERE created_at < $1")
            .bind(cutoff)
            .execute(&mut **tx)
            .await?
            .rows_affected()
    } else {
        0
    };

    // 5. Unreferenced ephemeral memory_blocks (ON DELETE CASCADE cleans memory_block_chunks & code_edges).
    let memory_blocks_deleted = if has_truth_witnesses {
        sqlx::query(
            r#"
            DELETE FROM memory_blocks mb
            WHERE mb.created_at < $1
              AND ($2::text IS NULL OR mb.project = $2)
              AND mb.session_id IS NULL
              AND NOT EXISTS (
                  SELECT 1 FROM indexed_files i
                  WHERE i.project = mb.project AND i.path = mb.path
              )
              AND mb.priority < 0.85
              AND NOT (mb.source_kind = 'prose' AND mb.path <> '')
              AND NOT EXISTS (
                  SELECT 1 FROM sessions s
                  WHERE s.project = mb.project
                    AND mb.mem_id = ANY(s.folded_mem_ids)
              )
              AND NOT EXISTS (
                  SELECT 1 FROM messages m
                  WHERE m.folded_blocks IS NOT NULL
                    AND jsonb_typeof(m.folded_blocks) = 'array'
                    AND EXISTS (
                        SELECT 1 FROM jsonb_array_elements(m.folded_blocks) AS elem
                        WHERE elem->>'mem_id' = mb.mem_id
                           OR (jsonb_typeof(elem) = 'string' AND elem #>> '{}' = mb.mem_id)
                    )
              )
              AND NOT EXISTS (
                  SELECT 1 FROM truth_facts tf
                  WHERE tf.project = mb.project
                    AND tf.evidence_ref <> ''
                    AND (tf.evidence_ref = mb.mem_id OR position(mb.mem_id in tf.evidence_ref) > 0)
              )
              AND NOT EXISTS (
                  SELECT 1 FROM truth_witnesses tw
                  WHERE tw.memory_block_id = mb.mem_id
              )
            "#,
        )
        .bind(cutoff)
        .bind(project)
        .execute(&mut **tx)
        .await?
        .rows_affected()
    } else {
        sqlx::query(
            r#"
            DELETE FROM memory_blocks mb
            WHERE mb.created_at < $1
              AND ($2::text IS NULL OR mb.project = $2)
              AND mb.session_id IS NULL
              AND NOT EXISTS (
                  SELECT 1 FROM indexed_files i
                  WHERE i.project = mb.project AND i.path = mb.path
              )
              AND mb.priority < 0.85
              AND NOT (mb.source_kind = 'prose' AND mb.path <> '')
              AND NOT EXISTS (
                  SELECT 1 FROM sessions s
                  WHERE s.project = mb.project
                    AND mb.mem_id = ANY(s.folded_mem_ids)
              )
              AND NOT EXISTS (
                  SELECT 1 FROM messages m
                  WHERE m.folded_blocks IS NOT NULL
                    AND jsonb_typeof(m.folded_blocks) = 'array'
                    AND EXISTS (
                        SELECT 1 FROM jsonb_array_elements(m.folded_blocks) AS elem
                        WHERE elem->>'mem_id' = mb.mem_id
                           OR (jsonb_typeof(elem) = 'string' AND elem #>> '{}' = mb.mem_id)
                    )
              )
              AND NOT EXISTS (
                  SELECT 1 FROM truth_facts tf
                  WHERE tf.project = mb.project
                    AND tf.evidence_ref <> ''
                    AND (tf.evidence_ref = mb.mem_id OR position(mb.mem_id in tf.evidence_ref) > 0)
              )
            "#,
        )
        .bind(cutoff)
        .bind(project)
        .execute(&mut **tx)
        .await?
        .rows_affected()
    };

    Ok((
        sessions_deleted,
        messages_deleted,
        session_events_deleted,
        failed_attempts_deleted,
        semantic_map_cache_deleted,
        memory_blocks_deleted,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_retention_duration_accepts_valid_specs() {
        assert_eq!(parse_retention_duration("1h").unwrap(), Duration::hours(1));
        assert_eq!(
            parse_retention_duration("24H").unwrap(),
            Duration::hours(24)
        );
        assert_eq!(parse_retention_duration("30d").unwrap(), Duration::days(30));
        assert_eq!(
            parse_retention_duration(" 2W ").unwrap(),
            Duration::days(14)
        );
        assert_eq!(
            parse_retention_duration("36500d").unwrap(),
            Duration::days(36_500)
        );
    }

    #[test]
    fn parse_retention_duration_rejects_invalid_and_out_of_bounds_specs() {
        for bad in [
            "",
            "0h",
            "0d",
            "30m",
            "59s",
            "-5d",
            "abc",
            "d",
            "30",
            "36501d",
            "5215w",
            "99999999999999999999d",
            "30ñ",
            "€",
        ] {
            let err = parse_retention_duration(bad)
                .expect_err(&format!("expected {bad:?} to be rejected"));
            assert!(
                matches!(err, GatewayError::Config(_)),
                "expected GatewayError::Config for {bad:?}, got {err:?}"
            );
        }
    }
}
