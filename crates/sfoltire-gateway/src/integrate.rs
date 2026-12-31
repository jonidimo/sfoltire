//! Cross-platform harness integration: `sfoltire integrate`.
//!
//! Detects installed coding harnesses and wires the sfoltire MCP server into
//! their config files (or installs a portable Agent Skill where the harness has
//! no MCP support). Every modified file is backed up to `<file>.bak` first and
//! JSON merges preserve unrelated user keys.
//!
//! The file-level helpers ([`apply_json_file`], [`remove_json_file`],
//! [`apply_skill_file`], [`remove_skill_file`]) take explicit paths so the
//! merge/backup/idempotency behaviour is unit-tested in temp directories on
//! every OS.

use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// Agent Skill installed at `<home>/.agents/skills/sfoltire/SKILL.md`.
///
/// It is the repository's own skill file, embedded at compile time so the
/// installer and the checkout can never drift apart.
pub const SKILL_MD: &str = include_str!("../../../skills/sfoltire/SKILL.md");

const MCP_NAME: &str = "sfoltire";
const DEFAULT_GATEWAY_ORIGIN: &str = "http://127.0.0.1:8083";

/// Derive the client-facing HTTP origin (`http://<host>:<port>`) from `SFOLTIRE_BIND`.
///
/// Unspecified bind addresses (`0.0.0.0`, `[::]`) are projected to loopback
/// (`127.0.0.1`, `[::1]`) so generated harness snippets and MCP URLs are
/// directly reachable on the local machine.
pub fn gateway_origin_from_bind(raw: Option<&str>) -> String {
    let Some(raw) = raw else {
        return DEFAULT_GATEWAY_ORIGIN.to_string();
    };
    let cleaned = raw.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    if cleaned.is_empty() {
        return DEFAULT_GATEWAY_ORIGIN.to_string();
    }
    let Ok(addr) = cleaned.parse::<std::net::SocketAddr>() else {
        return DEFAULT_GATEWAY_ORIGIN.to_string();
    };
    match addr.ip() {
        std::net::IpAddr::V4(v4) if v4.is_unspecified() => {
            format!("http://127.0.0.1:{}", addr.port())
        }
        std::net::IpAddr::V4(v4) => format!("http://{v4}:{}", addr.port()),
        std::net::IpAddr::V6(v6) if v6.is_unspecified() => {
            format!("http://[::1]:{}", addr.port())
        }
        std::net::IpAddr::V6(v6) => format!("http://[{v6}]:{}", addr.port()),
    }
}

/// MCP transport written into harness config files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport<'a> {
    /// Local stdio subprocess (`sfoltire mcp`).
    Stdio,
    /// Streamable HTTP endpoint (`http://<bind>/mcp` or `/p/<slug>/mcp`).
    Http { url: &'a str },
}

/// Supported harnesses (one entry per integration surface).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Harness {
    Skill,
    OpenCode,
    Claude,
    Pi,
    GentleShell,
    Hermes,
    Antigravity,
    Cursor,
    LmStudio,
    MinAgent,
}

impl Harness {
    /// Every harness, in presentation order.
    pub const ALL: [Harness; 10] = [
        Harness::Skill,
        Harness::OpenCode,
        Harness::Claude,
        Harness::Pi,
        Harness::GentleShell,
        Harness::Hermes,
        Harness::Antigravity,
        Harness::Cursor,
        Harness::LmStudio,
        Harness::MinAgent,
    ];

    /// Stable CLI id (`--harness <id>`).
    pub fn id(self) -> &'static str {
        match self {
            Harness::Skill => "skill",
            Harness::OpenCode => "opencode",
            Harness::Claude => "claude",
            Harness::Pi => "pi",
            Harness::GentleShell => "gentle-shell",
            Harness::Hermes => "hermes",
            Harness::Antigravity => "antigravity",
            Harness::Cursor => "cursor",
            Harness::LmStudio => "lmstudio",
            Harness::MinAgent => "minagent",
        }
    }

    /// Human label shown in the selection menu.
    pub fn label(self) -> &'static str {
        match self {
            Harness::Skill => "Universal Agent Skill",
            Harness::OpenCode => "OpenCode",
            Harness::Claude => "Claude Code",
            Harness::Pi => "Pi",
            Harness::GentleShell => "Gentle Shell",
            Harness::Hermes => "Hermes",
            Harness::Antigravity => "Antigravity",
            Harness::Cursor => "Cursor",
            Harness::LmStudio => "LM Studio",
            Harness::MinAgent => "MinAgent",
        }
    }

    /// Parse a CLI id, accepting a few common aliases.
    pub fn from_id(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "skill" | "agents" | "agent-skill" | "universal" => Some(Harness::Skill),
            "opencode" | "open-code" => Some(Harness::OpenCode),
            "claude" | "claude-code" | "claudecode" => Some(Harness::Claude),
            "pi" => Some(Harness::Pi),
            "gentle-shell" | "gentleshell" | "gentle" | "gentle-ai" | "gentle_shell" => {
                Some(Harness::GentleShell)
            }
            "hermes" => Some(Harness::Hermes),
            "antigravity" | "gemini" => Some(Harness::Antigravity),
            "cursor" => Some(Harness::Cursor),
            "lmstudio" | "lm-studio" | "lm_studio" => Some(Harness::LmStudio),
            "minagent" | "min-agent" | "min_agent" => Some(Harness::MinAgent),
            _ => None,
        }
    }
}

/// JSON shape used by each harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schema {
    /// OpenCode: V2 `mcp.servers.<name>` (default for new / V2 configs) with
    /// backward-compatible in-place handling for legacy V1 `mcp.<name>` files.
    OpenCode,
    /// Claude Code / Cursor / LM Studio / MinAgent / Gentle Shell: `mcpServers.<name>`.
    McpServers,
    /// Antigravity: `mcpServers.<name>` (`{ url }` without `type` for HTTP).
    Antigravity,
}

impl Schema {
    fn parent_key(self) -> &'static str {
        match self {
            Schema::OpenCode => "mcp",
            Schema::McpServers | Schema::Antigravity => "mcpServers",
        }
    }
}

/// Result of one file operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyOutcome {
    Created,
    Updated,
    Unchanged,
    Removed,
    Missing,
    Preview,
}

/// Resolved locations for this machine.
#[derive(Debug, Clone)]
pub struct IntegrateContext {
    pub home: PathBuf,
    pub xdg_config: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    /// Current working directory, used to detect project-local harnesses
    /// (`.minagent/`).
    pub cwd: PathBuf,
    pub exe: PathBuf,
    pub path_dirs: Vec<PathBuf>,
    /// Client-facing gateway origin derived from `SFOLTIRE_BIND`
    /// (defaults to `http://127.0.0.1:8083`).
    pub gateway_origin: String,
}

impl IntegrateContext {
    /// Resolve the home directory, executable, PATH, and gateway origin once.
    pub fn from_env() -> Option<Self> {
        let home = if cfg!(windows) {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(PathBuf::from)?
        } else {
            std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .map(PathBuf::from)?
        };
        let xdg_config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty());
        let local_app_data = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|p| !p.as_os_str().is_empty());
        let cwd = std::env::current_dir().unwrap_or_default();
        let raw_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("sfoltire"));
        // `canonicalize` adds a `\\?\` verbatim prefix on Windows, which is
        // ugly (and sometimes unspawnable) inside harness config files.
        let exe = if cfg!(windows) {
            raw_exe
        } else {
            raw_exe.canonicalize().unwrap_or(raw_exe)
        };
        let path_dirs = std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect())
            .unwrap_or_default();
        let gateway_origin =
            gateway_origin_from_bind(std::env::var("SFOLTIRE_BIND").ok().as_deref());
        Some(Self {
            home,
            xdg_config,
            local_app_data,
            cwd,
            exe,
            path_dirs,
            gateway_origin,
        })
    }

    fn project_prefix(&self, project: Option<&str>) -> String {
        let origin = self.gateway_origin.trim_end_matches('/');
        match project.map(str::trim).filter(|s| !s.is_empty()) {
            Some(slug) => format!("{origin}/p/{slug}"),
            None => origin.to_string(),
        }
    }

    pub fn openai_base_url(&self, project: Option<&str>) -> String {
        format!("{}/v1", self.project_prefix(project))
    }

    pub fn anthropic_base_url(&self, project: Option<&str>) -> String {
        self.project_prefix(project)
    }

    pub fn mcp_http_url(&self, project: Option<&str>) -> String {
        format!("{}/mcp", self.project_prefix(project))
    }

    fn config_dir(&self) -> PathBuf {
        self.xdg_config
            .clone()
            .unwrap_or_else(|| self.home.join(".config"))
    }

    /// OpenCode data directory (`auth.json`, installed plugins). It exists as
    /// soon as OpenCode has ever run, even before `opencode.json` is written.
    pub fn opencode_share_dir(&self) -> PathBuf {
        if cfg!(windows) {
            self.local_app_data
                .clone()
                .unwrap_or_else(|| self.home.join("AppData/Local"))
                .join("opencode")
        } else {
            self.home.join(".local/share/opencode")
        }
    }

    /// OpenCode config: prefer an existing `.jsonc`, otherwise `opencode.json`.
    pub fn opencode_config(&self) -> PathBuf {
        let dir = self.config_dir().join("opencode");
        let json = dir.join("opencode.json");
        let jsonc = dir.join("opencode.jsonc");
        if jsonc.is_file() && !json.is_file() {
            jsonc
        } else {
            json
        }
    }

    pub fn claude_config(&self) -> PathBuf {
        self.home.join(".claude.json")
    }

    pub fn antigravity_config(&self) -> PathBuf {
        self.home.join(".gemini/antigravity/mcp_config.json")
    }

    pub fn cursor_config(&self) -> PathBuf {
        self.home.join(".cursor/mcp.json")
    }

    pub fn hermes_config(&self) -> PathBuf {
        self.home.join(".hermes/config.yaml")
    }

    pub fn pi_agent_dir(&self) -> PathBuf {
        self.home.join(".pi/agent")
    }

    pub fn gentle_shell_agent_dir(&self) -> PathBuf {
        self.home.join(".gentle-shell/agent")
    }

    pub fn gentle_shell_config(&self) -> PathBuf {
        self.gentle_shell_agent_dir().join("mcp.json")
    }

    pub fn lmstudio_config(&self) -> PathBuf {
        self.home.join(".lmstudio/mcp.json")
    }

    pub fn minagent_config(&self) -> PathBuf {
        self.cwd.join(".minagent/mcp.json")
    }

    pub fn skill_path(&self) -> PathBuf {
        self.home.join(".agents/skills/sfoltire/SKILL.md")
    }

    fn find_binary(&self, name: &str) -> Option<PathBuf> {
        let mut names = vec![name.to_string()];
        if cfg!(windows) {
            for ext in ["exe", "cmd", "bat"] {
                names.push(format!("{name}.{ext}"));
            }
        }
        self.path_dirs.iter().find_map(|dir| {
            names
                .iter()
                .map(|n| dir.join(n))
                .find(|candidate| candidate.is_file())
        })
    }
}

/// One detected integration target.
#[derive(Debug, Clone)]
pub struct Detected {
    pub harness: Harness,
    pub target: PathBuf,
    pub detail: String,
}

/// Detect installed harnesses using platform-appropriate config directories.
pub fn detect(ctx: &IntegrateContext) -> Vec<Detected> {
    let opencode_path = ctx.opencode_config();
    let opencode = opencode_path.is_file()
        || ctx.find_binary("opencode").is_some()
        || ctx.opencode_share_dir().is_dir();
    let pi = ctx.pi_agent_dir().is_dir() || ctx.find_binary("pi").is_some();
    let gentle_shell = ctx.gentle_shell_agent_dir().is_dir()
        || ctx.home.join(".gentle-shell").is_dir()
        || ctx.home.join(".gentle-ai").is_dir()
        || ctx.find_binary("gentle-shell").is_some()
        || ctx.find_binary("gentle-ai").is_some();
    let claude = ctx.claude_config().is_file() || ctx.home.join(".claude").is_dir();
    let hermes = ctx.hermes_config().is_file() || ctx.home.join(".hermes").is_dir();
    let antigravity =
        ctx.antigravity_config().is_file() || ctx.home.join(".gemini/antigravity").is_dir();
    let cursor = ctx.cursor_config().is_file() || ctx.home.join(".cursor").is_dir();
    let lmstudio = ctx.lmstudio_config().is_file() || ctx.home.join(".lmstudio").is_dir();
    let minagent = ctx.cwd.join(".minagent").is_dir();

    let mut found = Vec::new();
    if pi || opencode || gentle_shell {
        let mut names = Vec::new();
        if pi {
            names.push("pi");
        }
        if opencode {
            names.push("opencode");
        }
        if gentle_shell {
            names.push("gentle-shell");
        }
        found.push(Detected {
            harness: Harness::Skill,
            target: ctx.skill_path(),
            detail: format!("Agent Skill for {}", names.join(" + ")),
        });
    }
    if opencode {
        found.push(Detected {
            harness: Harness::OpenCode,
            target: opencode_path,
            detail: "MCP server (mcp.servers.sfoltire)".to_string(),
        });
    }
    if claude {
        found.push(Detected {
            harness: Harness::Claude,
            target: ctx.claude_config(),
            detail: "MCP server (mcpServers.sfoltire)".to_string(),
        });
    }
    if pi {
        found.push(Detected {
            harness: Harness::Pi,
            target: ctx.pi_agent_dir(),
            detail: "provider snippet + Agent Skill".to_string(),
        });
    }
    if gentle_shell {
        found.push(Detected {
            harness: Harness::GentleShell,
            target: ctx.gentle_shell_config(),
            detail: "MCP server (~/.gentle-shell/agent/mcp.json) + Agent Skill".to_string(),
        });
    }
    if hermes {
        found.push(Detected {
            harness: Harness::Hermes,
            target: ctx.hermes_config(),
            detail: "print-only YAML snippet".to_string(),
        });
    }
    if antigravity {
        found.push(Detected {
            harness: Harness::Antigravity,
            target: ctx.antigravity_config(),
            detail: "MCP server (mcpServers.sfoltire)".to_string(),
        });
    }
    if cursor {
        found.push(Detected {
            harness: Harness::Cursor,
            target: ctx.cursor_config(),
            detail: "MCP server (mcpServers.sfoltire)".to_string(),
        });
    }
    if lmstudio {
        found.push(Detected {
            harness: Harness::LmStudio,
            target: ctx.lmstudio_config(),
            detail: "MCP server (mcpServers.sfoltire)".to_string(),
        });
    }
    if minagent {
        found.push(Detected {
            harness: Harness::MinAgent,
            target: ctx.minagent_config(),
            detail: "MCP server (.minagent/mcp.json)".to_string(),
        });
    }
    found
}

// ── JSON / JSONC helpers ───────────────────────────────────────────────────

/// Strip `//` and `/* */` comments plus trailing commas from JSONC.
///
/// String literals are preserved verbatim, so `"http://..."` keeps its `//`.
/// Trailing commas are removed in a second pass, so a comma followed by a
/// comment and then `}` is handled too.
pub fn strip_jsonc(text: &str) -> String {
    strip_trailing_commas(&strip_comments(text))
}

fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    let mut line_comment = false;
    let mut block_comment = false;

    while let Some(c) = chars.next() {
        if line_comment {
            if c == '\n' {
                line_comment = false;
                out.push(c);
            }
            continue;
        }
        if block_comment {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                block_comment = false;
            }
            continue;
        }
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            '/' if chars.peek() == Some(&'/') => {
                chars.next();
                line_comment = true;
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                block_comment = true;
            }
            _ => out.push(c),
        }
    }
    out
}

fn strip_trailing_commas(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            i += 1;
            continue;
        }
        if c == ',' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if j < chars.len() && matches!(chars[j], '}' | ']') {
                i += 1;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

// ── byte-offset JSON editing ──────────────────────────────────────────────
//
// The harness configs belong to the user, so `integrate` touches only the one
// MCP entry it owns. Parsing and re-serialising the whole document would sort
// keys, drop JSONC comments, round-trip floats through `f64` and rewrite an
// unrelated 100 KB file, so the merge is done as targeted edits on the original
// text instead. `mask_jsonc` blanks comments and trailing commas without
// moving any byte, which lets `serde_json` validate the document and lets the
// span scanner below work on offsets that also apply to the original text.

fn is_json_ws(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

fn skip_ws(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len() && is_json_ws(bytes[index]) {
        index += 1;
    }
    index
}

fn bom_len(text: &str) -> usize {
    if text.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    }
}

/// Replace comments and trailing commas with spaces, keeping byte offsets and
/// line breaks intact so the result is plain JSON.
fn mask_jsonc(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let mut index = 0;
    let mut in_string = false;
    let mut escaped = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            index += 1;
            continue;
        }
        match byte {
            b'"' => {
                in_string = true;
                index += 1;
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    if bytes[index] != b'\r' {
                        out[index] = b' ';
                    }
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                out[index] = b' ';
                out[index + 1] = b' ';
                index += 2;
                while index < bytes.len() {
                    if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
                        out[index] = b' ';
                        out[index + 1] = b' ';
                        index += 2;
                        break;
                    }
                    if bytes[index] != b'\n' && bytes[index] != b'\r' {
                        out[index] = b' ';
                    }
                    index += 1;
                }
            }
            _ => index += 1,
        }
    }
    // Trailing commas survive the comment pass; blank them in a second sweep.
    let mut in_string = false;
    let mut escaped = false;
    let mut index = 0;
    while index < out.len() {
        let byte = out[index];
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
        } else if byte == b'"' {
            in_string = true;
        } else if byte == b',' {
            let mut next = index + 1;
            while next < out.len() && is_json_ws(out[next]) {
                next += 1;
            }
            if out.get(next).is_some_and(|&b| b == b'}' || b == b']') {
                out[index] = b' ';
            }
        }
        index += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

/// A value's byte range (`end` is exclusive) inside the original text.
#[derive(Clone, Copy, Debug)]
struct Span {
    start: usize,
    end: usize,
}

struct Member {
    key: String,
    key_start: usize,
    value: Span,
}

struct Object {
    open: usize,
    close: usize,
    members: Vec<Member>,
}

fn string_end(bytes: &[u8], start: usize) -> Result<usize, String> {
    let mut index = start + 1;
    let mut escaped = false;
    while index < bytes.len() {
        let byte = bytes[index];
        if escaped {
            escaped = false;
        } else if byte == b'\\' {
            escaped = true;
        } else if byte == b'"' {
            return Ok(index + 1);
        }
        index += 1;
    }
    Err("unterminated string in config".to_string())
}

fn skip_value(bytes: &[u8], index: usize) -> Result<usize, String> {
    match bytes.get(index) {
        Some(b'"') => string_end(bytes, index),
        Some(b'{') => Ok(parse_object_at(bytes, index)?.close + 1),
        Some(b'[') => parse_array_at(bytes, index),
        Some(_) => {
            let mut end = index;
            while end < bytes.len()
                && !matches!(bytes[end], b',' | b'}' | b']')
                && !is_json_ws(bytes[end])
            {
                end += 1;
            }
            Ok(end)
        }
        None => Err("unexpected end of config".to_string()),
    }
}

fn parse_array_at(bytes: &[u8], open: usize) -> Result<usize, String> {
    let mut index = skip_ws(bytes, open + 1);
    if bytes.get(index) == Some(&b']') {
        return Ok(index + 1);
    }
    loop {
        index = skip_ws(bytes, skip_value(bytes, index)?);
        match bytes.get(index) {
            Some(b',') => index = skip_ws(bytes, index + 1),
            Some(b']') => return Ok(index + 1),
            _ => return Err("malformed JSON array in config".to_string()),
        }
    }
}

fn parse_object_at(bytes: &[u8], open: usize) -> Result<Object, String> {
    let mut index = skip_ws(bytes, open + 1);
    let mut members = Vec::new();
    if bytes.get(index) == Some(&b'}') {
        return Ok(Object {
            open,
            close: index,
            members,
        });
    }
    loop {
        if bytes.get(index) != Some(&b'"') {
            return Err("malformed JSON object in config".to_string());
        }
        let key_start = index;
        let key_end = string_end(bytes, index)?;
        let key: String = serde_json::from_slice(&bytes[key_start..key_end])
            .map_err(|e| format!("invalid key in config: {e}"))?;
        index = skip_ws(bytes, key_end);
        if bytes.get(index) != Some(&b':') {
            return Err("malformed JSON object in config".to_string());
        }
        index = skip_ws(bytes, index + 1);
        let value_start = index;
        let value_end = skip_value(bytes, index)?;
        members.push(Member {
            key,
            key_start,
            value: Span {
                start: value_start,
                end: value_end,
            },
        });
        index = skip_ws(bytes, value_end);
        match bytes.get(index) {
            Some(b',') => index = skip_ws(bytes, index + 1),
            Some(b'}') => {
                return Ok(Object {
                    open,
                    close: index,
                    members,
                })
            }
            _ => return Err("malformed JSON object in config".to_string()),
        }
    }
}

type Edit = (usize, usize, String);

/// Apply non-overlapping edits from the end of the text backwards.
fn apply_edits(text: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(|(start, _, _)| std::cmp::Reverse(*start));
    let mut out = text.to_string();
    for (start, end, replacement) in edits {
        out.replace_range(start..end, &replacement);
    }
    out
}

fn line_indent(text: &str, position: usize) -> String {
    let line_start = text[..position].rfind('\n').map_or(0, |i| i + 1);
    let prefix = &text[line_start..position];
    if prefix.chars().all(|c| c == ' ' || c == '\t') {
        prefix.to_string()
    } else {
        String::new()
    }
}

fn indent_unit(container_indent: &str, member_indent: &str) -> String {
    match member_indent.strip_prefix(container_indent) {
        Some(suffix) if !suffix.is_empty() => suffix.to_string(),
        _ => "  ".to_string(),
    }
}

fn object_unit(text: &str, object: &Object, owner_key: Option<usize>) -> String {
    let container = object_owner_indent(text, object, owner_key);
    match object.members.first() {
        Some(member) => indent_unit(&container, &line_indent(text, member.key_start)),
        None => "  ".to_string(),
    }
}

/// Indentation of the line that owns `object`: the member holding it, or the
/// opening brace itself for the root object.
fn object_owner_indent(text: &str, object: &Object, owner_key: Option<usize>) -> String {
    match owner_key {
        Some(position) => line_indent(text, position),
        None => line_indent(text, object.open),
    }
}

/// Indentation of the members of `object`: the existing ones when there are
/// any, otherwise one unit deeper than the line the object is opened on.
fn members_indent(text: &str, object: &Object, unit: &str, owner_key: Option<usize>) -> String {
    match object.members.first() {
        Some(member) => {
            // A member that shares the line with `{` has no indentation of its
            // own; put new members one unit deeper than the line owning the
            // object instead of copying the (empty) prefix.
            if text[object.open..member.key_start].contains('\n') {
                line_indent(text, member.key_start)
            } else {
                format!("{}{}", object_owner_indent(text, object, owner_key), unit)
            }
        }
        None => format!("{}{}", object_owner_indent(text, object, owner_key), unit),
    }
}

fn eol(text: &str) -> &'static str {
    if text.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// True when an existing OpenCode `mcp` object uses the legacy V1 flat layout
/// (`mcp.<server>`) instead of the OpenCode V2 nested `mcp.servers.<server>` layout.
fn opencode_mcp_is_legacy_v1(mcp_obj: &Object) -> bool {
    !mcp_obj.members.iter().any(|m| m.key == "servers")
        && mcp_obj.members.iter().any(|m| m.key != "timeout")
}

#[derive(Clone, Copy)]
struct EntryLayout<'a> {
    indent: &'a str,
    unit: &'a str,
    newline: &'a str,
}

fn render_entry(
    exe: &str,
    exe_dir: &str,
    schema: Schema,
    opencode_v2: bool,
    transport: Transport<'_>,
    layout: EntryLayout<'_>,
) -> String {
    let exe = serde_json::to_string(exe).unwrap_or_else(|_| "\"sfoltire\"".to_string());
    let cwd = serde_json::to_string(exe_dir).unwrap_or_else(|_| "\".\"".to_string());
    let EntryLayout {
        indent,
        unit,
        newline,
    } = layout;
    let inner = format!("{indent}{unit}");
    match (schema, opencode_v2, transport) {
        (Schema::OpenCode, true, Transport::Stdio) => format!(
            "{{{newline}{inner}\"type\": \"local\",{newline}{inner}\"command\": [{exe}, \"mcp\"],{newline}{inner}\"cwd\": {cwd},{newline}{inner}\"protocol\": \"legacy\"{newline}{indent}}}"
        ),
        (Schema::OpenCode, true, Transport::Http { url }) => {
            let url = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".to_string());
            format!(
                "{{{newline}{inner}\"type\": \"remote\",{newline}{inner}\"url\": {url},{newline}{inner}\"oauth\": false,{newline}{inner}\"protocol\": \"legacy\"{newline}{indent}}}"
            )
        }
        (Schema::OpenCode, false, Transport::Stdio) => format!(
            "{{{newline}{inner}\"type\": \"local\",{newline}{inner}\"command\": [{exe}, \"mcp\"],{newline}{inner}\"cwd\": {cwd},{newline}{inner}\"enabled\": true{newline}{indent}}}"
        ),
        (Schema::OpenCode, false, Transport::Http { url }) => {
            let url = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".to_string());
            format!(
                "{{{newline}{inner}\"type\": \"remote\",{newline}{inner}\"url\": {url},{newline}{inner}\"enabled\": true{newline}{indent}}}"
            )
        }
        (Schema::McpServers | Schema::Antigravity, _, Transport::Stdio) => format!(
            "{{{newline}{inner}\"command\": {exe},{newline}{inner}\"args\": [\"mcp\"],{newline}{inner}\"cwd\": {cwd}{newline}{indent}}}"
        ),
        (Schema::Antigravity, _, Transport::Http { url }) => {
            let url = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".to_string());
            format!("{{{newline}{inner}\"url\": {url}{newline}{indent}}}")
        }
        (Schema::McpServers, _, Transport::Http { url }) => {
            let url = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".to_string());
            format!(
                "{{{newline}{inner}\"type\": \"http\",{newline}{inner}\"url\": {url}{newline}{indent}}}"
            )
        }
    }
}

/// The keys `integrate` owns inside the sfoltire entry. Anything else the user
/// added there (`headers`, `env`, `environment`, `timeout`, ...) is left untouched.
fn entry_fields(
    exe: &str,
    exe_dir: &str,
    schema: Schema,
    opencode_v2: bool,
    transport: Transport<'_>,
) -> Vec<(&'static str, Value)> {
    let mcp = || Value::Array(vec![Value::String("mcp".to_string())]);
    match (schema, opencode_v2, transport) {
        (Schema::OpenCode, true, Transport::Stdio) => vec![
            ("type", Value::String("local".to_string())),
            (
                "command",
                Value::Array(vec![
                    Value::String(exe.to_string()),
                    Value::String("mcp".to_string()),
                ]),
            ),
            ("cwd", Value::String(exe_dir.to_string())),
            ("protocol", Value::String("legacy".to_string())),
        ],
        (Schema::OpenCode, true, Transport::Http { url }) => vec![
            ("type", Value::String("remote".to_string())),
            ("url", Value::String(url.to_string())),
            ("oauth", Value::Bool(false)),
            ("protocol", Value::String("legacy".to_string())),
        ],
        (Schema::OpenCode, false, Transport::Stdio) => vec![
            ("type", Value::String("local".to_string())),
            (
                "command",
                Value::Array(vec![
                    Value::String(exe.to_string()),
                    Value::String("mcp".to_string()),
                ]),
            ),
            ("cwd", Value::String(exe_dir.to_string())),
            ("enabled", Value::Bool(true)),
        ],
        (Schema::OpenCode, false, Transport::Http { url }) => vec![
            ("type", Value::String("remote".to_string())),
            ("url", Value::String(url.to_string())),
            ("enabled", Value::Bool(true)),
        ],
        (Schema::McpServers | Schema::Antigravity, _, Transport::Stdio) => vec![
            ("command", Value::String(exe.to_string())),
            ("args", mcp()),
            ("cwd", Value::String(exe_dir.to_string())),
        ],
        (Schema::Antigravity, _, Transport::Http { url }) => {
            vec![("url", Value::String(url.to_string()))]
        }
        (Schema::McpServers, _, Transport::Http { url }) => vec![
            ("type", Value::String("http".to_string())),
            ("url", Value::String(url.to_string())),
        ],
    }
}

fn is_obsolete_transport_member(
    schema: Schema,
    opencode_v2: bool,
    transport: Transport<'_>,
    key: &str,
    masked_value: &str,
) -> bool {
    match (schema, opencode_v2, transport) {
        (Schema::OpenCode, true, Transport::Stdio) => {
            matches!(key, "url" | "serverUrl" | "oauth" | "enabled")
        }
        (Schema::OpenCode, true, Transport::Http { .. }) => {
            matches!(key, "command" | "cwd" | "args" | "serverUrl" | "enabled")
        }
        (Schema::OpenCode, false, Transport::Stdio) => matches!(key, "url" | "serverUrl"),
        (Schema::OpenCode, false, Transport::Http { .. }) => {
            matches!(key, "command" | "cwd" | "args" | "serverUrl")
        }
        (Schema::McpServers | Schema::Antigravity, _, Transport::Stdio) => {
            if matches!(key, "url" | "serverUrl") {
                true
            } else if key == "type" {
                serde_json::from_str::<Value>(masked_value)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_ascii_lowercase))
                    .is_some_and(|s| {
                        matches!(s.as_str(), "http" | "streamable-http" | "sse" | "remote")
                    })
            } else {
                false
            }
        }
        (Schema::Antigravity, _, Transport::Http { .. }) => {
            matches!(key, "command" | "args" | "cwd" | "type" | "serverUrl")
        }
        (Schema::McpServers, _, Transport::Http { .. }) => {
            matches!(key, "command" | "args" | "cwd" | "serverUrl")
        }
    }
}

fn render_compact(value: &Value) -> String {
    match value {
        Value::Array(items) if !items.is_empty() => {
            let parts: Vec<String> = items.iter().map(render_compact).collect();
            format!("[{}]", parts.join(", "))
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn fresh_document(exe: &str, exe_dir: &str, schema: Schema, transport: Transport<'_>) -> String {
    if schema == Schema::OpenCode {
        let entry = render_entry(
            exe,
            exe_dir,
            schema,
            true,
            transport,
            EntryLayout {
                indent: "      ",
                unit: "  ",
                newline: "\n",
            },
        );
        return format!(
            "{{\n  \"$schema\": \"https://opencode.ai/config.json\",\n  \"mcp\": {{\n    \"servers\": {{\n      \"{MCP_NAME}\": {entry}\n    }}\n  }}\n}}\n"
        );
    }
    let entry = render_entry(
        exe,
        exe_dir,
        schema,
        false,
        transport,
        EntryLayout {
            indent: "    ",
            unit: "  ",
            newline: "\n",
        },
    );
    format!(
        "{{\n  \"{}\": {{\n    \"{}\": {entry}\n  }}\n}}\n",
        schema.parent_key(),
        MCP_NAME
    )
}

/// Append `fields` (already rendered) to the object.
///
/// The insertion point is always *before* the existing trivia (whitespace or
/// comments): right after the opening brace for an empty object, or right after
/// the last member's value otherwise. That keeps every original byte after the
/// insertion untouched, so `remove_mcp_json` can restore the file exactly. A
/// pre-existing trailing comma is left where it is: it ends up after the new
/// member, which is still a valid JSONC trailing comma.
fn append_fields(
    text: &str,
    object: &Object,
    fields: &[(&str, String)],
    member_indent: &str,
) -> Vec<Edit> {
    if fields.is_empty() {
        return Vec::new();
    }
    let newline = eol(text);
    let lines: Vec<String> = fields
        .iter()
        .map(|(key, rendered)| {
            let key = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string());
            format!("{member_indent}{key}: {rendered}")
        })
        .collect();
    let block = format!("{newline}{}", lines.join(&format!(",{newline}")));
    match object.members.last() {
        None => vec![(object.open + 1, object.open + 1, block)],
        Some(last) => vec![(last.value.end, last.value.end, format!(",{block}"))],
    }
}

/// Merge the sfoltire MCP entry (stdio transport) into an existing JSON document,
/// preserving every unrelated byte of the file.
pub fn merge_mcp_json(
    existing: Option<&str>,
    exe: &Path,
    schema: Schema,
) -> Result<String, String> {
    merge_mcp_json_with_transport(existing, exe, schema, Transport::Stdio)
}

/// Merge the sfoltire MCP entry with an explicit [`Transport`] into an existing
/// JSON/JSONC document, preserving comments, CRLF, and custom user keys while
/// cleanly removing obsolete transport keys when switching between stdio and HTTP.
pub fn merge_mcp_json_with_transport(
    existing: Option<&str>,
    exe: &Path,
    schema: Schema,
    transport: Transport<'_>,
) -> Result<String, String> {
    let exe_dir = exe
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".".to_string());
    let exe = exe.to_string_lossy().into_owned();
    let Some(text) = existing else {
        return Ok(fresh_document(&exe, &exe_dir, schema, transport));
    };
    if text.trim_start_matches('\u{feff}').trim().is_empty() {
        return Ok(fresh_document(&exe, &exe_dir, schema, transport));
    }
    let masked = mask_jsonc(text);
    serde_json::from_str::<Value>(&masked[bom_len(text)..])
        .map_err(|e| format!("invalid JSON: {e}"))?;
    let bytes = masked.as_bytes();
    let root_open = skip_ws(bytes, bom_len(text));
    if bytes.get(root_open) != Some(&b'{') {
        return Err("root JSON value is not an object".to_string());
    }
    let root = parse_object_at(bytes, root_open)?;
    let mut edits = Vec::new();

    match root.members.iter().find(|m| m.key == schema.parent_key()) {
        None => {
            let unit = object_unit(text, &root, None);
            let indent = members_indent(text, &root, &unit, None);
            let child_indent = format!("{indent}{unit}");
            let newline = eol(text);
            let container = if schema == Schema::OpenCode {
                let grand_indent = format!("{child_indent}{unit}");
                let entry = render_entry(
                    &exe,
                    &exe_dir,
                    schema,
                    true,
                    transport,
                    EntryLayout {
                        indent: &grand_indent,
                        unit: &unit,
                        newline,
                    },
                );
                format!(
                    "{{{newline}{child_indent}\"servers\": {{{newline}{grand_indent}\"{MCP_NAME}\": {entry}{newline}{child_indent}}}{newline}{indent}}}"
                )
            } else {
                let entry = render_entry(
                    &exe,
                    &exe_dir,
                    schema,
                    false,
                    transport,
                    EntryLayout {
                        indent: &child_indent,
                        unit: &unit,
                        newline,
                    },
                );
                format!("{{{newline}{child_indent}\"{MCP_NAME}\": {entry}{newline}{indent}}}")
            };
            edits.extend(append_fields(
                text,
                &root,
                &[(schema.parent_key(), container)],
                &indent,
            ));
        }
        Some(parent) => {
            if bytes.get(parent.value.start) != Some(&b'{') {
                return Err(format!(
                    "\"{}\" exists but is not a JSON object; refusing to overwrite it",
                    schema.parent_key()
                ));
            }
            let parent_obj = parse_object_at(bytes, parent.value.start)?;
            let opencode_v2 = schema == Schema::OpenCode && !opencode_mcp_is_legacy_v1(&parent_obj);

            if opencode_v2 && !parent_obj.members.iter().any(|m| m.key == "servers") {
                let unit = object_unit(text, &parent_obj, Some(parent.key_start));
                let indent = members_indent(text, &parent_obj, &unit, Some(parent.key_start));
                let child_indent = format!("{indent}{unit}");
                let newline = eol(text);
                let entry = render_entry(
                    &exe,
                    &exe_dir,
                    schema,
                    true,
                    transport,
                    EntryLayout {
                        indent: &child_indent,
                        unit: &unit,
                        newline,
                    },
                );
                let servers_block =
                    format!("{{{newline}{child_indent}\"{MCP_NAME}\": {entry}{newline}{indent}}}");
                edits.extend(append_fields(
                    text,
                    &parent_obj,
                    &[("servers", servers_block)],
                    &indent,
                ));
                return Ok(apply_edits(text, edits));
            }

            let (container, container_owner_key) = if opencode_v2 {
                let servers_member = parent_obj
                    .members
                    .iter()
                    .find(|m| m.key == "servers")
                    .ok_or_else(|| "mcp.servers missing during merge".to_string())?;
                if bytes.get(servers_member.value.start) != Some(&b'{') {
                    return Err(
                        "\"mcp.servers\" exists but is not a JSON object; refusing to overwrite it"
                            .to_string(),
                    );
                }
                (
                    parse_object_at(bytes, servers_member.value.start)?,
                    Some(servers_member.key_start),
                )
            } else {
                (parent_obj, Some(parent.key_start))
            };

            let unit = object_unit(text, &container, container_owner_key);
            let indent = members_indent(text, &container, &unit, container_owner_key);
            match container.members.iter().find(|m| m.key == MCP_NAME) {
                None => {
                    let entry = render_entry(
                        &exe,
                        &exe_dir,
                        schema,
                        opencode_v2,
                        transport,
                        EntryLayout {
                            indent: &indent,
                            unit: &unit,
                            newline: eol(text),
                        },
                    );
                    edits.extend(append_fields(
                        text,
                        &container,
                        &[(MCP_NAME, entry)],
                        &indent,
                    ));
                }
                Some(entry) if bytes.get(entry.value.start) != Some(&b'{') => {
                    // Not an object: nothing worth preserving inside.
                    let entry_indent = line_indent(text, entry.key_start);
                    let rendered = render_entry(
                        &exe,
                        &exe_dir,
                        schema,
                        opencode_v2,
                        transport,
                        EntryLayout {
                            indent: &entry_indent,
                            unit: "  ",
                            newline: eol(text),
                        },
                    );
                    edits.push((entry.value.start, entry.value.end, rendered));
                }
                Some(_) => {
                    // Two-pass surgical edit: remove obsolete transport keys one
                    // by one (so removal spans never overlap and JSONC comments
                    // survive), then update/append owned transport fields.
                    let mut working = text.to_string();
                    loop {
                        let cur_masked = mask_jsonc(&working);
                        let cur_bytes = cur_masked.as_bytes();
                        let cur_root_open = skip_ws(cur_bytes, bom_len(&working));
                        let cur_root = parse_object_at(cur_bytes, cur_root_open)?;
                        let cur_parent = cur_root
                            .members
                            .iter()
                            .find(|m| m.key == schema.parent_key())
                            .ok_or_else(|| "parent key missing during merge".to_string())?;
                        let cur_parent_obj = parse_object_at(cur_bytes, cur_parent.value.start)?;
                        let cur_container = if opencode_v2 {
                            let cur_servers = cur_parent_obj
                                .members
                                .iter()
                                .find(|m| m.key == "servers")
                                .ok_or_else(|| "mcp.servers missing during merge".to_string())?;
                            parse_object_at(cur_bytes, cur_servers.value.start)?
                        } else {
                            cur_parent_obj
                        };
                        let cur_entry = cur_container
                            .members
                            .iter()
                            .find(|m| m.key == MCP_NAME)
                            .ok_or_else(|| "sfoltire entry missing during merge".to_string())?;
                        let current = parse_object_at(cur_bytes, cur_entry.value.start)?;
                        let obsolete_idx = current.members.iter().position(|m| {
                            is_obsolete_transport_member(
                                schema,
                                opencode_v2,
                                transport,
                                &m.key,
                                &cur_masked[m.value.start..m.value.end],
                            )
                        });
                        if let Some(idx) = obsolete_idx {
                            let rm = removal_edits(&working, &current, idx);
                            working = apply_edits(&working, rm);
                        } else {
                            let inner_unit =
                                object_unit(&working, &current, Some(cur_entry.key_start));
                            let inner_indent = members_indent(
                                &working,
                                &current,
                                &inner_unit,
                                Some(cur_entry.key_start),
                            );
                            let mut inner_edits = Vec::new();
                            let mut missing: Vec<(&str, String)> = Vec::new();
                            for (name, value) in
                                entry_fields(&exe, &exe_dir, schema, opencode_v2, transport)
                            {
                                match current.members.iter().find(|m| m.key == name) {
                                    Some(found) => {
                                        let same = serde_json::from_str::<Value>(
                                            &cur_masked[found.value.start..found.value.end],
                                        )
                                        .is_ok_and(|existing| existing == value);
                                        if !same {
                                            let rendered = render_compact(&value);
                                            inner_edits.push((
                                                found.value.start,
                                                found.value.end,
                                                rendered,
                                            ));
                                        }
                                    }
                                    None => {
                                        let rendered = render_compact(&value);
                                        missing.push((name, rendered));
                                    }
                                }
                            }
                            inner_edits.extend(append_fields(
                                &working,
                                &current,
                                &missing,
                                &inner_indent,
                            ));
                            return Ok(apply_edits(&working, inner_edits));
                        }
                    }
                }
            }
        }
    }
    Ok(apply_edits(text, edits))
}

/// True when the trivia between two members contains a JSONC comment.
///
/// A literal `//` or `/*` inside a string is not a comment; skipping strings
/// keeps this correct even if the function is reused on a wider span.
fn trivia_has_comment(text: &str, from: usize, to: usize) -> bool {
    let bytes = text.as_bytes();
    let mut index = from;
    while index < to {
        match bytes[index] {
            b'"' => {
                index += 1;
                while index < to {
                    match bytes[index] {
                        b'\\' => index += 2,
                        b'"' => {
                            index += 1;
                            break;
                        }
                        _ => index += 1,
                    }
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => return true,
            b'/' if bytes.get(index + 1) == Some(&b'*') => return true,
            _ => index += 1,
        }
    }
    false
}

/// First comma in `[from, to)` that is not inside a comment. The range is
/// trivia between two values/members, so there are no strings to skip.
fn find_trivia_comma(text: &str, from: usize, to: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut index = from;
    while index < to {
        match bytes[index] {
            b',' => return Some(index),
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                index += 2;
                while index < to && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                index += 2;
                while index + 1 < to && !(bytes[index] == b'*' && bytes[index + 1] == b'/') {
                    index += 1;
                }
                index = (index + 2).min(to);
            }
            _ => index += 1,
        }
    }
    None
}

/// Edits that remove one member while keeping every comment the user wrote.
/// Without comments the whole separator span is removed, which restores the
/// pre-merge bytes exactly. With comments the comma and the member are removed
/// separately so the comments survive.
fn removal_edits(text: &str, container: &Object, index: usize) -> Vec<Edit> {
    let target = &container.members[index];
    if index > 0 {
        let previous = &container.members[index - 1];
        if !trivia_has_comment(text, previous.value.end, target.key_start) {
            return vec![(previous.value.end, target.value.end, String::new())];
        }
        let mut edits = vec![(target.key_start, target.value.end, String::new())];
        if let Some(comma) = find_trivia_comma(text, previous.value.end, target.key_start) {
            edits.push((comma, comma + 1, String::new()));
        }
        return edits;
    }
    if container.members.len() > 1 {
        let next = &container.members[1];
        if !trivia_has_comment(text, target.value.end, next.key_start) {
            return vec![(target.key_start, next.key_start, String::new())];
        }
        let mut edits = vec![(target.key_start, target.value.end, String::new())];
        if let Some(comma) = find_trivia_comma(text, target.value.end, next.key_start) {
            edits.push((comma, comma + 1, String::new()));
        }
        return edits;
    }
    let mut edits = vec![(
        if trivia_has_comment(text, container.open + 1, target.key_start) {
            target.key_start
        } else {
            // No comment belongs to the empty container's trivia: remove the
            // whole inserted block so the object goes back to `{}` / `{ }`.
            container.open + 1
        },
        target.value.end,
        String::new(),
    )];
    if let Some(comma) = find_trivia_comma(text, target.value.end, container.close) {
        edits.push((comma, comma + 1, String::new()));
    }
    edits
}

/// Remove only the sfoltire MCP entry. Returns `None` when nothing changed.
/// The rest of the file is left byte-for-byte as it was.
pub fn remove_mcp_json(existing: &str, schema: Schema) -> Result<Option<String>, String> {
    let mut working = existing.to_string();
    let mut changed = false;
    loop {
        let masked = mask_jsonc(&working);
        serde_json::from_str::<Value>(&masked[bom_len(&working)..])
            .map_err(|e| format!("invalid JSON: {e}"))?;
        let bytes = masked.as_bytes();
        let root_open = skip_ws(bytes, bom_len(&working));
        if bytes.get(root_open) != Some(&b'{') {
            return Err("root JSON value is not an object".to_string());
        }
        let root = parse_object_at(bytes, root_open)?;
        let Some(parent_index) = root
            .members
            .iter()
            .position(|m| m.key == schema.parent_key())
        else {
            break;
        };
        let parent = &root.members[parent_index];
        if bytes.get(parent.value.start) != Some(&b'{') {
            break;
        }
        let container = parse_object_at(bytes, parent.value.start)?;
        // OpenCode V2 stores servers under `mcp.servers.<name>`; check there first,
        // then also clean any legacy V1 `mcp.<name>` entry.
        if schema == Schema::OpenCode {
            if let Some(servers_member) = container.members.iter().find(|m| m.key == "servers") {
                if bytes.get(servers_member.value.start) == Some(&b'{') {
                    let servers_obj = parse_object_at(bytes, servers_member.value.start)?;
                    if let Some(entry_index) =
                        servers_obj.members.iter().position(|m| m.key == MCP_NAME)
                    {
                        let edit = removal_edits(&working, &servers_obj, entry_index);
                        working = apply_edits(&working, edit);
                        changed = true;
                        continue;
                    }
                }
            }
        }
        let Some(entry_index) = container.members.iter().position(|m| m.key == MCP_NAME) else {
            break;
        };
        let edit = removal_edits(&working, &container, entry_index);
        working = apply_edits(&working, edit);
        changed = true;
    }
    Ok(changed.then_some(working))
}

// ── file operations (tested in temp dirs) ─────────────────────────────────

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".bak");
    PathBuf::from(name)
}

fn read_optional(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

/// Write `contents`: back up any previous file first and skip the write (and
/// the backup) when the content is already identical.
///
/// An existing `<file>.bak` is never overwritten: the first backup keeps the
/// pre-sfoltire state even after a later `--uninstall`.
fn write_with_backup(path: &Path, contents: &str) -> Result<ApplyOutcome, String> {
    let existed = path.is_file();
    if let Some(previous) = read_optional(path)? {
        if previous == contents {
            return Ok(ApplyOutcome::Unchanged);
        }
        let backup = backup_path(path);
        if !backup.exists() {
            fs::copy(path, &backup).map_err(|e| format!("backup {}: {e}", backup.display()))?;
        }
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    }
    fs::write(path, contents).map_err(|e| format!("write {}: {e}", path.display()))?;
    Ok(if existed {
        ApplyOutcome::Updated
    } else {
        ApplyOutcome::Created
    })
}

/// Add or refresh the sfoltire MCP entry (stdio transport) in one JSON file.
pub fn apply_json_file(
    path: &Path,
    exe: &Path,
    schema: Schema,
    dry_run: bool,
) -> Result<ApplyOutcome, String> {
    apply_json_file_with_transport(path, exe, schema, Transport::Stdio, dry_run)
}

/// Add or refresh the sfoltire MCP entry with an explicit [`Transport`] in one JSON file.
pub fn apply_json_file_with_transport(
    path: &Path,
    exe: &Path,
    schema: Schema,
    transport: Transport<'_>,
    dry_run: bool,
) -> Result<ApplyOutcome, String> {
    let existing = read_optional(path)?;
    let merged = merge_mcp_json_with_transport(existing.as_deref(), exe, schema, transport)?;
    if existing.as_deref() == Some(merged.as_str()) {
        return Ok(ApplyOutcome::Unchanged);
    }
    if dry_run {
        return Ok(ApplyOutcome::Preview);
    }
    write_with_backup(path, &merged)
}

/// Remove the sfoltire MCP entry from one JSON file.
pub fn remove_json_file(
    path: &Path,
    schema: Schema,
    dry_run: bool,
) -> Result<ApplyOutcome, String> {
    let Some(existing) = read_optional(path)? else {
        return Ok(ApplyOutcome::Missing);
    };
    let Some(updated) = remove_mcp_json(&existing, schema)? else {
        return Ok(ApplyOutcome::Unchanged);
    };
    if dry_run {
        return Ok(ApplyOutcome::Preview);
    }
    match write_with_backup(path, &updated)? {
        ApplyOutcome::Updated => Ok(ApplyOutcome::Removed),
        other => Ok(other),
    }
}

/// Install the Agent Skill file.
pub fn apply_skill_file(path: &Path, dry_run: bool) -> Result<ApplyOutcome, String> {
    if path.is_file() && fs::read_to_string(path).is_ok_and(|text| text == SKILL_MD) {
        return Ok(ApplyOutcome::Unchanged);
    }
    if dry_run {
        return Ok(ApplyOutcome::Preview);
    }
    write_with_backup(path, SKILL_MD)
}

/// Remove the Agent Skill file (with a `.bak` copy) and prune empty parents.
pub fn remove_skill_file(path: &Path, home: &Path, dry_run: bool) -> Result<ApplyOutcome, String> {
    if !path.is_file() {
        return Ok(ApplyOutcome::Missing);
    }
    if dry_run {
        return Ok(ApplyOutcome::Preview);
    }
    let backup = backup_path(path);
    if !backup.exists() {
        fs::copy(path, &backup).map_err(|e| format!("backup {}: {e}", backup.display()))?;
    }
    fs::remove_file(path).map_err(|e| format!("remove {}: {e}", path.display()))?;
    let mut dir = path.parent();
    while let Some(current) = dir {
        if current == home || fs::remove_dir(current).is_err() {
            break;
        }
        dir = current.parent();
    }
    Ok(ApplyOutcome::Removed)
}

// ── CLI ───────────────────────────────────────────────────────────────────

fn report(harness: Harness, path: &Path, outcome: ApplyOutcome) {
    let label = match outcome {
        ApplyOutcome::Created => "created",
        ApplyOutcome::Updated => "updated",
        ApplyOutcome::Unchanged => "unchanged",
        ApplyOutcome::Removed => "removed",
        ApplyOutcome::Missing => "not present",
        ApplyOutcome::Preview => "would change",
    };
    println!("  {:<12} {:<12} {}", harness.id(), label, path.display());
    if matches!(outcome, ApplyOutcome::Updated | ApplyOutcome::Removed) {
        println!(
            "  {:<12} {:<12} {}",
            "",
            "backup",
            backup_path(path).display()
        );
    }
}

fn select_interactive(detected: &[Detected]) -> Vec<Harness> {
    if detected.is_empty() {
        return Vec::new();
    }
    println!();
    println!("Select harnesses to connect (comma-separated numbers, empty = all, q = cancel):");
    for (i, item) in detected.iter().enumerate() {
        println!(
            "  [{}] {:<22} {}",
            i + 1,
            item.harness.label(),
            item.target.display()
        );
    }
    print!("selection: ");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line).is_err() {
        return Vec::new();
    }
    let line = line.trim();
    if line.eq_ignore_ascii_case("q") {
        return Vec::new();
    }
    if line.is_empty() {
        return detected.iter().map(|item| item.harness).collect();
    }
    let mut picked = Vec::new();
    for token in line.split([',', ' ']).filter(|t| !t.is_empty()) {
        match token.parse::<usize>() {
            Ok(number) => {
                if let Some(item) = number.checked_sub(1).and_then(|i| detected.get(i)) {
                    if !picked.contains(&item.harness) {
                        picked.push(item.harness);
                    }
                } else {
                    println!("  ignoring {token:?}: no such entry");
                }
            }
            Err(_) => println!("  ignoring {token:?}: expected a number"),
        }
    }
    picked
}

fn print_pi_snippet(ctx: &IntegrateContext, project: Option<&str>) {
    println!(
        "    # Pi provider (pi config or {}):",
        ctx.pi_agent_dir().display()
    );
    println!("    base_url: {}", ctx.openai_base_url(project));
    println!("    api_key: local");
    println!("    # model: <the model your upstream serves>");
    println!("    # no MCP adapter? use the CLI fallback:");
    println!("    #   sfoltire query \"text\" --project <name>");
}

fn print_gentle_shell_snippet(ctx: &IntegrateContext, project: Option<&str>) {
    println!(
        "    # Gentle Shell provider ({}):",
        ctx.gentle_shell_agent_dir().display()
    );
    println!("    base_url: {}", ctx.openai_base_url(project));
    println!("    api_key: local");
}

fn print_claude_snippet(ctx: &IntegrateContext, project: Option<&str>) {
    println!("    # Optional: route Claude Code through sfoltire's Anthropic /v1/messages proxy:");
    println!(
        "    #   ANTHROPIC_BASE_URL={}",
        ctx.anthropic_base_url(project)
    );
}

/// Copy-ready OpenCode V2 provider block. A *separate* provider is required:
/// overriding the built-in `ollama` provider's `baseURL` makes OpenCode derive
/// `/api/tags` discovery from the sfoltire proxy, which answers with
/// `UnsupportedPackageError`.
fn print_opencode_provider_snippet(ctx: &IntegrateContext, project: Option<&str>) {
    let base_url = ctx.openai_base_url(project);
    println!("    # OpenCode V2: add a SEPARATE provider (keep the native ollama one untouched);");
    println!(
        "    # merge this into ~/.config/opencode/opencode.json (or a project opencode.json):"
    );
    println!("    {{");
    println!("      \"$schema\": \"https://opencode.ai/config.json\",");
    println!("      \"providers\": {{");
    println!("        \"sfoltire\": {{");
    println!("          \"name\": \"sfoltire\",");
    println!("          \"package\": \"@opencode/ai/providers/openai-compatible\",");
    println!("          \"settings\": {{ \"baseURL\": \"{base_url}\" }},");
    println!("          \"discovery\": {{ \"format\": \"openai\" }},");
    println!("          \"models\": {{ \"<model-id>\": {{}} }}");
    println!("        }}");
    println!("      }}");
    println!("    }}");
    println!("    # 1) Do NOT change the native `ollama` provider's baseURL: `/api/tags`");
    println!("    #    discovery is derived from it and fails with UnsupportedPackageError.");
    println!("    # 2) Existing OpenCode sessions keep their original provider until you");
    println!("    #    switch with /models (or restart and pick sfoltire/<model-id>).");
}

fn print_hermes_snippet(ctx: &IntegrateContext, transport: Transport<'_>, project: Option<&str>) {
    let exe = ctx.exe.to_string_lossy();
    let quoted = serde_json::to_string(exe.as_ref()).unwrap_or_else(|_| "\"sfoltire\"".to_string());
    println!(
        "    # merge into {} (sfoltire never rewrites this file):",
        ctx.hermes_config().display()
    );
    println!("    mcp_servers:");
    println!("      sfoltire:");
    match transport {
        Transport::Stdio => {
            println!("        command: {quoted}");
            println!("        args: [\"mcp\"]");
        }
        Transport::Http { url } => {
            let quoted_url = serde_json::to_string(url).unwrap_or_else(|_| "\"\"".to_string());
            println!("        url: {quoted_url}");
        }
    }
    println!("    # route Hermes through sfoltire's OpenAI-compatible proxy:");
    println!("    base_url: {}", ctx.openai_base_url(project));
    println!("    # raise or disable Hermes' internal compaction so it does not");
    println!("    # fight sfoltire's ReFold over the same context:");
    println!("    compaction:");
    println!("      enabled: false");
}

fn json_action(
    harness: Harness,
    path: PathBuf,
    schema: Schema,
    exe: &Path,
    transport: Transport<'_>,
    dry_run: bool,
    uninstall: bool,
) -> Result<(), String> {
    let outcome = if uninstall {
        remove_json_file(&path, schema, dry_run)?
    } else {
        apply_json_file_with_transport(&path, exe, schema, transport, dry_run)?
    };
    report(harness, &path, outcome);
    Ok(())
}

fn apply_skill(
    ctx: &IntegrateContext,
    dry_run: bool,
    uninstall: bool,
    done: &mut bool,
) -> Result<(), String> {
    if *done {
        return Ok(());
    }
    *done = true;
    let path = ctx.skill_path();
    let outcome = if uninstall {
        remove_skill_file(&path, &ctx.home, dry_run)?
    } else {
        apply_skill_file(&path, dry_run)?
    };
    report(Harness::Skill, &path, outcome);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn apply_one(
    ctx: &IntegrateContext,
    harness: Harness,
    transport: Transport<'_>,
    project: Option<&str>,
    dry_run: bool,
    uninstall: bool,
    no_skill: bool,
    skill_done: &mut bool,
) -> Result<(), String> {
    // OpenCode, Pi and Gentle Shell consume the portable Agent Skill, so
    // selecting them installs it in the same run (opt out with --no-skill).
    let bundles_skill = matches!(
        harness,
        Harness::Skill | Harness::OpenCode | Harness::Pi | Harness::GentleShell
    );
    if bundles_skill && !(no_skill && harness != Harness::Skill) {
        apply_skill(ctx, dry_run, uninstall, skill_done)?;
    }
    match harness {
        Harness::Skill => {}
        Harness::Pi => {
            if !uninstall {
                print_pi_snippet(ctx, project);
            }
        }
        Harness::GentleShell => {
            json_action(
                harness,
                ctx.gentle_shell_config(),
                Schema::McpServers,
                &ctx.exe,
                transport,
                dry_run,
                uninstall,
            )?;
            if !uninstall {
                print_gentle_shell_snippet(ctx, project);
            }
        }
        Harness::OpenCode => {
            json_action(
                harness,
                ctx.opencode_config(),
                Schema::OpenCode,
                &ctx.exe,
                transport,
                dry_run,
                uninstall,
            )?;
            if !uninstall {
                print_opencode_provider_snippet(ctx, project);
            }
        }
        Harness::Claude => {
            json_action(
                harness,
                ctx.claude_config(),
                Schema::McpServers,
                &ctx.exe,
                transport,
                dry_run,
                uninstall,
            )?;
            if !uninstall {
                print_claude_snippet(ctx, project);
            }
        }
        Harness::Antigravity => json_action(
            harness,
            ctx.antigravity_config(),
            Schema::Antigravity,
            &ctx.exe,
            transport,
            dry_run,
            uninstall,
        )?,
        Harness::Cursor => json_action(
            harness,
            ctx.cursor_config(),
            Schema::McpServers,
            &ctx.exe,
            transport,
            dry_run,
            uninstall,
        )?,
        Harness::LmStudio => json_action(
            harness,
            ctx.lmstudio_config(),
            Schema::McpServers,
            &ctx.exe,
            transport,
            dry_run,
            uninstall,
        )?,
        Harness::MinAgent => json_action(
            harness,
            ctx.minagent_config(),
            Schema::McpServers,
            &ctx.exe,
            transport,
            dry_run,
            uninstall,
        )?,
        Harness::Hermes => {
            if uninstall {
                println!(
                    "  hermes       nothing to remove  {} is never modified",
                    ctx.hermes_config().display()
                );
            } else {
                println!(
                    "  hermes       print only       {}",
                    ctx.hermes_config().display()
                );
                print_hermes_snippet(ctx, transport, project);
            }
        }
    }
    Ok(())
}

/// Entry point for `sfoltire integrate`. Returns a process exit code.
pub fn run(
    all: bool,
    dry_run: bool,
    uninstall: bool,
    no_skill: bool,
    harness: Option<&str>,
    http: bool,
    project: Option<&str>,
) -> i32 {
    let project = match project {
        Some(raw) => match crate::proxy::server::validate_project_slug(raw) {
            Ok(slug) => Some(slug),
            Err(e) => {
                eprintln!("sfoltire integrate: invalid --project {raw:?}: {e}");
                return 2;
            }
        },
        None => None,
    };
    let Some(ctx) = IntegrateContext::from_env() else {
        eprintln!("sfoltire integrate: cannot locate the home directory (HOME / USERPROFILE)");
        return 1;
    };
    let mcp_http_url = ctx.mcp_http_url(project);
    let transport = if http {
        Transport::Http { url: &mcp_http_url }
    } else {
        Transport::Stdio
    };
    let detected = detect(&ctx);

    println!(
        "sfoltire integrate{}{}",
        if dry_run { " (dry run)" } else { "" },
        if uninstall { " (uninstall)" } else { "" }
    );
    println!("  home:     {}", ctx.home.display());
    println!("  binary:   {}", ctx.exe.display());
    println!("  gateway:  {}", ctx.gateway_origin);
    if http {
        println!("  mcp:      {mcp_http_url} (Streamable HTTP)");
    }
    if detected.is_empty() {
        println!("  detected: nothing (use --harness <name> to target one explicitly)");
    } else {
        println!("  detected:");
        for (i, item) in detected.iter().enumerate() {
            println!("    [{}] {:<12} {}", i + 1, item.harness.id(), item.detail);
        }
    }

    let selected: Vec<Harness> = if let Some(name) = harness {
        match Harness::from_id(name) {
            Some(harness) => {
                if !detected.iter().any(|item| item.harness == harness) {
                    println!("  note: {name} was not detected; its config is written anyway");
                }
                vec![harness]
            }
            None => {
                eprintln!(
                    "unknown harness {name:?}; expected one of: {}",
                    Harness::ALL
                        .iter()
                        .map(|h| h.id())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                return 2;
            }
        }
    } else if all {
        detected.iter().map(|item| item.harness).collect()
    } else if std::io::stdin().is_terminal() {
        select_interactive(&detected)
    } else {
        println!("  non-interactive stdin: pass --all or --harness <name> to apply.");
        println!(
            "  harness ids: {}",
            Harness::ALL
                .iter()
                .map(|h| h.id())
                .collect::<Vec<_>>()
                .join(", ")
        );
        return 0;
    };

    if selected.is_empty() {
        println!("nothing selected; no files changed");
        return 0;
    }

    let mut failures = 0;
    let mut skill_done = false;
    for harness in selected {
        if let Err(e) = apply_one(
            &ctx,
            harness,
            transport,
            project,
            dry_run,
            uninstall,
            no_skill,
            &mut skill_done,
        ) {
            eprintln!("  {:<12} error: {e}", harness.id());
            failures += 1;
        }
    }

    if dry_run {
        println!("dry run: no files were written");
    } else if failures == 0 {
        println!("done");
    }
    i32::from(failures > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sfoltire-integrate-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn exe() -> PathBuf {
        PathBuf::from("C:/Tools/sfoltire/bin/sfoltire.exe")
    }

    #[test]
    fn opencode_merge_preserves_unrelated_keys() {
        let existing = r#"{
            "theme": "dark",
            "provider": { "local": { "baseURL": "http://127.0.0.1:8080/v1" } },
            "mcp": { "other": { "type": "local", "command": ["other"] } }
        }"#;
        let merged = merge_mcp_json(Some(existing), &exe(), Schema::OpenCode).unwrap();
        let value: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(value["theme"], "dark");
        assert_eq!(
            value["provider"]["local"]["baseURL"],
            "http://127.0.0.1:8080/v1"
        );
        assert_eq!(value["mcp"]["other"]["command"][0], "other");
        let entry = &value["mcp"]["sfoltire"];
        assert_eq!(entry["type"], "local");
        assert_eq!(entry["enabled"], true);
        assert_eq!(entry["command"][1], "mcp");
        assert!(entry.get("args").is_none());
        assert_eq!(
            entry["cwd"],
            Value::String(exe().parent().unwrap().to_string_lossy().into_owned())
        );
        assert_eq!(
            entry["command"][0],
            Value::String(exe().to_string_lossy().into_owned())
        );
    }

    #[test]
    fn claude_merge_uses_mcp_servers() {
        let merged =
            merge_mcp_json(Some(r#"{"numStartups": 7}"#), &exe(), Schema::McpServers).unwrap();
        let value: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(value["numStartups"], 7);
        assert_eq!(value["mcpServers"]["sfoltire"]["args"][0], "mcp");
        assert_eq!(
            value["mcpServers"]["sfoltire"]["command"],
            Value::String(exe().to_string_lossy().into_owned())
        );
    }

    #[test]
    fn merge_refuses_to_clobber_a_non_object_parent() {
        let err = merge_mcp_json(
            Some(r#"{"mcp": ["not", "an", "object"]}"#),
            &exe(),
            Schema::OpenCode,
        )
        .unwrap_err();
        assert!(err.contains("refusing to overwrite"), "{err}");
    }

    #[test]
    fn backup_is_created_before_overwrite() {
        let dir = temp_dir("backup");
        let path = dir.join("mcp.json");
        let original = r#"{"mcpServers":{"other":{"command":"other"}}}"#;
        fs::write(&path, original).unwrap();

        let outcome = apply_json_file(&path, &exe(), Schema::McpServers, false).unwrap();
        assert_eq!(outcome, ApplyOutcome::Updated);
        let backup = PathBuf::from(format!("{}.bak", path.display()));
        assert_eq!(fs::read_to_string(&backup).unwrap(), original);

        let value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(value["mcpServers"]["sfoltire"].is_object());
        assert!(value["mcpServers"]["other"].is_object());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn running_twice_is_idempotent() {
        let dir = temp_dir("idempotent");
        let path = dir.join("opencode.json");
        fs::write(&path, r#"{"mcp":{"other":{"type":"local"}}}"#).unwrap();

        assert_eq!(
            apply_json_file(&path, &exe(), Schema::OpenCode, false).unwrap(),
            ApplyOutcome::Updated
        );
        let backup = PathBuf::from(format!("{}.bak", path.display()));
        let first_backup = fs::read_to_string(&backup).unwrap();
        let first = fs::read_to_string(&path).unwrap();

        assert_eq!(
            apply_json_file(&path, &exe(), Schema::OpenCode, false).unwrap(),
            ApplyOutcome::Unchanged
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), first);
        // The original backup is untouched by the no-op second run.
        assert_eq!(fs::read_to_string(&backup).unwrap(), first_backup);

        let value: Value = serde_json::from_str(&first).unwrap();
        assert_eq!(value["mcp"].as_object().unwrap().len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dry_run_writes_nothing() {
        let dir = temp_dir("dryrun");
        let path = dir.join("mcp.json");
        fs::write(&path, r#"{"mcpServers":{}}"#).unwrap();

        assert_eq!(
            apply_json_file(&path, &exe(), Schema::McpServers, true).unwrap(),
            ApplyOutcome::Preview
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), r#"{"mcpServers":{}}"#);
        assert!(!PathBuf::from(format!("{}.bak", path.display())).exists());

        assert_eq!(
            apply_skill_file(&dir.join("SKILL.md"), true).unwrap(),
            ApplyOutcome::Preview
        );
        assert!(!dir.join("SKILL.md").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn crlf_documents_keep_their_line_endings() {
        let existing =
            "{\r\n  \"mcp\": {\r\n    \"other\": { \"type\": \"local\" }\r\n  }\r\n}\r\n";
        let merged = merge_mcp_json(Some(existing), &exe(), Schema::OpenCode).unwrap();
        assert!(
            !merged.replace("\r\n", "").contains('\n'),
            "inserted lines must use CRLF: {merged:?}"
        );
        let value: Value = serde_json::from_str(&merged).unwrap();
        assert!(value["mcp"]["sfoltire"].is_object());
        let restored = remove_mcp_json(&merged, Schema::OpenCode).unwrap().unwrap();
        assert_eq!(restored, existing);
    }

    #[cfg(unix)]
    #[test]
    fn writing_through_a_symlink_keeps_the_symlink() {
        use std::os::unix::fs::symlink;

        let dir = temp_dir("symlink");
        let target = dir.join("mcp_config.json");
        let link = dir.join("link.json");
        fs::write(&target, "{\"mcpServers\":{}}").unwrap();
        symlink(&target, &link).unwrap();

        assert_eq!(
            apply_json_file(&link, &exe(), Schema::McpServers, false).unwrap(),
            ApplyOutcome::Updated
        );
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the write must update the target, not replace the symlink"
        );
        assert!(fs::read_to_string(&target)
            .unwrap()
            .contains("\"sfoltire\""));
        assert_eq!(
            fs::read_to_string(dir.join("link.json.bak")).unwrap(),
            "{\"mcpServers\":{}}"
        );

        assert_eq!(
            remove_json_file(&link, Schema::McpServers, false).unwrap(),
            ApplyOutcome::Removed
        );
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!fs::read_to_string(&target)
            .unwrap()
            .contains("\"sfoltire\""));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dry_run_reports_an_up_to_date_entry_as_unchanged() {
        let dir = temp_dir("dryrun-noop");
        let path = dir.join("mcp.json");
        apply_json_file(&path, &exe(), Schema::McpServers, false).unwrap();
        assert_eq!(
            apply_json_file(&path, &exe(), Schema::McpServers, true).unwrap(),
            ApplyOutcome::Unchanged
        );
        let skill = dir.join("SKILL.md");
        apply_skill_file(&skill, false).unwrap();
        assert_eq!(
            apply_skill_file(&skill, true).unwrap(),
            ApplyOutcome::Unchanged
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn uninstall_keeps_the_original_backup() {
        let dir = temp_dir("backup-original");
        let path = dir.join("mcp.json");
        let original = r#"{"mcpServers":{"other":{"command":"other"}}}"#;
        fs::write(&path, original).unwrap();
        apply_json_file(&path, &exe(), Schema::McpServers, false).unwrap();
        remove_json_file(&path, Schema::McpServers, false).unwrap();
        let backup = PathBuf::from(format!("{}.bak", path.display()));
        assert_eq!(fs::read_to_string(&backup).unwrap(), original);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn uninstall_removes_only_the_sfoltire_entry() {
        let dir = temp_dir("uninstall");
        let path = dir.join("mcp.json");
        fs::write(
            &path,
            r#"{
                "theme": "dark",
                "mcpServers": {
                    "sfoltire": { "command": "sfoltire", "args": ["mcp"] },
                    "other": { "command": "other" }
                }
            }"#,
        )
        .unwrap();

        assert_eq!(
            remove_json_file(&path, Schema::McpServers, false).unwrap(),
            ApplyOutcome::Removed
        );
        let value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(value["theme"], "dark");
        assert!(value["mcpServers"].get("sfoltire").is_none());
        assert!(value["mcpServers"]["other"].is_object());

        // Nothing left to remove: the second run is a no-op.
        assert_eq!(
            remove_json_file(&path, Schema::McpServers, false).unwrap(),
            ApplyOutcome::Unchanged
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn jsonc_comments_and_trailing_commas_are_stripped() {
        let source = r#"{
            // line comment
            "url": "http://127.0.0.1:8083/v1",
            /* block
               comment */
            "list": [1, 2, 3,],
        }"#;
        let cleaned = strip_jsonc(source);
        let value: Value = serde_json::from_str(&cleaned).unwrap();
        assert_eq!(value["url"], "http://127.0.0.1:8083/v1");
        assert_eq!(value["list"], json!([1, 2, 3]));
    }

    #[test]
    fn trailing_comma_before_a_comment_is_removed() {
        let source = "{\n  \"a\": 1, // first\n  \"b\": [2, 3,], /* list */\n}";
        let cleaned = strip_jsonc(source);
        let value: Value = serde_json::from_str(&cleaned).unwrap();
        assert_eq!(value["a"], 1);
        assert_eq!(value["b"], json!([2, 3]));
    }

    #[test]
    fn merge_keeps_the_fields_the_user_added_to_the_entry() {
        let existing = r#"{
  "mcp": {
    "sfoltire": {
      "type": "local",
      "command": ["/old/sfoltire", "mcp"],
      "enabled": false,
      "environment": { "DATABASE_URL": "postgres://user@127.0.0.1:5433/db" },
      "timeout": 60000
    }
  }
}"#;
        let merged = merge_mcp_json(Some(existing), &exe(), Schema::OpenCode).unwrap();
        let value: Value = serde_json::from_str(&merged).unwrap();
        let entry = &value["mcp"]["sfoltire"];
        assert_eq!(
            entry["environment"]["DATABASE_URL"],
            "postgres://user@127.0.0.1:5433/db"
        );
        assert_eq!(entry["timeout"], 60_000);
        assert_eq!(entry["enabled"], true);
        assert_eq!(
            entry["command"][0],
            Value::String(exe().to_string_lossy().into_owned())
        );
    }

    #[test]
    fn merge_edits_only_the_mcp_entry() {
        let existing = "{\n  // tuned by hand\n  \"ratio\": 3.14159265358979323846,\n  \"mcp\": {\n    \"other\": { \"type\": \"local\" }\n  }\n}\n";
        let merged = merge_mcp_json(Some(existing), &exe(), Schema::OpenCode).unwrap();
        assert!(merged.contains("// tuned by hand"), "{merged}");
        assert!(merged.contains("3.14159265358979323846"), "{merged}");
        assert!(
            merged.contains("\"other\": { \"type\": \"local\" }"),
            "{merged}"
        );
        let value: Value = serde_json::from_str(&strip_jsonc(&merged)).unwrap();
        assert!(value["mcp"]["sfoltire"].is_object());
    }

    #[test]
    fn merge_keeps_a_comment_after_the_last_member() {
        let existing =
            "{\n  \"mcp\": {\n    \"other\": { \"type\": \"local\" }\n    // more later\n  }\n}";
        let merged = merge_mcp_json(Some(existing), &exe(), Schema::OpenCode).unwrap();
        assert!(merged.contains("// more later"), "{merged}");
        let value: Value = serde_json::from_str(&strip_jsonc(&merged)).unwrap();
        assert_eq!(value["mcp"]["other"]["type"], "local");
        assert!(value["mcp"]["sfoltire"].is_object());
    }

    #[test]
    fn merge_handles_a_trailing_comma_at_the_root() {
        let original = "{\"theme\": \"dark\",}";
        let merged = merge_mcp_json(Some(original), &exe(), Schema::OpenCode).unwrap();
        assert!(!merged.contains(",,"), "{merged}");
        let value: Value = serde_json::from_str(&strip_jsonc(&merged)).unwrap();
        assert_eq!(value["theme"], "dark");
        assert!(value["mcp"]["servers"]["sfoltire"].is_object());
        // Uninstall removes only our entry; the empty container stays behind.
        let removed = remove_mcp_json(&merged, Schema::OpenCode).unwrap().unwrap();
        let value: Value = serde_json::from_str(&strip_jsonc(&removed)).unwrap();
        assert_eq!(value["theme"], "dark");
        assert!(value["mcp"]["servers"].as_object().unwrap().is_empty());
    }

    #[test]
    fn uninstall_restores_the_original_with_trailing_commas() {
        let original = "{\"mcp\": {\"other\": {},},}";
        let merged = merge_mcp_json(Some(original), &exe(), Schema::OpenCode).unwrap();
        assert!(!merged.contains(",,"), "{merged}");
        let restored = remove_mcp_json(&merged, Schema::OpenCode).unwrap().unwrap();
        assert_eq!(restored, original);
    }

    #[test]
    fn merge_handles_a_trailing_comma_inside_the_container() {
        let original = "{\"mcp\": {\"other\": {},}}";
        let merged = merge_mcp_json(Some(original), &exe(), Schema::OpenCode).unwrap();
        assert!(!merged.contains(",,"), "{merged}");
        let value: Value = serde_json::from_str(&strip_jsonc(&merged)).unwrap();
        assert!(value["mcp"]["other"].is_object());
        assert!(value["mcp"]["sfoltire"].is_object());
        let restored = remove_mcp_json(&merged, Schema::OpenCode).unwrap().unwrap();
        assert_eq!(restored, original);
    }

    #[test]
    fn merge_handles_a_trailing_comma_inside_the_entry() {
        let existing = "{\"mcp\":{\"sfoltire\":{\"enabled\":false,}}}";
        let merged = merge_mcp_json(Some(existing), &exe(), Schema::OpenCode).unwrap();
        assert!(!merged.contains(",,"), "{merged}");
        let value: Value = serde_json::from_str(&strip_jsonc(&merged)).unwrap();
        assert_eq!(value["mcp"]["sfoltire"]["enabled"], true);
        assert!(value["mcp"]["sfoltire"]["command"].is_array());
        let again = merge_mcp_json(Some(&merged), &exe(), Schema::OpenCode).unwrap();
        assert_eq!(again, merged);
    }

    #[test]
    fn uninstall_handles_the_sole_entry_with_a_trailing_comma() {
        let existing = "{\"mcp\": {\"sfoltire\": {},}}";
        let removed = remove_mcp_json(existing, Schema::OpenCode)
            .unwrap()
            .unwrap();
        assert_eq!(removed, "{\"mcp\": {}}");
    }

    #[test]
    fn uninstall_ignores_comment_like_text_inside_a_string() {
        let existing = r#"{"mcp": {"a": {}, "b": {"url": "https://x.com"}, "sfoltire": {}}}"#;
        let removed = remove_mcp_json(existing, Schema::OpenCode)
            .unwrap()
            .unwrap();
        let value: Value = serde_json::from_str(&removed).unwrap();
        assert_eq!(value["mcp"]["b"]["url"], "https://x.com");
        assert!(value["mcp"].get("sfoltire").is_none());
        assert!(!removed.contains(", ,"), "{removed}");
    }

    #[test]
    fn sfoltire_inside_a_comment_is_not_a_member() {
        let existing = r#"{"mcp": {"a": {}, /* c /* "sfoltire": {} */}}"#;
        assert_eq!(remove_mcp_json(existing, Schema::OpenCode).unwrap(), None);
    }

    #[test]
    fn uninstall_keeps_a_comment_after_the_sole_entry() {
        let existing = "{\"mcp\": {\"sfoltire\": {}, /* mio */}}";
        let removed = remove_mcp_json(existing, Schema::OpenCode)
            .unwrap()
            .unwrap();
        assert!(removed.contains("/* mio */"), "{removed}");
        let value: Value = serde_json::from_str(&strip_jsonc(&removed)).unwrap();
        assert!(value["mcp"].as_object().unwrap().is_empty());
    }

    #[test]
    fn uninstall_keeps_a_comment_before_the_entry() {
        let existing = "{\"mcp\": {\"a\": {}, /* mio */ \"sfoltire\": {}}}";
        let removed = remove_mcp_json(existing, Schema::OpenCode)
            .unwrap()
            .unwrap();
        assert!(removed.contains("/* mio */"), "{removed}");
        let value: Value = serde_json::from_str(&strip_jsonc(&removed)).unwrap();
        assert!(value["mcp"]["a"].is_object());
        assert!(value["mcp"].get("sfoltire").is_none());
    }

    #[test]
    fn uninstall_restores_text_with_a_comment_after_the_last_member() {
        let original =
            "{\n  \"mcp\": {\n    \"other\": { \"type\": \"local\" }\n    // more later\n  }\n}";
        let merged = merge_mcp_json(Some(original), &exe(), Schema::OpenCode).unwrap();
        assert!(merged.contains("// more later"), "{merged}");
        let restored = remove_mcp_json(&merged, Schema::OpenCode).unwrap().unwrap();
        assert_eq!(restored, original);
    }

    #[test]
    fn crlf_documents_without_mcp_keep_their_line_endings() {
        let existing = "{\r\n \"theme\": \"dark\"\r\n}\r\n";
        let merged = merge_mcp_json(Some(existing), &exe(), Schema::OpenCode).unwrap();
        assert!(
            !merged.replace("\r\n", "").contains('\n'),
            "inserted lines must use CRLF: {merged:?}"
        );
        let value: Value = serde_json::from_str(&merged).unwrap();
        assert!(value["mcp"]["servers"]["sfoltire"].is_object());
        assert_eq!(value["theme"], "dark");
    }

    #[test]
    fn crlf_entry_fields_get_indentation() {
        let existing = "{\r\n \"mcp\": {\r\n \"sfoltire\": {\"enabled\": false}\r\n }\r\n}";
        let merged = merge_mcp_json(Some(existing), &exe(), Schema::OpenCode).unwrap();
        assert!(
            !merged.replace("\r\n", "").contains('\n'),
            "inserted lines must use CRLF: {merged:?}"
        );
        assert!(merged.contains("\r\n   \"type\":"), "{merged:?}");
        assert!(merged.contains("\r\n   \"command\":"), "{merged:?}");
        let value: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(value["mcp"]["sfoltire"]["enabled"], true);
        let again = merge_mcp_json(Some(&merged), &exe(), Schema::OpenCode).unwrap();
        assert_eq!(again, merged);
    }

    #[test]
    fn one_line_entry_fields_get_indentation() {
        let existing = "{\"mcp\":{\"sfoltire\":{\"enabled\":false}}}";
        let merged = merge_mcp_json(Some(existing), &exe(), Schema::OpenCode).unwrap();
        assert!(merged.contains("\n  \"type\":"), "{merged}");
        let value: Value = serde_json::from_str(&merged).unwrap();
        assert!(value["mcp"]["sfoltire"]["command"].is_array());
        let again = merge_mcp_json(Some(&merged), &exe(), Schema::OpenCode).unwrap();
        assert_eq!(again, merged);
    }

    #[test]
    fn uninstall_restores_the_untouched_text() {
        let original = "{\n  \"mcp\": {\n    \"playwright\": { \"type\": \"local\" },\n    \"cadcraft\": { \"type\": \"local\" }\n  }\n}\n";
        let merged = merge_mcp_json(Some(original), &exe(), Schema::OpenCode).unwrap();
        assert_ne!(merged, original);
        let restored = remove_mcp_json(&merged, Schema::OpenCode).unwrap().unwrap();
        assert_eq!(restored, original);
    }

    #[test]
    fn uninstall_drops_a_freshly_added_entry() {
        let original = "{\n  \"mcp\": {\n    \"a\": { \"type\": \"local\" }\n  }\n}\n";
        let merged = merge_mcp_json(Some(original), &exe(), Schema::OpenCode).unwrap();
        let restored = remove_mcp_json(&merged, Schema::OpenCode).unwrap().unwrap();
        assert_eq!(restored, original);
    }

    #[test]
    fn a_non_object_entry_is_replaced() {
        let existing = r#"{"mcp":{"sfoltire":"broken","other":{}}}"#;
        let merged = merge_mcp_json(Some(existing), &exe(), Schema::OpenCode).unwrap();
        let value: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(value["mcp"]["sfoltire"]["type"], "local");
        assert!(value["mcp"]["other"].is_object());
    }

    #[test]
    fn utf8_bom_is_tolerated() {
        let with_bom = "\u{feff}{\"theme\":\"dark\"}";
        let merged = merge_mcp_json(Some(with_bom), &exe(), Schema::McpServers).unwrap();
        assert!(merged.starts_with('\u{feff}'), "the BOM is kept");
        let value: Value = serde_json::from_str(merged.trim_start_matches('\u{feff}')).unwrap();
        assert_eq!(value["theme"], "dark");
        assert!(value["mcpServers"]["sfoltire"].is_object());
    }

    #[test]
    fn skill_install_and_uninstall_prunes_only_its_own_dirs() {
        let home = temp_dir("skill-home");
        let path = home.join(".agents/skills/sfoltire/SKILL.md");
        let other = home.join(".agents/skills/other/SKILL.md");
        fs::create_dir_all(other.parent().unwrap()).unwrap();
        fs::write(&other, "keep me").unwrap();

        assert_eq!(
            apply_skill_file(&path, false).unwrap(),
            ApplyOutcome::Created
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), SKILL_MD);
        assert_eq!(
            apply_skill_file(&path, false).unwrap(),
            ApplyOutcome::Unchanged
        );

        assert_eq!(
            remove_skill_file(&path, &home, false).unwrap(),
            ApplyOutcome::Removed
        );
        assert!(!path.exists());
        // The safety copy stays next to the removed file.
        assert!(PathBuf::from(format!("{}.bak", path.display())).exists());
        assert!(other.exists(), "unrelated skills must be preserved");
        assert_eq!(
            remove_skill_file(&path, &home, false).unwrap(),
            ApplyOutcome::Missing
        );

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn detection_uses_platform_config_layouts() {
        let home = temp_dir("detect-home");
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::create_dir_all(home.join(".pi/agent")).unwrap();
        fs::write(home.join(".claude.json"), "{}").unwrap();
        let ctx = IntegrateContext {
            home: home.clone(),
            xdg_config: None,
            local_app_data: None,
            cwd: home.clone(),
            exe: exe(),
            path_dirs: Vec::new(),
            gateway_origin: DEFAULT_GATEWAY_ORIGIN.to_string(),
        };
        let found = detect(&ctx);
        let ids: Vec<&str> = found.iter().map(|item| item.harness.id()).collect();
        assert!(ids.contains(&"claude"));
        assert!(ids.contains(&"pi"));
        assert!(ids.contains(&"skill"));
        assert_eq!(
            ctx.opencode_config(),
            home.join(".config/opencode/opencode.json")
        );

        let _ = fs::remove_dir_all(&home);
    }

    fn test_ctx(home: &Path, cwd: &Path) -> IntegrateContext {
        IntegrateContext {
            home: home.to_path_buf(),
            xdg_config: None,
            local_app_data: None,
            cwd: cwd.to_path_buf(),
            exe: exe(),
            path_dirs: Vec::new(),
            gateway_origin: DEFAULT_GATEWAY_ORIGIN.to_string(),
        }
    }

    #[test]
    fn selecting_opencode_installs_the_bundled_skill() {
        let home = temp_dir("bundle-skill-home");
        let ctx = test_ctx(&home, &home);

        let mut done = false;
        apply_one(
            &ctx,
            Harness::OpenCode,
            Transport::Stdio,
            None,
            false,
            false,
            false,
            &mut done,
        )
        .unwrap();

        assert!(ctx.skill_path().is_file(), "SKILL.md must be installed");
        assert_eq!(fs::read_to_string(ctx.skill_path()).unwrap(), SKILL_MD);
        assert!(ctx.opencode_config().is_file(), "opencode.json must exist");

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn no_skill_skips_the_bundled_skill_for_opencode() {
        let home = temp_dir("no-skill-home");
        let ctx = test_ctx(&home, &home);

        let mut done = false;
        apply_one(
            &ctx,
            Harness::OpenCode,
            Transport::Stdio,
            None,
            false,
            false,
            true,
            &mut done,
        )
        .unwrap();

        assert!(!ctx.skill_path().exists(), "SKILL.md must not be installed");
        assert!(ctx.opencode_config().is_file(), "opencode.json must exist");

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn merge_sets_cwd_for_both_schemas() {
        let expected = exe().parent().unwrap().to_string_lossy().into_owned();
        let opencode =
            merge_mcp_json(Some("{}"), &exe(), Schema::OpenCode).expect("opencode merge");
        let value: Value = serde_json::from_str(&opencode).unwrap();
        assert_eq!(
            value["mcp"]["servers"]["sfoltire"]["cwd"],
            Value::String(expected)
        );
        assert_eq!(value["mcp"]["servers"]["sfoltire"]["protocol"], "legacy");
        assert!(
            value["mcp"]["servers"]["sfoltire"].get("enabled").is_none(),
            "OpenCode V2 mcp.servers entries must not emit deprecated enabled field"
        );

        let claude =
            merge_mcp_json(Some("{}"), &exe(), Schema::McpServers).expect("mcpServers merge");
        let value: Value = serde_json::from_str(&claude).unwrap();
        assert_eq!(
            value["mcpServers"]["sfoltire"]["cwd"],
            Value::String(exe().parent().unwrap().to_string_lossy().into_owned())
        );
    }

    #[test]
    fn opencode_v2_mcp_servers_fresh_merge_http_transition_and_uninstall() {
        let http_url = "http://127.0.0.1:8083/mcp";
        let http = Transport::Http { url: http_url };

        // 1. Fresh document uses OpenCode V2 `$schema` + `mcp.servers.sfoltire`.
        let fresh = merge_mcp_json(None, &exe(), Schema::OpenCode).unwrap();
        let fresh_val: Value = serde_json::from_str(&fresh).unwrap();
        assert_eq!(fresh_val["$schema"], "https://opencode.ai/config.json");
        let entry = &fresh_val["mcp"]["servers"]["sfoltire"];
        assert_eq!(entry["type"], "local");
        assert_eq!(entry["protocol"], "legacy");
        assert!(entry.get("enabled").is_none());

        // 2. Existing V2 `mcp.servers` merges cleanly, transitions stdio -> http -> stdio,
        //    sets `oauth: false` on remote, strips invalid `enabled`, and restores on uninstall.
        let v2_existing = "{\n  \"$schema\": \"https://opencode.ai/config.json\",\n  \"mcp\": {\n    \"timeout\": { \"startup\": 30000 },\n    \"servers\": {\n      \"context7\": { \"type\": \"remote\", \"url\": \"https://mcp.context7.com/mcp\" }\n    }\n  }\n}\n";
        let merged = merge_mcp_json(Some(v2_existing), &exe(), Schema::OpenCode).unwrap();
        let val: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(val["mcp"]["timeout"]["startup"], 30_000);
        assert!(val["mcp"]["servers"]["context7"].is_object());
        assert_eq!(val["mcp"]["servers"]["sfoltire"]["type"], "local");
        assert_eq!(val["mcp"]["servers"]["sfoltire"]["protocol"], "legacy");
        assert!(val["mcp"].get("sfoltire").is_none());

        let as_http =
            merge_mcp_json_with_transport(Some(&merged), &exe(), Schema::OpenCode, http).unwrap();
        let http_val: Value = serde_json::from_str(&as_http).unwrap();
        let remote = &http_val["mcp"]["servers"]["sfoltire"];
        assert_eq!(remote["type"], "remote");
        assert_eq!(remote["url"], http_url);
        assert_eq!(remote["oauth"], false);
        assert_eq!(remote["protocol"], "legacy");
        assert!(remote.get("command").is_none());
        assert!(remote.get("cwd").is_none());
        assert!(remote.get("enabled").is_none());

        let restored = remove_mcp_json(&as_http, Schema::OpenCode)
            .unwrap()
            .unwrap();
        assert_eq!(restored, v2_existing);
    }

    #[test]
    fn detection_finds_lm_studio_and_project_local_minagent() {
        let home = temp_dir("detect-new-home");
        let project = temp_dir("detect-new-project");
        fs::create_dir_all(home.join(".lmstudio")).unwrap();
        fs::write(home.join(".lmstudio/mcp.json"), "{\"mcpServers\":{}}").unwrap();
        fs::create_dir_all(project.join(".minagent")).unwrap();

        let ctx = test_ctx(&home, &project);
        let found = detect(&ctx);
        let ids: Vec<&str> = found.iter().map(|item| item.harness.id()).collect();
        assert!(ids.contains(&"lmstudio"), "{ids:?}");
        assert!(ids.contains(&"minagent"), "{ids:?}");
        assert_eq!(
            ctx.minagent_config(),
            project.join(".minagent/mcp.json"),
            "MinAgent config is project-local"
        );

        let _ = fs::remove_dir_all(&home);
        let _ = fs::remove_dir_all(&project);
    }

    #[test]
    fn detection_finds_opencode_from_its_data_directory() {
        let home = temp_dir("detect-opencode-data");
        let share = home.join(".local/share/opencode");
        fs::create_dir_all(&share).unwrap();
        let ctx = test_ctx(&home, &home);
        let found = detect(&ctx);
        assert!(found.iter().any(|item| item.harness == Harness::OpenCode));

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn harness_ids_round_trip() {
        for harness in Harness::ALL {
            assert_eq!(Harness::from_id(harness.id()), Some(harness));
        }
        assert_eq!(Harness::from_id("agents"), Some(Harness::Skill));
        assert_eq!(Harness::from_id("claude-code"), Some(Harness::Claude));
        assert_eq!(Harness::from_id("gentle-shell"), Some(Harness::GentleShell));
        assert_eq!(Harness::from_id("gentleshell"), Some(Harness::GentleShell));
        assert_eq!(Harness::from_id("gentle"), Some(Harness::GentleShell));
        assert_eq!(Harness::from_id("gentle-ai"), Some(Harness::GentleShell));
        assert_eq!(Harness::from_id("gentle_shell"), Some(Harness::GentleShell));
        assert_eq!(Harness::from_id("nope"), None);
    }

    #[test]
    fn gateway_origin_from_bind_projects_unspecified_and_derives_urls() {
        assert_eq!(gateway_origin_from_bind(None), "http://127.0.0.1:8083");
        assert_eq!(gateway_origin_from_bind(Some("")), "http://127.0.0.1:8083");
        assert_eq!(
            gateway_origin_from_bind(Some("not-a-socket")),
            "http://127.0.0.1:8083"
        );
        assert_eq!(
            gateway_origin_from_bind(Some("0.0.0.0:9123")),
            "http://127.0.0.1:9123"
        );
        assert_eq!(
            gateway_origin_from_bind(Some(" \"0.0.0.0:9123\" ")),
            "http://127.0.0.1:9123"
        );
        assert_eq!(
            gateway_origin_from_bind(Some("[::]:9123")),
            "http://[::1]:9123"
        );
        assert_eq!(
            gateway_origin_from_bind(Some("127.0.0.1:8084")),
            "http://127.0.0.1:8084"
        );
        assert_eq!(
            gateway_origin_from_bind(Some("[::1]:8084")),
            "http://[::1]:8084"
        );

        let home = temp_dir("urls-home");
        let mut ctx = test_ctx(&home, &home);
        ctx.gateway_origin = gateway_origin_from_bind(Some("0.0.0.0:9123"));
        assert_eq!(ctx.openai_base_url(None), "http://127.0.0.1:9123/v1");
        assert_eq!(ctx.anthropic_base_url(None), "http://127.0.0.1:9123");
        assert_eq!(ctx.mcp_http_url(None), "http://127.0.0.1:9123/mcp");
        assert_eq!(
            ctx.openai_base_url(Some("demo-proj")),
            "http://127.0.0.1:9123/p/demo-proj/v1"
        );
        assert_eq!(
            ctx.anthropic_base_url(Some("demo-proj")),
            "http://127.0.0.1:9123/p/demo-proj"
        );
        assert_eq!(
            ctx.mcp_http_url(Some("demo-proj")),
            "http://127.0.0.1:9123/p/demo-proj/mcp"
        );
        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn detection_and_application_for_gentle_shell_uses_home_and_bundles_skill() {
        let home = temp_dir("gentle-shell-home");
        fs::create_dir_all(home.join(".gentle-shell/agent")).unwrap();
        let ctx = test_ctx(&home, &home);

        let found = detect(&ctx);
        let ids: Vec<&str> = found.iter().map(|item| item.harness.id()).collect();
        assert!(ids.contains(&"gentle-shell"), "{ids:?}");
        assert!(ids.contains(&"skill"), "{ids:?}");

        let mut skill_done = false;
        apply_one(
            &ctx,
            Harness::GentleShell,
            Transport::Stdio,
            None,
            false,
            false,
            false,
            &mut skill_done,
        )
        .unwrap();

        assert!(ctx.skill_path().is_file());
        assert_eq!(fs::read_to_string(ctx.skill_path()).unwrap(), SKILL_MD);
        let cfg_path = ctx.gentle_shell_config();
        assert_eq!(cfg_path, home.join(".gentle-shell/agent/mcp.json"));
        let val: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(val["mcpServers"]["sfoltire"]["args"][0], "mcp");
        assert_eq!(
            val["mcpServers"]["sfoltire"]["command"],
            Value::String(exe().to_string_lossy().into_owned())
        );

        let _ = fs::remove_dir_all(&home);
    }

    #[test]
    fn http_transport_merges_and_transitions_cleanly_for_all_schemas() {
        let http_url = "http://127.0.0.1:9123/p/alpha/mcp";
        let http = Transport::Http { url: http_url };

        // 1. OpenCode: stdio -> http -> stdio preserving comments, CRLF, and custom user keys.
        let opencode_init = "{\r\n  \"mcp\": {\r\n    \"sfoltire\": {\r\n      // keep user comment\r\n      \"type\": \"local\",\r\n      \"command\": [\"/old/sfoltire\", \"mcp\"],\r\n      \"cwd\": \"/old\",\r\n      \"enabled\": true,\r\n      \"environment\": { \"FOO\": \"bar\" },\r\n      \"timeout\": 30000\r\n    }\r\n  }\r\n}\r\n";
        let oc_http =
            merge_mcp_json_with_transport(Some(opencode_init), &exe(), Schema::OpenCode, http)
                .unwrap();
        assert!(oc_http.contains("// keep user comment"), "{oc_http}");
        assert!(
            !oc_http.replace("\r\n", "").contains('\n'),
            "CRLF must be preserved: {oc_http:?}"
        );
        let oc_val: Value = serde_json::from_str(&strip_jsonc(&oc_http)).unwrap();
        let oc_entry = &oc_val["mcp"]["sfoltire"];
        assert_eq!(oc_entry["type"], "remote");
        assert_eq!(oc_entry["url"], http_url);
        assert_eq!(oc_entry["enabled"], true);
        assert!(oc_entry.get("command").is_none());
        assert!(oc_entry.get("cwd").is_none());
        assert_eq!(oc_entry["environment"]["FOO"], "bar");
        assert_eq!(oc_entry["timeout"], 30_000);
        // Idempotent in HTTP mode.
        assert_eq!(
            merge_mcp_json_with_transport(Some(&oc_http), &exe(), Schema::OpenCode, http).unwrap(),
            oc_http
        );

        // Transition back: http -> stdio.
        let oc_stdio = merge_mcp_json_with_transport(
            Some(&oc_http),
            &exe(),
            Schema::OpenCode,
            Transport::Stdio,
        )
        .unwrap();
        assert!(oc_stdio.contains("// keep user comment"), "{oc_stdio}");
        let oc_back: Value = serde_json::from_str(&strip_jsonc(&oc_stdio)).unwrap();
        let oc_back_entry = &oc_back["mcp"]["sfoltire"];
        assert_eq!(oc_back_entry["type"], "local");
        assert!(oc_back_entry.get("url").is_none());
        assert_eq!(oc_back_entry["command"][1], "mcp");
        assert_eq!(oc_back_entry["environment"]["FOO"], "bar");
        assert_eq!(oc_back_entry["timeout"], 30_000);

        // 2. Antigravity: http uses `{ "url": ... }` without `type`.
        let ag_stdio = merge_mcp_json_with_transport(
            Some(r#"{"mcpServers":{"sfoltire":{"command":"old","args":["mcp"],"cwd":".","headers":{"X-A":"1"}}}}"#),
            &exe(),
            Schema::Antigravity,
            http,
        )
        .unwrap();
        let ag_val: Value = serde_json::from_str(&ag_stdio).unwrap();
        let ag_entry = &ag_val["mcpServers"]["sfoltire"];
        assert_eq!(ag_entry["url"], http_url);
        assert!(ag_entry.get("type").is_none());
        assert!(ag_entry.get("command").is_none());
        assert!(ag_entry.get("args").is_none());
        assert!(ag_entry.get("cwd").is_none());
        assert_eq!(ag_entry["headers"]["X-A"], "1");

        // 3. McpServers (Claude / GentleShell): http uses `{ "type": "http", "url": ... }`,
        //    and transitioning back to stdio removes `type: "http"` and `url`, preserving `headers`.
        let dir = temp_dir("http-roundtrip");
        let path = dir.join("mcp.json");
        let original = "{\n  \"mcpServers\": {\n    \"sfoltire\": {\n      // custom header\n      \"command\": \"old\",\n      \"args\": [\"mcp\"],\n      \"cwd\": \".\",\n      \"headers\": { \"Authorization\": \"Bearer token\" }\n    }\n  }\n}\n";
        fs::write(&path, original).unwrap();

        assert_eq!(
            apply_json_file_with_transport(&path, &exe(), Schema::McpServers, http, false).unwrap(),
            ApplyOutcome::Updated
        );
        let backup = PathBuf::from(format!("{}.bak", path.display()));
        assert_eq!(fs::read_to_string(&backup).unwrap(), original);
        let written_http = fs::read_to_string(&path).unwrap();
        assert!(written_http.contains("// custom header"), "{written_http}");
        let v_http: Value = serde_json::from_str(&strip_jsonc(&written_http)).unwrap();
        let e_http = &v_http["mcpServers"]["sfoltire"];
        assert_eq!(e_http["type"], "http");
        assert_eq!(e_http["url"], http_url);
        assert!(e_http.get("command").is_none());
        assert!(e_http.get("args").is_none());
        assert!(e_http.get("cwd").is_none());
        assert_eq!(e_http["headers"]["Authorization"], "Bearer token");

        // Idempotent second run.
        assert_eq!(
            apply_json_file_with_transport(&path, &exe(), Schema::McpServers, http, false).unwrap(),
            ApplyOutcome::Unchanged
        );

        // Transition back to stdio.
        assert_eq!(
            apply_json_file_with_transport(
                &path,
                &exe(),
                Schema::McpServers,
                Transport::Stdio,
                false
            )
            .unwrap(),
            ApplyOutcome::Updated
        );
        let written_stdio = fs::read_to_string(&path).unwrap();
        assert!(
            written_stdio.contains("// custom header"),
            "{written_stdio}"
        );
        let v_stdio: Value = serde_json::from_str(&strip_jsonc(&written_stdio)).unwrap();
        let e_stdio = &v_stdio["mcpServers"]["sfoltire"];
        assert!(e_stdio.get("url").is_none());
        assert!(e_stdio.get("type").is_none());
        assert_eq!(e_stdio["args"][0], "mcp");
        assert_eq!(e_stdio["headers"]["Authorization"], "Bearer token");

        // Uninstall removes the entry cleanly in HTTP mode too.
        apply_json_file_with_transport(&path, &exe(), Schema::McpServers, http, false).unwrap();
        assert_eq!(
            remove_json_file(&path, Schema::McpServers, false).unwrap(),
            ApplyOutcome::Removed
        );
        let v_removed: Value =
            serde_json::from_str(&strip_jsonc(&fs::read_to_string(&path).unwrap())).unwrap();
        assert!(v_removed["mcpServers"].get("sfoltire").is_none());
        assert_eq!(fs::read_to_string(&backup).unwrap(), original);

        let _ = fs::remove_dir_all(&dir);
    }
}
