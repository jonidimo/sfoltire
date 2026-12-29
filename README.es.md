[English](README.md) | **Español** | [Português](README.pt-BR.md) | [简体中文](README.zh.md)

# sfoltire

[![CI](https://github.com/jonidimo/sfoltire/actions/workflows/ci.yml/badge.svg)](https://github.com/jonidimo/sfoltire/actions/workflows/ci.yml) [![Release](https://img.shields.io/github/v/release/jonidimo/sfoltire)](https://github.com/jonidimo/sfoltire/releases) [![Licencia](https://img.shields.io/badge/license-AGPL--3.0--only-blue)](LICENSE) ![rustls, zero OpenSSL](https://img.shields.io/badge/Rust-rustls%20%C2%B7%20zero--OpenSSL-orange?logo=rust) [![Benchmark Dossier](https://img.shields.io/badge/Benchmark%20Dossier-interactive-blue)](https://jonidimo.github.io/sfoltire/)

Pensá en la ventana de contexto de tu IA local como un **escritorio chico**: cuando se acumulan chats largos de código, lecturas de archivos y salidas de herramientas (`106K–131K` tokens en una GPU de 24 GB), el escritorio se desborda y la sesión muere con `HTTP 400 context_length_exceeded`.

**sfoltire** se ubica de forma transparente entre **Tu App de IA → `sfoltire (:8083)` → Tu IA Local**, junto a un **archivador** local en PostgreSQL 17 y un **embedder** liviano local. A medida que crece la sesión, archiva los turnos viejos dejando fichas índice compactas, recupera líneas exactas o hechos verificados bajo demanda y mantiene liviano el escritorio activo durante horas — 100% offline.

**Instalación en 1 línea (pulsá `Enter` una vez para instalar y lanzar automáticamente, o `m` para el menú completo):**
- **Linux / macOS:**
  ```bash
  curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.sh | bash
  ```
- **Windows (PowerShell — sin Docker ni permisos de Administrador):**
  ```powershell
  irm https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.ps1 | iex
  ```
Luego abrí `http://127.0.0.1:8083` y pegá `http://127.0.0.1:8083/v1` en tu cliente de IA.

<p align="center"><img src="docs/assets/benchmarks-hero.svg" alt="sfoltire v0.2.0: supervivencia a desborde B5 8/8 vs 0/8 y reducción de pico B2" width="900"></p>
<p align="center"><img src="docs/assets/benchmarks-retrieval-counting.svg" alt="sfoltire v0.2.0: progresión de recuperación B6 hasta R@5 1.000 y conteo exacto OOLONG 30/30 vs 0/30" width="900"></p>


**Cero configuración manual de base de datos:**
- **Windows:** el instalador de 1 línea incluye un **PostgreSQL 17 portable + `pgvector` precompilado** en espacio de usuario (sin Docker, sin privilegios de Administrador; la app de bandeja lo inicia y detiene limpiamente como una BD embebida).
- **Linux / macOS:** el instalador de 1 línea configura el stack precompilado de Docker Compose (gateway, PostgreSQL 17 + `pgvector` y el embedder multi-arch `Harrier-OSS-0.6B` ONNX INT8 de ~373 MB, resolviendo permisos de socket Docker en Ubuntu fresco y Compose v2 automáticamente) o el binario nativo en `~/.local/bin/sfoltire` + PostgreSQL 17 local (`apt`/`dnf`/`pacman` o Homebrew en macOS). Para `git clone` + Docker Compose manual, mirá [Inicio rápido](#inicio-rápido-cero-configuración-manual-de-bd) más abajo.

<details>
<summary><strong>¿Por qué PostgreSQL 17 en lugar de SQLite?</strong></summary>

1. **Concurrencia multi-agente / multi-LLM:** cuando subagentes en paralelo, el file watcher, los embeddings en segundo plano y el libro de verdad escriben al mismo tiempo, el lock de escritor único de SQLite se vuelve un cuello de botella real.
2. **Las 4 patas de recuperación en un solo motor ACID:** `pgvector` (`halfvec(1024)` + HNSW), `pg_trgm` para coincidencia difusa de símbolos/typos, FTS nativo (`english + simple`) y CTEs SQL recursivos para recorrido del grafo AST e invalidación `STALE`, sin pegar múltiples extensiones.

*(A futuro podría evaluarse un modo lite embebido para un solo agente.)*
</details>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/ui-light.png">
    <img alt="Interfaz web de sfoltire" src="docs/assets/ui-light.png" width="900">
  </picture>
</p>

## Benchmarks destacados (`v0.2.0`)

Medido en una RTX 3090 (24 GB) con **Qwen4-35B-A3B** (TabbyAPI EXL3, `131,072` ctx) y **Qwen3.8-27B** (`llama.cpp` Q4_K_M, `106,496` ctx) junto a `Harrier-0.6B` (`1024d` CPU). Todas las cifras provienen de corridas JSON verificadas en `v0.2.0`.

<details>
<summary><strong>Tabla completa de benchmarks (todas las suites)</strong></summary>

| Suite | Direct | Headroom `0.46.0` | **sfoltire `v0.2.0`** |
| --- | --- | --- | --- |
| **B5** Desborde real (Qwen4 `185K > 131K`) | `0/8` (`HTTP 400` T3) | `0/8` (`HTTP 400` T3) | **`8/8`** (pico `41.0K–41.8K`, 4/4 turnos) |
| **B5** Desborde real (Qwen3.8 `116K > 106K`) | `0/8` (`HTTP 400` T2) | `0/8` (`HTTP 400` T2; passthrough — mismos turnos que `direct`, no evidencia independiente) | **`8/8`** (pico `40.7K–41.2K`, 4/4 turnos) |
| **B2** Pico de contexto (~65K Python, Qwen4 `low`) | `97.3K` (`8/8`) | `97.8K` (`8/8`) | **`31.5K`** (`-67.7%`, `8/8`, `24.8s` vs `41.1s`) |
| **B1** Suma de tokens (Qwen4 `off`/`low`) | `59.3K` / `61.0K` (`8/8`) | `39.4K` / `39.3K` (`8/8`) | **`4.5K` / `10.6K`** (`-92.5%` / `-82.6%`, `8/8`) |
| **B4** Agente real (`Pi 1.10.0`, mediana `n=3`) | Qwen4 `low` `9/9` (`82.3%` KV, `18.35s`) | — | **`9/9`** (`81.7%` KV, `14.72s`, pico `6.8K` vs `17.8K`; KV monotónico `3/3`) |
| **B6** Small-to-Big + `expand_terms` (`299` bloques) | `FTS` `R@1 0.200` / `R@5 0.200` | — | `vector_only` `R@1 0.520` · `3-leg` `R@1 0.760` · **`4-leg 2-hop R@5 1.000`** (`MRR 0.788`, `9.09 ms`) |
| **B6** Escala 5K filas (`2,500` aristas, `n=50`) | `FTS` `53.7 ms` P50 | — | **`hybrid_4way 59.2 ms` P50** (`vector_hnsw 0.86 ms`, filtrado `1.46 ms`) |
| **B7** Truth Ledger `v2.1` (`T1–T9`) | — | — | **`T1–T5`, `T6a`, `T7–T9` PASS** (`T9`: fallo cerrado en spans, `dry_run` 0 escrituras, `#json:/ptr`, baja lógica `0.0%` fuga); `T6b_chat_e2e_recall` PARCIAL (pasa en `low`, falla en `off`) |
| **B8** Conteo global OOLONG | Top-K (`k=5`): `0/30` (`0%`) | — | **`count_exact 30/30` (`VERIFIED_TRUE`)** · caché `count_semantic` `4.8 ms` (`0` llamadas GPU) |
| **RULER** `cwe + fwe @ 32K` (`n=20`) | Qwen4 `99.5%` (`344.8s`) · Qwen3.8 `85.0%` (`1194.5s`) | — | **`99.5%`** (`23.6s`*) · **`85.0%`** (`1265.2s`, passthrough sin degradación) |
| **NoLiMa v2** (`216K > 131K` Qwen4 / `184K` direct `· 185K` sfoltire `> 106K` Qwen3.8) | `HTTP 400` (`cp B`) | — | **0 HTTP 400** (Qwen4: `2/2` literal, `3/6` NoLiMa; Qwen3.8: `1/2` literal, `0/6` NoLiMa) |

</details>

*\*Divulgación honesta: en `RULER` de Qwen4 (`99.5%` vs `99.5%`) y `LongMemEval` (`3/5` vs `4/5`, heurística regex, 1 `finish_reason: "length"` con `max_tokens=500`), `direct` corrió justo antes de `sfoltire` y calentó el prefix cache de TabbyAPI. En `B1/B2` sintético sin loop ejecutor de tools, `xhigh` emitió `tool_calls` ocasionalmente (Qwen4 `B1 xhigh sfoltire` `0/8`; Qwen4 `B2 xhigh` recheck EOQ `1/8` → `8/8` en reintento); Qwen3.8 `B2 xhigh sfoltire` se detuvo antes (`0/8`, `758` tokens de salida) mientras `low` pasó `8/8`. Todos los detalles están en [`docs/index.html`](docs/index.html).*

### 👉 [**Abrir el dossier interactivo de benchmarks**](https://jonidimo.github.io/sfoltire/) — cuatrilingüe (`ES`/`EN`/`PT`/`ZH`), oscuro/claro, sin CDNs externos

## Novedades de `v0.2.0`

- **Sub-chunks Small-to-Big + CSLS (`003`/`004`):** tabla `memory_block_chunks` (`halfvec(1024)` + HNSW), mitigación de hubness `CSLS`, compresión `LZ4` y fusión dinámica **DBSF** (`dbsf_fuse`) con `expand_terms`, `regex` y `since`.
- **EOQ `EpochPolicy` dinámico y Rollup sin pérdida:** umbral de barrido cerrado `H_dyn` calculado desde el piso irreducible `L_floor`, `preserve_prefix_below_watermark`, inmunidad `is_folded_stub`, colapso de near-duplicates (`[DELTA vs mem:...]`), rollups episódicos (`[sfoltire_archive: ...]`) y evicción por distancia AST (`d_AST`) con *soft page-fault* (`[sfoltire_reread: ...]`).
- **Truth Ledger `v2.1` e Inspector Explicable Web UI (`008`/`009`):** `VERIFIED_TRUE` condicionado a testigo determinista, preflight `dry_run`, validación cerrada de `#Lx-Ly`, selectores `#json:/ptr=val`, adjudicación ciega cross-familia (`truth_adjudicate`), estados `CONTESTED`/`CONSENSUS_SUPPORTED`, baja lógica auditada y drawer maestro-detalle en vivo (`GET /v1/truth/{id}/detail`).
- **Conteo global exhaustivo (`007`):** `count_exact` (`VERIFIED_TRUE`, sin doble conteo AST) y `count_semantic` (`SEMANTIC_ESTIMATE` con caché SQL).
- **Multi-Upstream, traductores nativos y MCP HTTP:** `/u/<alias>/v1`, `/p/<slug>/u/<alias>/v1`, **`/v1/messages`** (Anthropic / Claude Code), **`/v1/responses`** (OpenAI Responses / Codex CLI), **`POST /mcp`** integrado (y `/p/<slug>/mcp`), integración con `Gentle Shell` y `sfoltire gc`.
- **Embedder multi-arch liviano:** Docker Compose ahora usa **`Harrier-OSS-0.6B` ONNX INT8** (`amd64`/`arm64`, ~373 MB vs ~2.3 GB `bge-m3` TEI, disponible con `--profile tei`).
- **Identidad visual unificada y resiliencia del embedder:** emblema coherente entre favicon, barra lateral y bandeja de Windows, más filtrado de IDs huérfanos para evitar rollbacks FK en `db/store.rs` / `embed.rs`.

## Inicio rápido (cero configuración manual de BD)

**Linux / macOS (instalador inteligente de 1 Enter)** — ejecuta chequeos previos (OS/arch, RAM/disco, socket de Docker/Compose v2, PostgreSQL 17, puertos de LLMs locales y harnesses), verifica SHA-256 y resalta la ruta recomendada. Pulsá **`Enter`** para instalar y lanzar automáticamente (`--auto` en modo no interactivo), o **`m`** (`--manual`) para abrir el menú completo (stack Docker, binario nativo `~/.local/bin` + `apt`/`dnf`/`pacman` o Homebrew `postgresql@17` + `pgvector` — ver también [`packaging/macos/sfoltire.rb`](packaging/macos/sfoltire.rb) — integración de harnesses, selector de embedder, actualización y **`[u]` Desinstalar**):

```bash
curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.sh | bash
```

**Windows 10 / 11 / LTSC (PowerShell, instalador inteligente de 1 Enter)** — verifica SHA-256 y recomienda **Instalación Nativa Completa** (PostgreSQL 17 portable + `pgvector` precompilado bajo `%LOCALAPPDATA%\Programs\sfoltire` + bandeja nativa, sin Docker ni Administrador). Pulsá **`Enter`** para instalar y lanzar automáticamente (`-Auto` no interactivo), o **`m`** (`-Manual`) para el menú completo (Nativa Completa, Stack Docker, actualización de binario + bandeja, selector de embedder, integración de harnesses, helper WSL2 + Docker Engine en builds antiguos y **`[u]` Desinstalar**):

```powershell
irm https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.ps1 | iex
```

**Docker Compose manual (cualquier OS, baja imágenes precompiladas de `ghcr.io`):**

```bash
git clone https://github.com/jonidimo/sfoltire.git && cd sfoltire && cp .env.example .env && docker compose up -d
```

Abrí `http://localhost:8083` (interfaz web) y apuntá tus agentes a:
- OpenAI Chat: `http://127.0.0.1:8083/v1` (o aislado por KB `http://127.0.0.1:8083/p/<slug>/v1`, por upstream `http://127.0.0.1:8083/u/<alias>/v1`, o `/p/<slug>/u/<alias>/v1`)
- Anthropic Messages (Claude Code): `http://127.0.0.1:8083/v1/messages`
- OpenAI Responses (Codex CLI): `http://127.0.0.1:8083/v1/responses`
- MCP Streamable HTTP: `http://127.0.0.1:8083/mcp` (o `/p/<slug>/mcp`)

```text
 Claude Code · Codex CLI · OpenCode · Pi · Gentle Shell · Hermes · Cursor · Cline
        └──► sfoltire :8083  (gateway · RAG DBSF · ReFold EOQ · Truth Ledger v2.1 · /mcp)
                └──► Local (TabbyAPI / llama.cpp / LM Studio / Ollama) o Cloud (/u/<alias>/v1)
```

> [!TIP]
> **Desinstalación (1 comando):** Windows: menú `[u]` en `install.ps1` o `irm https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/uninstall.ps1 | iex` (`-Purge` borra datos). Linux/macOS: menú `[u]` o `curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/uninstall.sh | bash` (`--purge` borra `~/.sfoltire`).

> [!IMPORTANT]
> **Windows + Docker Desktop:** activá **"Serve on Local Network"** en LM Studio o corré `llama-server` / TabbyAPI con `--host 0.0.0.0` para que `host.docker.internal` llegue al LLM. En **Windows 10 LTSC 2021** (`21H2`), Docker Desktop no está soportado — usá la opción **`[1]` Nativa Completa** (PG17 portable + `pgvector`, sin Admin) o la opción **`[6]`** (WSL2 + Ubuntu + Docker Engine).

> **OpenCode + Ollama:** mantené intacto el provider nativo `ollama` de OpenCode y agregá uno separado llamado `sfoltire` apuntando a `http://127.0.0.1:8083/v1`. En Ollama arrancá `ollama serve` con `OLLAMA_CONTEXT_LENGTH=32768` (o tu ventana real).

## Comparación con el ecosistema

Cada proyecto opera en una capa distinta; es un mapa factual, no un ranking.

| Herramienta | Capa / Arquitectura | Licencia y precio |
| --- | --- | --- |
| **sfoltire v0.2.0** | Gateway HTTP de contexto transparente + `/mcp` Streamable HTTP + PG17/`pgvector`/`tree-sitter` + Truth Ledger v2.1 + conteo global OOLONG | AGPL-3.0-only · 100% offline · tokens ilimitados |
| `Headroom` | Proxy HTTP de contexto transparente (nuestro comparador empírico directo en B1/B2/B3/B5) | Apache-2.0 |
| `HOL Guard + CIGAR` (hol.org) | App de escritorio gratuita (macOS/Windows/Linux) o `pipx install hol-guard`; runtime local open source, sin modelo/cuenta/API key. **CIGAR** opcional (Context Intelligence Graph Agentic Runtime): hook de prompt Guard local Apache-2.0 que inyecta punteros `archivo:rango-líneas` antes del prompt | Runtime local open source · planes cloud opcionales (HOL = Hashgraph Online): Free $0 / Solo $4.99 / Pro $15 / Team $30 por asiento/mes (aprobación cloud + sincronía de recibos) · sin tope de tokens declarado |
| `LeanCTX` | Servidor MCP en Rust (~78 tools / 5 puntos de entrada unificados) + capa de shell hooks; capa de herramientas del agente, no proxy HTTP transparente | Apache-2.0 |
| `Context Mode` | Sandbox MCP en TypeScript + SQLite FTS5; capa MCP del lado del agente | Elastic License 2.0 (source-available) |
| `RTK` | Filtro CLI en Rust para stdout; capa complementaria de terminal, no proxy HTTP | Apache-2.0 (CLI) + BUSL-1.1 (engine) |

## Limitaciones honestas

- **Cola de embeddings en proceso:** los trabajos de embedding en background corren dentro de `sfoltire serve`; múltiples réplicas requieren una cola externa.
- **Techo `halfvec(1024)`:** vectores menores (`384/512/768d`) se rellenan con ceros preservando la similitud coseno; modelos `>1024d` se truncan salvo cambiar el tipo de columna.
- **Recall implícito NoLiMa 1-hop:** bajo desborde extremo (`185K–216K` crudos), las agujas literales sobreviven bien (`2/2` Qwen4, `1/2` Qwen3.8), mientras las consultas implícitas sin solape léxico siguen siendo más difíciles post-plegado (`3/6` Qwen4, `0/6` Qwen3.8).
- **Sesiones cortas bajo watermark:** debajo del 45% casi no se pliega; `B4 Pi` (`n=3`) preserva KV cache (`81.7%` vs `82.3%` en Qwen4 `low`, `88.1%` vs `87.9%` en Qwen3.8 `low`).
- **Token Bearer único estático:** adecuado para loopback y LAN confiable, no para RBAC multi-tenant.

---

## Servidor MCP (`11` herramientas — `stdio` y HTTP `/mcp`)

`recall_memory`, `search_hybrid`, `list_projects`, `upsert_project`, `truth_query`, `report_fact`, `truth_adjudicate`, `blackboard_stats`, `count_exact`, `count_semantic`, `code_inspect`.

## Comandos CLI principales

```text
sfoltire serve | migrate | doctor | init | integrate | index | watch | mcp | query | bench | hygiene | gc
```

`sfoltire index ./paper --project paper --include-research-docs` también indexa archivos de Stata (`.do`, `.ado`, `.mata`), R (`.R`, `.Rmd`), LaTeX (`.tex`, `.bib`, `.sty`), SQL (`.sql`) y Quarto (`.qmd`) como texto UTF-8, sin ejecutarlos. Las extensiones se reconocen sin distinguir mayúsculas y minúsculas. Se conservan las rutas y los números de línea. Revisa la carpeta antes de indexarla, especialmente los volcados SQL.

Usa `"include_research_docs": true` en `POST /v1/index` o, junto con `"index_root": true`, en `POST /v1/projects` o la herramienta MCP `upsert_project`. Repite la opción en cada escaneo. Un escaneo completo sin ella retira estos archivos del índice. El seguimiento en tiempo real sigue limitado al código.

## Enrutamiento multi-upstream (`/u/<alias>/v1`)

Ruteá cualquier upstream compatible con OpenAI — en la nube o en la LAN — a través de sfoltire,
para que su tráfico quede registrado, fold-eado y observable igual que el LLM local por defecto.
Agregá aliases en caliente desde `Configuración → Upstreams adicionales (+ Agregar Upstream)` (`POST /v1/upstreams` escribe `.env` con permisos `0600` + backup `.env.bak` y recarga en memoria sin tocar PostgreSQL) o definilos en `.env` (auto-descubrimiento vía `_URL`; `SFOLTIRE_UPSTREAMS` es JSON opcional, no separado por comas; `default` está reservado para `SFOLTIRE_UPSTREAM`):

```env
SFOLTIRE_UPSTREAM_OPENROUTER_URL=https://openrouter.ai/api/v1
SFOLTIRE_UPSTREAM_OPENROUTER_API_KEY=CHANGE_ME
# Opcionales por alias: _MODEL, _MAX_CTX, _THINKING_MODE, _REASONING_EFFORT_MAP
SFOLTIRE_UPSTREAM_OPENROUTER_MAX_CTX=163840
```

Después llamá a `http://127.0.0.1:8083/u/openrouter/v1/chat/completions` (o apuntá cualquier
cliente compatible con OpenAI a esa base URL). sfoltire resuelve el watermark de fold contra la
ventana de contexto real del modelo pedido desde el catálogo `/models` del upstream (`min(catalog_ctx, _MAX_CTX)` como techo cuando `_MAX_CTX > 0`, match exacto primero, fallback conservador `min(catalog_min, _MAX_CTX)`, nunca `p99`) y lo persiste por sesión,
así la UI y la telemetría muestran el denominador verdadero en vez del default global.

Notas:
- **Google Gemini**: `SFOLTIRE_UPSTREAM_GOOGLE_URL=https://generativelanguage.googleapis.com/v1beta/openai`.
  Solo funcionan API keys compatibles con OpenAI (o vía OpenRouter); las keys que empiezan con
  `AQ.` son keys OAuth de suscripción para los clientes propios de Google y ahí se rechazan (400) —
  y enrutar OAuth de suscripción por clientes de terceros viola los ToS. Creá una API key plain en
  AI Studio ("Get API key") o usá OpenRouter.
- **Claude Code** puede rutear localmente por la superficie Anthropic-compatible de sfoltire (`/v1/messages`)
  sin suscripción paga de Anthropic. Registrá MCP con `claude mcp add --transport http --scope user sfoltire http://127.0.0.1:8083/mcp` y en `~/.claude/settings.json`:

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

  `ANTHROPIC_BASE_URL` NO debe terminar en `/v1` (Claude Code agrega `/v1/messages` solo) y
  `ANTHROPIC_API_KEY` debe ser `""` junto con `ANTHROPIC_AUTH_TOKEN` para que Claude Code nunca caiga en auth de Anthropic.
  Fijar `CLAUDE_CODE_MAX_CONTEXT_TOKENS` y `CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT: "1"` evita que Claude Code asuma 1M en modelos que no son de Claude. Reiniciá Claude Code después de cambiar `env`.

## Más información

La referencia técnica completa (rutas HTTP, variables de entorno, detalles de `integrate` y tablas completas de benchmarks) está en [README.md](README.md) (inglés), [CHANGELOG.md](CHANGELOG.md) y en el [dossier interactivo](https://jonidimo.github.io/sfoltire/) (`ES`/`EN`/`PT`/`ZH`).
