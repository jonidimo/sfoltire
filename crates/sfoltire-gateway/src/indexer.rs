//! Project indexer: files + symbols → `memory_blocks`, imports/calls →
//! `code_edges`, optionally embedded through the CPU service.
//!
//! Stage 2 adds two properties that the first pass did not have:
//!
//! * **incremental** — `indexed_files` remembers `(sha256, mtime, size)` per
//!   path, so a re-index only touches files whose contents actually changed and
//!   removes blocks/edges of deleted ones;
//! * **stable identity** — code blocks are keyed by `(project, path, name,
//!   ordinal)` instead of a content hash, so editing a function keeps the edges
//!   that point at it. Chat blocks stay content-addressed for DeLoop.
//!
//! Large symbols are split into overlapping sub-chunks before they reach the
//! embedding service, whose input cap is 512 tokens: without this the tail of a
//! 2k-line function would never be searchable by vector.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

use ignore::WalkBuilder;
use sfoltire_core::{BlockKind, FoldedBlock};

use crate::db::models::{NewCodeEdge, NewMemoryBlock};
use crate::db::{store, truth};
use crate::error::GatewayError;
use crate::service::Gateway;
use crate::treesitter::{self, Language};

#[derive(Debug, Clone)]
pub struct IndexRequest {
    pub root: PathBuf,
    pub project: String,
    pub max_file_bytes: u64,
    pub embed: bool,
    /// Delete existing blocks (and cascading edges) for the project first.
    pub prune: bool,
    /// Re-read every file even when mtime and hash match.
    pub force: bool,
    /// Queue embeddings to the background worker instead of waiting (watcher).
    pub queue_embeddings: bool,
    /// Maximum characters per symbol chunk (~400 tokens of code).
    pub chunk_chars: usize,
    /// Characters repeated at the start of the next chunk so a split expression
    /// is still visible to the embedder.
    pub chunk_overlap: usize,
    /// Also index `.md`, `.txt`, and `.rst` prose documents and build narrative
    /// graph edges (enabled for `docs`, `chat`, and `mixed` Knowledge Bases).
    pub include_docs: bool,
    /// Opt in to indexing Stata, R, LaTeX, SQL and Quarto files as prose.
    pub include_research_docs: bool,
}

impl IndexRequest {
    pub fn new(root: impl Into<PathBuf>, project: impl Into<String>) -> Self {
        Self {
            root: root.into(),
            project: project.into(),
            max_file_bytes: 512 * 1024,
            embed: true,
            prune: false,
            force: false,
            queue_embeddings: false,
            chunk_chars: 1_600,
            chunk_overlap: 260,
            include_docs: false,
            include_research_docs: false,
        }
    }

    fn includes_document(&self, path: &Path) -> bool {
        if !self.include_docs && !self.include_research_docs {
            return false;
        }
        let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
            return false;
        };
        match ext.to_ascii_lowercase().as_str() {
            "md" | "txt" | "rst" => self.include_docs,
            "do" | "ado" | "mata" | "r" | "rmd" | "tex" | "bib" | "sty" | "sql" | "qmd" => {
                self.include_research_docs
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct IndexReport {
    pub files: usize,
    pub symbols: usize,
    pub blocks: usize,
    pub edges: usize,
    pub embedded: usize,
    pub skipped: usize,
    pub unchanged: usize,
    pub deleted: usize,
    pub stale_facts: usize,
    pub bytes: u64,
    pub elapsed_ms: u128,
}

const SKIP_DIRS: &[&str] = &[
    "target",
    "node_modules",
    ".git",
    ".venv",
    "venv",
    "__pycache__",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    "dist",
    "build",
    "site-packages",
    ".next",
    "coverage",
];

#[derive(Debug, Clone)]
struct SymbolIndex {
    name: String,
    kind: String,
    mem_id: String,
    start_line: usize,
    end_line: usize,
}

struct ParsedUnit {
    path: String,
    mem_id: String,
    language: Language,
    symbols: Vec<SymbolIndex>,
    calls: Vec<treesitter::ParsedCall>,
    inherits: Vec<treesitter::ParsedHeritage>,
    imports: Vec<treesitter::ParsedImport>,
    blocks: Vec<NewMemoryBlock>,
    content_sha256: Vec<u8>,
    mtime_ns: i64,
    size_bytes: i64,
    line_count: i32,
    syntax_errors: serde_json::Value,
}

/// Global resolver state: symbol name → (path, mem_id), and known file paths.
#[derive(Default)]
struct EdgeContext {
    symbols: HashMap<String, Vec<(String, String)>>,
    paths: Vec<String>,
}

// ── full / incremental project index ───────────────────────────────────────

pub async fn index_project(
    gateway: &Gateway,
    req: &IndexRequest,
) -> Result<IndexReport, GatewayError> {
    let started = Instant::now();
    let root = req.root.canonicalize().unwrap_or_else(|_| req.root.clone());
    if !root.is_dir() {
        return Err(GatewayError::bad_request(format!(
            "index root is not a directory: {}",
            root.display()
        )));
    }

    if req.prune {
        store::clear_project(&gateway.pool, &req.project).await?;
        tracing::info!(project = %req.project, "pruned project memory");
    }

    let known = if req.prune {
        Vec::new()
    } else {
        store::indexed_files(&gateway.pool, &req.project).await?
    };
    let mut states: HashMap<String, store::IndexedFile> =
        known.into_iter().map(|f| (f.path.clone(), f)).collect();
    let old_paths: HashSet<String> = states.keys().cloned().collect();

    let mut report = IndexReport::default();
    let mut units: Vec<ParsedUnit> = Vec::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut changed_paths: Vec<String> = Vec::new();

    let walker = WalkBuilder::new(&root)
        .hidden(true)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .filter_entry(|entry| {
            if entry.file_type().is_some_and(|t| t.is_dir()) {
                if let Some(name) = entry.file_name().to_str() {
                    if SKIP_DIRS.contains(&name) {
                        return false;
                    }
                }
            }
            true
        })
        .build();

    for entry in walker {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                tracing::debug!(error = %e, "walk error");
                report.skipped += 1;
                continue;
            }
        };
        let path = entry.path();
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let code_lang = Language::from_path(path);
        if code_lang.is_none() && !req.includes_document(path) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            report.skipped += 1;
            continue;
        };
        if meta.len() > req.max_file_bytes {
            report.skipped += 1;
            continue;
        }
        let rel = rel_path(&root, path);
        seen_paths.insert(rel.clone());
        let mtime_ns = mtime_ns(&meta);

        // Fast path: size + mtime unchanged, no read, no hash, no parse.
        if !req.force {
            if let Some(state) = states.get(&rel) {
                if state.size_bytes == meta.len() as i64 && state.mtime_ns == mtime_ns {
                    report.unchanged += 1;
                    continue;
                }
            }
        }

        let Some(source) = read_bounded_utf8_no_nul(path, req.max_file_bytes) else {
            // PostgreSQL text cannot contain NUL, and files that grew past
            // `max_file_bytes` after `metadata()` or turned binary must drop
            // any stale rows across both code and document files.
            seen_paths.remove(&rel);
            report.skipped += 1;
            continue;
        };
        let actual_size_bytes = source.len() as i64;
        let hash = FoldedBlock::content_hash(&source);
        let hash_bytes = hex::decode(&hash).unwrap_or_default();

        // Contents identical but mtime changed (touch, checkout): refresh the
        // index state without re-parsing or touching memory.
        if !req.force {
            if let Some(state) = states.get(&rel) {
                if state.content_sha256 == hash_bytes {
                    let refreshed = store::IndexedFile {
                        path: rel.clone(),
                        content_sha256: hash_bytes.clone(),
                        mtime_ns,
                        size_bytes: actual_size_bytes,
                        line_count: state.line_count,
                        syntax_errors: state.syntax_errors.clone(),
                    };
                    store::upsert_indexed_file(&gateway.pool, &req.project, &refreshed).await?;
                    report.unchanged += 1;
                    continue;
                }
            }
        }

        report.bytes += source.len() as u64;
        let unit = if let Some(language) = code_lang {
            parse_unit(
                &rel,
                &source,
                language,
                &req.project,
                mtime_ns,
                actual_size_bytes,
                req,
            )
        } else {
            parse_doc_unit(
                &rel,
                &source,
                &req.project,
                mtime_ns,
                actual_size_bytes,
                req,
            )
        };
        report.files += 1;
        report.symbols += unit.symbols.len();
        report.blocks += unit.blocks.len();
        changed_paths.push(rel.clone());
        units.push(unit);
        states.remove(&rel);

        if report.files % 25 == 0 {
            tracing::info!(files = report.files, blocks = report.blocks, "indexing…");
        }
    }

    // Files that vanished from disk since the last index.
    let mut deleted_paths: Vec<String> = Vec::new();
    for path in old_paths.difference(&seen_paths) {
        if states.contains_key(path) {
            store::delete_file(&gateway.pool, &req.project, path).await?;
            deleted_paths.push(path.clone());
            report.deleted += 1;
        }
    }

    let mut ctx = EdgeContext {
        paths: seen_paths.iter().cloned().collect(),
        ..Default::default()
    };
    // Unchanged files keep their symbol rows; re-parsed paths are replaced.
    if !req.prune {
        for (path, symbol, mem_id, _, _) in store::symbol_rows(&gateway.pool, &req.project).await? {
            if !units.iter().any(|u| u.path == path) {
                ctx.symbols.entry(symbol).or_default().push((path, mem_id));
            }
        }
    }
    for unit in &units {
        for symbol in &unit.symbols {
            ctx.symbols
                .entry(symbol.name.clone())
                .or_default()
                .push((unit.path.clone(), symbol.mem_id.clone()));
        }
    }
    for candidates in ctx.symbols.values_mut() {
        candidates.sort();
    }

    // Two phases: every file's blocks must exist before any edge points at
    // them. A single interleaved pass violates `code_edges_dst_mem_id_fkey`
    // whenever a file imports a module that sorts later in the walk.
    let job_id = gateway.activity.start_job(
        &req.project,
        "index",
        "persisting blocks",
        units.iter().map(|u| u.blocks.len()).sum(),
    );

    let mut blocks: Vec<NewMemoryBlock> = Vec::new();
    for unit in &units {
        blocks.extend(persist_unit_blocks(gateway, req, unit).await?);
    }
    gateway
        .activity
        .update_job(job_id, 0, blocks.len(), Some("building graph edges"));
    for unit in &units {
        report.edges += persist_unit_edges(gateway, req, unit, &ctx).await?;
    }
    if req.include_docs || req.include_research_docs {
        // With fewer than two prose blocks the chat fallback connects every
        // block, including unrelated code symbols. Research files are prose only.
        let allow_chat_fallback = !req.include_research_docs;
        report.edges +=
            rebuild_document_edges_inner(&gateway.pool, &req.project, allow_chat_fallback).await?;
    }

    if req.embed {
        gateway
            .activity
            .update_job(job_id, 0, blocks.len(), Some("embedding blocks"));
        report.embedded = if req.queue_embeddings {
            queue_embeddings(gateway, &blocks)
        } else {
            embed_sync_with_job(gateway, &blocks, Some(job_id)).await
        };
    }

    report.stale_facts = propagate(
        root.as_path(),
        gateway,
        &req.project,
        &changed_paths,
        &deleted_paths,
    )
    .await?;

    report.elapsed_ms = started.elapsed().as_millis();
    gateway.activity.finish_job(
        job_id,
        true,
        report.embedded.max(report.blocks),
        Some(format!(
            "{} files, {} blocks, {} edges",
            report.files, report.blocks, report.edges
        )),
    );
    Ok(report)
}

/// Incrementally re-index one file (used by `watch`). Returns a report whose
/// `files` is 0 when the file was unchanged or could not be parsed.
pub async fn index_file(
    gateway: &Gateway,
    req: &IndexRequest,
    path: &Path,
) -> Result<IndexReport, GatewayError> {
    let started = Instant::now();
    let root = req.root.canonicalize().unwrap_or_else(|_| req.root.clone());
    let rel = rel_path(&root, path);
    let mut report = IndexReport::default();

    if !path.is_file() {
        return remove_file(gateway, req, path).await;
    }
    let Some(language) = Language::from_path(path) else {
        return Ok(report);
    };
    let Ok(meta) = std::fs::metadata(path) else {
        return Ok(report);
    };
    if meta.len() > req.max_file_bytes {
        report.skipped = 1;
        return Ok(report);
    }
    let Some(source) = read_bounded_utf8_no_nul(path, req.max_file_bytes) else {
        report.skipped = 1;
        return Ok(report);
    };
    let actual_size_bytes = source.len() as i64;
    let hash_bytes = hex::decode(FoldedBlock::content_hash(&source)).unwrap_or_default();
    let mtime_ns = mtime_ns(&meta);

    if !req.force {
        let states = store::indexed_files(&gateway.pool, &req.project).await?;
        if let Some(state) = states.iter().find(|s| s.path == rel) {
            if state.content_sha256 == hash_bytes && state.mtime_ns == mtime_ns {
                report.unchanged = 1;
                return Ok(report);
            }
        }
    }

    let unit = parse_unit(
        &rel,
        &source,
        language,
        &req.project,
        mtime_ns,
        actual_size_bytes,
        req,
    );
    report.files = 1;
    report.symbols = unit.symbols.len();
    report.blocks = unit.blocks.len();
    report.bytes = source.len() as u64;

    // Resolver state: DB symbols for every other file, fresh symbols for this
    // one. Re-reads are avoided; a newly added cross-file symbol is picked up
    // the next time its caller's file changes.
    let mut ctx = EdgeContext {
        paths: store::project_paths(&gateway.pool, &req.project)
            .await?
            .into_iter()
            .collect(),
        ..Default::default()
    };
    if !ctx.paths.iter().any(|p| p == &rel) {
        ctx.paths.push(rel.clone());
    }
    for (path, symbol, mem_id, _, _) in store::symbol_rows(&gateway.pool, &req.project).await? {
        if path != rel {
            ctx.symbols.entry(symbol).or_default().push((path, mem_id));
        }
    }
    for symbol in &unit.symbols {
        ctx.symbols
            .entry(symbol.name.clone())
            .or_default()
            .push((rel.clone(), symbol.mem_id.clone()));
    }
    for candidates in ctx.symbols.values_mut() {
        candidates.sort();
    }

    let blocks = persist_unit_blocks(gateway, req, &unit).await?;
    report.edges = persist_unit_edges(gateway, req, &unit, &ctx).await?;
    if req.embed {
        report.embedded = if req.queue_embeddings {
            queue_embeddings(gateway, &blocks)
        } else {
            embed_sync(gateway, &blocks).await
        };
    }
    report.stale_facts = propagate(root.as_path(), gateway, &req.project, &[rel], &[]).await?;
    report.elapsed_ms = started.elapsed().as_millis();
    Ok(report)
}

pub async fn remove_file(
    gateway: &Gateway,
    req: &IndexRequest,
    path: &Path,
) -> Result<IndexReport, GatewayError> {
    let root = req.root.canonicalize().unwrap_or_else(|_| req.root.clone());
    let rel = rel_path(&root, path);
    let removed = store::delete_file(&gateway.pool, &req.project, &rel).await?;
    let stale = propagate(root.as_path(), gateway, &req.project, &[], &[rel]).await?;
    Ok(IndexReport {
        deleted: usize::from(removed > 0),
        stale_facts: stale,
        ..Default::default()
    })
}

// ── parsing + chunking ─────────────────────────────────────────────────────

fn parse_unit(
    rel: &str,
    source: &str,
    language: Language,
    project: &str,
    mtime_ns: i64,
    size_bytes: i64,
    req: &IndexRequest,
) -> ParsedUnit {
    let parsed = treesitter::parse(language, source);
    let file_id = FoldedBlock::file_mem_id(project, rel);
    let total_lines = source.lines().count().max(1);
    let mut blocks = Vec::new();

    blocks.push(NewMemoryBlock {
        mem_id: file_id.clone(),
        project: project.to_string(),
        source_kind: BlockKind::Read.as_str().to_string(),
        path: rel.to_string(),
        symbol: String::new(),
        line_start: 1,
        line_end: total_lines as i32,
        raw_content: source.to_string(),
        folded_summary: format!("{} ({} lines, {})", rel, total_lines, language.as_str()),
        content_sha256: hex::decode(FoldedBlock::content_hash(source)).unwrap_or_default(),
        embedding: None,
        priority: 0.4,
        session_id: None,
    });

    let mut symbols = Vec::new();
    let mut ordinals: HashMap<String, usize> = HashMap::new();
    for symbol in &parsed.symbols {
        let start = symbol.start_byte.min(source.len());
        let end = symbol.end_byte.min(source.len());
        if start >= end {
            continue;
        }
        let Some(content) = source.get(start..end) else {
            continue;
        };
        if content.trim().is_empty() || content.len() > req.max_file_bytes as usize {
            continue;
        }
        let ordinal = *ordinals.entry(symbol.name.clone()).or_insert(0);
        *ordinals.get_mut(&symbol.name).unwrap() += 1;
        let main_id = FoldedBlock::symbol_mem_id(project, rel, &symbol.name, ordinal);
        let chunks = split_chunks(content, req.chunk_chars.max(400), req.chunk_overlap);
        let chunk_total = chunks.len();
        let parent_sig = if chunk_total > 1 {
            symbol_signature_line(content)
        } else {
            String::new()
        };

        for (chunk_idx, range) in chunks.iter().enumerate() {
            let mem_id = if chunk_idx == 0 {
                main_id.clone()
            } else {
                FoldedBlock::symbol_chunk_mem_id(project, rel, &symbol.name, ordinal, chunk_idx)
            };
            let body = &content[range.start..range.end];
            let line_start = symbol.start_line + line_at(content, range.start) - 1;
            let line_end = symbol.start_line + line_at(content, range.end.saturating_sub(1)) - 1;
            let suffix = if chunk_total > 1 {
                format!(" [chunk {}/{}]", chunk_idx + 1, chunk_total)
            } else {
                String::new()
            };
            let sig_tail = if chunk_idx > 0 && !parent_sig.is_empty() {
                format!(" | {parent_sig}")
            } else {
                String::new()
            };
            blocks.push(NewMemoryBlock {
                mem_id,
                project: project.to_string(),
                source_kind: BlockKind::Read.as_str().to_string(),
                path: rel.to_string(),
                symbol: if chunk_idx == 0 {
                    symbol.name.clone()
                } else {
                    format!("{}#{}", symbol.name, chunk_idx + 1)
                },
                line_start: line_start as i32,
                line_end: line_end as i32,
                raw_content: body.to_string(),
                folded_summary: format!(
                    "{} {}{} — {}:{}-{}{}",
                    symbol.kind, symbol.name, suffix, rel, line_start, line_end, sig_tail
                ),
                content_sha256: hex::decode(FoldedBlock::content_hash(body)).unwrap_or_default(),
                embedding: None,
                priority: if chunk_idx == 0 { 1.0 } else { 0.8 },
                session_id: None,
            });
        }

        symbols.push(SymbolIndex {
            name: symbol.name.clone(),
            kind: symbol.kind.clone(),
            mem_id: main_id,
            start_line: symbol.start_line,
            end_line: symbol.end_line,
        });
    }

    let line_count = parsed.line_count.max(total_lines).min(i32::MAX as usize) as i32;
    let syntax_errors =
        serde_json::to_value(&parsed.syntax_errors).unwrap_or_else(|_| serde_json::json!([]));

    ParsedUnit {
        path: rel.to_string(),
        mem_id: file_id,
        language,
        symbols,
        calls: parsed.calls,
        inherits: parsed.inherits,
        imports: parsed.imports,
        blocks,
        content_sha256: hex::decode(FoldedBlock::content_hash(source)).unwrap_or_default(),
        mtime_ns,
        size_bytes,
        line_count,
        syntax_errors,
    }
}

/// Split a symbol body into overlapping chunks, preferring line boundaries.
/// Returns byte ranges that always fall on UTF-8 boundaries and never overlap
/// themselves (the next chunk starts before the previous end).
pub(crate) fn split_chunks(
    s: &str,
    max_chars: usize,
    overlap_chars: usize,
) -> Vec<std::ops::Range<usize>> {
    let max_bytes = max_chars.max(400);
    if s.len() <= max_bytes {
        return std::iter::once(0..s.len()).collect();
    }
    let overlap = overlap_chars.min(max_bytes / 2);
    let mut ranges = Vec::new();
    let mut start = 0usize;
    while start < s.len() {
        let mut end = (start + max_bytes).min(s.len());
        while end > start && !s.is_char_boundary(end) {
            end -= 1;
        }
        // Prefer the last newline in the final quarter so we do not split a line.
        if end < s.len() {
            let floor = start + max_bytes * 3 / 4;
            if let Some(pos) = s[start..end].rfind('\n') {
                if start + pos > floor {
                    end = start + pos + 1;
                }
            }
        }
        ranges.push(start..end);
        if end >= s.len() {
            break;
        }
        let mut next = end.saturating_sub(overlap);
        while next < s.len() && !s.is_char_boundary(next) {
            next += 1;
        }
        if next <= start {
            next = end;
        }
        start = next;
    }
    ranges
}

fn line_at(s: &str, byte: usize) -> usize {
    1 + s.as_bytes()[..byte.min(s.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
}

/// Extract a compact single-line declaration header for continuation chunks.
fn symbol_signature_line(content: &str) -> String {
    let mut raw = String::new();
    for line in content.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("//") || t.starts_with('#') {
            continue;
        }
        if !raw.is_empty() {
            raw.push(' ');
        }
        raw.push_str(t);
        if t.contains('{') || raw.len() >= 140 {
            break;
        }
    }
    let clean = raw.split('{').next().unwrap_or(&raw).trim();
    let collapsed = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    sfoltire_core::truncate_chars(&collapsed, 140)
        .trim()
        .to_string()
}

// ── persistence + edges ────────────────────────────────────────────────────

async fn persist_unit_blocks(
    gateway: &Gateway,
    req: &IndexRequest,
    unit: &ParsedUnit,
) -> Result<Vec<NewMemoryBlock>, GatewayError> {
    let keep: Vec<String> = unit.blocks.iter().map(|b| b.mem_id.clone()).collect();

    let mut tx = gateway.pool.begin().await?;
    store::delete_blocks_except(&mut *tx, &req.project, &unit.path, &keep).await?;
    for chunk in unit.blocks.chunks(200) {
        store::upsert_memory_blocks(&mut *tx, chunk).await?;
    }
    tx.commit().await?;

    Ok(unit.blocks.clone())
}

async fn persist_unit_edges(
    gateway: &Gateway,
    req: &IndexRequest,
    unit: &ParsedUnit,
    ctx: &EdgeContext,
) -> Result<usize, GatewayError> {
    let edges = build_edges(req, unit, ctx);

    let mut tx = gateway.pool.begin().await?;
    store::delete_outgoing_edges(&mut *tx, &req.project, &unit.path).await?;
    for chunk in edges.chunks(500) {
        store::insert_edges(&mut *tx, chunk).await?;
    }
    // `indexed_files` is committed only after the edges: a crash between the
    // two phases must leave the file looking unindexed so the next run reparses
    // it instead of skipping it with a dangling graph.
    let state = store::IndexedFile {
        path: unit.path.clone(),
        content_sha256: unit.content_sha256.clone(),
        mtime_ns: unit.mtime_ns,
        size_bytes: unit.size_bytes,
        line_count: unit.line_count,
        syntax_errors: unit.syntax_errors.clone(),
    };
    store::upsert_indexed_file(&mut *tx, &req.project, &state).await?;
    tx.commit().await?;

    Ok(edges.len())
}

fn build_edges(req: &IndexRequest, unit: &ParsedUnit, ctx: &EdgeContext) -> Vec<NewCodeEdge> {
    let mut edges: Vec<NewCodeEdge> = Vec::new();
    let mut index: HashMap<(String, String, String), usize> = HashMap::new();
    let mut push = |src: &str, dst: &str, kind: &str, weight: f32| {
        if src == dst {
            return;
        }
        let key = (src.to_string(), dst.to_string(), kind.to_string());
        if let Some(&i) = index.get(&key) {
            edges[i].weight = edges[i].weight.max(weight);
            return;
        }
        index.insert(key, edges.len());
        edges.push(NewCodeEdge {
            project: req.project.clone(),
            src_mem_id: src.to_string(),
            dst_mem_id: dst.to_string(),
            edge_kind: kind.to_string(),
            weight,
        });
    };

    for symbol in &unit.symbols {
        push(&unit.mem_id, &symbol.mem_id, "define", 2.0);
        push(&symbol.mem_id, &unit.mem_id, "define", 1.0);
    }

    let mut imported_paths: Vec<String> = Vec::new();
    for import in &unit.imports {
        if let Some(target) =
            treesitter::resolve_module(&unit.path, &import.module, &ctx.paths, unit.language)
        {
            let target_id = FoldedBlock::file_mem_id(&req.project, &target);
            push(&unit.mem_id, &target_id, "import", 1.5);
            if !imported_paths.contains(&target) {
                imported_paths.push(target);
            }
        }
    }

    for call in &unit.calls {
        let caller = unit
            .symbols
            .iter()
            .filter(|s| s.start_line <= call.line && call.line <= s.end_line)
            .min_by_key(|s| s.end_line.saturating_sub(s.start_line))
            .or_else(|| unit.symbols.first());
        let Some(caller) = caller else {
            continue;
        };
        if let Some(target_id) = resolve_symbol_target(unit, &call.callee, &imported_paths, ctx) {
            push(&caller.mem_id, target_id, "call", 2.0);
        }
    }

    for h in &unit.inherits {
        let Some(parent_id) = resolve_symbol_target(unit, &h.parent, &imported_paths, ctx) else {
            continue;
        };
        let impl_or_local_id = unit
            .symbols
            .iter()
            .find(|s| s.name == h.child && s.start_line <= h.line && h.line <= s.end_line)
            .or_else(|| unit.symbols.iter().find(|s| s.name == h.child))
            .or_else(|| {
                unit.symbols
                    .iter()
                    .filter(|s| s.start_line <= h.line && h.line <= s.end_line)
                    .min_by_key(|s| s.end_line.saturating_sub(s.start_line))
            })
            .map(|s| s.mem_id.as_str())
            .unwrap_or(unit.mem_id.as_str());
        push(impl_or_local_id, parent_id, "inherit", 1.8);
        if let Some(canonical_type) = unit
            .symbols
            .iter()
            .find(|s| s.name == h.child && s.kind != "impl")
        {
            push(&canonical_type.mem_id, parent_id, "inherit", 1.8);
        }
    }

    edges
}

/// Deterministic symbol resolver:
/// 1. Same file (`unit.path`)
/// 2. Any module imported by `unit`
/// 3. Globally unique symbol (`candidates.len() == 1`); never picks arbitrarily when ambiguous.
fn resolve_symbol_target<'a>(
    unit: &ParsedUnit,
    symbol_name: &str,
    imported_paths: &[String],
    ctx: &'a EdgeContext,
) -> Option<&'a str> {
    let candidates = ctx.symbols.get(symbol_name)?;
    if let Some((_, id)) = candidates.iter().find(|(path, _)| path == &unit.path) {
        return Some(id.as_str());
    }
    if let Some((_, id)) = candidates
        .iter()
        .find(|(path, _)| imported_paths.iter().any(|imp| imp == path))
    {
        return Some(id.as_str());
    }
    if candidates.len() == 1 {
        return Some(candidates[0].1.as_str());
    }
    None
}

// ── embeddings ─────────────────────────────────────────────────────────────

fn queue_embeddings(gateway: &Gateway, blocks: &[NewMemoryBlock]) -> usize {
    let Some(tx) = &gateway.embed_tx else {
        return 0;
    };
    let target_chars = gateway.config().chunk_target_chars;
    let mut queued = 0;
    for block in blocks {
        let job = crate::embed::EmbedJob::from_new_block_with_target(block, target_chars);
        if job.chunks.is_empty() {
            continue;
        }
        if tx.try_send(job).is_ok() {
            queued += 1;
        }
    }
    queued
}

pub(crate) async fn embed_sync(gateway: &Gateway, blocks: &[NewMemoryBlock]) -> usize {
    embed_sync_with_job(gateway, blocks, None).await
}

pub(crate) async fn embed_sync_with_job(
    gateway: &Gateway,
    blocks: &[NewMemoryBlock],
    job_id: Option<u64>,
) -> usize {
    let Some(client) = gateway.embed_client() else {
        return 0;
    };
    let target_chars = gateway.config().chunk_target_chars;
    let jobs: Vec<crate::embed::EmbedJob> = blocks
        .iter()
        .map(|b| crate::embed::EmbedJob::from_new_block_with_target(b, target_chars))
        .filter(|j| !j.chunks.is_empty())
        .collect();
    let total = jobs.len();
    if total == 0 {
        return 0;
    }
    let bank = crate::csls::ensure_query_bank(&gateway.pool, &client)
        .await
        .ok()
        .flatten();
    let mut embedded = 0;
    for batch in jobs.chunks(24) {
        match crate::embed::encode_jobs_with_client_and_bank(&client, batch, bank.as_deref()).await
        {
            Ok(encoded) => {
                match store::replace_block_chunks_and_centroids(&gateway.pool, &encoded).await {
                    Ok(saved) => {
                        embedded += saved;
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "failed to store sub-chunk embeddings");
                    }
                }
                if let Some(jid) = job_id {
                    gateway
                        .activity
                        .update_job(jid, embedded, total, Some("embedding"));
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "embedding batch failed during index");
                if let Some(jid) = job_id {
                    gateway.activity.finish_job(
                        jid,
                        false,
                        embedded,
                        Some(format!("embedding error: {e}")),
                    );
                }
                break;
            }
        }
    }
    embedded
}

fn parse_doc_unit(
    rel: &str,
    source: &str,
    project: &str,
    mtime_ns: i64,
    size_bytes: i64,
    req: &IndexRequest,
) -> ParsedUnit {
    let file_id = FoldedBlock::file_mem_id(project, rel);
    let content_sha256 = hex::decode(FoldedBlock::content_hash(source)).unwrap_or_default();
    let chunks = split_chunks(source, req.chunk_chars.max(400), req.chunk_overlap);
    let total_chunks = chunks.len();
    let mut blocks = Vec::with_capacity(total_chunks);
    let title = Path::new(rel)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(rel);

    for (idx, range) in chunks.iter().enumerate() {
        let chunk_text = &source[range.clone()];
        if chunk_text.trim().is_empty() {
            continue;
        }
        let line_start = line_at(source, range.start);
        let line_end = line_at(source, range.end.saturating_sub(1));
        let symbol = if total_chunks > 1 {
            format!("{title}#{}", idx + 1)
        } else {
            title.to_string()
        };
        let first_line = chunk_text
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim();
        let summary_head = sfoltire_core::truncate_chars(first_line, 120);
        let summary = if total_chunks > 1 {
            format!(
                "{rel} [chunk {}/{}] ({} chars): {summary_head}",
                idx + 1,
                total_chunks,
                chunk_text.len()
            )
        } else {
            format!("{rel} ({} chars): {summary_head}", chunk_text.len())
        };
        let mem_id = FoldedBlock::symbol_chunk_mem_id(project, rel, title, 0, idx);
        blocks.push(NewMemoryBlock {
            mem_id,
            project: project.to_string(),
            source_kind: BlockKind::Prose.as_str().to_string(),
            path: rel.to_string(),
            symbol,
            line_start: line_start as i32,
            line_end: line_end as i32,
            raw_content: chunk_text.to_string(),
            folded_summary: summary,
            content_sha256: hex::decode(FoldedBlock::content_hash(chunk_text)).unwrap_or_default(),
            embedding: None,
            priority: 0.6,
            session_id: None,
        });
    }

    ParsedUnit {
        path: rel.to_string(),
        mem_id: file_id,
        // Placeholder; unused because `symbols`/`imports`/`calls` are empty and
        // document edges are built by `rebuild_document_edges`.
        language: Language::Rust,
        symbols: Vec::new(),
        calls: Vec::new(),
        inherits: Vec::new(),
        imports: Vec::new(),
        blocks,
        content_sha256,
        mtime_ns,
        size_bytes,
        line_count: source.lines().count().min(i32::MAX as usize) as i32,
        syntax_errors: serde_json::json!([]),
    }
}

/// Build narrative and cross-reference graph edges (`doc_section`, `doc_next`,
/// `doc_prev`, `doc_ref`) across `prose` blocks in a project so Personalized
/// PageRank acts as a real 4th retrieval leg on chat & documentation KBs.
pub async fn rebuild_document_edges(
    pool: &sqlx::PgPool,
    project: &str,
) -> Result<usize, GatewayError> {
    rebuild_document_edges_inner(pool, project, true).await
}

async fn rebuild_document_edges_inner(
    pool: &sqlx::PgPool,
    project: &str,
    allow_chat_fallback: bool,
) -> Result<usize, GatewayError> {
    let mut rows = sqlx::query_as::<_, (String, String, i32, String)>(
        r#"
        SELECT mem_id, path, line_start, raw_content
        FROM memory_blocks
        WHERE project = $1
          AND source_kind = 'prose'
          AND path <> ''
        ORDER BY path ASC, line_start ASC, created_at ASC, mem_id ASC
        "#,
    )
    .bind(project)
    .fetch_all(pool)
    .await?;

    if allow_chat_fallback && rows.len() < 2 {
        rows = sqlx::query_as::<_, (String, String, i32, String)>(
            r#"
            SELECT mem_id,
                   COALESCE(NULLIF(path, ''), source_kind || ':' || left(mem_id, 10)) AS path,
                   line_start,
                   raw_content
            FROM memory_blocks
            WHERE project = $1
              AND char_length(raw_content) > 0
            ORDER BY created_at ASC, line_start ASC, mem_id ASC
            LIMIT 2500
            "#,
        )
        .bind(project)
        .fetch_all(pool)
        .await?;
    }

    sqlx::query(
        "DELETE FROM code_edges WHERE project = $1 AND edge_kind IN ('doc_next','doc_prev','doc_ref','doc_section')",
    )
    .bind(project)
    .execute(pool)
    .await?;

    if rows.len() < 2 {
        return Ok(0);
    }

    // Group chunks by document `path` in narrative order.
    let mut doc_order: Vec<String> = Vec::new();
    let mut by_doc: HashMap<String, Vec<(String, i32, String)>> = HashMap::new();
    let mut all_ids: HashSet<String> = HashSet::with_capacity(rows.len());
    for (mem_id, path, line_start, body) in rows {
        all_ids.insert(mem_id.clone());
        if !by_doc.contains_key(&path) {
            doc_order.push(path.clone());
        }
        by_doc
            .entry(path)
            .or_default()
            .push((mem_id, line_start, body));
    }

    // Map turn numbers (`47` -> first chunk mem_id of `turno_047.md` / `chunk_047`)
    // and normalized file stems (`contexto.md` -> first chunk mem_id).
    let turn_num_re = regex::Regex::new(r"(?i)(?:turno|turn|chunk)[_\-\s]*0*([1-9][0-9]{0,4})")
        .expect("valid turn regex");
    let mem_ref_re = regex::Regex::new(r"mem:[0-9a-f]{16}").expect("valid mem_id regex");
    let arxiv_re =
        regex::Regex::new(r"(?i)arxiv[:\s]+([0-9]{4}\.[0-9]{4,5})").expect("valid arxiv regex");

    let mut turn_anchor: HashMap<u32, String> = HashMap::new();
    let mut stem_anchor: HashMap<String, String> = HashMap::new();
    for path in &doc_order {
        let Some(first_id) = by_doc.get(path).and_then(|v| v.first()).map(|x| &x.0) else {
            continue;
        };
        if let Some(cap) = turn_num_re.captures(path) {
            if let Ok(num) = cap[1].parse::<u32>() {
                turn_anchor.entry(num).or_insert_with(|| first_id.clone());
            }
        }
        let base = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
        if base.len() >= 4 {
            stem_anchor
                .entry(base.clone())
                .or_insert_with(|| first_id.clone());
            if let Some((stem, _)) = base.rsplit_once('.') {
                if stem.len() >= 5 {
                    stem_anchor
                        .entry(stem.to_string())
                        .or_insert_with(|| first_id.clone());
                }
            }
        }
    }

    let mut edge_map: HashMap<(String, String, &'static str), f32> = HashMap::new();
    let mut add_edge = |src: &str, dst: &str, kind: &'static str, weight: f32| {
        if src == dst {
            return;
        }
        let entry = edge_map
            .entry((src.to_string(), dst.to_string(), kind))
            .or_insert(0.0);
        if weight > *entry {
            *entry = weight;
        }
    };

    let mut arxiv_clusters: HashMap<String, Vec<String>> = HashMap::new();

    for (doc_idx, path) in doc_order.iter().enumerate() {
        let Some(chunks) = by_doc.get(path) else {
            continue;
        };
        let first_id = &chunks[0].0;
        for i in 0..chunks.len() {
            let cur_id = &chunks[i].0;
            let body = &chunks[i].2;
            if i > 0 {
                let prev_id = &chunks[i - 1].0;
                add_edge(prev_id, cur_id, "doc_section", 1.6);
                add_edge(cur_id, prev_id, "doc_section", 1.2);
                if i > 1 {
                    add_edge(cur_id, first_id, "doc_section", 1.0);
                }
            }

            // Explicit `mem:<16hex>` references inside body.
            for m in mem_ref_re.find_iter(body) {
                let target = m.as_str();
                if all_ids.contains(target) {
                    add_edge(cur_id, target, "doc_ref", 1.8);
                    add_edge(target, cur_id, "doc_ref", 1.1);
                }
            }
            // Explicit `turno N` / `turn N` / `t47` references inside body.
            for cap in turn_num_re.captures_iter(body) {
                if let Ok(num) = cap[1].parse::<u32>() {
                    if let Some(target) = turn_anchor.get(&num) {
                        if target != first_id {
                            add_edge(cur_id, target, "doc_ref", 1.6);
                        }
                    }
                }
            }
            // Collect arXiv IDs for cross-document paper clustering.
            for cap in arxiv_re.captures_iter(body) {
                let aid = cap[1].to_ascii_lowercase();
                let list = arxiv_clusters.entry(aid).or_default();
                if !list.contains(cur_id) {
                    list.push(cur_id.clone());
                }
            }
        }

        // Sequential narrative chain to next document (`turno_047 -> turno_048`).
        if let Some(next_path) = doc_order.get(doc_idx + 1) {
            if let Some(next_first) = by_doc.get(next_path).and_then(|c| c.first()) {
                let last_id = &chunks.last().unwrap().0;
                add_edge(last_id, &next_first.0, "doc_next", 0.85);
                add_edge(first_id, &next_first.0, "doc_next", 0.65);
                add_edge(&next_first.0, last_id, "doc_prev", 0.65);
            }
        }
    }

    for members in arxiv_clusters.values() {
        if (2..=12).contains(&members.len()) {
            let hub = &members[0];
            for other in members.iter().skip(1) {
                add_edge(hub, other, "doc_ref", 1.4);
                add_edge(other, hub, "doc_ref", 1.4);
            }
        }
    }

    let edges: Vec<NewCodeEdge> = edge_map
        .into_iter()
        .map(|((src_mem_id, dst_mem_id, kind), weight)| NewCodeEdge {
            project: project.to_string(),
            src_mem_id,
            dst_mem_id,
            edge_kind: kind.to_string(),
            weight,
        })
        .collect();

    let total_edges = edges.len();
    for batch in edges.chunks(500) {
        store::insert_edges(pool, batch).await?;
    }
    Ok(total_edges)
}

/// Spawn an asynchronous background job to embed pending blocks (or re-embed
/// legacy `<1024d` blocks when `upgrade_legacy` is true) for `project` (or all
/// projects when `project` is `None`), reporting live batch progress in
/// `gateway.activity`.
pub fn spawn_reembed_job(gateway: Gateway, project: Option<String>, upgrade_legacy: bool) -> u64 {
    let label = project.clone().unwrap_or_else(|| "*".to_string());
    let job_id = gateway
        .activity
        .start_job(&label, "reembed_1024d", "scanning blocks", 0);

    tokio::spawn(async move {
        let Some(client) = gateway.embed_client() else {
            gateway
                .activity
                .finish_job(job_id, false, 0, Some("embedder is disabled".to_string()));
            return;
        };
        let target_dim = client.dimension().min(i16::MAX as usize) as i16;
        let rows = sqlx::query_as::<_, crate::db::models::MemoryBlock>(
            r#"
            SELECT mb.mem_id, mb.project, mb.source_kind, mb.path, mb.symbol,
                   mb.line_start, mb.line_end, mb.raw_content, mb.folded_summary,
                   mb.content_sha256, mb.embedding, mb.priority, mb.session_id, mb.created_at
            FROM memory_blocks mb
            WHERE ($1::text IS NULL OR mb.project = $1)
              AND NOT (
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
                 OR ($2::bool AND COALESCE(mb.embedding_dim, 512) < $3)
              )
            ORDER BY mb.project ASC, mb.created_at ASC
            "#,
        )
        .bind(project.as_deref())
        .bind(upgrade_legacy)
        .bind(target_dim)
        .fetch_all(&gateway.pool)
        .await;

        let blocks = match rows {
            Ok(b) => b,
            Err(e) => {
                gateway
                    .activity
                    .finish_job(job_id, false, 0, Some(format!("query failed: {e}")));
                return;
            }
        };

        let total = blocks.len();
        gateway
            .activity
            .update_job(job_id, 0, total, Some("embedding sub-chunks (1024d)"));
        if total == 0 {
            gateway.activity.finish_job(
                job_id,
                true,
                0,
                Some("all blocks and sub-chunks already embedded".to_string()),
            );
            return;
        }

        let bank = crate::csls::ensure_query_bank(&gateway.pool, &client)
            .await
            .ok()
            .flatten();

        let mut done = 0usize;
        // 24 blocks/batch (~130-220 sub-chunks on legacy >600c blocks):
        // sent in batched HTTP `embed_documents` requests and committed per
        // batch in a short transaction so backfill is resumable on interruption.
        for batch in blocks.chunks(24) {
            crate::embed::defer_while_llm_active(&gateway.activity, &gateway.runtime).await;
            let target_chars = gateway.config().chunk_target_chars;
            let jobs: Vec<crate::embed::EmbedJob> = batch
                .iter()
                .map(|b| crate::embed::EmbedJob::from_memory_block_with_target(b, target_chars))
                .filter(|j| !j.chunks.is_empty())
                .collect();
            if jobs.is_empty() {
                continue;
            }

            match crate::embed::encode_jobs_with_client_and_bank(&client, &jobs, bank.as_deref())
                .await
            {
                Ok(encoded) => {
                    match store::replace_block_chunks_and_centroids(&gateway.pool, &encoded).await {
                        Ok(saved) => {
                            done += saved;
                        }
                        Err(e) => {
                            gateway.activity.finish_job(
                                job_id,
                                false,
                                done,
                                Some(format!("db commit failed at {done}/{total}: {e}")),
                            );
                            return;
                        }
                    }
                    gateway.activity.update_job(
                        job_id,
                        done,
                        total,
                        Some("embedding sub-chunks (1024d)"),
                    );
                }
                Err(e) => {
                    gateway.activity.finish_job(
                        job_id,
                        false,
                        done,
                        Some(format!("embedder failed at {done}/{total}: {e}")),
                    );
                    return;
                }
            }
        }

        gateway.activity.finish_job(
            job_id,
            true,
            done,
            Some(format!("embedded {done}/{total} blocks ({target_dim}d)")),
        );
    });

    job_id
}

// ── helpers ────────────────────────────────────────────────────────────────

async fn propagate(
    root: &Path,
    gateway: &Gateway,
    project: &str,
    changed: &[String],
    deleted: &[String],
) -> Result<usize, GatewayError> {
    if changed.is_empty() && deleted.is_empty() {
        return Ok(0);
    }
    // Facts may store paths relative (`src/lib.rs`) or anchored to the root.
    // Both spellings are handed to the ledger so either convention matches.
    let mut paths: Vec<String> = Vec::new();
    for rel in changed.iter().chain(deleted.iter()) {
        paths.push(rel.clone());
        paths.push(root.join(rel).to_string_lossy().to_string());
    }
    paths.sort();
    paths.dedup();
    let ids = truth::propagate_stale(&gateway.pool, project, &paths).await?;
    if !ids.is_empty() {
        tracing::info!(
            project,
            facts = ids.len(),
            files = changed.len() + deleted.len(),
            "marked facts STALE after reindex"
        );
    }
    Ok(ids.len())
}

fn rel_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Path filter shared by the full walker and the watcher: recognised language,
/// and no skipped directory anywhere in the path (a deleted file no longer has
/// walker metadata, so the component check has to happen here).
pub(crate) fn is_source_path(path: &Path) -> bool {
    if path.components().any(|component| {
        component
            .as_os_str()
            .to_str()
            .is_some_and(|name| SKIP_DIRS.contains(&name))
    }) {
        return false;
    }
    Language::from_path(path).is_some()
}

fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// Bounded UTF-8 reader that caps allocations at `max_file_bytes + 1` (closing
/// the `metadata().len()` -> `read()` TOCTOU window) and rejects any NUL
/// (`0x00`) bytes across ALL file types so PostgreSQL `TEXT` never fails.
fn read_bounded_utf8_no_nul(path: &Path, max_file_bytes: u64) -> Option<String> {
    use std::io::Read;

    let file = std::fs::File::open(path).ok()?;
    let cap = max_file_bytes.saturating_add(1);
    let initial_cap = file
        .metadata()
        .ok()
        .map(|m| m.len().min(cap) as usize)
        .unwrap_or(0);
    let mut bytes = Vec::with_capacity(initial_cap);
    if file.take(cap).read_to_end(&mut bytes).is_err() {
        return None;
    }
    if bytes.len() as u64 > max_file_bytes || bytes.contains(&0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_reader_rejects_nul_bytes_and_oversized_growth() {
        let dir = std::env::temp_dir().join(format!("sfoltire-bounded-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let nul_py = dir.join("bad.py");
        std::fs::write(&nul_py, b"def f():\n    return '\0'\n").unwrap();
        assert!(read_bounded_utf8_no_nul(&nul_py, 1024).is_none());

        let exact = dir.join("exact.rs");
        std::fs::write(&exact, b"fn ok() {}\n").unwrap();
        assert_eq!(
            read_bounded_utf8_no_nul(&exact, 11).as_deref(),
            Some("fn ok() {}\n")
        );
        // Simulate TOCTOU growth past `max_file_bytes` after an initial smaller stat.
        assert!(read_bounded_utf8_no_nul(&exact, 10).is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn research_extensions_require_explicit_opt_in() {
        let mut req = IndexRequest::new(".", "test");
        let files = [
            "fit.do",
            "util.ado",
            "calc.mata",
            "fit.R",
            "fit.r",
            "report.Rmd",
            "paper.tex",
            "refs.bib",
            "paper.sty",
            "pull.SQL",
            "report.qmd",
        ];
        for include_docs in [false, true] {
            req.include_docs = include_docs;
            for enabled in [false, true] {
                req.include_research_docs = enabled;
                for file in files {
                    assert_eq!(req.includes_document(Path::new(file)), enabled, "{file}");
                }
                for file in ["notes.md", "notes.txt", "notes.rst"] {
                    assert_eq!(req.includes_document(Path::new(file)), include_docs);
                }
                for file in [
                    "rows.dta",
                    "data.RData",
                    "data.rds",
                    "rows.csv",
                    "db.sql.gz",
                    "README",
                ] {
                    assert!(!req.includes_document(Path::new(file)), "{file}");
                }
            }
        }
    }

    #[test]
    fn research_document_chunks_preserve_source_lines() {
        let mut req = IndexRequest::new(".", "test");
        req.chunk_chars = 400;
        req.chunk_overlap = 50;
        let source = "-- résumé\r\n".repeat(60) + "SELECT 'β' AS slope;\r\n";
        let unit = parse_doc_unit("query.sql", &source, "test", 0, source.len() as i64, &req);
        assert!(unit.blocks.len() > 1);
        let last = unit.blocks.last().unwrap();
        assert_eq!(last.path, "query.sql");
        let lines = source.lines().count();
        assert_eq!(last.line_end as usize, lines);
        assert_eq!(
            last.line_start as usize,
            lines + 1 - last.raw_content.lines().count()
        );
        assert!(last.raw_content.ends_with("SELECT 'β' AS slope;\r\n"));
    }

    #[test]
    fn small_symbols_are_one_chunk() {
        let ranges = split_chunks("fn main() {}", 1_600, 260);
        assert_eq!(ranges, vec![0..12]);
    }

    #[test]
    fn long_symbols_are_split_with_overlap_and_stay_inside_the_input() {
        let mut source = String::from("fn huge() {\n");
        for i in 0..600 {
            source.push_str(&format!("    let value_{i} = compute({i}) + {i};\n"));
        }
        source.push_str("}\n");
        let ranges = split_chunks(&source, 1_600, 260);
        assert!(ranges.len() > 1, "expected chunking, got {ranges:?}");
        assert_eq!(ranges[0].start, 0);
        assert_eq!(ranges.last().unwrap().end, source.len());
        for window in ranges.windows(2) {
            assert!(window[1].start < window[0].end, "chunks must overlap");
            assert!(window[1].start >= window[0].start);
        }
        for range in &ranges {
            assert!(range.end > range.start);
            assert!(range.end - range.start <= 1_600);
            assert!(source.is_char_boundary(range.start));
            assert!(source.is_char_boundary(range.end));
            assert!(!source[range.clone()].trim().is_empty());
        }
    }

    #[test]
    fn chunking_never_splits_a_utf8_codepoint() {
        let source = "é".repeat(2_000);
        for range in split_chunks(&source, 1_600, 260) {
            assert!(source.is_char_boundary(range.start));
            assert!(source.is_char_boundary(range.end));
        }
    }

    #[test]
    fn oversized_symbols_get_chunk_ids_and_line_ranges() {
        let mut source = String::from("pub fn big() {\n");
        for i in 0..400 {
            source.push_str(&format!("    let x_{i} = {i};\n"));
        }
        source.push_str("}\n");
        let req = IndexRequest::new(std::env::temp_dir(), "proj");
        let unit = parse_unit(
            "src/big.rs",
            &source,
            Language::Rust,
            "proj",
            1,
            source.len() as i64,
            &req,
        );
        let chunks: Vec<_> = unit
            .blocks
            .iter()
            .filter(|b| b.symbol.starts_with("big#") || b.symbol == "big")
            .collect();
        assert!(chunks.len() > 1, "expected >1 chunk, got {}", chunks.len());
        let main = chunks.iter().find(|b| b.symbol == "big").unwrap();
        assert_eq!(
            main.mem_id,
            FoldedBlock::symbol_mem_id("proj", "src/big.rs", "big", 0)
        );
        let mut ids: HashSet<String> = HashSet::new();
        for (i, chunk) in chunks.iter().enumerate() {
            assert!(
                ids.insert(chunk.mem_id.clone()),
                "duplicate chunk id at {i}"
            );
            assert!(chunk.line_start >= 1);
            assert!(chunk.line_end >= chunk.line_start);
        }
        // Chunk 0 is the edge target; continuations use their own ids.
        assert!(chunks.iter().skip(1).all(|b| b.symbol.contains('#')));
    }
}
