//! Hybrid Small-to-Big sub-chunking for `memory_block_chunks`.
//!
//! Design:
//! * **Code** (`treesitter::Language::from_path`):
//!   - Individual AST symbol blocks (`!symbol.is_empty()`): 1 chunk when `<= 1200`
//!     Unicode chars; otherwise overlapping line-aligned windows (`<= 1200` chars,
//!     `200` overlap) carrying the symbol declaration signature on continuations.
//!   - Indexed file root blocks (`mem_id == file_mem_id(project, path)` and
//!     `symbol.is_empty()`): 1 header/imports chunk when the file's AST yielded
//!     at least one symbol (since `indexer` already emits dedicated `symbol_mem_id`
//!     rows); full-file sub-chunking when the AST yielded `0` symbols.
//!   - Session-folded code reads (`mem_id != file_mem_id`, `symbol.is_empty()`):
//!     in-memory `tree-sitter` parse decomposing oversized `impl`/`class`
//!     containers into leaf methods + top-level gaps (`<= 1200` chars each).
//! * **Prose / tool / bash / logs**:
//!   - Focused `450..=600` Unicode char windows (`~20%` overlap), breaking cleanly
//!     in priority order: `\n\n` → `\n` → sentence end (`. `, `? `, `! `, `。`,
//!     `！`, `？`, `；`) → whitespace → valid UTF-8 codepoint boundary.
//!   - Contextual prefix `{path}\n{symbol}\n` prepended to `embed_text`.
//! * **Cap (`MAX_CHUNKS_PER_BLOCK = 32`)**:
//!   - With an effective ~480-char stride, 32 chunks cover ~15.4K chars end-to-end.
//!   - Huge logs/dumps beyond that ceiling (up to 200 KB+) deliberately drop
//!     unremarkable middle lines while deterministically keeping `4` head chunks +
//!     `4` tail chunks + highest-density `is_error_signal_line` chunks + uniform
//!     stride across the remaining middle span.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::Path;

use pgvector::HalfVector;
use sfoltire_core::FoldedBlock;

use crate::db::models::{MemoryBlock, NewMemoryBlock, EMBED_TEXT_MAX_CHARS};
use crate::embed::{to_storage_halfvec, PG_EMBED_DIM};
use crate::treesitter::{self, Language, ParsedSymbol};

pub const DEFAULT_PROSE_CHUNK_TARGET_CHARS: usize = 800;
pub const MIN_PROSE_CHUNK_TARGET_CHARS: usize = 300;
pub const MAX_PROSE_CHUNK_TARGET_CHARS: usize = 1_400;

pub const PROSE_CHUNK_MIN_FLOOR_CHARS: usize = 600;
pub const PROSE_CHUNK_MAX_CHARS: usize = DEFAULT_PROSE_CHUNK_TARGET_CHARS;
pub const PROSE_CHUNK_OVERLAP_CHARS: usize = 144;

/// Resolve `(min_floor_chars, max_chars, overlap_chars)` for prose/log/tool
/// sub-chunking from a configurable target length (`SFOLTIRE_CHUNK_TARGET_CHARS`,
/// clamped to `300..=1400`, overlap ~18% capped at `160` chars).
pub fn prose_chunk_params(target_chars: usize) -> (usize, usize, usize) {
    let max_c = target_chars.clamp(MIN_PROSE_CHUNK_TARGET_CHARS, MAX_PROSE_CHUNK_TARGET_CHARS);
    let min_floor = (max_c * 3) / 4;
    let overlap = ((max_c * 18) / 100).min(160);
    (min_floor, max_c, overlap)
}

pub const CODE_CHUNK_MAX_CHARS: usize = 1_200;
pub const CODE_CHUNK_OVERLAP_CHARS: usize = 200;

/// Maximum sub-chunks persisted per `memory_blocks` row.
///
/// Covers ~15,480 Unicode chars of prose/logs completely (~480-char stride). Blocks
/// larger than ~15.5K chars intentionally omit routine middle sections and instead
/// retain 4 head chunks, 4 tail chunks, top error-bearing chunks, and uniform middle
/// stride samples in monotonic line order.
pub const MAX_CHUNKS_PER_BLOCK: usize = 32;

const HEAD_KEEP: usize = 4;
const TAIL_KEEP: usize = 4;
const MAX_ERROR_MIDDLE_SLOTS: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedChunk {
    pub chunk_idx: i16,
    pub line_start: i32,
    pub line_end: i32,
    pub chunk_chars: i32,
    pub embed_text: String,
}

#[derive(Debug, Clone, Copy)]
pub struct ChunkInput<'a> {
    pub mem_id: &'a str,
    pub project: &'a str,
    pub path: &'a str,
    pub symbol: &'a str,
    pub block_line_start: i32,
    pub raw_content: &'a str,
    pub folded_summary: &'a str,
}

#[derive(Debug, Clone)]
struct RawChunkSpan {
    range: Range<usize>,
    symbol: String,
    sig_hint: String,
}

pub fn chunk_new_block(block: &NewMemoryBlock) -> Vec<PreparedChunk> {
    chunk_new_block_with_target(block, DEFAULT_PROSE_CHUNK_TARGET_CHARS)
}

pub fn chunk_new_block_with_target(
    block: &NewMemoryBlock,
    prose_target_chars: usize,
) -> Vec<PreparedChunk> {
    let clean_raw = sfoltire_core::redact_secrets_cow(&block.raw_content);
    let clean_summary = sfoltire_core::redact_secrets_cow(&block.folded_summary);
    chunk_block_with_target(
        ChunkInput {
            mem_id: &block.mem_id,
            project: &block.project,
            path: &block.path,
            symbol: &block.symbol,
            block_line_start: block.line_start,
            raw_content: &clean_raw,
            folded_summary: &clean_summary,
        },
        prose_target_chars,
    )
}

pub fn chunk_memory_block(block: &MemoryBlock) -> Vec<PreparedChunk> {
    chunk_memory_block_with_target(block, DEFAULT_PROSE_CHUNK_TARGET_CHARS)
}

pub fn chunk_memory_block_with_target(
    block: &MemoryBlock,
    prose_target_chars: usize,
) -> Vec<PreparedChunk> {
    chunk_block_with_target(
        ChunkInput {
            mem_id: &block.mem_id,
            project: &block.project,
            path: &block.path,
            symbol: &block.symbol,
            block_line_start: block.line_start,
            raw_content: &block.raw_content,
            folded_summary: &block.folded_summary,
        },
        prose_target_chars,
    )
}

pub fn chunk_block(input: ChunkInput<'_>) -> Vec<PreparedChunk> {
    chunk_block_with_target(input, DEFAULT_PROSE_CHUNK_TARGET_CHARS)
}

/// Returns true when a block is a bare folded `media/image/*` placeholder with
/// only dimensions/vision-token/sha256 metadata and no real caption, OCR, or
/// user description. Such stubs carry zero semantic signal and should be skipped
/// by the embedder.
pub fn is_empty_media_image_stub(path: &str, raw_content: &str) -> bool {
    let path_low = path.trim().to_ascii_lowercase();
    if !path_low.starts_with("media/image/") {
        return false;
    }
    let trimmed = raw_content.trim();
    if trimmed.is_empty() {
        return true;
    }
    // Any multi-line payload (e.g. `\ncontext: ...` or OCR text) has real signal.
    if trimmed.contains('\n') || trimmed.chars().count() > 240 {
        return false;
    }
    let low = trimmed.to_ascii_lowercase();
    (low.starts_with("media attachment image/") && low.contains("sha256="))
        || (low.starts_with("[folded:image ") && low.ends_with(']'))
}

pub fn chunk_block_with_target(
    input: ChunkInput<'_>,
    prose_target_chars: usize,
) -> Vec<PreparedChunk> {
    let source = input.raw_content;
    let base_line = input.block_line_start.max(1) as usize;

    if is_empty_media_image_stub(input.path, source) {
        return Vec::new();
    }

    if source.trim().is_empty() {
        let fallback_text = format_embed_text(
            input.path,
            input.symbol,
            input.folded_summary.trim(),
            "",
            true,
        );
        return vec![PreparedChunk {
            chunk_idx: 0,
            line_start: base_line as i32,
            line_end: base_line as i32,
            chunk_chars: 0,
            embed_text: fallback_text,
        }];
    }

    let code_lang = (!input.path.is_empty())
        .then(|| Language::from_path(Path::new(input.path)))
        .flatten();

    let raw_spans = match code_lang {
        Some(lang) => build_code_spans(&input, lang),
        None => build_prose_spans(&input, prose_target_chars),
    };

    let selected = cap_raw_chunks(source, raw_spans);
    let include_summary_on_single = selected.len() == 1;

    selected
        .into_iter()
        .enumerate()
        .map(|(idx, span)| {
            let body = &source[span.range.clone()];
            let rel_start = line_offset_at(source, span.range.start);
            let rel_end = line_offset_at(source, span.range.end.saturating_sub(1));
            let line_start = (base_line + rel_start).min(i32::MAX as usize) as i32;
            let line_end = (base_line + rel_end.max(rel_start)).min(i32::MAX as usize) as i32;
            let effective_body = if !span.sig_hint.is_empty() {
                format!("{}\n{body}", span.sig_hint)
            } else {
                body.to_string()
            };
            let embed_text = format_embed_text(
                input.path,
                &span.symbol,
                input.folded_summary.trim(),
                &effective_body,
                include_summary_on_single,
            );
            PreparedChunk {
                chunk_idx: idx.min(i16::MAX as usize) as i16,
                line_start,
                line_end,
                chunk_chars: body.chars().count().min(i32::MAX as usize) as i32,
                embed_text,
            }
        })
        .collect()
}

/// Compute a unit-norm 1024d `HalfVector` centroid across one block's raw chunk
/// embeddings, reusing `embed::to_storage_halfvec` for both per-chunk L2
/// normalization and final L2 renormalization.
pub fn centroid_halfvec(raw_vectors: &[Vec<f32>]) -> Option<(HalfVector, i16)> {
    if raw_vectors.is_empty() {
        return None;
    }
    if raw_vectors.len() == 1 {
        return Some(to_storage_halfvec(&raw_vectors[0]));
    }
    let mut acc = vec![0.0f32; PG_EMBED_DIM];
    let mut first_raw_dim: i16 = 0;
    for (idx, vec) in raw_vectors.iter().enumerate() {
        let (hv, raw_dim) = to_storage_halfvec(vec);
        if idx == 0 {
            first_raw_dim = raw_dim;
        }
        for (dst, src) in acc.iter_mut().zip(hv.as_slice().iter()) {
            *dst += src.to_f32();
        }
    }
    let (centroid_hv, _) = to_storage_halfvec(&acc);
    Some((centroid_hv, first_raw_dim))
}

fn build_code_spans(input: &ChunkInput<'_>, lang: Language) -> Vec<RawChunkSpan> {
    let source = input.raw_content;

    // 1. Individual AST symbol block (`!symbol.is_empty()`).
    if !input.symbol.is_empty() {
        return split_symbol_body_spans(source, 0..source.len(), input.symbol);
    }

    let parsed = treesitter::parse(lang, source);
    let valid_syms: Vec<&ParsedSymbol> = parsed
        .symbols
        .iter()
        .filter(|s| {
            s.start_byte < s.end_byte
                && s.end_byte <= source.len()
                && source.is_char_boundary(s.start_byte)
                && source.is_char_boundary(s.end_byte)
                && !source[s.start_byte..s.end_byte].trim().is_empty()
        })
        .collect();

    // 2. Indexed file root block (`file_mem_id`): keep 1 header/imports chunk
    //    only when the AST emitted symbol blocks for this file; otherwise
    //    sub-chunk the whole file so 0-symbol files stay searchable end-to-end.
    let is_indexed_file_root = !input.path.is_empty()
        && input.mem_id == FoldedBlock::file_mem_id(input.project, input.path);
    if is_indexed_file_root {
        if !valid_syms.is_empty() {
            let first_sym_start = valid_syms.iter().map(|s| s.start_byte).min().unwrap_or(0);
            let max_header_byte = char_limit_byte(source, CODE_CHUNK_MAX_CHARS);
            let header_end = if first_sym_start > 0 && !source[..first_sym_start].trim().is_empty()
            {
                snap_code_cut(source, 0, first_sym_start.min(max_header_byte))
            } else {
                snap_code_cut(source, 0, source.len().min(max_header_byte))
            };
            let end = header_end.max(first_non_empty_end(source));
            return vec![RawChunkSpan {
                range: 0..end,
                symbol: String::new(),
                sig_hint: String::new(),
            }];
        }
        return split_code_ranges(source, 0..source.len())
            .into_iter()
            .map(|range| RawChunkSpan {
                range,
                symbol: String::new(),
                sig_hint: String::new(),
            })
            .collect();
    }

    // 3. Session-folded code read (`mem_id != file_mem_id`, `symbol == ""`).
    if valid_syms.is_empty() {
        return split_code_ranges(source, 0..source.len())
            .into_iter()
            .map(|range| RawChunkSpan {
                range,
                symbol: String::new(),
                sig_hint: String::new(),
            })
            .collect();
    }

    let chosen = select_non_overlapping_symbols(source, &valid_syms);
    let mut out = Vec::new();
    let mut cursor = 0usize;

    for sym in chosen {
        if sym.start_byte > cursor && !source[cursor..sym.start_byte].trim().is_empty() {
            for r in split_code_ranges(source, cursor..sym.start_byte) {
                if !source[r.clone()].trim().is_empty() {
                    out.push(RawChunkSpan {
                        range: r,
                        symbol: String::new(),
                        sig_hint: String::new(),
                    });
                }
            }
        }
        if sym.end_byte > cursor {
            let start = sym.start_byte.max(cursor);
            if start < sym.end_byte && !source[start..sym.end_byte].trim().is_empty() {
                out.extend(split_symbol_body_spans(
                    source,
                    start..sym.end_byte,
                    &sym.name,
                ));
            }
            cursor = sym.end_byte;
        }
    }

    if cursor < source.len() && !source[cursor..].trim().is_empty() {
        for r in split_code_ranges(source, cursor..source.len()) {
            if !source[r.clone()].trim().is_empty() {
                out.push(RawChunkSpan {
                    range: r,
                    symbol: String::new(),
                    sig_hint: String::new(),
                });
            }
        }
    }

    if out.is_empty() {
        out.push(RawChunkSpan {
            range: 0..source.len(),
            symbol: String::new(),
            sig_hint: String::new(),
        });
    }
    out
}

/// Decompose oversized container symbols (`impl` / `class` > 1200 chars) into
/// their inner methods while keeping compact symbols intact without overlap.
fn select_non_overlapping_symbols<'a>(
    source: &str,
    syms: &[&'a ParsedSymbol],
) -> Vec<&'a ParsedSymbol> {
    let mut ordered: Vec<&'a ParsedSymbol> = syms.to_vec();
    ordered.sort_by(|a, b| {
        a.start_byte
            .cmp(&b.start_byte)
            .then_with(|| b.end_byte.cmp(&a.end_byte))
    });

    let mut picked: Vec<&'a ParsedSymbol> = Vec::new();
    for (i, cand) in ordered.iter().enumerate() {
        let span_chars = source[cand.start_byte..cand.end_byte].chars().count();
        let has_inner_child = span_chars > CODE_CHUNK_MAX_CHARS
            && ordered[i + 1..].iter().any(|other| {
                other.start_byte >= cand.start_byte
                    && other.end_byte <= cand.end_byte
                    && (other.start_byte > cand.start_byte || other.end_byte < cand.end_byte)
            });
        if has_inner_child {
            continue;
        }
        if picked
            .last()
            .is_some_and(|prev| cand.end_byte <= prev.end_byte)
        {
            continue;
        }
        picked.push(*cand);
    }
    picked
}

fn split_symbol_body_spans(
    source: &str,
    span: Range<usize>,
    symbol_name: &str,
) -> Vec<RawChunkSpan> {
    let slice = &source[span.clone()];
    let sub_ranges = split_code_ranges(slice, 0..slice.len());
    let sig = if sub_ranges.len() > 1 {
        symbol_signature_line(slice)
    } else {
        String::new()
    };
    sub_ranges
        .into_iter()
        .enumerate()
        .map(|(idx, r)| RawChunkSpan {
            range: (span.start + r.start)..(span.start + r.end),
            symbol: symbol_name.to_string(),
            sig_hint: if idx > 0 { sig.clone() } else { String::new() },
        })
        .collect()
}

fn split_code_ranges(source: &str, outer: Range<usize>) -> Vec<Range<usize>> {
    let sub = &source[outer.clone()];
    split_code_char_ranges(sub, CODE_CHUNK_MAX_CHARS, CODE_CHUNK_OVERLAP_CHARS)
        .into_iter()
        .map(|r| (outer.start + r.start)..(outer.start + r.end))
        .collect()
}

fn split_code_char_ranges(s: &str, max_chars: usize, overlap_chars: usize) -> Vec<Range<usize>> {
    if s.is_empty() {
        return Vec::new();
    }
    let offs = char_offsets(s);
    let n_chars = offs.len() - 1;
    let max_c = max_chars.max(200);
    if n_chars <= max_c {
        return std::iter::once(0..s.len()).collect();
    }
    let overlap_c = overlap_chars.min(max_c / 2);
    let mut ranges = Vec::new();
    let mut start_c = 0usize;
    while start_c < n_chars {
        let start_b = offs[start_c];
        let hard_end_c = (start_c + max_c).min(n_chars);
        let mut end_b = offs[hard_end_c];
        if hard_end_c < n_chars {
            let floor_b = offs[(start_c + max_c * 3 / 4).min(hard_end_c)];
            if let Some(pos) = s[floor_b..end_b].rfind('\n') {
                let cand = floor_b + pos + 1;
                if cand > start_b {
                    end_b = cand;
                }
            }
        }
        ranges.push(start_b..end_b);
        let end_c = byte_to_char_idx(&offs, end_b);
        if end_c >= n_chars {
            break;
        }
        let mut next_c = end_c.saturating_sub(overlap_c);
        if next_c <= start_c {
            next_c = end_c;
        }
        start_c = next_c;
    }
    ranges
}

fn build_prose_spans(input: &ChunkInput<'_>, target_chars: usize) -> Vec<RawChunkSpan> {
    let (min_floor, max_chars, overlap) = prose_chunk_params(target_chars);
    split_prose_ranges(input.raw_content, min_floor, max_chars, overlap)
        .into_iter()
        .map(|range| RawChunkSpan {
            range,
            symbol: input.symbol.to_string(),
            sig_hint: String::new(),
        })
        .collect()
}

/// Split prose/logs/tool output into focused `450..=600` Unicode char windows
/// (~20% overlap), preferring `\n\n` → `\n` → sentence end → space → UTF-8 boundary.
pub fn split_prose_ranges(
    s: &str,
    min_floor_chars: usize,
    max_chars: usize,
    overlap_chars: usize,
) -> Vec<Range<usize>> {
    if s.is_empty() {
        return Vec::new();
    }
    let offs = char_offsets(s);
    let n_chars = offs.len() - 1;
    let max_c = max_chars.max(64);
    let floor_delta = min_floor_chars.min(max_c * 4 / 5).max(max_c / 2);
    let overlap_c = overlap_chars.min(max_c / 2);

    if n_chars <= max_c {
        return std::iter::once(0..s.len()).collect();
    }

    let mut ranges = Vec::new();
    let mut start_c = 0usize;
    while start_c < n_chars {
        let start_b = offs[start_c];
        let hard_end_c = (start_c + max_c).min(n_chars);
        if hard_end_c >= n_chars {
            if !s[start_b..s.len()].trim().is_empty() || ranges.is_empty() {
                ranges.push(start_b..s.len());
            }
            break;
        }
        let floor_c = (start_c + floor_delta).min(hard_end_c);
        let end_b = find_clean_prose_break(s, start_b, offs[floor_c], offs[hard_end_c]);
        ranges.push(start_b..end_b);
        let end_c = byte_to_char_idx(&offs, end_b);
        if end_c >= n_chars {
            break;
        }

        let raw_next_c = end_c.saturating_sub(overlap_c);
        let aligned_next_b = align_overlap_start(s, start_b, offs[raw_next_c], end_b);
        let next_c = byte_to_char_idx(&offs, aligned_next_b);
        start_c = if next_c > start_c { next_c } else { end_c };
    }
    ranges
}

fn find_clean_prose_break(s: &str, start: usize, floor: usize, hard_end: usize) -> usize {
    if floor >= hard_end {
        return hard_end.max(next_char_end(s, start));
    }
    let window = &s[floor..hard_end];

    // 1. Paragraph break (`\n\n`).
    if let Some(pos) = window.rfind("\n\n") {
        let candidate = floor + pos + 2;
        if candidate > start {
            return candidate;
        }
    }
    // 2. Single newline (`\n`).
    if let Some(pos) = window.rfind('\n') {
        let candidate = floor + pos + 1;
        if candidate > start {
            return candidate;
        }
    }
    // 3. Sentence boundary (Latin + CJK punctuation).
    if let Some(candidate) = rfind_sentence_end(window).map(|off| floor + off) {
        if candidate > start {
            return candidate;
        }
    }
    // 4. Word whitespace boundary.
    if let Some((pos, ch)) = window
        .char_indices()
        .rev()
        .find(|&(_, ch)| ch.is_whitespace())
    {
        let candidate = floor + pos + ch.len_utf8();
        if candidate > start {
            return candidate;
        }
    }
    // 5. Valid UTF-8 boundary.
    hard_end.max(next_char_end(s, start))
}

fn rfind_sentence_end(window: &str) -> Option<usize> {
    let mut best: Option<usize> = None;
    for pat in [
        ". ", "? ", "! ", ".\n", "?\n", "!\n", "。", "！", "？", "；",
    ] {
        if let Some(pos) = window.rfind(pat) {
            let end = pos + pat.len();
            if best.is_none_or(|cur| end > cur) {
                best = Some(end);
            }
        }
    }
    best
}

fn align_overlap_start(s: &str, prev_start: usize, raw_next: usize, prev_end: usize) -> usize {
    if raw_next <= prev_start || raw_next >= prev_end {
        return raw_next;
    }
    let lookahead_end = snap_char_boundary_down(s, (raw_next + 32).min(prev_end));
    if raw_next > 0 && !s[..raw_next].ends_with(char::is_whitespace) {
        for (off, ch) in s[raw_next..lookahead_end].char_indices() {
            if ch.is_whitespace() {
                let candidate = raw_next + off + ch.len_utf8();
                if candidate > prev_start && candidate < prev_end {
                    return candidate;
                }
                break;
            }
        }
    }
    raw_next
}

fn cap_raw_chunks(source: &str, spans: Vec<RawChunkSpan>) -> Vec<RawChunkSpan> {
    let total = spans.len();
    if total <= MAX_CHUNKS_PER_BLOCK {
        return spans;
    }

    let mut chosen = BTreeSet::new();
    for idx in 0..HEAD_KEEP.min(total) {
        chosen.insert(idx);
    }
    for idx in total.saturating_sub(TAIL_KEEP)..total {
        chosen.insert(idx);
    }

    let mid_start = HEAD_KEEP.min(total);
    let mid_end = total.saturating_sub(TAIL_KEEP);
    if mid_start < mid_end && chosen.len() < MAX_CHUNKS_PER_BLOCK {
        let budget = MAX_CHUNKS_PER_BLOCK - chosen.len();
        let mut error_candidates: Vec<(usize, usize)> = (mid_start..mid_end)
            .filter_map(|idx| {
                let slice = &source[spans[idx].range.clone()];
                let err_lines = slice
                    .lines()
                    .filter(|line| {
                        let lower = line.trim_start().to_lowercase();
                        sfoltire_core::is_error_signal_line(&lower)
                    })
                    .count();
                (err_lines > 0).then_some((err_lines, idx))
            })
            .collect();
        error_candidates.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

        let err_cap = MAX_ERROR_MIDDLE_SLOTS.min(budget);
        for &(_, idx) in error_candidates.iter().take(err_cap) {
            chosen.insert(idx);
        }

        let remaining_slots = MAX_CHUNKS_PER_BLOCK.saturating_sub(chosen.len());
        if remaining_slots > 0 {
            let unselected: Vec<usize> = (mid_start..mid_end)
                .filter(|idx| !chosen.contains(idx))
                .collect();
            if unselected.len() <= remaining_slots {
                for idx in unselected {
                    chosen.insert(idx);
                }
            } else {
                for slot in 0..remaining_slots {
                    let pos = if remaining_slots == 1 {
                        unselected.len() / 2
                    } else {
                        slot * (unselected.len() - 1) / (remaining_slots - 1)
                    };
                    chosen.insert(unselected[pos]);
                }
            }
        }
    }

    chosen
        .into_iter()
        .take(MAX_CHUNKS_PER_BLOCK)
        .filter_map(|idx| spans.get(idx).cloned())
        .collect()
}

fn format_embed_text(
    path: &str,
    symbol: &str,
    summary: &str,
    body: &str,
    include_summary: bool,
) -> String {
    let mut out = String::with_capacity(path.len() + symbol.len() + body.len() + 64);
    let include_path = !path.is_empty() && !(include_summary && summary.contains(path));
    let include_symbol = !symbol.is_empty()
        && !(include_summary
            && (summary.starts_with(symbol) || summary.contains(&format!(" {symbol}"))));

    if include_path {
        out.push_str(path);
        out.push('\n');
    }
    if include_symbol {
        out.push_str(symbol);
        out.push('\n');
    }
    if include_summary && !summary.is_empty() && summary != body.trim() {
        out.push_str(summary);
        out.push('\n');
    }
    if !body.is_empty() {
        out.push_str(body);
    }
    sfoltire_core::truncate_chars(out.trim_end(), EMBED_TEXT_MAX_CHARS).to_string()
}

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

fn snap_code_cut(s: &str, start: usize, limit: usize) -> usize {
    let hard = snap_char_boundary_down(s, limit.min(s.len()));
    if hard >= s.len() {
        return s.len();
    }
    if let Some(pos) = s[start..hard].rfind('\n') {
        let cand = start + pos + 1;
        if cand > start {
            return cand;
        }
    }
    hard.max(next_char_end(s, start))
}

fn first_non_empty_end(s: &str) -> usize {
    next_char_end(s, 0)
}

fn next_char_end(s: &str, idx: usize) -> usize {
    if idx >= s.len() {
        return s.len();
    }
    s[idx..]
        .chars()
        .next()
        .map_or(s.len(), |ch| idx + ch.len_utf8())
}

fn char_offsets(s: &str) -> Vec<usize> {
    let mut offs: Vec<usize> = s.char_indices().map(|(i, _)| i).collect();
    offs.push(s.len());
    offs
}

fn byte_to_char_idx(offs: &[usize], byte_pos: usize) -> usize {
    match offs.binary_search(&byte_pos) {
        Ok(idx) => idx,
        Err(idx) => idx.min(offs.len().saturating_sub(1)),
    }
}

fn char_limit_byte(s: &str, max_chars: usize) -> usize {
    s.char_indices()
        .nth(max_chars)
        .map_or(s.len(), |(idx, _)| idx)
}

fn snap_char_boundary_down(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn line_offset_at(s: &str, byte_idx: usize) -> usize {
    s.as_bytes()[..byte_idx.min(s.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_multibyte_and_cjk_never_split_codepoints() {
        let mut prose = String::new();
        for i in 0..45 {
            prose.push_str(&format!(
                "Capítulo {i}: revisión técnica con ñ, áéíóú y emojis 🚀🦀。系统网关在长上下文中保持前缀缓存稳定，避免内存膨胀！查询需要精确定位到子块？\n"
            ));
        }
        let chunks = chunk_block(ChunkInput {
            mem_id: "mem:utf8test",
            project: "proj",
            path: "notes/multilang.txt",
            symbol: "sec_cjk",
            block_line_start: 10,
            raw_content: &prose,
            folded_summary: "multilang notes",
        });
        assert!(
            chunks.len() > 4,
            "expected multiple chunks, got {}",
            chunks.len()
        );
        for (i, ch) in chunks.iter().enumerate() {
            assert_eq!(ch.chunk_idx, i as i16);
            assert!(ch.chunk_chars > 0);
            assert!(ch.line_start >= 10);
            assert!(ch.line_end >= ch.line_start);
            assert!(
                ch.embed_text.starts_with("notes/multilang.txt\nsec_cjk\n"),
                "missing contextual prefix in chunk {i}: {}",
                ch.embed_text
            );
            assert!(ch.embed_text.chars().count() <= EMBED_TEXT_MAX_CHARS);
        }
    }

    #[test]
    fn prose_chunks_preserve_overlap_and_line_numbers() {
        let mut text = String::new();
        for p in 1..=30 {
            text.push_str(&format!(
                "Paragraph {p:02} discusses architectural invariant number {p:02} in detail so the window advances cleanly across lines.\n\n"
            ));
        }
        let ranges = split_prose_ranges(
            &text,
            PROSE_CHUNK_MIN_FLOOR_CHARS,
            PROSE_CHUNK_MAX_CHARS,
            PROSE_CHUNK_OVERLAP_CHARS,
        );
        assert!(
            ranges.len() >= 5,
            "expected >=5 chunks, got {}",
            ranges.len()
        );
        assert_eq!(ranges.first().unwrap().start, 0);
        assert_eq!(ranges.last().unwrap().end, text.len());
        for (idx, r) in ranges.iter().enumerate() {
            assert!(text.is_char_boundary(r.start));
            assert!(text.is_char_boundary(r.end));
            assert!(r.end > r.start);
            let char_len = text[r.clone()].chars().count();
            assert!(char_len <= PROSE_CHUNK_MAX_CHARS);
            if idx + 1 < ranges.len() {
                assert!(
                    char_len >= PROSE_CHUNK_MIN_FLOOR_CHARS,
                    "non-final chunk {idx} under floor: {char_len} chars"
                );
            }
        }
        for pair in ranges.windows(2) {
            assert!(
                pair[1].start < pair[0].end,
                "consecutive prose chunks must overlap: {:?}",
                pair
            );
            assert!(pair[1].start > pair[0].start);
        }

        let prepared = chunk_block(ChunkInput {
            mem_id: "mem:prose",
            project: "proj",
            path: "docs/chapter_003.txt",
            symbol: "",
            block_line_start: 50,
            raw_content: &text,
            folded_summary: "chapter 3",
        });
        assert_eq!(prepared.first().unwrap().line_start, 50);
        for pair in prepared.windows(2) {
            assert!(pair[1].line_start >= pair[0].line_start);
            assert!(pair[1].line_end >= pair[0].line_end);
        }
    }

    #[test]
    fn ast_code_chunking_handles_zero_symbols_and_file_mem_id_dedup() {
        let mut with_syms = String::from("use std::collections::HashMap;\n\n");
        with_syms.push_str("pub fn alpha_handler() -> usize {\n");
        for i in 0..25 {
            with_syms.push_str(&format!("    let step_{i} = {i} + 1;\n"));
        }
        with_syms.push_str("    42\n}\n\npub fn beta_worker() -> usize {\n");
        for i in 0..25 {
            with_syms.push_str(&format!("    let work_{i} = {i} * 2;\n"));
        }
        with_syms.push_str("    99\n}\n");

        // 1. Indexed file root (`file_mem_id`) WITH symbols -> 1 header/imports chunk only.
        let file_id = FoldedBlock::file_mem_id("proj", "src/handlers.rs");
        let root_chunks = chunk_block(ChunkInput {
            mem_id: &file_id,
            project: "proj",
            path: "src/handlers.rs",
            symbol: "",
            block_line_start: 1,
            raw_content: &with_syms,
            folded_summary: "src/handlers.rs",
        });
        assert_eq!(
            root_chunks.len(),
            1,
            "file_mem_id with AST symbols must emit 1 header chunk"
        );
        assert!(root_chunks[0]
            .embed_text
            .contains("use std::collections::HashMap;"));

        // 2. Session-folded code read (`mem_id != file_mem_id`) WITH symbols -> per-symbol chunks.
        let folded_chunks = chunk_block(ChunkInput {
            mem_id: "mem:1122334455667788",
            project: "proj",
            path: "src/handlers.rs",
            symbol: "",
            block_line_start: 1,
            raw_content: &with_syms,
            folded_summary: "read src/handlers.rs",
        });
        assert!(folded_chunks.len() >= 2);
        assert!(folded_chunks
            .iter()
            .any(|c| c.embed_text.contains("src/handlers.rs\nalpha_handler\n")));
        assert!(folded_chunks
            .iter()
            .any(|c| c.embed_text.contains("src/handlers.rs\nbeta_worker\n")));

        // 3. Indexed file root (`file_mem_id`) with ZERO AST symbols -> sub-chunks whole file.
        let mut zero_syms = String::new();
        for i in 0..90 {
            zero_syms.push_str(&format!(
                "// architectural comment line {i:03} with detail\n"
            ));
        }
        assert!(zero_syms.chars().count() > CODE_CHUNK_MAX_CHARS * 2);
        let zero_sym_id = FoldedBlock::file_mem_id("proj", "src/comments_only.rs");
        let zero_chunks = chunk_block(ChunkInput {
            mem_id: &zero_sym_id,
            project: "proj",
            path: "src/comments_only.rs",
            symbol: "",
            block_line_start: 1,
            raw_content: &zero_syms,
            folded_summary: "src/comments_only.rs",
        });
        assert!(
            zero_chunks.len() >= 3,
            "0-symbol file_mem_id must sub-chunk entire file, got {}",
            zero_chunks.len()
        );
        assert!(zero_chunks.last().unwrap().embed_text.contains("line 089"));
    }

    #[test]
    fn cap_32_keeps_head_tail_scattered_errors_and_uniform_stride() {
        let mut big_log = String::new();
        for line_no in 1..=700 {
            if line_no == 430 {
                big_log.push_str("ERROR: critical shard corruption detected on replica-7\n");
            } else if line_no == 560 {
                big_log.push_str("thread 'indexer' panicked at 'index out of bounds: 99'\n");
            } else {
                big_log.push_str(&format!(
                    "2026-12-19T00:00:00Z INFO worker step={line_no:04} status=healthy latency_ms=12\n"
                ));
            }
        }
        assert!(big_log.len() > 40_000);

        let chunks = chunk_block(ChunkInput {
            mem_id: "mem:biglog",
            project: "proj",
            path: "",
            symbol: "",
            block_line_start: 1,
            raw_content: &big_log,
            folded_summary: "worker run log",
        });

        assert_eq!(chunks.len(), MAX_CHUNKS_PER_BLOCK);
        assert!(chunks[0].embed_text.contains("step=0001"));
        assert!(chunks.last().unwrap().embed_text.contains("step=0700"));
        assert!(
            chunks
                .iter()
                .any(|c| c.embed_text.contains("critical shard corruption")),
            "late middle ERROR chunk must survive cap 32"
        );
        assert!(
            chunks
                .iter()
                .any(|c| c.embed_text.contains("panicked at 'index out of bounds")),
            "late middle panic chunk must survive cap 32"
        );
        for pair in chunks.windows(2) {
            assert!(
                pair[1].line_start >= pair[0].line_start,
                "capped chunks must preserve monotonic line order"
            );
        }
    }

    #[test]
    fn prose_chunk_params_clamps_range_and_caps_overlap() {
        assert_eq!(prose_chunk_params(100), (225, 300, 54));
        assert_eq!(prose_chunk_params(800), (600, 800, 144));
        assert_eq!(prose_chunk_params(1_400), (1_050, 1_400, 160));
        assert_eq!(prose_chunk_params(5_000), (1_050, 1_400, 160));

        let mut text = String::new();
        for p in 1..=40 {
            text.push_str(&format!(
                "Paragraph {p:02} carries narrative context for configurable chunk sizing verification.\n\n"
            ));
        }
        let small = chunk_block_with_target(
            ChunkInput {
                mem_id: "mem:s",
                project: "proj",
                path: "docs/story.txt",
                symbol: "",
                block_line_start: 1,
                raw_content: &text,
                folded_summary: "",
            },
            400,
        );
        let default = chunk_block_with_target(
            ChunkInput {
                mem_id: "mem:d",
                project: "proj",
                path: "docs/story.txt",
                symbol: "",
                block_line_start: 1,
                raw_content: &text,
                folded_summary: "",
            },
            DEFAULT_PROSE_CHUNK_TARGET_CHARS,
        );
        assert!(
            default.len() < small.len(),
            "800c target ({}) should emit fewer chunks than 400c ({})",
            default.len(),
            small.len()
        );
    }

    #[test]
    fn centroid_halfvec_averages_and_renormalizes_unit_vectors() {
        let v1 = vec![1.0f32, 0.0, 0.0, 0.0];
        let v2 = vec![0.0f32, 1.0, 0.0, 0.0];
        let (hv, raw_dim) = centroid_halfvec(&[v1, v2]).expect("centroid");
        assert_eq!(raw_dim, 4);
        assert_eq!(hv.as_slice().len(), PG_EMBED_DIM);
        let c0 = hv.as_slice()[0].to_f32();
        let c1 = hv.as_slice()[1].to_f32();
        let expected = std::f32::consts::FRAC_1_SQRT_2;
        assert!((c0 - expected).abs() < 5e-3, "c0={c0}");
        assert!((c1 - expected).abs() < 5e-3, "c1={c1}");
    }

    #[test]
    fn empty_media_image_stub_is_skipped_but_captioned_image_is_embedded() {
        let bare =
            "media attachment image/jpeg (1920x1080, ~2042 vision tokens, sha256=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef)";
        assert!(is_empty_media_image_stub("media/image/jpeg", bare));
        let bare_chunks = chunk_block(ChunkInput {
            mem_id: "mem:img1",
            project: "proj",
            path: "media/image/jpeg",
            symbol: "1920x1080",
            block_line_start: 0,
            raw_content: bare,
            folded_summary: "image/jpeg 1920x1080 (~2042 vision tok)",
        });
        assert!(
            bare_chunks.is_empty(),
            "bare media/image stub should produce 0 chunks to skip embedding"
        );

        let captioned = format!(
            "{bare}\ncontext: Screenshot showing PostgreSQL EXPLAIN ANALYZE HNSW index scan latency"
        );
        assert!(!is_empty_media_image_stub("media/image/jpeg", &captioned));
        let cap_chunks = chunk_block(ChunkInput {
            mem_id: "mem:img2",
            project: "proj",
            path: "media/image/jpeg",
            symbol: "1920x1080",
            block_line_start: 0,
            raw_content: &captioned,
            folded_summary: "image/jpeg 1920x1080 (~2042 vision tok)",
        });
        assert_eq!(
            cap_chunks.len(),
            1,
            "captioned/OCR media block must keep normal vectorization"
        );

        // Non-media path with similar text is never skipped.
        assert!(!is_empty_media_image_stub("docs/notes.md", bare));
    }
}
