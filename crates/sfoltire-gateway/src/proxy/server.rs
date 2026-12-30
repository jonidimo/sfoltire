//! axum HTTP surface.
//!
//! Two kinds of endpoints:
//!
//! * **proxy** — `/v1/chat/completions`, `/v1/models`: OpenAI-compatible
//!   pass-through with ReFold pruning on the way in and SSE telemetry on the way
//!   out. Everything else in the JSON body (temperature, tools, stream_options…)
//!   is forwarded untouched; only `messages` is rewritten.
//! * **memory** — `/v1/search`, `/v1/memory/{id}`, `/v1/truth`, `/v1/index`,
//!   `/v1/sessions`…: the same operations the MCP tools expose, over HTTP so the
//!   system can be exercised and benchmarked without an MCP client.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State};
use axum::http::uri::PathAndQuery;
use axum::http::{header, HeaderMap, Method, StatusCode, Uri};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Extension, Json, Router};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;
use tower_layer::Layer;
use uuid::Uuid;

use sfoltire_core::{strip_hanzi, LexicalLoop, SemanticLoop};

use sha2::{Digest, Sha256};

use crate::config::{validate_upstream_alias, Config, ResolvedUpstream, ThinkingToggleMode};
use crate::db::introspect;
use crate::db::models::{NewFact, TruthAnswer};
use crate::error::GatewayError;
use crate::proxy::loop_break::{distill, ReasoningTracker};
use crate::proxy::rescue::rescue_blank_length_for_upstream;
use crate::proxy::sse::SseTelemetry;
use crate::service::{SearchRequest, UsageReport};
use crate::web;
use crate::Gateway;

#[derive(Debug, Clone)]
pub struct ScopedProject(pub String);

#[derive(Debug, Clone)]
pub struct ScopedUpstream(pub String);

/// Validate a project slug carried in `/p/<slug>/v1/...` or `X-Sfoltire-Project`.
/// Operates on raw bytes before percent-decoding so `%2e%2e`, `%2f`, `*`, etc.
/// are rejected outright.
pub fn validate_project_slug(slug: &str) -> Result<&str, &'static str> {
    if slug.is_empty() || slug.len() > 128 {
        return Err("project slug must be between 1 and 128 ASCII characters");
    }
    if slug == "." || slug == ".." || slug.contains("..") {
        return Err("project slug must not be '.' or contain '..'");
    }
    if !slug
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err("project slug may only contain [A-Za-z0-9._-]");
    }
    Ok(slug)
}

fn bad_project_route_response(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "error": {
                "type": "sfoltire_gateway_error",
                "message": message,
            }
        })),
    )
        .into_response()
}

/// Pre-routing middleware that parses composable `/p/<slug>` and `/u/<alias>`
/// prefixes in any order before `/v1...` (without duplicating segments),
/// rewrites the internal URI to `/v1...` preserving the query string, and
/// stores `ScopedProject` / `ScopedUpstream` in request extensions.
///
/// Wrapped *outside* the inner `Router` via `tower_layer::Layer::layer` because
/// `Router::layer` runs after route matching in Axum 0.8.
async fn rewrite_project_prefix(mut request: Request, next: Next) -> Response {
    let raw_path = request.uri().path();
    let starts_scoped = raw_path == "/p"
        || raw_path.starts_with("/p/")
        || raw_path == "/u"
        || raw_path.starts_with("/u/");
    if !starts_scoped {
        return next.run(request).await;
    }

    let mut remaining = raw_path;
    let mut scoped_project: Option<String> = None;
    let mut scoped_upstream: Option<String> = None;

    loop {
        if remaining == "/p" || remaining.starts_with("/p/") {
            if scoped_project.is_some() {
                return bad_project_route_response("duplicate /p/<project> prefix");
            }
            if remaining == "/p" {
                return bad_project_route_response("expected /p/<project>/v1/...");
            }
            let after_p = &remaining["/p/".len()..];
            let Some((raw_slug, tail)) = after_p.split_once('/') else {
                return bad_project_route_response("expected /p/<project>/v1/...");
            };
            if let Err(reason) = validate_project_slug(raw_slug) {
                return bad_project_route_response(reason);
            }
            scoped_project = Some(raw_slug.to_string());
            remaining = &remaining["/p/".len() + raw_slug.len()..];
            let _ = tail;
        } else if remaining == "/u" || remaining.starts_with("/u/") {
            if scoped_upstream.is_some() {
                return bad_project_route_response("duplicate /u/<alias> prefix");
            }
            if remaining == "/u" {
                return bad_project_route_response("expected /u/<alias>/v1/...");
            }
            let after_u = &remaining["/u/".len()..];
            let Some((raw_alias, tail)) = after_u.split_once('/') else {
                return bad_project_route_response("expected /u/<alias>/v1/...");
            };
            let normalized = match validate_upstream_alias(raw_alias) {
                Ok(a) => a,
                Err(reason) => return bad_project_route_response(reason),
            };
            scoped_upstream = Some(normalized);
            remaining = &remaining["/u/".len() + raw_alias.len()..];
            let _ = tail;
        } else {
            break;
        }
    }

    if remaining == "/mcp" {
        if scoped_upstream.is_some() {
            return bad_project_route_response(
                "/mcp only supports project scoping via /p/<project>/mcp (not /u/<alias>)",
            );
        }
    } else if remaining != "/v1" && !remaining.starts_with("/v1/") {
        return bad_project_route_response(
            "scoped routes must target /p/<project>/v1/..., /u/<alias>/v1/..., both, or /p/<project>/mcp",
        );
    }

    let new_path_and_query = match request.uri().query() {
        Some(q) => format!("{remaining}?{q}"),
        None => remaining.to_string(),
    };
    let Ok(paq) = PathAndQuery::from_maybe_shared(new_path_and_query) else {
        return bad_project_route_response("invalid rewritten request URI");
    };
    let mut parts = request.uri().clone().into_parts();
    parts.path_and_query = Some(paq);
    let Ok(new_uri) = Uri::from_parts(parts) else {
        return bad_project_route_response("invalid rewritten request URI");
    };
    *request.uri_mut() = new_uri;
    if let Some(slug) = scoped_project {
        request.extensions_mut().insert(ScopedProject(slug));
    }
    if let Some(alias) = scoped_upstream {
        request.extensions_mut().insert(ScopedUpstream(alias));
    }
    next.run(request).await
}

pub(crate) fn explicit_route_project(
    headers: &HeaderMap,
    scoped: Option<&Extension<ScopedProject>>,
) -> Result<Option<String>, GatewayError> {
    if let Some(h) = header(headers, "x-sfoltire-project") {
        validate_project_slug(&h).map_err(GatewayError::bad_request)?;
        return Ok(Some(h));
    }
    if let Some(Extension(ScopedProject(slug))) = scoped {
        return Ok(Some(slug.clone()));
    }
    Ok(None)
}

pub(crate) fn explicit_route_upstream(
    headers: &HeaderMap,
    scoped: Option<&Extension<ScopedUpstream>>,
) -> Result<Option<String>, GatewayError> {
    let from_path = scoped.map(|Extension(ScopedUpstream(a))| a.clone());
    let from_header = match header(headers, "x-sfoltire-upstream") {
        Some(h) => Some(validate_upstream_alias(&h).map_err(GatewayError::bad_request)?),
        None => None,
    };
    match (from_path, from_header) {
        (Some(p), Some(h)) if p != h => Err(GatewayError::bad_request(format!(
            "conflicting upstream alias between URL prefix /u/{p} and X-Sfoltire-Upstream: {h}"
        ))),
        (Some(p), _) => Ok(Some(p)),
        (None, Some(h)) => Ok(Some(h)),
        (None, None) => Ok(None),
    }
}

/// Resolve the target upstream for a request and compute its outbound
/// `Authorization` header strictly in memory (never persisted or logged).
///
/// Security invariant: `SFOLTIRE_API_TOKEN` is NEVER forwarded to any upstream.
pub(crate) fn resolve_upstream(
    cfg: &Config,
    requested_alias: Option<&str>,
    headers: &HeaderMap,
) -> Result<ResolvedUpstream, GatewayError> {
    let alias = requested_alias.unwrap_or("default");
    let (base_url, max_ctx, thinking_mode, reasoning_effort_map, default_model, profile_api_key) =
        if alias == "default" {
            let default_key = std::env::var("SFOLTIRE_UPSTREAM_DEFAULT_API_KEY")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            (
                cfg.upstream_url.clone(),
                cfg.upstream_max_ctx,
                cfg.thinking_mode(),
                cfg.reasoning_effort_map,
                None,
                default_key,
            )
        } else if let Some(profile) = cfg.upstreams.get(alias) {
            let mode = Config::thinking_mode_for_url(
                profile
                    .thinking_toggle_mode
                    .unwrap_or(ThinkingToggleMode::Auto),
                &profile.base_url,
            );
            (
                profile.base_url.clone(),
                profile.max_ctx,
                mode,
                profile
                    .reasoning_effort_map
                    .unwrap_or(cfg.reasoning_effort_map),
                profile.default_model.clone(),
                profile.resolve_api_key(),
            )
        } else {
            let mut available = vec!["default".to_string()];
            available.extend(cfg.upstreams.keys().cloned());
            return Err(GatewayError::NotFound(format!(
                "unknown upstream alias '{alias}' (available: {})",
                available.join(", ")
            )));
        };

    let auth_header = if let Some(key) = profile_api_key {
        Some(format!("Bearer {key}"))
    } else if let Some(upstream_auth) = header(headers, "x-upstream-authorization") {
        if upstream_auth.contains(' ') {
            Some(upstream_auth)
        } else {
            Some(format!("Bearer {upstream_auth}"))
        }
    } else if cfg.api_token.is_none() {
        header(headers, "authorization")
            .filter(|v| v.len() > 7 && v[..7].eq_ignore_ascii_case("bearer "))
            .or_else(|| {
                header(headers, "x-api-key")
                    .filter(|v| !v.is_empty())
                    .map(|k| format!("Bearer {k}"))
            })
    } else {
        // Gateway token (`Authorization` or `x-api-key`) protects sfoltire itself;
        // never forward it to any upstream.
        None
    };

    Ok(ResolvedUpstream {
        alias: alias.to_string(),
        base_url,
        max_ctx,
        thinking_mode,
        reasoning_effort_map,
        default_model,
        auth_header,
    })
}

/// Deterministically derive an isolated session UUID when a client reuses the
/// same `x-session-id` / `x-sfoltire-session` across a non-default upstream.
fn derive_upstream_session_id(client_id: Uuid, upstream_alias: &str) -> Uuid {
    if upstream_alias == "default" {
        return client_id;
    }
    let mut hasher = Sha256::new();
    hasher.update(b"sfoltire:upstream-session:");
    hasher.update(client_id.as_bytes());
    hasher.update(b":");
    hasher.update(upstream_alias.as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

fn qualify_session_model(upstream_alias: &str, model: &str) -> String {
    if upstream_alias == "default" {
        model.to_string()
    } else {
        format!("{upstream_alias}/{model}")
    }
}

pub fn router(gateway: Gateway) -> Router {
    let cfg = gateway.config();
    let token = cfg
        .api_token
        .clone()
        .filter(|token| !token.trim().is_empty());
    let max_body_bytes = cfg
        .max_body_mb
        .saturating_mul(1024 * 1024)
        .max(16 * 1024 * 1024);

    let inner = Router::new()
        .route("/", get(web::index))
        .route("/index.html", get(web::index))
        .route("/styles.css", get(web::styles))
        .route("/app.js", get(web::app_js))
        .route("/skills/sfoltire/SKILL.md", get(web::skill_md))
        .route("/favicon.ico", get(web::favicon))
        .route("/health", get(health))
        .route("/v1/models", get(list_models))
        .route("/v1/chat/completions", post(chat_completions))
        .route("/v1/messages", post(crate::proxy::anthropic::messages))
        .route(
            "/v1/messages/count_tokens",
            post(crate::proxy::anthropic::count_tokens),
        )
        .route("/v1/responses", post(crate::proxy::responses::responses))
        .route("/v1/projects", get(list_projects).post(upsert_project))
        .route("/v1/projects/{project}", delete(delete_project))
        .route("/v1/projects/{project}/reembed", post(reembed_project))
        .route(
            "/v1/projects/{project}/graph",
            get(project_graph_info).post(rebuild_project_graph),
        )
        .route("/v1/db/reset", post(reset_db))
        .route("/v1/activity", get(activity_get))
        .route("/v1/runtime", get(runtime_info))
        .route("/v1/local-services", get(local_services_get))
        .route(
            "/v1/settings",
            get(settings_get).post(settings_post).put(settings_post),
        )
        .route("/v1/settings/test", post(settings_test))
        .route("/v1/upstreams", get(upstreams_list).post(upstreams_upsert))
        .route("/v1/upstreams/{alias}", delete(upstreams_delete))
        .route("/v1/embedder/status", get(embedder_status))
        .route("/v1/embedder/install", post(embedder_install))
        .route("/v1/embedder/adopt", post(embedder_adopt))
        .route("/v1/embedder/cancel", post(embedder_cancel))
        .route("/v1/sessions", get(list_sessions).post(create_session))
        .route("/v1/sessions/clear", post(clear_sessions))
        .route("/v1/sessions/{id}", delete(delete_session))
        .route("/v1/sessions/{id}/messages", get(session_messages))
        .route("/v1/blocks", get(list_blocks))
        .route("/v1/blocks/{mem_id}", delete(delete_block))
        .route("/v1/diagnostics", get(diagnostics).post(diagnostics))
        .route("/v1/search", post(search))
        .route("/v1/count", post(count_exact))
        .route("/v1/count/semantic", post(count_semantic))
        .route("/v1/inspect", post(inspect_code))
        .route("/v1/memory/{mem_id}", get(recall))
        .route("/v1/truth", get(truth_get).post(truth_report))
        .route("/v1/truth/adjudicate", post(truth_adjudicate))
        .route("/v1/truth/{id}/detail", get(truth_detail_get))
        .route("/v1/truth/{id}", delete(truth_delete))
        .route("/v1/blackboard", get(blackboard_get))
        .route("/v1/index", post(index_project))
        .route(
            "/mcp",
            post(mcp_http_post)
                .get(mcp_http_get)
                .delete(mcp_http_delete),
        )
        .with_state(gateway);

    let rewrite_svc = middleware::from_fn(rewrite_project_prefix).layer(inner);
    let mut app = Router::new()
        .fallback_service(rewrite_svc)
        .layer(DefaultBodyLimit::max(max_body_bytes))
        .layer(TraceLayer::new_for_http())
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        );

    if let Some(token) = token {
        app = app.layer(middleware::from_fn_with_state(token, require_token));
    }

    app
}

/// Routes that stay reachable without the bearer token: liveness and the static
/// shell. The shell is public so the browser can load `app.js` and prompt.
fn public_path(path: &str) -> bool {
    matches!(
        path,
        "/" | "/index.html"
            | "/styles.css"
            | "/app.js"
            | "/skills/sfoltire/SKILL.md"
            | "/favicon.ico"
            | "/health"
    )
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub(crate) fn headers_match_token(headers: &HeaderMap, expected: &str) -> bool {
    let expected = expected.trim();
    if expected.is_empty() {
        return false;
    }
    let bearer_ok = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(|value| constant_time_eq(value.trim().as_bytes(), expected.as_bytes()))
        .unwrap_or(false);
    let api_key_ok = headers
        .get("x-api-key")
        .and_then(|value| value.to_str().ok())
        .map(|value| constant_time_eq(value.trim().as_bytes(), expected.as_bytes()))
        .unwrap_or(false);
    bearer_ok || api_key_ok
}

async fn require_token(State(token): State<String>, request: Request, next: Next) -> Response {
    if request.method() == Method::OPTIONS || public_path(request.uri().path()) {
        return next.run(request).await;
    }
    if headers_match_token(request.headers(), &token) {
        return next.run(request).await;
    }
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": {
                "type": "sfoltire_gateway_error",
                "message": "missing or invalid bearer token",
            }
        })),
    )
        .into_response()
}

// ── health / models ─────────────────────────────────────────────────────────

/// Hard budget for each network probe inside `/health`: a down or blackhole
/// embedder/upstream must never stall the whole response (the tray polls
/// this endpoint continuously with a short read timeout).
const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);

async fn health(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let cfg = gw.config();
    let project_override = header(&headers, "x-sfoltire-project")
        .or_else(|| {
            params
                .get("project")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .filter(|s| validate_project_slug(s).is_ok());
    // DB liveness + project counts run concurrently with the network probes
    // instead of serializing ahead of them.
    let db_head = async {
        let db_ok = sqlx::query_scalar::<_, i32>("SELECT 1")
            .fetch_one(&gw.pool)
            .await
            .is_ok();
        let project = match project_override {
            Some(p) => p,
            None => gw.active_default_project().await,
        };
        let blocks = crate::db::store::count_memory_blocks(&gw.pool, &project)
            .await
            .unwrap_or(-1);
        let embeddings = crate::db::store::count_embeddings(&gw.pool, &project)
            .await
            .unwrap_or(-1);
        let edges = crate::db::store::count_edges(&gw.pool, &project)
            .await
            .unwrap_or(-1);
        (db_ok, project, blocks, embeddings, edges)
    };
    let (db_head, upstream_model, upstream_max_ctx, embed_tel) = tokio::join!(
        db_head,
        tokio::time::timeout(HEALTH_PROBE_TIMEOUT, cached_upstream_model(&gw)),
        tokio::time::timeout(HEALTH_PROBE_TIMEOUT, gw.upstream_max_ctx()),
        tokio::time::timeout(HEALTH_PROBE_TIMEOUT, gw.embed_telemetry(false)),
    );
    let (db_ok, project, blocks, embeddings, edges) = db_head;
    let upstream_model = upstream_model.unwrap_or_default();
    let upstream_max_ctx = upstream_max_ctx.unwrap_or_default();
    let embed_tel = embed_tel.unwrap_or_else(|_| crate::embed::EmbedderTelemetry {
        ok: false,
        url: cfg.embed_url.clone(),
        requested_dim: cfg.embed_dim,
        storage_dim: crate::embed::PG_EMBED_DIM,
        ..Default::default()
    });

    let (pending_project, pending_global, embed_queues, db_live, db_size, syntax_counts) = tokio::join!(
        introspect::pending_embeddings(&gw.pool, &project),
        introspect::pending_embeddings_global(&gw.pool),
        introspect::embedding_queues_by_project(&gw.pool),
        introspect::cross_process_db_activity(&gw.pool),
        introspect::db_size_bytes(&gw.pool),
        introspect::syntax_error_counts(&gw.pool, Some(&project)),
    );
    let (syntax_error_files, syntax_errors) = syntax_counts.unwrap_or((0, 0));
    let pending_project = pending_project.unwrap_or(-1);
    let pending_global = pending_global.unwrap_or(pending_project);
    let embed_queues = embed_queues.unwrap_or_default();
    let db_live = db_live.unwrap_or_default();
    let db_size = db_size.unwrap_or(-1);
    let in_proc = gw.activity.snapshot();
    let db_writes_60s =
        db_live.messages_last_60s + db_live.blocks_last_60s + db_live.facts_last_60s;
    let busy = !in_proc.active_requests.is_empty()
        || !in_proc.active_jobs.is_empty()
        || embed_tel.gateway_inflight_batches > 0
        || pending_global > 0;

    let url_port = reqwest::Url::parse(&cfg.database_url)
        .ok()
        .and_then(|u| u.port())
        .unwrap_or(5433);

    let all_watch_roots = gw.watch_roots();
    let watch_roots_count = all_watch_roots.len();
    let watch_roots_visible = match cfg
        .api_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(expected) => headers_match_token(&headers, expected),
        None => true,
    };
    let mut active_flags = json!({
        "refold_stride": cfg.refold.stride,
        "pending_max_chars": cfg.refold.pending_max_chars,
        "refold_activate_pct": cfg.refold.activate_pct,
        "refold_low_pct": cfg.refold.target_low_pct,
        "admission_crush_chars": cfg.refold.admission_crush_chars,
        "tail_truth": cfg.tail_truth,
        "preserve_prefix_below_watermark": cfg.preserve_prefix_below_watermark,
        "tail_recall_chars": cfg.tail_recall_chars,
        "query_guard": cfg.refold.query_guard,
        "query_guard_graph": cfg.refold.query_guard_graph,
        "coordinated_epoch": cfg.refold.coordinated_epoch,
        "loop_break": cfg.loop_break,
        "length_rescue": cfg.length_rescue,
        "clean_alias": cfg.clean_alias,
        "contract_guard": cfg.contract_guard,
        "syntax_alerts": cfg.syntax_alerts,
        "max_body_mb": cfg.max_body_mb,
        "keep_recent_visuals": cfg.keep_recent_visuals,
        "max_video_tokens": cfg.max_video_tokens,
        "max_image_edge": cfg.max_image_edge,
        "retention_days": cfg.retention_days,
        "watch_roots_count": watch_roots_count,
    });
    if watch_roots_visible {
        if let Some(obj) = active_flags.as_object_mut() {
            obj.insert("watch_roots".to_string(), json!(all_watch_roots));
        }
    }

    let status = if db_ok {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(json!({
            "status": if db_ok { "ok" } else { "degraded" },
            "version": env!("CARGO_PKG_VERSION"),
            "ui_lang": cfg.ui_lang,
            "date_format": cfg.date_format,
            "db": {
                "ok": db_ok,
                "url_port": url_port,
                "url_masked": crate::settings::mask_database_url(&cfg.database_url),
                "size_bytes": db_size,
                "active_queries": db_live.active_pg_queries,
                "connections": db_live.total_pg_connections,
                "writes_60s": db_writes_60s,
            },
            "upstream": {
                "url": cfg.upstream_url,
                "proxied": true,
                "model": upstream_model,
                "max_ctx": upstream_max_ctx,
            },
            "upstream_model": upstream_model,
            "embedding": {
                "ok": embed_tel.ok,
                "enabled": gw.embed_client().is_some(),
                "url": cfg.embed_url,
                "dim": cfg.embed_dim,
                "storage_dim": crate::embed::PG_EMBED_DIM,
                "model": embed_tel.model,
                "configured_model": embed_tel.configured_model,
                "resolved_model": embed_tel.resolved_model,
                "model_family": embed_tel.model_family,
                "space_signature": embed_tel.space_signature,
                "last_error": embed_tel.last_error,
                "failed_batches": embed_tel.gateway_failed_batches,
                "device": embed_tel.device,
                "threads": embed_tel.threads,
                "rss_mb": embed_tel.rss_mb,
                "native_dim": embed_tel.native_dim,
                "max_tokens": embed_tel.max_tokens,
                "cache_entries": embed_tel.cache_entries,
                "cache_hits": embed_tel.cache_hits,
                "inflight_batches": embed_tel.gateway_inflight_batches,
            },
            "embedding_pending_blocks": pending_global,
            "embedding_pending_project_blocks": pending_project,
            "embedding_queues": embed_queues,
            "activity_summary": {
                "busy": busy,
                "active_requests": in_proc.active_requests.len(),
                "active_jobs": in_proc.active_jobs.len(),
                "inflight_embed_batches": embed_tel.gateway_inflight_batches,
                "db_writes_60s": db_writes_60s,
                "last_write_project": db_live.last_write_project,
                "last_write_agent": db_live.last_write_agent,
            },
            "db_size_bytes": db_size,
            "reasoning_adapter": gw.adapter.name(),
            "project": project,
            "memory": {
                "blocks": blocks,
                "embeddings": embeddings,
                "edges": edges,
                "syntax_error_files": syntax_error_files,
                "syntax_errors": syntax_errors,
            },
            "syntax_error_files": syntax_error_files,
            "syntax_errors": syntax_errors,
            "active_flags": active_flags,
        })),
    )
        .into_response()
}

/// Ask the upstream which model is loaded. TabbyAPI answers `/v1/model`;
/// `/v1/models` is the OpenAI-compatible fallback. A slow or missing upstream
/// must not delay health beyond ~1.5 s.
async fn fetch_upstream_model(gw: &Gateway) -> Option<String> {
    let timeout = Duration::from_millis(1500);
    if let Ok(response) = gw
        .http
        .get(format!("{}/model", gw.config().upstream_url))
        .timeout(timeout)
        .send()
        .await
    {
        if response.status().is_success() {
            if let Ok(value) = response.json::<Value>().await {
                if let Some(model) = model_from_value(&value) {
                    return Some(model);
                }
            }
        }
    }

    let response = gw
        .http
        .get(format!("{}/models", gw.config().upstream_url))
        .timeout(timeout)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let value: Value = response.json().await.ok()?;
    value
        .get("data")
        .and_then(|data| data.as_array())
        .and_then(|rows| rows.first())
        .and_then(model_from_value)
}

fn model_from_value(value: &Value) -> Option<String> {
    value
        .get("id")
        .and_then(|v| v.as_str())
        .or_else(|| value.get("model_name").and_then(|v| v.as_str()))
        .or_else(|| value.get("model").and_then(|v| v.as_str()))
        .map(str::to_string)
}

/// First positive runtime context window carried by a probe payload. Mirrors
/// the candidate order of `fetch_upstream_max_ctx` in `service.rs` so the
/// settings Test probe reports the same ceiling the health probe does.
fn ctx_from_probe_value(value: &Value) -> Option<usize> {
    for candidate in [
        value.pointer("/parameters/max_seq_len"),
        value.pointer("/default_generation_settings/n_ctx"),
        value.get("loaded_context_length"),
        value.get("max_seq_len"),
        value.get("n_ctx"),
        value.pointer("/meta/n_ctx"),
        value.get("max_model_len"),
        value.get("context_length"),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(n) = candidate.as_u64().filter(|n| *n > 0) {
            return Some(n as usize);
        }
    }
    None
}

/// Probe the runtime context window of a candidate upstream URL with the same
/// ladder as `fetch_upstream_max_ctx` (TabbyAPI `/v1/model`, llama.cpp
/// `/props`, LM Studio `/api/v0/models`, OpenAI-compatible `/v1/models`,
/// Ollama `/api/ps`). The settings Test button runs against a URL the user is
/// typing, so it must not consult the cached active-model name or the live
/// config; each step is bounded and failures simply fall through.
async fn probe_detected_max_ctx(http: &reqwest::Client, upstream_url: &str) -> Option<usize> {
    let timeout = Duration::from_millis(1500);
    let root = upstream_url
        .strip_suffix("/v1")
        .unwrap_or(upstream_url)
        .trim_end_matches('/')
        .to_string();
    async fn get_json(http: &reqwest::Client, url: &str, timeout: Duration) -> Option<Value> {
        let resp = http
            .get(url)
            .timeout(timeout)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?;
        resp.json::<Value>().await.ok()
    }

    // 1. TabbyAPI `/v1/model` -> `parameters.max_seq_len`
    if let Some(ctx) = get_json(http, &format!("{upstream_url}/model"), timeout)
        .await
        .and_then(|v| ctx_from_probe_value(&v))
    {
        return Some(ctx);
    }
    // 2. llama.cpp `/props` -> `default_generation_settings.n_ctx`
    if let Some(ctx) = get_json(http, &format!("{root}/props"), timeout)
        .await
        .and_then(|v| ctx_from_probe_value(&v))
    {
        return Some(ctx);
    }
    // 3. LM Studio `/api/v0/models` (`loaded_context_length`)
    if let Some(ctx) = get_json(http, &format!("{root}/api/v0/models"), timeout)
        .await
        .and_then(|v| {
            v.get("data")
                .or_else(|| v.get("models"))
                .and_then(Value::as_array)
                .and_then(|arr| arr.iter().find_map(ctx_from_probe_value))
        })
    {
        return Some(ctx);
    }
    // 4. OpenAI-compatible `/v1/models` — loaded runtime window on any entry.
    if let Some(ctx) = get_json(http, &format!("{upstream_url}/models"), timeout)
        .await
        .and_then(|v| {
            v.get("data")
                .and_then(Value::as_array)
                .and_then(|arr| arr.iter().find_map(ctx_from_probe_value))
        })
    {
        return Some(ctx);
    }
    // 5. Ollama `/api/ps` — loaded runtime window (`context_length`), the
    //    only source when the OpenAI facade reports nothing. Without an
    //    active-model name there is nothing to match against, so any
    //    non-embedding-looking entry may answer.
    if let Some(ctx) = get_json(http, &format!("{root}/api/ps"), timeout)
        .await
        .and_then(|v| {
            let models = v
                .get("models")
                .or_else(|| v.get("data"))
                .and_then(Value::as_array)?;
            models
                .iter()
                .filter(|entry| {
                    let name = entry
                        .get("name")
                        .or_else(|| entry.get("model"))
                        .or_else(|| entry.get("id"))
                        .and_then(Value::as_str);
                    name.is_none_or(|name| !crate::embed::looks_like_embedding_model(name))
                })
                .find_map(ctx_from_probe_value)
        })
    {
        return Some(ctx);
    }
    None
}

/// Health is polled continuously by the UI, so upstream metadata and embedder
/// reachability are cached. Diagnostics bypass these and always probe live.
const UPSTREAM_MODEL_TTL: Duration = Duration::from_secs(60);

async fn cached_upstream_model(gw: &Gateway) -> Option<String> {
    if let Ok(guard) = gw.upstream_model_cache.lock() {
        if let Some((at, value)) = guard.get("default") {
            if at.elapsed() < UPSTREAM_MODEL_TTL {
                return value.clone();
            }
        }
    }
    let value = fetch_upstream_model(gw).await;
    if let Ok(mut guard) = gw.upstream_model_cache.lock() {
        guard.insert("default".to_string(), (Instant::now(), value.clone()));
    }
    value
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn round4(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

/// Non-destructive four-subsystem check: read-only SQL + HNSW probe, one
/// embedding, one upstream metadata call, one hybrid search. Nothing is
/// written, so `truth_facts` and `memory_blocks` are untouched.
async fn diagnostics(State(gw): State<Gateway>) -> Response {
    let (postgres, harrier, tabby, search, privacy_audit) = tokio::join!(
        postgres_diagnostics(&gw),
        harrier_diagnostics(&gw),
        tabby_diagnostics(&gw),
        search_diagnostics(&gw),
        introspect::privacy_audit(&gw.pool),
    );
    let ok = postgres.0 && harrier.0 && tabby.0 && search.0;
    let status = if ok {
        "ok"
    } else if postgres.0 {
        "degraded"
    } else {
        "down"
    };
    let privacy_json = match privacy_audit {
        Ok(report) => serde_json::to_value(report).unwrap_or_else(|_| json!({ "ok": false })),
        Err(e) => json!({ "clean": false, "error": e.to_string() }),
    };
    Json(json!({
        "status": status,
        "ok": ok,
        "postgres": postgres.1,
        "harrier": harrier.1,
        "tabby": tabby.1,
        "search": search.1,
        "privacy_audit": privacy_json,
    }))
    .into_response()
}

async fn postgres_diagnostics(gw: &Gateway) -> (bool, Value) {
    let version = introspect::server_version(&gw.pool).await;
    let pgvector = introspect::pgvector_version(&gw.pool)
        .await
        .unwrap_or_default();

    let mut probe = vec![0f32; crate::embed::PG_EMBED_DIM];
    if let Some(first) = probe.first_mut() {
        *first = 1.0;
    }
    let (probe, _) = crate::embed::to_storage_halfvec(&probe);
    let leg = Instant::now();
    let rows = introspect::hnsw_probe(&gw.pool, &gw.config().project, &probe, 5).await;
    let hnsw_ms = round2(leg.elapsed().as_secs_f64() * 1000.0);

    match (version, rows) {
        (Ok(version), Ok(rows)) => (
            true,
            json!({
                "ok": true,
                "version": version,
                "pgvector": pgvector,
                "hnsw_ms": hnsw_ms,
                "hnsw_rows": rows,
            }),
        ),
        (version, rows) => {
            let error = version
                .err()
                .map(|e| e.to_string())
                .or_else(|| rows.err().map(|e| e.to_string()))
                .unwrap_or_else(|| "unknown error".to_string());
            (false, json!({"ok": false, "error": error}))
        }
    }
}

async fn harrier_diagnostics(gw: &Gateway) -> (bool, Value) {
    let Some(client) = &gw.embed_client() else {
        return (
            false,
            json!({"ok": false, "enabled": false, "error": "embedding disabled"}),
        );
    };
    let started = Instant::now();
    match client.embed_query("sfoltire live diagnostics probe").await {
        Ok(vector) => {
            let latency = round2(started.elapsed().as_secs_f64() * 1000.0);
            let norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt() as f64;
            let dim = vector.len();
            let ok = dim > 0 && (norm - 1.0).abs() < 0.25;
            (
                ok,
                json!({
                    "ok": ok,
                    "enabled": true,
                    "dim": dim,
                    "expected_dim": gw.config().embed_dim,
                    "storage_dim": crate::embed::PG_EMBED_DIM,
                    "l2_norm": round4(norm),
                    "latency_ms": latency,
                }),
            )
        }
        Err(error) => (
            false,
            json!({"ok": false, "enabled": true, "error": error.to_string()}),
        ),
    }
}

async fn tabby_diagnostics(gw: &Gateway) -> (bool, Value) {
    let started = Instant::now();
    match fetch_upstream_model(gw).await {
        Some(model) => {
            let latency = round2(started.elapsed().as_secs_f64() * 1000.0);
            (
                true,
                json!({"ok": true, "model": model, "latency_ms": latency}),
            )
        }
        None => (
            false,
            json!({"ok": false, "error": "upstream /v1/model unreachable"}),
        ),
    }
}

async fn search_diagnostics(gw: &Gateway) -> (bool, Value) {
    let request = SearchRequest {
        query: "context gateway episodic memory".to_string(),
        project: Some(gw.config().project.clone()),
        top_k: Some(5),
        source_kinds: None,
        path_prefix: None,
        include_ppr: true,
        exclude_session_folds: crate::db::search::DEFAULT_EXCLUDE_SESSION_FOLDS,
        expand_terms: None,
        regex: None,
        since: None,
    };
    match gw.search_timed(request).await {
        Ok((hits, timings)) => (
            true,
            json!({
                "ok": true,
                "hits": hits.len(),
                "total_ms": round2(timings.total_ms),
                "query_embed_ms": round2(timings.query_embed_ms),
                "fts_ms": round2(timings.fts_ms),
                "trgm_ms": round2(timings.trgm_ms),
                "vector_ms": round2(timings.vector_ms),
                "ppr_ms": round2(timings.ppr_ms),
                "hydrate_ms": round2(timings.hydrate_ms),
            }),
        ),
        Err(error) => (false, json!({"ok": false, "error": error.to_string()})),
    }
}

async fn list_models(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped_upstream: Option<Extension<ScopedUpstream>>,
) -> Result<Response, GatewayError> {
    let cfg = gw.config();
    let explicit_upstream = explicit_route_upstream(&headers, scoped_upstream.as_ref())?;
    let upstream = resolve_upstream(&cfg, explicit_upstream.as_deref(), &headers)?;
    let response = upstream
        .apply_auth(gw.http.get(upstream.models_url()))
        .send()
        .await?;
    forward_json(response).await
}

async fn forward_json(response: reqwest::Response) -> Result<Response, GatewayError> {
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        return Err(GatewayError::Upstream {
            status: status.as_u16(),
            body,
        });
    }
    let value: Value = response.json().await?;
    Ok(Json(value).into_response())
}

// ── sessions ────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct CreateSessionBody {
    project: Option<String>,
    model: Option<String>,
}

async fn create_session(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Json(body): Json<CreateSessionBody>,
) -> Result<Response, GatewayError> {
    let route_proj = explicit_route_project(&headers, scoped.as_ref())?;
    let project = match route_proj.or(body.project) {
        Some(p) if !p.trim().is_empty() => p,
        _ => gw.active_default_project().await,
    };
    let model = body.model.unwrap_or_else(|| "qwen4".to_string());
    let session = crate::db::store::create_session(&gw.pool, &project, &model).await?;
    Ok((StatusCode::CREATED, Json(session)).into_response())
}

async fn session_messages(
    State(gw): State<Gateway>,
    Path(id): Path<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, GatewayError> {
    let id =
        Uuid::parse_str(&id).map_err(|_| GatewayError::bad_request("session id must be a uuid"))?;
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(100)
        .clamp(1, 1000);
    let messages = crate::db::store::messages_for_session(&gw.pool, id, limit).await?;
    Ok(Json(json!({ "session_id": id, "messages": messages })).into_response())
}

async fn delete_session(
    State(gw): State<Gateway>,
    Path(id): Path<String>,
) -> Result<Response, GatewayError> {
    let id =
        Uuid::parse_str(&id).map_err(|_| GatewayError::bad_request("session id must be a uuid"))?;
    if crate::db::store::delete_session(&gw.pool, id).await? {
        Ok(Json(json!({ "deleted": true, "session_id": id })).into_response())
    } else {
        Err(GatewayError::NotFound(format!("session {id}")))
    }
}

#[derive(Debug, Deserialize)]
struct ClearSessionsBody {
    project: Option<String>,
    /// Delete sessions whose last activity is older than this many days.
    older_than_days: Option<i64>,
    /// Only delete sessions that never recorded a message.
    #[serde(default)]
    empty_only: bool,
    /// Ignore age and delete every session in the project (requires `true`).
    #[serde(default)]
    all: bool,
}

async fn clear_sessions(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Json(body): Json<ClearSessionsBody>,
) -> Result<Response, GatewayError> {
    let route_proj = explicit_route_project(&headers, scoped.as_ref())?;
    let project = match route_proj.or(body.project) {
        Some(p) if !p.trim().is_empty() => p,
        _ => gw.active_default_project().await,
    };
    let older_than_days = if body.all {
        0
    } else {
        body.older_than_days.unwrap_or(7).clamp(1, 36_500)
    };
    let deleted = crate::db::store::clear_sessions(
        &gw.pool,
        Some(&project),
        older_than_days,
        body.empty_only,
    )
    .await?;
    tracing::info!(
        project = %project,
        deleted,
        older_than_days,
        empty_only = body.empty_only,
        "cleared sessions"
    );
    Ok(Json(json!({
        "deleted": deleted,
        "project": project,
        "older_than_days": older_than_days,
        "empty_only": body.empty_only,
    }))
    .into_response())
}

async fn list_sessions(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, GatewayError> {
    let route_proj = explicit_route_project(&headers, scoped.as_ref())?;
    let project = route_proj
        .or_else(|| params.get("project").cloned())
        .filter(|s| !s.trim().is_empty());
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(50)
        .clamp(1, 500);
    let since_hours = params
        .get("since_hours")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|h| h.is_finite() && *h > 0.0 && *h <= 876_000.0);
    let sessions =
        introspect::list_sessions_filtered(&gw.pool, project.as_deref(), limit, since_hours)
            .await?;
    let truncated = (sessions.len() as i64) >= limit;
    Ok(Json(json!({
        "sessions": sessions,
        "limit": limit,
        "truncated": truncated,
    }))
    .into_response())
}

async fn list_projects(State(gw): State<Gateway>) -> Result<Response, GatewayError> {
    let projects = introspect::list_projects(&gw.pool).await?;
    Ok(Json(json!({ "projects": projects })).into_response())
}

fn default_true_flag() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct IngestDocumentBody {
    title: String,
    content: String,
    #[serde(default)]
    path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct UpsertProjectBody {
    project: String,
    title: Option<String>,
    description: Option<String>,
    source_kind: Option<String>,
    root_path: Option<String>,
    #[serde(default)]
    index_root: bool,
    #[serde(default)]
    include_research_docs: bool,
    #[serde(default)]
    documents: Vec<IngestDocumentBody>,
    #[serde(default = "default_true_flag")]
    embed: bool,
    /// When true (or omitted on large >64-chunk batches), run embedding in a
    /// background job so the HTTP upload returns immediately and progress ticks
    /// live in `/v1/activity`.
    #[serde(default)]
    async_embed: Option<bool>,
    #[serde(default)]
    activate: bool,
}

async fn upsert_project(
    State(gw): State<Gateway>,
    Json(body): Json<UpsertProjectBody>,
) -> Result<Response, GatewayError> {
    let documents = body
        .documents
        .into_iter()
        .map(|d| crate::service::UpsertDocumentInput {
            title: d.title,
            content: d.content,
            path: d.path,
        })
        .collect();
    let input = crate::service::UpsertProjectInput {
        project: body.project,
        title: body.title,
        description: body.description,
        source_kind: body.source_kind,
        root_path: body.root_path,
        index_root: body.index_root,
        include_research_docs: body.include_research_docs,
        documents,
        embed: body.embed,
        async_embed: body.async_embed,
        activate: body.activate,
    };
    let outcome = gw
        .upsert_project_kb(input, |root| gw.ensure_index_root_allowed(root))
        .await?;
    let indexed = outcome.indexed.map(|report| IndexResponse {
        files: report.files,
        symbols: report.symbols,
        blocks: report.blocks,
        edges: report.edges,
        embedded: report.embedded,
        skipped: report.skipped,
        bytes: report.bytes,
        elapsed_ms: report.elapsed_ms,
    });
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "project": outcome.project,
            "indexed": indexed,
            "ingested_blocks": outcome.ingested_blocks,
            "doc_edges": outcome.doc_edges,
            "embedded": outcome.embedded,
            "async_job_id": outcome.async_job_id,
            "activated": outcome.activated,
        })),
    )
        .into_response())
}

#[derive(Debug, Default, Deserialize)]
struct ReembedBody {
    #[serde(default = "default_true_flag")]
    upgrade_legacy: bool,
}

async fn reembed_project(
    State(gw): State<Gateway>,
    Path(project): Path<String>,
    body: Option<Json<ReembedBody>>,
) -> Result<Response, GatewayError> {
    let upgrade_legacy = body.map(|b| b.upgrade_legacy).unwrap_or(true);
    let target = if project == "*" || project == "_all" {
        None
    } else {
        Some(project.clone())
    };
    let job_id = crate::indexer::spawn_reembed_job(gw, target, upgrade_legacy);
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "accepted": true,
            "project": project,
            "job_id": job_id,
            "upgrade_legacy": upgrade_legacy,
        })),
    )
        .into_response())
}

async fn inspect_code(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Json(mut req): Json<introspect::CodeInspectRequest>,
) -> Result<Response, GatewayError> {
    if let Some(p) = explicit_route_project(&headers, scoped.as_ref())? {
        req.project = Some(p);
    }
    let out = gw.code_inspect(req).await?;
    Ok(Json(out).into_response())
}

async fn project_graph_info(
    State(gw): State<Gateway>,
    Path(project): Path<String>,
) -> Result<Response, GatewayError> {
    let overview = introspect::project_graph_overview(&gw.pool, &project).await?;
    Ok(Json(overview).into_response())
}

async fn rebuild_project_graph(
    State(gw): State<Gateway>,
    Path(project): Path<String>,
) -> Result<Response, GatewayError> {
    let edges = crate::indexer::rebuild_document_edges(&gw.pool, &project).await?;
    Ok(Json(json!({
        "project": project,
        "doc_edges": edges,
    }))
    .into_response())
}

async fn activity_get(State(gw): State<Gateway>) -> Result<Response, GatewayError> {
    let cfg = gw.config();
    let in_proc = gw.activity.snapshot();
    let (queues, db_live, embed_tel, upstream_model, upstream_max_ctx, db_size) = tokio::join!(
        introspect::embedding_queues_by_project(&gw.pool),
        introspect::cross_process_db_activity(&gw.pool),
        gw.embed_telemetry(false),
        cached_upstream_model(&gw),
        gw.upstream_max_ctx(),
        introspect::db_size_bytes(&gw.pool),
    );
    let queues = queues.unwrap_or_default();
    let db_live = db_live.unwrap_or_default();
    let pending_global: i64 = queues.iter().map(|q| q.pending_blocks).sum();
    let legacy_global: i64 = queues.iter().map(|q| q.legacy_dim_blocks).sum();
    let db_writes_60s =
        db_live.messages_last_60s + db_live.blocks_last_60s + db_live.facts_last_60s;
    let busy = !in_proc.active_requests.is_empty()
        || !in_proc.active_jobs.is_empty()
        || embed_tel.gateway_inflight_batches > 0
        || pending_global > 0;

    Ok(Json(json!({
        "busy": busy,
        "gateway": in_proc,
        "embedder": embed_tel,
        "upstream": {
            "url": cfg.upstream_url,
            "model": upstream_model,
            "max_ctx": upstream_max_ctx,
            "activate_pct": cfg.refold.activate_pct,
            "target_low_pct": cfg.refold.target_low_pct,
            "watermark_tokens": upstream_max_ctx.map(|c| ((c as f64) * (cfg.refold.activate_pct as f64)).round() as usize),
        },
        "postgres": {
            "url_masked": crate::settings::mask_database_url(&cfg.database_url),
            "size_bytes": db_size.unwrap_or(-1),
            "writes_60s": db_writes_60s,
            "messages_last_60s": db_live.messages_last_60s,
            "blocks_last_60s": db_live.blocks_last_60s,
            "facts_last_60s": db_live.facts_last_60s,
            "active_queries": db_live.active_pg_queries,
            "total_connections": db_live.total_pg_connections,
            "last_write_at": db_live.last_write_at,
            "last_write_project": db_live.last_write_project,
            "last_write_agent": db_live.last_write_agent,
        },
        "embedding_queues": {
            "pending_total": pending_global,
            "legacy_dim_total": legacy_global,
            "by_project": queues,
        },
    }))
    .into_response())
}

async fn settings_get(State(gw): State<Gateway>) -> Result<Response, GatewayError> {
    let cfg = gw.config();
    let detected_max_ctx = gw.upstream_max_ctx().await;
    Ok(Json(crate::settings::view_from_config(&cfg, detected_max_ctx)).into_response())
}

/// Resolve the Docker container name/ID to display in the Connect Clients modal
/// (`docker exec -i <name> sfoltire mcp`). Returns `None` outside Docker.
pub(crate) fn resolve_docker_container_name(
    in_docker: bool,
    env_container: Option<&str>,
    env_hostname: Option<&str>,
) -> Option<String> {
    if !in_docker {
        return None;
    }
    if let Some(name) = env_container.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(name.to_string());
    }
    if let Some(host) = env_hostname.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(host.to_string());
    }
    Some("sfoltire".to_string())
}

/// Host/runtime details for the Connect modal. Deliberately NOT in
/// `public_path`: it leaks filesystem paths, so it stays behind the bearer
/// token while `/health` remains the unauthenticated minimal payload.
async fn runtime_info(State(gw): State<Gateway>) -> Response {
    let cfg = gw.config();
    let exe_path = std::env::current_exe().ok();
    let exe_dir = exe_path
        .as_deref()
        .and_then(|p| p.parent())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let in_docker = gw.embedder_manager.is_in_docker();
    let env_container = std::env::var("SFOLTIRE_CONTAINER_NAME").ok();
    let env_hostname = std::env::var("HOSTNAME").ok();
    let container_name =
        resolve_docker_container_name(in_docker, env_container.as_deref(), env_hostname.as_deref());
    Json(json!({
        "exe_path": exe_path.map(|p| p.to_string_lossy().into_owned()),
        "exe_dir": exe_dir,
        "cwd": cwd,
        "in_docker": in_docker,
        "container_name": container_name,
        "gateway_url": format!("http://127.0.0.1:{}/v1", cfg.bind.port()),
        "mcp_url": format!("http://127.0.0.1:{}/mcp", cfg.bind.port()),
        "skill_url": "/skills/sfoltire/SKILL.md",
        "default_upstream_url": cfg.upstream_url,
        "upstreams": cfg.upstream_public_views(),
    }))
    .into_response()
}

async fn settings_post(
    State(gw): State<Gateway>,
    Json(patch): Json<crate::settings::SettingsPatch>,
) -> Result<Response, GatewayError> {
    let updated = crate::settings::persist_and_apply(&gw, patch).await?;
    let detected_max_ctx = gw.upstream_max_ctx().await;
    Ok(Json(json!({
        "saved": true,
        "settings": crate::settings::view_from_config(&updated, detected_max_ctx),
    }))
    .into_response())
}

async fn upstreams_list(State(gw): State<Gateway>) -> Result<Response, GatewayError> {
    let cfg = gw.config();
    Ok(Json(crate::upstreams::list_upstreams(&cfg)).into_response())
}

async fn upstreams_upsert(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    Json(body): Json<crate::upstreams::UpsertUpstreamInput>,
) -> Result<Response, GatewayError> {
    let out = crate::upstreams::upsert_upstream(&gw, &headers, body).await?;
    Ok(Json(out).into_response())
}

async fn upstreams_delete(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    Path(alias): Path<String>,
) -> Result<Response, GatewayError> {
    let out = crate::upstreams::delete_upstream(&gw, &headers, &alias).await?;
    Ok(Json(out).into_response())
}

async fn embedder_status(State(gw): State<Gateway>) -> Response {
    Json(gw.embedder_manager.status_json(&gw).await).into_response()
}

#[derive(Debug, Default, Deserialize)]
struct LocalServicesQuery {
    #[serde(default)]
    refresh: Option<String>,
}

async fn local_services_get(
    State(gw): State<Gateway>,
    Query(q): Query<LocalServicesQuery>,
) -> Response {
    let force_refresh = q
        .refresh
        .as_deref()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    Json(
        gw.embedder_manager
            .local_services_json(&gw, force_refresh)
            .await,
    )
    .into_response()
}

async fn embedder_install(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    peer: Option<Extension<ConnectInfo<std::net::SocketAddr>>>,
    Json(body): Json<crate::embedder_manager::InstallEmbedderRequest>,
) -> Result<Response, GatewayError> {
    let peer_addr = peer.map(|Extension(ConnectInfo(addr))| addr);
    let out = gw
        .embedder_manager
        .start_install(&gw, &headers, peer_addr, body)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(out)).into_response())
}

async fn embedder_adopt(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    peer: Option<Extension<ConnectInfo<std::net::SocketAddr>>>,
    Json(body): Json<crate::embedder_manager::AdoptEmbedderRequest>,
) -> Result<Response, GatewayError> {
    let peer_addr = peer.map(|Extension(ConnectInfo(addr))| addr);
    let out = gw
        .embedder_manager
        .adopt_local_embedder(&gw, &headers, peer_addr, body)
        .await?;
    Ok(Json(out).into_response())
}

async fn embedder_cancel(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    peer: Option<Extension<ConnectInfo<std::net::SocketAddr>>>,
) -> Result<Response, GatewayError> {
    let peer_addr = peer.map(|Extension(ConnectInfo(addr))| addr);
    let out = gw
        .embedder_manager
        .cancel_install(&gw, &headers, peer_addr)
        .await?;
    Ok(Json(out).into_response())
}

#[derive(Debug, Default, Deserialize)]
struct TestSettingsBody {
    upstream_url: Option<String>,
    /// Optional configured alias to probe using its in-memory API key (only when
    /// `upstream_url` is omitted or shares the exact origin of the saved alias).
    upstream_alias: Option<String>,
    embed_url: Option<String>,
    embed_model: Option<String>,
    embed_dim: Option<usize>,
    /// `upstream` or `embedder` probes only that side; absent probes both.
    scope: Option<String>,
}

async fn settings_test(
    State(gw): State<Gateway>,
    Json(body): Json<TestSettingsBody>,
) -> Result<Response, GatewayError> {
    let mut probe_cfg = (*gw.config()).clone();
    let mut probe_auth_header: Option<String> = None;
    if let Some(alias_raw) = body
        .upstream_alias
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(profile) = probe_cfg.upstreams.get(alias_raw) {
            let override_url = body
                .upstream_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(crate::config::normalize_v1_base_url);
            let target_url = override_url
                .clone()
                .unwrap_or_else(|| profile.base_url.clone());
            // Security floor: only attach the saved alias API key when probing
            // the alias's own origin (never exfiltrate to an arbitrary URL).
            if crate::config::same_origin(&profile.base_url, &target_url) {
                probe_auth_header = profile.resolve_api_key().map(|k| format!("Bearer {k}"));
            }
            probe_cfg.upstream_url = target_url;
        } else if let Some(u) = body
            .upstream_url
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            probe_cfg.upstream_url = crate::config::normalize_v1_base_url(u);
        }
    } else if let Some(u) = body
        .upstream_url
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        probe_cfg.upstream_url = crate::config::normalize_v1_base_url(u);
    }
    if let Some(u) = body.embed_url.as_deref().filter(|s| !s.trim().is_empty()) {
        probe_cfg.embed_url = crate::config::normalize_v1_base_url(u);
    }
    if let Some(m) = body.embed_model.as_deref().filter(|s| !s.trim().is_empty()) {
        probe_cfg.embed_model = m.trim().to_string();
    }
    if let Some(d) = body.embed_dim {
        probe_cfg.embed_dim = d.clamp(1, 4096);
    }

    let scope = body.scope.as_deref().unwrap_or("all");
    let test_upstream = scope != "embedder";
    let test_embed = scope != "upstream";

    let mut up_model: Option<String> = None;
    let upstream_ms = if test_upstream {
        let up_start = Instant::now();
        for path in ["/model", "/models"] {
            let mut req = gw
                .http
                .get(format!("{}{path}", probe_cfg.upstream_url))
                .timeout(Duration::from_millis(2500));
            if let Some(ref auth) = probe_auth_header {
                req = req.header(header::AUTHORIZATION, auth);
            }
            if let Ok(r) = req.send().await {
                if r.status().is_success() {
                    if let Ok(v) = r.json::<Value>().await {
                        up_model = model_from_value(&v).or_else(|| {
                            v.get("data")
                                .and_then(Value::as_array)
                                .and_then(|a| a.first())
                                .and_then(model_from_value)
                        });
                        if up_model.is_none() {
                            up_model = Some("(reachable)".to_string());
                        }
                        break;
                    }
                }
            }
        }
        round2(up_start.elapsed().as_secs_f64() * 1000.0)
    } else {
        0.0
    };

    let (embed_tel, embed_ms) = if test_embed {
        let em_start = Instant::now();
        let tel = match crate::embed::EmbedClient::from_config(&probe_cfg) {
            Ok(c) => c.probe_telemetry().await,
            Err(_) => crate::embed::EmbedderTelemetry::default(),
        };
        (tel, round2(em_start.elapsed().as_secs_f64() * 1000.0))
    } else {
        (crate::embed::EmbedderTelemetry::default(), 0.0)
    };

    // Context-window probe for the upstream scope only: the UI compares it
    // against `Max Context Override` and warns when the override exceeds the
    // runtime window (e.g. 131072 set against a 32768 Ollama load).
    let detected_max_ctx = if test_upstream {
        probe_detected_max_ctx(&gw.http, &probe_cfg.upstream_url).await
    } else {
        None
    };

    Ok(Json(json!({
        "upstream": {
            "ok": up_model.is_some(),
            "url": probe_cfg.upstream_url,
            "model": up_model,
            "latency_ms": upstream_ms,
        },
        "embedder": {
            "ok": embed_tel.ok,
            "url": probe_cfg.embed_url,
            "model": embed_tel.model,
            "device": embed_tel.device,
            "rss_mb": embed_tel.rss_mb,
            "native_dim": embed_tel.native_dim,
            "latency_ms": embed_ms,
        },
        "detected_max_ctx": detected_max_ctx,
    }))
    .into_response())
}

async fn delete_project(
    State(gw): State<Gateway>,
    Path(project): Path<String>,
) -> Result<Response, GatewayError> {
    if crate::db::store::delete_project_cascade(&gw.pool, &project).await? {
        Ok(Json(json!({ "deleted": true, "project": project })).into_response())
    } else {
        Err(GatewayError::NotFound(format!("project {project}")))
    }
}

#[derive(Debug, Deserialize)]
struct ResetDbBody {
    confirm: String,
}

async fn reset_db(
    State(gw): State<Gateway>,
    Json(body): Json<ResetDbBody>,
) -> Result<Response, GatewayError> {
    if body.confirm != "RESET_ALL" {
        return Err(GatewayError::bad_request(
            "confirm must equal \"RESET_ALL\"",
        ));
    }
    crate::db::store::reset_all_tables(&gw.pool).await?;
    tracing::warn!("database truncated via POST /v1/db/reset");
    Ok(Json(json!({ "reset": true })).into_response())
}

async fn list_blocks(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, GatewayError> {
    let route_proj = explicit_route_project(&headers, scoped.as_ref())?;
    let project = match route_proj.or_else(|| {
        params
            .get("project")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }) {
        Some(p) => p,
        None => gw.active_default_project().await,
    };
    let kind = params.get("kind").map(String::as_str);
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(50)
        .clamp(1, 500);
    let blocks = introspect::list_blocks(&gw.pool, &project, kind, limit).await?;
    Ok(Json(json!({ "blocks": blocks })).into_response())
}

async fn delete_block(
    State(gw): State<Gateway>,
    Path(mem_id): Path<String>,
) -> Result<Response, GatewayError> {
    if crate::db::store::delete_memory_block(&gw.pool, &mem_id).await? {
        Ok(Json(json!({ "deleted": true, "mem_id": mem_id })).into_response())
    } else {
        Err(GatewayError::NotFound(format!("block {mem_id}")))
    }
}

// ── chat proxy ──────────────────────────────────────────────────────────────

pub(crate) struct PreparedChatRequest {
    pub(crate) body: Value,
    pub(crate) resolved_upstream: ResolvedUpstream,
    pub(crate) project: String,
    pub(crate) model: String,
    pub(crate) session_id: Uuid,
    pub(crate) stream: bool,
    pub(crate) clean: bool,
    pub(crate) reasoning_off: bool,
    pub(crate) user_text: String,
    pub(crate) req_guard: crate::activity::RequestGuard,
    pub(crate) started: Instant,
    pub(crate) estimated_prompt_tokens: usize,
}

pub(crate) struct ExecutedChatJson {
    pub(crate) value: Value,
    pub(crate) served_model: String,
    pub(crate) reasoning: Option<String>,
    pub(crate) usage: UsageReport,
}

pub(crate) fn resolve_request_upstream(
    gw: &Gateway,
    headers: &HeaderMap,
    scoped_upstream: Option<&Extension<ScopedUpstream>>,
) -> Result<ResolvedUpstream, GatewayError> {
    let cfg = gw.config();
    let explicit_upstream = explicit_route_upstream(headers, scoped_upstream)?;
    resolve_upstream(&cfg, explicit_upstream.as_deref(), headers)
}

pub(crate) async fn prepare_chat_request(
    gw: &Gateway,
    headers: &HeaderMap,
    scoped: Option<&Extension<ScopedProject>>,
    resolved_upstream: ResolvedUpstream,
    mut body: Value,
    fallback_session_uuid: Option<Uuid>,
) -> Result<PreparedChatRequest, GatewayError> {
    if body.get("messages").and_then(|m| m.as_array()).is_none() {
        return Err(GatewayError::bad_request("messages must be an array"));
    }
    let started = Instant::now();

    let messages_slice = body
        .get("messages")
        .and_then(|m| m.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let system_hash = crate::service::system_prompt_hash(messages_slice);
    let explicit_project = explicit_route_project(headers, scoped)?;
    let (project, project_explicit_or_matched) = gw
        .resolve_request_project(
            explicit_project.as_deref(),
            body.get("messages")
                .and_then(|m| m.as_array())
                .map(Vec::as_slice),
        )
        .await;
    let raw_model = body
        .get("model")
        .and_then(|m| m.as_str())
        .map(str::trim)
        .filter(|m| !m.is_empty());
    let mut model = match raw_model {
        Some(m) => m.to_string(),
        None => {
            let fallback = resolved_upstream
                .default_model
                .clone()
                .unwrap_or_else(|| "qwen4".to_string());
            if resolved_upstream.default_model.is_some() {
                body["model"] = json!(fallback);
            }
            fallback
        }
    };

    // `-clean` is a per-request alias, never a real upstream model: strip it
    // before the session and the forwarded body see it. With reasoning off the
    // ban is applied upstream (banned_tokens); with reasoning on only the
    // visible answer is cleaned, because rewriting the reasoning would destroy
    // the answer that is still being formed.
    let mut clean = false;
    if gw.config().clean_alias {
        if let Some(stripped) = model.strip_suffix("-clean") {
            clean = true;
            model = stripped.to_string();
            body["model"] = json!(model);
        }
    }
    crate::proxy::thinking::normalize_reasoning_effort(
        resolved_upstream.thinking_mode,
        resolved_upstream.reasoning_effort_map,
        &mut body,
    );
    let reasoning_off = reasoning_off(&body);
    if clean && reasoning_off && !gw.config().hanzi_ban_ids.is_empty() {
        body["banned_tokens"] = json!(gw.config().hanzi_ban_ids);
    }

    // Resolve the per-model context window once per request (S1/S2): it feeds
    // both the session row (`sessions.max_ctx_tokens`, S3) and the multimodal
    // budget below.
    let per_model_max_ctx = gw.model_max_ctx_for(&resolved_upstream, Some(&model)).await;

    let session_model = qualify_session_model(&resolved_upstream.alias, &model);
    let mut session = if let Some(id) =
        header(headers, "x-sfoltire-session").and_then(|s| Uuid::parse_str(&s).ok())
    {
        let base = gw
            .session(id)
            .await?
            .ok_or_else(|| GatewayError::NotFound(format!("session {id}")))?;
        if resolved_upstream.is_default()
            || base
                .model
                .starts_with(&format!("{}/", resolved_upstream.alias))
        {
            base
        } else {
            let derived = derive_upstream_session_id(id, &resolved_upstream.alias);
            gw.ensure_session_with_id(derived, &project, &session_model)
                .await?
        }
    } else if let Some(affinity_id) = header(headers, "x-session-id")
        .or_else(|| header(headers, "session-id"))
        .or_else(|| header(headers, "session_id"))
        .and_then(|s| Uuid::parse_str(&s).ok())
        .or(fallback_session_uuid)
    {
        let effective_id = derive_upstream_session_id(affinity_id, &resolved_upstream.alias);
        gw.ensure_session_with_id(effective_id, &project, &session_model)
            .await?
    } else {
        let effective_system_hash = if resolved_upstream.is_default() {
            system_hash.clone()
        } else {
            Some(format!(
                "u:{}:{}",
                resolved_upstream.alias,
                system_hash.as_deref().unwrap_or("none")
            ))
        };
        gw.ensure_session_with_hash(&project, &session_model, effective_system_hash.as_deref())
            .await?
    };
    if session.project != project
        && (project_explicit_or_matched
            || session.project == "sfoltire"
            || session.project == "default")
    {
        let _ = crate::db::store::update_session_project(&gw.pool, session.id, &project).await;
        session.project = project.clone();
    }
    // Persist the resolved window for this session (S3). An unknown window
    // keeps the previous value (NULL = "not yet resolved"), never a synthetic
    // estimate.
    if let Some(max_ctx) = per_model_max_ctx {
        let _ =
            crate::db::store::update_session_max_ctx(&gw.pool, session.id, Some(max_ctx as i32))
                .await;
    }

    let stream = body
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let req_guard =
        gw.activity
            .begin_request(&project, &session_model, session.id.to_string(), stream);

    let is_tool_continuation = body
        .get("messages")
        .and_then(|m| m.as_array())
        .is_some_and(|a| {
            !a.is_empty()
                && (a
                    .last()
                    .and_then(|m| m.get("role"))
                    .and_then(|r| r.as_str())
                    == Some("tool")
                    || crate::service::is_synthetic_tool_user_message(a, a.len() - 1))
        });

    let allowed_media_roots: Vec<std::path::PathBuf> = if gw.config().index_allowlist.is_empty() {
        gw.watch_roots()
            .iter()
            .map(|w| std::path::PathBuf::from(&w.root))
            .collect()
    } else {
        gw.config().index_allowlist.clone()
    };
    // Per-model resolution (S1/S2); 131_072 stays the final fallback when the
    // window is unknown, preserving the previous behavior for unresolved
    // upstreams.
    let max_ctx_tokens = per_model_max_ctx.unwrap_or(131_072);
    let reserve_out = body
        .get("max_tokens")
        .or_else(|| body.get("max_completion_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let video_count = body
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|msgs| {
            msgs.iter()
                .filter_map(|m| m.get("content").and_then(|c| c.as_array()))
                .flat_map(|parts| parts.iter())
                .filter(|p| {
                    matches!(
                        p.get("type").and_then(|t| t.as_str()),
                        Some("video_url" | "video")
                    )
                })
                .count()
        })
        .unwrap_or(0);
    let available_context_tokens = if video_count > 0 {
        let msgs_slice = body
            .get("messages")
            .and_then(|m| m.as_array())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let est_tokens = crate::service::estimate_messages_prompt_chars(msgs_slice) / 3;
        let used_plus_reserved = est_tokens.saturating_add(reserve_out.min(max_ctx_tokens / 3));
        (max_ctx_tokens
            .saturating_sub(used_plus_reserved)
            .saturating_mul(3)
            / (4 * video_count))
            .max(360)
    } else {
        max_ctx_tokens / 2
    };
    let media_opts = crate::media::MultimodalNormalizeOptions {
        max_video_tokens: gw.config().max_video_tokens,
        available_context_tokens,
        max_image_edge: gw.config().max_image_edge,
    };
    if let Some(messages_mut) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
        let converted = crate::media::normalize_multimodal_messages_with_opts(
            messages_mut,
            &allowed_media_roots,
            media_opts,
        )
        .await?;
        if converted > 0 {
            tracing::info!(
                session = %session.id,
                videos = converted,
                "transcoded video_url parts into image_url keyframes"
            );
        }
    }

    // The query comes first: the guard must know what the user is asking before
    // it decides which old blocks may be folded. Both pruning and turn logging
    // degrade to best-effort on transient DB errors so `/v1/chat/completions`
    // never aborts with HTTP 500 when Postgres hiccups.
    let user_text = last_user_text(&body);
    let prune = match gw
        .prune_chat_request_session_for_upstream(
            &mut body,
            &project,
            Some(&user_text),
            Some(&session),
            Some(&resolved_upstream),
            Some(&session_model),
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(e) => {
            tracing::warn!(
                error = %e,
                session = %session.id,
                "prune_chat_request_session failed; forwarding request best-effort"
            );
            crate::service::PruneOutcome::default()
        }
    };
    if let Err(e) = gw
        .record_user_turn_step(session.id, &user_text, &prune, is_tool_continuation)
        .await
    {
        tracing::warn!(
            error = %e,
            session = %session.id,
            "record_user_turn_step failed (best-effort)"
        );
    }
    if !prune.folded.is_empty() {
        tracing::info!(
            session = %session.id,
            folded = prune.folded.len(),
            saved_chars = prune.saved_chars,
            "refold pruned history"
        );
    }
    // Estimate from the *pruned* prompt: the raw body may still carry history
    // that ReFold is about to fold away, which would inflate the fallback by
    // tens of thousands of tokens.
    let estimated_prompt_tokens = body
        .get("messages")
        .and_then(|m| m.as_array())
        .map(|msgs| crate::service::estimate_messages_prompt_chars(msgs) / 3)
        .unwrap_or(0);

    Ok(PreparedChatRequest {
        body,
        resolved_upstream,
        project,
        model,
        session_id: session.id,
        stream,
        clean,
        reasoning_off,
        user_text,
        req_guard,
        started,
        estimated_prompt_tokens,
    })
}

pub(crate) async fn execute_chat_stream_channel(
    gw: Gateway,
    prepared: PreparedChatRequest,
) -> Result<(String, tokio::sync::mpsc::Receiver<bytes::Bytes>), GatewayError> {
    let PreparedChatRequest {
        body,
        resolved_upstream,
        model,
        session_id,
        user_text,
        req_guard,
        started,
        estimated_prompt_tokens,
        ..
    } = prepared;

    let mut upstream_fut = Box::pin(
        resolved_upstream
            .apply_auth(gw.http.post(resolved_upstream.chat_completions_url()))
            .json(&body)
            .send(),
    );

    // Milliseconds so tests can exercise the slow-prefill path; production
    // default stays 15 s.
    let preopen_wait = Duration::from_millis(gw.config().sse_keepalive_ms.max(1));
    match tokio::time::timeout(preopen_wait, upstream_fut.as_mut()).await {
        Ok(result) => {
            let upstream = result?;
            let status = upstream.status();
            if !status.is_success() {
                let text = upstream.text().await.unwrap_or_default();
                return Err(GatewayError::Upstream {
                    status: status.as_u16(),
                    body: text,
                });
            }
            Ok(stream_supervised_channel(
                gw,
                resolved_upstream,
                upstream,
                session_id,
                body,
                user_text,
                req_guard,
                StreamClock {
                    started,
                    estimated_prompt_tokens,
                },
            )
            .await)
        }
        Err(_) => {
            // Slow CPU prefill: answer the SSE request immediately and keep
            // the client alive with protocol-legal comments until the first
            // upstream bytes arrive.
            let (keep_tx, keep_rx) = tokio::sync::mpsc::channel::<bytes::Bytes>(64);
            let bg = gw.clone();
            let bg_upstream = resolved_upstream.clone();
            let bg_body = body.clone();
            let bg_user = user_text.clone();
            let bg_session = session_id;
            let bg_model = model.clone();
            let bg_keepalive = preopen_wait;
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(bg_keepalive);
                ticker.tick().await;
                let upstream = loop {
                    tokio::select! {
                        biased;
                        _ = keep_tx.closed() => return,
                        result = &mut upstream_fut => break result,
                        _ = ticker.tick() => {
                            if keep_tx
                                .send(bytes::Bytes::from_static(b": ping\n\n"))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                    }
                };
                let upstream = match upstream {
                    Ok(response) if response.status().is_success() => response,
                    Ok(response) => {
                        let status = response.status();
                        let text = response.text().await.unwrap_or_default();
                        tracing::warn!(%status, body = %text, "slow upstream rejected the request");
                        let _ = keep_tx
                            .send(synthetic_sse_error(
                                &bg_model,
                                &format!("upstream returned HTTP {status}: {text}"),
                            ))
                            .await;
                        return;
                    }
                    Err(error) => {
                        tracing::warn!(%error, "slow upstream request failed");
                        let _ = keep_tx
                            .send(synthetic_sse_error(&bg_model, &error.to_string()))
                            .await;
                        return;
                    }
                };
                let (_ct, mut rx) = stream_supervised_channel(
                    bg,
                    bg_upstream,
                    upstream,
                    bg_session,
                    bg_body,
                    bg_user,
                    req_guard,
                    StreamClock {
                        started,
                        estimated_prompt_tokens,
                    },
                )
                .await;
                while let Some(chunk) = rx.recv().await {
                    if keep_tx.send(chunk).await.is_err() {
                        break;
                    }
                }
            });
            Ok(("text/event-stream; charset=utf-8".to_string(), keep_rx))
        }
    }
}

pub(crate) async fn execute_chat_non_streaming(
    gw: &Gateway,
    prepared: PreparedChatRequest,
) -> Result<ExecutedChatJson, GatewayError> {
    let PreparedChatRequest {
        body,
        resolved_upstream,
        model,
        session_id,
        clean,
        reasoning_off,
        req_guard,
        ..
    } = prepared;

    let upstream = resolved_upstream
        .apply_auth(gw.http.post(resolved_upstream.chat_completions_url()))
        .json(&body)
        .send()
        .await?;
    let status = upstream.status();

    if !status.is_success() {
        let text = upstream.text().await.unwrap_or_default();
        return Err(GatewayError::Upstream {
            status: status.as_u16(),
            body: text,
        });
    }

    let mut value: Value = upstream.json().await?;
    if gw.config().length_rescue {
        req_guard.set_phase("length_rescue");
        rescue_blank_length_for_upstream(gw, &resolved_upstream, &body, &mut value).await;
    }
    // The session label follows the model that actually answered. Upstreams
    // report the served model in `model`; if they omit it, the request's
    // model is the best available fallback.
    let served_model = value
        .get("model")
        .and_then(|m| m.as_str())
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| model.clone());
    let qualified_served_model = qualify_session_model(&resolved_upstream.alias, &served_model);
    if let Err(e) =
        crate::db::store::update_session_model(&gw.pool, session_id, &qualified_served_model).await
    {
        tracing::warn!(error = %e, "failed to update the session model label");
    }
    if clean && !reasoning_off {
        strip_hanzi_from_choices(&mut value);
    }
    let (content, reasoning) = crate::service::extract_assistant_message(
        &mut value,
        gw.adapter.as_ref(),
        gw.config().strip_reasoning,
    );
    let usage = crate::service::usage_from_json(&value);
    if let Err(e) = gw
        .record_assistant_turn(session_id, &content, reasoning.as_deref(), &usage)
        .await
    {
        tracing::warn!(error = %e, "failed to persist assistant turn");
    }
    Ok(ExecutedChatJson {
        value,
        served_model,
        reasoning,
        usage,
    })
}

async fn chat_completions(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    scoped_upstream: Option<Extension<ScopedUpstream>>,
    Json(body): Json<Value>,
) -> Result<Response, GatewayError> {
    let resolved_upstream = resolve_request_upstream(&gw, &headers, scoped_upstream.as_ref())?;
    let prepared = prepare_chat_request(
        &gw,
        &headers,
        scoped.as_ref(),
        resolved_upstream,
        body,
        None,
    )
    .await?;

    if prepared.stream {
        let (content_type, mut rx) = execute_chat_stream_channel(gw, prepared).await?;
        let body = Body::from_stream(
            futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx)).map(Ok::<_, std::io::Error>),
        );
        return sse_response(content_type, body);
    }

    let executed = execute_chat_non_streaming(&gw, prepared).await?;
    Ok(Json(executed.value).into_response())
}

fn reasoning_off(body: &Value) -> bool {
    if body.get("enable_thinking").and_then(|v| v.as_bool()) == Some(false) {
        return true;
    }
    if body
        .pointer("/chat_template_kwargs/enable_thinking")
        .and_then(|v| v.as_bool())
        == Some(false)
    {
        return true;
    }
    matches!(
        body.get("reasoning_effort")
            .and_then(|v| v.as_str())
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref(),
        Some("off") | Some("none")
    )
}

fn strip_hanzi_from_choices(value: &mut Value) {
    let Some(choices) = value.get_mut("choices").and_then(|c| c.as_array_mut()) else {
        return;
    };
    for choice in choices {
        let Some(content) = choice
            .get_mut("message")
            .and_then(|m| m.get_mut("content"))
            .and_then(|c| c.as_str())
            .map(str::to_string)
        else {
            continue;
        };
        choice["message"]["content"] = Value::String(strip_hanzi(&content));
    }
}

/// Request start + prompt size needed by the SSE usage fallback.
#[derive(Clone, Copy)]
struct StreamClock {
    started: Instant,
    estimated_prompt_tokens: usize,
}

/// Filter SSE chunks to intercept a blank `finish_reason == "length"` event
/// (before any visible `content` or `tool_calls` arrived) so streaming
/// `length_rescue` can seamlessly continue instead of truncating the client.
fn split_blank_length_sse(
    pending: &mut Vec<u8>,
    incoming: &[u8],
    already_has_visible: bool,
    already_intercepted: bool,
) -> (Vec<u8>, bool, Vec<u8>) {
    pending.extend_from_slice(incoming);
    let mut forward_now = Vec::new();
    let mut held = Vec::new();
    let mut intercepted = already_intercepted;

    let mut start = 0usize;
    while let Some(rel) = pending[start..].iter().position(|&b| b == b'\n') {
        let end = start + rel + 1;
        let slice = &pending[start..end];
        start = end;

        if intercepted {
            held.extend_from_slice(slice);
            continue;
        }
        let trimmed = String::from_utf8_lossy(slice);
        let line = trimmed.trim_end_matches(&['\r', '\n'][..]).trim();
        if let Some(payload) = line.strip_prefix("data:").map(str::trim) {
            if !already_has_visible
                && payload != "[DONE]"
                && payload.contains("finish_reason")
                && payload.contains("length")
            {
                if let Ok(val) = serde_json::from_str::<Value>(payload) {
                    if let Some(choice) = val.pointer("/choices/0") {
                        let fr = choice.get("finish_reason").and_then(|v| v.as_str());
                        let delta = choice
                            .get("delta")
                            .or_else(|| choice.get("message"))
                            .unwrap_or(choice);
                        let has_content = delta
                            .get("content")
                            .and_then(|c| c.as_str())
                            .is_some_and(|s| !s.trim().is_empty());
                        let has_tools = delta
                            .get("tool_calls")
                            .and_then(|t| t.as_array())
                            .is_some_and(|a| !a.is_empty());
                        if fr == Some("length") && !has_content && !has_tools {
                            intercepted = true;
                            held.extend_from_slice(slice);
                            continue;
                        }
                    }
                }
            }
        }
        forward_now.extend_from_slice(slice);
    }
    if start > 0 {
        pending.drain(..start);
    }
    (forward_now, intercepted, held)
}

/// Build the OpenAI SSE terminator for a stream that ended prematurely.
///
/// `finish_reason` is always `"length"`, never `"stop"`: clients must know the
/// answer was truncated instead of completed. OpenCode and the Vercel AI SDK
/// reject a stream that closes on `[DONE]` without a preceding finish reason.
fn synthetic_length_terminator(model: &str) -> bytes::Bytes {
    let mut wire = synthetic_length_chunk(model).to_vec();
    wire.extend_from_slice(b"data: [DONE]\n\n");
    bytes::Bytes::from(wire)
}

/// The finish-reason event alone, for insertion immediately before an existing
/// `[DONE]` sentinel (sending the full terminator there would duplicate it).
fn synthetic_length_chunk(model: &str) -> bytes::Bytes {
    let chunk = json!({
        "id": "chatcmpl-sfoltire-truncated",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": model,
        "choices": [{ "index": 0, "delta": {}, "finish_reason": "length" }],
    });
    bytes::Bytes::from(format!("data: {chunk}\n\n"))
}

/// Structured OpenAI-style error for a stream that was already opened with
/// keepalive comments before the upstream failed. Never fabricate a
/// `finish_reason: "length"` here: the answer was not truncated, it never
/// started, and clients would record a bogus empty assistant turn.
fn synthetic_sse_error(model: &str, message: &str) -> bytes::Bytes {
    let error = json!({
        "error": {
            "message": message,
            "type": "upstream_error",
            "param": null,
            "code": "upstream_error",
            "model": model,
        }
    });
    let mut wire = format!("data: {error}\n\n").into_bytes();
    wire.extend_from_slice(b"data: [DONE]\n\n");
    bytes::Bytes::from(wire)
}

/// Guarantee a valid terminal chunk + `[DONE]` on every supervised stream.
/// Telemetry is fed too, so the persisted turn reflects what the client saw.
async fn ensure_terminal(
    tx: &tokio::sync::mpsc::Sender<bytes::Bytes>,
    telemetry: &mut SseTelemetry,
    model: &str,
) {
    if telemetry.saw_done() && telemetry.finish_reason().is_some() {
        // Upstream already closed the SSE protocol cleanly; byte-for-byte
        // passthrough must not be perturbed.
        return;
    }
    if telemetry.finish_reason().is_none() {
        let terminal = synthetic_length_terminator(model);
        telemetry.feed(&terminal);
        let _ = tx.send(terminal).await;
        return;
    }
    let done = bytes::Bytes::from_static(b"data: [DONE]\n\n");
    telemetry.feed(&done);
    let _ = tx.send(done).await;
}

/// An upstream may close with `data: [DONE]` but no `finish_reason` (broken
/// Ollama/LM Studio protocol). Insert the synthetic terminator *before* that
/// sentinel so clients never see a stream that ends without a finish reason.
fn prepend_missing_finish(wire: Vec<u8>, telemetry: &mut SseTelemetry, model: &str) -> Vec<u8> {
    if !telemetry.saw_done() || telemetry.finish_reason().is_some() {
        return wire;
    }
    const DONE: &[u8] = b"[DONE]";
    let Some(hit) = wire.windows(DONE.len()).position(|w| w == DONE) else {
        return wire;
    };
    // Insert at the beginning of the `[DONE]` line, accepting `data:[DONE]` as
    // well as the canonical `data: [DONE]`.
    let pos = wire[..hit]
        .iter()
        .rposition(|&b| b == b'\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let chunk = synthetic_length_chunk(model);
    telemetry.feed(&chunk);
    let chunk = chunk.to_vec();
    let mut merged = Vec::with_capacity(wire.len() + chunk.len());
    merged.extend_from_slice(&wire[..pos]);
    merged.extend_from_slice(&chunk);
    merged.extend_from_slice(&wire[pos..]);
    merged
}

/// Unified streaming supervisor:
/// 1. Tier-1 pure-Rust lexical/shingle loop detection and a reasoning ceiling.
/// 2. Tier-2 semantic loop detection on separate hosts, with lexical fallback
///    once the embedder fails twice.
/// 3. Streaming Length Rescue (when `length_rescue` enabled and upstream hits
///    `finish_reason == "length"` inside `<think>` with 0 visible output).
/// 4. Per-chunk idle watchdog and a synthetic `"length"` terminator on any
///    premature upstream EOF.
#[allow(clippy::too_many_arguments)]
async fn stream_supervised_channel(
    gw: Gateway,
    target_upstream: ResolvedUpstream,
    upstream: reqwest::Response,
    session_id: Uuid,
    request: Value,
    user_text: String,
    req_guard: crate::activity::RequestGuard,
    clock: StreamClock,
) -> (String, tokio::sync::mpsc::Receiver<bytes::Bytes>) {
    let content_type = content_type(&upstream);
    let fallback_model = request
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let terminal_model = fallback_model.clone();
    let (tx, rx) = tokio::sync::mpsc::channel::<bytes::Bytes>(64);
    tokio::spawn(async move {
        let active_guard = req_guard;
        let cfg = gw.config().clone();
        let embed = gw.embed_client().clone();
        let mut telemetry = SseTelemetry::new();
        telemetry.set_request_start(clock.started);
        telemetry.set_estimated_prompt_tokens(clock.estimated_prompt_tokens);
        let mut reasoning_chars = 0usize;
        let mut tracker = ReasoningTracker::new(900);
        let mut detector = SemanticLoop::new(cfg.loop_break_cosine);
        let mut lexical = LexicalLoop::new(0.72);
        let mut embeddings: Vec<Option<Vec<f32>>> = Vec::new();
        let mut failures = 0u32;
        let mut fallback_logged = false;
        let mut loop_triggered = false;
        let mut length_intercepted = false;
        let mut sse_pending: Vec<u8> = Vec::new();
        let mut held_length_lines: Vec<u8> = Vec::new();
        let mut client_gone = false;
        let mut stream = upstream.bytes_stream();

        // One Ollama / LM Studio server on a single host:port cannot serve
        // embeddings mid-stream without contending with generation. Skip Tier-2
        // entirely there; Tier 1 + the reasoning ceiling cover those setups.
        let same_host = cfg.loop_break
            && crate::config::same_host_port(&cfg.embed_url, &target_upstream.base_url);
        if same_host {
            tracing::info!(
                "loop break: embedder and upstream share host:port; using Tier-1 lexical detector and reasoning ceiling only"
            );
        }
        let idle = (cfg.stream_idle_timeout_secs > 0)
            .then(|| Duration::from_secs(cfg.stream_idle_timeout_secs));
        let idle_hit = AtomicBool::new(false);

        loop {
            let item = tokio::select! {
                biased;
                _ = tx.closed() => {
                    client_gone = true;
                    break;
                }
                next = async {
                    match idle {
                        Some(limit) => match tokio::time::timeout(limit, stream.next()).await {
                            Ok(item) => item,
                            Err(_) => {
                                idle_hit.store(true, Ordering::Relaxed);
                                None
                            }
                        },
                        None => stream.next().await,
                    }
                } => next,
            };
            let Some(item) = item else {
                break;
            };
            let Ok(chunk) = item else {
                break;
            };

            let had_visible = telemetry.has_visible_or_tool_output();
            telemetry.feed(&chunk);
            active_guard.update_stream(telemetry.live_phase(), telemetry.live_received_tokens());
            reasoning_chars = telemetry.reasoning_chars();

            let paragraphs = if cfg.loop_break && !tracker.saw_content() {
                tracker.feed(&chunk)
            } else {
                Vec::new()
            };

            // Tier 1: zero-dependency lexical/shingle detection. No network,
            // no timeout, so it also runs when the embedder is skipped/failed.
            if cfg.loop_break {
                for paragraph in &paragraphs {
                    if lexical.push(paragraph) {
                        loop_triggered = true;
                        break;
                    }
                }
            }

            // Runaway-reasoning ceiling: a small model in thinking=high without
            // a client max_tokens must not spin forever before answering.
            if cfg.loop_break
                && cfg.loop_max_reasoning_chars > 0
                && reasoning_chars >= cfg.loop_max_reasoning_chars
            {
                loop_triggered = true;
            }

            // Tier 2: semantic embeddings only on separate hosts, while the
            // embedder is healthy and no visible content has been emitted.
            if cfg.loop_break && !same_host && !tracker.saw_content() && failures < 2 {
                if let Some(embedder) = &embed {
                    for paragraph in paragraphs {
                        match tokio::time::timeout(
                            Duration::from_secs(2),
                            embedder.embed_documents(std::slice::from_ref(&paragraph)),
                        )
                        .await
                        {
                            Ok(Ok(mut vectors)) => {
                                failures = 0;
                                let embedding = vectors.pop().filter(|v| !v.is_empty());
                                if let Some(vector) = &embedding {
                                    if tracker.think_tokens() >= cfg.loop_break_min_tokens
                                        && detector.push(vector.clone())
                                    {
                                        loop_triggered = true;
                                    }
                                }
                                embeddings.push(embedding);
                            }
                            Ok(Err(error)) => {
                                failures += 1;
                                embeddings.push(None);
                                tracing::warn!(%error, "loop break: embedding failed");
                            }
                            Err(_) => {
                                failures += 1;
                                embeddings.push(None);
                                tracing::warn!("loop break: embedding timed out");
                            }
                        }
                    }
                }
            }
            if failures >= 2 && !fallback_logged {
                fallback_logged = true;
                tracing::info!(
                    "loop break: embedder failed twice; falling back to Tier-1 lexical detection"
                );
            }

            let raw_out = {
                let (fwd, intercepted_now, held) = split_blank_length_sse(
                    &mut sse_pending,
                    &chunk,
                    !cfg.length_rescue || had_visible || telemetry.has_visible_or_tool_output(),
                    length_intercepted,
                );
                if intercepted_now {
                    length_intercepted = true;
                }
                if !held.is_empty() {
                    held_length_lines.extend_from_slice(&held);
                }
                fwd
            };

            let out_bytes = prepend_missing_finish(raw_out, &mut telemetry, &terminal_model);
            if !out_bytes.is_empty() && !send_or_closed(&tx, bytes::Bytes::from(out_bytes)).await {
                client_gone = true;
                break;
            }
            if telemetry.saw_done() || loop_triggered {
                break;
            }
        }

        if !sse_pending.is_empty() && !client_gone {
            if length_intercepted {
                held_length_lines.extend_from_slice(&sse_pending);
            } else {
                let tail = prepend_missing_finish(
                    std::mem::take(&mut sse_pending),
                    &mut telemetry,
                    &terminal_model,
                );
                let _ = send_or_closed(&tx, bytes::Bytes::from(tail)).await;
            }
        }

        // An upstream that closes (or stalls past the idle watchdog) without a
        // finish_reason or `[DONE]` is premature. Reasoning with zero visible
        // output is recoverable via length_rescue; everything else is truncated.
        let premature = !client_gone
            && !loop_triggered
            && !telemetry.saw_done()
            && telemetry.finish_reason().is_none();
        let need_length_rescue = !loop_triggered
            && cfg.length_rescue
            && !client_gone
            && !telemetry.has_visible_or_tool_output()
            && (length_intercepted
                || telemetry.finish_reason() == Some("length")
                || (premature && reasoning_chars > 0))
            && !telemetry.reasoning_text().trim().is_empty();

        if loop_triggered && !client_gone && !telemetry.saw_done() && !tx.is_closed() {
            active_guard.set_phase("loop_break");
            match distill_triggered(&mut tracker, &mut embeddings, &embed, &user_text, &cfg).await {
                Some(plan) => {
                    tracing::info!(
                        session = %session_id,
                        semantic_similarity = ?detector.last_similarity(),
                        lexical_similarity = ?lexical.last_similarity(),
                        think_tokens = tracker.think_tokens(),
                        plan_chars = plan.len(),
                        "loop detected; synthesising the final answer"
                    );
                    telemetry.reset_line_buffer();
                    match continue_after_loop(
                        &gw,
                        &target_upstream,
                        &request,
                        Some(terminal_model.as_str()),
                        &plan,
                        &tx,
                        &mut telemetry,
                        cfg.loop_break_max_tokens,
                        clock.estimated_prompt_tokens,
                    )
                    .await
                    {
                        Ok(()) if telemetry.saw_done() => {}
                        Ok(()) => {
                            ensure_terminal(&tx, &mut telemetry, &terminal_model).await;
                        }
                        Err(error) => {
                            tracing::warn!(%error, "loop break continuation failed");
                            ensure_terminal(&tx, &mut telemetry, &terminal_model).await;
                        }
                    }
                }
                None => {
                    ensure_terminal(&tx, &mut telemetry, &terminal_model).await;
                }
            }
        } else if need_length_rescue && !tx.is_closed() {
            active_guard.set_phase("length_rescue");
            let model = request
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("qwen4")
                .to_string();
            let plan = crate::proxy::rescue::compress_reasoning_for_stream(
                &gw,
                &target_upstream,
                &model,
                telemetry.reasoning_text(),
            )
            .await;
            tracing::info!(
                session = %session_id,
                reasoning_chars,
                plan_chars = plan.len(),
                premature,
                "streaming length_rescue: recovering blank finish_reason=length"
            );
            telemetry.clear_finish_for_continuation();
            gw.activity.record_rescue();
            let rescue_budget = cfg.length_rescue_max_tokens.max(1_200);
            match continue_after_loop(
                &gw,
                &target_upstream,
                &request,
                Some(terminal_model.as_str()),
                &plan,
                &tx,
                &mut telemetry,
                rescue_budget,
                clock.estimated_prompt_tokens,
            )
            .await
            {
                Ok(()) if telemetry.saw_done() => {}
                Ok(()) => {
                    ensure_terminal(&tx, &mut telemetry, &terminal_model).await;
                }
                Err(error) => {
                    tracing::warn!(%error, "streaming length rescue continuation failed");
                    if !held_length_lines.is_empty() {
                        let _ = tx.send(bytes::Bytes::from(held_length_lines)).await;
                    }
                    ensure_terminal(&tx, &mut telemetry, &terminal_model).await;
                }
            }
        } else if premature && !client_gone {
            tracing::warn!(
                session = %session_id,
                reasoning_chars,
                visible = telemetry.has_visible_or_tool_output(),
                idle_timeout = idle_hit.load(Ordering::Relaxed),
                "upstream SSE ended without finish_reason/[DONE]; emitting synthetic length terminator"
            );
            ensure_terminal(&tx, &mut telemetry, &terminal_model).await;
        } else if length_intercepted && !held_length_lines.is_empty() && !client_gone {
            let _ = tx.send(bytes::Bytes::from(held_length_lines)).await;
        }

        // Final invariant: no supervised stream may close without a terminal
        // chunk and `[DONE]`, even if a continuation stopped early.
        if !client_gone {
            ensure_terminal(&tx, &mut telemetry, &terminal_model).await;
        }

        record_stream(
            gw,
            session_id,
            telemetry,
            fallback_model,
            target_upstream.alias,
        )
        .await;
    });

    (content_type, rx)
}

async fn distill_triggered(
    tracker: &mut ReasoningTracker,
    embeddings: &mut Vec<Option<Vec<f32>>>,
    embed: &Option<crate::embed::EmbedClient>,
    user_text: &str,
    cfg: &crate::config::Config,
) -> Option<String> {
    tracker.flush();
    embeddings.resize(tracker.paragraphs().len(), None);

    if let (Some(index), Some(embedder)) = (embeddings.len().checked_sub(1), embed) {
        if embeddings[index].is_none() {
            if let Some(tail) = tracker.paragraphs().get(index) {
                if let Ok(Ok(mut vectors)) = tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    embedder.embed_documents(std::slice::from_ref(tail)),
                )
                .await
                {
                    embeddings[index] = vectors.pop().filter(|v| !v.is_empty());
                }
            }
        }
    }

    let query = match (embed, user_text.trim().is_empty()) {
        (Some(embedder), false) => {
            match tokio::time::timeout(
                std::time::Duration::from_secs(2),
                embedder.embed_query_general(user_text),
            )
            .await
            {
                Ok(Ok(vector)) => Some(vector),
                _ => None,
            }
        }
        _ => None,
    };

    let text = distill(
        query.as_deref(),
        tracker.paragraphs(),
        embeddings,
        cfg.loop_break_keep,
        cfg.loop_break_lambda,
    );
    (!text.trim().is_empty()).then_some(text)
}

/// Preserve a larger client `max_tokens` / `max_completion_tokens` budget
/// during loop-break / rescue continuation so large tool calls (e.g. `write`)
/// are not truncated to `1_600` tokens, while staying safely below
/// `upstream_max_ctx` when known.
fn resolve_continuation_max_tokens(
    request: &Value,
    floor_max_tokens: u32,
    upstream_max_ctx: Option<usize>,
    estimated_prompt_tokens: usize,
    plan_chars: usize,
) -> u32 {
    let client_max = ["max_completion_tokens", "max_tokens"]
        .into_iter()
        .filter_map(|k| request.get(k).and_then(Value::as_u64))
        .max()
        .map(|v| u32::try_from(v).unwrap_or(u32::MAX))
        .unwrap_or(0);
    let mut budget = client_max.max(floor_max_tokens);
    if let Some(max_ctx) = upstream_max_ctx.filter(|&c| c > 0) {
        let est_next_prompt = estimated_prompt_tokens
            .saturating_add(plan_chars / 3)
            .saturating_add(128);
        let safe_room = max_ctx.saturating_sub(est_next_prompt);
        if safe_room > 0 {
            budget = budget.min(safe_room.min(u32::MAX as usize) as u32);
        } else {
            budget = budget.min(floor_max_tokens);
        }
    }
    budget
}

/// Ask for the conclusion with thinking disabled, prefixed by the distilled
/// plan, and forward that stream to the same client.
#[allow(clippy::too_many_arguments)]
async fn continue_after_loop(
    gw: &Gateway,
    target_upstream: &ResolvedUpstream,
    request: &Value,
    fallback_model: Option<&str>,
    plan: &str,
    tx: &tokio::sync::mpsc::Sender<bytes::Bytes>,
    telemetry: &mut SseTelemetry,
    max_tokens: u32,
    estimated_prompt_tokens: usize,
) -> Result<(), GatewayError> {
    let mut next = request.clone();
    next["stream"] = json!(true);
    crate::proxy::thinking::apply_thinking_off_mode(target_upstream.thinking_mode, &mut next);
    let request_model = request
        .get("model")
        .and_then(|m| m.as_str())
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .or(fallback_model)
        .or(target_upstream.default_model.as_deref());
    let upstream_max_ctx = gw
        .model_max_ctx_for(target_upstream, request_model)
        .await
        .or_else(|| gw.cached_upstream_max_ctx(&target_upstream.alias));
    let effective_max_tokens = resolve_continuation_max_tokens(
        request,
        max_tokens,
        upstream_max_ctx,
        estimated_prompt_tokens,
        plan.len(),
    );
    next["max_tokens"] = json!(effective_max_tokens);
    if next.get("max_completion_tokens").is_some() {
        next["max_completion_tokens"] = json!(effective_max_tokens);
    }
    if let Some(messages) = next.get_mut("messages").and_then(|m| m.as_array_mut()) {
        messages.push(json!({ "role": "assistant", "content": plan }));
        messages.push(json!({
            "role": "user",
            "content": "Continue from the analysis above. Reply with the final answer (or the next tool call) directly, without repeating your reasoning."
        }));
    }

    let response = target_upstream
        .apply_auth(gw.http.post(target_upstream.chat_completions_url()))
        .json(&next)
        .send()
        .await?;
    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(GatewayError::Upstream {
            status: status.as_u16(),
            body,
        });
    }
    let mut stream = response.bytes_stream();
    loop {
        let chunk = tokio::select! {
            biased;
            _ = tx.closed() => break,
            item = stream.next() => {
                let Some(item) = item else { break; };
                let Ok(chunk) = item else { break; };
                chunk
            }
        };
        telemetry.feed(&chunk);
        let done = telemetry.saw_done();
        if !send_or_closed(tx, chunk).await {
            break;
        }
        if done {
            break;
        }
    }
    Ok(())
}

/// Forward one chunk unless the client is already gone.
///
/// Racing the send against `closed()` matters when the channel is full: a
/// disconnected client must abort the upstream generation immediately instead
/// of waiting for backpressure to drain into a receiver that no longer exists.
async fn send_or_closed(tx: &tokio::sync::mpsc::Sender<bytes::Bytes>, chunk: bytes::Bytes) -> bool {
    tokio::select! {
        biased;
        _ = tx.closed() => false,
        result = tx.send(chunk) => result.is_ok(),
    }
}

async fn record_stream(
    gateway: Gateway,
    session_id: Uuid,
    telemetry: SseTelemetry,
    fallback_model: String,
    upstream_alias: String,
) {
    let summary = telemetry.finish();
    if summary.content.is_empty() && summary.reasoning.is_empty() && !summary.saw_done {
        tracing::debug!(session = %session_id, "stream ended without content");
    }
    let served_model = summary
        .model
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string)
        .unwrap_or(fallback_model);
    let qualified_served_model = qualify_session_model(&upstream_alias, &served_model);
    if let Err(e) =
        crate::db::store::update_session_model(&gateway.pool, session_id, &qualified_served_model)
            .await
    {
        tracing::warn!(error = %e, "failed to update the session model label");
    }
    if let Err(e) = gateway
        .record_assistant_turn(
            session_id,
            &summary.content,
            Some(summary.reasoning.as_str()).filter(|r| !r.is_empty()),
            &summary.usage,
        )
        .await
    {
        tracing::warn!(error = %e, "failed to persist streamed assistant turn");
    }
}

fn content_type(upstream: &reqwest::Response) -> String {
    upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("text/event-stream; charset=utf-8")
        .to_string()
}

pub(crate) fn sse_response(content_type: String, body: Body) -> Result<Response, GatewayError> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CACHE_CONTROL, "no-cache")
        .header("x-accel-buffering", "no")
        .body(body)
        .map_err(|e| GatewayError::Config(format!("failed to build SSE response: {e}")))
}

fn extract_message_text(message: &Value) -> Option<String> {
    match message.get("content") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Array(parts)) => Some(
            parts
                .iter()
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    }
}

fn last_user_text(body: &Value) -> String {
    let Some(messages) = body.get("messages").and_then(|m| m.as_array()) else {
        return String::new();
    };
    for idx in (0..messages.len()).rev() {
        let message = &messages[idx];
        if message.get("role").and_then(|r| r.as_str()) != Some("user")
            || crate::service::is_synthetic_tool_user_message(messages, idx)
        {
            continue;
        }
        if let Some(text) = extract_message_text(message) {
            return text;
        }
    }
    for message in messages.iter().rev() {
        if message.get("role").and_then(|r| r.as_str()) == Some("user") {
            if let Some(text) = extract_message_text(message) {
                return text;
            }
        }
    }
    String::new()
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

// ── memory API ──────────────────────────────────────────────────────────────

async fn search(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Json(mut req): Json<SearchRequest>,
) -> Result<Response, GatewayError> {
    if let Some(p) = explicit_route_project(&headers, scoped.as_ref())? {
        req.project = Some(p);
    }
    let (hits, truth_facts, timings) = gw.search_full(req).await?;
    let mut payload = json!({
        "hits": hits,
        "count": hits.len(),
        "truth_facts": truth_facts,
    });
    if let Some(obj) = payload.as_object_mut() {
        if let Some(route) = timings.route {
            obj.insert("route".to_string(), Value::String(route));
        }
        if let Some(hint) = timings.routing_hint {
            obj.insert("routing_hint".to_string(), Value::String(hint));
        }
    }
    Ok(Json(payload).into_response())
}

async fn count_exact(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Json(mut req): Json<crate::db::count::CountExactRequest>,
) -> Result<Response, GatewayError> {
    if let Some(p) = explicit_route_project(&headers, scoped.as_ref())? {
        req.project = Some(p);
    }
    let resp = gw.count_exact(req).await?;
    Ok(Json(resp).into_response())
}

async fn count_semantic(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Json(mut req): Json<crate::count_semantic::CountSemanticRequest>,
) -> Result<Response, GatewayError> {
    if let Some(p) = explicit_route_project(&headers, scoped.as_ref())? {
        req.project = Some(p);
    }
    let resp = gw.count_semantic(req).await?;
    Ok(Json(resp).into_response())
}

async fn recall(
    State(gw): State<Gateway>,
    Path(mem_id): Path<String>,
) -> Result<Response, GatewayError> {
    match gw.recall(&mem_id).await? {
        Some(block) => {
            crate::db::session_events::record_event_best_effort(
                &gw.pool,
                &crate::db::session_events::NewSessionEvent {
                    project: &block.project,
                    session_id: block.session_id,
                    turn_idx: None,
                    block_id: &block.mem_id,
                    event_kind: "mcp_recall",
                    tool_name: "http_recall",
                    target_ref: &block.path,
                    error_sig: "",
                    outcome: "ok",
                },
            )
            .await;
            Ok(Json(block).into_response())
        }
        None => Err(GatewayError::NotFound(format!("memory block {mem_id}"))),
    }
}

#[derive(Debug, Deserialize)]
struct TruthQuery {
    subject: Option<String>,
    predicate: Option<String>,
    project: Option<String>,
    status: Option<String>,
    limit: Option<i64>,
    #[serde(default)]
    include_revoked: bool,
}

async fn truth_get(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Query(q): Query<TruthQuery>,
) -> Result<Response, GatewayError> {
    let project_opt = explicit_route_project(&headers, scoped.as_ref())?.or(q.project);
    let statuses = q.status.as_ref().map(|status| {
        status
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>()
    });
    let wants_superseded = statuses.as_ref().is_some_and(|st| {
        st.iter()
            .any(|s| s.trim().eq_ignore_ascii_case("SUPERSEDED"))
    });
    let effective_include_revoked = q.include_revoked || wants_superseded;

    // Subject-scoped lookups keep the original `TruthAnswer` contract; a bare
    // ledger listing (what the UI needs) returns the rows themselves.
    if let Some(subject) = q.subject.as_deref() {
        let mut answer: TruthAnswer = gw
            .truth_with_options(
                project_opt,
                subject,
                q.predicate.as_deref(),
                effective_include_revoked,
            )
            .await?;
        if let Some(ref st_list) = statuses {
            let matches_st = |f: &crate::db::models::TruthFact| {
                st_list.iter().any(|s| {
                    f.adjudication_state.eq_ignore_ascii_case(s)
                        || f.truth_status.eq_ignore_ascii_case(s)
                })
            };
            answer.current = answer.current.filter(matches_st);
            answer.stale_fact = answer.stale_fact.filter(matches_st);
            answer.history.retain(matches_st);
            answer.contested.retain(matches_st);
        }
        return Ok(Json(answer).into_response());
    }

    let project = match project_opt {
        Some(p) if !p.trim().is_empty() => p,
        _ => gw.active_default_project().await,
    };
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let facts = introspect::list_truth_with_options(
        &gw.pool,
        &project,
        None,
        statuses.as_deref(),
        limit,
        effective_include_revoked,
    )
    .await?;
    Ok(Json(json!({ "project": project, "facts": facts })).into_response())
}

#[derive(Debug, Deserialize)]
struct ReportFactBody {
    subject: String,
    predicate: String,
    value: Value,
    project: Option<String>,
    truth_status: Option<String>,
    #[serde(default)]
    depends_on_paths: Vec<String>,
    evidence_type: Option<String>,
    evidence_ref: Option<String>,
    author_agent: Option<String>,
    author_model: Option<String>,
    session_id: Option<Uuid>,
    confidence: Option<f32>,
}

async fn truth_report(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Json(body): Json<ReportFactBody>,
) -> Result<Response, GatewayError> {
    let route_proj = explicit_route_project(&headers, scoped.as_ref())?;
    let header_agent = header(&headers, "x-sfoltire-agent");
    let header_model = header(&headers, "x-sfoltire-model");
    let fact = NewFact {
        project: match route_proj.or(body.project) {
            Some(p) if !p.trim().is_empty() => p,
            _ => gw.active_default_project().await,
        },
        subject: body.subject,
        predicate: body.predicate,
        value_json: body.value,
        truth_status: body.truth_status.unwrap_or_else(|| "CLAIMED".to_string()),
        depends_on_paths: body.depends_on_paths,
        evidence_type: body.evidence_type.unwrap_or_else(|| "manual".to_string()),
        evidence_ref: body.evidence_ref.unwrap_or_default(),
        author_agent: body.author_agent.or(header_agent).unwrap_or_default(),
        author_model: body.author_model.or(header_model).unwrap_or_default(),
        session_id: body.session_id,
        confidence: body.confidence.unwrap_or(1.0),
    };
    let stored = gw.report_fact(fact).await?;
    let hint = crate::db::truth::claimed_prose_next_step_hint(
        &stored.truth_status,
        &stored.evidence_ref,
        stored.id,
    );
    let mut payload = serde_json::to_value(&stored)?;
    if let (Some(h), Some(obj)) = (hint, payload.as_object_mut()) {
        obj.insert("next_step_hint".to_string(), Value::String(h));
    }
    Ok((StatusCode::CREATED, Json(payload)).into_response())
}

async fn truth_adjudicate(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Json(mut body): Json<crate::db::truth::TruthAdjudicateRequest>,
) -> Result<Response, GatewayError> {
    if let Some(route_proj) = explicit_route_project(&headers, scoped.as_ref())? {
        body.project = Some(route_proj);
    }
    if body.author_agent.as_deref().unwrap_or("").is_empty() {
        body.author_agent = header(&headers, "x-sfoltire-agent");
    }
    if body.author_model.as_deref().unwrap_or("").is_empty() {
        body.author_model = header(&headers, "x-sfoltire-model");
    }
    let resp = gw.truth_adjudicate(body).await?;
    Ok(Json(resp).into_response())
}

#[derive(Debug, Default, Deserialize)]
struct TruthDeleteQuery {
    actor: Option<String>,
    reason: Option<String>,
    #[serde(default)]
    force: bool,
}

async fn truth_detail_get(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Path(id): Path<i64>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, GatewayError> {
    let project_opt = explicit_route_project(&headers, scoped.as_ref())?
        .or_else(|| params.get("project").cloned())
        .filter(|s| !s.trim().is_empty());
    let detail = gw.truth_fact_detail(project_opt, id).await?;
    Ok(Json(detail).into_response())
}

async fn truth_delete(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Path(id): Path<i64>,
    Query(q): Query<TruthDeleteQuery>,
) -> Result<Response, GatewayError> {
    let project_opt = explicit_route_project(&headers, scoped.as_ref())?;
    let actor = q.actor.as_deref().unwrap_or("web-ui");
    let reason = q.reason.as_deref().unwrap_or("manual_revoke");
    let revoked = crate::db::truth::revoke_truth_fact_audited(
        &gw.pool,
        project_opt.as_deref(),
        id,
        actor,
        reason,
        q.force,
    )
    .await?;
    Ok(Json(json!({
        "revoked": true,
        "id": revoked.id,
        "revoked_by": revoked.revoked_by,
        "revoked_reason": revoked.revoked_reason,
    }))
    .into_response())
}

async fn blackboard_get(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Response, GatewayError> {
    let project = explicit_route_project(&headers, scoped.as_ref())?
        .or_else(|| params.get("project").cloned());
    let stats = gw.blackboard_stats(project).await?;
    Ok(Json(stats).into_response())
}

#[derive(Debug, Deserialize)]
struct IndexBody {
    root: String,
    project: Option<String>,
    #[serde(default)]
    include_research_docs: bool,
    #[serde(default)]
    embed: bool,
    #[serde(default)]
    prune: bool,
}

#[derive(Debug, Serialize)]
struct IndexResponse {
    files: usize,
    symbols: usize,
    blocks: usize,
    edges: usize,
    embedded: usize,
    skipped: usize,
    bytes: u64,
    elapsed_ms: u128,
}

async fn index_project(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    Json(body): Json<IndexBody>,
) -> Result<Response, GatewayError> {
    let route_proj = explicit_route_project(&headers, scoped.as_ref())?;
    let project = match route_proj.or(body.project) {
        Some(p) if !p.trim().is_empty() => p,
        _ => gw.active_default_project().await,
    };
    gw.ensure_index_root_allowed(&body.root)?;
    let mut req = crate::indexer::IndexRequest::new(body.root, project);
    req.include_research_docs = body.include_research_docs;
    req.embed = body.embed;
    req.prune = body.prune;
    let report = crate::indexer::index_project(&gw, &req).await?;
    Ok(Json(IndexResponse {
        files: report.files,
        symbols: report.symbols,
        blocks: report.blocks,
        edges: report.edges,
        embedded: report.embedded,
        skipped: report.skipped,
        bytes: report.bytes,
        elapsed_ms: report.elapsed_ms,
    })
    .into_response())
}

// ── Streamable HTTP MCP (/mcp and /p/<slug>/mcp) ────────────────────────────

const MCP_SESSION_HEADER: &str = "mcp-session-id";

fn explicit_mcp_project(
    headers: &HeaderMap,
    scoped: Option<&Extension<ScopedProject>>,
) -> Result<Option<String>, GatewayError> {
    if let (Some(Extension(ScopedProject(path_slug))), Some(header_slug)) =
        (scoped, header(headers, "x-sfoltire-project"))
    {
        validate_project_slug(&header_slug).map_err(GatewayError::bad_request)?;
        if path_slug != &header_slug {
            return Err(GatewayError::bad_request(format!(
                "conflicting project slug between URL prefix /p/{path_slug}/mcp and X-Sfoltire-Project: {header_slug}"
            )));
        }
    }
    explicit_route_project(headers, scoped)
}

fn accept_wants_sse_only(headers: &HeaderMap) -> bool {
    let Some(accept) = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let lower = accept.to_ascii_lowercase();
    lower.contains("text/event-stream")
        && !lower.contains("application/json")
        && !lower.contains("*/*")
}

async fn mcp_http_post(
    State(gw): State<Gateway>,
    headers: HeaderMap,
    scoped: Option<Extension<ScopedProject>>,
    body: axum::body::Bytes,
) -> Result<Response, GatewayError> {
    let project = explicit_mcp_project(&headers, scoped.as_ref())?;
    let incoming_session = header(&headers, MCP_SESSION_HEADER);
    let wants_sse = accept_wants_sse_only(&headers);

    let mcp = crate::mcp_server::SfoltireMcp::with_scoped_project(gw, project);
    let outcome = mcp.handle_http_payload(&body).await;

    let resp = match outcome {
        crate::mcp_server::McpHttpOutcome::Accepted => {
            let mut r = StatusCode::ACCEPTED.into_response();
            if let Some(sid) = incoming_session {
                if let Ok(val) = axum::http::HeaderValue::from_str(&sid) {
                    r.headers_mut().insert(MCP_SESSION_HEADER, val);
                }
            }
            return Ok(r);
        }
        crate::mcp_server::McpHttpOutcome::Response {
            body: payload,
            is_initialize,
        } => {
            let session_id = if is_initialize {
                Some(Uuid::new_v4().to_string())
            } else {
                incoming_session
            };
            let mut r = if wants_sse {
                let data = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
                let sse_body = format!("event: message\ndata: {data}\n\n");
                (
                    StatusCode::OK,
                    [
                        (header::CONTENT_TYPE, "text/event-stream"),
                        (header::CACHE_CONTROL, "no-cache"),
                    ],
                    sse_body,
                )
                    .into_response()
            } else {
                (StatusCode::OK, Json(payload)).into_response()
            };
            if let Some(sid) = session_id {
                if let Ok(val) = axum::http::HeaderValue::from_str(&sid) {
                    r.headers_mut().insert(MCP_SESSION_HEADER, val);
                }
            }
            r
        }
    };
    Ok(resp)
}

async fn mcp_http_get() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "POST, DELETE")],
    )
        .into_response()
}

async fn mcp_http_delete() -> Response {
    StatusCode::NO_CONTENT.into_response()
}

#[allow(dead_code)]
fn empty_usage() -> UsageReport {
    UsageReport::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_chunk_clean_stream_is_passthrough() {
        let mut tel = SseTelemetry::new();
        let wire = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        tel.feed(wire.as_bytes());
        let mut pending = Vec::new();
        let (out, intercepted, held) =
            split_blank_length_sse(&mut pending, wire.as_bytes(), false, false);
        assert!(!intercepted && held.is_empty());
        let merged = prepend_missing_finish(out, &mut tel, "qwen4");
        assert_eq!(merged, wire.as_bytes());
        assert_eq!(
            String::from_utf8_lossy(&merged).matches("[DONE]").count(),
            1
        );
    }

    #[test]
    fn split_done_without_finish_gets_terminator_before_it() {
        let mut tel = SseTelemetry::new();
        let first = b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\ndata: [DON";
        let second = b"E]\n\n";
        tel.feed(first);
        tel.feed(second);

        let mut pending = Vec::new();
        let (out1, _, _) = split_blank_length_sse(&mut pending, first, false, false);
        let (out2, _, _) = split_blank_length_sse(&mut pending, second, false, false);
        assert!(pending.is_empty());
        let mut wire = out1;
        wire.extend_from_slice(&out2);
        let merged = prepend_missing_finish(wire, &mut tel, "qwen4");
        let text = String::from_utf8(merged).unwrap();
        let finish = text
            .find("\"finish_reason\":\"length\"")
            .expect("no terminator");
        let done = text.find("data: [DONE]").expect("no [DONE]");
        assert!(finish < done, "terminator must precede [DONE]: {text}");
        assert_eq!(text.matches("[DONE]").count(), 1);
        assert_eq!(text.matches("\"finish_reason\"").count(), 1);
    }

    #[test]
    fn validate_project_slug_accepts_safe_slugs_and_rejects_traversal() {
        for ok in ["sfoltire", "bench_test4_v2", "demo2-snowglobe", "v0.2.0"] {
            assert_eq!(validate_project_slug(ok), Ok(ok), "should accept {ok:?}");
        }
        let too_long = "x".repeat(129);
        for bad in [
            "",
            ".",
            "..",
            "a..b",
            "../etc",
            "%2e%2e",
            "foo%2fbar",
            "foo%2Fbar",
            "*",
            "a/b",
            "foo bar",
            "foo\\bar",
            too_long.as_str(),
        ] {
            assert!(validate_project_slug(bad).is_err(), "should reject {bad:?}");
        }
    }

    #[test]
    fn resolve_docker_container_name_handles_env_hostname_and_non_docker() {
        assert_eq!(
            resolve_docker_container_name(false, Some("custom"), Some("deadbeef1234")),
            None
        );
        assert_eq!(
            resolve_docker_container_name(true, Some("  my-sfoltire  "), Some("deadbeef1234")),
            Some("my-sfoltire".to_string())
        );
        assert_eq!(
            resolve_docker_container_name(true, Some("   "), Some("deadbeef1234")),
            Some("deadbeef1234".to_string())
        );
        assert_eq!(
            resolve_docker_container_name(true, None, Some("  ")),
            Some("sfoltire".to_string())
        );
        assert_eq!(
            resolve_docker_container_name(true, None, None),
            Some("sfoltire".to_string())
        );
    }
}
