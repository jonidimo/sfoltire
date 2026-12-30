//! `sfoltire` CLI.
//!
//! ```text
//! sfoltire serve    # axum proxy + memory API on 127.0.0.1:8083
//! sfoltire mcp      # MCP server over stdio
//! sfoltire migrate  # apply SQL migrations
//! sfoltire doctor   # read-only environment diagnostics
//! sfoltire init     # interactive .env setup wizard (TTY only)
//! sfoltire integrate # wire MCP + Agent Skill into detected coding harnesses
//! sfoltire index    # tree-sitter index of a project into memory
//! sfoltire watch    # incremental reindex while you edit
//! sfoltire query    # hybrid search from the terminal
//! sfoltire bench    # synthetic retrieval benchmark
//! sfoltire gc       # reclaim expired sessions/events/blocks + VACUUM (ANALYZE)
//! ```

use std::path::PathBuf;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use rmcp::ServiceExt;
use sfoltire_gateway::config::Config;
use sfoltire_gateway::db::store;
use sfoltire_gateway::mcp_server::SfoltireMcp;
use sfoltire_gateway::proxy;
use sfoltire_gateway::service::SearchRequest;
use sfoltire_gateway::{bench, indexer, watch, Gateway, GatewayError};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "sfoltire",
    version,
    about = "Context Gateway & Episodic Memory daemon (PostgreSQL + pgvector + tree-sitter)"
)]
struct Cli {
    /// Log filter (tracing EnvFilter syntax).
    #[arg(
        long,
        global = true,
        env = "SFOLTIRE_LOG",
        default_value = "sfoltire_gateway=info,tower_http=warn"
    )]
    log: String,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run the HTTP proxy and memory API.
    Serve {
        /// Override the listen address (default 127.0.0.1:8083).
        #[arg(long)]
        bind: Option<String>,
        /// Skip applying migrations at start-up.
        #[arg(long)]
        no_migrate: bool,
        /// Follow this directory and reindex changed files incrementally.
        /// Repeatable. `DIR:PROJECT` targets a specific project; a bare `DIR`
        /// uses `SFOLTIRE_PROJECT`. `SFOLTIRE_WATCH` accepts a comma-separated
        /// list of the same specs.
        #[arg(long)]
        watch: Vec<PathBuf>,
    },
    /// Apply database migrations and exit.
    Migrate,
    /// Read-only diagnostics: database, extensions, embedder, upstream, tools.
    /// Exit codes: 0 ready, 1 warnings, 2 critical (database unreachable).
    Doctor,
    /// Interactive setup wizard that writes `.env` (requires a TTY).
    Init {
        /// Overwrite an existing `.env` without asking (it is still backed up).
        #[arg(long)]
        force: bool,
    },
    /// Connect coding harnesses (OpenCode, Claude Code, Pi, Hermes, ...) to
    /// sfoltire: MCP server entries and the portable Agent Skill.
    Integrate {
        /// Apply every detected harness without asking.
        #[arg(long)]
        all: bool,
        /// Show the files that would change without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Remove the sfoltire entries instead of adding them.
        #[arg(long)]
        uninstall: bool,
        /// Target one harness by id (skill, opencode, claude, pi, gentle-shell,
        /// hermes, antigravity, cursor, lmstudio, minagent).
        #[arg(long, value_name = "NAME", conflicts_with = "all")]
        harness: Option<String>,
        /// Do not install the universal Agent Skill bundled with opencode/pi/gentle-shell.
        #[arg(long)]
        no_skill: bool,
        /// Configure Streamable HTTP MCP (`http://<bind>/mcp`) instead of stdio (`sfoltire mcp`).
        #[arg(long)]
        http: bool,
        /// Scope generated MCP HTTP URLs (`/p/<slug>/mcp`) and provider snippets (`/p/<slug>/v1`) to a project slug.
        #[arg(long, value_name = "SLUG")]
        project: Option<String>,
    },
    /// Index a project with tree-sitter.
    Index {
        /// Project root to scan.
        root: PathBuf,
        /// Project namespace (defaults to SFOLTIRE_PROJECT).
        #[arg(long)]
        project: Option<String>,
        /// Only record memory; do not call the CPU embedder.
        #[arg(long)]
        no_embed: bool,
        /// Also index Stata, R, LaTeX, SQL and Quarto files as text.
        #[arg(long)]
        include_research_docs: bool,
        /// Delete existing memory for the project first.
        #[arg(long)]
        prune: bool,
        /// Re-parse and re-index all files even when mtime and size are unchanged.
        #[arg(long)]
        force: bool,
    },
    /// Follow a project root and reindex changed files incrementally.
    Watch {
        /// Project root to watch.
        root: PathBuf,
        /// Project namespace (defaults to SFOLTIRE_PROJECT).
        #[arg(long)]
        project: Option<String>,
        /// Do not call the CPU embedder.
        #[arg(long)]
        no_embed: bool,
        /// Quiet period before a batch is processed.
        #[arg(long, default_value_t = 300)]
        debounce_ms: u64,
        /// Skip the initial full scan and only follow new events.
        #[arg(long)]
        no_initial: bool,
    },
    /// Serve the MCP tools over stdio.
    Mcp,
    /// Hybrid search from the terminal.
    Query {
        /// Query text.
        query: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long, default_value_t = 10)]
        top_k: usize,
        /// Comma-separated source kinds (read,bash,think,prose,tool,folded).
        #[arg(long)]
        kinds: Option<String>,
        #[arg(long)]
        path_prefix: Option<String>,
        /// Print the full JSON response instead of a table.
        #[arg(long)]
        json: bool,
        /// Do not use Personalized PageRank.
        #[arg(long)]
        no_ppr: bool,
    },
    /// Synthetic retrieval benchmark (P50/P95 per leg).
    Bench {
        #[arg(long, default_value_t = 5_000)]
        rows: usize,
        #[arg(long, default_value_t = 50)]
        iterations: usize,
        #[arg(long, default_value_t = 10)]
        top_k: usize,
        #[arg(long)]
        project: Option<String>,
        /// Keep the synthetic rows after the run.
        #[arg(long)]
        keep: bool,
        /// Emit the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Scan PostgreSQL (`messages`, `memory_blocks`, `truth_facts`) for leaked paths, IPs, credentials or tokens.
    Hygiene {
        /// Emit the audit report as JSON.
        #[arg(long)]
        json: bool,
        /// Exit non-zero (code 2) if any pattern hits are found in persisted rows.
        #[arg(long)]
        strict: bool,
    },
    /// Safely reclaim expired sessions, old events, and unreferenced ephemeral memory blocks.
    Gc {
        /// Retention window (`<N>h`, `<N>d`, `<N>w`, minimum `1h`, maximum `36500d`).
        #[arg(long, default_value = "30d")]
        older_than: String,
        /// Restrict cleanup to a single project slug (default: all projects).
        #[arg(long)]
        project: Option<String>,
        /// Compute and print reclaimable row counts without deleting or running VACUUM.
        #[arg(long)]
        dry_run: bool,
        /// Skip post-delete `VACUUM (ANALYZE)`.
        #[arg(long)]
        no_vacuum: bool,
        /// Emit the GC report as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[tokio::main]
async fn main() {
    load_dotenv_if_present();
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let launched_without_args = args.len() <= 1;
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(err) => {
            let _ = err.print();
            // Double-clicking sfoltire.exe opens a console that closes instantly.
            // Pause with instructions instead of flashing the usage text.
            if cfg!(windows) && launched_without_args {
                print_windows_no_args_help();
                pause_if_terminal();
            }
            std::process::exit(err.exit_code());
        }
    };
    let is_mcp = matches!(cli.command, Command::Mcp);
    init_tracing(&cli.log, is_mcp);

    match run(cli).await {
        Ok(0) => {}
        Ok(code) => std::process::exit(code),
        Err(e) => {
            tracing::error!(error = %e, "sfoltire failed");
            eprintln!("sfoltire: {e}");
            std::process::exit(1);
        }
    }
}
/// Explain what to do when the `.exe` was started by double-clicking it.
fn print_windows_no_args_help() {
    eprintln!();
    eprintln!("sfoltire.exe was started without arguments (for example by double-clicking it).");
    eprintln!("It is a command-line daemon, so there is nothing to see in a bare window.");
    eprintln!();
    eprintln!("Open PowerShell in this folder and run one of:");
    eprintln!("  .\\sfoltire.exe migrate   # create the database schema");
    eprintln!(
        "  .\\sfoltire.exe serve     # Web UI + OpenAI-compatible proxy on http://127.0.0.1:8083"
    );
    eprintln!();
    eprintln!("Before the first run, copy .env.example to .env next to sfoltire.exe and set");
    eprintln!("DATABASE_URL (PostgreSQL 17 + pgvector), SFOLTIRE_UPSTREAM and SFOLTIRE_EMBED_URL.");
    eprintln!("See README.md, section \"Windows without Docker (Windows 10 LTSC / native .exe)\".");
}

/// Keep the console window open only when there is an interactive terminal,
/// so scripted/CI invocations never block.
fn pause_if_terminal() {
    use std::io::IsTerminal;
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        eprintln!();
        eprint!("Press Enter to close...");
        let mut line = String::new();
        let _ = stdin.read_line(&mut line);
    }
}

/// Load `.env` from the current directory, or fall back to `.env` alongside the
/// binary / repository root when `sfoltire mcp` is spawned from another CWD.
/// Existing environment variables always take precedence.
fn load_dotenv_if_present() {
    if dotenvy::dotenv().is_ok() {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let mut dir = exe.parent();
        for _ in 0..4 {
            let Some(d) = dir else { break };
            let candidate = d.join(".env");
            if candidate.is_file() {
                let _ = dotenvy::from_path(&candidate);
                break;
            }
            dir = d.parent();
        }
    }
}

fn init_tracing(filter: &str, stderr_only: bool) {
    let env_filter =
        EnvFilter::try_new(filter).unwrap_or_else(|_| EnvFilter::new("sfoltire_gateway=info"));
    let builder = tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_target(true);
    // MCP speaks JSON-RPC on stdout; any log line there breaks the protocol.
    if stderr_only {
        builder.with_writer(std::io::stderr).init();
    } else {
        builder.init();
    }
}

async fn run(cli: Cli) -> Result<i32, GatewayError> {
    if let Command::Integrate {
        all,
        dry_run,
        uninstall,
        no_skill,
        harness,
        http,
        project,
    } = &cli.command
    {
        return Ok(sfoltire_gateway::integrate::run(
            *all,
            *dry_run,
            *uninstall,
            *no_skill,
            harness.as_deref(),
            *http,
            project.as_deref(),
        ));
    }
    let mut cfg = Config::from_env()?;

    match cli.command {
        Command::Integrate { .. } => unreachable!("integrate is handled before config loading"),
        Command::Migrate => {
            let pool = store::connect(&cfg.database_url, 2).await?;
            store::migrate(&pool).await?;
            println!("migrations applied to {}", mask_url(&cfg.database_url));
        }

        Command::Doctor => {
            return Ok(sfoltire_gateway::onboarding::run_doctor(&cfg).await);
        }

        Command::Init { force } => {
            return Ok(sfoltire_gateway::onboarding::run_init(&cfg, force).await);
        }

        Command::Serve {
            bind,
            no_migrate,
            watch: watch_root,
        } => {
            if let Some(bind) = bind {
                cfg.bind = bind
                    .parse()
                    .map_err(|e| GatewayError::Config(format!("--bind {bind:?}: {e}")))?;
            }
            // Bind the listening socket FIRST (before migrations, DB writes, embedder
            // spawn, watchers, or GC) so launching a duplicate instance on the same port
            // fails immediately with zero side effects.
            let listener = tokio::net::TcpListener::bind(cfg.bind)
                .await
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::AddrInUse {
                        GatewayError::Config(format!(
                            "bind {}: address already in use (another sfoltire instance may already be running on this port; pass --bind 127.0.0.1:<port> for an isolated instance)",
                            cfg.bind
                        ))
                    } else {
                        GatewayError::Config(format!("bind {}: {e}", cfg.bind))
                    }
                })?;
            if !no_migrate {
                let pool = store::connect(&cfg.database_url, 2).await?;
                store::migrate(&pool).await?;
            }
            let gateway = Gateway::connect(cfg.clone()).await?;
            gateway
                .embedder_manager
                .resume_saved_embedder_if_needed(&gateway.config())
                .await;
            let _ = gateway
                .embedder_manager
                .auto_adopt_local_embedder_if_offline(&gateway)
                .await;
            if let Err(e) = gateway.reconcile_embed_space().await {
                tracing::warn!(error = %e, "initial embed space reconciliation skipped");
            }
            let readiness_handle = gateway.spawn_embed_readiness_watcher();
            let _retention_handle = sfoltire_gateway::db::gc::spawn_periodic_retention_gc(
                gateway.pool.clone(),
                gateway.config().retention_days,
            );

            let mut specs: Vec<String> = watch_root
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            if let Ok(list) = std::env::var("SFOLTIRE_WATCH") {
                specs.extend(
                    list.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string),
                );
            }
            for spec in specs {
                let target = watch::parse_target(&spec, &cfg.project);
                let root = target.root.canonicalize().unwrap_or(target.root.clone());
                if !root.is_dir() {
                    return Err(GatewayError::Config(format!(
                        "--watch is not a directory: {}",
                        root.display()
                    )));
                }
                gateway.register_watch_root(&target.project, root.to_string_lossy().into_owned());
                let mut opts = watch::WatchOptions::new(root.clone(), target.project.clone());
                opts.debounce = std::time::Duration::from_millis(300);
                let watcher_gateway = gateway.clone();
                tokio::spawn(async move {
                    if let Err(e) = watch::follow(watcher_gateway, opts).await {
                        tracing::error!(error = %e, "filesystem watcher stopped");
                    }
                });
            }
            if !gateway.config().bind.ip().is_loopback() && gateway.config().api_token.is_none() {
                tracing::warn!(
                    bind = %gateway.config().bind,
                    "binding to non-loopback interface without SFOLTIRE_API_TOKEN / SFOLTIRE_API_KEY configured"
                );
            }
            let app = proxy::router(gateway.clone());
            tracing::info!(
                addr = %cfg.bind,
                upstream = %cfg.upstream_url,
                embed = %cfg.embed_url,
                project = %cfg.project,
                watch_roots = ?gateway.watch_roots(),
                "sfoltire listening"
            );
            let serve_res = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown_signal())
            .await
            .map_err(|e| GatewayError::Config(format!("server error: {e}")));
            readiness_handle.abort();
            gateway.shutdown().await;
            serve_res?;
        }

        Command::Index {
            root,
            project,
            no_embed,
            include_research_docs,
            prune,
            force,
        } => {
            let gateway = Gateway::connect(cfg.clone()).await?;
            store::migrate(&gateway.pool).await?;
            let project = project.unwrap_or_else(|| cfg.project.clone());
            let mut req = indexer::IndexRequest::new(root.clone(), project.clone());
            req.embed = !no_embed;
            req.include_research_docs = include_research_docs;
            req.prune = prune;
            req.force = force;
            let report = indexer::index_project(&gateway, &req).await?;
            println!(
                "indexed {project}: {} files, {} symbols, {} blocks, {} edges, {} embedded, {} skipped, {:.1} MiB in {:.2}s",
                report.files,
                report.symbols,
                report.blocks,
                report.edges,
                report.embedded,
                report.skipped,
                report.bytes as f64 / (1024.0 * 1024.0),
                report.elapsed_ms as f64 / 1000.0,
            );
        }

        Command::Watch {
            root,
            project,
            no_embed,
            debounce_ms,
            no_initial,
        } => {
            let gateway = Gateway::connect(cfg.clone()).await?;
            store::migrate(&gateway.pool).await?;
            let project = project.unwrap_or_else(|| cfg.project.clone());
            let mut opts = watch::WatchOptions::new(root, project.clone());
            opts.debounce = std::time::Duration::from_millis(debounce_ms.max(50));
            opts.embed = !no_embed;
            println!(
                "watching {} as project {project} (debounce {} ms)",
                opts.root.display(),
                opts.debounce.as_millis()
            );
            let run = async {
                if no_initial {
                    watch::follow(gateway, opts).await
                } else {
                    watch::run(gateway, opts).await
                }
            };
            tokio::select! {
                result = run => result?,
                _ = shutdown_signal() => {}
            }
        }

        Command::Mcp => {
            let gateway = Gateway::connect_mcp(cfg.clone()).await?;
            store::migrate(&gateway.pool).await?;
            let service = SfoltireMcp::new(gateway)
                .serve(rmcp::transport::stdio())
                .await
                .map_err(|e| GatewayError::Config(format!("mcp initialize failed: {e}")))?;
            tracing::info!("sfoltire MCP server ready on stdio");
            let _ = service.waiting().await;
        }

        Command::Query {
            query,
            project,
            top_k,
            kinds,
            path_prefix,
            json,
            no_ppr,
        } => {
            let gateway = Gateway::connect(cfg.clone()).await?;
            let project = project.unwrap_or_else(|| cfg.project.clone());
            let hits = gateway
                .search(SearchRequest {
                    query: query.clone(),
                    project: Some(project.clone()),
                    top_k: Some(top_k),
                    source_kinds: kinds.map(|k| {
                        k.split(',')
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect()
                    }),
                    path_prefix,
                    include_ppr: !no_ppr,
                    exclude_session_folds:
                        sfoltire_gateway::db::search::DEFAULT_EXCLUDE_SESSION_FOLDS,
                    expand_terms: None,
                    regex: None,
                    since: None,
                })
                .await?;

            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "query": query,
                        "project": project,
                        "hits": hits,
                    }))?
                );
            } else {
                println!("{} hit(s) in {project} for {query:?}", hits.len());
                for (i, hit) in hits.iter().enumerate() {
                    let location = if hit.symbol.is_empty() {
                        format!("{}:{}-{}", hit.path, hit.line_start, hit.line_end)
                    } else {
                        format!(
                            "{}::{} ({}:{}-{})",
                            hit.path, hit.symbol, hit.path, hit.line_start, hit.line_end
                        )
                    };
                    println!(
                        "{:>2}. {:.4}  {}  [{}]  {}",
                        i + 1,
                        hit.score,
                        hit.mem_id,
                        hit.source_kind,
                        location
                    );
                    println!(
                        "    fts={:?} trgm={:?} vec={:?} ppr={:?}",
                        hit.signals.fts, hit.signals.trgm, hit.signals.vector, hit.signals.ppr
                    );
                    for line in hit.excerpt.lines().take(2) {
                        println!("    {line}");
                    }
                }
            }
        }

        Command::Bench {
            rows,
            iterations,
            top_k,
            project,
            keep,
            json,
        } => {
            let gateway = Gateway::connect(cfg.clone()).await?;
            store::migrate(&gateway.pool).await?;
            let opts = bench::BenchOptions {
                project: project.unwrap_or_else(|| "bench".to_string()),
                rows,
                iterations,
                top_k,
                keep_data: keep,
            };
            let report = bench::run(&gateway, &opts).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "bench project={} rows={} edges={} iterations={} top_k={} dim={}",
                    report.project,
                    report.rows,
                    report.edges,
                    report.iterations,
                    report.top_k,
                    report.embedding_dim
                );
                println!(
                    "{:<24} {:>8} {:>8} {:>8} {:>8} {:>8}",
                    "leg", "mean", "p50", "p95", "min", "max"
                );
                for (leg, lat) in &report.leg_latency {
                    println!(
                        "{:<24} {:>8.3} {:>8.3} {:>8.3} {:>8.3} {:>8.3}",
                        leg, lat.mean_ms, lat.p50_ms, lat.p95_ms, lat.min_ms, lat.max_ms
                    );
                }
                println!("(all values in milliseconds)");
            }
        }

        Command::Hygiene { json, strict } => {
            let gateway = Gateway::connect(cfg.clone()).await?;
            let report = sfoltire_gateway::db::introspect::privacy_audit(&gateway.pool).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!(
                    "privacy_audit: clean={} total_hits={}",
                    report.clean, report.total_hits
                );
                for row in &report.tables {
                    println!(
                        "  {:<14} home_paths={} lan_ips={} db_creds={} api_tokens={}",
                        row.table, row.home_paths, row.lan_ips, row.db_credentials, row.api_tokens
                    );
                }
            }
            if strict && !report.clean {
                std::process::exit(2);
            }
        }

        Command::Gc {
            older_than,
            project,
            dry_run,
            no_vacuum,
            json,
        } => {
            let retention = sfoltire_gateway::db::gc::parse_retention_duration(&older_than)?;
            let pool = store::connect(&cfg.database_url, 2).await?;
            let opts = sfoltire_gateway::db::gc::GcOptions {
                older_than: retention,
                project,
                dry_run,
                no_vacuum,
            };
            let report = sfoltire_gateway::db::gc::run_gc(&pool, &opts).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                let mode = if report.dry_run { "dry-run" } else { "applied" };
                let scope = report.project.as_deref().unwrap_or("*");
                println!(
                    "gc ({mode}): cutoff={} project={scope} vacuumed={} elapsed_ms={}",
                    report.cutoff.to_rfc3339(),
                    report.vacuumed,
                    report.elapsed_ms
                );
                println!("  sessions:           {}", report.sessions_deleted);
                println!("  messages:           {}", report.messages_deleted);
                println!("  session_events:     {}", report.session_events_deleted);
                println!("  failed_attempts:    {}", report.failed_attempts_deleted);
                println!(
                    "  semantic_map_cache: {}",
                    report.semantic_map_cache_deleted
                );
                println!("  memory_blocks:      {}", report.memory_blocks_deleted);
                println!("  total:              {}", report.total_rows());
            }
        }
    }

    Ok(0)
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutdown signal received");
}

/// Keep credentials out of logs.
fn mask_url(url: &str) -> String {
    match url.rsplit_once('@') {
        Some((_, host)) => format!("***@{host}"),
        None => url.to_string(),
    }
}

// `Arc` is used by the HTTP router's state; keep the import meaningful if the
// router signature changes.
#[allow(dead_code)]
fn _assert_state_is_cloneable(gateway: Gateway) -> Arc<Gateway> {
    Arc::new(gateway)
}
