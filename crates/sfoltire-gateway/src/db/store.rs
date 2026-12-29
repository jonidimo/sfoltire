use pgvector::HalfVector;
use sqlx::postgres::{PgPoolOptions, Postgres};
use sqlx::{Executor, FromRow, PgPool};
use uuid::Uuid;

use crate::db::models::*;
use crate::error::GatewayError;

pub async fn connect(url: &str, max_conns: u32) -> Result<PgPool, GatewayError> {
    // Cheap TCP pre-check: a wrong host/port must fail in ~3 s with an
    // actionable message instead of a raw `pool timed out` after 10 s.
    probe_database_host(url)
        .await
        .map_err(|reason| database_connect_help(url, &reason))?;
    let pool = PgPoolOptions::new()
        .max_connections(max_conns)
        .acquire_timeout(std::time::Duration::from_secs(10))
        .connect(url)
        .await
        .map_err(|e| database_connect_help(url, &e.to_string()))?;
    Ok(pool)
}

/// Host and port to probe, or `None` when the URL has no host (e.g. a Unix
/// socket path). `Url::host_str` keeps the brackets around IPv6 literals
/// (`[::1]`), which `TcpStream::connect` cannot resolve, so they are stripped.
fn probe_target(url: &str) -> Result<Option<(String, u16)>, String> {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return Err(
            "DATABASE_URL is not a valid URL (expected postgres://user:password@host:port/database)"
                .to_string(),
        );
    };
    let Some(host) = parsed.host_str().filter(|h| !h.is_empty()) else {
        return Ok(None);
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    Ok(Some((host.to_string(), parsed.port().unwrap_or(5432))))
}

/// Best-effort TCP reachability check for the host:port in `DATABASE_URL`.
/// Skipped when the URL has no host (e.g. a Unix socket path), so socket-only
/// setups on Linux/macOS keep working untouched.
pub(crate) async fn probe_database_host(url: &str) -> Result<(), String> {
    let Some((host, port)) = probe_target(url)? else {
        return Ok(());
    };
    match tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::net::TcpStream::connect((host.as_str(), port)),
    )
    .await
    {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(format!("cannot reach {host}:{port}: {e}")),
        Err(_) => Err(format!("timed out after 3 s connecting to {host}:{port}")),
    }
}

/// Turn a raw connection failure into a guided, copy-pasteable message.
fn database_connect_help(url: &str, cause: &str) -> GatewayError {
    let masked = crate::settings::mask_database_url(url);
    let source = if std::env::var_os("DATABASE_URL").is_some() {
        format!("DATABASE_URL={masked}")
    } else {
        format!("DATABASE_URL is not set, so the built-in default is used: {masked}")
    };
    let msg = format!(
        "cannot reach PostgreSQL ({cause}).\n  {source}\n\n\
         Pick one option and set DATABASE_URL accordingly:\n\
         \x20 1. Local PostgreSQL 17 + pgvector:\n\
         \x20      DATABASE_URL=postgres://sfoltire:CHANGE_ME@127.0.0.1:5433/sfoltire\n\
         \x20 2. PostgreSQL 17 + pgvector on your LAN:\n\
         \x20      DATABASE_URL=postgres://<user>:<password>@<LAN-IP>:5433/sfoltire\n\
         \x20 3. Docker Compose (Docker Desktop does not install on Windows 10 LTSC):\n\
         \x20      docker compose up -d postgres embedder\n\
         \x20      DATABASE_URL=postgres://sfoltire:CHANGE_ME@127.0.0.1:5433/sfoltire\n\n\
         Put DATABASE_URL in `.env` next to sfoltire.exe (or in the current folder); it is loaded automatically."
    );
    GatewayError::Config(msg)
}

pub async fn migrate(pool: &PgPool) -> Result<(), GatewayError> {
    let mut migrator = sqlx::migrate!("../../migrations");
    // A removed/renamed migration file must not brick an existing database.
    migrator.set_ignore_missing(true);
    migrator.run(pool).await?;
    Ok(())
}

// ── sessions ────────────────────────────────────────────────────────────────

async fn ensure_project_row<'e, E>(executor: E, project: &str) -> Result<(), GatewayError>
where
    E: Executor<'e, Database = Postgres>,
{
    let trimmed = project.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO projects (project, title) VALUES ($1, $1) ON CONFLICT (project) DO NOTHING",
    )
    .bind(trimmed)
    .execute(executor)
    .await?;
    Ok(())
}

pub async fn create_session(
    pool: &PgPool,
    project: &str,
    model: &str,
) -> Result<Session, GatewayError> {
    ensure_project_row(pool, project).await?;
    let session = sqlx::query_as::<_, Session>(
        r#"
        INSERT INTO sessions (project, model)
        VALUES ($1, $2)
        RETURNING id, project, model, created_at, updated_at, is_active, folded_mem_ids,
                  last_prompt_chars, last_prompt_tokens, last_cached_tokens, max_ctx_tokens
        "#,
    )
    .bind(project)
    .bind(model)
    .fetch_one(pool)
    .await?;
    Ok(session)
}

pub async fn get_session(pool: &PgPool, id: Uuid) -> Result<Option<Session>, GatewayError> {
    let session = sqlx::query_as::<_, Session>(
        r#"
        SELECT id, project, model, created_at, updated_at, is_active, folded_mem_ids,
               last_prompt_chars, last_prompt_tokens, last_cached_tokens, max_ctx_tokens
        FROM sessions WHERE id = $1
        "#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(session)
}

/// Reuse the most recent active session for a project, creating one if needed.
pub async fn ensure_session(
    pool: &PgPool,
    project: &str,
    model: &str,
) -> Result<Session, GatewayError> {
    if let Some(session) = sqlx::query_as::<_, Session>(
        r#"
        SELECT id, project, model, created_at, updated_at, is_active, folded_mem_ids,
               last_prompt_chars, last_prompt_tokens, last_cached_tokens, max_ctx_tokens
        FROM sessions
        WHERE project = $1 AND is_active
        ORDER BY created_at DESC
        LIMIT 1
        "#,
    )
    .bind(project)
    .fetch_optional(pool)
    .await?
    {
        return Ok(session);
    }
    create_session(pool, project, model).await
}

/// Reuse the newest active session for `(project, system_prompt_hash)` so
/// stateless auxiliary requests (approval judges, title generators) never
/// pollute the main coding session's telemetry and KV-cache graph.
///
/// The row is inserted with its hash in a single statement. A transaction-level
/// advisory lock serializes first-use per project, so two concurrent requests
/// cannot both create a session for a new hash. Legacy rows (`NULL` hash) are
/// adopted once by hash-less requests; hash-keyed requests get their own row
/// alongside them, with a warning because the project now has two actives.
pub async fn ensure_session_with_hash(
    pool: &PgPool,
    project: &str,
    model: &str,
    system_hash: Option<&str>,
) -> Result<Session, GatewayError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(format!("sfoltire:session:{project}"))
        .execute(&mut *tx)
        .await?;

    if let Some(session) = sqlx::query_as::<_, Session>(
        r#"
        SELECT id, project, model, created_at, updated_at, is_active, folded_mem_ids,
               last_prompt_chars, last_prompt_tokens, last_cached_tokens, max_ctx_tokens
        FROM sessions
        WHERE project = $1 AND is_active AND system_prompt_hash IS NOT DISTINCT FROM $2
        ORDER BY updated_at DESC
        LIMIT 1
        "#,
    )
    .bind(project)
    .bind(system_hash)
    .fetch_optional(&mut *tx)
    .await?
    {
        tx.commit().await?;
        return Ok(session);
    }

    if system_hash.is_some() {
        let others: Vec<(Uuid, Option<String>)> = sqlx::query_as(
            "SELECT id, system_prompt_hash FROM sessions WHERE project = $1 AND is_active",
        )
        .bind(project)
        .fetch_all(&mut *tx)
        .await?;
        if others
            .iter()
            .any(|(_, hash)| hash.as_deref() != system_hash)
        {
            tracing::warn!(
                project,
                "creating a new system-prompt-isolated session alongside an existing active session"
            );
        }
    }

    ensure_project_row(&mut *tx, project).await?;
    let session = sqlx::query_as::<_, Session>(
        r#"
        INSERT INTO sessions (project, model, system_prompt_hash)
        VALUES ($1, $2, $3)
        RETURNING id, project, model, created_at, updated_at, is_active, folded_mem_ids,
                  last_prompt_chars, last_prompt_tokens, last_cached_tokens, max_ctx_tokens
        "#,
    )
    .bind(project)
    .bind(model)
    .bind(system_hash)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(session)
}

/// Look up a session by explicit client-supplied UUID (e.g. Pi `x-session-id`),
/// creating it atomically if this is the first turn of that client session.
pub async fn ensure_session_by_id(
    pool: &PgPool,
    id: Uuid,
    project: &str,
    model: &str,
) -> Result<Session, GatewayError> {
    ensure_project_row(pool, project).await?;
    let session = sqlx::query_as::<_, Session>(
        r#"
        INSERT INTO sessions (id, project, model)
        VALUES ($1, $2, $3)
        ON CONFLICT (id) DO UPDATE SET updated_at = sessions.updated_at
        RETURNING id, project, model, created_at, updated_at, is_active, folded_mem_ids,
                  last_prompt_chars, last_prompt_tokens, last_cached_tokens, max_ctx_tokens
        "#,
    )
    .bind(id)
    .bind(project)
    .bind(model)
    .fetch_one(pool)
    .await?;
    Ok(session)
}

pub async fn append_session_folded_ids(
    pool: &PgPool,
    session_id: Uuid,
    mem_ids: &[String],
) -> Result<(), GatewayError> {
    if mem_ids.is_empty() {
        return Ok(());
    }
    sqlx::query(
        r#"
        UPDATE sessions
        SET folded_mem_ids = (
            SELECT ARRAY(
                SELECT DISTINCT x
                FROM unnest(folded_mem_ids || $2::text[]) AS t(x)
                WHERE x <> ''
                ORDER BY x
            )
        ),
        updated_at = now()
        WHERE id = $1
        "#,
    )
    .bind(session_id)
    .bind(mem_ids)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn touch_session(pool: &PgPool, id: Uuid) -> Result<(), GatewayError> {
    sqlx::query("UPDATE sessions SET updated_at = now() WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Keep the session label in sync with the model that actually served the last
/// completed turn. Clients may switch upstreams mid-session (for example from a
/// cloud model to TabbyAPI); without this the UI keeps showing the model that
/// happened to be present when the session row was first created.
pub async fn update_session_model(
    pool: &PgPool,
    id: Uuid,
    model: &str,
) -> Result<(), GatewayError> {
    let model = model.trim();
    if model.is_empty() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE sessions SET model = $2, updated_at = now() \
         WHERE id = $1 AND model IS DISTINCT FROM $2",
    )
    .bind(id)
    .bind(model)
    .execute(pool)
    .await?;
    Ok(())
}

/// Persist the resolved context window (`sessions.max_ctx_tokens`, S3) for a
/// session's current upstream+model. `None` clears the window back to
/// "not yet resolved" — never a synthetic estimate.
pub async fn update_session_max_ctx(
    pool: &PgPool,
    id: Uuid,
    max_ctx_tokens: Option<i32>,
) -> Result<(), GatewayError> {
    sqlx::query("UPDATE sessions SET max_ctx_tokens = $2 WHERE id = $1")
        .bind(id)
        .bind(max_ctx_tokens)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn update_session_project(
    pool: &PgPool,
    id: Uuid,
    project: &str,
) -> Result<(), GatewayError> {
    sqlx::query("UPDATE sessions SET project = $2, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(project)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn update_session_prompt_chars(
    pool: &PgPool,
    id: Uuid,
    prompt_chars: i32,
) -> Result<(), GatewayError> {
    sqlx::query("UPDATE sessions SET last_prompt_chars = $2, updated_at = now() WHERE id = $1")
        .bind(id)
        .bind(prompt_chars.max(0))
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn update_session_token_telemetry(
    pool: &PgPool,
    id: Uuid,
    prompt_tokens: Option<i32>,
    cached_tokens: Option<i32>,
) -> Result<(), GatewayError> {
    if let Some(pt) = prompt_tokens.filter(|&n| n > 0) {
        let ct = cached_tokens.unwrap_or(0).max(0);
        sqlx::query(
            "UPDATE sessions SET last_prompt_tokens = $2, last_cached_tokens = $3, updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .bind(pt)
        .bind(ct)
        .execute(pool)
        .await?;
    } else {
        touch_session(pool, id).await?;
    }
    Ok(())
}

// ── messages ────────────────────────────────────────────────────────────────

pub async fn insert_message(pool: &PgPool, msg: &NewMessage) -> Result<i64, GatewayError> {
    let clean_role = sfoltire_core::strip_nul(&msg.role);
    let clean_content = sfoltire_core::redact_secrets(&msg.raw_content);
    let clean_reasoning = msg.reasoning.as_deref().map(sfoltire_core::redact_secrets);
    let clean_folded = msg
        .folded_blocks
        .as_ref()
        .map(sfoltire_core::redact_json_secrets);
    let id = sqlx::query_scalar::<_, i64>(
        r#"
        INSERT INTO messages
            (session_id, role, raw_content, reasoning, prompt_tokens, cached_tokens,
             ttft_ms, tok_s, folded_blocks, pruned)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
        RETURNING id
        "#,
    )
    .bind(msg.session_id)
    .bind(&clean_role)
    .bind(&clean_content)
    .bind(&clean_reasoning)
    .bind(msg.prompt_tokens)
    .bind(msg.cached_tokens)
    .bind(msg.ttft_ms)
    .bind(msg.tok_s)
    .bind(&clean_folded)
    .bind(msg.pruned)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

pub async fn messages_for_session(
    pool: &PgPool,
    session_id: Uuid,
    limit: i64,
) -> Result<Vec<Message>, GatewayError> {
    let messages = sqlx::query_as::<_, Message>(
        r#"
        SELECT id, session_id, role, raw_content, reasoning, prompt_tokens, cached_tokens,
               ttft_ms, tok_s, folded_blocks, pruned, created_at
        FROM messages
        WHERE session_id = $1
        ORDER BY created_at DESC, id DESC
        LIMIT $2
        "#,
    )
    .bind(session_id)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(messages)
}

/// Most recent user turn, plus whether a substantive assistant answer followed.
///
/// Agents resend the same user message on every `tool_call` round-trip; the
/// proxy uses this to keep one row per real turn instead of one per HTTP call.
#[derive(Debug, Clone, FromRow)]
pub struct LastUserTurn {
    pub id: i64,
    pub content: String,
    pub answered: bool,
    pub folded_blocks: Option<serde_json::Value>,
}

pub async fn last_user_turn(
    pool: &PgPool,
    session_id: Uuid,
) -> Result<Option<LastUserTurn>, GatewayError> {
    let row = sqlx::query_as::<_, LastUserTurn>(
        r#"
        SELECT m.id,
               m.raw_content AS content,
               EXISTS(
                   SELECT 1 FROM messages a
                   WHERE a.session_id = m.session_id
                     AND a.id > m.id
                     AND a.role = 'assistant'
                     AND btrim(a.raw_content) <> ''
               ) AS answered,
               m.folded_blocks
        FROM messages m
        WHERE m.session_id = $1 AND m.role = 'user'
        ORDER BY m.id DESC
        LIMIT 1
        "#,
    )
    .bind(session_id)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn update_message_folds(
    pool: &PgPool,
    id: i64,
    folded: Option<&serde_json::Value>,
    pruned: bool,
) -> Result<(), GatewayError> {
    sqlx::query("UPDATE messages SET folded_blocks = $2, pruned = $3 WHERE id = $1")
        .bind(id)
        .bind(folded)
        .bind(pruned)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn delete_session(pool: &PgPool, id: Uuid) -> Result<bool, GatewayError> {
    let result = sqlx::query("DELETE FROM sessions WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

/// Delete sessions by age (0 = any age), optionally only those with no messages.
pub async fn clear_sessions(
    pool: &PgPool,
    project: Option<&str>,
    older_than_days: i64,
    empty_only: bool,
) -> Result<u64, GatewayError> {
    let ids = sqlx::query_scalar::<_, Uuid>(
        r#"
        DELETE FROM sessions s
        WHERE ($1::text IS NULL OR s.project = $1)
          AND (NOT $3::bool OR NOT EXISTS (
                SELECT 1 FROM messages m WHERE m.session_id = s.id
          ))
          AND ($2::bigint <= 0 OR GREATEST(
                s.updated_at,
                COALESCE((
                    SELECT MAX(m.created_at) FROM messages m WHERE m.session_id = s.id
                ), s.updated_at)
              ) < now() - make_interval(days => $2::int))
        RETURNING s.id
        "#,
    )
    .bind(project)
    .bind(older_than_days)
    .bind(empty_only)
    .fetch_all(pool)
    .await?;
    Ok(ids.len() as u64)
}

/// File paths one hop away from `seeds` in `code_edges` (both directions).
pub async fn connected_paths(
    pool: &PgPool,
    project: &str,
    seeds: &[String],
) -> Result<Vec<String>, GatewayError> {
    if seeds.is_empty() {
        return Ok(Vec::new());
    }
    let paths = sqlx::query_scalar::<_, String>(
        r#"
        WITH seed_blocks AS (
            SELECT mem_id
            FROM memory_blocks
            WHERE project = $1 AND path = ANY($2)
        ),
        neighbours AS (
            SELECT e.dst_mem_id AS mem_id
            FROM code_edges e
            WHERE e.project = $1 AND e.weight > 0
              AND e.src_mem_id IN (SELECT mem_id FROM seed_blocks)
            UNION
            SELECT e.src_mem_id AS mem_id
            FROM code_edges e
            WHERE e.project = $1 AND e.weight > 0
              AND e.dst_mem_id IN (SELECT mem_id FROM seed_blocks)
        )
        SELECT DISTINCT mb.path
        FROM memory_blocks mb
        WHERE mb.project = $1 AND mb.path <> ''
          AND mb.mem_id IN (SELECT mem_id FROM neighbours)
        "#,
    )
    .bind(project)
    .bind(seeds)
    .fetch_all(pool)
    .await?;
    Ok(paths)
}

/// Bidirectional bounded BFS (up to `max_hops`, clamped to `3`) over structural
/// `code_edges` (`call`, `import`, `inherit`, `use`, `define`) starting from
/// `frontier_paths`.
///
/// Fast-path `O(1)`: returns an empty [`AstDistanceMap`] without loading graph
/// tables when `frontier_paths` is empty or the project has no structural edges.
pub async fn ast_distances_from_frontier(
    pool: &PgPool,
    project: &str,
    frontier_paths: &[String],
    max_hops: u8,
) -> Result<sfoltire_core::ast_eviction::AstDistanceMap, GatewayError> {
    use sfoltire_core::ast_eviction::{
        normalize_ast_path, path_matches_set, AstDistanceMap, MAX_TRACKED_AST_HOPS,
    };
    use std::collections::{HashMap, HashSet, VecDeque};

    let frontier_set: HashSet<String> = frontier_paths
        .iter()
        .map(|p| normalize_ast_path(p))
        .filter(|p| !p.is_empty())
        .collect();
    if frontier_set.is_empty() {
        return Ok(AstDistanceMap::default());
    }

    let has_edges: bool = sqlx::query_scalar(
        r#"
        SELECT EXISTS(
            SELECT 1
            FROM code_edges
            WHERE project = $1
              AND weight > 0
              AND edge_kind IN ('call', 'import', 'inherit', 'use', 'define')
            LIMIT 1
        )
        "#,
    )
    .bind(project)
    .fetch_one(pool)
    .await?;
    if !has_edges {
        return Ok(AstDistanceMap::default());
    }

    let edges: Vec<(String, String)> = sqlx::query_as(
        r#"
        SELECT src_mem_id, dst_mem_id
        FROM code_edges
        WHERE project = $1
          AND weight > 0
          AND edge_kind IN ('call', 'import', 'inherit', 'use', 'define')
        "#,
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    if edges.is_empty() {
        return Ok(AstDistanceMap::default());
    }

    let block_paths: Vec<(String, String)> = sqlx::query_as(
        r#"
        SELECT mem_id, path
        FROM memory_blocks
        WHERE project = $1
          AND path <> ''
        "#,
    )
    .bind(project)
    .fetch_all(pool)
    .await?;

    let mut mem_to_path: HashMap<&str, &str> = HashMap::with_capacity(block_paths.len());
    let mut seed_mem_ids: Vec<&str> = Vec::new();
    let mut distances = AstDistanceMap::new();

    for (mem_id, path) in &block_paths {
        mem_to_path.insert(mem_id.as_str(), path.as_str());
        if path_matches_set(path, &frontier_set) {
            seed_mem_ids.push(mem_id.as_str());
            distances.insert(path, 0);
        }
    }
    if seed_mem_ids.is_empty() {
        return Ok(AstDistanceMap::default());
    }

    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for (src, dst) in &edges {
        adj.entry(src.as_str()).or_default().push(dst.as_str());
        adj.entry(dst.as_str()).or_default().push(src.as_str());
    }

    let hop_cap = max_hops.min(MAX_TRACKED_AST_HOPS);
    let mut visited: HashSet<&str> = HashSet::with_capacity(seed_mem_ids.len() * 4);
    let mut queue: VecDeque<(&str, u8)> = VecDeque::new();
    for seed in seed_mem_ids {
        if visited.insert(seed) {
            queue.push_back((seed, 0));
        }
    }

    while let Some((node, dist)) = queue.pop_front() {
        if let Some(&p) = mem_to_path.get(node) {
            distances.insert(p, dist);
        }
        if dist >= hop_cap {
            continue;
        }
        if let Some(neighbors) = adj.get(node) {
            for &next in neighbors {
                if visited.insert(next) {
                    queue.push_back((next, dist + 1));
                }
            }
        }
    }

    Ok(distances)
}

// ── memory blocks ───────────────────────────────────────────────────────────

const MEMORY_COLUMNS: &str = "mem_id, project, source_kind, path, symbol, line_start, \
     line_end, raw_content, folded_summary, content_sha256, embedding, priority, session_id, created_at";

/// Batch upsert. Embeddings are optional: folding must never block on the
/// embedding service, so pruned blocks are inserted immediately and filled in
/// asynchronously by the embed worker.
pub async fn upsert_memory_blocks<'e, E>(
    executor: E,
    blocks: &[NewMemoryBlock],
) -> Result<u64, GatewayError>
where
    E: Executor<'e, Database = Postgres>,
{
    if blocks.is_empty() {
        return Ok(0);
    }
    let mut mem_ids = Vec::with_capacity(blocks.len());
    let mut projects = Vec::with_capacity(blocks.len());
    let mut kinds = Vec::with_capacity(blocks.len());
    let mut paths = Vec::with_capacity(blocks.len());
    let mut symbols = Vec::with_capacity(blocks.len());
    let mut line_starts = Vec::with_capacity(blocks.len());
    let mut line_ends = Vec::with_capacity(blocks.len());
    let mut raw = Vec::with_capacity(blocks.len());
    let mut summaries = Vec::with_capacity(blocks.len());
    let mut hashes = Vec::with_capacity(blocks.len());
    let mut embeddings: Vec<Option<HalfVector>> = Vec::with_capacity(blocks.len());
    let mut priorities = Vec::with_capacity(blocks.len());
    let mut session_ids: Vec<Option<Uuid>> = Vec::with_capacity(blocks.len());

    for b in blocks {
        let clean_raw = sfoltire_core::redact_secrets(&b.raw_content);
        let clean_summary = sfoltire_core::redact_secrets(&b.folded_summary);
        let effective_hash = if clean_raw == b.raw_content {
            b.content_sha256.clone()
        } else {
            hex::decode(sfoltire_core::FoldedBlock::content_hash(&clean_raw))
                .unwrap_or_else(|_| b.content_sha256.clone())
        };
        mem_ids.push(sfoltire_core::strip_nul(&b.mem_id));
        projects.push(sfoltire_core::strip_nul(&b.project));
        kinds.push(sfoltire_core::strip_nul(&b.source_kind));
        paths.push(sfoltire_core::strip_nul(&b.path));
        symbols.push(sfoltire_core::strip_nul(&b.symbol));
        line_starts.push(b.line_start);
        line_ends.push(b.line_end);
        raw.push(clean_raw);
        summaries.push(clean_summary);
        hashes.push(effective_hash);
        embeddings.push(b.embedding.clone());
        priorities.push(b.priority);
        session_ids.push(b.session_id);
    }

    let count = sqlx::query_scalar::<_, i64>(
        r#"
        WITH input_rows AS (
            SELECT DISTINCT ON (mem_id)
                   mem_id, project, source_kind, path, symbol,
                   line_start, line_end, raw_content, folded_summary,
                   content_sha256, embedding, priority, session_id
            FROM UNNEST(
                $1::text[], $2::text[], $3::text[], $4::text[], $5::text[],
                $6::int[], $7::int[], $8::text[], $9::text[], $10::bytea[],
                $11::halfvec[], $12::real[], $13::uuid[]
            ) AS t(
                mem_id, project, source_kind, path, symbol,
                line_start, line_end, raw_content, folded_summary,
                content_sha256, embedding, priority, session_id
            )
            ORDER BY mem_id
        ),
        stale_null_embed AS (
            SELECT mb.mem_id
            FROM memory_blocks mb
            JOIN input_rows ir ON ir.mem_id = mb.mem_id
            WHERE mb.project = ir.project
              AND ir.embedding IS NULL
              AND mb.content_sha256 IS DISTINCT FROM ir.content_sha256
        ),
        inline_embed_rows AS (
            SELECT ir.mem_id
            FROM input_rows ir
            LEFT JOIN memory_blocks mb ON mb.mem_id = ir.mem_id
            WHERE ir.embedding IS NOT NULL
              AND (mb.mem_id IS NULL OR mb.project = ir.project)
        ),
        purged_chunks AS (
            DELETE FROM memory_block_chunks
            WHERE block_id IN (SELECT mem_id FROM stale_null_embed)
               OR (chunk_idx > 0 AND block_id IN (SELECT mem_id FROM inline_embed_rows))
        ),
        upserted AS (
            INSERT INTO memory_blocks
                (mem_id, project, source_kind, path, symbol, line_start, line_end,
                 raw_content, folded_summary, content_sha256, embedding, embedding_dim,
                 priority, session_id)
            SELECT mem_id, project, source_kind, path, symbol, line_start, line_end,
                   raw_content, folded_summary, content_sha256, embedding,
                   CASE WHEN embedding IS NOT NULL THEN 1024::smallint ELSE NULL END,
                   priority, session_id
            FROM input_rows
            ON CONFLICT (mem_id) DO UPDATE SET
                raw_content    = EXCLUDED.raw_content,
                folded_summary = EXCLUDED.folded_summary,
                content_sha256 = EXCLUDED.content_sha256,
                line_start     = EXCLUDED.line_start,
                line_end       = EXCLUDED.line_end,
                embedding      = CASE
                    WHEN EXCLUDED.embedding IS NOT NULL THEN EXCLUDED.embedding
                    WHEN memory_blocks.content_sha256 IS DISTINCT FROM EXCLUDED.content_sha256 THEN NULL
                    ELSE memory_blocks.embedding
                END,
                embedding_dim  = CASE
                    WHEN EXCLUDED.embedding IS NOT NULL THEN 1024::smallint
                    WHEN memory_blocks.content_sha256 IS DISTINCT FROM EXCLUDED.content_sha256 THEN NULL
                    ELSE memory_blocks.embedding_dim
                END,
                priority       = GREATEST(memory_blocks.priority, EXCLUDED.priority),
                session_id     = CASE
                    WHEN EXCLUDED.session_id IS NULL THEN NULL
                    ELSE COALESCE(memory_blocks.session_id, EXCLUDED.session_id)
                END
            WHERE memory_blocks.project = EXCLUDED.project
            RETURNING mem_id, project, line_start, line_end, raw_content, embedding, embedding_dim
        ),
        mirrored_inline_chunks AS (
            INSERT INTO memory_block_chunks
                (block_id, project, chunk_idx, line_start, line_end, chunk_chars,
                 is_legacy_single, embedding, embedding_dim)
            SELECT u.mem_id,
                   u.project,
                   0::smallint,
                   GREATEST(u.line_start, 1),
                   GREATEST(u.line_end, u.line_start, 1),
                   char_length(u.raw_content),
                   FALSE,
                   u.embedding,
                   COALESCE(u.embedding_dim, 1024::smallint)
            FROM upserted u
            WHERE u.embedding IS NOT NULL
            ON CONFLICT (block_id, chunk_idx) DO UPDATE SET
                project          = EXCLUDED.project,
                line_start       = EXCLUDED.line_start,
                line_end         = EXCLUDED.line_end,
                chunk_chars      = EXCLUDED.chunk_chars,
                is_legacy_single = FALSE,
                embedding        = EXCLUDED.embedding,
                embedding_dim    = EXCLUDED.embedding_dim
        )
        SELECT COUNT(*)::bigint FROM upserted
        "#,
    )
    .bind(&mem_ids)
    .bind(&projects)
    .bind(&kinds)
    .bind(&paths)
    .bind(&symbols)
    .bind(&line_starts)
    .bind(&line_ends)
    .bind(&raw)
    .bind(&summaries)
    .bind(&hashes)
    .bind(&embeddings)
    .bind(&priorities)
    .bind(&session_ids)
    .fetch_one(executor)
    .await?;

    Ok(count.max(0) as u64)
}

pub async fn get_memory_block(
    pool: &PgPool,
    mem_id: &str,
) -> Result<Option<MemoryBlock>, GatewayError> {
    let sql = format!("SELECT {MEMORY_COLUMNS} FROM memory_blocks WHERE mem_id = $1");
    let block = sqlx::query_as::<_, MemoryBlock>(&sql)
        .bind(mem_id)
        .fetch_optional(pool)
        .await?;
    Ok(block)
}

pub async fn get_memory_blocks(
    pool: &PgPool,
    mem_ids: &[String],
) -> Result<Vec<MemoryBlock>, GatewayError> {
    let sql = format!("SELECT {MEMORY_COLUMNS} FROM memory_blocks WHERE mem_id = ANY($1)");
    let blocks = sqlx::query_as::<_, MemoryBlock>(&sql)
        .bind(mem_ids)
        .fetch_all(pool)
        .await?;
    Ok(blocks)
}

pub async fn set_embedding(
    pool: &PgPool,
    mem_id: &str,
    embedding: &HalfVector,
) -> Result<(), GatewayError> {
    let dim = embedding.as_slice().len().min(i16::MAX as usize) as i16;
    set_embedding_with_dim(pool, mem_id, embedding, dim).await
}

/// Write a single-vector embedding to `memory_blocks.embedding` (compatibility
/// shim) and mirror it as `chunk_idx = 0` in `memory_block_chunks`.
/// Multi-chunk pipelines use [`replace_block_chunks_and_centroids`] instead.
pub async fn set_embedding_with_dim(
    pool: &PgPool,
    mem_id: &str,
    embedding: &HalfVector,
    raw_dim: i16,
) -> Result<(), GatewayError> {
    let mut tx = pool.begin().await?;
    let meta = sqlx::query_as::<_, (String, i32, i32, i32)>(
        r#"
        UPDATE memory_blocks
        SET embedding = $2, embedding_dim = $3
        WHERE mem_id = $1
        RETURNING project, line_start, line_end, char_length(raw_content)
        "#,
    )
    .bind(mem_id)
    .bind(embedding)
    .bind(raw_dim)
    .fetch_optional(&mut *tx)
    .await?;

    if let Some((project, line_start, line_end, chunk_chars)) = meta {
        sqlx::query("DELETE FROM memory_block_chunks WHERE block_id = $1 AND chunk_idx > 0")
            .bind(mem_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            r#"
            INSERT INTO memory_block_chunks
                (block_id, project, chunk_idx, line_start, line_end, chunk_chars,
                 is_legacy_single, embedding, embedding_dim)
            VALUES ($1, $2, 0, GREATEST($3, 1), GREATEST($4, $3, 1), $5, FALSE, $6, $7)
            ON CONFLICT (block_id, chunk_idx) DO UPDATE SET
                project          = EXCLUDED.project,
                line_start       = EXCLUDED.line_start,
                line_end         = EXCLUDED.line_end,
                chunk_chars      = EXCLUDED.chunk_chars,
                is_legacy_single = FALSE,
                embedding        = EXCLUDED.embedding,
                embedding_dim    = EXCLUDED.embedding_dim
            "#,
        )
        .bind(mem_id)
        .bind(project)
        .bind(line_start)
        .bind(line_end)
        .bind(chunk_chars)
        .bind(embedding)
        .bind(raw_dim)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Filter `(mem_id, project)` pairs down to rows currently present in
/// `memory_blocks`, letting the async embed worker drop orphaned jobs after a
/// project delete or file prune before spending CPU/HTTP time encoding them.
pub async fn filter_existing_block_pairs(
    pool: &PgPool,
    pairs: &[(String, String)],
) -> Result<std::collections::HashSet<(String, String)>, GatewayError> {
    if pairs.is_empty() {
        return Ok(std::collections::HashSet::new());
    }
    let mut mem_ids = Vec::with_capacity(pairs.len());
    let mut projects = Vec::with_capacity(pairs.len());
    for (mem_id, project) in pairs {
        mem_ids.push(sfoltire_core::strip_nul(mem_id));
        projects.push(sfoltire_core::strip_nul(project));
    }
    let rows: Vec<(String, String)> = sqlx::query_as(
        r#"
        SELECT mb.mem_id, mb.project
        FROM memory_blocks mb
        INNER JOIN UNNEST($1::text[], $2::text[]) AS t(mem_id, project)
                ON mb.mem_id = t.mem_id AND mb.project = t.project
        "#,
    )
    .bind(&mem_ids)
    .bind(&projects)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().collect())
}

/// Atomically replace all `memory_block_chunks` for `batch` (leaving zero
/// orphaned tail chunks when a block shrinks) and write each block's
/// L2-normalized centroid compatibility shim into `memory_blocks.embedding`.
/// Blocks deleted or moved across projects while the embedder was in flight are
/// skipped cleanly via `INNER JOIN memory_blocks` instead of rolling back the
/// entire batch on a foreign-key violation.
pub async fn replace_block_chunks_and_centroids(
    pool: &PgPool,
    batch: &[EncodedBlockChunks],
) -> Result<usize, GatewayError> {
    if batch.is_empty() {
        return Ok(0);
    }

    let mut block_ids = Vec::with_capacity(batch.len());
    let mut block_projects = Vec::with_capacity(batch.len());
    let mut centroids = Vec::with_capacity(batch.len());
    let mut block_dims = Vec::with_capacity(batch.len());

    let total_chunks: usize = batch.iter().map(|b| b.chunks.len()).sum();
    let mut c_block_ids = Vec::with_capacity(total_chunks);
    let mut c_projects = Vec::with_capacity(total_chunks);
    let mut c_indices = Vec::with_capacity(total_chunks);
    let mut c_line_starts = Vec::with_capacity(total_chunks);
    let mut c_line_ends = Vec::with_capacity(total_chunks);
    let mut c_chars = Vec::with_capacity(total_chunks);
    let mut c_embeddings = Vec::with_capacity(total_chunks);
    let mut c_dims = Vec::with_capacity(total_chunks);
    let mut c_hub_baselines: Vec<Option<f32>> = Vec::with_capacity(total_chunks);

    for blk in batch {
        let clean_id = sfoltire_core::strip_nul(&blk.mem_id);
        let clean_proj = sfoltire_core::strip_nul(&blk.project);
        block_ids.push(clean_id.clone());
        block_projects.push(clean_proj.clone());
        centroids.push(blk.centroid.clone());
        block_dims.push(blk.raw_dim);
        for ch in &blk.chunks {
            c_block_ids.push(clean_id.clone());
            c_projects.push(clean_proj.clone());
            c_indices.push(ch.chunk_idx);
            c_line_starts.push(ch.line_start.max(1));
            c_line_ends.push(ch.line_end.max(ch.line_start).max(1));
            c_chars.push(ch.chunk_chars.max(0));
            c_embeddings.push(ch.embedding.clone());
            c_dims.push(blk.raw_dim);
            c_hub_baselines.push(ch.hub_baseline);
        }
    }

    let mut tx = pool.begin().await?;
    sqlx::query(
        r#"
        DELETE FROM memory_block_chunks mc
        USING UNNEST($1::text[], $2::text[]) AS d(block_id, project)
        WHERE mc.block_id = d.block_id AND mc.project = d.project
        "#,
    )
    .bind(&block_ids)
    .bind(&block_projects)
    .execute(&mut *tx)
    .await?;

    if !c_block_ids.is_empty() {
        sqlx::query(
            r#"
            INSERT INTO memory_block_chunks
                (block_id, project, chunk_idx, line_start, line_end, chunk_chars,
                 is_legacy_single, embedding, embedding_dim, hub_baseline)
            SELECT t.block_id, t.project, t.chunk_idx, t.line_start, t.line_end, t.chunk_chars,
                   FALSE, t.embedding, t.embedding_dim, t.hub_baseline
            FROM UNNEST(
                $1::text[], $2::text[], $3::smallint[], $4::int[],
                $5::int[], $6::int[], $7::halfvec[], $8::smallint[], $9::real[]
            ) AS t(
                block_id, project, chunk_idx, line_start,
                line_end, chunk_chars, embedding, embedding_dim, hub_baseline
            )
            INNER JOIN memory_blocks mb
                    ON mb.mem_id = t.block_id AND mb.project = t.project
            "#,
        )
        .bind(&c_block_ids)
        .bind(&c_projects)
        .bind(&c_indices)
        .bind(&c_line_starts)
        .bind(&c_line_ends)
        .bind(&c_chars)
        .bind(&c_embeddings)
        .bind(&c_dims)
        .bind(&c_hub_baselines)
        .execute(&mut *tx)
        .await?;
    }

    let updated = sqlx::query(
        r#"
        UPDATE memory_blocks AS mb
        SET embedding = u.centroid,
            embedding_dim = u.raw_dim
        FROM UNNEST($1::text[], $2::text[], $3::halfvec[], $4::smallint[])
             AS u(mem_id, project, centroid, raw_dim)
        WHERE mb.mem_id = u.mem_id AND mb.project = u.project
        "#,
    )
    .bind(&block_ids)
    .bind(&block_projects)
    .bind(&centroids)
    .bind(&block_dims)
    .execute(&mut *tx)
    .await?
    .rows_affected() as usize;

    tx.commit().await?;
    Ok(updated)
}

/// True when any persisted block lacks an embedding, lacks `memory_block_chunks`
/// rows, or still carries a pre-`003` `is_legacy_single = TRUE` seed row
/// (excluding bare `media/image/*` placeholder stubs intentionally skipped by
/// the embedder).
pub async fn has_blocks_needing_chunk_backfill(pool: &PgPool) -> Result<bool, GatewayError> {
    let needs = sqlx::query_scalar::<_, bool>(
        r#"
        SELECT EXISTS (
            SELECT 1
            FROM memory_blocks mb
            WHERE NOT (
                    lower(btrim(mb.path, E' \t\r\n')) LIKE 'media/image/%'
                AND (
                      btrim(mb.raw_content, E' \t\r\n') = ''
                   OR (
                        position(E'\n' IN btrim(mb.raw_content, E' \t\r\n')) = 0
                    AND char_length(btrim(mb.raw_content, E' \t\r\n')) <= 240
                    AND (
                          lower(btrim(mb.raw_content, E' \t\r\n')) LIKE 'media attachment image/%sha256=%'
                       OR lower(btrim(mb.raw_content, E' \t\r\n')) LIKE '[folded:image %]'
                    )
                   )
                )
            )
              AND (
                    mb.embedding IS NULL
                 OR NOT EXISTS (
                        SELECT 1 FROM memory_block_chunks c WHERE c.block_id = mb.mem_id
                    )
                 OR EXISTS (
                        SELECT 1 FROM memory_block_chunks c
                        WHERE c.block_id = mb.mem_id AND c.is_legacy_single
                    )
              )
        )
        "#,
    )
    .fetch_one(pool)
    .await?;
    Ok(needs)
}

// ── CSLS query bank & hub_baseline helpers ──────────────────────────────────

pub async fn load_embed_query_bank(
    pool: &PgPool,
    space_signature: &str,
) -> Result<Vec<HalfVector>, GatewayError> {
    let rows = sqlx::query_scalar::<_, HalfVector>(
        r#"
        SELECT embedding
        FROM embed_query_bank
        WHERE space_signature = $1
        ORDER BY query_idx ASC
        "#,
    )
    .bind(space_signature)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn save_embed_query_bank(
    pool: &PgPool,
    space_signature: &str,
    vectors: &[HalfVector],
) -> Result<(), GatewayError> {
    let indices: Vec<i16> = (0..vectors.len())
        .map(|i| i.min(i16::MAX as usize) as i16)
        .collect();
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM embed_query_bank WHERE space_signature = $1")
        .bind(space_signature)
        .execute(&mut *tx)
        .await?;
    if !vectors.is_empty() {
        sqlx::query(
            r#"
            INSERT INTO embed_query_bank (space_signature, query_idx, embedding)
            SELECT $1, t.query_idx, t.embedding
            FROM UNNEST($2::smallint[], $3::halfvec[]) AS t(query_idx, embedding)
            ON CONFLICT (space_signature, query_idx) DO UPDATE SET
                embedding = EXCLUDED.embedding
            "#,
        )
        .bind(space_signature)
        .bind(&indices)
        .bind(vectors)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

pub async fn has_chunks_needing_hub_baseline(pool: &PgPool) -> Result<bool, GatewayError> {
    let needs = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM memory_block_chunks WHERE hub_baseline IS NULL)",
    )
    .fetch_one(pool)
    .await?;
    Ok(needs)
}

pub async fn fetch_chunks_missing_hub_baseline(
    pool: &PgPool,
    limit: i64,
) -> Result<Vec<(String, i16, HalfVector)>, GatewayError> {
    let rows = sqlx::query_as::<_, (String, i16, HalfVector)>(
        r#"
        SELECT block_id, chunk_idx, embedding
        FROM memory_block_chunks
        WHERE hub_baseline IS NULL
        ORDER BY block_id ASC, chunk_idx ASC
        LIMIT $1
        "#,
    )
    .bind(limit.max(1))
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn update_chunk_hub_baselines(
    pool: &PgPool,
    updates: &[(String, i16, f32)],
) -> Result<u64, GatewayError> {
    if updates.is_empty() {
        return Ok(0);
    }
    let mut block_ids = Vec::with_capacity(updates.len());
    let mut chunk_idxs = Vec::with_capacity(updates.len());
    let mut hubs = Vec::with_capacity(updates.len());
    for (bid, cidx, hub) in updates {
        block_ids.push(bid.as_str());
        chunk_idxs.push(*cidx);
        hubs.push(*hub);
    }
    let res = sqlx::query(
        r#"
        UPDATE memory_block_chunks AS c
        SET hub_baseline = u.hub
        FROM UNNEST($1::text[], $2::smallint[], $3::real[])
             AS u(block_id, chunk_idx, hub)
        WHERE c.block_id = u.block_id
          AND c.chunk_idx = u.chunk_idx
        "#,
    )
    .bind(&block_ids)
    .bind(&chunk_idxs)
    .bind(&hubs)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

pub async fn delete_memory_block(pool: &PgPool, mem_id: &str) -> Result<bool, GatewayError> {
    let result = sqlx::query("DELETE FROM memory_blocks WHERE mem_id = $1")
        .bind(mem_id)
        .execute(pool)
        .await?;
    Ok(result.rows_affected() > 0)
}

pub async fn delete_truth_fact(pool: &PgPool, id: i64) -> Result<bool, GatewayError> {
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE truth_facts SET supersedes_id = NULL WHERE supersedes_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let result = sqlx::query("DELETE FROM truth_facts WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(result.rows_affected() > 0)
}

pub async fn count_memory_blocks(pool: &PgPool, project: &str) -> Result<i64, GatewayError> {
    let count =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_blocks WHERE project = $1")
            .bind(project)
            .fetch_one(pool)
            .await?;
    Ok(count)
}

pub async fn count_embeddings(pool: &PgPool, project: &str) -> Result<i64, GatewayError> {
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM memory_blocks WHERE project = $1 AND embedding IS NOT NULL",
    )
    .bind(project)
    .fetch_one(pool)
    .await?;
    Ok(count)
}

// ── incremental index state ────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedFile {
    pub path: String,
    pub content_sha256: Vec<u8>,
    pub mtime_ns: i64,
    pub size_bytes: i64,
    pub line_count: i32,
    pub syntax_errors: serde_json::Value,
}

pub async fn indexed_files(pool: &PgPool, project: &str) -> Result<Vec<IndexedFile>, GatewayError> {
    let rows = sqlx::query_as::<_, (String, Vec<u8>, i64, i64, i32, serde_json::Value)>(
        "SELECT path, content_sha256, mtime_ns, size_bytes, line_count, syntax_errors \
         FROM indexed_files WHERE project = $1",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(path, content_sha256, mtime_ns, size_bytes, line_count, syntax_errors)| IndexedFile {
                path,
                content_sha256,
                mtime_ns,
                size_bytes,
                line_count,
                syntax_errors,
            },
        )
        .collect())
}

pub async fn upsert_indexed_file<'e, E>(
    executor: E,
    project: &str,
    file: &IndexedFile,
) -> Result<(), GatewayError>
where
    E: Executor<'e, Database = Postgres>,
{
    sqlx::query(
        r#"
        INSERT INTO indexed_files
            (project, path, content_sha256, mtime_ns, size_bytes, line_count, syntax_errors, indexed_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, now())
        ON CONFLICT (project, path) DO UPDATE SET
            content_sha256 = EXCLUDED.content_sha256,
            mtime_ns       = EXCLUDED.mtime_ns,
            size_bytes     = EXCLUDED.size_bytes,
            line_count     = EXCLUDED.line_count,
            syntax_errors  = EXCLUDED.syntax_errors,
            indexed_at     = now()
        "#,
    )
    .bind(project)
    .bind(&file.path)
    .bind(&file.content_sha256)
    .bind(file.mtime_ns)
    .bind(file.size_bytes)
    .bind(file.line_count)
    .bind(&file.syntax_errors)
    .execute(executor)
    .await?;
    Ok(())
}

/// Recent files in `project` that have non-empty passive `tree-sitter` syntax errors.
pub async fn project_syntax_alerts(
    pool: &PgPool,
    project: &str,
    limit: i64,
) -> Result<Vec<(String, serde_json::Value)>, GatewayError> {
    let rows = sqlx::query_as::<_, (String, serde_json::Value)>(
        r#"
        SELECT path, syntax_errors
        FROM indexed_files
        WHERE project = $1
          AND jsonb_array_length(syntax_errors) > 0
        ORDER BY indexed_at DESC, path ASC
        LIMIT $2
        "#,
    )
    .bind(project)
    .bind(limit.clamp(1, 20))
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn delete_indexed_file<'e, E>(
    executor: E,
    project: &str,
    path: &str,
) -> Result<(), GatewayError>
where
    E: Executor<'e, Database = Postgres>,
{
    sqlx::query("DELETE FROM indexed_files WHERE project = $1 AND path = $2")
        .bind(project)
        .bind(path)
        .execute(executor)
        .await?;
    Ok(())
}

/// Ids of every block (file + symbol + chunk) belonging to one source path.
pub async fn file_block_ids(
    pool: &PgPool,
    project: &str,
    path: &str,
) -> Result<Vec<String>, GatewayError> {
    let ids = sqlx::query_scalar::<_, String>(
        "SELECT mem_id FROM memory_blocks WHERE project = $1 AND path = $2",
    )
    .bind(project)
    .bind(path)
    .fetch_all(pool)
    .await?;
    Ok(ids)
}

/// Remove blocks of a file that no longer exist, chunked to keep the array bind
/// small. Incoming edges to removed symbols cascade; edges to surviving symbols
/// are left alone because ids are stable across edits.
pub async fn delete_blocks_except<'e, E>(
    executor: E,
    project: &str,
    path: &str,
    keep: &[String],
) -> Result<u64, GatewayError>
where
    E: Executor<'e, Database = Postgres>,
{
    let result = sqlx::query(
        "DELETE FROM memory_blocks \
         WHERE project = $1 AND path = $2 AND NOT (mem_id = ANY($3))",
    )
    .bind(project)
    .bind(path)
    .bind(keep)
    .execute(executor)
    .await?;
    Ok(result.rows_affected())
}

/// Drop edges *leaving* this file before re-extracting them: a removed call must
/// not survive the edit. Incoming edges are preserved unless their target block
/// was deleted.
pub async fn delete_outgoing_edges<'e, E>(
    executor: E,
    project: &str,
    path: &str,
) -> Result<u64, GatewayError>
where
    E: Executor<'e, Database = Postgres>,
{
    let result = sqlx::query(
        "DELETE FROM code_edges WHERE project = $1 AND src_mem_id IN \
         (SELECT mem_id FROM memory_blocks WHERE project = $1 AND path = $2)",
    )
    .bind(project)
    .bind(path)
    .execute(executor)
    .await?;
    Ok(result.rows_affected())
}

/// Remove every trace of a deleted file: blocks (edges cascade) and index state.
pub async fn delete_file(pool: &PgPool, project: &str, path: &str) -> Result<u64, GatewayError> {
    let mut tx = pool.begin().await?;
    let result = sqlx::query("DELETE FROM memory_blocks WHERE project = $1 AND path = $2")
        .bind(project)
        .bind(path)
        .execute(&mut *tx)
        .await?;
    delete_indexed_file(&mut *tx, project, path).await?;
    tx.commit().await?;
    Ok(result.rows_affected())
}

/// Symbol rows used to resolve calls in incrementally changed files without
/// re-reading unchanged files. Chunk rows are marked with `#` in `symbol`.
pub async fn symbol_rows(
    pool: &PgPool,
    project: &str,
) -> Result<Vec<(String, String, String, i32, i32)>, GatewayError> {
    let rows = sqlx::query_as::<_, (String, String, String, i32, i32)>(
        "SELECT path, symbol, mem_id, line_start, line_end FROM memory_blocks \
         WHERE project = $1 AND path <> '' AND symbol <> '' AND symbol NOT LIKE '%#%' \
           AND source_kind = 'read'",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn project_paths(pool: &PgPool, project: &str) -> Result<Vec<String>, GatewayError> {
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT path FROM indexed_files WHERE project = $1 ORDER BY path",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn clear_project(pool: &PgPool, project: &str) -> Result<(), GatewayError> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM truth_adjudications WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM truth_witnesses WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM truth_edges WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM truth_topic_clusters WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM session_events WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM memory_block_chunks WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    // code_edges cascade from memory_blocks.
    sqlx::query("DELETE FROM memory_blocks WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM indexed_files WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

// ── multi-KB projects + full reset ──────────────────────────────────────────

pub async fn upsert_project(
    pool: &PgPool,
    project: &str,
    title: &str,
    description: &str,
    source_kind: &str,
    root_path: &str,
) -> Result<ProjectRecord, GatewayError> {
    let record = sqlx::query_as::<_, ProjectRecord>(
        r#"
        INSERT INTO projects (project, title, description, source_kind, root_path)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (project) DO UPDATE SET
            title       = EXCLUDED.title,
            description = EXCLUDED.description,
            source_kind = EXCLUDED.source_kind,
            root_path   = EXCLUDED.root_path,
            updated_at  = now()
        RETURNING project, title, description, source_kind, root_path, created_at, updated_at
        "#,
    )
    .bind(project)
    .bind(title)
    .bind(description)
    .bind(source_kind)
    .bind(root_path)
    .fetch_one(pool)
    .await?;
    Ok(record)
}

pub async fn delete_project_cascade(pool: &PgPool, project: &str) -> Result<bool, GatewayError> {
    let mut tx = pool.begin().await?;
    let mut affected = 0u64;
    affected += sqlx::query("DELETE FROM truth_adjudications WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    affected += sqlx::query("DELETE FROM truth_witnesses WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    affected += sqlx::query("DELETE FROM truth_edges WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    sqlx::query("UPDATE truth_facts SET supersedes_id = NULL WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    affected += sqlx::query("DELETE FROM truth_facts WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    affected += sqlx::query("DELETE FROM truth_topic_clusters WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    affected += sqlx::query("DELETE FROM failed_attempts WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    affected += sqlx::query("DELETE FROM session_events WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    affected += sqlx::query("DELETE FROM code_edges WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    affected += sqlx::query("DELETE FROM indexed_files WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    affected += sqlx::query("DELETE FROM memory_block_chunks WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    affected += sqlx::query("DELETE FROM memory_blocks WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    affected += sqlx::query("DELETE FROM sessions WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    affected += sqlx::query("DELETE FROM projects WHERE project = $1")
        .bind(project)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    tx.commit().await?;
    Ok(affected > 0)
}

pub async fn reset_all_tables(pool: &PgPool) -> Result<(), GatewayError> {
    sqlx::query(
        "TRUNCATE TABLE semantic_map_cache, truth_adjudications, truth_witnesses, truth_edges, truth_facts, truth_topic_clusters, session_events, failed_attempts, code_edges, indexed_files, memory_block_chunks, embed_query_bank, memory_blocks, messages, sessions, projects CASCADE",
    )
    .execute(pool)
    .await?;
    Ok(())
}

// ── code edges ──────────────────────────────────────────────────────────────

pub async fn insert_edges<'e, E>(executor: E, edges: &[NewCodeEdge]) -> Result<u64, GatewayError>
where
    E: Executor<'e, Database = Postgres>,
{
    if edges.is_empty() {
        return Ok(0);
    }
    let projects: Vec<String> = edges.iter().map(|e| e.project.clone()).collect();
    let srcs: Vec<String> = edges.iter().map(|e| e.src_mem_id.clone()).collect();
    let dsts: Vec<String> = edges.iter().map(|e| e.dst_mem_id.clone()).collect();
    let kinds: Vec<String> = edges.iter().map(|e| e.edge_kind.clone()).collect();
    let weights: Vec<f32> = edges.iter().map(|e| e.weight).collect();

    // Collapse duplicates inside the batch. `ON CONFLICT DO UPDATE` cannot
    // touch the same row twice in one statement, so an array that repeats a
    // `(project, src, dst, kind)` tuple would abort the whole insert.
    let result = sqlx::query(
        r#"
        INSERT INTO code_edges (project, src_mem_id, dst_mem_id, edge_kind, weight)
        SELECT DISTINCT ON (project, src_mem_id, dst_mem_id, edge_kind)
               project, src_mem_id, dst_mem_id, edge_kind, weight
        FROM UNNEST($1::text[], $2::text[], $3::text[], $4::text[], $5::real[])
             AS e(project, src_mem_id, dst_mem_id, edge_kind, weight)
        ORDER BY project, src_mem_id, dst_mem_id, edge_kind, weight DESC
        ON CONFLICT (project, src_mem_id, dst_mem_id, edge_kind)
        DO UPDATE SET weight = GREATEST(code_edges.weight, EXCLUDED.weight)
        "#,
    )
    .bind(&projects)
    .bind(&srcs)
    .bind(&dsts)
    .bind(&kinds)
    .bind(&weights)
    .execute(executor)
    .await?;
    Ok(result.rows_affected())
}

pub async fn edges_for_project(
    pool: &PgPool,
    project: &str,
) -> Result<Vec<CodeEdge>, GatewayError> {
    let edges = sqlx::query_as::<_, CodeEdge>(
        "SELECT src_mem_id, dst_mem_id, edge_kind, weight \
         FROM code_edges WHERE project = $1",
    )
    .bind(project)
    .fetch_all(pool)
    .await?;
    Ok(edges)
}

pub async fn count_edges(pool: &PgPool, project: &str) -> Result<i64, GatewayError> {
    let count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM code_edges WHERE project = $1")
        .bind(project)
        .fetch_one(pool)
        .await?;
    Ok(count)
}

// ── gateway_settings ────────────────────────────────────────────────────────

/// Compare `signature` against the stored `embed_space_signature` setting.
/// If a different embedding model vector space was previously indexed, invalidate
/// incompatible stored vectors (`DELETE FROM memory_block_chunks` and
/// `SET embedding = NULL, embedding_dim = NULL` in one transaction) so background
/// backfill re-embeds cleanly in the new vector space.
pub async fn sync_embed_space_signature(
    pool: &PgPool,
    signature: &str,
) -> Result<u64, GatewayError> {
    let sig = signature.trim();
    if sig.is_empty() || sig.eq_ignore_ascii_case("auto") {
        return Ok(0);
    }
    let mut tx = pool.begin().await?;
    let prev: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT value_json FROM gateway_settings WHERE key = 'embed_space_signature'",
    )
    .fetch_optional(&mut *tx)
    .await?;

    let mut invalidated = 0u64;
    if let Some(prev_val) = prev {
        if let Some(prev_str) = prev_val.as_str() {
            if !prev_str.trim().is_empty()
                && !prev_str.eq_ignore_ascii_case("auto")
                && prev_str != sig
            {
                let chunks_res = sqlx::query("DELETE FROM memory_block_chunks")
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM embed_query_bank WHERE space_signature <> $1")
                    .bind(sig)
                    .execute(&mut *tx)
                    .await?;
                let clusters_res = sqlx::query(
                    "UPDATE truth_topic_clusters SET centroid = NULL, csls_rk = 0.0 WHERE centroid IS NOT NULL",
                )
                .execute(&mut *tx)
                .await?;
                let facts_res = sqlx::query(
                    "UPDATE truth_facts SET embedding = NULL, negation_embedding = NULL, csls_rk = 0.0 WHERE embedding IS NOT NULL OR negation_embedding IS NOT NULL",
                )
                .execute(&mut *tx)
                .await?;
                let res = sqlx::query(
                    "UPDATE memory_blocks SET embedding = NULL, embedding_dim = NULL WHERE embedding IS NOT NULL",
                )
                .execute(&mut *tx)
                .await?;
                invalidated = res
                    .rows_affected()
                    .max(chunks_res.rows_affected())
                    .max(facts_res.rows_affected())
                    .max(clusters_res.rows_affected());
                tracing::warn!(
                    previous = %prev_str,
                    current = %sig,
                    invalidated,
                    "embedding vector space changed; invalidated prior embeddings and sub-chunks for re-indexing"
                );
            }
        }
    }
    sqlx::query(
        r#"
        INSERT INTO gateway_settings (key, value_json, updated_at)
        VALUES ('embed_space_signature', $1, now())
        ON CONFLICT (key) DO UPDATE SET
            value_json = EXCLUDED.value_json,
            updated_at = now()
        "#,
    )
    .bind(serde_json::Value::String(sig.to_string()))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(invalidated)
}

pub async fn load_gateway_settings(
    pool: &PgPool,
) -> Result<std::collections::HashMap<String, serde_json::Value>, GatewayError> {
    let rows = sqlx::query_as::<_, (String, serde_json::Value)>(
        "SELECT key, value_json FROM gateway_settings",
    )
    .fetch_all(pool)
    .await;
    match rows {
        Ok(list) => Ok(list.into_iter().collect()),
        // Tolerate un-migrated DB during bootstrap before `migrate` runs.
        Err(_) => Ok(std::collections::HashMap::new()),
    }
}

pub async fn save_gateway_setting(
    pool: &PgPool,
    key: &str,
    value: &serde_json::Value,
) -> Result<(), GatewayError> {
    sqlx::query(
        r#"
        INSERT INTO gateway_settings (key, value_json, updated_at)
        VALUES ($1, $2, now())
        ON CONFLICT (key) DO UPDATE SET
            value_json = EXCLUDED.value_json,
            updated_at = now()
        "#,
    )
    .bind(key)
    .bind(value)
    .execute(pool)
    .await?;
    Ok(())
}

/// Registered KB `(project, root_path)` pairs ordered by longest `root_path`
/// first so workspace sub-projects (e.g. `.../sfoltire/assets/demo1`) win over
/// an enclosing parent root (`.../sfoltire`).
pub async fn project_roots(pool: &PgPool) -> Result<Vec<(String, String)>, GatewayError> {
    let rows = sqlx::query_as::<_, (String, String)>(
        r#"
        SELECT project, root_path
        FROM projects
        WHERE btrim(root_path) <> ''
        ORDER BY char_length(root_path) DESC, project ASC
        "#,
    )
    .fetch_all(pool)
    .await;
    Ok(rows.unwrap_or_default())
}

/// Fetch `raw_content` for a bounded slice of `mem_id`s (used by the
/// deterministic identifier-drift guard on recently folded session blocks).
/// Fetch `raw_content` for a bounded slice of `mem_id`s (used by the
/// deterministic identifier-drift guard on recently folded session blocks).
/// Fetch recent `file`/`read` block payloads in a project so schema/field-drift
/// guards stay armed even before a new session crosses the ReFold watermark.
pub async fn recent_project_schema_refs(
    pool: &PgPool,
    project: &str,
    limit: i64,
) -> Result<Vec<String>, GatewayError> {
    if limit <= 0 {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_scalar::<_, String>(
        r#"
        SELECT raw_content
        FROM memory_blocks
        WHERE project = $1 AND source_kind IN ('file', 'read')
        ORDER BY created_at DESC
        LIMIT $2
        "#,
    )
    .bind(project)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn raw_contents_for_mem_ids(
    pool: &PgPool,
    mem_ids: &[String],
    limit: i64,
) -> Result<Vec<String>, GatewayError> {
    if mem_ids.is_empty() || limit <= 0 {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_scalar::<_, String>(
        r#"
        SELECT raw_content
        FROM memory_blocks
        WHERE mem_id = ANY($1)
        ORDER BY created_at DESC
        LIMIT $2
        "#,
    )
    .bind(mem_ids)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

/// Winning sub-chunk match for one distinct folded session block in Rama B.
#[derive(Debug, Clone, FromRow)]
pub struct SessionSemanticMatch {
    pub mem_id: String,
    pub path: String,
    pub sim: f64,
    pub chunk_line_start: i32,
    pub chunk_line_end: i32,
}

/// Cross-lingual / paraphrased semantic lookup restricted strictly to a
/// session's already-folded `mem_id`s over `memory_block_chunks`.
///
/// Collapses `max-chunk` per distinct `block_id` FIRST (`DISTINCT ON`) and
/// returns all distinct embedded session blocks sorted by `sim DESC` so the
/// caller computes `n` and `median` over distinct blocks (never skewed by a
/// single 32-chunk log).
pub async fn semantic_match_session_blocks(
    pool: &PgPool,
    mem_ids: &[String],
    query_vec: &HalfVector,
) -> Result<Vec<SessionSemanticMatch>, GatewayError> {
    if mem_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query_as::<_, SessionSemanticMatch>(
        r#"
        WITH per_block AS (
            SELECT DISTINCT ON (c.block_id)
                   c.block_id AS mem_id,
                   mb.path,
                   (1.0 - (c.embedding <=> $2::halfvec))::float8 AS sim,
                   c.line_start AS chunk_line_start,
                   c.line_end AS chunk_line_end
            FROM memory_block_chunks c
            JOIN memory_blocks mb ON mb.mem_id = c.block_id
            WHERE c.block_id = ANY($1)
            ORDER BY c.block_id, (c.embedding <=> $2::halfvec) ASC, c.chunk_idx ASC
        )
        SELECT mem_id, path, sim, chunk_line_start, chunk_line_end
        FROM per_block
        ORDER BY sim DESC, mem_id ASC
        "#,
    )
    .bind(mem_ids)
    .bind(query_vec)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connect_help_mentions_options_and_masks_password() {
        let err = database_connect_help(
            "postgres://sfoltire:hunter2@127.0.0.1:59999/sfoltire",
            "connection refused",
        );
        let msg = err.to_string();
        assert!(msg.contains("cannot reach PostgreSQL"));
        assert!(msg.contains("127.0.0.1:59999"));
        assert!(!msg.contains("hunter2"), "password must be masked: {msg}");
        assert!(msg.contains("LAN-IP"));
        assert!(msg.contains("docker compose"));
    }

    #[tokio::test]
    async fn probe_rejects_invalid_url() {
        let err = probe_database_host("this-is-not-a-url").await.unwrap_err();
        assert!(err.contains("not a valid URL"), "{err}");
    }

    #[test]
    fn probe_target_strips_ipv6_brackets() {
        let (host, port) = probe_target("postgres://u:p@[::1]:59999/sfoltire")
            .unwrap()
            .unwrap();
        assert_eq!(host, "::1", "IPv6 host must be bracket-free for TcpStream");
        assert_eq!(port, 59999);
    }

    #[tokio::test]
    async fn probe_skips_socket_only_urls() {
        assert!(
            probe_database_host("postgres:///sfoltire?host=/var/run/postgresql")
                .await
                .is_ok()
        );
    }
}
