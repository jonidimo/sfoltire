**English** | [Español](README.es.md) | [Português](README.pt-BR.md) | [简体中文](README.zh.md)

# sfoltire

[![CI](https://github.com/jonidimo/sfoltire/actions/workflows/ci.yml/badge.svg)](https://github.com/jonidimo/sfoltire/actions/workflows/ci.yml) [![Release](https://img.shields.io/github/v/release/jonidimo/sfoltire)](https://github.com/jonidimo/sfoltire/releases) [![License](https://img.shields.io/badge/license-AGPL--3.0--only-blue)](LICENSE) ![rustls, zero OpenSSL](https://img.shields.io/badge/Rust-rustls%20%C2%B7%20zero--OpenSSL-orange?logo=rust) [![Benchmark Dossier](https://img.shields.io/badge/Benchmark%20Dossier-interactive-blue)](https://jonidimo.github.io/sfoltire/)

Think of your local AI's context window as a **small desk**: once long coding chats, file reads, and tool outputs pile up (`106K–131K` tokens on a 24 GB GPU), the desk overflows and your session crashes with `HTTP 400 context_length_exceeded`.

**sfoltire** sits transparently between **Your AI App → `sfoltire (:8083)` → Your Local AI**, paired with a local PostgreSQL 17 **filing cabinet** and a lightweight local **embedder**. As conversations grow, it neatly files older turns away with compact index cards, pulls exact lines or verified facts back onto the desk on demand, and keeps multi-hour coding sessions fast — 100% offline.

**1-Line Install (press `Enter` once to auto-install & launch, or `m` for the full menu):**
- **Linux / macOS:**
  ```bash
  curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.sh | bash
  ```
- **Windows (PowerShell — no Docker, no Admin needed):**
  ```powershell
  irm https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.ps1 | iex
  ```
Then open `http://127.0.0.1:8083` and paste `http://127.0.0.1:8083/v1` into your AI app.

<p align="center"><img src="docs/assets/benchmarks-hero.svg" alt="sfoltire v0.2.0: B5 overflow survival 8/8 vs 0/8 and B2 peak context reduction" width="900"></p>
<p align="center"><img src="docs/assets/benchmarks-retrieval-counting.svg" alt="sfoltire v0.2.0: B6 retrieval progression to R@5 1.000 and OOLONG exact counting 30/30 vs 0/30" width="900"></p>


**Zero manual DB setup:**
- **Windows:** the 1-line installer bundles a user-space portable **PostgreSQL 17 + precompiled `pgvector`** (no Docker, no Administrator rights — auto-started and cleanly stopped by the tray app like an embedded DB).
- **Linux / macOS:** the 1-line installer sets up the prebuilt Docker Compose stack (gateway, PostgreSQL 17 + `pgvector`, and the ~373 MB multi-arch `Harrier-OSS-0.6B` ONNX INT8 embedder, handling fresh Ubuntu Docker socket permissions & Compose v2 automatically) or a native `~/.local/bin/sfoltire` + local PostgreSQL 17 (`apt`/`dnf`/`pacman` or macOS Homebrew). For manual `git clone` + Docker Compose, see [Quickstart](#quickstart-zero-manual-db-setup) below.

<details>
<summary><strong>Why PostgreSQL 17 instead of SQLite?</strong></summary>

1. **Multi-agent / multi-LLM concurrency:** when parallel subagents, the file watcher, background embeddings, and the truth ledger all write at the same time, SQLite's single-writer lock becomes a real bottleneck.
2. **All 4 retrieval legs in one ACID engine:** `pgvector` (`halfvec(1024)` + HNSW), `pg_trgm` for fuzzy symbol/typo matching, native FTS (`english + simple`), and recursive SQL CTEs for AST graph traversal and `STALE` invalidation — without gluing multiple extensions together.

*(An embedded single-agent lite mode may be explored in a future release.)*
</details>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/ui-light.png">
    <img alt="sfoltire web UI" src="docs/assets/ui-light.png" width="900">
  </picture>
</p>

## Headline Benchmarks (`v0.2.0`)

Measured on an RTX 3090 (24 GB) with **Qwen4-35B-A3B** (TabbyAPI EXL3, `131,072` ctx) and **Qwen3.8-27B** (`llama.cpp` Q4_K_M, `106,496` ctx) using `Harrier-0.6B` (`1024d` CPU). Every number below comes from verified raw JSON runs under `v0.2.0`.

<details>
<summary><strong>Full benchmark table (all suites)</strong></summary>

| Suite | Direct | Headroom `0.46.0` | **sfoltire `v0.2.0`** |
| --- | --- | --- | --- |
| **B5** True overflow (Qwen4 `185K > 131K`) | `0/8` (`HTTP 400` T3) | `0/8` (`HTTP 400` T3) | **`8/8`** (`41.0K–41.8K` peak, 4/4 turns) |
| **B5** True overflow (Qwen3.8 `116K > 106K`) | `0/8` (`HTTP 400` T2) | `0/8` (`HTTP 400` T2; passthrough — same turns as `direct`, not independent evidence) | **`8/8`** (`40.7K–41.2K` peak, 4/4 turns) |
| **B2** Peak context (~65K Python, Qwen4 `low`) | `97.3K` (`8/8`) | `97.8K` (`8/8`) | **`31.5K`** (`-67.7%`, `8/8`, `24.8s` vs `41.1s`) |
| **B1** Sum tokens (Qwen4 `off`/`low`) | `59.3K` / `61.0K` (`8/8`) | `39.4K` / `39.3K` (`8/8`) | **`4.5K` / `10.6K`** (`-92.5%` / `-82.6%`, `8/8`) |
| **B4** Real agent (`Pi 1.10.0`, `n=3` median) | Qwen4 `low` `9/9` (`82.3%` KV, `18.35s`) | — | **`9/9`** (`81.7%` KV, `14.72s`, peak `6.8K` vs `17.8K`; monotonic KV `3/3`) |
| **B6** Small-to-Big + `expand_terms` (`299` blocks) | `FTS` `R@1 0.200` / `R@5 0.200` | — | `vector_only` `R@1 0.520` · `3-leg` `R@1 0.760` · **`4-leg 2-hop R@5 1.000`** (`MRR 0.788`, `9.09 ms`) |
| **B6** 5K-row scale (`2,500` edges, `n=50`) | `FTS` `53.7 ms` P50 | — | **`hybrid_4way 59.2 ms` P50** (`vector_hnsw 0.86 ms`, filtered `1.46 ms`) |
| **B7** Truth Ledger `v2.1` (`T1–T9`) | — | — | **`T1–T5`, `T6a`, `T7–T9` PASS** (`T9`: fail-closed spans, `dry_run` 0 writes, `#json:/ptr`, soft revoke `0.0%` leak); `T6b_chat_e2e_recall` PARTIAL (passes on `low`, fails on `off`) |
| **B8** OOLONG global counting | Top-K (`k=5`): `0/30` (`0%`) | — | **`count_exact 30/30` (`VERIFIED_TRUE`)** · `count_semantic` cache `4.8 ms` (`0` GPU calls) |
| **RULER** `cwe + fwe @ 32K` (`n=20`) | Qwen4 `99.5%` (`344.8s`) · Qwen3.8 `85.0%` (`1194.5s`) | — | **`99.5%`** (`23.6s`*) · **`85.0%`** (`1265.2s`, exact zero-degradation passthrough) |
| **NoLiMa v2** (`216K > 131K` Qwen4 / `184K` direct `· 185K` sfoltire `> 106K` Qwen3.8) | `HTTP 400` (`cp B`) | — | **0 HTTP 400** (Qwen4: `2/2` literal, `3/6` NoLiMa; Qwen3.8: `1/2` literal, `0/6` NoLiMa) |

</details>

*\*Honest disclosures: In Qwen4 `RULER` (`99.5%` vs `99.5%`) and `LongMemEval` (`3/5` vs `4/5`, regex heuristic, 1 `finish_reason: "length"` at `max_tokens=500`), `direct` ran immediately before `sfoltire` and warmed TabbyAPI's prefix cache. On single-shot synthetic `B1/B2` without an executing tool loop, `xhigh` occasionally emitted `tool_calls` instead of final code (Qwen4 `B1 xhigh sfoltire` `0/8`; Qwen4 `B2 xhigh` EOQ recheck `1/8` first try → `8/8` retry); Qwen3.8 `B2 xhigh sfoltire` stopped early (`0/8`, `758` completion tokens) while `low` passed `8/8`. The Qwen3.8 `Headroom` `B5` arm is passthrough — its turn outcomes are identical to the `direct` arm (both fail the same turns with `HTTP 400`) — so it is not independent evidence. Full disclosures live in [`docs/index.html`](docs/index.html).*

### 👉 [**Open the interactive benchmark dossier**](https://jonidimo.github.io/sfoltire/) — quadrilingual (`ES`/`EN`/`PT`/`ZH`), dark/light, zero external CDNs

## What's New in `v0.2.0`

- **Small-to-Big Sub-Chunks + CSLS (`003`/`004`):** `memory_block_chunks` (`halfvec(1024)` + HNSW), `CSLS` hubness mitigation, `LZ4` `raw_content` compression, and dynamic **DBSF** (`dbsf_fuse`) 4-leg fusion with `expand_terms`, `regex`, and `since`.
- **Dynamic EOQ `EpochPolicy` & Lossless Rollup:** closed-form sweep threshold `H_dyn` computed from the irreducible post-sweep floor `L_floor`, `preserve_prefix_below_watermark`, monotonic `is_folded_stub` guards, near-duplicate diff collapse (`[DELTA vs mem:...]`), episodic turn rollups (`[sfoltire_archive: ...]`), and AST-distance eviction (`d_AST`) with soft page-fault re-read detection (`[sfoltire_reread: ...]`).
- **Truth Ledger `v2.1` & Explainable Blackboard UI (`008`/`009`):** witness-gated `VERIFIED_TRUE`, `dry_run` preflight, fail-closed `#Lx-Ly` bounds, JSON Pointer `#json:/ptr=val` assertions, cross-family blind dual-pass adjudication (`truth_adjudicate`), `CONTESTED`/`CONSENSUS_SUPPORTED` states, audited soft-revocation, and live master-detail Truth inspector drawer (`GET /v1/truth/{id}/detail`).
- **Exhaustive Global Counting (`007`):** `count_exact` (`VERIFIED_TRUE`, AST double-count-free) and `count_semantic` (`SEMANTIC_ESTIMATE` with SQL cache).
- **Multi-Upstream, Protocol Translators & Streamable HTTP MCP:** `/u/<alias>/v1`, composable `/p/<slug>/u/<alias>/v1`, native **`/v1/messages`** (Anthropic / Claude Code), **`/v1/responses`** (OpenAI Responses / Codex CLI), integrated **`POST /mcp`** (and `/p/<slug>/mcp`), `Gentle Shell` integration, and `sfoltire gc`.
- **Lightweight Multi-Arch Embedder:** default Docker embedder switched to **`Harrier-OSS-0.6B` ONNX INT8** (`amd64`/`arm64`, ~373 MB weights vs ~2.3 GB TEI `bge-m3`, still available via `--profile tei`).
- **Unified Brand Identity & Async Embedder Resilience:** consistent dark/teal emblem across favicon, sidebar, and Windows tray, plus orphan-block FK filtering in `db/store.rs` / `embed.rs`.

## Quickstart (Zero Manual DB Setup)

**Linux / macOS (1-Enter Smart Installer)** — runs preflight checks (OS/arch, RAM/disk, Docker socket/Compose v2, PostgreSQL 17, local LLM ports, coding harnesses), verifies release SHA-256, and highlights the recommended setup. Press **`Enter`** to install & launch automatically (`--auto` for non-interactive runs), or press **`m`** (`--manual`) for the full menu (Docker stack, native `~/.local/bin` + `apt`/`dnf`/`pacman` or Homebrew `postgresql@17` + `pgvector` — see also [`packaging/macos/sfoltire.rb`](packaging/macos/sfoltire.rb) — harness integration, local embedder picker, update, and **`[u]` Uninstall**):

```bash
curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.sh | bash
```

**Windows 10 / 11 / LTSC (PowerShell, 1-Enter Smart Installer)** — verifies release SHA-256 and recommends **Full Native Install** (portable PostgreSQL 17 + precompiled `pgvector` under `%LOCALAPPDATA%\Programs\sfoltire` + native tray app, no Docker and no Admin rights). Press **`Enter`** to install & launch automatically (`-Auto` non-interactively), or press **`m`** (`-Manual`) for the full menu (Full Native, Docker Stack, native binary + tray upgrade, local embedder picker, harness integration, WSL2 + Docker Engine helper on older builds, and **`[u]` Uninstall**):

```powershell
irm https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.ps1 | iex
```

**Manual Docker Compose (any OS, pulls prebuilt `ghcr.io` images):**

```bash
git clone https://github.com/jonidimo/sfoltire.git && cd sfoltire && cp .env.example .env && docker compose up -d
```

Open `http://localhost:8083` (Web UI) and point your coding agent at:
- OpenAI Chat: `http://127.0.0.1:8083/v1` (or project-scoped `http://127.0.0.1:8083/p/<slug>/v1`, upstream-routed `http://127.0.0.1:8083/u/<alias>/v1`, or `/p/<slug>/u/<alias>/v1`)
- Anthropic Messages (Claude Code): `http://127.0.0.1:8083/v1/messages`
- OpenAI Responses (Codex CLI): `http://127.0.0.1:8083/v1/responses`
- Streamable HTTP MCP: `http://127.0.0.1:8083/mcp` (or `/p/<slug>/mcp`)

```text
 Claude Code · Codex CLI · OpenCode · Pi · Gentle Shell · Hermes · Cursor · Cline
        └──► sfoltire :8083  (context gateway · DBSF RAG · EOQ ReFold · Truth Ledger v2.1 · /mcp)
                └──► Local (TabbyAPI / llama.cpp / LM Studio / Ollama) or Cloud (/u/<alias>/v1)
```

> [!TIP]
> **Uninstall (1 command):** Windows: menu `[u]` in `install.ps1` or `irm https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/uninstall.ps1 | iex` (`-Purge` removes user data). Linux/macOS: menu `[u]` or `curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/uninstall.sh | bash` (`--purge` removes `~/.sfoltire`).

> [!IMPORTANT]
> **Windows + Docker Desktop:** enable **"Serve on Local Network"** in LM Studio or run `llama-server` / TabbyAPI with `--host 0.0.0.0` so `host.docker.internal` can reach your LLM. On **Windows 10 LTSC 2021** (`21H2`), Docker Desktop is unsupported — use installer option **`[1]` Full Native** (portable PG17 + `pgvector`, no Admin) or option **`[6]`** (WSL2 + Ubuntu + Docker Engine).

> **OpenCode + Ollama:** keep OpenCode's native `ollama` provider untouched and add a separate `sfoltire` provider pointing to `http://127.0.0.1:8083/v1`. For long Ollama chats, start `ollama serve` with `OLLAMA_CONTEXT_LENGTH=32768` (or your full window).

## How sfoltire Compares to the Ecosystem

Each project sits at a different layer; this is a factual map, not a ranking.

| Tool | Layer / Architecture | License & Pricing |
| --- | --- | --- |
| **sfoltire v0.2.0** | Transparent HTTP Context Gateway + Streamable HTTP `/mcp` + PG17/`pgvector`/`tree-sitter` + Truth Ledger v2.1 + OOLONG global counting | AGPL-3.0-only · 100% offline · unlimited tokens |
| `Headroom` | Transparent HTTP context proxy (our direct empirical comparator in B1/B2/B3/B5) | Apache-2.0 |
| `HOL Guard + CIGAR` (hol.org) | Free desktop app (macOS/Windows/Linux) or `pipx install hol-guard`; open-source local runtime, no model/account/API key. Optional **CIGAR** (Context Intelligence Graph Agentic Runtime): local Apache-2.0 Guard prompt hook that injects `file:line-range` pointers before the prompt | Open-source local runtime · optional cloud plans (HOL = Hashgraph Online): Free $0 / Solo $4.99 / Pro $15 / Team $30 per seat/month (cloud approval + receipt sync) · no token cap stated |
| `LeanCTX` | Rust MCP server (~78 tools / 5 unified entry points) + shell hook layer; agent-side tool layer, not a transparent HTTP proxy | Apache-2.0 |
| `Context Mode` | TypeScript MCP sandbox + SQLite FTS5; agent-side MCP layer | Elastic License 2.0 (source-available) |
| `RTK` | Rust CLI shell stdout filter; complementary terminal layer, not an HTTP proxy | Apache-2.0 (CLI) + BUSL-1.1 (engine) |

## Honest Limitations

- **Single-process in-memory embed queue:** background embedding jobs run inside `sfoltire serve`; multi-replica deployments need an external queue.
- **`1024d` storage ceiling:** `halfvec(1024)` zero-pads smaller embeddings (`384/512/768d`) with exact cosine invariance and truncates `>1024d` models unless the column is altered.
- **NoLiMa 1-hop non-literal recall:** under extreme overflow (`185K–216K` raw), literal needles survive reliably (`2/2` Qwen4, `1/2` Qwen3.8), while purely implicit 1-hop NoLiMa probes remain harder post-fold (`3/6` Qwen4, `0/6` Qwen3.8).
- **Short sub-watermark sessions:** when context stays well under 45%, folding is mostly idle; `B4 Pi` (`n=3`) preserves KV cache (`81.7%` vs `82.3%` on Qwen4 `low`, `88.1%` vs `87.9%` on Qwen3.8 `low`) while keeping latency near parity.
- **Static single bearer token:** suitable for loopback and trusted LAN access, not multi-tenant RBAC.
- **Backlog for `v0.3.0`:** optional `FastCDC + Zstd` dict compression, idle-window `anchor_text` enrichment, listwise reranker, CSR HippoRAG2 dual PPR, audio folding, and embedded single-agent lite mode.

---

<details>
<summary><strong>Full Technical Reference (Architecture, Setup, CLI, HTTP API, 11 MCP Tools, Env Vars)</strong></summary>

### 4-Layer Architecture

| Layer | Responsibility | Where it lives |
| --- | --- | --- |
| **1. Transport & Protocol Translators** | Byte-for-byte OpenAI HTTP/SSE passthrough plus native `/v1/messages` (Anthropic) and `/v1/responses` (OpenAI Responses). Leaves `response_format`, `tools`, and GBNF grammars intact; never synthesizes `finish_reason: "stop"` on truncation. | `proxy/{server,sse,anthropic,responses}.rs` |
| **2. Stateful EOQ ReFold & Memory** | Dynamic EOQ `EpochPolicy`, `preserve_prefix_below_watermark`, AST-distance eviction (`d_AST`), near-duplicate diff collapse, episodic turn rollup, 4K image / short-video keyframing, and 4-leg `DBSF` + `CSLS` Small-to-Big retrieval. | `sfoltire-core/{canonical,refold,epoch,neardup,ast_eviction,fusion,selroute}.rs`, `media.rs`, `db/search.rs` |
| **3. App Schema Validation** | Canonical strict contracts live in your app (`Pydantic`, `Zod`, `Valibot`, `Serde`) so the proxy never injects silent 4xx rejections. | User application code |
| **4. Execution & Truth Ledger `v2.1`** | Runnable tests, incremental `tree-sitter` syntax diagnostics, `failed_attempts` & `session_events` ledgers, witness-gated `VERIFIED_TRUE` (`dry_run`, fail-closed spans, JSON Pointer), and blind dual-pass cross-family adjudication. | `treesitter.rs`, `db/{truth,session_events,failed_attempts,count}.rs` |

### Manual Setup Options

- **Optional TEI (`bge-m3`, ~2.3 GB) instead of default Harrier ONNX (~373 MB):** set `SFOLTIRE_EMBED_URL=http://embedder-tei:80` in `.env` and run `docker compose --profile tei up -d --no-deps postgres embedder-tei sfoltire`.
- **Native host build:** requires PostgreSQL 17 with `vector` and `pg_trgm` in both the target DB and `template1`, then `cargo build --release --workspace && ./target/release/sfoltire migrate && ./target/release/sfoltire serve --watch . --project myproject`.
- **First-run CLI helpers:** `sfoltire doctor` (read-only masked check), `sfoltire init` (TTY topology wizard), `sfoltire integrate` (detects OpenCode, Claude Code, Pi, Gentle Shell, Hermes, Antigravity, Cursor, LM Studio, and project-local MinAgent; backs up every edited config to `<file>.bak` and installs `skills/sfoltire/SKILL.md`).

### CLI Subcommands

```text
sfoltire serve     [--bind 127.0.0.1:8083] [--no-migrate] [--watch DIR[:PROJECT]]...
sfoltire migrate
sfoltire doctor
sfoltire init      [--force]
sfoltire integrate [--all] [--dry-run] [--uninstall] [--harness NAME] [--no-skill]
sfoltire index     <root> [--project P] [--include-research-docs] [--no-embed] [--prune] [--force]
sfoltire watch     <root> [--project P] [--no-embed] [--debounce-ms 300] [--no-initial]
sfoltire mcp
sfoltire query     <text> [--project P] [--top-k N] [--kinds a,b] [--path-prefix P] [--json] [--no-ppr]
sfoltire bench     [--rows 5000] [--iterations 50] [--top-k 10] [--keep] [--json]
sfoltire hygiene   [--json] [--strict]
sfoltire gc        [--older-than 30d] [--project P] [--dry-run] [--no-vacuum] [--json]
```

### Research files (opt-in)

`sfoltire index ./paper --project paper --include-research-docs` also indexes Stata (`.do`, `.ado`, `.mata`), R (`.R`, `.Rmd`), LaTeX (`.tex`, `.bib`, `.sty`), SQL (`.sql`) and Quarto (`.qmd`) as UTF-8 text. Extensions are case-insensitive. Search results retain the original path and line numbers. Files are never executed. Check the folder for sensitive content, including SQL dumps, before indexing.

Set `"include_research_docs": true` on `POST /v1/index` or, with `"index_root": true`, on `POST /v1/projects` or MCP `upsert_project`. Repeat the option on each scan. A full scan without it removes previously indexed research files from the index. The live watcher remains code-only.

### HTTP Endpoints (`127.0.0.1:8083`, composable with `/p/<slug>` and `/u/<alias>`)

| Method | Route | Purpose |
| --- | --- | --- |
| `GET` | `/`, `/styles.css`, `/app.js`, `/favicon.ico`, `/skills/sfoltire/SKILL.md` | Embedded zero-CDN Web UI & Agent Skill |
| `GET` | `/health` | DB, embedder metadata, upstream ceiling, activity summary, active flags |
| `GET` | `/v1/models` | Upstream `/models` proxy |
| `POST` | `/v1/chat/completions` | OpenAI-compatible proxy (`ReFold`, `EpochPolicy`, rescue, loop break, SSE tee) |
| `POST` | `/v1/messages`, `/v1/messages/count_tokens` | Native Anthropic Messages translator (Claude Code) |
| `POST` | `/v1/responses` | Native OpenAI Responses translator (Codex CLI) |
| `POST` / `GET` / `DELETE` | `/mcp` (and `/p/<slug>/mcp`) | Integrated Streamable HTTP MCP server |
| `GET` / `POST` / `DELETE` | `/v1/projects`, `/v1/projects/{project}` | Multi-KB project management (`activate: false` safe default) |
| `POST` / `GET` | `/v1/projects/{project}/reembed`, `/v1/projects/{project}/graph` | Background re-embedding & AST dependency graph |
| `GET` / `POST` / `DELETE` | `/v1/sessions`, `/v1/sessions/clear`, `/v1/sessions/{id}`, `/v1/sessions/{id}/messages` | Session lifecycle, metrics & turn history |
| `GET` / `DELETE` | `/v1/blocks`, `/v1/blocks/{mem_id}` | Episodic block browser & deletion |
| `POST` | `/v1/search`, `/v1/count`, `/v1/count/semantic`, `/v1/inspect` | 4-leg `DBSF` RAG, `count_exact`, `count_semantic`, AST inspect |
| `GET` | `/v1/memory/{mem_id}` | Expand folded `mem:...` block |
| `GET` / `POST` / `DELETE` | `/v1/truth`, `/v1/truth/adjudicate`, `/v1/truth/{id}/detail`, `/v1/truth/{id}`, `/v1/blackboard` | Truth Ledger `v2.1` queries, witness gating, blind adjudication, detail drawer, audited soft-revoke |
| `GET` / `POST` / `PUT` | `/v1/settings`, `/v1/settings/test`, `/v1/upstreams`, `/v1/upstreams/{alias}`, `/v1/activity`, `/v1/runtime`, `/v1/diagnostics`, `/v1/index`, `/v1/db/reset` | Live config, probes, `.env` + hot-reload upstream management, activity, diagnostics, indexing, DB reset |

### MCP Server (`11` Tools — `stdio` & Streamable HTTP `/mcp`)

| Tool | Role |
| --- | --- |
| `recall_memory` | Surgical or batch expansion of folded `mem:...` stubs (`grep`, line ranges, `max_chars`) |
| `search_hybrid` | 4-leg Small-to-Big `DBSF` retrieval with `expand_terms`, `regex`, `since`, and truth annotations |
| `list_projects` | List indexed Knowledge Bases and block/embedding/fact counts |
| `upsert_project` | Create/update a project KB from workspace files or inline documents |
| `truth_query` | Query active `VERIFIED_TRUE`/`FALSIFIED`/`CONTESTED` facts, `QUALIFIES_SCOPE`, and history |
| `report_fact` | Record `CLAIMED` (never overwrites `VERIFIED_TRUE`), witness-gated `VERIFIED_TRUE`, or `FALSIFIED` |
| `truth_adjudicate` | `dry_run` preflight, `propose`/`challenge`, `witness`, blind dual-pass `dossier`/`verdict` |
| `blackboard_stats` | Multi-agent blackboard stats across agents, models, witnesses, and adjudications |
| `count_exact` | Exhaustive `VERIFIED_TRUE` literal, regex, symbol, or event counting (zero AST double-counting) |
| `count_semantic` | Cached two-pass `SEMANTIC_ESTIMATE` counting across chunks (never overwrites `VERIFIED_TRUE`) |
| `code_inspect` | AST `symbol` reconstruction, `neighbors` graph, `outline` + `tree-sitter` diagnostics, `similar` |

### Key Environment Variables

See [`.env.example`](.env.example). Common settings:
- `DATABASE_URL`, `SFOLTIRE_BIND`, `SFOLTIRE_API_TOKEN` / `SFOLTIRE_API_KEY`, `SFOLTIRE_PROJECT`
- `SFOLTIRE_UPSTREAM`, `SFOLTIRE_UPSTREAMS`, `SFOLTIRE_UPSTREAM_<ALIAS>_{URL,API_KEY,MODEL,MAX_CTX,THINKING_MODE,REASONING_EFFORT_MAP}`
- `SFOLTIRE_MAP_UPSTREAM`, `SFOLTIRE_MAP_MODEL`, `SFOLTIRE_THINKING_TOGGLE_MODE`, `SFOLTIRE_REASONING_EFFORT_MAP`
- `SFOLTIRE_EMBED_URL`, `SFOLTIRE_EMBED_MODEL` (`auto`), `SFOLTIRE_EMBED_DIM` (`1024`), `SFOLTIRE_EMBED_DISABLED`, `SFOLTIRE_EMBED_THREADS`
- `SFOLTIRE_PRESERVE_PREFIX_BELOW_WATERMARK` (`true`), `SFOLTIRE_REFOLD_ACTIVATE_PCT` (`0.45`), `SFOLTIRE_REFOLD_KEEP` (`3`), `SFOLTIRE_REFOLD_STRIDE` (`3`)
- `SFOLTIRE_LENGTH_RESCUE` (`true`), `SFOLTIRE_LENGTH_RESCUE_MAX_TOKENS` (`1600`), `SFOLTIRE_LOOP_BREAK` (`true` in Compose)
- `SFOLTIRE_STREAM_IDLE_TIMEOUT_SECS` (`120`), `SFOLTIRE_LOOP_MAX_REASONING_CHARS` (`32000`), `SFOLTIRE_MAX_IMAGE_EDGE` (`1536`), `SFOLTIRE_MAX_VIDEO_TOKENS` (`3600`), `SFOLTIRE_KEEP_RECENT_VISUALS` (`6`)
- `SFOLTIRE_WATCH`, `SFOLTIRE_INDEX_ALLOWLIST`, `SFOLTIRE_RETENTION_DAYS` (`0`), `SFOLTIRE_MCP_MAX_CONNS`, `SFOLTIRE_CLEAN_ALIAS`, `SFOLTIRE_HANZI_BAN`

### Multi-Upstream Routing (`/u/<alias>/v1`)

Route any OpenAI-compatible upstream — cloud or LAN — through sfoltire so its traffic is recorded,
folded and observable exactly like the local default. Add aliases live from `Settings → Additional Upstreams (+ Add Upstream)` (`POST /v1/upstreams` writes `.env` atomically with `0600` permissions + `.env.bak` backup and hot-reloads in memory; raw API keys never touch PostgreSQL) or define them in `.env` (auto-discovered via `_URL`; `SFOLTIRE_UPSTREAMS` is optional JSON, not comma-separated; `default` is reserved for `SFOLTIRE_UPSTREAM`):

```env
SFOLTIRE_UPSTREAM_OPENROUTER_URL=https://openrouter.ai/api/v1
SFOLTIRE_UPSTREAM_OPENROUTER_API_KEY=CHANGE_ME
# Optional per-alias knobs: _MODEL, _MAX_CTX, _THINKING_MODE, _REASONING_EFFORT_MAP
SFOLTIRE_UPSTREAM_OPENROUTER_MAX_CTX=163840
```

Then call `http://127.0.0.1:8083/u/openrouter/v1/chat/completions` (or point any
OpenAI-compatible client at that base URL). sfoltire resolves the fold watermark against the
requested model's real context window from the upstream's `/models` catalog (`min(catalog_ctx, _MAX_CTX)` ceiling when `_MAX_CTX > 0`, exact match first, conservative `min(catalog_min, _MAX_CTX)` fallback, never `p99`) and persists it per session, so the UI
and telemetry show the true denominator instead of the global default.

Notes:
- **Google Gemini**: `SFOLTIRE_UPSTREAM_GOOGLE_URL=https://generativelanguage.googleapis.com/v1beta/openai`.
  Only plain OpenAI-compatible API keys (or OpenRouter) work on that surface; keys starting with `AQ.` are
  OAuth subscription keys for Google's own clients and are rejected there (400) — and routing
  subscription OAuth through third-party clients is a ToS violation. Create a plain API key in
  AI Studio ("Get API key") or route via OpenRouter.
- **Claude Code** can route locally through sfoltire's Anthropic-compatible surface (`/v1/messages`)
  with no paid Anthropic subscription. Register MCP with `claude mcp add --transport http --scope user sfoltire http://127.0.0.1:8083/mcp`, and in `~/.claude/settings.json`:

```json
{
  "env": {
    "ANTHROPIC_BASE_URL": "http://127.0.0.1:8083",
    "ANTHROPIC_API_KEY": "",
    "ANTHROPIC_AUTH_TOKEN": "sfoltire-local",
    "ANTHROPIC_MODEL": "<your-served-model-id>",
    "ANTHROPIC_DEFAULT_OPUS_MODEL": "<your-served-model-id>",
    "ANTHROPIC_DEFAULT_SONNET_MODEL": "<your-served-model-id>",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL": "<your-served-model-id>",
    "CLAUDE_CODE_SUBAGENT_MODEL": "<your-served-model-id>",
    "CLAUDE_CODE_MAX_CONTEXT_TOKENS": "131072",
    "CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT": "1"
  }
}
```

  `ANTHROPIC_BASE_URL` must NOT end in `/v1` (Claude Code appends `/v1/messages` itself) and
  `ANTHROPIC_API_KEY` must be `""` alongside `ANTHROPIC_AUTH_TOKEN` so Claude Code never falls back to Anthropic cloud auth.
  Pinning `CLAUDE_CODE_MAX_CONTEXT_TOKENS` and `CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT: "1"` prevents Claude Code from assuming a 1M window on non-Claude model IDs. Restart Claude Code after changing `env`.

### Tests & Hygiene

```bash
export DATABASE_URL='postgres://sfoltire:CHANGE_ME@127.0.0.1:5433/sfoltire'
cargo fmt --all -- --check
cargo fmt --manifest-path crates/sfoltire-tray/Cargo.toml -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --test hygiene
node --check crates/sfoltire-gateway/static/app.js
cargo test --manifest-path crates/sfoltire-tray/Cargo.toml
cargo test --workspace -- --test-threads=4
```

</details>
