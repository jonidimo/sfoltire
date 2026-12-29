//! MCP server (stdio) exposing the memory system and multi-agent Blackboard to
//! agent runtimes (`OpenCode`, `Pi` / `codemode`, `Hermes`, `Claude Code`, etc.).
//!
//! Seven focused tools (+ `upsert_project`), engineered for minimum token overhead:
//!
//! | tool | purpose |
//! |---|---|
//! | `recall_memory` | expand 1 or comma-separated `mem:id` blocks (full or surgical `grep`/line slice) |
//! | `search_hybrid` | 4-leg hybrid retrieval (FTS english+simple + trigram + dense vector + PPR + Truth Ledger) |
//! | `truth_query` | query Blackboard by `subject` or list active project ledger (`subject` optional / `"*"`, `status` filter) |
//! | `report_fact` | write `CLAIMED` / `VERIFIED_TRUE` / `FALSIFIED` / `pin` to the Blackboard |
//! | `list_projects` | list Knowledge Bases with block/embedding/edge/truth counters |
//! | `blackboard_stats` | multi-agent Blackboard telemetry & cross-agent verification metrics |
//! | `code_inspect` | AST `symbol` source, `neighbors` call/inherit graph, `outline`, or `similar` code |
//!
//! Design choices for token efficiency:
//! * Returns `CallToolResult::success(vec![ContentBlock::text(...)])` rather than
//!   `rmcp::Json<T>`: suppresses ~2,350 tokens of redundant `outputSchema` in
//!   `tools/list` and avoids serialising every tool response twice
//!   (`content[0].text` + `structuredContent`).
//! * Strips redundant JSON-Schema noise (`$schema`, `"default": null`, Rust-only
//!   `uint`/`float` format tags) from `inputSchema` while preserving full client
//!   validator compatibility (both omitted keys and explicit `null`).
//! * Declares MCP `ToolAnnotations` (`readOnlyHint`, `destructiveHint`,
//!   `idempotentHint`, `openWorldHint`) so harnesses auto-approve read calls.
//! * Deduplicates AST chunk summaries, omits empty/default fields, rounds RRF
//!   floats to 4 decimals, and caps wildcard `truth_query` previews so large
//!   stored JSON values never flood cold-start context.

use std::collections::BTreeSet;
use std::sync::Arc;

use chrono::SecondsFormat;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, ServerCapabilities, ServerConfig};
use rmcp::{schemars, tool, tool_handler, tool_router, ErrorData, ServerHandler};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::db::introspect;
use crate::db::models::{NewFact, SearchHit, TruthFact};
use crate::service::SearchRequest;
use crate::Gateway;

/// Cap applied to each fact's `value` in wildcard (`subject="*"`/omitted)
/// ledger listings unless `full=true`, preventing multi-KB JSON blobs from
/// flooding cold-start context. Specific `subject` queries always return the
/// full un-truncated `value`.
const WILDCARD_FACT_VALUE_MAX_CHARS: usize = 180;

/// Maximum blocks recalled in a single comma-separated `recall_memory` batch.
const MAX_BATCH_RECALL_IDS: usize = 25;

#[derive(Clone)]
pub struct SfoltireMcp {
    gateway: Gateway,
    tool_router: ToolRouter<Self>,
    scoped_project: Option<String>,
}

/// Outcome of handling an HTTP `POST /mcp` JSON-RPC payload.
#[derive(Debug)]
pub enum McpHttpOutcome {
    /// Body contained only JSON-RPC notifications or client responses (`202 Accepted`).
    Accepted,
    /// Single JSON-RPC response object or batch response array.
    Response { body: Value, is_initialize: bool },
}

const SUPPORTED_MCP_PROTOCOLS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_MCP_PROTOCOL: &str = "2025-03-26";

pub fn negotiate_protocol_version(requested: Option<&str>) -> &'static str {
    if let Some(req) = requested.map(str::trim) {
        for &supported in SUPPORTED_MCP_PROTOCOLS {
            if req == supported {
                return supported;
            }
        }
    }
    DEFAULT_MCP_PROTOCOL
}

fn jsonrpc_error(id: Value, code: i32, message: impl Into<String>, data: Option<Value>) -> Value {
    let mut err = serde_json::Map::new();
    err.insert("code".to_string(), Value::from(code));
    err.insert("message".to_string(), Value::String(message.into()));
    if let Some(d) = data {
        err.insert("data".to_string(), d);
    }
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": Value::Object(err),
    })
}

fn jsonrpc_result(id: Value, result: Value) -> Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

impl SfoltireMcp {
    pub fn new(gateway: Gateway) -> Self {
        Self::with_scoped_project(gateway, None)
    }

    pub fn with_scoped_project(gateway: Gateway, scoped_project: Option<String>) -> Self {
        let mut tool_router = Self::tool_router();
        for route in tool_router.map.values_mut() {
            compact_input_schema(&mut route.attr.input_schema);
        }
        let scoped_project = scoped_project
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            gateway,
            tool_router,
            scoped_project,
        }
    }

    fn resolve_project_opt(&self, explicit: Option<String>) -> Option<String> {
        match explicit {
            Some(p) if !p.trim().is_empty() => Some(p),
            _ => self.scoped_project.clone(),
        }
    }

    async fn resolve_effective_project(&self, explicit: Option<String>) -> String {
        match self.resolve_project_opt(explicit) {
            Some(p) => p,
            None => self.gateway.active_default_project().await,
        }
    }

    async fn run_instrumented<F>(
        &self,
        tool_name: &str,
        explicit_project: Option<&str>,
        fut: F,
    ) -> Result<CallToolResult, ErrorData>
    where
        F: std::future::Future<Output = Result<CallToolResult, ErrorData>>,
    {
        self.gateway.activity.record_mcp_call();
        let effective_project = match explicit_project.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => p.to_string(),
            None => match &self.scoped_project {
                Some(p) => p.clone(),
                None => self.gateway.active_default_project().await,
            },
        };
        let guard = self.gateway.activity.begin_job(
            effective_project,
            format!("mcp:{tool_name}"),
            "running",
            1,
        );
        let res = fut.await;
        match &res {
            Ok(call_res) => {
                let is_err = call_res.is_error.unwrap_or(false);
                let summary = if is_err {
                    format!("{tool_name} returned error result")
                } else {
                    format!("{tool_name} ok")
                };
                guard.finish(!is_err, 1, Some(summary));
            }
            Err(err) => {
                guard.finish(false, 1, Some(format!("{tool_name}: {}", err.message)));
            }
        }
        res
    }

    /// Handle a Streamable HTTP `POST /mcp` JSON-RPC 2.0 body (single object or batch).
    pub async fn handle_http_payload(&self, raw_body: &[u8]) -> McpHttpOutcome {
        let parsed: Value = match serde_json::from_slice(raw_body) {
            Ok(v) => v,
            Err(e) => {
                return McpHttpOutcome::Response {
                    body: jsonrpc_error(Value::Null, -32700, format!("Parse error: {e}"), None),
                    is_initialize: false,
                };
            }
        };

        match parsed {
            Value::Object(obj) => {
                let is_init_req = obj.get("method").and_then(Value::as_str) == Some("initialize");
                match self.handle_jsonrpc_object(obj).await {
                    Some(resp) => {
                        let is_initialize = is_init_req && resp.get("error").is_none();
                        McpHttpOutcome::Response {
                            body: resp,
                            is_initialize,
                        }
                    }
                    None => McpHttpOutcome::Accepted,
                }
            }
            Value::Array(items) => {
                if items.is_empty() {
                    return McpHttpOutcome::Response {
                        body: jsonrpc_error(
                            Value::Null,
                            -32600,
                            "Invalid Request: empty JSON-RPC batch",
                            None,
                        ),
                        is_initialize: false,
                    };
                }
                let mut responses = Vec::with_capacity(items.len());
                let mut any_init = false;
                for item in items {
                    match item {
                        Value::Object(obj) => {
                            let is_init_req =
                                obj.get("method").and_then(Value::as_str) == Some("initialize");
                            if let Some(resp) = self.handle_jsonrpc_object(obj).await {
                                if is_init_req && resp.get("error").is_none() {
                                    any_init = true;
                                }
                                responses.push(resp);
                            }
                        }
                        _ => {
                            responses.push(jsonrpc_error(
                                Value::Null,
                                -32600,
                                "Invalid Request: batch element must be a JSON object",
                                None,
                            ));
                        }
                    }
                }
                if responses.is_empty() {
                    McpHttpOutcome::Accepted
                } else {
                    McpHttpOutcome::Response {
                        body: Value::Array(responses),
                        is_initialize: any_init,
                    }
                }
            }
            _ => McpHttpOutcome::Response {
                body: jsonrpc_error(
                    Value::Null,
                    -32600,
                    "Invalid Request: expected JSON-RPC object or batch array",
                    None,
                ),
                is_initialize: false,
            },
        }
    }

    async fn handle_jsonrpc_object(
        &self,
        mut obj: serde_json::Map<String, Value>,
    ) -> Option<Value> {
        let id_opt = obj.remove("id");
        let method_val = obj.remove("method");

        // Client-to-server JSON-RPC response (no `method`, has `result` or `error`)
        if method_val.is_none() && (obj.contains_key("result") || obj.contains_key("error")) {
            return None;
        }

        let jsonrpc_ok = obj
            .get("jsonrpc")
            .and_then(Value::as_str)
            .is_some_and(|v| v == "2.0");

        let method = match method_val {
            Some(Value::String(m)) if !m.is_empty() => m,
            _ => {
                let id = id_opt.unwrap_or(Value::Null);
                return Some(jsonrpc_error(
                    id,
                    -32600,
                    "Invalid Request: missing or invalid 'method'",
                    None,
                ));
            }
        };

        // Any JSON-RPC notification (no `id` field) produces no response object.
        let id = id_opt?;

        if !jsonrpc_ok {
            return Some(jsonrpc_error(
                id,
                -32600,
                "Invalid Request: 'jsonrpc' must be \"2.0\"",
                None,
            ));
        }

        let params = obj.remove("params").unwrap_or(Value::Null);

        match method.as_str() {
            "initialize" => {
                let requested = params
                    .as_object()
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(Value::as_str);
                let protocol_version = negotiate_protocol_version(requested);
                let info = self.get_info();
                let mut result = serde_json::json!({
                    "protocolVersion": protocol_version,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": "sfoltire",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                });
                if let Some(instructions) = info.instructions {
                    if let Some(map) = result.as_object_mut() {
                        map.insert("instructions".to_string(), Value::String(instructions));
                    }
                }
                Some(jsonrpc_result(id, result))
            }
            "ping" => Some(jsonrpc_result(id, serde_json::json!({}))),
            "tools/list" => {
                let tools = self.tool_router.list_all();
                Some(jsonrpc_result(id, serde_json::json!({ "tools": tools })))
            }
            "tools/call" => Some(self.handle_tools_call(id, params).await),
            other => Some(jsonrpc_error(
                id,
                -32601,
                format!("Method not found: {other}"),
                None,
            )),
        }
    }

    async fn handle_tools_call(&self, id: Value, params: Value) -> Value {
        let Some(mut map) = params.as_object().cloned() else {
            return jsonrpc_error(
                id,
                -32602,
                "Invalid params: tools/call expects an object with 'name'",
                None,
            );
        };
        let Some(name) = map
            .remove("name")
            .and_then(|v| v.as_str().map(str::to_string))
            .filter(|s| !s.is_empty())
        else {
            return jsonrpc_error(id, -32602, "Invalid params: missing tool 'name'", None);
        };
        let args = match map.remove("arguments") {
            None | Some(Value::Null) => Value::Object(serde_json::Map::new()),
            Some(v @ Value::Object(_)) => v,
            Some(_) => {
                return jsonrpc_error(
                    id,
                    -32602,
                    "Invalid params: 'arguments' must be a JSON object",
                    None,
                );
            }
        };

        let call_res = match name.as_str() {
            "recall_memory" => match serde_json::from_value::<RecallInput>(args) {
                Ok(input) => self.recall_memory(Parameters(input)).await,
                Err(e) => Err(ErrorData::invalid_params(
                    format!("invalid arguments for recall_memory: {e}"),
                    None,
                )),
            },
            "search_hybrid" => match serde_json::from_value::<SearchInput>(args) {
                Ok(input) => self.search_hybrid(Parameters(input)).await,
                Err(e) => Err(ErrorData::invalid_params(
                    format!("invalid arguments for search_hybrid: {e}"),
                    None,
                )),
            },
            "truth_query" => match serde_json::from_value::<TruthQueryInput>(args) {
                Ok(input) => self.truth_query(Parameters(input)).await,
                Err(e) => Err(ErrorData::invalid_params(
                    format!("invalid arguments for truth_query: {e}"),
                    None,
                )),
            },
            "report_fact" => match serde_json::from_value::<ReportFactInput>(args) {
                Ok(input) => self.report_fact(Parameters(input)).await,
                Err(e) => Err(ErrorData::invalid_params(
                    format!("invalid arguments for report_fact: {e}"),
                    None,
                )),
            },
            "truth_adjudicate" => match serde_json::from_value::<TruthAdjudicateInput>(args) {
                Ok(input) => self.truth_adjudicate(Parameters(input)).await,
                Err(e) => Err(ErrorData::invalid_params(
                    format!("invalid arguments for truth_adjudicate: {e}"),
                    None,
                )),
            },
            "list_projects" => self.list_projects().await,
            "blackboard_stats" => match serde_json::from_value::<BlackboardInput>(args) {
                Ok(input) => self.blackboard_stats(Parameters(input)).await,
                Err(e) => Err(ErrorData::invalid_params(
                    format!("invalid arguments for blackboard_stats: {e}"),
                    None,
                )),
            },
            "upsert_project" => {
                let mut args = args;
                if let (Some(slug), Some(obj)) = (&self.scoped_project, args.as_object_mut()) {
                    let missing_or_empty = match obj.get("project") {
                        None | Some(Value::Null) => true,
                        Some(Value::String(s)) => s.trim().is_empty(),
                        _ => false,
                    };
                    if missing_or_empty {
                        obj.insert("project".to_string(), Value::String(slug.clone()));
                    }
                }
                match serde_json::from_value::<UpsertProjectMcpInput>(args) {
                    Ok(input) => self.upsert_project(Parameters(input)).await,
                    Err(e) => Err(ErrorData::invalid_params(
                        format!("invalid arguments for upsert_project: {e}"),
                        None,
                    )),
                }
            }
            "count_exact" => match serde_json::from_value::<CountExactInput>(args) {
                Ok(input) => self.count_exact(Parameters(input)).await,
                Err(e) => Err(ErrorData::invalid_params(
                    format!("invalid arguments for count_exact: {e}"),
                    None,
                )),
            },
            "count_semantic" => match serde_json::from_value::<CountSemanticInput>(args) {
                Ok(input) => self.count_semantic(Parameters(input)).await,
                Err(e) => Err(ErrorData::invalid_params(
                    format!("invalid arguments for count_semantic: {e}"),
                    None,
                )),
            },
            "code_inspect" => match serde_json::from_value::<CodeInspectInput>(args) {
                Ok(input) => self.code_inspect(Parameters(input)).await,
                Err(e) => Err(ErrorData::invalid_params(
                    format!("invalid arguments for code_inspect: {e}"),
                    None,
                )),
            },
            unknown => {
                return jsonrpc_error(id, -32601, format!("Unknown tool: {unknown}"), None);
            }
        };

        match call_res {
            Ok(result) => match serde_json::to_value(&result) {
                Ok(val) => jsonrpc_result(id, val),
                Err(e) => jsonrpc_error(
                    id,
                    -32603,
                    format!("failed to serialize CallToolResult: {e}"),
                    None,
                ),
            },
            Err(err) => jsonrpc_error(id, err.code.0, err.message.into_owned(), err.data),
        }
    }
}

/// Strip `schemars` boilerplate (`$schema`, `"default": null`, Rust `uint`/`float`
/// format hints) from an MCP `inputSchema` without altering accepted JSON types.
pub fn compact_input_schema(schema: &mut Arc<JsonObject>) {
    let obj = Arc::make_mut(schema);
    obj.remove("$schema");
    if obj
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
    {
        obj.remove("required");
    }
    if let Some(Value::Object(props)) = obj.get_mut("properties") {
        for prop in props.values_mut() {
            if let Value::Object(p) = prop {
                if p.get("default").is_some_and(Value::is_null) {
                    p.remove("default");
                }
                if p.get("format").and_then(Value::as_str).is_some_and(|fmt| {
                    matches!(fmt, "uint" | "uint32" | "uint64" | "float" | "double")
                }) {
                    p.remove("format");
                    if p.get("minimum").and_then(Value::as_i64) == Some(0) {
                        p.remove("minimum");
                    }
                }
            }
        }
    }
}

fn internal(e: crate::GatewayError) -> ErrorData {
    match e {
        crate::GatewayError::BadRequest(msg) => ErrorData::invalid_params(msg, None),
        other => ErrorData::internal_error(other.to_string(), None),
    }
}

fn json_result<T: Serialize>(payload: &T) -> Result<CallToolResult, ErrorData> {
    let text = serde_json::to_string(payload)
        .map_err(|e| ErrorData::internal_error(format!("json serialize failed: {e}"), None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn round4_opt(v: Option<f64>) -> Option<f64> {
    v.map(round4)
}

fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

fn is_one_f32(v: &f32) -> bool {
    (*v - 1.0).abs() < f32::EPSILON
}

fn is_default_evidence_type(s: &str) -> bool {
    s.is_empty() || s == "mcp"
}

/// Normalize `mem:1a2b...` so callers passing bare 16-hex ids still succeed.
pub fn normalize_mem_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("mem:") || trimmed.starts_with("code:") {
        trimmed.to_string()
    } else if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        format!("mem:{trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// Parse one or more comma/whitespace-separated `mem_id` tokens, preserving
/// order and deduplicating up to `MAX_BATCH_RECALL_IDS`.
pub fn parse_mem_ids(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split([',', ' ', '\n', '\t']) {
        let norm = normalize_mem_id(part);
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
            if out.len() >= MAX_BATCH_RECALL_IDS {
                break;
            }
        }
    }
    out
}

/// Compact large JSON values in wildcard ledger listings so cold-start
/// `truth_query({})` calls stay concise.
pub fn compact_fact_value(val: &Value, max_chars: usize) -> Value {
    let Ok(serialized) = serde_json::to_string(val) else {
        return val.clone();
    };
    if serialized.chars().count() <= max_chars {
        return val.clone();
    }
    let head = sfoltire_core::truncate_chars(&serialized, max_chars);
    Value::String(format!(
        "{head}… (+{}c)",
        serialized.len().saturating_sub(head.len())
    ))
}

/// Apply surgical `grep`, 1-based `[line_start, line_end]`, and `max_chars`
/// slicing to a recalled block so agents can inspect specific lines without
/// pulling tens of kilobytes back into context.
pub fn slice_recalled_content(
    raw: &str,
    block_line_start: i32,
    line_start: Option<usize>,
    line_end: Option<usize>,
    grep: Option<&str>,
    max_chars: Option<usize>,
) -> (String, usize, usize, bool) {
    let all_lines: Vec<&str> = raw.lines().collect();
    let total_lines = all_lines.len();
    let total_chars = raw.len();
    let base_line = block_line_start.max(1) as usize;

    let needle = grep.map(str::trim).filter(|s| !s.is_empty());
    let has_range = line_start.is_some() || line_end.is_some();

    let (mut selected, mut truncated) = if !has_range && needle.is_none() {
        (raw.to_string(), false)
    } else {
        let lo_line = line_start.unwrap_or(base_line).max(base_line);
        let hi_line = line_end.unwrap_or(usize::MAX).max(lo_line);
        let start_idx = lo_line.saturating_sub(base_line).min(total_lines);
        let end_idx = if hi_line == usize::MAX {
            total_lines
        } else {
            (hi_line.saturating_sub(base_line) + 1).min(total_lines)
        };

        if let Some(pat) = needle {
            let pat_low = pat.to_ascii_lowercase();
            let mut keep_indices = BTreeSet::new();
            for (idx, line) in all_lines.iter().enumerate().take(end_idx).skip(start_idx) {
                if line.to_ascii_lowercase().contains(&pat_low) {
                    let ctx_lo = idx.saturating_sub(2).max(start_idx);
                    let ctx_hi = (idx + 2).min(end_idx.saturating_sub(1));
                    for c in ctx_lo..=ctx_hi {
                        keep_indices.insert(c);
                    }
                }
            }
            let is_partial = keep_indices.len() < total_lines;
            let mut buf = String::new();
            let mut prev: Option<usize> = None;
            for idx in keep_indices {
                if let Some(p) = prev {
                    if idx > p + 1 {
                        buf.push_str("...\n");
                    }
                }
                let lineno = base_line + idx;
                buf.push_str(&format!("L{lineno}: {}\n", all_lines[idx]));
                prev = Some(idx);
            }
            if buf.ends_with('\n') {
                buf.pop();
            }
            (buf, is_partial)
        } else {
            let mut buf = String::new();
            for (offset, line) in all_lines[start_idx..end_idx].iter().enumerate() {
                if offset > 0 {
                    buf.push('\n');
                }
                let lineno = base_line + start_idx + offset;
                buf.push_str(&format!("L{lineno}: {line}"));
            }
            (buf, (end_idx - start_idx) < total_lines)
        }
    };

    if let Some(cap) = max_chars.filter(|&c| c > 0) {
        if selected.len() > cap {
            selected = format!("{}…", sfoltire_core::truncate_chars(&selected, cap));
            truncated = true;
        }
    }

    (selected, total_lines, total_chars, truncated)
}

// ── tool inputs (kept concise for minimal inputSchema tokens) ───────────────

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct RecallInput {
    #[serde(alias = "id")]
    #[schemars(description = "Block id (or comma-separated ids, e.g. \"mem:a,mem:b\")")]
    pub mem_id: String,
    #[serde(default)]
    #[schemars(description = "Case-insensitive filter returning matches ±2 lines")]
    pub grep: Option<String>,
    #[serde(default)]
    #[schemars(description = "1-based start line")]
    pub line_start: Option<usize>,
    #[serde(default)]
    #[schemars(description = "1-based inclusive end line")]
    pub line_end: Option<usize>,
    #[serde(default)]
    #[schemars(description = "Max chars per block")]
    pub max_chars: Option<usize>,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct SearchInput {
    #[serde(default)]
    #[schemars(
        description = "Natural-language, symbol, or code query (may be empty if `regex` is set)"
    )]
    pub query: String,
    #[serde(default)]
    #[schemars(
        description = "KB slug or \"*\" for global cross-KB search (defaults to active KB)"
    )]
    pub project: Option<String>,
    #[serde(default)]
    #[schemars(description = "Max hits (1-50, default 8)")]
    pub top_k: Option<usize>,
    #[serde(default)]
    #[schemars(description = "Filter kinds: read, bash, think, prose, tool")]
    pub source_kinds: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = "Path prefix filter")]
    pub path_prefix: Option<String>,
    #[serde(default)]
    #[schemars(description = "Include graph PPR (default true)")]
    pub include_ppr: Option<bool>,
    #[serde(default)]
    #[schemars(
        description = "Default false (keeps read/tool/bash/prose/folded session blocks visible; `think` is omitted unless explicitly requested in `source_kinds`). Set true to hide all ephemeral session folds."
    )]
    pub exclude_session_folds: Option<bool>,
    #[serde(default)]
    #[schemars(
        description = "Up to 8 synonym/2-hop FTS expansion terms (separate 0.80x disjunctive leg)"
    )]
    pub expand_terms: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(
        description = "Validated linear-time regex pattern (<=256 chars, no backrefs/lookarounds)"
    )]
    pub regex: Option<String>,
    #[serde(default)]
    #[schemars(description = "Lower-bound ISO-8601 date (YYYY-MM-DD) or RFC3339 timestamp")]
    pub since: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CountExactInput {
    #[schemars(description = "Counting mode: literal, regex, events, or symbols")]
    pub mode: String,
    #[serde(default)]
    #[schemars(
        description = "Literal token or regex pattern (required for literal/regex; optional filter for events/symbols)"
    )]
    pub pattern: Option<String>,
    #[serde(default)]
    #[schemars(description = "KB slug or \"*\" (defaults to active KB)")]
    pub project: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Scope: canonical_corpus | session_blocks (literal/regex) or ast_symbols | code_edges | indexed_files (mode=symbols)"
    )]
    pub scope: Option<String>,
    #[serde(default)]
    #[schemars(description = "Optional session UUID filter")]
    pub session_id: Option<String>,
    #[serde(default)]
    #[schemars(description = "Filter kinds: read, bash, think, prose, tool")]
    pub source_kinds: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(description = "Path prefix filter")]
    pub path_prefix: Option<String>,
    #[serde(default)]
    #[schemars(description = "Lower-bound ISO-8601 date (YYYY-MM-DD) or RFC3339 timestamp")]
    pub since: Option<String>,
    #[serde(default)]
    #[schemars(description = "Filter event_kind in events mode")]
    pub event_kind: Option<String>,
    #[serde(default)]
    #[schemars(description = "Case-sensitive matching in literal mode (default false)")]
    pub case_sensitive: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CountSemanticInput {
    #[schemars(description = "Semantic predicate to verify across corpus chunks")]
    pub predicate: String,
    #[serde(default)]
    #[schemars(description = "KB slug or \"*\" (defaults to active KB)")]
    pub project: Option<String>,
    #[serde(default)]
    #[schemars(description = "Path prefix filter")]
    pub path_prefix: Option<String>,
    #[serde(default)]
    #[schemars(description = "Filter kinds: read, bash, think, prose, tool")]
    pub source_kinds: Option<Vec<String>>,
    #[serde(default)]
    #[schemars(
        description = "CSLS score floor below which chunks are discarded with 0 LLM calls (default 0.20)"
    )]
    pub tau_low: Option<f64>,
    #[serde(default)]
    #[schemars(description = "Max LLM micro-batch calls (default 16, hard cap 16)")]
    pub max_llm_calls: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct TruthQueryInput {
    #[serde(default)]
    #[schemars(description = "Subject entity/path; omit or \"*\" to list project facts")]
    pub subject: Option<String>,
    #[serde(default)]
    #[schemars(description = "Optional predicate filter")]
    pub predicate: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Filter status: VERIFIED_TRUE, CLAIMED, CONTESTED, CONSENSUS_SUPPORTED, STALE, FALSIFIED, SUPERSEDED, or \"*\""
    )]
    pub status: Option<String>,
    #[serde(default)]
    #[schemars(description = "Max facts in list mode (default 10, max 100)")]
    pub limit: Option<usize>,
    #[serde(default)]
    #[schemars(description = "Return full untruncated JSON values in list mode")]
    pub full: Option<bool>,
    #[serde(default)]
    #[schemars(
        description = "Include invalidated/revoked rows labeled with [REVOKED ...] (default false)"
    )]
    pub include_revoked: Option<bool>,
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ReportFactInput {
    pub subject: String,
    #[schemars(description = "Predicate (\"pin\" or \"live_*\" injects at prompt tail)")]
    pub predicate: String,
    #[schemars(description = "JSON value asserted")]
    pub value: Value,
    #[serde(default)]
    #[schemars(
        description = "CLAIMED (default), VERIFIED_TRUE (requires Rust-verified witness unless pin:*), or FALSIFIED"
    )]
    pub truth_status: Option<String>,
    #[serde(default)]
    #[schemars(description = "Files anchoring this fact; edits mark it STALE")]
    pub depends_on_paths: Option<Vec<String>>,
    #[serde(default)]
    pub evidence_type: Option<String>,
    #[serde(default)]
    #[schemars(description = "Command, test, or mem:id proving the fact")]
    pub evidence_ref: Option<String>,
    #[serde(default)]
    #[schemars(description = "Caller id (e.g. pi, opencode, hermes)")]
    pub author_agent: Option<String>,
    #[serde(default)]
    pub author_model: Option<String>,
    #[serde(default)]
    pub confidence: Option<f32>,
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct TruthAdjudicateInput {
    #[schemars(
        description = "Operation: dry_run | propose | challenge | dossier | verdict | witness"
    )]
    pub op: String,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub fact_id: Option<i64>,
    #[serde(default)]
    pub topic_cluster_id: Option<i64>,
    #[serde(default)]
    #[schemars(description = "Atomic proposition text (<=600 chars)")]
    pub proposition: Option<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub predicate: Option<String>,
    #[serde(default)]
    pub value: Option<Value>,
    #[serde(default)]
    #[schemars(description = "AFFIRMS or DENIES")]
    pub polarity: Option<String>,
    #[serde(default)]
    #[schemars(description = "Bounded conditional scope map (<=8 keys)")]
    pub scope: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default)]
    #[schemars(description = "For challenge: REFUTES | QUALIFIES_SCOPE | SUPPORTS")]
    pub stance: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Verified mem:<id>[#Lx-Ly|#json:/ptr[=expected]] or code:<id>[#Lx-Ly] citations (<=6)"
    )]
    pub citations: Option<Vec<String>>,
    #[serde(default)]
    pub falsifier: Option<String>,
    #[serde(default)]
    pub crux_cmd: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "For dry_run/witness: mem:<id>[#Lx-Ly|#json:/ptr[=expected]], code:<id>[#Lx-Ly], file:<path_or_suffix>[#Lx-Ly|#json:/ptr[=expected]], event:<event_id>, or count_exact:<mode>[@<scope>]:<pattern>:<expected>"
    )]
    pub witness_ref: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "For witness: explicit statement of why the verified witness entails the proposition"
    )]
    pub entailment_claim: Option<String>,
    #[serde(default, alias = "dossier_id")]
    pub dossier_token: Option<String>,
    #[serde(default)]
    #[schemars(description = "For verdict pass 1: SLOT_1 | SLOT_2 | SCOPE_SPLIT | INSUFFICIENT")]
    pub pass1_choice: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "For verdict pass 2 (swapped): SLOT_1 | SLOT_2 | SCOPE_SPLIT | INSUFFICIENT"
    )]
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

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct CodeInspectInput {
    #[schemars(description = "Inspection mode: symbol, neighbors, outline, or similar")]
    pub action: String,
    #[serde(default)]
    #[schemars(description = "Symbol name, mem:id, or file path")]
    pub target: Option<String>,
    #[serde(default)]
    #[schemars(description = "File path for outline or symbol disambiguation")]
    pub path: Option<String>,
    #[serde(default)]
    #[schemars(description = "KB slug or * (defaults to active KB)")]
    pub project: Option<String>,
    #[serde(default)]
    #[schemars(description = "Traversal hops for neighbors (1 or 2)")]
    pub depth: Option<u8>,
    #[serde(default)]
    #[schemars(description = "Edge direction for neighbors: out, in, or both")]
    pub direction: Option<String>,
    #[serde(default)]
    #[schemars(description = "Result cap (default 20 neighbors, 8 similar, 100 outline)")]
    pub top_k: Option<usize>,
    #[serde(default)]
    #[schemars(description = "Source character cap for symbol mode (default 12000)")]
    pub max_chars: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct BlackboardInput {
    #[serde(default)]
    pub project: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct McpDocInput {
    #[serde(default)]
    #[schemars(
        description = "Optional title (derived from path basename or 'untitled' if omitted)"
    )]
    pub title: Option<String>,
    pub content: String,
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct UpsertProjectMcpInput {
    #[schemars(description = "KB slug (e.g. \"demo2-snowglobe\")")]
    pub project: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    #[schemars(description = "code | docs | chat | mixed")]
    pub source_kind: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Workspace root directory; auto-routes proxy turns touching files under it"
    )]
    pub root_path: Option<String>,
    #[serde(default)]
    #[schemars(description = "Index root_path files now (requires allowed root)")]
    pub index_root: Option<bool>,
    #[serde(default)]
    #[schemars(
        description = "With index_root, also index Stata, R, LaTeX, SQL and Quarto files as text (default false)"
    )]
    pub include_research_docs: bool,
    #[serde(default)]
    #[schemars(description = "Inline docs to chunk, graph-link, and embed")]
    pub documents: Option<Vec<McpDocInput>>,
    #[serde(default)]
    #[schemars(description = "Run embeddings asynchronously in background (optional override)")]
    pub async_embed: Option<bool>,
    #[serde(default)]
    #[schemars(
        description = "Default false (avoids hijacking parallel sessions). Set true only to switch the global default KB for proxy + MCP."
    )]
    pub activate: Option<bool>,
}

// ── compact tool outputs (skip empty/null fields to save response tokens) ───

#[derive(Debug, Serialize)]
pub struct RecalledBlock {
    pub mem_id: String,
    pub project: String,
    pub source_kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub path: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub symbol: String,
    #[serde(skip_serializing_if = "is_zero_i32")]
    pub line_start: i32,
    #[serde(skip_serializing_if = "is_zero_i32")]
    pub line_end: i32,
    pub total_lines: usize,
    pub total_chars: usize,
    #[serde(skip_serializing_if = "is_false")]
    pub truncated: bool,
    pub content: String,
}

#[derive(Debug, Serialize)]
pub struct BatchRecallOutput {
    pub count: usize,
    pub blocks: Vec<RecalledBlock>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct Hit {
    pub mem_id: String,
    pub source_kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub path: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub symbol: String,
    #[serde(skip_serializing_if = "is_zero_i32")]
    pub line_start: i32,
    #[serde(skip_serializing_if = "is_zero_i32")]
    pub line_end: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunk_line_start: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunk_line_end: Option<i32>,
    pub score: f64,
    pub signals: SignalsOut,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truth_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truth_note: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
    pub excerpt: String,
}

#[derive(Debug, Serialize)]
pub struct SignalsOut {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fts: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trgm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ppr: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct SearchOutput {
    pub project: String,
    pub count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub routing_hint: Option<String>,
    pub hits: Vec<Hit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub truth_facts: Vec<Fact>,
}

#[derive(Debug, Serialize)]
pub struct ProjectInfo {
    pub project: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub source_kind: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub root_path: String,
    pub blocks: i64,
    pub embeddings: i64,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub edges: i64,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub truth_facts: i64,
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

#[derive(Debug, Serialize)]
pub struct ProjectsOutput {
    pub count: usize,
    pub projects: Vec<ProjectInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Fact {
    pub id: i64,
    pub subject: String,
    pub predicate: String,
    pub value: Value,
    pub truth_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depends_on_paths: Option<Vec<String>>,
    #[serde(skip_serializing_if = "is_default_evidence_type")]
    pub evidence_type: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub evidence_ref: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub author_agent: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub author_model: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub author_family: String,
    #[serde(skip_serializing_if = "is_one_f32")]
    pub confidence: f32,
    pub valid_from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalidated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_tag: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub adjudication_state: String,
    #[serde(skip_serializing_if = "is_zero_i16")]
    pub evidence_tier: i16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic_cluster_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub falsifier_text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crux_cmd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downgrade_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_reason: Option<String>,
}

fn is_zero_i16(v: &i16) -> bool {
    *v == 0
}

#[derive(Debug, Serialize)]
pub struct TruthOutput {
    pub project: String,
    pub subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<Fact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stale_fact: Option<Fact>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<Fact>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub contested: Vec<Fact>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scope_qualifications: Vec<Fact>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_selection_rule: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ReportOutput {
    pub fact: Fact,
    #[serde(skip_serializing_if = "is_false")]
    pub downgraded_to_claimed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downgrade_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_step_hint: Option<String>,
}

impl From<SearchHit> for Hit {
    fn from(hit: SearchHit) -> Self {
        let trimmed_summary = hit.folded_summary.trim();
        // Suppress AST chunk header summaries (`function foo — path:10-20`) when
        // `symbol`, `path`, and line spans are already present on `Hit`; preserve
        // structured `[json_array ...]` / `[terminal ...]` anomaly summaries.
        let redundant_ast_header = !hit.path.is_empty()
            && !hit.symbol.is_empty()
            && !trimmed_summary.starts_with('[')
            && trimmed_summary.contains(&hit.path);
        let summary = if trimmed_summary == hit.excerpt.trim() || redundant_ast_header {
            String::new()
        } else {
            hit.folded_summary
        };
        Self {
            mem_id: hit.mem_id,
            source_kind: hit.source_kind,
            path: hit.path,
            symbol: hit.symbol,
            line_start: hit.line_start,
            line_end: hit.line_end,
            chunk_line_start: hit.chunk_line_start,
            chunk_line_end: hit.chunk_line_end,
            score: round4(hit.score),
            signals: SignalsOut {
                fts: round4_opt(hit.signals.fts),
                trgm: round4_opt(hit.signals.trgm),
                vector: round4_opt(hit.signals.vector),
                ppr: round4_opt(hit.signals.ppr),
            },
            truth_status: hit.truth_status,
            truth_note: hit.truth_note,
            summary,
            excerpt: hit.excerpt,
        }
    }
}

impl From<TruthFact> for Fact {
    fn from(f: TruthFact) -> Self {
        let deps = f.depends_on_paths.filter(|d| !d.is_empty());
        Self {
            id: f.id,
            subject: f.subject,
            predicate: f.predicate,
            value: f.value_json,
            truth_status: f.truth_status,
            supersedes_id: f.supersedes_id,
            superseded_by: f.superseded_by,
            depends_on_paths: deps,
            evidence_type: f.evidence_type,
            evidence_ref: f.evidence_ref,
            author_agent: f.author_agent,
            author_model: f.author_model,
            author_family: f.author_family,
            confidence: f.confidence,
            valid_from: f.valid_from.to_rfc3339_opts(SecondsFormat::Secs, true),
            invalidated_at: f
                .invalidated_at
                .map(|d| d.to_rfc3339_opts(SecondsFormat::Secs, true)),
            revoked_tag: f.revoked_tag,
            adjudication_state: f.adjudication_state,
            evidence_tier: f.evidence_tier,
            scope: if crate::db::models::is_empty_scope_json(&f.scope_json) {
                None
            } else {
                Some(f.scope_json)
            },
            topic_cluster_id: f.topic_cluster_id,
            falsifier_text: f.falsifier_text,
            crux_cmd: f.crux_cmd,
            downgrade_reason: f.downgrade_reason,
            revoked_by: f.revoked_by,
            revoked_reason: f.revoked_reason,
        }
    }
}

// ── tools ───────────────────────────────────────────────────────────────────

#[tool_router]
impl SfoltireMcp {
    #[tool(
        description = "Expand 1 or comma-separated `[folded:... -> mem:id]` blocks. Pass `grep`, `line_start`/`line_end`, or `max_chars` to fetch only needed lines.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn recall_memory(
        &self,
        Parameters(input): Parameters<RecallInput>,
    ) -> Result<CallToolResult, ErrorData> {
        self.run_instrumented("recall_memory", None, async move {
            let ids = parse_mem_ids(&input.mem_id);
            if ids.is_empty() {
                return Err(ErrorData::invalid_params("mem_id must not be empty", None));
            }

            if ids.len() == 1 {
                let mem_id = &ids[0];
                let block = self
                    .gateway
                    .recall(mem_id)
                    .await
                    .map_err(internal)?
                    .ok_or_else(|| {
                        ErrorData::internal_error(format!("memory block {mem_id} not found"), None)
                    })?;
                let (content, total_lines, total_chars, truncated) = slice_recalled_content(
                    &block.raw_content,
                    block.line_start,
                    input.line_start,
                    input.line_end,
                    input.grep.as_deref(),
                    input.max_chars,
                );
                crate::db::session_events::record_event_best_effort(
                    &self.gateway.pool,
                    &crate::db::session_events::NewSessionEvent {
                        project: &block.project,
                        session_id: block.session_id,
                        turn_idx: None,
                        block_id: &block.mem_id,
                        event_kind: "mcp_recall",
                        tool_name: "recall_memory",
                        target_ref: &block.path,
                        error_sig: "",
                        outcome: "ok",
                    },
                )
                .await;
                return json_result(&RecalledBlock {
                    mem_id: block.mem_id,
                    project: block.project,
                    source_kind: block.source_kind,
                    path: block.path,
                    symbol: block.symbol,
                    line_start: block.line_start,
                    line_end: block.line_end,
                    total_lines,
                    total_chars,
                    truncated,
                    content,
                });
            }

            let mut blocks = Vec::with_capacity(ids.len());
            let mut missing = Vec::new();
            for mem_id in &ids {
                match self.gateway.recall(mem_id).await.map_err(internal)? {
                    Some(block) => {
                        let (content, total_lines, total_chars, truncated) = slice_recalled_content(
                            &block.raw_content,
                            block.line_start,
                            input.line_start,
                            input.line_end,
                            input.grep.as_deref(),
                            input.max_chars,
                        );
                        crate::db::session_events::record_event_best_effort(
                            &self.gateway.pool,
                            &crate::db::session_events::NewSessionEvent {
                                project: &block.project,
                                session_id: block.session_id,
                                turn_idx: None,
                                block_id: &block.mem_id,
                                event_kind: "mcp_recall",
                                tool_name: "recall_memory",
                                target_ref: &block.path,
                                error_sig: "",
                                outcome: "ok",
                            },
                        )
                        .await;
                        blocks.push(RecalledBlock {
                            mem_id: block.mem_id,
                            project: block.project,
                            source_kind: block.source_kind,
                            path: block.path,
                            symbol: block.symbol,
                            line_start: block.line_start,
                            line_end: block.line_end,
                            total_lines,
                            total_chars,
                            truncated,
                            content,
                        });
                    }
                    None => missing.push(mem_id.clone()),
                }
            }
            json_result(&BatchRecallOutput {
                count: blocks.len(),
                blocks,
                missing,
            })
        })
        .await
    }

    pub async fn execute_search_hybrid(
        &self,
        input: SearchInput,
    ) -> Result<SearchOutput, crate::error::GatewayError> {
        let project = self.resolve_effective_project(input.project.clone()).await;
        let top_k = Some(input.top_k.unwrap_or(8).clamp(1, 50));
        let query_for_event = input.query.clone();
        let (hits, facts, timings) = self
            .gateway
            .search_full(SearchRequest {
                query: input.query,
                project: Some(project.clone()),
                top_k,
                source_kinds: input.source_kinds,
                path_prefix: input.path_prefix,
                include_ppr: input.include_ppr.unwrap_or(true),
                exclude_session_folds: input
                    .exclude_session_folds
                    .unwrap_or(crate::db::search::DEFAULT_EXCLUDE_SESSION_FOLDS),
                expand_terms: input.expand_terms,
                regex: input.regex,
                since: input.since,
            })
            .await?;
        let outcome_str = format!("hits={}", hits.len());
        crate::db::session_events::record_event_best_effort(
            &self.gateway.pool,
            &crate::db::session_events::NewSessionEvent {
                project: &project,
                session_id: None,
                turn_idx: None,
                block_id: "",
                event_kind: "mcp_search",
                tool_name: "search_hybrid",
                target_ref: &query_for_event,
                error_sig: "",
                outcome: &outcome_str,
            },
        )
        .await;
        Ok(SearchOutput {
            project,
            count: hits.len(),
            route: timings.route,
            routing_hint: timings.routing_hint,
            hits: hits.into_iter().map(Hit::from).collect(),
            truth_facts: facts.into_iter().map(Fact::from).collect(),
        })
    }

    #[tool(
        description = "4-leg hybrid RAG search (FTS english+simple + trigram + dense vector + graph PPR). Penalizes STALE/SUPERSEDED blocks and surfaces VERIFIED_TRUE facts.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn search_hybrid(
        &self,
        Parameters(input): Parameters<SearchInput>,
    ) -> Result<CallToolResult, ErrorData> {
        let explicit_proj = input.project.clone();
        self.run_instrumented("search_hybrid", explicit_proj.as_deref(), async move {
            let output = self.execute_search_hybrid(input).await.map_err(internal)?;
            json_result(&output)
        })
        .await
    }

    #[tool(
        description = "List registered Knowledge Bases / projects with block, embedding, edge, and truth-fact counts.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn list_projects(&self) -> Result<CallToolResult, ErrorData> {
        self.run_instrumented("list_projects", None, async move {
            let projects = introspect::list_projects(&self.gateway.pool)
                .await
                .map_err(internal)?;
            let rows: Vec<ProjectInfo> = projects
                .into_iter()
                .map(|p| ProjectInfo {
                    title: if p.title == p.project {
                        String::new()
                    } else {
                        p.title
                    },
                    project: p.project,
                    description: p.description,
                    source_kind: p.source_kind,
                    root_path: p.root_path,
                    blocks: p.blocks,
                    embeddings: p.embeddings,
                    edges: p.edges,
                    truth_facts: p.truth_facts,
                })
                .collect();
            json_result(&ProjectsOutput {
                count: rows.len(),
                projects: rows,
            })
        })
        .await
    }

    #[tool(
        description = "Query the Blackboard ledger by `subject`, or omit `subject` / pass `\"*\"` to list project facts (optional `status`, `predicate`, `limit`, `full`).",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn truth_query(
        &self,
        Parameters(input): Parameters<TruthQueryInput>,
    ) -> Result<CallToolResult, ErrorData> {
        let explicit_proj = input.project.clone();
        self.run_instrumented("truth_query", explicit_proj.as_deref(), async move {
            let project = self.resolve_effective_project(input.project.clone()).await;
            let subject = input.subject.as_deref().unwrap_or("*").trim();
            let status_norm = input
                .status
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_uppercase);

            let wants_superseded = status_norm.as_deref() == Some("SUPERSEDED");
            let include_revoked = input.include_revoked.unwrap_or(false) || wants_superseded;

            if subject.is_empty() || subject == "*" {
                let limit = input.limit.unwrap_or(10).clamp(1, 100) as i64;
                let status_vec: Option<Vec<String>> = match status_norm.as_deref() {
                    Some("*") | Some("ALL") => None,
                    Some(st) => Some(vec![st.to_string()]),
                    None if include_revoked => None,
                    None => Some(vec![
                        "VERIFIED_TRUE".to_string(),
                        "CLAIMED".to_string(),
                        "CONTESTED".to_string(),
                        "CONSENSUS_SUPPORTED".to_string(),
                        "STALE".to_string(),
                        "FALSIFIED".to_string(),
                    ]),
                };
                let rows = introspect::list_truth_with_options(
                    &self.gateway.pool,
                    &project,
                    None,
                    status_vec.as_deref(),
                    limit,
                    include_revoked,
                )
                .await
                .map_err(internal)?;
                let full_values = input.full.unwrap_or(false);
                let filtered: Vec<Fact> = rows
                    .into_iter()
                    .filter(|f| input.predicate.as_deref().is_none_or(|p| f.predicate == p))
                    .map(|row| {
                        let mut fact = Fact::from(row);
                        if !full_values {
                            fact.value =
                                compact_fact_value(&fact.value, WILDCARD_FACT_VALUE_MAX_CHARS);
                        }
                        fact
                    })
                    .collect();
                let contested: Vec<Fact> = filtered
                    .iter()
                    .filter(|f| f.adjudication_state.eq_ignore_ascii_case("CONTESTED"))
                    .cloned()
                    .collect();
                return json_result(&TruthOutput {
                    project,
                    subject: "*".to_string(),
                    current: None,
                    stale_fact: None,
                    history: filtered,
                    contested,
                    scope_qualifications: Vec::new(),
                    current_selection_rule: None,
                });
            }

            let answer = self
                .gateway
                .truth_with_options(
                    Some(project.clone()),
                    subject,
                    input.predicate.as_deref(),
                    include_revoked,
                )
                .await
                .map_err(internal)?;
            let matches_status = |f: &TruthFact| -> bool {
                match status_norm.as_deref() {
                    None | Some("*") | Some("ALL") => true,
                    Some(st) => {
                        f.adjudication_state.eq_ignore_ascii_case(st)
                            || f.truth_status.eq_ignore_ascii_case(st)
                    }
                }
            };
            json_result(&TruthOutput {
                project,
                subject: subject.to_string(),
                current: answer.current.filter(matches_status).map(Fact::from),
                stale_fact: answer.stale_fact.filter(matches_status).map(Fact::from),
                history: answer
                    .history
                    .into_iter()
                    .filter(matches_status)
                    .map(Fact::from)
                    .collect(),
                contested: answer
                    .contested
                    .into_iter()
                    .filter(matches_status)
                    .map(Fact::from)
                    .collect(),
                scope_qualifications: answer
                    .scope_qualifications
                    .into_iter()
                    .map(Fact::from)
                    .collect(),
                current_selection_rule: answer.current_selection_rule,
            })
        })
        .await
    }

    #[tool(
        description = "Write a fact to the Blackboard: CLAIMED=hypothesis, VERIFIED_TRUE=proven (supersedes old truth), FALSIFIED=refuted, predicate \"pin\"/\"live_*\"=tail-injected live context.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn report_fact(
        &self,
        Parameters(input): Parameters<ReportFactInput>,
    ) -> Result<CallToolResult, ErrorData> {
        let explicit_proj = input.project.clone();
        self.run_instrumented("report_fact", explicit_proj.as_deref(), async move {
            let project = self.resolve_effective_project(input.project.clone()).await;
            let fact = NewFact {
                project,
                subject: input.subject,
                predicate: input.predicate,
                value_json: input.value,
                truth_status: input.truth_status.unwrap_or_else(|| "CLAIMED".to_string()),
                depends_on_paths: input.depends_on_paths.unwrap_or_default(),
                evidence_type: input.evidence_type.unwrap_or_else(|| "mcp".to_string()),
                evidence_ref: input.evidence_ref.unwrap_or_default(),
                author_agent: input.author_agent.unwrap_or_else(|| "mcp".to_string()),
                author_model: input.author_model.unwrap_or_default(),
                session_id: None,
                confidence: input.confidence.unwrap_or(1.0),
            };
            let outcome = self.gateway.report_fact_mcp(fact).await.map_err(internal)?;
            json_result(&ReportOutput {
                fact: Fact::from(outcome.fact),
                downgraded_to_claimed: outcome.downgraded_to_claimed,
                downgrade_note: outcome.downgrade_note,
                next_step_hint: outcome.next_step_hint,
            })
        })
        .await
    }

    #[tool(
        description = "Epistemic Truth Ledger v2.1 adjudication: dry_run|propose|challenge|dossier|verdict|witness. Never self-verifies without a Rust-verified witness.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn truth_adjudicate(
        &self,
        Parameters(input): Parameters<TruthAdjudicateInput>,
    ) -> Result<CallToolResult, ErrorData> {
        let project = self.resolve_project_opt(input.project);
        let proj_ref = project.clone();
        self.run_instrumented("truth_adjudicate", proj_ref.as_deref(), async move {
            let out = self
                .gateway
                .truth_adjudicate(crate::db::truth::TruthAdjudicateRequest {
                    op: input.op,
                    project,
                    fact_id: input.fact_id,
                    topic_cluster_id: input.topic_cluster_id,
                    proposition: input.proposition,
                    subject: input.subject,
                    predicate: input.predicate,
                    value: input.value,
                    polarity: input.polarity,
                    scope: input.scope,
                    stance: input.stance,
                    citations: input.citations,
                    falsifier: input.falsifier,
                    crux_cmd: input.crux_cmd,
                    witness_ref: input.witness_ref,
                    entailment_claim: input.entailment_claim,
                    dossier_token: input.dossier_token,
                    pass1_choice: input.pass1_choice,
                    pass2_choice: input.pass2_choice,
                    judge_model: input.judge_model,
                    author_agent: input.author_agent,
                    author_model: input.author_model,
                    depends_on_paths: input.depends_on_paths,
                })
                .await
                .map_err(internal)?;
            json_result(&out)
        })
        .await
    }

    #[tool(
        description = "Multi-agent Blackboard rollup: verified/claimed/falsified/stale counts, distinct agents/models, and cross-agent resolutions.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn blackboard_stats(
        &self,
        Parameters(input): Parameters<BlackboardInput>,
    ) -> Result<CallToolResult, ErrorData> {
        let project = self.resolve_project_opt(input.project);
        let proj_ref = project.clone();
        self.run_instrumented("blackboard_stats", proj_ref.as_deref(), async move {
            let stats = self
                .gateway
                .blackboard_stats(project)
                .await
                .map_err(internal)?;
            json_result(&stats)
        })
        .await
    }

    #[tool(
        description = "Create/update a Knowledge Base (metadata, optional workspace root_path indexing, or raw documents[] ingestion with doc-graph + 1024d embeddings). Defaults to activate=false so parallel sessions are not hijacked; pass activate=true only to switch the global default KB.",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn upsert_project(
        &self,
        Parameters(input): Parameters<UpsertProjectMcpInput>,
    ) -> Result<CallToolResult, ErrorData> {
        let project = if input.project.trim().is_empty() {
            self.scoped_project.clone().unwrap_or(input.project)
        } else {
            input.project
        };
        let proj_ref = project.clone();
        self.run_instrumented("upsert_project", Some(proj_ref.as_str()), async move {
            let docs = input
                .documents
                .unwrap_or_default()
                .into_iter()
                .map(|d| {
                    let title = d
                        .title
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| {
                            d.path
                                .as_deref()
                                .map(str::trim)
                                .and_then(|p| std::path::Path::new(p).file_name())
                                .and_then(|n| n.to_str())
                                .filter(|s| !s.is_empty())
                                .unwrap_or("untitled")
                                .to_string()
                        });
                    crate::service::UpsertDocumentInput {
                        title,
                        content: d.content,
                        path: d.path,
                    }
                })
                .collect();
            let req = crate::service::UpsertProjectInput {
                project,
                title: input.title,
                description: input.description,
                source_kind: input.source_kind,
                root_path: input.root_path,
                index_root: input.index_root.unwrap_or(false),
                include_research_docs: input.include_research_docs,
                documents: docs,
                embed: true,
                async_embed: input.async_embed,
                activate: input.activate.unwrap_or(false),
            };
            let outcome = self
                .gateway
                .upsert_project_kb(req, |r| self.gateway.ensure_index_root_allowed(r))
                .await
                .map_err(internal)?;
            json_result(&outcome)
        })
        .await
    }
    #[tool(
        description = "Exact full-corpus count without top-k truncation (`VERIFIED_TRUE`): modes `literal`, `regex`, `events`, or `symbols` with anti-double-count deduplication across AST & doc chunks.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn count_exact(
        &self,
        Parameters(input): Parameters<CountExactInput>,
    ) -> Result<CallToolResult, ErrorData> {
        let project = self.resolve_project_opt(input.project);
        let proj_ref = project.clone();
        self.run_instrumented("count_exact", proj_ref.as_deref(), async move {
            let session_id = match input
                .session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(raw) => Some(uuid::Uuid::parse_str(raw).map_err(|_| {
                    ErrorData::invalid_params(format!("invalid session_id UUID: '{raw}'"), None)
                })?),
                None => None,
            };
            let resp = self
                .gateway
                .count_exact(crate::db::count::CountExactRequest {
                    project,
                    mode: input.mode,
                    pattern: input.pattern,
                    scope: input.scope,
                    session_id,
                    source_kinds: input.source_kinds,
                    path_prefix: input.path_prefix,
                    since: input.since,
                    event_kind: input.event_kind,
                    case_sensitive: input.case_sensitive,
                })
                .await
                .map_err(internal)?;
            json_result(&resp)
        })
        .await
    }

    #[tool(
        description = "Bounded LOTUS-style semantic predicate count (`SEMANTIC_ESTIMATE`): CSLS vector pre-filter + persistent map cache + micro-batched LLM verification (<=16 calls, AST anti-double-count). Never writes VERIFIED_TRUE.",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn count_semantic(
        &self,
        Parameters(input): Parameters<CountSemanticInput>,
    ) -> Result<CallToolResult, ErrorData> {
        let project = self.resolve_project_opt(input.project);
        let proj_ref = project.clone();
        self.run_instrumented("count_semantic", proj_ref.as_deref(), async move {
            let resp = self
                .gateway
                .count_semantic(crate::count_semantic::CountSemanticRequest {
                    project,
                    predicate: input.predicate,
                    path_prefix: input.path_prefix,
                    source_kinds: input.source_kinds,
                    tau_low: input.tau_low,
                    max_llm_calls: input.max_llm_calls,
                })
                .await
                .map_err(internal)?;
            json_result(&resp)
        })
        .await
    }

    #[tool(
        description = "Inspect indexed AST/graph code cleanly: `symbol` (full untruncated source), `neighbors` (1-2 hop call/inherit graph + imports), `outline` (file symbols + tree-sitter syntax errors), or `similar` (nearest code symbols).",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn code_inspect(
        &self,
        Parameters(input): Parameters<CodeInspectInput>,
    ) -> Result<CallToolResult, ErrorData> {
        let project = self.resolve_project_opt(input.project);
        let proj_ref = project.clone();
        self.run_instrumented("code_inspect", proj_ref.as_deref(), async move {
            let out = self
                .gateway
                .code_inspect(introspect::CodeInspectRequest {
                    action: input.action,
                    project,
                    target: input.target,
                    path: input.path,
                    depth: input.depth,
                    direction: input.direction,
                    top_k: input.top_k,
                    max_chars: input.max_chars,
                })
                .await
                .map_err(internal)?;
            json_result(&out)
        })
        .await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for SfoltireMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "sfoltire memory, 4-leg RAG & Blackboard:\n\
             1. DeLoop: never re-read `[folded:... -> mem:id]` files; call `recall_memory` with `grep`, line range, or comma-separated `mem:a,mem:b`.\n\
             2. Tail priority: `[truth_ledger]` and `[recall_hint]` notes override older turns.\n\
             3. Isolation & Retrieval: use `upsert_project({ project, root_path })` (`activate: false` by default; pass explicit `project` on calls so parallel sessions stay isolated); run `truth_query({})`, `search_hybrid`, or `code_inspect({ action: \"symbol|neighbors|outline|similar\", target })` before guessing.\n\
             4. Blackboard: report `CLAIMED` hypotheses; upgrade to `VERIFIED_TRUE`/`FALSIFIED` with `evidence_ref` + `author_agent` after deterministic proof.",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_batches_mem_ids() {
        assert_eq!(normalize_mem_id("1a2b3c4d5e6f7a8b"), "mem:1a2b3c4d5e6f7a8b");
        assert_eq!(
            normalize_mem_id("mem:1a2b3c4d5e6f7a8b"),
            "mem:1a2b3c4d5e6f7a8b"
        );
        assert_eq!(normalize_mem_id("code:abc"), "code:abc");
        assert_eq!(
            parse_mem_ids("mem:aaa, 1a2b3c4d5e6f7a8b, mem:aaa"),
            vec!["mem:aaa".to_string(), "mem:1a2b3c4d5e6f7a8b".to_string()]
        );
    }

    #[test]
    fn compacts_wildcard_fact_values_and_input_schemas() {
        let small = serde_json::json!({"port": 5433});
        assert_eq!(compact_fact_value(&small, 280), small);

        let huge = serde_json::json!({"blob": "x".repeat(900)});
        let compacted = compact_fact_value(&huge, 120);
        assert!(compacted.as_str().is_some_and(|s| s.contains("… (+")));

        let raw_schema: JsonObject = serde_json::from_value(serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "required": [],
            "properties": {
                "limit": {
                    "default": null,
                    "format": "uint",
                    "minimum": 0,
                    "type": ["integer", "null"]
                }
            }
        }))
        .unwrap();
        let mut arc_schema = Arc::new(raw_schema);
        compact_input_schema(&mut arc_schema);
        assert!(!arc_schema.contains_key("$schema"));
        assert!(!arc_schema.contains_key("required"));
        let limit = arc_schema["properties"]["limit"].as_object().unwrap();
        assert!(!limit.contains_key("default"));
        assert!(!limit.contains_key("format"));
        assert!(!limit.contains_key("minimum"));
        assert_eq!(limit["type"], serde_json::json!(["integer", "null"]));
    }

    #[test]
    fn surgical_recall_supports_grep_line_ranges_and_char_caps() {
        let raw = (1..=30)
            .map(|i| {
                if i == 15 {
                    "case=142 status=degraded latency_ms=9840".to_string()
                } else {
                    format!("line {i:02} healthy")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");

        let (full, total_l, total_c, trunc_full) =
            slice_recalled_content(&raw, 1, None, None, None, None);
        assert_eq!(full, raw);
        assert_eq!(total_l, 30);
        assert_eq!(total_c, raw.len());
        assert!(!trunc_full);

        let (grepped, _, _, trunc_grep) =
            slice_recalled_content(&raw, 1, None, None, Some("degraded"), None);
        assert!(trunc_grep);
        assert!(grepped.contains("L15: case=142 status=degraded"));
        assert!(grepped.contains("L13: line 13 healthy"));
        assert!(!grepped.contains("line 01"));

        let (ranged, _, _, trunc_range) =
            slice_recalled_content(&raw, 10, Some(12), Some(14), None, None);
        assert!(trunc_range);
        assert!(ranged.contains("L12: line 03 healthy"));
        assert!(ranged.contains("L14: line 05 healthy"));
        assert_eq!(ranged.lines().count(), 3);
    }

    #[test]
    fn every_mcp_tool_declares_all_annotation_hints() {
        let router = SfoltireMcp::tool_router();
        assert_eq!(
            router.map.len(),
            11,
            "tools/list must expose 11 compact tools"
        );
        for (name, route) in &router.map {
            let tool = serde_json::to_value(&route.attr).expect("tool metadata serializes");
            let annotations = tool
                .get("annotations")
                .and_then(Value::as_object)
                .unwrap_or_else(|| panic!("{name}: tools/list entry has no annotations object"));
            for key in [
                "readOnlyHint",
                "destructiveHint",
                "idempotentHint",
                "openWorldHint",
            ] {
                assert!(
                    annotations.get(key).is_some_and(Value::is_boolean),
                    "{name}: annotations.{key} must be an explicit boolean, got {:?}",
                    annotations.get(key)
                );
            }
        }
    }

    #[test]
    fn recall_input_accepts_id_alias_without_altering_schema() {
        let a: RecallInput = serde_json::from_value(serde_json::json!({"mem_id": "mem:abc"}))
            .expect("mem_id should deserialize");
        assert_eq!(a.mem_id, "mem:abc");

        let b: RecallInput = serde_json::from_value(serde_json::json!({"id": "mem:def"}))
            .expect("id alias should deserialize");
        assert_eq!(b.mem_id, "mem:def");

        let mcp_router = SfoltireMcp::tool_router();
        let route = mcp_router.map.get("recall_memory").expect("recall_memory");
        let mut schema = route.attr.input_schema.clone();
        compact_input_schema(&mut schema);
        let props = schema["properties"].as_object().expect("properties");
        assert!(props.contains_key("mem_id"));
        assert!(!props.contains_key("id"));
    }
}
