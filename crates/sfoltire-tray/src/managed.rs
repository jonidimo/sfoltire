//! Managed native stack: how the tray finds the portable services that the
//! Windows installer places around the binaries.
//!
//! Layout produced by `scripts/install.ps1`:
//!
//! ```text
//! <exe dir>/pgsql/bin/pg_ctl.exe   portable PostgreSQL
//! <data dir>/pgdata/PG_VERSION     its cluster
//! <exe dir>/embedder.json          llama-server embedding worker
//! <exe dir>/.env                   DATABASE_URL written for the gateway
//! ```
//!
//! Everything in this module is plain path and string logic so it compiles and
//! can be unit-tested on every platform; the process handling lives in
//! `win.rs`.

use std::path::{Path, PathBuf};

/// Port of the bundled PostgreSQL when `.env` has no usable `DATABASE_URL`.
pub const DEFAULT_PG_PORT: u16 = 5433;

/// Default port of the bundled embedder, matching the installer's
/// `embedder.json`.
pub const DEFAULT_EMBED_PORT: u16 = 8082;

/// Separator between the segments of the tray status line. Spelled as an
/// escape so this file stays ASCII-only while still rendering the middle dot
/// the tooltip has always used.
const SEP: &str = " \u{00b7} ";

/// Portable PostgreSQL layout under the install and data directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgRuntime {
    pub pg_ctl: PathBuf,
    pub pgdata: PathBuf,
    pub log: PathBuf,
}

/// Per-user data directory (`%LOCALAPPDATA%\sfoltire`) given the raw
/// `%LOCALAPPDATA%`. This is the `data_dir` every path below expects; passing
/// raw `%LOCALAPPDATA%` (or `%APPDATA%`) puts `pgdata` in the wrong tree.
pub fn data_dir(local_appdata: &Path) -> PathBuf {
    local_appdata.join("sfoltire")
}

/// Resolve the portable PostgreSQL paths. Nothing here is checked for
/// existence; see [`is_managed_pg`] for that.
pub fn pg_runtime(exe_dir: &Path, data_dir: &Path) -> PgRuntime {
    PgRuntime {
        pg_ctl: exe_dir.join("pgsql").join("bin").join("pg_ctl.exe"),
        pgdata: data_dir.join("pgdata"),
        log: data_dir.join("logs").join("postgres.log"),
    }
}

/// True when the portable stack is actually installed: both the control
/// binary and an initialised cluster are present. A half-installed or
/// uninstalled tree reports `false` so the tray never tries (and fails) to
/// control it.
pub fn is_managed_pg(exe_dir: &Path, data_dir: &Path) -> bool {
    let runtime = pg_runtime(exe_dir, data_dir);
    runtime.pg_ctl.is_file() && runtime.pgdata.join("PG_VERSION").is_file()
}

// ── .env / DATABASE_URL ───────────────────────────────────────────────────

/// PostgreSQL port announced by `DATABASE_URL` in a `.env` file.
///
/// Missing, commented-out, foreign or unparsable values fall back to
/// [`DEFAULT_PG_PORT`], the port the installer configures. A URL without an
/// explicit port means the standard 5432.
pub fn database_port(env_text: &str) -> u16 {
    let mut found = None;
    for line in env_text.lines() {
        let line = line.trim();
        // `# DATABASE_URL=...` is a comment, not a setting.
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if strip_export(key.trim()) != "DATABASE_URL" {
            continue;
        }
        found = Some(env_value(value));
    }
    match found {
        // Last occurrence wins, mirroring how the gateway's loader behaves.
        Some(value) => postgres_url_port(value).unwrap_or(DEFAULT_PG_PORT),
        None => DEFAULT_PG_PORT,
    }
}

/// Drop a leading `export` (a `.env` file may use shell syntax for shared
/// profiles).
fn strip_export(key: &str) -> &str {
    match key.strip_prefix("export") {
        Some(rest) if rest.starts_with([' ', '\t']) => rest.trim_start(),
        _ => key,
    }
}

/// Unquote/trim a raw value, dropping an unquoted trailing ` # comment`.
fn env_value(raw: &str) -> &str {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix('"') {
        return rest.split('"').next().unwrap_or_default();
    }
    if let Some(rest) = raw.strip_prefix('\'') {
        return rest.split('\'').next().unwrap_or_default();
    }
    match raw.split_once(" #") {
        Some((value, _)) => value.trim_end(),
        None => raw,
    }
}

/// Port of a `postgres://` / `postgresql://` URL, or `None` when the value is
/// not a PostgreSQL URL. A URL with a host but no port yields 5432.
fn postgres_url_port(url: &str) -> Option<u16> {
    let (scheme, rest) = url.split_once("://")?;
    if !matches!(scheme, "postgres" | "postgresql") {
        return None;
    }
    // Userinfo may itself contain ':' and '@', and a password may contain '/',
    // so take everything after the LAST '@' as authority start.
    let authority = match rest.rfind('@') {
        Some(at) => &rest[at + 1..],
        None => rest,
    };
    let host_port = authority.split(['/', '?', '#']).next().unwrap_or_default();
    parse_host_port(host_port)
}

/// Split a URL authority block into host and port.
fn parse_host_port(host_port: &str) -> Option<u16> {
    if host_port.is_empty() {
        return None;
    }
    let port = if let Some(rest) = host_port.strip_prefix('[') {
        // IPv6 literal: `[::1]` or `[::1]:5433`.
        let (_, after) = rest.split_once(']')?;
        after.strip_prefix(':')
    } else {
        host_port.rsplit_once(':').map(|(_, port)| port)
    };
    let Some(port) = port else {
        // Host without a port: libpq uses its default.
        return Some(5432);
    };
    match port.parse::<u16>() {
        Ok(port) if port != 0 => Some(port),
        // A port is present but unusable: caller falls back to the default.
        _ => None,
    }
}

// ── embedder.json ─────────────────────────────────────────────────────────

/// Embedder descriptor written by the installer next to the tray binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbedderConfig {
    pub command: String,
    pub args: Vec<String>,
    pub port: u16,
}

/// Parse an `embedder.json` document.
///
/// Only `command` is required; `args` defaults to empty and `port` to
/// [`DEFAULT_EMBED_PORT`]. Unknown fields are ignored so newer installers can
/// add metadata without breaking older trays.
pub fn parse_embedder_config(text: &str) -> Option<EmbedderConfig> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let command = value.get("command")?.as_str()?.trim();
    if command.is_empty() {
        return None;
    }
    let args = value
        .get("args")
        .and_then(serde_json::Value::as_array)
        .map(|args| {
            args.iter()
                .filter_map(|arg| arg.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let port = value
        .get("port")
        .and_then(serde_json::Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port != 0)
        .unwrap_or(DEFAULT_EMBED_PORT);
    Some(EmbedderConfig {
        command: command.to_owned(),
        args,
        port,
    })
}

/// Read `<exe dir>/embedder.json`. A missing or malformed file means the user
/// has no bundled embedder, which is not an error.
pub fn load_embedder_config(exe_dir: &Path) -> Option<EmbedderConfig> {
    let text = std::fs::read_to_string(exe_dir.join("embedder.json")).ok()?;
    parse_embedder_config(&text)
}

/// Command line (`command` followed by `args`) with every relative path
/// resolved against `exe_dir`. Paths are not required to exist yet.
pub fn resolve_embedder_paths(config: &EmbedderConfig, exe_dir: &Path) -> Vec<String> {
    std::iter::once(&config.command)
        .chain(config.args.iter())
        .map(|entry| resolve_path(entry, exe_dir))
        .collect()
}

/// Join a path-like entry onto `base`, normalising `.` and `..` segments.
/// Non-path arguments (`--model`, `127.0.0.1`, `8082`) are left untouched.
fn resolve_path(entry: &str, base: &Path) -> String {
    if !is_relative_path(entry) {
        return entry.to_owned();
    }
    let mut out = base.to_path_buf();
    for segment in entry.split(['/', '\\']) {
        match segment {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            segment => out.push(segment),
        }
    }
    out.to_string_lossy().into_owned()
}

fn is_relative_path(entry: &str) -> bool {
    if entry.is_empty() || is_absolute_path(entry) {
        return false;
    }
    let lower = entry.to_ascii_lowercase();
    entry.contains('/')
        || entry.contains('\\')
        || lower.ends_with(".exe")
        || lower.ends_with(".gguf")
}

fn is_absolute_path(entry: &str) -> bool {
    let bytes = entry.as_bytes();
    // POSIX absolute, Windows drive prefix (`C:\`, `c:/`) and UNC path.
    Path::new(entry).is_absolute()
        || (bytes.len() >= 2 && bytes[1] == b':')
        || entry.starts_with(r"\\")
}

// ── status line ───────────────────────────────────────────────────────────

/// Menu/tooltip status text: the health label plus markers for the local
/// managed services. Kept here instead of `health.rs` so the markers are
/// covered by platform-independent tests.
pub fn status_line(base: &str, pg_local: bool, embed_local: bool) -> String {
    let mut line = base.to_owned();
    if pg_local {
        line.push_str(SEP);
        line.push_str("PG Local");
    }
    if embed_local {
        line.push_str(SEP);
        line.push_str("Embed Local");
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sfoltire-tray-managed-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    fn write(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(path, b"x").expect("write marker file");
    }

    #[test]
    fn data_dir_appends_sfoltire_to_local_appdata() {
        let local = Path::new("C:/Profiles/x/AppData/Local");
        assert_eq!(
            data_dir(local),
            Path::new("C:/Profiles/x/AppData/Local/sfoltire")
        );
        // The full installer layout: pgdata/log live under that data dir.
        let runtime = pg_runtime(Path::new("C:/apps/sfoltire"), &data_dir(local));
        assert_eq!(
            runtime.pgdata,
            Path::new("C:/Profiles/x/AppData/Local/sfoltire/pgdata")
        );
        assert_eq!(
            runtime.log,
            Path::new("C:/Profiles/x/AppData/Local/sfoltire/logs/postgres.log")
        );
    }

    #[test]
    fn pg_runtime_uses_install_and_data_dirs() {
        let runtime = pg_runtime(Path::new("C:/apps/sfoltire"), Path::new("C:/data"));
        assert_eq!(
            runtime.pg_ctl,
            Path::new("C:/apps/sfoltire/pgsql/bin/pg_ctl.exe")
        );
        assert_eq!(runtime.pgdata, Path::new("C:/data/pgdata"));
        assert_eq!(runtime.log, Path::new("C:/data/logs/postgres.log"));
    }

    #[test]
    fn managed_pg_requires_control_binary_and_cluster() {
        let root = scratch("managed-pg");
        let exe_dir = root.join("app");
        let data_dir = root.join("data");
        assert!(!is_managed_pg(&exe_dir, &data_dir));

        let runtime = pg_runtime(&exe_dir, &data_dir);
        write(&runtime.pg_ctl);
        assert!(!is_managed_pg(&exe_dir, &data_dir), "cluster missing");

        write(&runtime.pgdata.join("PG_VERSION"));
        assert!(is_managed_pg(&exe_dir, &data_dir));

        fs::remove_file(&runtime.pg_ctl).expect("remove pg_ctl");
        assert!(
            !is_managed_pg(&exe_dir, &data_dir),
            "control binary missing"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn database_port_defaults_without_a_url() {
        assert_eq!(database_port(""), DEFAULT_PG_PORT);
        assert_eq!(database_port("APP_ENV=production\n"), DEFAULT_PG_PORT);
        assert_eq!(
            database_port("# DATABASE_URL=postgres://u@127.0.0.1:6000/db\n"),
            DEFAULT_PG_PORT
        );
    }

    #[test]
    fn database_port_reads_a_plain_url() {
        let env = "DATABASE_URL=postgres://sfoltire:secret@127.0.0.1:6000/sfoltire\n";
        assert_eq!(database_port(env), 6000);
    }

    #[test]
    fn database_port_uses_5432_when_the_url_has_no_port() {
        assert_eq!(
            database_port("DATABASE_URL=postgres://sfoltire@localhost/sfoltire"),
            5432
        );
        assert_eq!(
            database_port("DATABASE_URL=postgresql://localhost/db"),
            5432
        );
    }

    #[test]
    fn database_port_tolerates_shell_syntax() {
        assert_eq!(
            database_port("  export  DATABASE_URL = \"postgres://u@h:6010/db\"  \n"),
            6010
        );
        assert_eq!(
            database_port("DATABASE_URL='postgres://u@h:6011/db'\n"),
            6011
        );
        assert_eq!(
            database_port("DATABASE_URL=postgres://u@h:6012/db # local cluster\n"),
            6012
        );
    }

    #[test]
    fn database_port_survives_password_punctuation() {
        // '@' inside the password: the separator is the last one.
        assert_eq!(
            database_port("DATABASE_URL=postgres://u:p@ss@h:6020/db"),
            6020
        );
        // ':' inside the password.
        assert_eq!(
            database_port("DATABASE_URL=postgres://u:p:ss@h:6021/db"),
            6021
        );
        // '/' inside the password: the authority ends after the last '@'.
        assert_eq!(
            database_port("DATABASE_URL=postgres://u:p/w@h:6022/db"),
            6022
        );
    }

    #[test]
    fn database_port_understands_ipv6() {
        assert_eq!(
            database_port("DATABASE_URL=postgres://u@[::1]:6030/db"),
            6030
        );
        assert_eq!(database_port("DATABASE_URL=postgres://[::1]/db"), 5432);
    }

    #[test]
    fn database_port_uses_the_last_assignment() {
        let env = "DATABASE_URL=postgres://u@h:6000/db\nDATABASE_URL=postgres://u@h:6002/db\n";
        assert_eq!(database_port(env), 6002);
    }

    #[test]
    fn database_port_ignores_unusable_values() {
        assert_eq!(database_port("DATABASE_URL=\n"), DEFAULT_PG_PORT);
        assert_eq!(database_port("DATABASE_URL=not a url\n"), DEFAULT_PG_PORT);
        assert_eq!(
            database_port("DATABASE_URL=postgres://h:abc/db\n"),
            DEFAULT_PG_PORT
        );
        assert_eq!(
            database_port("DATABASE_URL=postgres://h:0/db\n"),
            DEFAULT_PG_PORT
        );
        assert_eq!(
            database_port("DATABASE_URL=mysql://h:3306/db\n"),
            DEFAULT_PG_PORT
        );
    }

    #[test]
    fn embedder_config_only_needs_a_command() {
        let config = parse_embedder_config(r#"{"command":"C:/app/llama-server.exe"}"#)
            .expect("command-only config parses");
        assert_eq!(config.command, "C:/app/llama-server.exe");
        assert!(config.args.is_empty());
        assert_eq!(config.port, DEFAULT_EMBED_PORT);
    }

    #[test]
    fn embedder_config_rejects_unusable_documents() {
        assert!(parse_embedder_config("").is_none());
        assert!(parse_embedder_config("{not json").is_none());
        assert!(parse_embedder_config("[]").is_none());
        assert!(parse_embedder_config(r#"{"args":[]}"#).is_none());
        assert!(parse_embedder_config(r#"{"command":"  "}"#).is_none());
        assert!(parse_embedder_config(r#"{"command":7}"#).is_none());
    }

    #[test]
    fn embedder_config_parses_the_installer_schema() {
        let json = r#"{
            "command": "C:/Apps/sfoltire/llama-server.exe",
            "args": ["--model", "C:/Apps/sfoltire/models/embed.gguf",
                     "--host", "127.0.0.1", "--port", "8082",
                     "--embeddings", "--pooling", "mean"],
            "port": 8082,
            "generated_by": "install.ps1"
        }"#;
        let config = parse_embedder_config(json).expect("installer schema parses");
        assert_eq!(config.command, "C:/Apps/sfoltire/llama-server.exe");
        assert_eq!(config.port, 8082);
        assert_eq!(config.args.len(), 9);
        assert_eq!(config.args[0], "--model");
    }

    #[test]
    fn embedder_config_ignores_non_string_args_and_bad_ports() {
        let config = parse_embedder_config(
            r#"{"command":"e.exe","args":["--port",8082,true],"port":"8082"}"#,
        )
        .expect("document parses");
        assert_eq!(config.args, vec!["--port".to_string()]);
        assert_eq!(config.port, DEFAULT_EMBED_PORT);
    }

    #[test]
    fn load_embedder_config_reads_the_exe_dir() {
        let dir = scratch("embedder-load");
        assert!(load_embedder_config(&dir).is_none(), "missing file");

        fs::write(dir.join("embedder.json"), b"{").expect("write broken json");
        assert!(load_embedder_config(&dir).is_none(), "broken file");

        fs::write(
            dir.join("embedder.json"),
            br#"{"command":"C:/Apps/sfoltire/llama-server.exe","port":8090}"#,
        )
        .expect("write config");
        let config = load_embedder_config(&dir).expect("config loads");
        assert_eq!(config.port, 8090);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_embedder_paths_joins_relative_entries() {
        let dir = Path::new("C:/Apps/sfoltire");
        let config = EmbedderConfig {
            command: "embedder/llama-server.exe".to_string(),
            args: vec![
                "--model".to_string(),
                "models\\nomic.gguf".to_string(),
                "--host".to_string(),
                "127.0.0.1".to_string(),
                "--port".to_string(),
                "8082".to_string(),
                "C:/elsewhere/other.gguf".to_string(),
                "../shared/tokenizer.gguf".to_string(),
            ],
            port: 8082,
        };
        let resolved = resolve_embedder_paths(&config, dir);
        // Compare as paths, not strings: PathBuf rendering uses `\` on Windows.
        assert_eq!(
            Path::new(&resolved[0]),
            dir.join("embedder").join("llama-server.exe")
        );
        assert_eq!(resolved[1], "--model");
        assert_eq!(
            Path::new(&resolved[2]),
            dir.join("models").join("nomic.gguf")
        );
        assert_eq!(resolved[3], "--host");
        assert_eq!(resolved[4], "127.0.0.1");
        assert_eq!(resolved[5], "--port");
        assert_eq!(resolved[6], "8082");
        assert_eq!(
            Path::new(&resolved[7]),
            Path::new("C:/elsewhere/other.gguf")
        );
        assert_eq!(
            Path::new(&resolved[8]),
            dir.parent().unwrap().join("shared").join("tokenizer.gguf")
        );
    }

    #[test]
    fn resolve_embedder_paths_leaves_absolute_commands_alone() {
        let config = EmbedderConfig {
            command: "C:/Apps/sfoltire/llama-server.exe".to_string(),
            args: Vec::new(),
            port: 8082,
        };
        let resolved = resolve_embedder_paths(&config, Path::new("D:/ignored"));
        assert_eq!(resolved.len(), 1);
        assert_eq!(
            Path::new(&resolved[0]),
            Path::new("C:/Apps/sfoltire/llama-server.exe")
        );
    }

    #[test]
    fn embedder_config_parses_gateway_ui_installer_schema_parity() {
        // Exact JSON structure written by `sfoltire_gateway::embedder_manager::EmbedderJsonDescriptor`.
        let json = r#"{
  "command": "C:/Apps/sfoltire/llama/llama-server.exe",
  "args": [
    "--model",
    "C:/Apps/sfoltire/data/models/harrier-oss-v1-0.6B-Q4_K_M.gguf",
    "--host",
    "127.0.0.1",
    "--port",
    "8082",
    "--embeddings",
    "--pooling",
    "last"
  ],
  "port": 8082
}"#;
        let config = parse_embedder_config(json).expect("gateway UI schema parses");
        assert_eq!(config.command, "C:/Apps/sfoltire/llama/llama-server.exe");
        assert_eq!(config.port, 8082);
        assert_eq!(
            config.args,
            vec![
                "--model",
                "C:/Apps/sfoltire/data/models/harrier-oss-v1-0.6B-Q4_K_M.gguf",
                "--host",
                "127.0.0.1",
                "--port",
                "8082",
                "--embeddings",
                "--pooling",
                "last",
            ]
        );
    }

    #[test]
    fn status_line_marks_only_local_services() {
        assert_eq!(
            status_line("Online (:8083)", false, false),
            "Online (:8083)"
        );
        assert_eq!(
            status_line("Online (:8083)", true, false),
            format!("Online (:8083){SEP}PG Local")
        );
        assert_eq!(
            status_line("Online (:8083)", false, true),
            format!("Online (:8083){SEP}Embed Local")
        );
        assert_eq!(
            status_line("Online (:8083)", true, true),
            format!("Online (:8083){SEP}PG Local{SEP}Embed Local")
        );
    }
}
