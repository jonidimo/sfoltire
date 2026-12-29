[English](README.md) | [Español](README.es.md) | [Português](README.pt-BR.md) | **简体中文**

# sfoltire

[![CI](https://github.com/jonidimo/sfoltire/actions/workflows/ci.yml/badge.svg)](https://github.com/jonidimo/sfoltire/actions/workflows/ci.yml) [![Release](https://img.shields.io/github/v/release/jonidimo/sfoltire)](https://github.com/jonidimo/sfoltire/releases) [![许可证](https://img.shields.io/badge/license-AGPL--3.0--only-blue)](LICENSE) ![rustls, zero OpenSSL](https://img.shields.io/badge/Rust-rustls%20%C2%B7%20zero--OpenSSL-orange?logo=rust) [![Benchmark Dossier](https://img.shields.io/badge/Benchmark%20Dossier-interactive-blue)](https://jonidimo.github.io/sfoltire/)

把本地大模型的上下文窗口想象成一张**小书桌**：当长时编码对话、文件读取与工具输出不断堆积（24 GB 显卡通常在 `106K–131K` tokens 封顶），书桌就会溢出并以 `HTTP 400 context_length_exceeded` 崩溃。

**sfoltire** 透明地位于 **你的 AI 应用 → `sfoltire (:8083)` → 你的本地 AI** 之间，配合本地 PostgreSQL 17 **档案柜**与轻量化本地**嵌入模型（embedder）**。随着会话增长，它会自动将早期回合整理归档并在桌面留下精简索引卡，按需精准取回原始代码行或已验证事实，让数小时的自主编码始终轻快——100% 离线运行。

**一行命令安装（按一次 `Enter` 自动安装并启动，或按 `m` 打开完整菜单）：**
- **Linux / macOS：**
  ```bash
  curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.sh | bash
  ```
- **Windows（PowerShell — 免 Docker、免管理员权限）：**
  ```powershell
  irm https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.ps1 | iex
  ```
随后打开 `http://127.0.0.1:8083`，并将 `http://127.0.0.1:8083/v1` 填入你的 AI 客户端。

<p align="center"><img src="docs/assets/benchmarks-hero.svg" alt="sfoltire v0.2.0：B5 溢出存活 8/8 vs 0/8 及 B2 峰值上下文缩减" width="900"></p>
<p align="center"><img src="docs/assets/benchmarks-retrieval-counting.svg" alt="sfoltire v0.2.0：B6 检索递进至 R@5 1.000 及 OOLONG 精确计数 30/30 vs 0/30" width="900"></p>


**零手动数据库配置：**
- **Windows：** 一键安装脚本内置用户态便携版 **PostgreSQL 17 + 预编译 `pgvector`**（无需 Docker、无需管理员权限；由托盘程序像嵌入式数据库一样自动启停）。
- **Linux / macOS：** 一键安装脚本自动部署预构建 Docker Compose 栈（网关、PostgreSQL 17 + `pgvector` 及约 373 MB 的多架构 `Harrier-OSS-0.6B` ONNX INT8 嵌入服务，自动处理全新 Ubuntu 的 Docker socket 权限与 Compose v2），或部署 `~/.local/bin/sfoltire` 原生二进制 + 本地 PostgreSQL 17（`apt`/`dnf`/`pacman` 或 macOS Homebrew）。如需手动 `git clone` + Docker Compose，请见下方[快速开始](#快速开始零手动数据库配置)。

<details>
<summary><strong>为什么选择 PostgreSQL 17 而不是 SQLite？</strong></summary>

1. **多智能体 / 多 LLM 并发写入：** 当并行子智能体、文件监听、后台嵌入与真相账本同时写入时，SQLite 的单写锁会成为真实瓶颈。
2. **单一 ACID 引擎承载全部 4 路检索：** `pgvector`（`halfvec(1024)` + HNSW）、用于模糊符号/拼写容错的 `pg_trgm`、原生 FTS（`english + simple`），以及用于 AST 图遍历与 `STALE` 级联失效的递归 SQL CTE——无需拼装多个扩展。

*（未来版本可能会评估单智能体嵌入式精简模式。）*
</details>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/ui-dark.png">
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/ui-light.png">
    <img alt="sfoltire 网页界面" src="docs/assets/ui-light.png" width="900">
  </picture>
</p>

## 核心基准结果（`v0.2.0`）

在 RTX 3090（24 GB）上使用 **Qwen4-35B-A3B**（TabbyAPI EXL3，`131,072` ctx）与 **Qwen3.8-27B**（`llama.cpp` Q4_K_M，`106,496` ctx）配合 `Harrier-0.6B`（`1024d` CPU）实测。以下数据均来自 `v0.2.0` 原始 JSON 验证输出。

<details>
<summary><strong>完整基准表（全部套件）</strong></summary>

| 套件 | Direct | Headroom `0.46.0` | **sfoltire `v0.2.0`** |
| --- | --- | --- | --- |
| **B5** 真实溢出（Qwen4 `185K > 131K`） | `0/8`（`HTTP 400` T3） | `0/8`（`HTTP 400` T3） | **`8/8`**（峰值 `41.0K–41.8K`，4/4 轮） |
| **B5** 真实溢出（Qwen3.8 `116K > 106K`） | `0/8`（`HTTP 400` T2） | `0/8`（`HTTP 400` T2；透传——与 `direct` 轮次相同，非独立证据） | **`8/8`**（峰值 `40.7K–41.2K`，4/4 轮） |
| **B2** 峰值上下文（~65K Python，Qwen4 `low`） | `97.3K`（`8/8`） | `97.8K`（`8/8`） | **`31.5K`**（`-67.7%`，`8/8`，`24.8s` vs `41.1s`） |
| **B1** 总 Token（Qwen4 `off`/`low`） | `59.3K` / `61.0K`（`8/8`） | `39.4K` / `39.3K`（`8/8`） | **`4.5K` / `10.6K`**（`-92.5%` / `-82.6%`，`8/8`） |
| **B4** 真实智能体（`Pi 1.10.0`，`n=3` 中位数） | Qwen4 `low` `9/9`（KV `82.3%`，`18.35s`） | — | **`9/9`**（KV `81.7%`，`14.72s`，峰值 `6.8K` vs `17.8K`；KV 单调 `3/3`） |
| **B6** Small-to-Big + `expand_terms`（`299` 块） | `FTS` `R@1 0.200` / `R@5 0.200` | — | `vector_only` `R@1 0.520` · `3-leg` `R@1 0.760` · **`4-leg 2-hop R@5 1.000`**（`MRR 0.788`，`9.09 ms`） |
| **B6** 5K 规模（`2,500` 条边，`n=50`） | `FTS` `53.7 ms` P50 | — | **`hybrid_4way 59.2 ms` P50**（`vector_hnsw 0.86 ms`，过滤 `1.46 ms`） |
| **B7** 真相账本 `v2.1`（`T1–T9`） | — | — | **`T1–T5`、`T6a`、`T7–T9` PASS**（`T9`：跨度 fail-closed、`dry_run` 0 写入、`#json:/ptr`、软撤销 `0.0%` 泄漏）；`T6b_chat_e2e_recall` 部分通过（`low` 通过、`off` 失败） |
| **B8** OOLONG 全局计数 | Top-K（`k=5`）：`0/30`（`0%`） | — | **`count_exact 30/30`（`VERIFIED_TRUE`）** · `count_semantic` 缓存 `4.8 ms`（`0` 次 GPU 调用） |
| **RULER** `cwe + fwe @ 32K`（`n=20`） | Qwen4 `99.5%`（`344.8s`）· Qwen3.8 `85.0%`（`1194.5s`） | — | **`99.5%`**（`23.6s`*）· **`85.0%`**（`1265.2s`，零损耗透传） |
| **NoLiMa v2**（Qwen4 `216K > 131K` / Qwen3.8 `184K` direct `·` `185K` sfoltire `> 106K`） | `HTTP 400`（`cp B`） | — | **0 次 HTTP 400**（Qwen4：字面 `2/2`、NoLiMa `3/6`；Qwen3.8：字面 `1/2`、NoLiMa `0/6`） |

</details>

*\*如实披露：在 Qwen4 `RULER`（`99.5%` vs `99.5%`）与 `LongMemEval`（`3/5` vs `4/5`，正则启发式评估，1 例在 `max_tokens=500` 触发 `finish_reason: "length"`）中，`direct` 紧接在 `sfoltire` 之前运行并预热了 TabbyAPI 前缀缓存。在无工具执行闭环的合成单次 `B1/B2` 中，`xhigh` 偶发输出 `tool_calls` 而非最终代码（Qwen4 `B1 xhigh sfoltire` `0/8`；Qwen4 `B2 xhigh` 重测 EOQ 首次 `1/8` → 重试 `8/8`）；Qwen3.8 `B2 xhigh sfoltire` 提前停止（`0/8`，输出 `758` tokens），`low` 通过 `8/8`。详见 [`docs/index.html`](docs/index.html)。*

### 👉 [**打开交互式基准报告**](https://jonidimo.github.io/sfoltire/) — 四语（`ES`/`EN`/`PT`/`ZH`）、深色/浅色、无外部 CDN

## `v0.2.0` 主要更新

- **Small-to-Big 子块索引 + CSLS（`003`/`004`）：** `memory_block_chunks`（`halfvec(1024)` + HNSW）、`CSLS` 抑制 hubness、`LZ4` 压缩与动态 **DBSF**（`dbsf_fuse`）四路融合，支持 `expand_terms`、`regex`、`since`。
- **动态 EOQ `EpochPolicy` 与无损归档：** 基于不可压缩下界 `L_floor` 计算动态阈值 `H_dyn`，保留水位线以下 KV 前缀，`is_folded_stub` 防重折、近重复差异折叠（`[DELTA vs mem:...]`）、回合归档（`[sfoltire_archive: ...]`）与基于 AST 距离（`d_AST`）的淘汰及重读页错误检测（`[sfoltire_reread: ...]`）。
- **Truth Ledger `v2.1` 与可解释黑板 UI（`008`/`009`）：** `VERIFIED_TRUE` 强制确定性见证、`dry_run` 预检、失败关闭的行范围校验、JSON Pointer `#json:/ptr=val`、跨模型家族盲审（`truth_adjudicate`）、`CONTESTED`/`CONSENSUS_SUPPORTED` 状态、审计软撤销与实时详情抽屉（`GET /v1/truth/{id}/detail`）。
- **全局精确/语义计数（`007`）：** `count_exact`（`VERIFIED_TRUE`，零 AST 重复计数）与带 SQL 缓存的 `count_semantic`（`SEMANTIC_ESTIMATE`）。
- **多上游路由、原生协议转换与 HTTP MCP：** `/u/<alias>/v1`、`/p/<slug>/u/<alias>/v1`、原生 **`/v1/messages`**（Anthropic / Claude Code）、**`/v1/responses`**（OpenAI Responses / Codex CLI）、内置 **`POST /mcp`**（及 `/p/<slug>/mcp`）、`Gentle Shell` 集成及 `sfoltire gc`。
- **轻量化多架构嵌入服务：** Docker Compose 默认切换为 **`Harrier-OSS-0.6B` ONNX INT8**（`amd64`/`arm64`，约 373 MB；`bge-m3` TEI 保留在 `--profile tei`）。
- **统一品牌标识与异步嵌入稳健性：** favicon、侧边栏与 Windows 托盘统一视觉风格，并在 `db/store.rs` / `embed.rs` 过滤已删除块的孤儿 ID 防止整批外键回滚。

## 快速开始（零手动数据库配置）

**Linux / macOS（一键回车智能安装器）** — 自动执行环境预检（系统/架构、内存/可用磁盘、Docker socket 权限/Compose v2、PostgreSQL 17、本地 LLM 端口与编码工具），校验 SHA-256 并高亮推荐方案。按一次 **`Enter`** 即可自动安装并启动（非交互模式支持 `--auto`），或按 **`m`**（`--manual`）进入完整菜单（Docker 栈、`~/.local/bin` 原生二进制 + `apt`/`dnf`/`pacman` 或 Homebrew `postgresql@17` + `pgvector` —— 另见 [`packaging/macos/sfoltire.rb`](packaging/macos/sfoltire.rb) —— 工具集成、本地嵌入器选择、升级与 **`[u]` 卸载**）：

```bash
curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.sh | bash
```

**Windows 10 / 11 / LTSC（PowerShell，一键回车智能安装器）** — 校验 SHA-256 并默认推荐**完整原生安装**（`%LOCALAPPDATA%\Programs\sfoltire` 便携版 PG17 + 预编译 `pgvector` + 原生系统托盘，免 Docker 免管理员）。按一次 **`Enter`** 自动安装并启动（非交互模式支持 `-Auto`），或按 **`m`**（`-Manual`）打开完整菜单（完整原生、完整 Docker 栈、二进制 + 托盘升级、本地嵌入器选择、工具集成、旧版 Windows WSL2 + Docker Engine 辅助及 **`[u]` 卸载**）：

```powershell
irm https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/install.ps1 | iex
```

**手动 Docker Compose（任意平台，直接拉取 `ghcr.io` 预构建镜像）：**

```bash
git clone https://github.com/jonidimo/sfoltire.git && cd sfoltire && cp .env.example .env && docker compose up -d
```

打开 `http://localhost:8083`（网页界面），并将编码智能体指向：
- OpenAI Chat：`http://127.0.0.1:8083/v1`（或 `/p/<slug>/v1`、`/u/<alias>/v1`、`/p/<slug>/u/<alias>/v1`）
- Anthropic Messages（Claude Code）：`http://127.0.0.1:8083/v1/messages`
- OpenAI Responses（Codex CLI）：`http://127.0.0.1:8083/v1/responses`
- MCP Streamable HTTP：`http://127.0.0.1:8083/mcp`（或 `/p/<slug>/mcp`）

```text
 Claude Code · Codex CLI · OpenCode · Pi · Gentle Shell · Hermes · Cursor · Cline
        └──► sfoltire :8083  (网关 · DBSF RAG · EOQ ReFold · Truth Ledger v2.1 · /mcp)
                └──► 本地 (TabbyAPI / llama.cpp / LM Studio / Ollama) 或云端 (/u/<alias>/v1)
```

> [!TIP]
> **一键卸载：** Windows：菜单 `[u]` 或 `irm https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/uninstall.ps1 | iex`（`-Purge` 删除数据）。Linux/macOS：菜单 `[u]` 或 `curl -fsSL https://raw.githubusercontent.com/jonidimo/sfoltire/main/scripts/uninstall.sh | bash`（`--purge` 删除 `~/.sfoltire`）。

> [!IMPORTANT]
> **Windows + Docker Desktop：** 请在 LM Studio 中启用 **"Serve on Local Network"**，或使用 `--host 0.0.0.0` 启动 `llama-server` / TabbyAPI。**Windows 10 LTSC 2021**（`21H2`）不支持 Docker Desktop，请使用选项 **`[1]` 完整原生安装** 或选项 **`[6]`**（WSL2 + Ubuntu + Docker Engine）。

> **OpenCode + Ollama：** 保持 OpenCode 原生 `ollama` provider 不变，另建 `sfoltire` provider 指向 `http://127.0.0.1:8083/v1`。使用 Ollama 时请以 `OLLAMA_CONTEXT_LENGTH=32768`（或实际窗口）启动 `ollama serve`。

## 与生态方案对比

各方案处于不同架构层；以下为事实对照，而非排名。

| 工具 | 层级 / 架构 | 许可与定价 |
| --- | --- | --- |
| **sfoltire v0.2.0** | 透明 HTTP 上下文网关 + Streamable HTTP `/mcp` + PG17/`pgvector`/`tree-sitter` + Truth Ledger v2.1 + OOLONG 全局计数 | AGPL-3.0-only · 100% 离线 · 无限 token |
| `Headroom` | 透明 HTTP 上下文代理（B1/B2/B3/B5 的直接实证对比对象） | Apache-2.0 |
| `HOL Guard + CIGAR` (hol.org) | 免费桌面应用（macOS/Windows/Linux）或 `pipx install hol-guard`；开源本地运行时，无需模型/账户/API 密钥。可选 **CIGAR**（Context Intelligence Graph Agentic Runtime）：本地 Apache-2.0 Guard 提示钩子，在提示前注入 `文件:行范围` 指针 | 开源本地运行时 · 可选云方案（HOL = Hashgraph Online）：Free $0 / Solo $4.99 / Pro $15 / Team $30 每席位/月（云端审批 + 收据同步）· 未声明 token 上限 |
| `LeanCTX` | Rust MCP 服务器（约 78 工具 / 5 个统一入口）+ shell hooks；智能体侧工具层，非透明 HTTP 代理 | Apache-2.0 |
| `Context Mode` | TypeScript MCP 沙箱 + SQLite FTS5；智能体侧 MCP 层 | Elastic License 2.0（源码可用） |
| `RTK` | Rust CLI stdout 过滤器；互补终端层，非 HTTP 代理 | Apache-2.0 (CLI) + BUSL-1.1 (engine) |

## 坦诚的局限

- **单进程内存嵌入队列：** 后台嵌入任务运行于 `sfoltire serve` 进程内；多副本部署需外部队列。
- **`halfvec(1024)` 存储上限：** 低维向量（`384/512/768d`）自动零填充且保持余弦不变；大于 `1024d` 的模型会截断，除非修改列定义。
- **NoLiMa 单跳隐式召回：** 在极端溢出（`185K–216K` 原始）下，字面针头保留稳健（Qwen4 `2/2`、Qwen3.8 `1/2`），无词面重叠的隐式单跳题在折叠后仍较难（Qwen4 `3/6`、Qwen3.8 `0/6`）。
- **水位线以下短会话：** 上下文低于 45% 时折叠几乎不触发；`B4 Pi`（`n=3`）中 KV 命中率接近直连（Qwen4 `low` `81.7%` vs `82.3%`，Qwen3.8 `low` `88.1%` vs `87.9%`）。
- **单一静态 Bearer Token：** 适合本机回环与可信局域网，不支持多租户 RBAC。

---

## MCP 服务器（`11` 个工具 — `stdio` 与 HTTP `/mcp`）

`recall_memory`、`search_hybrid`、`list_projects`、`upsert_project`、`truth_query`、`report_fact`、`truth_adjudicate`、`blackboard_stats`、`count_exact`、`count_semantic`、`code_inspect`。

## CLI 子命令

```text
sfoltire serve | migrate | doctor | init | integrate | index | watch | mcp | query | bench | hygiene | gc
```

`sfoltire index ./paper --project paper --include-research-docs` 还会将 Stata（`.do`、`.ado`、`.mata`）、R（`.R`、`.Rmd`）、LaTeX（`.tex`、`.bib`、`.sty`）、SQL（`.sql`）和 Quarto（`.qmd`）文件作为 UTF-8 文本编入索引。扩展名不区分大小写。搜索结果保留原始路径和行号。索引过程不会执行文件。请先检查目录中是否有敏感内容，尤其是 SQL 转储文件。

使用 `POST /v1/index` 时设置 `"include_research_docs": true`。使用 `POST /v1/projects` 或 MCP 工具 `upsert_project` 时还需设置 `"index_root": true`。每次扫描都需启用此选项，否则全量扫描会从索引中移除这些研究文件。实时监控仍仅适用于代码文件。

## 多上游路由（`/u/<alias>/v1`）

通过 sfoltire 路由任何兼容 OpenAI 的上游——云端或局域网——使其流量像本地默认 LLM 一样被记录、折叠和观察。
可在 Web UI `设置 → 附加上游别名 (+ 添加上游)` 中在线添加（`POST /v1/upstreams` 以 `0600` 权限原子更新 `.env` 并生成 `.env.bak` 备份，内存即时热加载，密钥绝不写入 PostgreSQL），或在 `.env` 中定义（通过 `_URL` 自动发现；`SFOLTIRE_UPSTREAMS` 为可选 JSON，绝非逗号分隔；保留别名 `default` 始终映射到 `SFOLTIRE_UPSTREAM`）：

```env
SFOLTIRE_UPSTREAM_OPENROUTER_URL=https://openrouter.ai/api/v1
SFOLTIRE_UPSTREAM_OPENROUTER_API_KEY=CHANGE_ME
# 每个别名的可选项：_MODEL、_MAX_CTX、_THINKING_MODE、_REASONING_EFFORT_MAP
SFOLTIRE_UPSTREAM_OPENROUTER_MAX_CTX=163840
```

然后调用 `http://127.0.0.1:8083/u/openrouter/v1/chat/completions`（或将任何兼容 OpenAI 的客户端指向该基础 URL）。
sfoltire 根据上游 `/models` 目录中请求模型的真实上下文窗口解析折叠水位线（设置 `_MAX_CTX > 0` 时按 `min(catalog_ctx, _MAX_CTX)` 作为上限，先精确匹配，保守的 `min(catalog_min, _MAX_CTX)` 回退，绝不使用 `p99`），并按会话持久化，
因此 UI 和遥测显示真实的分母而不是全局默认值。

注意：
- **Google Gemini**：`SFOLTIRE_UPSTREAM_GOOGLE_URL=https://generativelanguage.googleapis.com/v1beta/openai`。
  该 OpenAI 兼容接口仅支持普通 OpenAI 兼容 API 密钥（或通过 OpenRouter 路由）；以 `AQ.` 开头的密钥是 Google 自家客户端的 OAuth 订阅密钥，在那里会被拒绝（400）——
  并且通过第三方客户端路由订阅 OAuth 违反服务条款。请在 AI Studio 创建普通 API 密钥（"Get API key"）或使用 OpenRouter。
- **Claude Code** 可以通过 sfoltire 的 Anthropic 兼容接口（`/v1/messages`）本地路由，无需 Anthropic 付费订阅。通过 `claude mcp add --transport http --scope user sfoltire http://127.0.0.1:8083/mcp` 注册 MCP，并在 `~/.claude/settings.json` 中配置：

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

  `ANTHROPIC_BASE_URL` 不能以 `/v1` 结尾（Claude Code 自己会追加 `/v1/messages`），且 `ANTHROPIC_API_KEY` 必须与 `ANTHROPIC_AUTH_TOKEN` 配合设为空字符串 `""`，
  以免 Claude Code 回退到 Anthropic 云端认证。固定 `CLAUDE_CODE_MAX_CONTEXT_TOKENS` 与 `CLAUDE_CODE_DISABLE_UNKNOWN_MODEL_WINDOW_ENFORCEMENT: "1"` 可避免 Claude Code 对非 Claude 模型名默认假定 1M 窗口。更改 `env` 后请重启 Claude Code。

## 更多信息

完整技术参考（HTTP 路由、环境变量、`integrate` 细节与基准表）请参见 [README.md](README.md)（英文）、[CHANGELOG.md](CHANGELOG.md) 以及四语[交互式报告](https://jonidimo.github.io/sfoltire/)。
