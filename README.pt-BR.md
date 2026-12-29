[English](README.md) | [Español](README.es.md) | **Português** | [简体中文](README.zh.md)

# sfoltire

[![CI](https://github.com/jonidimo/sfoltire/actions/workflows/ci.yml/badge.svg)](https://github.com/jonidimo/sfoltire/actions/workflows/ci.yml) [![Release](https://img.shields.io/github/v/release/jonidimo/sfoltire)](https://github.com/jonidimo/sfoltire/releases) [![Licença](https://img.shields.io/badge/license-AGPL--3.0--only-blue)](LICENSE) ![rustls, zero OpenSSL](https://img.shields.io/badge/Rust-rustls%20%C2%B7%20zero--OpenSSL-orange?logo=rust) [![Benchmark Dossier](https://img.shields.io/badge/Benchmark%20Dossier-interactive-blue)](https://jonidimo.github.io/sfoltire/)

Pense na janela de contexto da sua IA local como uma **mesa de trabalho pequena**: quando conversas longas de código, leituras de arquivos e saídas de ferramentas se acumulam (`106K–131K` tokens em uma GPU de 24 GB), a mesa transborda e a sessão cai com `HTTP 400 context_length_exceeded`.

O **sfoltire** fica de forma transparente entre **Seu App de IA → `sfoltire (:8083)` → Sua IA Local**, acompanhado de um **arquivo** local em PostgreSQL 17 e um **embedder** local leve. Conforme a sessão cresce, ele arquiva turnos antigos deixando fichas de índice compactas, traz linhas exatas ou fatos verificados de volta à mesa sob demanda e mantém sessões de horas rápidas — 100% offline.

**Instalação em 1 linha (pressione `Enter` uma vez para instalar e iniciar automaticamente, ou `m` para o menu completo):**
- **Linux / macOS:**
  ```bash
  curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.sh | bash
  ```
- **Windows (PowerShell — sem Docker e sem Administrador):**
  ```powershell
  irm https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.ps1 | iex
  ```
Depois abra `http://127.0.0.1:8083` e cole `http://127.0.0.1:8083/v1` no seu app de IA.

<p align="center"><img src="docs/assets/benchmarks-hero.svg" alt="sfoltire v0.2.0: sobrevivência a overflow B5 8/8 vs 0/8 e redução de pico B2" width="900"></p>
<p align="center"><img src="docs/assets/benchmarks-retrieval-counting.svg" alt="sfoltire v0.2.0: progressão de recuperação B6 até R@5 1.000 e contagem exata OOLONG 30/30 vs 0/30" width="900"></p>


**Zero configuração manual de banco de dados:**
- **Windows:** o instalador de 1 linha empacota um **PostgreSQL 17 portátil + `pgvector` pré-compilado** em espaço de usuário (sem Docker, sem privilégios de Administrador; o app de bandeja inicia e encerra com segurança como um banco embutido).
- **Linux / macOS:** o instalador de 1 linha configura a stack pré-compilada do Docker Compose (gateway, PostgreSQL 17 + `pgvector` e o embedder leve multi-arch `Harrier-OSS-0.6B` ONNX INT8 de ~373 MB, resolvendo permissões de socket do Docker no Ubuntu novo e Compose v2 automaticamente) ou o binário nativo em `~/.local/bin/sfoltire` + PostgreSQL 17 local (`apt`/`dnf`/`pacman` ou Homebrew no macOS). Para `git clone` + Docker Compose manual, veja [Início rápido](#início-rápido-zero-configuração-manual-de-banco) abaixo.

<details>
<summary><strong>Por que PostgreSQL 17 em vez de SQLite?</strong></summary>

1. **Concorrência multi-agente / multi-LLM:** quando subagentes paralelos, o file watcher, os embeddings em segundo plano e o livro da verdade escrevem ao mesmo tempo, o lock de escritor único do SQLite vira um gargalo real.
2. **As 4 pernas de busca em um único motor ACID:** `pgvector` (`halfvec(1024)` + HNSW), `pg_trgm` para correspondência difusa de símbolos/typos, FTS nativo (`english + simple`) e CTEs SQL recursivas para travessia do grafo AST e invalidação `STALE`, sem colar várias extensões.

*(Um modo lite embutido para um único agente pode ser avaliado no futuro.)*
</details>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/ui-light.png">
    <img alt="Interface web do sfoltire" src="docs/assets/ui-light.png" width="900">
  </picture>
</p>

## Benchmarks em destaque (`v0.2.0`)

Medido em uma RTX 3090 (24 GB) com **Qwen4-35B-A3B** (TabbyAPI EXL3, `131,072` ctx) e **Qwen3.8-27B** (`llama.cpp` Q4_K_M, `106,496` ctx) com `Harrier-0.6B` (`1024d` CPU). Todos os números vêm de arquivos JSON verificados da `v0.2.0`.

<details>
<summary><strong>Tabela completa de benchmarks (todas as suítes)</strong></summary>

| Suíte | Direct | Headroom `0.46.0` | **sfoltire `v0.2.0`** |
| --- | --- | --- | --- |
| **B5** Overflow real (Qwen4 `185K > 131K`) | `0/8` (`HTTP 400` T3) | `0/8` (`HTTP 400` T3) | **`8/8`** (pico `41.0K–41.8K`, 4/4 turnos) |
| **B5** Overflow real (Qwen3.8 `116K > 106K`) | `0/8` (`HTTP 400` T2) | `0/8` (`HTTP 400` T2; passthrough — mesmos turnos que `direct`, não evidência independente) | **`8/8`** (pico `40.7K–41.2K`, 4/4 turnos) |
| **B2** Pico de contexto (~65K Python, Qwen4 `low`) | `97.3K` (`8/8`) | `97.8K` (`8/8`) | **`31.5K`** (`-67.7%`, `8/8`, `24.8s` vs `41.1s`) |
| **B1** Soma de tokens (Qwen4 `off`/`low`) | `59.3K` / `61.0K` (`8/8`) | `39.4K` / `39.3K` (`8/8`) | **`4.5K` / `10.6K`** (`-92.5%` / `-82.6%`, `8/8`) |
| **B4** Agente real (`Pi 1.10.0`, mediana `n=3`) | Qwen4 `low` `9/9` (`82.3%` KV, `18.35s`) | — | **`9/9`** (`81.7%` KV, `14.72s`, pico `6.8K` vs `17.8K`; KV monotônico `3/3`) |
| **B6** Small-to-Big + `expand_terms` (`299` blocos) | `FTS` `R@1 0.200` / `R@5 0.200` | — | `vector_only` `R@1 0.520` · `3-leg` `R@1 0.760` · **`4-leg 2-hop R@5 1.000`** (`MRR 0.788`, `9.09 ms`) |
| **B6** Escala 5K linhas (`2,500` arestas, `n=50`) | `FTS` `53.7 ms` P50 | — | **`hybrid_4way 59.2 ms` P50** (`vector_hnsw 0.86 ms`, filtrado `1.46 ms`) |
| **B7** Truth Ledger `v2.1` (`T1–T9`) | — | — | **`T1–T5`, `T6a`, `T7–T9` PASS** (`T9`: spans fail-closed, `dry_run` 0 escritas, `#json:/ptr`, revogação lógica `0.0%` vazamento); `T6b_chat_e2e_recall` PARCIAL (passa em `low`, falha em `off`) |
| **B8** Contagem global OOLONG | Top-K (`k=5`): `0/30` (`0%`) | — | **`count_exact 30/30` (`VERIFIED_TRUE`)** · cache `count_semantic` `4.8 ms` (`0` chamadas GPU) |
| **RULER** `cwe + fwe @ 32K` (`n=20`) | Qwen4 `99.5%` (`344.8s`) · Qwen3.8 `85.0%` (`1194.5s`) | — | **`99.5%`** (`23.6s`*) · **`85.0%`** (`1265.2s`, passthrough sem degradação) |
| **NoLiMa v2** (`216K > 131K` Qwen4 / `184K` direct `· 185K` sfoltire `> 106K` Qwen3.8) | `HTTP 400` (`cp B`) | — | **0 HTTP 400** (Qwen4: `2/2` literal, `3/6` NoLiMa; Qwen3.8: `1/2` literal, `0/6` NoLiMa) |

</details>

*\*Transparência: em `RULER` (Qwen4, `99.5%` vs `99.5%`) e `LongMemEval` (`3/5` vs `4/5`, heurística regex, 1 `finish_reason: "length"` em `max_tokens=500`), `direct` rodou imediatamente antes de `sfoltire` e aqueceu o prefix cache do TabbyAPI. Em testes sintéticos `B1/B2` sem loop executor de ferramentas, `xhigh` emitiu `tool_calls` ocasionalmente (Qwen4 `B1 xhigh sfoltire` `0/8`; Qwen4 `B2 xhigh` recheck EOQ `1/8` → `8/8` na nova tentativa); Qwen3.8 `B2 xhigh sfoltire` encerrou cedo (`0/8`, `758` tokens de saída) enquanto `low` passou `8/8`. Detalhes completos em [`docs/index.html`](docs/index.html).*

### 👉 [**Abrir o dossiê interativo de benchmarks**](https://jonidimo.github.io/sfoltire/) — quadrilíngue (`ES`/`EN`/`PT`/`ZH`), escuro/claro, zero CDNs externos

## Novidades da `v0.2.0`

- **Sub-chunks Small-to-Big + CSLS (`003`/`004`):** `memory_block_chunks` (`halfvec(1024)` + HNSW), mitigação de hubness `CSLS`, compressão `LZ4` e fusão dinâmica **DBSF** (`dbsf_fuse`) com `expand_terms`, `regex` e `since`.
- **EOQ `EpochPolicy` dinâmico e Rollup sem perda:** limiar `H_dyn` calculado a partir do piso irredutível `L_floor`, `preserve_prefix_below_watermark`, guarda `is_folded_stub`, colapso de near-duplicates (`[DELTA vs mem:...]`), rollups episódicos (`[sfoltire_archive: ...]`) e despejo por distância AST (`d_AST`) com *soft page-fault* (`[sfoltire_reread: ...]`).
- **Truth Ledger `v2.1` e Inspetor Explicável na Web UI (`008`/`009`):** `VERIFIED_TRUE` exigindo testemunha determinista, preflight `dry_run`, validação fail-closed de `#Lx-Ly`, seletores `#json:/ptr=val`, adjudicação cega cross-família (`truth_adjudicate`), estados `CONTESTED`/`CONSENSUS_SUPPORTED`, revogação lógica auditada e painel mestre-detalhe ao vivo (`GET /v1/truth/{id}/detail`).
- **Contagem global exaustiva (`007`):** `count_exact` (`VERIFIED_TRUE`, sem dupla contagem AST) e `count_semantic` (`SEMANTIC_ESTIMATE` com cache SQL).
- **Multi-Upstream, tradutores nativos e MCP HTTP:** `/u/<alias>/v1`, `/p/<slug>/u/<alias>/v1`, **`/v1/messages`** (Anthropic / Claude Code), **`/v1/responses`** (OpenAI Responses / Codex CLI), **`POST /mcp`** integrado (e `/p/<slug>/mcp`), integração com `Gentle Shell` e `sfoltire gc`.
- **Embedder multi-arch leve:** Docker Compose usa **`Harrier-OSS-0.6B` ONNX INT8** (`amd64`/`arm64`, ~373 MB vs ~2.3 GB `bge-m3` TEI via `--profile tei`).
- **Identidade visual unificada e resiliência do embedder:** emblema consistente entre favicon, barra lateral e bandeja do Windows, além de filtro contra IDs órfãos evitando rollbacks de FK em `db/store.rs` / `embed.rs`.

## Início rápido (zero configuração manual de banco)

**Linux / macOS (instalador inteligente de 1 Enter)** — executa verificações prévias (SO/arch, RAM/disco, socket do Docker/Compose v2, PostgreSQL 17, portas de LLMs locais e harnesses), valida SHA-256 e destaca o caminho recomendado. Pressione **`Enter`** para instalar e iniciar automaticamente (`--auto` em modo não interativo), ou **`m`** (`--manual`) para abrir o menu completo (stack Docker, binário nativo `~/.local/bin` + `apt`/`dnf`/`pacman` ou Homebrew `postgresql@17` + `pgvector` — veja também [`packaging/macos/sfoltire.rb`](packaging/macos/sfoltire.rb) — integração de harnesses, seletor de embedder, atualização e **`[u]` Desinstalar**):

```bash
curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.sh | bash
```

**Windows 10 / 11 / LTSC (PowerShell, instalador inteligente de 1 Enter)** — valida SHA-256 e recomenda **Instalação Nativa Completa** (PostgreSQL 17 portátil + `pgvector` pré-compilado em `%LOCALAPPDATA%\Programs\sfoltire` + bandeja nativa, sem Docker e sem Admin). Pressione **`Enter`** para instalar e iniciar automaticamente (`-Auto` não interativo), ou **`m`** (`-Manual`) para o menu completo (Nativa Completa, Stack Docker, atualização de binário + bandeja, seletor de embedder, integração de harnesses, helper WSL2 + Docker Engine em builds antigos e **`[u]` Desinstalar**):

```powershell
irm https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.ps1 | iex
```

**Docker Compose manual (qualquer SO, baixa imagens pré-compiladas do `ghcr.io`):**

```bash
git clone https://github.com/jonidimo/sfoltire.git && cd sfoltire && cp .env.example .env && docker compose up -d
```

Abra `http://localhost:8083` (interface web) e aponte seus agentes para:
- OpenAI Chat: `http://127.0.0.1:8083/v1` (ou `/p/<slug>/v1`, `/u/<alias>/v1`, `/p/<slug>/u/<alias>/v1`)
- Anthropic Messages (Claude Code): `http://127.0.0.1:8083/v1/messages`
- OpenAI Responses (Codex CLI): `http://127.0.0.1:8083/v1/responses`
- MCP Streamable HTTP: `http://127.0.0.1:8083/mcp` (ou `/p/<slug>/mcp`)

```text
 Claude Code · Codex CLI · OpenCode · Pi · Gentle Shell · Hermes · Cursor · Cline
        └──► sfoltire :8083  (gateway · RAG DBSF · ReFold EOQ · Truth Ledger v2.1 · /mcp)
                └──► Local (TabbyAPI / llama.cpp / LM Studio / Ollama) ou Cloud (/u/<alias>/v1)
```

> [!TIP]
> **Desinstalação (1 comando):** Windows: menu `[u]` em `install.ps1` ou `irm https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/uninstall.ps1 | iex` (`-Purge` apaga dados). Linux/macOS: menu `[u]` ou `curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/uninstall.sh | bash` (`--purge` remove `~/.sfoltire`).

> [!IMPORTANT]
> **Windows + Docker Desktop:** ative **"Serve on Local Network"** no LM Studio ou execute `llama-server` / TabbyAPI com `--host 0.0.0.0` para que `host.docker.internal` alcance o LLM. No **Windows 10 LTSC 2021** (`21H2`), Docker Desktop não é suportado — use a opção **`[1]` Nativa Completa** (PG17 portátil + `pgvector`, sem Admin) ou a opção **`[6]`** (WSL2 + Ubuntu + Docker Engine).

> **OpenCode + Ollama:** mantenha o provider nativo `ollama` intacto e adicione um provider `sfoltire` separado apontando para `http://127.0.0.1:8083/v1`. No Ollama, inicie `ollama serve` com `OLLAMA_CONTEXT_LENGTH=32768` (ou sua janela real).

## Comparação com o ecossistema

Cada projeto opera em uma camada distinta; é um mapa factual, não um ranking.

| Ferramenta | Camada / Arquitetura | Licença e preço |
| --- | --- | --- |
| **sfoltire v0.2.0** | Gateway HTTP de contexto transparente + `/mcp` Streamable HTTP + PG17/`pgvector`/`tree-sitter` + Truth Ledger v2.1 + contagem global OOLONG | AGPL-3.0-only · 100% offline · tokens ilimitados |
| `Headroom` | Proxy HTTP de contexto transparente (nosso comparador empírico direto em B1/B2/B3/B5) | Apache-2.0 |
| `HOL Guard + CIGAR` (hol.org) | App de desktop gratuita (macOS/Windows/Linux) ou `pipx install hol-guard`; runtime local open source, sem modelo/conta/API key. **CIGAR** opcional (Context Intelligence Graph Agentic Runtime): hook de prompt Guard local Apache-2.0 que injeta ponteiros `arquivo:faixa-de-linhas` antes do prompt | Runtime local open source · planos cloud opcionais (HOL = Hashgraph Online): Free $0 / Solo $4.99 / Pro $15 / Team $30 por assento/mês (aprovação cloud + sync de recibos) · sem teto de tokens declarado |
| `LeanCTX` | Servidor MCP em Rust (~78 tools / 5 pontos de entrada unificados) + camada de shell hooks; camada de ferramentas do agente, não proxy HTTP transparente | Apache-2.0 |
| `Context Mode` | Sandbox MCP em TypeScript + SQLite FTS5; camada MCP do lado do agente | Elastic License 2.0 (source-available) |
| `RTK` | Filtro CLI em Rust para stdout; camada complementar de terminal, não proxy HTTP | Apache-2.0 (CLI) + BUSL-1.1 (engine) |

## Limitações honestas

- **Fila de embeddings em processo:** jobs em segundo plano rodam dentro de `sfoltire serve`; múltiplas réplicas exigem fila externa.
- **Teto `halfvec(1024)`:** vetores menores (`384/512/768d`) recebem padding com zeros preservando o cosseno; modelos `>1024d` são truncados salvo alterar a coluna.
- **Recall implícito NoLiMa 1-hop:** sob overflow extremo (`185K–216K` brutos), agulhas literais sobrevivem bem (`2/2` Qwen4, `1/2` Qwen3.8), enquanto consultas implícitas sem sobreposição lexical seguem mais difíceis após dobramento (`3/6` Qwen4, `0/6` Qwen3.8).
- **Sessões curtas abaixo do watermark:** abaixo de 45% quase não há dobramento; `B4 Pi` (`n=3`) preserva o KV cache (`81.7%` vs `82.3%` no Qwen4 `low`, `88.1%` vs `87.9%` no Qwen3.8 `low`).
- **Token Bearer único estático:** adequado para loopback e LAN confiável, não para RBAC multi-tenant.

---

## Servidor MCP (`11` ferramentas — `stdio` e HTTP `/mcp`)

`recall_memory`, `search_hybrid`, `list_projects`, `upsert_project`, `truth_query`, `report_fact`, `truth_adjudicate`, `blackboard_stats`, `count_exact`, `count_semantic`, `code_inspect`.

## Comandos CLI principais

```text
sfoltire serve | migrate | doctor | init | integrate | index | watch | mcp | query | bench | hygiene | gc
```

`sfoltire index ./paper --project paper --include-research-docs` também indexa arquivos de Stata (`.do`, `.ado`, `.mata`), R (`.R`, `.Rmd`), LaTeX (`.tex`, `.bib`, `.sty`), SQL (`.sql`) e Quarto (`.qmd`) como texto UTF-8, sem executá-los. As extensões são reconhecidas independentemente de maiúsculas e minúsculas. Os caminhos e números de linha são preservados. Confira a pasta antes de indexá-la, especialmente os dumps SQL.

Use `"include_research_docs": true` em `POST /v1/index` ou, com `"index_root": true`, em `POST /v1/projects` ou na ferramenta MCP `upsert_project`. Repita a opção a cada varredura. Uma varredura completa sem essa opção remove esses arquivos do índice. O monitoramento em tempo real continua restrito ao código.

## Roteamento multi-upstream (`/u/<alias>/v1`)

Roteie qualquer upstream compatível com OpenAI — na nuvem ou na LAN — através do sfoltire, para que
seu tráfego seja registrado, dobrado e observável exatamente como o LLM local padrão. Adicione aliases ao vivo em `Configurações → Upstreams Adicionais (+ Adicionar Upstream)` (`POST /v1/upstreams` grava o `.env` atomicamente com permissão `0600` + backup `.env.bak` e recarrega em memória sem tocar no PostgreSQL) ou defina-os no `.env` (auto-descoberta via `_URL`; `SFOLTIRE_UPSTREAMS` é JSON opcional, não separado por vírgulas; `default` é reservado para `SFOLTIRE_UPSTREAM`):

```env
SFOLTIRE_UPSTREAM_OPENROUTER_URL=https://openrouter.ai/api/v1
SFOLTIRE_UPSTREAM_OPENROUTER_API_KEY=CHANGE_ME
# Opcionais por alias: _MODEL, _MAX_CTX, _THINKING_MODE, _REASONING_EFFORT_MAP
SFOLTIRE_UPSTREAM_OPENROUTER_MAX_CTX=163840
```

Depois chame `http://127.0.0.1:8083/u/openrouter/v1/chat/completions` (ou aponte qualquer cliente
compatível com OpenAI para essa base URL). O sfoltire resolve o watermark de dobra contra a janela
de contexto real do modelo solicitado a partir do catálogo `/models` do upstream (`min(catalog_ctx, _MAX_CTX)` como teto quando `_MAX_CTX > 0`, match exato primeiro, fallback conservador `min(catalog_min, _MAX_CTX)`, nunca `p99`) e o persiste por sessão, para
que a UI e a telemetria mostrem o denominador verdadeiro em vez do padrão global.

Notas:
- **Google Gemini**: `SFOLTIRE_UPSTREAM_GOOGLE_URL=https://generativelanguage.googleapis.com/v1beta/openai`.
  Somente API keys compatíveis com OpenAI (ou via OpenRouter) funcionam nessa superfície; keys começando com `AQ.` são
  keys OAuth de assinatura para os clientes próprios do Google e são rejeitadas ali (400) — e rotear
  OAuth de assinatura por clientes de terceiros viola os ToS. Crie uma API key plain no AI Studio
  ("Get API key") ou use OpenRouter.
- **Claude Code** pode rotear localmente pela superfície Anthropic-compatible do sfoltire (`/v1/messages`)
  sem assinatura paga da Anthropic. Registre o MCP com `claude mcp add --transport http --scope user sfoltire http://127.0.0.1:8083/mcp` e em `~/.claude/settings.json`:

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

  `ANTHROPIC_BASE_URL` NÃO deve terminar em `/v1` (Claude Code acrescenta `/v1/messages` sozinho) e
  `ANTHROPIC_API_KEY` deve ser `""` junto com `ANTHROPIC_AUTH_TOKEN` para que o Claude Code nunca caia na auth da Anthropic.
  Definir `CLAUDE_CODE_MAX_CONTEXT_TOKENS` e `CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT: "1"` impede o Claude Code de assumir janela de 1M em modelos que não são da Claude. Reinicie o Claude Code depois de alterar `env`.

## Mais informações

A referência técnica completa (rotas HTTP, variáveis de ambiente, detalhes de `integrate` e tabelas completas de benchmarks) está em [README.md](README.md) (inglês), [CHANGELOG.md](CHANGELOG.md) e no [dossiê interativo](https://jonidimo.github.io/sfoltire/) (`ES`/`EN`/`PT`/`ZH`).
