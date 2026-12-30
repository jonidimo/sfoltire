# Changelog

All notable changes to `sfoltire` are documented in this file. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and adheres to [Semantic Versioning](https://semver.org/).

## [0.2.1] - 2026-12-29

Patch & hardening release integrating community research-file indexing, zero-friction "1-Enter" cross-platform installers with Gentle-inspired terminal UX, instant Docker startup (`condition: service_started`) with automatic vector backfill, an in-UI local 1024d Embedder Installer with live progress, a Gentle-inspired Web UI typography & dark/light theme refresh, native Windows `.ico` embedding for `sfoltire-tray.exe`, per-model context ceiling resolution across cloud and local backends, live Web UI multi-upstream `.env` management, pre-storage secret redaction, Epistemic Blackboard UX upgrades, and quadrilingual (`es`/`en`/`pt`/`zh`) UI parity.

### Added

- **Opt-in Research File Indexing (`--include-research-docs`, PR #1)** — Thanks to **`@imr-git`** for `feat(indexer): add opt-in indexing for research files (#1)`! CLI (`sfoltire index --include-research-docs`), HTTP (`POST /v1/index`, `POST /v1/projects`), and MCP (`upsert_project`) now index Stata (`.do`, `.ado`, `.mata`), R (`.R`, `.Rmd`), LaTeX (`.tex`, `.bib`, `.sty`), SQL (`.sql`), and Quarto (`.qmd`) as UTF-8 prose while preserving paths and source line spans and keeping code symbols isolated from narrative document edges.
- **Per-Model Upstream Context Resolution & Session Window Persistence (`010_session_max_ctx.sql`)** — Resolves ReFold watermarks, multimodal budgets, loop/rescue continuations (`JD-A-003`), and per-session `sessions.max_ctx_tokens` against the requested model's real window from `/v1/models` (`context_length` → `max_model_len` → `/meta/n_ctx` → `n_ctx`), skipping unloaded `null`/`0` entries and embedding models. Single-flight coalescing + full-body probe timeout (`JD-A-001`) protect against slow or broken upstreams.
- **Live Multi-Upstream Management (`GET/POST /v1/upstreams`, `DELETE /v1/upstreams/{alias}`)** — Add, test, and remove `/u/<alias>/v1` upstreams directly from `Settings → Additional Upstreams (+ Add Upstream)` without editing `.env` by hand or restarting `sfoltire`. Atomically updates `.env` (`0600` permissions + non-clobbering `.env.bak` backup), hot-reloads in memory, degrades cleanly with a copyable masked `.env` snippet on read-only/Docker mounts, strictly rejects `default` / invalid charsets / `\r\n` injection, enforces `SFOLTIRE_API_TOKEN` on non-loopback binds, and **never** persists or echoes raw API keys in PostgreSQL or HTTP responses.
- **Pre-Storage Secret & `<private>` Redaction (`sfoltire-core::redact`)** — Deterministic zero-copy-on-clean redactor applied before persisting to `messages` and `memory_blocks` (and before chunking embeddings) without mutating live pass-through to the LLM or SSE client: redacts `sk-*`, `sk-or-v1-*`, GitHub PATs, AWS access keys, `Authorization: Bearer ...`, PEM `PRIVATE KEY` blocks, and `<private>...</private>` tags to `[REDACTED]`.
- **Automatic Retention Worker (`SFOLTIRE_RETENTION_DAYS`)** — Optional periodic garbage collection (`0` = off by default; `> 0` runs safe startup + daily cleanup using the same verified rules as `sfoltire gc --older-than N`).
- **Epistemic Blackboard Audit UX** — Non-blocking `next_step_hint` when `report_fact` receives `CLAIMED` with free-form prose `evidence_ref` (guiding agents to `truth_adjudicate(op="dry_run" | "witness" | "challenge")`), plus a localized 1-click **`[Copy Refutation Prompt]`** button in the Truth dossier drawer (`#tab-truth`).
- **Live Stream Phase & Token Telemetry + Offline Update Banner** — `/v1/activity` and `Streams LLM en Vuelo` now report live `received_tokens`, live `tok/s`, and generation `phase` (`prefill` / `thinking` / `content` / `tool_call`). Added a 100% offline dismissible version-update banner comparing `/health.version` against `localStorage.last_seen_version`, and added full **Português (`pt`)** to the embedded Web UI alongside `es`, `en`, and `zh`.
- **Verified Claude Code Local Recipe & Dynamic Docker Container Name** — Updated `.env.example`, all four READMEs (`EN`/`ES`/`PT-BR`/`ZH`), and the Connect Clients modal with the verified local `~/.claude/settings.json` + Streamable HTTP MCP recipe, Google AI Studio `AQ.` OAuth key note, and real container `HOSTNAME` / `SFOLTIRE_CONTAINER_NAME` resolution in `/v1/runtime`.
- **Gentle-Inspired "1-Enter" Cross-Platform Installers & macOS Formula Template (`scripts/install.sh`, `scripts/install.ps1`, `packaging/macos/sfoltire.rb`)** — Added minimalist teal Braille/Unicode banners (with automatic ASCII fallback under `NO_COLOR`, non-TTY stdout, or legacy Windows `conhost.exe` without `WT_SESSION`), aligned 2-column preflight summary cards (`OS / ARCH`, `RAM / DISK FREE`, `DOCKER / PG17`, `LLM / HARNESSES`), `< 2 GB` free-disk & `< 8 GB` RAM advisories, `[1/4]..[4/4]` step progress, crisp final **Ready** boxes displaying `http://127.0.0.1:8083` + `http://127.0.0.1:8083/v1`, and a smart 1-Enter recommended default (`--auto` / `-Auto` and `m` / `--manual` / `-Manual`).
- **Native Windows `.ico` Embedded in `sfoltire-tray.exe` (`crates/sfoltire-tray`)** — Multi-resolution (`16`/`32`/`48`/`64`/`256` px) `#0f1720` + `#5eead4` "S" icon embedded via a Windows-only `build.rs` (`winresource` / `windres`) and applied to Start Menu `.lnk` shortcuts so Explorer and Start Menu display the real sfoltire emblem.
- **In-UI Local 1024d Embedder Installer & Parallel Local Service Auto-Discovery (`GET /v1/embedder/status`, `POST /v1/embedder/install`, `POST /v1/embedder/adopt`, `POST /v1/embedder/cancel`, `GET /v1/local-services`)** — Native users can download, SHA-256-verify, extract, and launch an allowlisted local 1024d embedder (`harrier-q4`, `qwen3-q8`, `bge-m3-q8` via official CPU `llama-server`, or `ollama-qwen3` via streaming Ollama `/api/pull`) directly from `Settings` and `System & CPU` while `sfoltire` stays online. Added concurrent (`join_all`) discovery of already-running local embedders (`:8082`, `:8084`, `:8085`, LM Studio `:1234`, Ollama `:11434`) and local LLMs (TabbyAPI, `llama.cpp`, LM Studio, vLLM/SGLang, Ollama — filtering out sibling `sfoltire` gateways to prevent proxy loops) across native hosts (`127.0.0.1`) and Docker/Podman (`host.docker.internal`, `host.containers.internal`), with 0-MB 1-click adoption (`POST /v1/embedder/adopt` with strict canonical URL validation and vector-space switch confirmation), boot-time + hot readiness-watcher auto-adoption, automatic `managed_child` / `embedder.json` cleanup when switching to an external embedder, and 1-click local LLM switching in Settings and the offline System card. Enforces strict guards: Docker native-install refusal (`in_docker == true` → HTTP `400`), anti-RCE allowlist + kernel loopback/Bearer auth + zero shell interpolation, preflight `>= 1536 MB` free-disk check + `< 8 GB` RAM advisory + single-flight `409 Conflict` + `.part` cleanup on cancel, and PID ownership (`:8082` no-double-spawn, byte-for-byte `<exe_dir>/embedder.json` parity with `sfoltire-tray.exe`, clean child teardown on graceful shutdown, and automatic background 1024d chunk backfill).
- **Instant Docker Startup (`condition: service_started`) & Automatic Readiness Backfill (`docker-compose.yml`, `service.rs`, `embed.rs`)** — `sfoltire` now starts immediately once `postgres` is healthy without waiting for first-run embedder weight downloads, serving 3-leg search (`FTS + pg_trgm + AST/PPR + Truth`) right away and automatically reconciling vector space + backfilling pending `memory_block_chunks` as soon as the embedder passes `/health`.
- **Gentle-Inspired Web UI Visual & Typography Refresh (`static/styles.css`, `static/index.html`, `static/app.js`)** — Raised base typography to `14px` (`line-height: 1.5`) and tables to `13px` (`8px 10px` padding, crisp `tabular-nums`), expanded card breathing room (`18–20px`), and introduced a warm charcoal + brand teal (`#131110` / `#1b1816` / `#25211e` / `#5eead4`) dark theme paired with a warm-neutral off-white (`#f7f6f4` / `#ffffff` / `#0d9488`) light theme while keeping zero external CDNs, zero `.innerHTML`, and 100% 4-locale (`es`/`en`/`pt`/`zh`) parity.

### Fixed & Hardened

- **Docker ONNX Embedder `tokenizers 1.0` Startup Crash (`docker/embedder/Dockerfile`, `docker/embedder/server.py`)** — Fixed the `v0.2.0` Linux/Docker 1-liner failure (`AttributeError: 'tokenizers.Tokenizer' object has no attribute 'enable_truncation'` caused by unpinned `pip install tokenizers` pulling `tokenizers 1.0.0+` where `enable_truncation()`/`no_padding()` were removed): pinned deterministic major/minor package bounds (`tokenizers>=0.20,<1.0`, `numpy>=1.26,<3`, `onnxruntime>=1.19,<2`, `huggingface_hub>=0.25,<3`) in `docker/embedder/Dockerfile`, added a dual-API `configure_and_compile_tokenizer()` adapter in `docker/embedder/server.py` supporting both `tokenizers 0.x` and `tokenizers 1.x` (`Truncation` + `.compile()`), and ensured `install.sh` / `install.ps1` Option `[1]` pulls fresh `:latest` GHCR images before `docker compose up -d`.
- **True `_MAX_CTX` Ceiling Precedence (`service.rs`)** — `model_max_ctx_for` / `resolve_model_ctx` now fetches the cached `/models` catalog first and applies `min(exact_catalog_ctx, alias_ceiling)` (falling back to conservative `min(catalog_min, alias_ceiling)` for unlisted models, never `p99`, and `alias_ceiling` alone only when the catalog is empty/unavailable), preventing smaller `4K`/`8K`/`32K`/`128K` models on OpenRouter from being inflated to `163840`.
- **Global Indexer NUL-Byte & TOCTOU Hardening (`indexer.rs`)** — Rejects NUL (`0x00`) bytes across **all** recognized file types (code and prose), purges stale rows when a previously indexed file turns binary, replaces unbounded `metadata() -> fs::read()` with bounded `File::open + Read::take(max_file_bytes + 1)`, and verifies `watch::run`'s initial code-only full scan behavior on prior research entries.
- **`GET /health` Unauthenticated `watch_roots` Omission** — Omits `watch_roots` completely from `/health` whenever `SFOLTIRE_API_TOKEN` is configured and the request is unauthenticated.
- **Sessions UI & Blackboard Badge Polish** — Raised `/v1/sessions` limits (`200` default on `7d`/`All`, expandable to `500` via `Load more` with localized truncation notice), updated the session messages counter to show `(loaded / total)` when a session exceeds the 500-message UI viewport cap, fixed `SAVED (%)` dilution on long monotonic sessions by computing live-window reduction `saved / (live + saved)`, synchronized table `⚡` badges with `Compactions (⚡)`, prevented `TOK/S` right-edge clipping with compact timestamps, and removed the duplicate `T0 · T0` tier prefix in the Blackboard dossier header.
- **Fail-Fast Duplicate Port Bind & Runtime Container Detection (`main.rs`, `proxy/server.rs`, `embedder_manager.rs`)** — `sfoltire serve` now binds `cfg.bind` before running migrations, DB connections, embedder resume/auto-adopt, watchers, or GC so accidental duplicate launches on the same port fail immediately with zero side effects and an actionable `--bind` hint; unified `/v1/runtime` container detection with `embedder_manager.is_in_docker()` (including Podman `/run/.containerenv`) and fixed `status_json` so a healthy embedder is never masked by a prior `canceled` install state.
- **README Copy-Paste Trap, Ubuntu Docker Socket & Installer Hardening** — Removed bare `docker compose up -d` from the top of all four READMEs (`EN`/`ES`/`PT-BR`/`ZH`) in favor of the true 1-line copy-paste installers plus a plain-language "desk + filing cabinet" explanation; fixed fresh Ubuntu `/var/run/docker.sock` `permission denied` handling (`sudo docker` + `usermod -aG docker` + `newgrp docker` hint instead of misreporting a dead daemon), inactive `docker.service` startup, and missing `docker-compose-v2` / `docker-compose-plugin`; fixed keg-only Homebrew `postgresql@17` `PATH` resolution immediately after install on macOS; smoothed Windows `install.ps1` Option `[3]` binary upgrades when `.env` already exists (`Re-run sfoltire init wizard? [y/N]`, default `N`); verified GitHub Release `sha256:...` asset digests on `llama.cpp` Windows zip downloads (`JD-A-002`); and upgraded CI/Release workflows to `actions/checkout@v7` and `actions/cache@v6` (Node 24).

### Licensing

- **`AGPL-3.0-only` remains active** across the workspace, embedded Web UI, and Windows system-tray companion (`crates/sfoltire-tray`).

## [0.2.0] - 2026-12-22

Major release focused on lossless long-horizon compression on a single consumer GPU, deterministic epistemic adjudication, exhaustive counting, multi-upstream routing, and protocol breadth.

### Retrieval & Hubness — Small-to-Big Chunks + CSLS

- Hierarchical **Small-to-Big** indexing (`memory_block_chunks`, migration `003_memory_block_chunks.sql`): small retrieval chunks with parent `memory_blocks` expansion, tracked by `/health` `embedding_pending_blocks` and per-project `embedding_queues` counters.
- **CSLS** (Cross-domain Similarity Local Scaling) over `halfvec(1024)` embeddings (`hub_baseline`) to penalize hubness.
- **4-leg Hybrid RAG** (`db/search.rs`): `FTS (english + simple)` + `pg_trgm` + `halfvec(1024)` cosine + Personalized PageRank, fused with dynamic **DBSF** (`dbsf_fuse`, μ ± 3σ) plus optional 2-hop expansion (`expand_terms`), `regex`, and `since` filtering.
- Embedder query bank (`embed_query_bank`, migration `004_lz4_and_csls.sql`) and `LZ4` message compression (`raw_content`).
- `Harrier-0.6B` `1024d` CPU ONNX embedder profile (`InstructQueryOnly`) in the multi-arch (`amd64`/`arm64`) Docker embedder image.

### Dynamic EOQ `EpochPolicy` & Lossless Episodic Rollup

- Unified closed-form EOQ `EpochPolicy` (`crates/sfoltire-core/src/epoch.rs`): dynamic `eff_reserve = reserve_output.min(max_ctx / 3)`, empirical `mean_turn_tokens`, and post-sweep irreducible floor `L_floor = E_live - S_reclaimable` drive a dynamic sweep threshold `H_dyn` (no fixed magic band), scaling from `16K` to `1M` windows and quantization quanta.
- **KV-prefix preservation** below the active watermark (`preserve_prefix_below_watermark`), historical CoT pruning synchronized with calibrated token estimation, and monotonic `is_folded_stub` guards against re-folding `[folded:...]` stubs.
- **Lossless Episodic Rollup**: consolidated sweeps emit collidable-safe `[sfoltire_archive: offloaded ...; NOT compacted, recall_memory]` tombstones (prefix-compatible with legacy `[epoch_tombstone:`), while near-duplicate turns collapse into `[DELTA vs mem:...]` / `[IDENTICAL to mem:...]` stubs.
- **AST-Distance Eviction** (`ast_eviction.rs`): active-frontier detection from Path/File/Read/ToolCall signals, `min_keep = 1` on unclosed `Read` blocks, and **soft page-fault** re-read detection (`[sfoltire_reread: ...]`) that pins reread paths and raises work pressure.

### Failed-Attempts Ledger & Anti-Loop

- `failed_attempts` ledger (migration `005_failed_attempts.sql`) feeding recent failed test/command attempts back into context planning to break repeated agent loops.
- `session_events` (migration `006_session_events.sql`) and inter-turn loop detection; `loop_break` can terminate runaway reasoning streams without synthesizing false `finish_reason: "stop"` (uses `"length"` on truncation).

### Truth Ledger v2.1, Witness Gating & Blind Dual-Pass

- **Witness-gated `VERIFIED_TRUE`**: `report_fact` requires a deterministic Rust-verified witness (`mem:<id>[#Lx-Ly|#json:/ptr=val]`, `code:<id>[#Lx-Ly]`, `file:<path>[#Lx-Ly|#json:/ptr=val]`, `event:<id>`, `count_exact:<mode>[@scope]:<pattern>:<N>`); unverified claims degrade to `CLAIMED` and never overwrite `VERIFIED_TRUE`.
- Migration `008_truth_adjudication.sql`: full-sentence propositions with `scope_json`, `halfvec(1024)` topic-cluster embeddings (`truth_topic_clusters`), `CONTESTED`/`CONSENSUS_SUPPORTED` states, bipolar argument edges (`ATTACKS`, `SUPPORTS`, `QUALIFIES_SCOPE`, `DEPENDS_ON`), and cross-family blind dossiers/verdicts via `truth_adjudicate`.
- Migration `009_truth_audit_and_explainability.sql`: fail-closed span validation, `dry_run` preflight, canonical `file:` resolution and JSON Pointer selectors, audited soft revocation (`revoked_by`, `revoked_reason`, `downgrade_reason`), confidence caps by evidence tier (`T0..T3`), and witness excerpts with `content_sha256` + `entailment_claim`.
- **Explainable Blackboard Web UI**: live-refreshing Truth tab with master-detail drawer (`GET /v1/truth/{id}/detail`) showing proposition, scope, witness SHA-256 excerpts, argument graph, and adjudication history (zero `innerHTML`, `es`/`en`/`zh` parity).

### Exhaustive Counting — OOLONG `count_exact` & `count_semantic`

- `count_exact` SQL/scoped counting witness for deterministic aggregation across session blocks or canonical corpus.
- `count_semantic` two-pass map-reduce estimator using the embedder and SQL cache (`007_semantic_map_cache.sql`), always labeled `SEMANTIC_ESTIMATE` with `estimated_count`, `evaluated_chunks`, `cache_hits`, `unverified_above_cap`, and never overwriting `VERIFIED_TRUE`.

### Multi-Upstream, Protocol Translators & Streamable HTTP MCP

- Named multi-upstream routing: `/u/<alias>/v1`, composable `/p/<slug>/u/<alias>/v1`, and `X-Sfoltire-Upstream` header; API keys stay in env (`SFOLTIRE_UPSTREAM_<ALIAS>_API_KEY`) or request headers, never persisted.
- Native protocol translators `/v1/messages` (Anthropic, for Claude Code) and `/v1/responses` (OpenAI Responses, for Codex CLI), streaming and non-streaming, preserving `tools`, `thinking`/`redacted_thinking`, and `stop_reason`.
- Streamable HTTP MCP endpoint `POST /mcp` (and `/p/<slug>/mcp`) embedded in the Axum process with Bearer auth support, alongside the stdio MCP server.
- `sfoltire integrate` detects Gentle Shell and configures HTTP MCP URLs; optional `reasoning_effort` normalization.

### Gateway, Web UI, Maintenance & Packaging

- Web UI: consistent `SAVED (%)`, activity time-window selector, resizable persisted columns, safe dynamically bounded panel heights, independent sessions detail scroll, and unified brand emblem across favicon, sidebar, and Windows tray.
- Also fixes a race condition in the async embed worker (`db/store.rs`, `embed.rs`): deleted or orphaned block IDs are filtered out (`filter_existing_block_pairs` + `INNER JOIN memory_blocks`) instead of aborting the whole batch on a foreign-key violation.
- `sfoltire gc --older-than <duration>` for orphaned sessions, old `session_events`, ephemeral blocks, and `VACUUM (ANALYZE)`.
- `sfoltire doctor` read-only readiness check (masked credentials) and `sfoltire init` interactive topology wizard.
- Windows portable/WSL2 installer helpers, Linux/macOS installers with SHA-256 verification, update flow, and Node 24-compatible CI workflows.
- Zero OpenSSL (`rustls` throughout), public-repo hygiene tests, and cross-platform release builds.

### Benchmarks & Documentation (`v0.2.0` dossier)

- Verified benchmark raw outputs stored locally under `assets/Papers/BENCH-V020-RAW/` (benchmark tables in `docs/index.html`, `docs/assets/benchmarks-hero.svg`, and the four READMEs are generated strictly from those JSON files).
- Quad-lingual READMEs (`English`, `Español`, `Português`, `简体中文`) and refreshed clean showcase screenshots (`docs/assets/ui-dark.png`, `docs/assets/ui-light.png`).

### Licensing

- **Project license migration: Apache-2.0 → AGPL-3.0-only.** The full `LICENSE` text, `Cargo.toml` manifests, the README badges/ecosystem table, and the benchmark hero graphic now declare AGPL-3.0-only. Earlier releases (`v0.1.x`) remain Apache-2.0; no code was relicensed retroactively.

## [0.1.7] - Previous release

- Baseline local OpenAI-compatible Context Gateway, ReFold, 4-layer architecture, initial Truth Ledger, installer/tray tooling, and Docker stack.
