//! In-UI local 1024d embedder installer & supervisor (`GET /v1/embedder/status`,
//! `POST /v1/embedder/install`, `POST /v1/embedder/cancel`).
//!
//! Mandatory safety & runtime invariants:
//! 1. **Docker guard (`in_docker == true`):** Native binary/model installation is
//!    strictly rejected with HTTP `400` inside containers.
//! 2. **Anti-RCE & auth floor:** Requires valid `SFOLTIRE_API_TOKEN` whenever
//!    configured, and requires a kernel-verified loopback peer (`127.0.0.1` / `::1`)
//!    or valid `SFOLTIRE_API_TOKEN` whenever `SFOLTIRE_BIND` is non-loopback.
//!    Accepts ONLY the 4 hardcoded presets (zero arbitrary URLs, zero arbitrary CLI
//!    flags), downloads via `reqwest` (`rustls`) into atomic `.part` files with
//!    SHA-256 verification when digests are published, and spawns `llama-server`
//!    exclusively via `tokio::process::Command::new` (zero shell interpolation).
//! 3. **Preflight & single-flight:** Enforces `>= 1536 MB` free disk space before
//!    downloading (`400` on low disk), surfaces `< 8 GB` RAM advisories, and
//!    rejects concurrent installs with HTTP `409 Conflict`.
//! 4. **PID ownership, `embedder.json` parity & auto-backfill:** Never double-spawns
//!    when `:8082` is already listening, writes `<exe_dir>/embedder.json` matching
//!    `crates/sfoltire-tray/src/managed.rs` byte-for-byte, cleanly terminates any
//!    gateway-spawned `llama-server` child on graceful shutdown, and enables
//!    1024d vectors + background chunk backfill once `/health` answers `200`.

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

use crate::config::Config;
use crate::db::store;
use crate::error::GatewayError;
use crate::settings::SettingsPatch;
use crate::Gateway;

/// Minimum required free disk space (`1536 MiB` = `1.5 GiB`) before starting an
/// in-UI embedder download.
pub const MIN_FREE_DISK_MB: u64 = 1536;

/// System RAM threshold (`8192 MiB` = `8 GiB`) below which a lightweight Q4 model
/// advisory is surfaced in `GET /v1/embedder/status`.
pub const LOW_RAM_ADVISORY_MB: u64 = 8192;

/// Default local port for the managed `llama-server` embedding worker, matching
/// `crates/sfoltire-tray/src/managed.rs::DEFAULT_EMBED_PORT`.
pub const DEFAULT_EMBEDDER_PORT: u16 = 8082;

/// Hard extraction cap (`512 MiB`) guarding against corrupted/oversized archives.
const MAX_ARCHIVE_EXTRACT_BYTES: u64 = 512 * 1024 * 1024;

/// Exact JSON schema written to `<exe_dir>/embedder.json` and consumed by
/// `crates/sfoltire-tray/src/managed.rs::parse_embedder_config`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbedderJsonDescriptor {
    pub command: String,
    pub args: Vec<String>,
    pub port: u16,
}

impl EmbedderJsonDescriptor {
    pub fn new_llama_server(llama_bin: &Path, model_path: &Path, port: u16, pooling: &str) -> Self {
        Self {
            command: llama_bin.to_string_lossy().into_owned(),
            args: vec![
                "--model".to_string(),
                model_path.to_string_lossy().into_owned(),
                "--host".to_string(),
                "127.0.0.1".to_string(),
                "--port".to_string(),
                port.to_string(),
                "--embeddings".to_string(),
                "--pooling".to_string(),
                pooling.to_string(),
            ],
            port,
        }
    }
}

/// Parse `<exe_dir>/embedder.json` using the exact same rules as
/// `crates/sfoltire-tray/src/managed.rs::parse_embedder_config`.
pub fn parse_embedder_json(text: &str) -> Option<EmbedderJsonDescriptor> {
    let value: Value = serde_json::from_str(text).ok()?;
    let command = value.get("command")?.as_str()?.trim();
    if command.is_empty() {
        return None;
    }
    let args = value
        .get("args")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let port = value
        .get("port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p != 0)
        .unwrap_or(DEFAULT_EMBEDDER_PORT);
    Some(EmbedderJsonDescriptor {
        command: command.to_owned(),
        args,
        port,
    })
}

/// Strict allowlist of embedder installation presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedderPreset {
    HarrierQ4,
    Qwen3Q8,
    BgeM3Q8,
    OllamaQwen3,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AllowlistedModelInfo {
    pub preset: &'static str,
    pub label: &'static str,
    pub model_id: &'static str,
    pub quant: &'static str,
    pub approx_size_mb: u64,
    pub dim: usize,
    pub pooling: &'static str,
    pub recommended: bool,
    pub requires_ollama: bool,
}

impl EmbedderPreset {
    pub fn parse(raw: &str) -> Result<Self, GatewayError> {
        match raw.trim() {
            "harrier-q4" => Ok(Self::HarrierQ4),
            "qwen3-q8" => Ok(Self::Qwen3Q8),
            "bge-m3-q8" => Ok(Self::BgeM3Q8),
            "ollama-qwen3" => Ok(Self::OllamaQwen3),
            other => Err(GatewayError::bad_request(format!(
                "unknown embedder preset {other:?} (allowed: harrier-q4, qwen3-q8, bge-m3-q8, ollama-qwen3)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::HarrierQ4 => "harrier-q4",
            Self::Qwen3Q8 => "qwen3-q8",
            Self::BgeM3Q8 => "bge-m3-q8",
            Self::OllamaQwen3 => "ollama-qwen3",
        }
    }

    pub fn model_id(self) -> &'static str {
        match self {
            Self::HarrierQ4 => "SuperPauly/harrier-oss-v1-0.6b-gguf",
            Self::Qwen3Q8 => "Qwen/Qwen3-Embedding-0.6B-GGUF",
            Self::BgeM3Q8 => "cstr/bge-m3-GGUF",
            Self::OllamaQwen3 => "qwen3-embedding:0.6b",
        }
    }

    pub fn quant(self) -> &'static str {
        match self {
            Self::HarrierQ4 => "Q4_K_M",
            Self::Qwen3Q8 => "Q8_0",
            Self::BgeM3Q8 => "Q8_0",
            Self::OllamaQwen3 => "Q8_0",
        }
    }

    pub fn default_gguf_filename(self) -> &'static str {
        match self {
            Self::HarrierQ4 => "harrier-oss-v1-0.6B-Q4_K_M.gguf",
            Self::Qwen3Q8 => "Qwen3-Embedding-0.6B-Q8_0.gguf",
            Self::BgeM3Q8 => "bge-m3-q8_0.gguf",
            Self::OllamaQwen3 => "",
        }
    }

    pub fn pooling(self) -> &'static str {
        match self {
            Self::HarrierQ4 | Self::Qwen3Q8 | Self::OllamaQwen3 => "last",
            Self::BgeM3Q8 => "cls",
        }
    }

    pub fn approx_size_bytes(self) -> u64 {
        match self {
            Self::HarrierQ4 => 396_705_600,
            Self::Qwen3Q8 | Self::OllamaQwen3 => 639_150_592,
            Self::BgeM3Q8 => 609_676_256,
        }
    }

    pub fn expected_space_signature(self) -> &'static str {
        match self {
            Self::HarrierQ4 => "harrier-oss-v1-0.6b",
            Self::Qwen3Q8 | Self::OllamaQwen3 => "qwen3-embedding-0.6b",
            Self::BgeM3Q8 => "bge-m3",
        }
    }

    pub fn info(self) -> AllowlistedModelInfo {
        match self {
            Self::HarrierQ4 => AllowlistedModelInfo {
                preset: "harrier-q4",
                label: "Harrier-OSS-v1-0.6B (Q4_K_M)",
                model_id: self.model_id(),
                quant: "Q4_K_M",
                approx_size_mb: 373,
                dim: 1024,
                pooling: "last",
                recommended: true,
                requires_ollama: false,
            },
            Self::Qwen3Q8 => AllowlistedModelInfo {
                preset: "qwen3-q8",
                label: "Qwen3-Embedding-0.6B (Q8_0)",
                model_id: self.model_id(),
                quant: "Q8_0",
                approx_size_mb: 639,
                dim: 1024,
                pooling: "last",
                recommended: false,
                requires_ollama: false,
            },
            Self::BgeM3Q8 => AllowlistedModelInfo {
                preset: "bge-m3-q8",
                label: "BGE-M3 (Q8_0)",
                model_id: self.model_id(),
                quant: "Q8_0",
                approx_size_mb: 610,
                dim: 1024,
                pooling: "cls",
                recommended: false,
                requires_ollama: false,
            },
            Self::OllamaQwen3 => AllowlistedModelInfo {
                preset: "ollama-qwen3",
                label: "Ollama · qwen3-embedding:0.6b",
                model_id: self.model_id(),
                quant: "Ollama",
                approx_size_mb: 639,
                dim: 1024,
                pooling: "last",
                recommended: false,
                requires_ollama: true,
            },
        }
    }

    pub fn allowlisted_catalog() -> Vec<AllowlistedModelInfo> {
        vec![
            Self::HarrierQ4.info(),
            Self::Qwen3Q8.info(),
            Self::BgeM3Q8.info(),
            Self::OllamaQwen3.info(),
        ]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EmbedderInstallState {
    Idle,
    Downloading,
    Extracting,
    Starting,
    Ready,
    Error,
    Canceled,
}

impl EmbedderInstallState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Downloading => "downloading",
            Self::Extracting => "extracting",
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Error => "error",
            Self::Canceled => "canceled",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Downloading | Self::Extracting | Self::Starting)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct InstallEmbedderRequest {
    pub preset: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AdoptEmbedderRequest {
    pub url: String,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedLocalEmbedder {
    pub url: String,
    pub runtime: String,
    pub model_id: String,
    pub recommended_model: String,
    pub dim: usize,
    pub space_signature: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matching_preset: Option<&'static str>,
    #[serde(default)]
    pub is_active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedLocalLlm {
    pub url: String,
    pub runtime: &'static str,
    pub model_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_ctx: Option<usize>,
    pub model_count: usize,
    #[serde(default)]
    pub is_active: bool,
}

const LOCAL_LLM_DISCOVERY_PORTS: &[(&str, u16)] = &[
    ("llama.cpp / TabbyAPI", 8080),
    ("TabbyAPI", 5000),
    ("LM Studio", 1234),
    ("vLLM / SGLang", 8000),
    ("llama.cpp", 8081),
];

fn extract_max_ctx_from_model_json(v: &Value) -> Option<usize> {
    let candidates = [
        v.get("max_model_len"),
        v.get("context_length"),
        v.get("max_context_length"),
        v.get("max_seq_len"),
        v.get("n_ctx"),
        v.get("n_ctx_train"),
        v.get("parameters").and_then(|p| p.get("max_seq_len")),
        v.get("meta").and_then(|m| m.get("n_ctx_train")),
    ];
    for c in candidates {
        if let Some(n) = c.and_then(Value::as_u64) {
            if let Ok(u) = usize::try_from(n) {
                if (512..=10_000_000).contains(&u) {
                    return Some(u);
                }
            }
        }
    }
    None
}

pub fn match_preset_for_signature(sig: Option<&str>, embed_url: &str) -> Option<&'static str> {
    let s = sig?.trim().to_ascii_lowercase();
    if s.is_empty() || s == "auto" {
        return None;
    }
    if s == "harrier-oss-v1-0.6b" || s.contains("harrier-oss-v1-0.6b") {
        Some("harrier-q4")
    } else if s == "qwen3-embedding-0.6b" || (s.contains("qwen3-embedding") && s.contains("0.6b")) {
        if embed_url.contains(":11434") {
            Some("ollama-qwen3")
        } else {
            Some("qwen3-q8")
        }
    } else if s == "bge-m3" || s.starts_with("bge-m3") {
        Some("bge-m3-q8")
    } else {
        None
    }
}

fn is_likely_embedding_model_name(name: &str) -> bool {
    crate::embed::looks_like_embedding_model(name)
}

fn local_discovery_hosts(in_docker: bool) -> &'static [&'static str] {
    if in_docker {
        &[
            "127.0.0.1",
            "host.docker.internal",
            "host.containers.internal",
        ]
    } else {
        &["127.0.0.1"]
    }
}

fn is_sfoltire_gateway_health(body: &Value) -> bool {
    body.get("active_flags").is_some()
        && body.get("db_ok").is_some()
        && body.get("embedding").is_some()
}

fn is_allowed_local_adopt_url(raw_url: &str, in_docker: bool) -> Option<String> {
    let parsed = reqwest::Url::parse(raw_url.trim()).ok()?;
    if parsed.scheme() != "http" {
        return None;
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    if !matches!(parsed.path(), "" | "/" | "/v1" | "/v1/") {
        return None;
    }
    let port = parsed.port()?;
    let host = parsed.host_str()?.trim_end_matches('.');
    let is_lo = host == "127.0.0.1"
        || host.eq_ignore_ascii_case("localhost")
        || host == "[::1]"
        || host == "::1";
    let is_container_host = in_docker
        && (host.eq_ignore_ascii_case("host.docker.internal")
            || host.eq_ignore_ascii_case("host.containers.internal"));
    if !is_lo && !is_container_host {
        return None;
    }
    let canon_host = if host == "::1" || host == "[::1]" {
        "[::1]".to_string()
    } else {
        host.to_ascii_lowercase()
    };
    Some(format!("http://{canon_host}:{port}/v1"))
}

#[cfg(test)]
fn is_strict_loopback_http_embed_url(raw_url: &str) -> Option<String> {
    is_allowed_local_adopt_url(raw_url, false)
}

fn is_docker_bundled_embedder_host(raw_url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(raw_url.trim()).ok()?;
    if parsed.scheme() != "http" {
        return None;
    }
    let host = parsed.host_str()?.trim_end_matches('.');
    if host.eq_ignore_ascii_case("embedder") || host.eq_ignore_ascii_case("embedder-tei") {
        Some(host.to_ascii_lowercase())
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct SelectedReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size_bytes: u64,
    pub sha256: Option<String>,
}

/// Detect whether the current process is running inside a Docker / OCI container.
pub fn detect_in_docker() -> bool {
    Path::new("/.dockerenv").exists()
        || Path::new("/run/.containerenv").exists()
        || std::env::var("SFOLTIRE_IN_DOCKER")
            .map(|v| {
                let trimmed = v.trim();
                trimmed == "1"
                    || trimmed.eq_ignore_ascii_case("true")
                    || trimmed.eq_ignore_ascii_case("yes")
            })
            .unwrap_or(false)
}

fn ip_is_loopback(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

/// Enforce anti-RCE authorization for `POST /v1/embedder/install` and
/// `POST /v1/embedder/cancel`:
/// 1. When `SFOLTIRE_API_TOKEN` is configured, a valid bearer / `x-api-key`
///    token is ALWAYS required.
/// 2. When no token is configured and `SFOLTIRE_BIND` is non-loopback, only a
///    kernel-verified loopback TCP peer (`127.0.0.1` / `::1`) is permitted
///    (forwarded headers are never trusted).
pub fn ensure_embedder_action_authorized(
    cfg: &Config,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Result<(), GatewayError> {
    let configured_token = cfg
        .api_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match configured_token {
        Some(expected) => {
            if crate::proxy::server::headers_match_token(headers, expected) {
                Ok(())
            } else {
                Err(GatewayError::Unauthorized(
                    "missing or invalid bearer token".to_string(),
                ))
            }
        }
        None => {
            if ip_is_loopback(cfg.bind.ip()) || peer.is_some_and(|addr| ip_is_loopback(addr.ip())) {
                Ok(())
            } else {
                Err(GatewayError::Unauthorized(
                    "loopback connection or SFOLTIRE_API_TOKEN is required when SFOLTIRE_BIND is non-loopback".to_string(),
                ))
            }
        }
    }
}

/// Pure asset selector for `ggml-org/llama.cpp` `/releases?per_page=10` payloads.
/// Strictly excludes all GPU / NPU / mobile / non-CPU runtime archives.
pub fn select_llama_cpp_cpu_asset(
    releases: &[Value],
    target_os: &str,
    target_arch: &str,
) -> Result<SelectedReleaseAsset, GatewayError> {
    for release in releases {
        let Some(assets) = release.get("assets").and_then(Value::as_array) else {
            continue;
        };
        if let Some(picked) = pick_asset_from_list(assets, target_os, target_arch)? {
            return Ok(picked);
        }
    }
    Err(GatewayError::Embed(format!(
        "no CPU llama.cpp release archive found for {target_os}/{target_arch} in recent releases"
    )))
}

fn is_excluded_accelerator_asset(lower_name: &str) -> bool {
    const EXCLUDED: &[&str] = &[
        "cuda",
        "cudart",
        "vulkan",
        "sycl",
        "hip",
        "rocm",
        "opencl",
        "kompute",
        "openvino",
        "zdnn",
        "snapdragon",
        "android",
        "xcframework",
        "-ui.",
        "s390x",
    ];
    EXCLUDED.iter().any(|needle| lower_name.contains(needle))
}

fn parse_optional_sha256_digest(asset: &Value) -> Result<Option<String>, GatewayError> {
    let Some(raw) = asset.get("digest").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let Some(s) = raw.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let Some(hex_part) = s.strip_prefix("sha256:") else {
        return Err(GatewayError::Embed(format!(
            "unsupported asset digest format {s:?} (expected sha256:<64-hex>)"
        )));
    };
    if hex_part.len() != 64 || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(GatewayError::Embed(format!(
            "malformed sha256 digest {s:?}"
        )));
    }
    Ok(Some(hex_part.to_ascii_lowercase()))
}

fn pick_asset_from_list(
    assets: &[Value],
    target_os: &str,
    target_arch: &str,
) -> Result<Option<SelectedReleaseAsset>, GatewayError> {
    let mut tier1: Option<&Value> = None;
    let mut tier2: Option<&Value> = None;
    let mut tier3: Option<&Value> = None;

    for asset in assets {
        let Some(name) = asset.get("name").and_then(Value::as_str) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if !lower.starts_with("llama-")
            || !lower.contains("-bin-")
            || !(lower.ends_with(".zip") || lower.ends_with(".tar.gz"))
            || is_excluded_accelerator_asset(&lower)
        {
            continue;
        }
        match (target_os, target_arch) {
            ("windows", "x86_64") => {
                if lower.contains("bin-win-cpu-x64.") && tier1.is_none() {
                    tier1 = Some(asset);
                } else if lower.contains("bin-win-avx2-x64.") && tier2.is_none() {
                    tier2 = Some(asset);
                } else if lower.contains("bin-win-")
                    && lower.contains("x64.")
                    && !lower.contains("arm64")
                    && tier3.is_none()
                {
                    tier3 = Some(asset);
                }
            }
            ("windows", "aarch64") => {
                if lower.contains("bin-win-cpu-arm64.") && tier1.is_none() {
                    tier1 = Some(asset);
                } else if lower.contains("bin-win-") && lower.contains("arm64.") && tier2.is_none()
                {
                    tier2 = Some(asset);
                }
            }
            ("linux", "x86_64") => {
                if lower.contains("bin-ubuntu-x64.tar.gz") && tier1.is_none() {
                    tier1 = Some(asset);
                } else if (lower.contains("bin-ubuntu-x64.") || lower.contains("bin-linux-x64."))
                    && tier2.is_none()
                {
                    tier2 = Some(asset);
                }
            }
            ("linux", "aarch64") => {
                if lower.contains("bin-ubuntu-arm64.tar.gz") && tier1.is_none() {
                    tier1 = Some(asset);
                } else if (lower.contains("bin-ubuntu-arm64.")
                    || lower.contains("bin-linux-arm64."))
                    && tier2.is_none()
                {
                    tier2 = Some(asset);
                }
            }
            ("macos", "aarch64") => {
                if lower.contains("bin-macos-arm64.tar.gz") && tier1.is_none() {
                    tier1 = Some(asset);
                } else if lower.contains("bin-macos-arm64.") && tier2.is_none() {
                    tier2 = Some(asset);
                }
            }
            ("macos", "x86_64") => {
                if lower.contains("bin-macos-x64.tar.gz") && tier1.is_none() {
                    tier1 = Some(asset);
                } else if lower.contains("bin-macos-x64.") && tier2.is_none() {
                    tier2 = Some(asset);
                }
            }
            _ => {}
        }
    }

    let Some(chosen) = tier1.or(tier2).or(tier3) else {
        return Ok(None);
    };
    let raw_name = chosen
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let name = sanitize_archive_asset_name(raw_name)?;
    let download_url = chosen
        .get("browser_download_url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GatewayError::Embed(format!("missing browser_download_url on {name}")))?
        .to_string();
    let size_bytes = chosen.get("size").and_then(Value::as_u64).unwrap_or(0);
    let sha256 = parse_optional_sha256_digest(chosen)?;
    Ok(Some(SelectedReleaseAsset {
        name,
        download_url,
        size_bytes,
        sha256,
    }))
}

fn sanitize_archive_asset_name(raw: &str) -> Result<String, GatewayError> {
    if raw.is_empty()
        || raw != raw.trim()
        || raw.starts_with('.')
        || raw.contains("..")
        || raw.contains(['/', '\\', '\0', '\r', '\n'])
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(GatewayError::Embed(format!(
            "unsafe release archive filename rejected: {raw:?}"
        )));
    }
    let lower = raw.to_ascii_lowercase();
    if !(lower.ends_with(".zip") || lower.ends_with(".tar.gz") || lower.ends_with(".tgz")) {
        return Err(GatewayError::Embed(format!(
            "unsafe release archive filename rejected: {raw:?}"
        )));
    }
    Ok(raw.to_string())
}

#[derive(Debug, Clone)]
pub struct ResolvedModelBlob {
    pub rfilename: String,
    pub leaf_name: String,
    pub size_bytes: u64,
    pub sha256: Option<String>,
}

/// Resolve the `.gguf` file metadata and optional LFS SHA-256 from a
/// HuggingFace `/api/models/<repo>?blobs=true` JSON payload.
pub fn select_gguf_blob(
    model_info: &Value,
    preset: EmbedderPreset,
) -> Result<ResolvedModelBlob, GatewayError> {
    let siblings = model_info
        .get("siblings")
        .and_then(Value::as_array)
        .ok_or_else(|| GatewayError::Embed("invalid model metadata: missing siblings".into()))?;
    let default_name = preset.default_gguf_filename().to_ascii_lowercase();
    let quant_lower = preset.quant().to_ascii_lowercase();

    let mut exact_match: Option<&Value> = None;
    let mut quant_candidates: Vec<&Value> = Vec::new();
    for sib in siblings {
        let Some(rfile) = sib.get("rfilename").and_then(Value::as_str) else {
            continue;
        };
        let lower = rfile.to_ascii_lowercase();
        if !lower.ends_with(".gguf") {
            continue;
        }
        let leaf_lower = lower.rsplit('/').next().unwrap_or(&lower);
        if !default_name.is_empty() && leaf_lower == default_name {
            exact_match = Some(sib);
            break;
        }
        if leaf_lower.contains(&quant_lower) && !leaf_lower.contains("-heads-") {
            quant_candidates.push(sib);
        }
    }
    quant_candidates.sort_by_key(|s| {
        s.get("rfilename")
            .and_then(Value::as_str)
            .map_or(usize::MAX, str::len)
    });

    let chosen = exact_match
        .or_else(|| quant_candidates.first().copied())
        .ok_or_else(|| {
            GatewayError::Embed(format!(
                "no matching {} .gguf file found in {}",
                preset.quant(),
                preset.model_id()
            ))
        })?;

    let rfilename = chosen
        .get("rfilename")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let leaf_name = sanitize_gguf_leaf_name(&rfilename)?;
    let size_bytes = chosen
        .get("size")
        .and_then(Value::as_u64)
        .or_else(|| chosen.pointer("/lfs/size").and_then(Value::as_u64))
        .unwrap_or_else(|| preset.approx_size_bytes());
    let raw_sha = chosen
        .pointer("/lfs/sha256")
        .and_then(Value::as_str)
        .or_else(|| chosen.get("sha256").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let sha256 = match raw_sha {
        Some(hex_str) => {
            if hex_str.len() != 64 || !hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(GatewayError::Embed(format!(
                    "malformed LFS sha256 digest on {leaf_name}: {hex_str:?}"
                )));
            }
            Some(hex_str.to_ascii_lowercase())
        }
        None => None,
    };

    Ok(ResolvedModelBlob {
        rfilename,
        leaf_name,
        size_bytes,
        sha256,
    })
}

fn sanitize_gguf_leaf_name(rfilename: &str) -> Result<String, GatewayError> {
    if rfilename.contains('\0') || rfilename.contains('\\') || rfilename.contains("..") {
        return Err(GatewayError::Embed(format!(
            "unsafe model filename rejected: {rfilename:?}"
        )));
    }
    let leaf = rfilename.rsplit('/').next().unwrap_or(rfilename).trim();
    if leaf.is_empty()
        || !leaf.to_ascii_lowercase().ends_with(".gguf")
        || leaf.contains(['/', '\\', '\0', '\r', '\n'])
        || leaf.starts_with('.')
    {
        return Err(GatewayError::Embed(format!(
            "invalid .gguf leaf filename: {leaf:?}"
        )));
    }
    Ok(leaf.to_string())
}

/// Query free disk space (in MiB) available to the current user at `target`.
/// Walks up parent directories if `target` does not exist yet.
pub fn probe_free_disk_mb(target: &Path) -> Option<u64> {
    let mut probe = target.to_path_buf();
    while !probe.exists() {
        if !probe.pop() {
            probe = PathBuf::from(".");
            break;
        }
    }
    probe_free_disk_mb_existing(&probe)
}

#[cfg(unix)]
fn probe_free_disk_mb_existing(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
    if rc != 0 {
        return None;
    }
    let block_size = if stat.f_frsize > 0 {
        stat.f_frsize as u128
    } else {
        stat.f_bsize as u128
    };
    let avail_bytes = (stat.f_bavail as u128).saturating_mul(block_size);
    Some((avail_bytes / (1024 * 1024)) as u64)
}

#[cfg(windows)]
fn probe_free_disk_mb_existing(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut free_avail: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_avail,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free_avail / (1024 * 1024))
}

#[cfg(not(any(unix, windows)))]
fn probe_free_disk_mb_existing(_path: &Path) -> Option<u64> {
    None
}

/// Query total physical system RAM in MiB.
pub fn probe_total_ram_mb() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/meminfo").ok()?;
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:") {
                let kb_str = rest.split_whitespace().next()?;
                let kb: u64 = kb_str.parse().ok()?;
                return Some(kb / 1024);
            }
        }
        None
    }
    #[cfg(target_os = "macos")]
    {
        let mut bytes: u64 = 0;
        let mut size = std::mem::size_of::<u64>();
        let name = b"hw.memsize\0";
        let rc = unsafe {
            libc::sysctlbyname(
                name.as_ptr().cast(),
                (&mut bytes as *mut u64).cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        (rc == 0 && bytes > 0).then_some(bytes / (1024 * 1024))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut mem: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        mem.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        let ok = unsafe { GlobalMemoryStatusEx(&mut mem) };
        (ok != 0 && mem.ullTotalPhys > 0).then_some(mem.ullTotalPhys / (1024 * 1024))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        None
    }
}

fn default_exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn default_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local).join("sfoltire");
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            return PathBuf::from(xdg).join("sfoltire");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("sfoltire");
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            return PathBuf::from(xdg).join("sfoltire");
        }
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("sfoltire");
        }
    }
    default_exe_dir().join("sfoltire-data")
}

fn is_trusted_download_host(lower_host: &str) -> bool {
    lower_host == "github.com"
        || lower_host == "api.github.com"
        || lower_host.ends_with(".github.com")
        || lower_host.ends_with(".githubusercontent.com")
        || lower_host == "huggingface.co"
        || lower_host.ends_with(".huggingface.co")
        || lower_host == "hf.co"
        || lower_host.ends_with(".hf.co")
        || lower_host.ends_with(".amazonaws.com")
        || lower_host.ends_with(".cloudfront.net")
}

fn is_url_safe_for_download(url: &reqwest::Url, allow_loopback_http: bool) -> bool {
    let Some(raw_host) = url.host_str() else {
        return false;
    };
    let host = raw_host.trim_end_matches('.');
    if host.is_empty() {
        return false;
    }
    if allow_loopback_http
        && url.scheme() == "http"
        && (host == "127.0.0.1"
            || host.eq_ignore_ascii_case("localhost")
            || host == "[::1]"
            || host == "::1")
    {
        return true;
    }
    if url.scheme() != "https" {
        return false;
    }
    let lower_host = host.to_ascii_lowercase();
    if lower_host == "localhost"
        || lower_host.ends_with(".localhost")
        || lower_host.ends_with(".local")
        || lower_host.ends_with(".internal")
    {
        return false;
    }
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        let canon = ip.to_canonical();
        if canon.is_loopback() || canon.is_unspecified() || canon.is_multicast() {
            return false;
        }
        match canon {
            IpAddr::V4(v4) => {
                if v4.is_private() || v4.is_link_local() {
                    return false;
                }
            }
            IpAddr::V6(v6) => {
                let oct = v6.octets();
                // Reject IPv6 Unique Local (`fc00::/7`), Link-Local (`fe80::/10`), and Site-Local (`fec0::/10`).
                if (oct[0] & 0xfe) == 0xfc
                    || (oct[0] == 0xfe && (oct[1] & 0xc0) == 0x80)
                    || (oct[0] == 0xfe && (oct[1] & 0xc0) == 0xc0)
                {
                    return false;
                }
            }
        }
        if !allow_loopback_http {
            return false;
        }
    }
    allow_loopback_http || is_trusted_download_host(&lower_host)
}

fn build_download_client(allow_loopback_http: bool) -> Result<reqwest::Client, GatewayError> {
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 8 {
            return attempt.error("too many redirects");
        }
        if !is_url_safe_for_download(attempt.url(), allow_loopback_http) {
            return attempt.error("blocked unsafe or non-HTTPS redirect target");
        }
        attempt.follow()
    });
    Ok(reqwest::Client::builder()
        .redirect(policy)
        .connect_timeout(Duration::from_secs(15))
        .user_agent(concat!("sfoltire-gateway/", env!("CARGO_PKG_VERSION")))
        .build()?)
}

pub async fn is_local_port_listening(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    tokio::time::timeout(
        Duration::from_millis(250),
        tokio::net::TcpStream::connect(addr),
    )
    .await
    .is_ok_and(|res| res.is_ok())
}

async fn is_host_port_listening(host: &str, port: u16) -> bool {
    if host == "127.0.0.1" {
        return is_local_port_listening(port).await;
    }
    tokio::time::timeout(
        Duration::from_millis(250),
        tokio::net::TcpStream::connect((host, port)),
    )
    .await
    .is_ok_and(|res| res.is_ok())
}

fn compute_file_sha256_blocking(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn normalize_archive_rel_path(path: &Path) -> Result<PathBuf, GatewayError> {
    use std::path::Component;
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => {
                let s = part.to_string_lossy();
                if s.contains('\0') {
                    return Err(GatewayError::Embed("rejected NUL in archive path".into()));
                }
                clean.push(part);
            }
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(GatewayError::Embed(
                    "rejected unsafe archive entry path traversal".into(),
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(GatewayError::Embed(
            "rejected empty archive entry path".into(),
        ));
    }
    Ok(clean)
}

fn validate_tar_symlink_stays_within_root(
    entry_rel_path: &Path,
    link_target: &Path,
) -> Result<(), GatewayError> {
    use std::path::Component;
    if link_target.is_absolute() {
        return Err(GatewayError::Embed(
            "rejected absolute symlink inside tar archive".into(),
        ));
    }
    let mut depth: isize = entry_rel_path
        .parent()
        .map(|p| p.components().count() as isize)
        .unwrap_or(0);
    for comp in link_target.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(part) => {
                if part.to_string_lossy().contains('\0') {
                    return Err(GatewayError::Embed("rejected NUL in tar symlink".into()));
                }
                depth += 1;
            }
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return Err(GatewayError::Embed(
                        "rejected tar symlink escaping destination directory".into(),
                    ));
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(GatewayError::Embed(
                    "rejected rooted tar symlink target".into(),
                ));
            }
        }
    }
    Ok(())
}

/// Extract a `.zip` or `.tar.gz` archive into `dest_dir` with strict path-traversal,
/// symlink-escape, and bounded decompression-size guards, returning the extracted
/// regular `llama-server` executable.
pub fn extract_llama_archive_blocking(
    archive_path: &Path,
    archive_name: &str,
    dest_dir: &Path,
) -> Result<PathBuf, GatewayError> {
    std::fs::create_dir_all(dest_dir)?;
    let lower = archive_name.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        let file = std::fs::File::open(archive_path)?;
        let gz = flate2::read::GzDecoder::new(file);
        let mut archive = tar::Archive::new(gz);
        let mut total_bytes = 0u64;
        for entry_res in archive
            .entries()
            .map_err(|e| GatewayError::Embed(format!("invalid tar.gz archive: {e}")))?
        {
            let mut entry =
                entry_res.map_err(|e| GatewayError::Embed(format!("corrupt tar entry: {e}")))?;
            let entry_type = entry.header().entry_type();
            if entry_type.is_block_special()
                || entry_type.is_character_special()
                || entry_type.is_fifo()
            {
                return Err(GatewayError::Embed(
                    "rejected special device entry inside tar archive".into(),
                ));
            }
            let raw_path = entry
                .path()
                .map_err(|e| GatewayError::Embed(format!("invalid tar entry path: {e}")))?
                .into_owned();
            // Skip archive root `.` directory entries cleanly.
            if raw_path == Path::new(".") || raw_path == Path::new("./") {
                continue;
            }
            let clean_rel = normalize_archive_rel_path(&raw_path)?;
            if entry_type.is_symlink() {
                let target = entry
                    .link_name()
                    .map_err(|e| GatewayError::Embed(format!("invalid tar symlink: {e}")))?
                    .ok_or_else(|| GatewayError::Embed("missing tar symlink target".into()))?;
                validate_tar_symlink_stays_within_root(&clean_rel, &target)?;
            } else if entry_type.is_hard_link() {
                let target = entry
                    .link_name()
                    .map_err(|e| GatewayError::Embed(format!("invalid tar hardlink: {e}")))?
                    .ok_or_else(|| GatewayError::Embed("missing tar hardlink target".into()))?;
                let _ = normalize_archive_rel_path(&target)?;
            }
            total_bytes = total_bytes.saturating_add(entry.size());
            if total_bytes > MAX_ARCHIVE_EXTRACT_BYTES {
                return Err(GatewayError::Embed(
                    "archive exceeds maximum allowed extraction size".into(),
                ));
            }
            let unpacked = entry
                .unpack_in(dest_dir)
                .map_err(|e| GatewayError::Embed(format!("failed to unpack tar entry: {e}")))?;
            if !unpacked {
                return Err(GatewayError::Embed(
                    "rejected unsafe tar entry path traversal".into(),
                ));
            }
        }
    } else if lower.ends_with(".zip") {
        let file = std::fs::File::open(archive_path)?;
        let mut zip = zip::ZipArchive::new(file)
            .map_err(|e| GatewayError::Embed(format!("invalid zip archive: {e}")))?;
        let mut total_bytes = 0u64;
        for idx in 0..zip.len() {
            let mut entry = zip
                .by_index(idx)
                .map_err(|e| GatewayError::Embed(format!("corrupt zip entry: {e}")))?;
            let Some(rel_path) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
                return Err(GatewayError::Embed(
                    "rejected unsafe zip entry path traversal".into(),
                ));
            };
            if entry.is_symlink() {
                return Err(GatewayError::Embed(
                    "rejected symlink inside zip archive".into(),
                ));
            }
            let out_path = dest_dir.join(&rel_path);
            if entry.is_dir() {
                std::fs::create_dir_all(&out_path)?;
                continue;
            }
            if entry.size() > MAX_ARCHIVE_EXTRACT_BYTES.saturating_sub(total_bytes) {
                return Err(GatewayError::Embed(
                    "zip archive exceeds maximum allowed extraction size".into(),
                ));
            }
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let remaining = MAX_ARCHIVE_EXTRACT_BYTES.saturating_sub(total_bytes);
            let mut out_file = std::fs::File::create(&out_path)?;
            let copied = {
                let mut bounded = (&mut entry).take(remaining.saturating_add(1));
                std::io::copy(&mut bounded, &mut out_file)?
            };
            total_bytes = total_bytes.saturating_add(copied);
            if total_bytes > MAX_ARCHIVE_EXTRACT_BYTES {
                drop(out_file);
                let _ = std::fs::remove_file(&out_path);
                return Err(GatewayError::Embed(
                    "zip archive exceeds maximum allowed extraction size".into(),
                ));
            }
            out_file.sync_all()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = entry.unix_mode().unwrap_or(0o644);
                let is_server = out_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n == "llama-server" || n == "llama-server.exe");
                let final_mode = if is_server || (mode & 0o111 != 0) {
                    0o755
                } else {
                    0o644
                };
                let _ = std::fs::set_permissions(
                    &out_path,
                    std::fs::Permissions::from_mode(final_mode),
                );
            }
        }
    } else {
        return Err(GatewayError::Embed(format!(
            "unsupported archive extension: {archive_name}"
        )));
    }

    find_llama_server_in_dir(dest_dir, 5).ok_or_else(|| {
        GatewayError::Embed(format!(
            "llama-server binary not found after extracting {archive_name}"
        ))
    })
}

fn llama_binary_names() -> &'static [&'static str] {
    if cfg!(windows) {
        &["llama-server.exe", "llama-server"]
    } else {
        &["llama-server"]
    }
}

fn is_regular_non_symlink_file(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

fn is_regular_non_symlink_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_dir())
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn find_llama_server_in_dir(root: &Path, max_depth: usize) -> Option<PathBuf> {
    if !is_regular_non_symlink_dir(root) {
        return None;
    }
    for name in llama_binary_names() {
        let direct = root.join(name);
        if is_regular_non_symlink_file(&direct) {
            #[cfg(unix)]
            if !is_executable_file(&direct) {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&direct, std::fs::Permissions::from_mode(0o755));
            }
            return Some(direct);
        }
    }
    if max_depth == 0 {
        return None;
    }
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if is_regular_non_symlink_dir(&path) {
            if let Some(found) = find_llama_server_in_dir(&path, max_depth - 1) {
                return Some(found);
            }
        }
    }
    None
}

pub fn write_embedder_json_atomic(
    exe_dir: &Path,
    data_dir: &Path,
    descriptor: &EmbedderJsonDescriptor,
) -> Result<PathBuf, GatewayError> {
    let payload = serde_json::to_string_pretty(descriptor)?;
    match write_atomic_file(&exe_dir.join("embedder.json"), payload.as_bytes()) {
        Ok(()) => Ok(exe_dir.join("embedder.json")),
        Err(primary_err) => {
            // If `exe_dir` is a system-wide read-only prefix (e.g. `/usr/local/bin`
            // on Linux/macOS), fall back to `data_dir/embedder.json`.
            std::fs::create_dir_all(data_dir)?;
            let fallback = data_dir.join("embedder.json");
            write_atomic_file(&fallback, payload.as_bytes()).map_err(|_| primary_err)?;
            Ok(fallback)
        }
    }
}

fn write_atomic_file(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let part = PathBuf::from(format!("{}.part", target.display()));
    let _ = std::fs::remove_file(&part);
    {
        let mut f = std::fs::File::create(&part)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    match std::fs::rename(&part, target) {
        Ok(()) => Ok(()),
        Err(err) => {
            #[cfg(windows)]
            {
                if target.exists() {
                    let _ = std::fs::remove_file(target);
                }
                if std::fs::rename(&part, target).is_ok() {
                    return Ok(());
                }
            }
            let _ = std::fs::remove_file(&part);
            Err(err)
        }
    }
}

#[derive(Debug, Clone)]
pub struct EmbedderManagerOptions {
    pub exe_dir: PathBuf,
    pub data_dir: PathBuf,
    pub embedder_port: u16,
    pub github_api_base_url: String,
    pub huggingface_base_url: String,
    pub ollama_base_url: String,
    pub target_os: String,
    pub target_arch: String,
    pub in_docker_override: Option<bool>,
    pub free_disk_mb_override: Option<u64>,
    pub total_ram_mb_override: Option<u64>,
    pub skip_system_llama_lookup: bool,
    pub allow_loopback_http_for_tests: bool,
}

impl Default for EmbedderManagerOptions {
    fn default() -> Self {
        Self {
            exe_dir: default_exe_dir(),
            data_dir: default_data_dir(),
            embedder_port: DEFAULT_EMBEDDER_PORT,
            github_api_base_url: "https://api.github.com".to_string(),
            huggingface_base_url: "https://huggingface.co".to_string(),
            ollama_base_url: "http://127.0.0.1:11434".to_string(),
            target_os: std::env::consts::OS.to_string(),
            target_arch: std::env::consts::ARCH.to_string(),
            in_docker_override: None,
            free_disk_mb_override: None,
            total_ram_mb_override: None,
            skip_system_llama_lookup: false,
            allow_loopback_http_for_tests: false,
        }
    }
}

struct StatusProgress {
    state: EmbedderInstallState,
    active_preset: Option<String>,
    model_id: Option<String>,
    bytes_downloaded: u64,
    bytes_total: u64,
    pct: f32,
    message: String,
    in_flight: bool,
    run_id: u64,
    cancel_tx: Option<watch::Sender<bool>>,
    part_files: Vec<PathBuf>,
}

impl Default for StatusProgress {
    fn default() -> Self {
        Self {
            state: EmbedderInstallState::Idle,
            active_preset: None,
            model_id: None,
            bytes_downloaded: 0,
            bytes_total: 0,
            pct: 0.0,
            message: String::new(),
            in_flight: false,
            run_id: 0,
            cancel_tx: None,
            part_files: Vec::new(),
        }
    }
}

struct ManagedChildEntry {
    run_id: Option<u64>,
    port: u16,
    child: tokio::process::Child,
}

pub struct EmbedderManager {
    opts: Mutex<EmbedderManagerOptions>,
    progress: Mutex<StatusProgress>,
    op_lock: tokio::sync::Mutex<()>,
    task_handle: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    managed_child: tokio::sync::Mutex<Option<ManagedChildEntry>>,
    ollama_probe_cache: Mutex<Option<(Instant, bool)>>,
    local_discovery_cache: Mutex<Option<(Instant, Vec<DetectedLocalEmbedder>)>>,
    local_llm_discovery_cache: Mutex<Option<(Instant, Vec<DetectedLocalLlm>)>>,
}

impl Default for EmbedderManager {
    fn default() -> Self {
        Self::new(EmbedderManagerOptions::default())
    }
}

impl EmbedderManager {
    pub fn new(opts: EmbedderManagerOptions) -> Self {
        Self {
            opts: Mutex::new(opts),
            progress: Mutex::new(StatusProgress::default()),
            op_lock: tokio::sync::Mutex::new(()),
            task_handle: tokio::sync::Mutex::new(None),
            managed_child: tokio::sync::Mutex::new(None),
            ollama_probe_cache: Mutex::new(None),
            local_discovery_cache: Mutex::new(None),
            local_llm_discovery_cache: Mutex::new(None),
        }
    }

    /// Replace manager options (used by integration tests to inject wiremock URLs,
    /// scratch directories, Docker flags, or synthetic disk/RAM readings).
    pub fn configure_for_tests(&self, opts: EmbedderManagerOptions) {
        if let Ok(mut g) = self.opts.lock() {
            *g = opts;
        }
        if let Ok(mut c) = self.ollama_probe_cache.lock() {
            *c = None;
        }
        if let Ok(mut d) = self.local_discovery_cache.lock() {
            *d = None;
        }
        if let Ok(mut l) = self.local_llm_discovery_cache.lock() {
            *l = None;
        }
    }

    pub fn options_snapshot(&self) -> EmbedderManagerOptions {
        self.opts.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn is_in_docker(&self) -> bool {
        let opts = self.options_snapshot();
        opts.in_docker_override.unwrap_or_else(detect_in_docker)
    }

    pub fn free_disk_mb(&self) -> Option<u64> {
        let opts = self.options_snapshot();
        opts.free_disk_mb_override
            .or_else(|| probe_free_disk_mb(&opts.data_dir))
            .or_else(|| probe_free_disk_mb(&opts.exe_dir))
    }

    pub fn total_ram_mb(&self) -> Option<u64> {
        let opts = self.options_snapshot();
        opts.total_ram_mb_override.or_else(probe_total_ram_mb)
    }

    /// True while an in-UI download/extraction/launch pipeline is actively running.
    pub fn is_install_in_flight(&self) -> bool {
        self.progress
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .in_flight
    }

    async fn managed_child_matches_url(&self, target_url: &str) -> bool {
        let mut guard = self.managed_child.lock().await;
        let Some(entry) = guard.as_mut() else {
            return false;
        };
        if !matches!(entry.child.try_wait(), Ok(None)) {
            *guard = None;
            return false;
        }
        let managed_url = format!("http://127.0.0.1:{}/v1", entry.port);
        crate::config::same_host_port(&managed_url, target_url)
    }

    fn remove_saved_embedder_json_files(&self) {
        let opts = self.options_snapshot();
        let _ = std::fs::remove_file(opts.exe_dir.join("embedder.json"));
        let _ = std::fs::remove_file(opts.data_dir.join("embedder.json"));
    }

    /// Stop any gateway-managed `llama-server` child and remove stale `embedder.json`
    /// descriptors when adopting an external embedder so reboot/tray supervision will
    /// never respawn a competing local worker on the old port.
    async fn stop_managed_embedder_if_external(&self, target_url: &str) {
        if self.managed_child_matches_url(target_url).await {
            return;
        }
        self.terminate_managed_child().await;
        self.remove_saved_embedder_json_files();
    }

    /// Keep managed `llama-server` child and `embedder.json` coherent when settings
    /// are edited manually via `POST /v1/settings` (e.g., disabling vectors or
    /// pointing `embed_url` at a different host/port).
    pub async fn reconcile_managed_child_for_config(&self, cfg: &Config) {
        if !cfg.embed_enabled {
            self.terminate_managed_child().await;
            return;
        }
        if !self.managed_child_matches_url(&cfg.embed_url).await {
            self.terminate_managed_child().await;
        }
        let opts = self.options_snapshot();
        let saved_raw = std::fs::read_to_string(opts.exe_dir.join("embedder.json"))
            .or_else(|_| std::fs::read_to_string(opts.data_dir.join("embedder.json")));
        if let Ok(raw) = saved_raw {
            if let Some(desc) = parse_embedder_json(&raw) {
                let saved_url = format!("http://127.0.0.1:{}/v1", desc.port);
                if !crate::config::same_host_port(&saved_url, &cfg.embed_url) {
                    self.remove_saved_embedder_json_files();
                }
            }
        }
    }

    /// PID of the currently running gateway-spawned `llama-server` child, if any.
    pub async fn managed_child_pid(&self) -> Option<u32> {
        let mut guard = self.managed_child.lock().await;
        if let Some(entry) = guard.as_mut() {
            if matches!(entry.child.try_wait(), Ok(None)) {
                return entry.child.id();
            }
            *guard = None;
        }
        None
    }

    async fn detect_ollama(&self, http: &reqwest::Client) -> bool {
        if self.is_in_docker() {
            return false;
        }
        if let Ok(guard) = self.ollama_probe_cache.lock() {
            if let Some((at, ok)) = *guard {
                if at.elapsed() < Duration::from_secs(5) {
                    return ok;
                }
            }
        }
        let base = self.options_snapshot().ollama_base_url;
        let url = format!("{}/api/tags", base.trim_end_matches('/'));
        let ok = http
            .get(url)
            .timeout(Duration::from_millis(450))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success());
        if let Ok(mut guard) = self.ollama_probe_cache.lock() {
            *guard = Some((Instant::now(), ok));
        }
        ok
    }

    async fn probe_local_dedicated_embedder(
        http: &reqwest::Client,
        port: u16,
    ) -> Option<DetectedLocalEmbedder> {
        Self::probe_dedicated_embedder_at(http, "127.0.0.1", port).await
    }

    async fn probe_dedicated_embedder_at(
        http: &reqwest::Client,
        host: &str,
        port: u16,
    ) -> Option<DetectedLocalEmbedder> {
        if !is_host_port_listening(host, port).await {
            return None;
        }
        let root = format!("http://{host}:{port}");
        let v1_url = format!("{root}/v1");
        let mut model_id: Option<String> = None;
        let mut dim: usize = 1024;
        let mut health_ok = false;

        if let Ok(resp) = http
            .get(format!("{root}/health"))
            .timeout(Duration::from_millis(450))
            .send()
            .await
        {
            if resp.status().is_success() {
                health_ok = true;
                if let Ok(body) = resp.json::<Value>().await {
                    model_id = body
                        .get("model")
                        .or_else(|| body.get("model_id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    if let Some(d) = body.get("dimensions").and_then(Value::as_u64) {
                        dim = usize::try_from(d).unwrap_or(1024);
                    }
                }
            }
        }

        if model_id.is_none() {
            if let Ok(resp) = http
                .get(format!("{v1_url}/models"))
                .timeout(Duration::from_millis(450))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(body) = resp.json::<Value>().await {
                        if let Some(arr) = body.get("data").and_then(Value::as_array) {
                            // Only treat `/v1/models` alone (without `/health` 200) as a
                            // dedicated embedder when the listed model looks like an
                            // embedding model or `/health` already succeeded.
                            for entry in arr {
                                let Some(id) = entry
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                else {
                                    continue;
                                };
                                let has_dim = entry.get("dimensions").and_then(Value::as_u64);
                                if health_ok
                                    || has_dim.is_some()
                                    || is_likely_embedding_model_name(id)
                                {
                                    model_id = Some(id.to_owned());
                                    if let Some(d) = has_dim {
                                        dim = usize::try_from(d).unwrap_or(1024);
                                    }
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }

        if model_id.is_none() && health_ok {
            if let Ok(resp) = http
                .get(format!("{root}/info"))
                .timeout(Duration::from_millis(450))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(body) = resp.json::<Value>().await {
                        model_id = body
                            .get("model_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned);
                    }
                }
            }
        }

        let resolved = model_id?;
        let sig = crate::embed::embed_space_signature(&resolved);
        let matching_preset = match_preset_for_signature(Some(&sig), &v1_url);
        let runtime = if port == 8084 {
            "TEI / Dedicated"
        } else {
            "Dedicated 1024d"
        };
        Some(DetectedLocalEmbedder {
            url: v1_url,
            runtime: runtime.to_string(),
            model_id: resolved,
            recommended_model: "auto".to_string(),
            dim,
            space_signature: sig,
            matching_preset,
            is_active: false,
        })
    }

    async fn probe_lmstudio_embedders_at(
        http: &reqwest::Client,
        host: &str,
        port: u16,
    ) -> Vec<DetectedLocalEmbedder> {
        if !is_host_port_listening(host, port).await {
            return Vec::new();
        }
        let v1_url = format!("http://{host}:{port}/v1");
        let Ok(resp) = http
            .get(format!("{v1_url}/models"))
            .timeout(Duration::from_millis(450))
            .send()
            .await
        else {
            return Vec::new();
        };
        if !resp.status().is_success() {
            return Vec::new();
        }
        let Ok(body) = resp.json::<Value>().await else {
            return Vec::new();
        };
        let Some(arr) = body.get("data").and_then(Value::as_array) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in arr {
            let Some(id) = entry
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if !is_likely_embedding_model_name(id) {
                continue;
            }
            let dim = entry
                .get("dimensions")
                .and_then(Value::as_u64)
                .and_then(|d| usize::try_from(d).ok())
                .unwrap_or(1024);
            let sig = crate::embed::embed_space_signature(id);
            let matching_preset = match_preset_for_signature(Some(&sig), &v1_url);
            out.push(DetectedLocalEmbedder {
                url: v1_url.clone(),
                runtime: "LM Studio".to_string(),
                model_id: id.to_string(),
                recommended_model: id.to_string(),
                dim,
                space_signature: sig,
                matching_preset,
                is_active: false,
            });
        }
        out
    }

    async fn probe_ollama_embedders_at(
        http: &reqwest::Client,
        ollama_base: String,
    ) -> (bool, Vec<DetectedLocalEmbedder>) {
        let tags_url = format!("{ollama_base}/api/tags");
        let Ok(resp) = http
            .get(&tags_url)
            .timeout(Duration::from_millis(450))
            .send()
            .await
        else {
            return (false, Vec::new());
        };
        if !resp.status().is_success() {
            return (false, Vec::new());
        }
        let mut out = Vec::new();
        if let Ok(body) = resp.json::<Value>().await {
            if let Some(models) = body.get("models").and_then(Value::as_array) {
                let ollama_v1 = format!("{ollama_base}/v1");
                for m in models {
                    let Some(name) = m
                        .get("name")
                        .or_else(|| m.get("model"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    if is_likely_embedding_model_name(name) {
                        let sig = crate::embed::embed_space_signature(name);
                        let matching_preset = match_preset_for_signature(Some(&sig), &ollama_v1);
                        out.push(DetectedLocalEmbedder {
                            url: ollama_v1.clone(),
                            runtime: "Ollama".to_string(),
                            model_id: name.to_string(),
                            recommended_model: name.to_string(),
                            dim: 1024,
                            space_signature: sig,
                            matching_preset,
                            is_active: false,
                        });
                    }
                }
            }
        }
        (true, out)
    }

    pub async fn detect_local_embedders(
        &self,
        http: &reqwest::Client,
        force_refresh: bool,
    ) -> Vec<DetectedLocalEmbedder> {
        let in_docker = self.is_in_docker();
        if !force_refresh {
            if let Ok(guard) = self.local_discovery_cache.lock() {
                if let Some((at, ref cached)) = *guard {
                    if at.elapsed() < Duration::from_secs(5) {
                        return cached.clone();
                    }
                }
            }
        }

        let opts = self.options_snapshot();
        let candidate_hosts = local_discovery_hosts(in_docker);
        let mut candidate_ports = vec![opts.embedder_port];
        for extra_port in [8084u16, 8085u16] {
            if !candidate_ports.contains(&extra_port) {
                candidate_ports.push(extra_port);
            }
        }

        let mut dedicated_futs = Vec::new();
        for &port in &candidate_ports {
            for &host in candidate_hosts {
                dedicated_futs.push(async move {
                    (
                        port,
                        Self::probe_dedicated_embedder_at(http, host, port).await,
                    )
                });
            }
        }

        let mut lmstudio_futs = Vec::new();
        for &host in candidate_hosts {
            lmstudio_futs.push(Self::probe_lmstudio_embedders_at(http, host, 1234));
        }

        let mut ollama_bases = vec![opts.ollama_base_url.trim_end_matches('/').to_string()];
        if in_docker {
            for host in ["host.docker.internal", "host.containers.internal"] {
                let container_ollama = format!("http://{host}:11434");
                if !ollama_bases.iter().any(|b| b == &container_ollama) {
                    ollama_bases.push(container_ollama);
                }
            }
        }
        let ollama_futs = ollama_bases
            .into_iter()
            .map(|base| Self::probe_ollama_embedders_at(http, base));

        // Run all local TCP/HTTP probes concurrently so worst-case latency stays
        // bounded (~450ms) on Windows, macOS, Linux, and Docker bridge hosts.
        let (dedicated_res, lmstudio_res, ollama_res) = tokio::join!(
            futures_util::future::join_all(dedicated_futs),
            futures_util::future::join_all(lmstudio_futs),
            futures_util::future::join_all(ollama_futs),
        );

        let mut found = Vec::new();
        let mut seen_dedicated: std::collections::HashSet<(u16, String)> =
            std::collections::HashSet::new();
        for (port, maybe_det) in dedicated_res {
            if let Some(det) = maybe_det {
                if seen_dedicated.insert((port, det.space_signature.clone())) {
                    found.push(det);
                }
            }
        }

        let mut seen_multi: std::collections::HashSet<(String, String, String)> =
            std::collections::HashSet::new();
        for batch in lmstudio_res {
            for det in batch {
                if seen_multi.insert((
                    det.runtime.clone(),
                    det.model_id.clone(),
                    det.space_signature.clone(),
                )) {
                    found.push(det);
                }
            }
        }

        for (ok, batch) in ollama_res {
            if ok && !in_docker {
                if let Ok(mut guard) = self.ollama_probe_cache.lock() {
                    *guard = Some((Instant::now(), true));
                }
            }
            for det in batch {
                if seen_multi.insert((
                    det.runtime.clone(),
                    det.model_id.clone(),
                    det.space_signature.clone(),
                )) {
                    found.push(det);
                }
            }
        }

        if let Ok(mut guard) = self.local_discovery_cache.lock() {
            *guard = Some((Instant::now(), found.clone()));
        }
        found
    }

    async fn probe_local_openai_llm_at(
        http: &reqwest::Client,
        host: &str,
        port: u16,
        default_runtime: &'static str,
    ) -> Option<DetectedLocalLlm> {
        if !is_host_port_listening(host, port).await {
            return None;
        }
        let root = format!("http://{host}:{port}");
        let v1_url = format!("{root}/v1");

        // Concurrently probe `/health` to reject sibling `sfoltire` gateways (which
        // also expose `/v1/models` and would otherwise create a proxy feedback loop).
        let sibling_check = async {
            let Ok(resp) = http
                .get(format!("{root}/health"))
                .timeout(Duration::from_millis(300))
                .send()
                .await
            else {
                return false;
            };
            if !resp.status().is_success() {
                return false;
            }
            resp.json::<Value>()
                .await
                .is_ok_and(|body| is_sfoltire_gateway_health(&body))
        };

        let models_check = async {
            // TabbyAPI exposes active model + `parameters.max_seq_len` on `/v1/model`.
            if matches!(port, 5000 | 8080) {
                if let Ok(resp) = http
                    .get(format!("{v1_url}/model"))
                    .timeout(Duration::from_millis(450))
                    .send()
                    .await
                {
                    if resp.status().is_success() {
                        if let Ok(body) = resp.json::<Value>().await {
                            if let Some(id) = body
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty() && !is_likely_embedding_model_name(s))
                            {
                                return Some(DetectedLocalLlm {
                                    url: v1_url.clone(),
                                    runtime: "TabbyAPI",
                                    model_id: id.to_string(),
                                    max_ctx: extract_max_ctx_from_model_json(&body),
                                    model_count: 1,
                                    is_active: false,
                                });
                            }
                        }
                    }
                }
            }

            let resp = http
                .get(format!("{v1_url}/models"))
                .timeout(Duration::from_millis(450))
                .send()
                .await
                .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let body = resp.json::<Value>().await.ok()?;
            let arr = body.get("data").and_then(Value::as_array)?;
            let mut chat_models: Vec<(String, Option<usize>)> = Vec::new();
            for entry in arr {
                let Some(id) = entry
                    .get("id")
                    .or_else(|| entry.get("model"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                if is_likely_embedding_model_name(id) {
                    continue;
                }
                chat_models.push((id.to_string(), extract_max_ctx_from_model_json(entry)));
            }
            let (first_id, first_ctx) = chat_models.first()?.clone();
            Some(DetectedLocalLlm {
                url: v1_url.clone(),
                runtime: default_runtime,
                model_id: first_id,
                max_ctx: first_ctx,
                model_count: chat_models.len(),
                is_active: false,
            })
        };

        let (is_sibling_sfoltire, detected) = tokio::join!(sibling_check, models_check);
        if is_sibling_sfoltire {
            return None;
        }
        detected
    }

    async fn probe_local_ollama_llm_at(
        http: &reqwest::Client,
        ollama_base: String,
    ) -> Option<DetectedLocalLlm> {
        let tags_url = format!("{ollama_base}/api/tags");
        let resp = http
            .get(&tags_url)
            .timeout(Duration::from_millis(450))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let body = resp.json::<Value>().await.ok()?;
        let models = body.get("models").and_then(Value::as_array)?;
        let chat_names: Vec<String> = models
            .iter()
            .filter_map(|m| {
                m.get("name")
                    .or_else(|| m.get("model"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !is_likely_embedding_model_name(s))
                    .map(str::to_owned)
            })
            .collect();
        let first = chat_names.first()?.clone();
        Some(DetectedLocalLlm {
            url: format!("{ollama_base}/v1"),
            runtime: "Ollama",
            model_id: first,
            max_ctx: None,
            model_count: chat_names.len(),
            is_active: false,
        })
    }

    /// Discover OpenAI-compatible local LLM servers running on this machine (or
    /// `host.docker.internal` inside Docker): TabbyAPI, llama.cpp, LM Studio, vLLM,
    /// and Ollama. Excludes the gateway's own bind port and embedding-only endpoints.
    pub async fn detect_local_llms(
        &self,
        http: &reqwest::Client,
        gateway_port: u16,
        force_refresh: bool,
    ) -> Vec<DetectedLocalLlm> {
        let in_docker = self.is_in_docker();
        if !force_refresh {
            if let Ok(guard) = self.local_llm_discovery_cache.lock() {
                if let Some((at, ref cached)) = *guard {
                    if at.elapsed() < Duration::from_secs(5) {
                        return cached.clone();
                    }
                }
            }
        }

        let opts = self.options_snapshot();
        let candidate_hosts = local_discovery_hosts(in_docker);

        let mut openai_futs = Vec::new();
        for &(runtime_label, port) in LOCAL_LLM_DISCOVERY_PORTS {
            if port == gateway_port || port == opts.embedder_port {
                continue;
            }
            for &host in candidate_hosts {
                openai_futs.push(async move {
                    (
                        port,
                        Self::probe_local_openai_llm_at(http, host, port, runtime_label).await,
                    )
                });
            }
        }

        let mut ollama_bases = vec![opts.ollama_base_url.trim_end_matches('/').to_string()];
        if in_docker {
            for host in ["host.docker.internal", "host.containers.internal"] {
                let container_ollama = format!("http://{host}:11434");
                if !ollama_bases.iter().any(|b| b == &container_ollama) {
                    ollama_bases.push(container_ollama);
                }
            }
        }
        let ollama_futs = ollama_bases
            .into_iter()
            .map(|base| Self::probe_local_ollama_llm_at(http, base));

        let (openai_res, ollama_res) = tokio::join!(
            futures_util::future::join_all(openai_futs),
            futures_util::future::join_all(ollama_futs),
        );

        let mut found = Vec::new();
        let mut seen: std::collections::HashSet<(u16, String)> = std::collections::HashSet::new();
        for (port, maybe_llm) in openai_res {
            if let Some(llm) = maybe_llm {
                if seen.insert((port, llm.model_id.clone())) {
                    found.push(llm);
                }
            }
        }
        for llm in ollama_res.into_iter().flatten() {
            if seen.insert((11434, llm.model_id.clone())) {
                found.push(llm);
            }
        }

        if let Ok(mut guard) = self.local_llm_discovery_cache.lock() {
            *guard = Some((Instant::now(), found.clone()));
        }
        found
    }

    /// Unified local service inventory for the Settings modal (`GET /v1/local-services`).
    pub async fn local_services_json(&self, gw: &Gateway, force_refresh: bool) -> Value {
        let cfg = gw.config();
        let in_docker = self.is_in_docker();
        let (embed_tel, mut embedders, mut llms) = tokio::join!(
            tokio::time::timeout(Duration::from_millis(900), gw.embed_telemetry(false)),
            self.detect_local_embedders(&gw.http, force_refresh),
            self.detect_local_llms(&gw.http, cfg.bind.port(), force_refresh),
        );
        let embed_tel = embed_tel.unwrap_or_default();
        let currently_healthy = cfg.embed_enabled && embed_tel.ok;
        let active_sig = currently_healthy
            .then(|| embed_tel.space_signature.clone())
            .flatten();

        for det in &mut embedders {
            det.is_active = currently_healthy
                && crate::config::same_host_port(&cfg.embed_url, &det.url)
                && (det.recommended_model == "auto"
                    || active_sig.as_deref() == Some(det.space_signature.as_str()));
        }
        for llm in &mut llms {
            llm.is_active = crate::config::same_host_port(&cfg.upstream_url, &llm.url);
        }

        json!({
            "in_docker": in_docker,
            "active_upstream_url": cfg.upstream_url,
            "active_embed_url": cfg.embed_url,
            "embedders": embedders,
            "llms": llms,
        })
    }

    pub async fn status_json(&self, gw: &Gateway) -> Value {
        let cfg = gw.config();
        let in_docker = self.is_in_docker();
        let free_disk_mb = self.free_disk_mb();
        let total_ram_mb = self.total_ram_mb();
        let low_ram_advisory = total_ram_mb.is_some_and(|mb| mb > 0 && mb < LOW_RAM_ADVISORY_MB);
        let (ollama_detected, embed_tel, mut detected_local) = tokio::join!(
            self.detect_ollama(&gw.http),
            tokio::time::timeout(Duration::from_millis(1200), gw.embed_telemetry(false)),
            self.detect_local_embedders(&gw.http, false),
        );
        let embed_tel = embed_tel.unwrap_or_default();
        let currently_healthy = cfg.embed_enabled && embed_tel.ok;
        let active_model_id = currently_healthy
            .then(|| {
                embed_tel
                    .resolved_model
                    .clone()
                    .or_else(|| embed_tel.model.clone())
            })
            .flatten();
        let active_space_signature = currently_healthy
            .then(|| embed_tel.space_signature.clone())
            .flatten();
        let active_matching_preset = if currently_healthy {
            match_preset_for_signature(active_space_signature.as_deref(), &cfg.embed_url)
        } else {
            None
        };
        for det in &mut detected_local {
            det.is_active = currently_healthy
                && crate::config::same_host_port(&cfg.embed_url, &det.url)
                && (det.recommended_model == "auto"
                    || active_space_signature.as_deref() == Some(det.space_signature.as_str()));
        }

        let (
            raw_state,
            mut active_preset,
            mut model_id,
            mut bytes_downloaded,
            mut bytes_total,
            mut pct,
            mut message,
        ) = {
            let g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
            (
                g.state,
                g.active_preset.clone(),
                g.model_id.clone(),
                g.bytes_downloaded,
                g.bytes_total,
                g.pct,
                g.message.clone(),
            )
        };

        // A canceled (or never-started) install must NOT mask an embedder that is
        // already healthy: report it as `ready` so the UI collapses into the active row.
        let effective_state = if currently_healthy && raw_state == EmbedderInstallState::Canceled {
            active_preset = active_matching_preset.map(str::to_owned);
            model_id = active_model_id.clone();
            bytes_downloaded = 0;
            bytes_total = 0;
            pct = 100.0;
            message.clear();
            EmbedderInstallState::Ready
        } else if raw_state == EmbedderInstallState::Idle {
            if currently_healthy {
                if model_id.is_none() {
                    model_id = active_model_id.clone();
                }
                pct = 100.0;
                EmbedderInstallState::Ready
            } else if in_docker && cfg.embed_enabled && !embed_tel.ok {
                if message.is_empty() {
                    message = format!("Waiting for Docker embedder ({})", cfg.embed_url);
                }
                EmbedderInstallState::Starting
            } else {
                EmbedderInstallState::Idle
            }
        } else {
            raw_state
        };

        json!({
            "in_docker": in_docker,
            "state": effective_state.as_str(),
            "preset": active_preset,
            "model_id": model_id,
            "active_model_id": active_model_id,
            "active_space_signature": active_space_signature,
            "active_matching_preset": active_matching_preset,
            "detected_local_embedders": detected_local,
            "bytes_downloaded": bytes_downloaded,
            "bytes_total": bytes_total,
            "pct": (pct * 10.0).round() / 10.0,
            "message": message,
            "free_disk_mb": free_disk_mb,
            "min_required_disk_mb": MIN_FREE_DISK_MB,
            "total_ram_mb": total_ram_mb,
            "low_ram_advisory": low_ram_advisory,
            "ollama_detected": ollama_detected,
            "embedder_ok": embed_tel.ok,
            "embed_enabled": cfg.embed_enabled,
            "embed_url": cfg.embed_url,
            "allowlisted_models": EmbedderPreset::allowlisted_catalog(),
        })
    }

    pub async fn start_install(
        self: &Arc<Self>,
        gw: &Gateway,
        headers: &HeaderMap,
        peer: Option<SocketAddr>,
        req: InstallEmbedderRequest,
    ) -> Result<Value, GatewayError> {
        let cfg = gw.config();
        // When a bearer token is configured, validate it first.
        if cfg
            .api_token
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
        {
            ensure_embedder_action_authorized(&cfg, headers, peer)?;
        }
        // Guard 1: Docker guard (`in_docker == true` -> HTTP 400).
        if self.is_in_docker() {
            return Err(GatewayError::bad_request(
                "in-UI native embedder installation is disabled inside Docker; use the bundled embedder service or configure an external Embedder URL in Settings",
            ));
        }
        // Guard 2: Loopback peer or SFOLTIRE_API_TOKEN required when bound outside loopback.
        ensure_embedder_action_authorized(&cfg, headers, peer)?;

        // Guard 2: Strict allowlist validation (HTTP 400 on unknown preset).
        let preset = EmbedderPreset::parse(&req.preset)?;

        // Guard 3: Preflight free disk check (`>= 1536 MB` required).
        if let Some(free_mb) = self.free_disk_mb() {
            if free_mb < MIN_FREE_DISK_MB {
                return Err(GatewayError::bad_request(format!(
                    "insufficient free disk space: {free_mb} MB available, at least {MIN_FREE_DISK_MB} MB (1.5 GB) required"
                )));
            }
        }

        if preset == EmbedderPreset::OllamaQwen3 {
            let base = self.options_snapshot().ollama_base_url;
            let url = format!("{}/api/tags", base.trim_end_matches('/'));
            let reachable = gw
                .http
                .get(url)
                .timeout(Duration::from_secs(2))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success());
            if !reachable {
                return Err(GatewayError::bad_request(format!(
                    "local Ollama is not reachable at {base}; start Ollama first or pick a native GGUF preset"
                )));
            }
        }

        // Serialize start vs. cancel so a concurrent cancel + cleanup finishes
        // atomically before a new install can start (`JD-C-004`).
        let _op_guard = self.op_lock.lock().await;

        // Fast zero-download path: if the requested preset's model is ALREADY running
        // and healthy on the active endpoint (or discovered running locally on a real host),
        // adopt it immediately without re-downloading hundreds of MiB!
        {
            let g_busy = self
                .progress
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .in_flight;
            if g_busy {
                return Err(GatewayError::Conflict(
                    "an embedder installation is already in progress".to_string(),
                ));
            }
        }
        let live_tel = tokio::time::timeout(Duration::from_millis(900), gw.embed_telemetry(false))
            .await
            .unwrap_or_default();
        if cfg.embed_enabled
            && live_tel.ok
            && match_preset_for_signature(live_tel.space_signature.as_deref(), &cfg.embed_url)
                == Some(preset.as_str())
        {
            let active_label = live_tel
                .resolved_model
                .or(live_tel.model)
                .unwrap_or_else(|| preset.model_id().to_string());
            {
                let mut g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
                g.state = EmbedderInstallState::Ready;
                g.active_preset = Some(preset.as_str().to_string());
                g.model_id = Some(active_label.clone());
                g.bytes_downloaded = 0;
                g.bytes_total = 0;
                g.pct = 100.0;
                g.message = format!(
                    "Using already-active local embedder {active_label} at {} (0 MB downloaded).",
                    cfg.embed_url
                );
            }
            trigger_backfill_if_needed(gw).await;
            return Ok(json!({
                "accepted": true,
                "adopted_existing": true,
                "state": "ready",
                "preset": preset.as_str(),
                "model_id": active_label,
                "embed_url": cfg.embed_url,
            }));
        }

        if !self.options_snapshot().skip_system_llama_lookup {
            let detected = self.detect_local_embedders(&gw.http, true).await;
            if let Some(hit) = detected
                .into_iter()
                .find(|d| d.matching_preset == Some(preset.as_str()))
            {
                self.stop_managed_embedder_if_external(&hit.url).await;
                let patch = SettingsPatch {
                    embed_url: Some(hit.url.clone()),
                    embed_model: Some(hit.recommended_model.clone()),
                    embed_dim: Some(hit.dim.max(64)),
                    embed_enabled: Some(true),
                    ..Default::default()
                };
                crate::settings::persist_and_apply(gw, patch).await?;
                let _ = gw.embed_telemetry(true).await;
                trigger_backfill_if_needed(gw).await;
                {
                    let mut g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
                    g.state = EmbedderInstallState::Ready;
                    g.active_preset = Some(preset.as_str().to_string());
                    g.model_id = Some(hit.model_id.clone());
                    g.bytes_downloaded = 0;
                    g.bytes_total = 0;
                    g.pct = 100.0;
                    g.message = format!(
                        "Connected detected local embedder {} at {} (0 MB downloaded).",
                        hit.model_id, hit.url
                    );
                }
                if let Ok(mut d) = self.local_discovery_cache.lock() {
                    *d = None;
                }
                return Ok(json!({
                    "accepted": true,
                    "adopted_existing": true,
                    "state": "ready",
                    "preset": preset.as_str(),
                    "model_id": hit.model_id,
                    "embed_url": hit.url,
                }));
            }
        }

        // Guard 3: Atomic single-flight check (`409 Conflict` if already running).
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let run_id = {
            let mut g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
            if g.in_flight {
                return Err(GatewayError::Conflict(
                    "an embedder installation is already in progress".to_string(),
                ));
            }
            g.run_id = g.run_id.wrapping_add(1);
            g.in_flight = true;
            g.state = EmbedderInstallState::Downloading;
            g.active_preset = Some(preset.as_str().to_string());
            g.model_id = Some(preset.model_id().to_string());
            g.bytes_downloaded = 0;
            g.bytes_total = preset.approx_size_bytes();
            g.pct = 0.0;
            g.message = format!("Preparing {} ({})…", preset.info().label, preset.model_id());
            g.cancel_tx = Some(cancel_tx);
            g.part_files.clear();
            g.run_id
        };

        let this = Arc::clone(self);
        let gateway = gw.clone();
        let handle = tokio::spawn(async move {
            this.run_install_pipeline(gateway, preset, run_id, cancel_rx)
                .await;
        });
        *self.task_handle.lock().await = Some(handle);

        Ok(json!({
            "accepted": true,
            "state": "downloading",
            "preset": preset.as_str(),
            "model_id": preset.model_id(),
        }))
    }

    /// Adopt an already-running local embedder (`127.0.0.1` / `localhost` / `[::1]`,
    /// plus `host.docker.internal` inside Docker) without downloading any weights.
    pub async fn adopt_local_embedder(
        &self,
        gw: &Gateway,
        headers: &HeaderMap,
        peer: Option<SocketAddr>,
        req: AdoptEmbedderRequest,
    ) -> Result<Value, GatewayError> {
        let cfg = gw.config();
        let in_docker = self.is_in_docker();
        let has_token = cfg
            .api_token
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        // Always enforce SFOLTIRE_API_TOKEN when configured. On native hosts, also enforce
        // loopback peer when bound to 0.0.0.0. Inside Docker bridge NAT, host browser hits
        // arrive from the bridge gateway IP (same auth model as `PUT /v1/settings`), and this
        // endpoint never downloads or executes binaries — it only points settings at a verified
        // loopback / `host.docker.internal` embedder.
        if has_token || !in_docker {
            ensure_embedder_action_authorized(&cfg, headers, peer)?;
        }

        let normalized_v1 = is_allowed_local_adopt_url(&req.url, in_docker).ok_or_else(|| {
            GatewayError::bad_request(if in_docker {
                "only local loopback, host.docker.internal, or host.containers.internal HTTP embedder URLs (e.g. http://host.docker.internal:<port>/v1) can be adopted via this endpoint"
            } else {
                "only local loopback HTTP embedder URLs (http://127.0.0.1:<port>/v1) can be adopted via this endpoint"
            })
        })?;
        let model_setting = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("auto")
            .to_string();

        let _op_guard = self.op_lock.lock().await;
        if self.is_install_in_flight() {
            return Err(GatewayError::Conflict(
                "an embedder installation is already in progress".to_string(),
            ));
        }

        let probe_cfg = Config {
            embed_enabled: true,
            embed_url: normalized_v1.clone(),
            embed_model: model_setting.clone(),
            embed_dim: 1024,
            ..(*cfg).clone()
        };
        let probe_client = crate::embed::EmbedClient::from_config(&probe_cfg)?;
        let tel = tokio::time::timeout(Duration::from_secs(3), probe_client.probe_telemetry())
            .await
            .map_err(|_| GatewayError::bad_request("timed out probing local embedder endpoint"))?;
        if !tel.ok {
            return Err(GatewayError::bad_request(format!(
                "local embedder at {normalized_v1} is not healthy or reachable"
            )));
        }

        self.stop_managed_embedder_if_external(&normalized_v1).await;

        let resolved_model = tel
            .resolved_model
            .clone()
            .or(tel.model.clone())
            .unwrap_or_else(|| model_setting.clone());
        let dim = tel.native_dim.unwrap_or(1024).clamp(64, 4096);
        let patch = SettingsPatch {
            embed_url: Some(normalized_v1.clone()),
            embed_model: Some(model_setting),
            embed_dim: Some(dim),
            embed_enabled: Some(true),
            ..Default::default()
        };
        crate::settings::persist_and_apply(gw, patch).await?;
        let _ = gw.embed_telemetry(true).await;
        trigger_backfill_if_needed(gw).await;

        {
            let mut g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
            if !g.in_flight {
                g.state = EmbedderInstallState::Ready;
                g.active_preset =
                    match_preset_for_signature(tel.space_signature.as_deref(), &normalized_v1)
                        .map(str::to_owned);
                g.model_id = Some(resolved_model.clone());
                g.bytes_downloaded = 0;
                g.bytes_total = 0;
                g.pct = 100.0;
                g.message =
                    format!("Connected local embedder {resolved_model} at {normalized_v1}.");
            }
        }
        if let Ok(mut d) = self.local_discovery_cache.lock() {
            *d = None;
        }

        Ok(json!({
            "adopted": true,
            "embed_url": normalized_v1,
            "model_id": resolved_model,
            "dim": dim,
        }))
    }

    /// At `sfoltire serve` startup and periodically in the readiness watcher (native hosts
    /// and Docker/Podman): if vector embeddings are enabled and the configured local/default
    /// endpoint is currently offline, check whether a healthy embedder is already running on
    /// `:8082` / `:8084` / `:8085` / LM Studio `:1234` / Ollama `:11434` (including
    /// `host.docker.internal` / `host.containers.internal` inside containers) and auto-connect
    /// when exactly one unambiguous candidate is found.
    ///
    /// Inside containers, when `SFOLTIRE_EMBED_URL` points to a bundled Compose service
    /// (`embedder` / `embedder-tei`) whose DNS name resolves, that container is running and
    /// simply loading weights — we leave it intact instead of hijacking it.
    pub async fn auto_adopt_local_embedder_if_offline(&self, gw: &Gateway) -> bool {
        if self.is_install_in_flight() {
            return false;
        }
        let cfg = gw.config();
        if !cfg.embed_enabled {
            return false;
        }
        let in_docker = self.is_in_docker();
        let bundled_docker_host = if in_docker {
            is_docker_bundled_embedder_host(&cfg.embed_url)
        } else {
            None
        };
        let eligible_offline_url = is_allowed_local_adopt_url(&cfg.embed_url, in_docker).is_some()
            || bundled_docker_host.is_some();
        if !eligible_offline_url {
            return false;
        }
        let current = tokio::time::timeout(Duration::from_millis(1200), gw.embed_telemetry(true))
            .await
            .unwrap_or_default();
        if current.ok {
            return false;
        }
        if let Some(service_host) = bundled_docker_host {
            let resolves = tokio::time::timeout(
                Duration::from_millis(300),
                tokio::net::lookup_host((service_host.as_str(), 80)),
            )
            .await
            .is_ok_and(|res| res.is_ok());
            if resolves {
                return false;
            }
        }
        let detected = self.detect_local_embedders(&gw.http, true).await;
        // Only auto-connect when exactly ONE candidate is unambiguous; with several
        // running embedders the user picks explicitly from the Settings card.
        if detected.len() != 1 {
            return false;
        }
        let Some(first) = detected.into_iter().next() else {
            return false;
        };
        self.stop_managed_embedder_if_external(&first.url).await;
        let patch = SettingsPatch {
            embed_url: Some(first.url.clone()),
            embed_model: Some(first.recommended_model.clone()),
            embed_dim: Some(first.dim.clamp(64, 4096)),
            embed_enabled: Some(true),
            ..Default::default()
        };
        if let Err(err) = crate::settings::persist_and_apply(gw, patch).await {
            tracing::warn!(error = %err, "auto-adopt local embedder settings save skipped");
            return false;
        }
        {
            let mut g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
            if !g.in_flight {
                g.state = EmbedderInstallState::Ready;
                g.active_preset = first.matching_preset.map(str::to_owned);
                g.model_id = Some(first.model_id.clone());
                g.bytes_downloaded = 0;
                g.bytes_total = 0;
                g.pct = 100.0;
                g.message.clear();
            }
        }
        if let Ok(mut d) = self.local_discovery_cache.lock() {
            *d = None;
        }
        tracing::info!(
            url = %first.url,
            model = %first.model_id,
            "auto-detected and connected running local embedder"
        );
        true
    }

    pub async fn cancel_install(
        &self,
        gw: &Gateway,
        headers: &HeaderMap,
        peer: Option<SocketAddr>,
    ) -> Result<Value, GatewayError> {
        let cfg = gw.config();
        if cfg
            .api_token
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
        {
            ensure_embedder_action_authorized(&cfg, headers, peer)?;
        }
        if self.is_in_docker() {
            return Err(GatewayError::bad_request(
                "in-UI native embedder installer is disabled inside Docker",
            ));
        }
        ensure_embedder_action_authorized(&cfg, headers, peer)?;

        let was_active = self.signal_cancel_and_wait().await;
        Ok(json!({
            "canceled": was_active,
            "state": if was_active { "canceled" } else { self.current_state().as_str() },
        }))
    }

    fn current_state(&self) -> EmbedderInstallState {
        self.progress
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .state
    }

    async fn signal_cancel_and_wait(&self) -> bool {
        let _op_guard = self.op_lock.lock().await;
        let (canceled_run_id, cancel_tx) = {
            let mut g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
            if !g.in_flight {
                return false;
            }
            (g.run_id, g.cancel_tx.take())
        };
        if let Some(tx) = cancel_tx {
            let _ = tx.send(true);
        }
        let mut aborted_forcefully = false;
        if let Some(mut handle) = self.task_handle.lock().await.take() {
            if tokio::time::timeout(Duration::from_secs(6), &mut handle)
                .await
                .is_err()
            {
                aborted_forcefully = true;
                handle.abort();
                let _ = handle.await;
            }
        }
        // If the canceled run had already spawned a child before cancellation or
        // forceful abort, ensure that child is terminated cleanly.
        let spawned_by_canceled_run = {
            let guard = self.managed_child.lock().await;
            guard
                .as_ref()
                .is_some_and(|e| e.run_id == Some(canceled_run_id))
        };
        if spawned_by_canceled_run {
            tracing::debug!(
                canceled_run_id,
                aborted_forcefully,
                "terminating llama-server child spawned by canceled install"
            );
            self.terminate_managed_child().await;
        }
        self.cleanup_tracked_part_files();
        {
            let mut g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
            if g.run_id == canceled_run_id {
                g.in_flight = false;
                g.cancel_tx = None;
                g.state = EmbedderInstallState::Canceled;
                g.message = "Installation canceled; partial files cleaned up.".to_string();
            }
        }
        true
    }

    fn register_part_file(&self, path: &Path) {
        let mut g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
        if !g.part_files.iter().any(|p| p == path) {
            g.part_files.push(path.to_path_buf());
        }
    }

    fn unregister_part_file(&self, path: &Path) {
        let mut g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
        g.part_files.retain(|p| p != path);
    }

    fn cleanup_tracked_part_files(&self) {
        let paths: Vec<PathBuf> = {
            let mut g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
            std::mem::take(&mut g.part_files)
        };
        for p in paths {
            let _ = std::fs::remove_file(&p);
        }
    }

    fn set_progress(
        &self,
        state: EmbedderInstallState,
        downloaded: u64,
        total: u64,
        message: impl Into<String>,
    ) {
        let mut g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
        g.state = state;
        g.bytes_downloaded = downloaded;
        g.bytes_total = total;
        g.pct = if state == EmbedderInstallState::Ready {
            100.0
        } else if total > 0 {
            ((downloaded as f64 / total as f64) * 100.0).clamp(0.0, 99.9) as f32
        } else {
            0.0
        };
        g.message = message.into();
    }

    /// Cleanly stop any in-flight download and terminate + reap any `llama-server`
    /// child process spawned by this `sfoltire serve` session (zero orphans).
    pub async fn shutdown(&self) {
        let _ = self.signal_cancel_and_wait().await;
        self.terminate_managed_child().await;
    }

    async fn terminate_managed_child(&self) {
        let child_opt = self.managed_child.lock().await.take();
        let Some(mut entry) = child_opt else {
            return;
        };
        let child = &mut entry.child;
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        #[cfg(unix)]
        if let Some(pid) = child.id() {
            if let Ok(raw_pid) = i32::try_from(pid) {
                unsafe {
                    let _ = libc::kill(raw_pid, libc::SIGTERM);
                }
                if tokio::time::timeout(Duration::from_secs(2), child.wait())
                    .await
                    .is_ok()
                {
                    tracing::info!(pid, "terminated managed llama-server embedder cleanly");
                    return;
                }
            }
        }
        let _ = child.kill().await;
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        tracing::info!("stopped managed llama-server embedder");
    }

    /// On Unix native hosts (where `sfoltire-tray.exe` does not exist), resume a
    /// previously installed `<exe_dir>/embedder.json` (or `<data_dir>/embedder.json`)
    /// at `sfoltire serve` startup when the configured embedder URL points to that
    /// local port and nothing is listening on it yet.
    pub async fn resume_saved_embedder_if_needed(&self, cfg: &Config) {
        if cfg!(windows) || self.is_in_docker() || !cfg.embed_enabled {
            return;
        }
        let opts = self.options_snapshot();
        let text = std::fs::read_to_string(opts.exe_dir.join("embedder.json"))
            .or_else(|_| std::fs::read_to_string(opts.data_dir.join("embedder.json")));
        let Ok(raw) = text else {
            return;
        };
        let Some(desc) = parse_embedder_json(&raw) else {
            return;
        };
        let expected_local = format!("127.0.0.1:{}", desc.port);
        let expected_localhost = format!("localhost:{}", desc.port);
        if !cfg.embed_url.contains(&expected_local) && !cfg.embed_url.contains(&expected_localhost)
        {
            return;
        }
        if is_local_port_listening(desc.port).await {
            return;
        }
        let bin = PathBuf::from(&desc.command);
        if !is_regular_non_symlink_file(&bin) {
            return;
        }
        if let Err(err) = self.spawn_llama_child(&bin, &desc, &opts, None).await {
            tracing::warn!(error = %err, "could not auto-resume saved embedder.json");
        }
    }

    async fn run_install_pipeline(
        self: Arc<Self>,
        gw: Gateway,
        preset: EmbedderPreset,
        run_id: u64,
        mut cancel_rx: watch::Receiver<bool>,
    ) {
        struct FlightReset(Arc<EmbedderManager>, u64);
        impl Drop for FlightReset {
            fn drop(&mut self) {
                let mut g = self.0.progress.lock().unwrap_or_else(|p| p.into_inner());
                if g.run_id == self.1 {
                    g.in_flight = false;
                    g.cancel_tx = None;
                }
            }
        }
        let _flight_guard = FlightReset(Arc::clone(&self), run_id);

        let outcome = match preset {
            EmbedderPreset::OllamaQwen3 => self
                .install_ollama_qwen3(&gw, &mut cancel_rx)
                .await
                .map(|()| None),
            _ => {
                self.install_native_gguf(&gw, preset, run_id, &mut cancel_rx)
                    .await
            }
        };

        match outcome {
            Ok(custom_ready_note) => {
                self.cleanup_tracked_part_files();
                let mut g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
                if g.run_id == run_id {
                    g.state = EmbedderInstallState::Ready;
                    g.pct = 100.0;
                    if g.bytes_total > 0 && g.bytes_downloaded < g.bytes_total {
                        g.bytes_downloaded = g.bytes_total;
                    }
                    g.message = custom_ready_note.unwrap_or_else(|| {
                        format!("{} ready (1024d vectors active).", preset.info().label)
                    });
                }
            }
            Err(InstallFailure::Canceled) => {
                self.cleanup_tracked_part_files();
                let mut g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
                if g.run_id == run_id {
                    g.state = EmbedderInstallState::Canceled;
                    g.message = "Installation canceled; partial files cleaned up.".to_string();
                }
            }
            Err(InstallFailure::Error(msg)) => {
                self.cleanup_tracked_part_files();
                tracing::warn!(preset = preset.as_str(), error = %msg, "embedder install failed");
                let mut g = self.progress.lock().unwrap_or_else(|p| p.into_inner());
                if g.run_id == run_id {
                    g.state = EmbedderInstallState::Error;
                    g.message = msg;
                }
            }
        }
    }

    async fn install_ollama_qwen3(
        &self,
        gw: &Gateway,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<(), InstallFailure> {
        let opts = self.options_snapshot();
        let dl_client =
            build_download_client(true).map_err(|e| InstallFailure::Error(e.to_string()))?;
        let pull_url = format!("{}/api/pull", opts.ollama_base_url.trim_end_matches('/'));
        let model_name = EmbedderPreset::OllamaQwen3.model_id();

        self.set_progress(
            EmbedderInstallState::Downloading,
            0,
            EmbedderPreset::OllamaQwen3.approx_size_bytes(),
            format!("Pulling {model_name} via local Ollama…"),
        );

        let resp = tokio::select! {
            _ = wait_for_cancel(cancel_rx) => return Err(InstallFailure::Canceled),
            res = dl_client
                .post(&pull_url)
                .json(&json!({ "model": model_name, "name": model_name, "stream": true }))
                .send() => res.map_err(|e| InstallFailure::Error(format!("Ollama pull request failed: {e}")))?,
        };

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(InstallFailure::Error(format!(
                "Ollama /api/pull returned {status}: {body}"
            )));
        }

        let mut stream = resp.bytes_stream();
        let mut line_buf = Vec::<u8>::new();
        let mut latest_done = 0u64;
        let mut latest_total = EmbedderPreset::OllamaQwen3.approx_size_bytes();

        loop {
            let chunk_opt = tokio::select! {
                _ = wait_for_cancel(cancel_rx) => return Err(InstallFailure::Canceled),
                next = stream.next() => next,
            };
            let Some(chunk_res) = chunk_opt else {
                break;
            };
            let chunk = chunk_res.map_err(|e| {
                InstallFailure::Error(format!("Ollama pull stream interrupted: {e}"))
            })?;
            line_buf.extend_from_slice(&chunk);
            while let Some(nl_pos) = line_buf.iter().position(|&b| b == b'\n') {
                let line_bytes: Vec<u8> = line_buf.drain(..=nl_pos).collect();
                let line = String::from_utf8_lossy(&line_bytes);
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                    if let Some(err_msg) = val.get("error").and_then(Value::as_str) {
                        return Err(InstallFailure::Error(format!(
                            "Ollama pull error: {err_msg}"
                        )));
                    }
                    if let Some(tot) = val.get("total").and_then(Value::as_u64).filter(|&t| t > 0) {
                        latest_total = tot;
                    }
                    if let Some(comp) = val.get("completed").and_then(Value::as_u64) {
                        latest_done = comp.min(latest_total);
                    }
                    let status_txt = val
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("pulling");
                    self.set_progress(
                        EmbedderInstallState::Downloading,
                        latest_done,
                        latest_total,
                        format!("Ollama: {status_txt}"),
                    );
                }
            }
        }
        if !line_buf.is_empty() {
            if let Ok(val) = serde_json::from_slice::<Value>(&line_buf) {
                if let Some(err_msg) = val.get("error").and_then(Value::as_str) {
                    return Err(InstallFailure::Error(format!(
                        "Ollama pull error: {err_msg}"
                    )));
                }
            }
        }

        if *cancel_rx.borrow() {
            return Err(InstallFailure::Canceled);
        }

        self.set_progress(
            EmbedderInstallState::Starting,
            latest_total,
            latest_total,
            format!("Activating Ollama embedder ({model_name})…"),
        );

        // Stop any gateway-managed llama-server child and remove stale `embedder.json`
        // descriptors so `sfoltire-tray.exe` will not spawn an unused :8082 worker on reboot.
        self.terminate_managed_child().await;
        let _ = std::fs::remove_file(opts.exe_dir.join("embedder.json"));
        let _ = std::fs::remove_file(opts.data_dir.join("embedder.json"));

        let ollama_v1 = format!("{}/v1", opts.ollama_base_url.trim_end_matches('/'));
        let patch = SettingsPatch {
            embed_url: Some(ollama_v1),
            embed_model: Some(model_name.to_string()),
            embed_dim: Some(1024),
            embed_enabled: Some(true),
            ..Default::default()
        };
        crate::settings::persist_and_apply(gw, patch)
            .await
            .map_err(|e| InstallFailure::Error(format!("failed to save embedder settings: {e}")))?;
        let _ = gw.embed_telemetry(true).await;
        trigger_backfill_if_needed(gw).await;
        Ok(())
    }

    async fn install_native_gguf(
        &self,
        gw: &Gateway,
        preset: EmbedderPreset,
        run_id: u64,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<Option<String>, InstallFailure> {
        let opts = self.options_snapshot();
        let dl_client = build_download_client(opts.allow_loopback_http_for_tests)
            .map_err(|e| InstallFailure::Error(e.to_string()))?;

        // 1. Locate existing llama-server or download & extract official CPU build.
        let mut downloaded_prefix = 0u64;
        let llama_bin = if let Some(existing) = locate_existing_llama_server(&opts) {
            existing
        } else {
            let releases_url = format!(
                "{}/repos/ggml-org/llama.cpp/releases?per_page=10",
                opts.github_api_base_url.trim_end_matches('/')
            );
            check_url_allowed(&releases_url, opts.allow_loopback_http_for_tests)?;
            self.set_progress(
                EmbedderInstallState::Downloading,
                0,
                preset.approx_size_bytes(),
                "Querying official ggml-org/llama.cpp CPU releases…",
            );
            let releases_resp = tokio::select! {
                _ = wait_for_cancel(cancel_rx) => return Err(InstallFailure::Canceled),
                res = dl_client.get(&releases_url).timeout(Duration::from_secs(20)).send() => {
                    res.map_err(|e| InstallFailure::Error(format!("failed to query llama.cpp releases: {e}")))?
                }
            };
            if !releases_resp.status().is_success() {
                return Err(InstallFailure::Error(format!(
                    "GitHub releases API returned {}",
                    releases_resp.status()
                )));
            }
            let releases_val: Value = releases_resp
                .json()
                .await
                .map_err(|e| InstallFailure::Error(format!("invalid GitHub releases JSON: {e}")))?;
            let releases_arr = releases_val.as_array().ok_or_else(|| {
                InstallFailure::Error("unexpected GitHub releases payload".into())
            })?;
            let asset =
                select_llama_cpp_cpu_asset(releases_arr, &opts.target_os, &opts.target_arch)
                    .map_err(|e| InstallFailure::Error(e.to_string()))?;
            check_url_allowed(&asset.download_url, opts.allow_loopback_http_for_tests)?;

            if asset.sha256.is_none() {
                tracing::warn!(
                    asset = %asset.name,
                    "GitHub release asset omitted sha256 digest field; proceeding over rustls HTTPS"
                );
            }

            let cache_dir = opts.data_dir.join("cache");
            tokio::fs::create_dir_all(&cache_dir)
                .await
                .map_err(|e| InstallFailure::Error(format!("create cache dir: {e}")))?;
            let safe_asset_name = sanitize_archive_asset_name(&asset.name)
                .map_err(|e| InstallFailure::Error(e.to_string()))?;
            let archive_dest = cache_dir.join(&safe_asset_name);
            let combined_est = asset.size_bytes.saturating_add(preset.approx_size_bytes());

            self.download_to_atomic_file(
                &dl_client,
                &asset.download_url,
                &archive_dest,
                asset.sha256.as_deref(),
                0,
                combined_est,
                &format!("Downloading {safe_asset_name}"),
                cancel_rx,
            )
            .await?;
            downloaded_prefix = asset.size_bytes;

            self.set_progress(
                EmbedderInstallState::Extracting,
                downloaded_prefix,
                combined_est,
                format!("Extracting {safe_asset_name}…"),
            );
            let llama_dir = preferred_llama_install_dir(&opts);
            let llama_parent = llama_dir
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| opts.data_dir.clone());
            let staging_dir = llama_parent.join(format!(".llama-staging-{}", uuid::Uuid::new_v4()));
            let archive_for_extract = archive_dest.clone();
            let asset_name_clone = safe_asset_name.clone();
            let llama_dir_for_extract = llama_dir.clone();
            let staging_for_extract = staging_dir.clone();

            let extract_res =
                tokio::task::spawn_blocking(move || -> Result<PathBuf, GatewayError> {
                    let _ = extract_llama_archive_blocking(
                        &archive_for_extract,
                        &asset_name_clone,
                        &staging_for_extract,
                    )?;
                    if llama_dir_for_extract.exists() {
                        std::fs::remove_dir_all(&llama_dir_for_extract)?;
                    }
                    std::fs::rename(&staging_for_extract, &llama_dir_for_extract)?;
                    find_llama_server_in_dir(&llama_dir_for_extract, 5).ok_or_else(|| {
                        GatewayError::Embed(
                            "llama-server binary not found after staging promotion".into(),
                        )
                    })
                })
                .await;

            // Always remove temporary archive and any leftover staging directory.
            let _ = tokio::fs::remove_file(&archive_dest).await;
            let _ = tokio::fs::remove_dir_all(&staging_dir).await;

            extract_res
                .map_err(|e| InstallFailure::Error(format!("extract worker join error: {e}")))?
                .map_err(|e| InstallFailure::Error(e.to_string()))?
        };

        if *cancel_rx.borrow() {
            return Err(InstallFailure::Canceled);
        }

        // 2. Resolve & download allowlisted 1024d GGUF model from HuggingFace.
        let meta_url = format!(
            "{}/api/models/{}?blobs=true",
            opts.huggingface_base_url.trim_end_matches('/'),
            preset.model_id()
        );
        check_url_allowed(&meta_url, opts.allow_loopback_http_for_tests)?;
        let meta_resp = tokio::select! {
            _ = wait_for_cancel(cancel_rx) => return Err(InstallFailure::Canceled),
            res = dl_client.get(&meta_url).timeout(Duration::from_secs(20)).send() => {
                res.map_err(|e| InstallFailure::Error(format!("failed to query model metadata: {e}")))?
            }
        };
        if !meta_resp.status().is_success() {
            return Err(InstallFailure::Error(format!(
                "HuggingFace model metadata returned {}",
                meta_resp.status()
            )));
        }
        let meta_json: Value = meta_resp
            .json()
            .await
            .map_err(|e| InstallFailure::Error(format!("invalid model metadata JSON: {e}")))?;
        let blob = select_gguf_blob(&meta_json, preset)
            .map_err(|e| InstallFailure::Error(e.to_string()))?;

        let models_dir = opts.data_dir.join("models");
        tokio::fs::create_dir_all(&models_dir)
            .await
            .map_err(|e| InstallFailure::Error(format!("create models dir: {e}")))?;
        let model_dest = models_dir.join(&blob.leaf_name);
        let grand_total = downloaded_prefix.saturating_add(blob.size_bytes);

        // Reuse cached `.gguf` ONLY when verified by SHA-256 (never by byte length alone).
        let reuse_cached = if is_regular_non_symlink_file(&model_dest) {
            if let Some(ref want_sha) = blob.sha256 {
                let p = model_dest.clone();
                let got = tokio::task::spawn_blocking(move || compute_file_sha256_blocking(&p))
                    .await
                    .ok()
                    .and_then(Result::ok);
                got.as_deref() == Some(want_sha.as_str())
            } else {
                false
            }
        } else {
            false
        };

        if !reuse_cached {
            let model_url = format!(
                "{}/{}/resolve/main/{}",
                opts.huggingface_base_url.trim_end_matches('/'),
                preset.model_id(),
                blob.rfilename.trim_start_matches('/')
            );
            check_url_allowed(&model_url, opts.allow_loopback_http_for_tests)?;
            self.download_to_atomic_file(
                &dl_client,
                &model_url,
                &model_dest,
                blob.sha256.as_deref(),
                downloaded_prefix,
                grand_total,
                &format!("Downloading {}", blob.leaf_name),
                cancel_rx,
            )
            .await?;
        }

        if *cancel_rx.borrow() {
            return Err(InstallFailure::Canceled);
        }

        // 3. Write `<exe_dir>/embedder.json` (byte-for-byte compatible with sfoltire-tray),
        //    guard against double-spawning `:8082`, wait for `/health`, and backfill.
        self.set_progress(
            EmbedderInstallState::Starting,
            grand_total,
            grand_total,
            format!(
                "Starting local 1024d embedder on 127.0.0.1:{}…",
                opts.embedder_port
            ),
        );

        // If this EmbedderManager previously spawned a child (preset switch), stop it
        // cleanly before checking whether an external supervisor owns the port.
        if self.managed_child_pid().await.is_some() {
            self.terminate_managed_child().await;
            for _ in 0..12 {
                if !is_local_port_listening(opts.embedder_port).await {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
        }

        // If `opts.embedder_port` is already occupied by an external service:
        // - If it serves the SAME model family (or generic/unknown signature, e.g. tray
        //   already booted it), reuse `opts.embedder_port` without double-spawning!
        // - If it serves a DIFFERENT external model (e.g. external Harrier on :8082 while
        //   the user explicitly requested switching to Qwen3 or BGE-M3), pick a free local
        //   port (`8085..=8095`) so the external service on :8082 is left untouched and
        //   sfoltire genuinely switches to the newly installed model!
        let mut chosen_port = opts.embedder_port;
        let mut external_listener_reused = false;
        if is_local_port_listening(opts.embedder_port).await {
            let ext_probe =
                Self::probe_local_dedicated_embedder(&dl_client, opts.embedder_port).await;
            let conflicts_with_different_model = ext_probe.as_ref().is_some_and(|det| {
                !det.space_signature.is_empty()
                    && det.space_signature != "auto"
                    && det.space_signature != preset.expected_space_signature()
            });
            if conflicts_with_different_model {
                chosen_port = pick_free_local_embedder_port(8085..=8095).await.ok_or_else(|| {
                    InstallFailure::Error(format!(
                        "port {} is occupied by another embedder and no free fallback port in 8085..8095 was available",
                        opts.embedder_port
                    ))
                })?;
                tracing::info!(
                    busy_port = opts.embedder_port,
                    chosen_port,
                    preset = preset.as_str(),
                    "default embedder port occupied by a different model; spawning on free local port"
                );
            } else {
                external_listener_reused = true;
                tracing::info!(
                    port = opts.embedder_port,
                    "embedder port already listening with compatible service; skipping duplicate llama-server spawn"
                );
            }
        }

        let descriptor = EmbedderJsonDescriptor::new_llama_server(
            &llama_bin,
            &model_dest,
            chosen_port,
            preset.pooling(),
        );
        write_embedder_json_atomic(&opts.exe_dir, &opts.data_dir, &descriptor)
            .map_err(|e| InstallFailure::Error(format!("failed to write embedder.json: {e}")))?;

        let mut spawned_this_run = false;
        if !external_listener_reused {
            self.spawn_llama_child(&llama_bin, &descriptor, &opts, Some(run_id))
                .await
                .map_err(InstallFailure::Error)?;
            spawned_this_run = true;
        }

        let post_spawn = async {
            // Poll `http://127.0.0.1:<chosen_port>/health` until HTTP 200.
            let health_url = format!("http://127.0.0.1:{chosen_port}/health");
            let probe_client = reqwest::Client::builder()
                .timeout(Duration::from_millis(1200))
                .build()
                .map_err(|e| InstallFailure::Error(e.to_string()))?;
            let deadline = Instant::now() + Duration::from_secs(60);
            let mut ready = false;
            while Instant::now() < deadline {
                if *cancel_rx.borrow() {
                    return Err(InstallFailure::Canceled);
                }
                if let Ok(resp) = probe_client.get(&health_url).send().await {
                    if resp.status().is_success() {
                        ready = true;
                        break;
                    }
                }
                // Fail fast if our own spawned child exited prematurely.
                {
                    let mut child_guard = self.managed_child.lock().await;
                    if let Some(entry) = child_guard.as_mut() {
                        if let Ok(Some(exit_status)) = entry.child.try_wait() {
                            *child_guard = None;
                            return Err(InstallFailure::Error(format!(
                                "llama-server exited prematurely ({exit_status}); see {}/logs/embedder.log",
                                opts.data_dir.display()
                            )));
                        }
                    }
                }
                tokio::select! {
                    _ = wait_for_cancel(cancel_rx) => {
                        return Err(InstallFailure::Canceled);
                    }
                    _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                }
            }

            if !ready {
                return Err(InstallFailure::Error(format!(
                    "embedder on 127.0.0.1:{chosen_port} did not pass /health within 60s"
                )));
            }

            let embed_v1 = format!("http://127.0.0.1:{chosen_port}/v1");
            let patch = SettingsPatch {
                embed_url: Some(embed_v1),
                embed_model: Some("auto".to_string()),
                embed_dim: Some(1024),
                embed_enabled: Some(true),
                ..Default::default()
            };
            crate::settings::persist_and_apply(gw, patch)
                .await
                .map_err(|e| {
                    InstallFailure::Error(format!("failed to apply embedder settings: {e}"))
                })?;
            let _ = gw.embed_telemetry(true).await;
            trigger_backfill_if_needed(gw).await;
            Ok(())
        }
        .await;

        if let Err(err) = post_spawn {
            if spawned_this_run {
                self.terminate_managed_child().await;
            }
            return Err(err);
        }

        let custom_note = external_listener_reused.then(|| {
            format!(
                "{} ready (embedder.json updated; existing listener on 127.0.0.1:{chosen_port} kept active).",
                preset.info().label
            )
        });
        Ok(custom_note)
    }

    async fn spawn_llama_child(
        &self,
        llama_bin: &Path,
        descriptor: &EmbedderJsonDescriptor,
        opts: &EmbedderManagerOptions,
        run_id: Option<u64>,
    ) -> Result<(), String> {
        let logs_dir = opts.data_dir.join("logs");
        std::fs::create_dir_all(&logs_dir)
            .map_err(|e| format!("create {}: {e}", logs_dir.display()))?;
        let log_path = logs_dir.join("embedder.log");
        let stdout = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|e| format!("open {}: {e}", log_path.display()))?;
        let stderr = stdout
            .try_clone()
            .map_err(|e| format!("clone embedder log handle: {e}"))?;

        let mut cmd = tokio::process::Command::new(llama_bin);
        cmd.args(&descriptor.args)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout))
            .stderr(Stdio::from(stderr))
            .kill_on_drop(true);
        if opts.exe_dir.is_dir() {
            cmd.current_dir(&opts.exe_dir);
        }
        if let Some(bin_dir) = llama_bin.parent() {
            #[cfg(target_os = "linux")]
            {
                let mut ld = std::ffi::OsString::from(bin_dir.as_os_str());
                if let Some(existing) = std::env::var_os("LD_LIBRARY_PATH") {
                    ld.push(":");
                    ld.push(existing);
                }
                cmd.env("LD_LIBRARY_PATH", ld);
            }
            #[cfg(target_os = "macos")]
            {
                let mut dyld = std::ffi::OsString::from(bin_dir.as_os_str());
                if let Some(existing) = std::env::var_os("DYLD_LIBRARY_PATH") {
                    dyld.push(":");
                    dyld.push(existing);
                }
                cmd.env("DYLD_LIBRARY_PATH", dyld);
            }
            #[cfg(windows)]
            {
                let _ = bin_dir;
            }
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let child = cmd
            .spawn()
            .map_err(|e| format!("spawn {}: {e}", llama_bin.display()))?;
        tracing::info!(
            pid = ?child.id(),
            port = descriptor.port,
            binary = %llama_bin.display(),
            "spawned managed local llama-server embedder"
        );
        *self.managed_child.lock().await = Some(ManagedChildEntry {
            run_id,
            port: descriptor.port,
            child,
        });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn download_to_atomic_file(
        &self,
        client: &reqwest::Client,
        url: &str,
        dest: &Path,
        expected_sha256: Option<&str>,
        progress_offset: u64,
        progress_total: u64,
        label: &str,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<(), InstallFailure> {
        if let Some(parent) = dest.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| InstallFailure::Error(format!("create {}: {e}", parent.display())))?;
        }
        let part_path = PathBuf::from(format!("{}.part", dest.display()));
        let _ = tokio::fs::remove_file(&part_path).await;
        self.register_part_file(&part_path);

        let result = async {
            let resp = tokio::select! {
                _ = wait_for_cancel(cancel_rx) => return Err(InstallFailure::Canceled),
                res = client.get(url).send() => {
                    res.map_err(|e| InstallFailure::Error(format!("{label} failed: {e}")))?
                }
            };
            if !resp.status().is_success() {
                return Err(InstallFailure::Error(format!(
                    "{label} returned HTTP {}",
                    resp.status()
                )));
            }
            let content_len = resp.content_length().unwrap_or(0);
            let effective_total = if content_len > 0 {
                progress_offset
                    .saturating_add(content_len)
                    .max(progress_total)
            } else {
                progress_total
            };

            let mut file = tokio::fs::File::create(&part_path).await.map_err(|e| {
                InstallFailure::Error(format!("create {}: {e}", part_path.display()))
            })?;
            let mut hasher = Sha256::new();
            let mut written = 0u64;
            let mut stream = resp.bytes_stream();

            self.set_progress(
                EmbedderInstallState::Downloading,
                progress_offset,
                effective_total,
                format!("{label}…"),
            );

            loop {
                let next_chunk = tokio::select! {
                    _ = wait_for_cancel(cancel_rx) => return Err(InstallFailure::Canceled),
                    chunk = stream.next() => chunk,
                };
                let Some(chunk_res) = next_chunk else {
                    break;
                };
                let bytes = chunk_res
                    .map_err(|e| InstallFailure::Error(format!("{label} stream error: {e}")))?;
                file.write_all(&bytes).await.map_err(|e| {
                    InstallFailure::Error(format!("write {}: {e}", part_path.display()))
                })?;
                hasher.update(&bytes);
                written = written.saturating_add(bytes.len() as u64);
                let current_dl = progress_offset.saturating_add(written);
                let mb_done = current_dl as f64 / (1024.0 * 1024.0);
                let mb_tot = effective_total as f64 / (1024.0 * 1024.0);
                let msg = if effective_total > 0 {
                    format!("{label} ({mb_done:.1} / {mb_tot:.1} MB)")
                } else {
                    format!("{label} ({mb_done:.1} MB)")
                };
                self.set_progress(
                    EmbedderInstallState::Downloading,
                    current_dl,
                    effective_total,
                    msg,
                );
            }

            file.flush().await.map_err(|e| {
                InstallFailure::Error(format!("flush {}: {e}", part_path.display()))
            })?;
            file.sync_all()
                .await
                .map_err(|e| InstallFailure::Error(format!("sync {}: {e}", part_path.display())))?;
            drop(file);

            if *cancel_rx.borrow() {
                return Err(InstallFailure::Canceled);
            }

            if let Some(want) = expected_sha256 {
                let got = hex::encode(hasher.finalize());
                if !got.eq_ignore_ascii_case(want) {
                    return Err(InstallFailure::Error(format!(
                        "SHA-256 verification failed for {}: expected {want}, got {got}",
                        dest.file_name().unwrap_or_default().to_string_lossy()
                    )));
                }
            }

            if let Err(first_err) = tokio::fs::rename(&part_path, dest).await {
                #[cfg(windows)]
                {
                    let _ = tokio::fs::remove_file(dest).await;
                    tokio::fs::rename(&part_path, dest).await.map_err(|e| {
                        InstallFailure::Error(format!("rename {}: {e}", dest.display()))
                    })?;
                }
                #[cfg(not(windows))]
                {
                    return Err(InstallFailure::Error(format!(
                        "rename {}: {first_err}",
                        dest.display()
                    )));
                }
            }
            Ok(())
        }
        .await;

        if result.is_err() {
            let _ = tokio::fs::remove_file(&part_path).await;
        }
        self.unregister_part_file(&part_path);
        result
    }
}

enum InstallFailure {
    Canceled,
    Error(String),
}

async fn pick_free_local_embedder_port(range: std::ops::RangeInclusive<u16>) -> Option<u16> {
    for port in range {
        if !is_local_port_listening(port).await
            && std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
        {
            return Some(port);
        }
    }
    None
}

async fn wait_for_cancel(cancel_rx: &mut watch::Receiver<bool>) {
    if *cancel_rx.borrow() {
        return;
    }
    while cancel_rx.changed().await.is_ok() {
        if *cancel_rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

fn check_url_allowed(raw_url: &str, allow_loopback_http: bool) -> Result<(), InstallFailure> {
    let parsed = reqwest::Url::parse(raw_url)
        .map_err(|e| InstallFailure::Error(format!("invalid download URL: {e}")))?;
    if !is_url_safe_for_download(&parsed, allow_loopback_http) {
        return Err(InstallFailure::Error(format!(
            "blocked non-HTTPS or disallowed download URL: {}",
            parsed.scheme()
        )));
    }
    Ok(())
}

fn preferred_llama_install_dir(opts: &EmbedderManagerOptions) -> PathBuf {
    let exe_llama = opts.exe_dir.join("llama");
    if std::fs::create_dir_all(&exe_llama).is_ok() {
        let probe = exe_llama.join(".write-probe");
        if std::fs::write(&probe, b"ok").is_ok() {
            let _ = std::fs::remove_file(&probe);
            return exe_llama;
        }
    }
    opts.data_dir.join("llama")
}

fn locate_existing_llama_server(opts: &EmbedderManagerOptions) -> Option<PathBuf> {
    for managed_root in [
        opts.exe_dir.join("llama"),
        opts.data_dir.join("llama"),
        opts.exe_dir.clone(),
    ] {
        let depth = if managed_root == opts.exe_dir { 0 } else { 5 };
        if let Some(found) = find_llama_server_in_dir(&managed_root, depth) {
            if is_executable_file(&found) {
                return Some(found);
            }
        }
    }
    if opts.skip_system_llama_lookup {
        return None;
    }
    if let Some(path_os) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_os) {
            for name in llama_binary_names() {
                let candidate = dir.join(name);
                if is_executable_file(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    #[cfg(unix)]
    {
        for fixed in [
            "/opt/homebrew/bin/llama-server",
            "/usr/local/bin/llama-server",
        ] {
            let p = PathBuf::from(fixed);
            if is_executable_file(&p) {
                return Some(p);
            }
        }
    }
    None
}

pub(crate) async fn trigger_backfill_if_needed(gw: &Gateway) {
    let _ = gw.reconcile_embed_space().await;
    if !gw.activity.has_active_job_kind("reembed_1024d")
        && store::has_blocks_needing_chunk_backfill(&gw.pool)
            .await
            .unwrap_or(false)
    {
        let _ = crate::indexer::spawn_reembed_job(gw.clone(), None, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_allowlist_accepts_only_four_known_ids() {
        assert_eq!(
            EmbedderPreset::parse("harrier-q4").unwrap(),
            EmbedderPreset::HarrierQ4
        );
        assert_eq!(
            EmbedderPreset::parse("qwen3-q8").unwrap(),
            EmbedderPreset::Qwen3Q8
        );
        assert_eq!(
            EmbedderPreset::parse("bge-m3-q8").unwrap(),
            EmbedderPreset::BgeM3Q8
        );
        assert_eq!(
            EmbedderPreset::parse("ollama-qwen3").unwrap(),
            EmbedderPreset::OllamaQwen3
        );

        for rejected in [
            "",
            "custom",
            "https://evil.example/model.gguf",
            "harrier-q4; calc.exe",
            "../harrier-q4",
            "bge-m3",
        ] {
            assert!(
                EmbedderPreset::parse(rejected).is_err(),
                "must reject non-allowlisted preset {rejected:?}"
            );
        }
    }

    #[test]
    fn llama_cpp_asset_selector_strictly_excludes_cuda_vulkan_sycl_rocm_and_picks_cpu() {
        let releases = vec![json!({
            "tag_name": "b13792",
            "assets": [
                {
                    "name": "cudart-llama-bin-win-cuda-12.4-x64.zip",
                    "browser_download_url": "https://github.com/ggml-org/llama.cpp/releases/download/b13792/cudart.zip",
                    "size": 400_000_000u64
                },
                {
                    "name": "llama-b13792-bin-win-cuda-12.4-x64.zip",
                    "browser_download_url": "https://github.com/ggml-org/llama.cpp/releases/download/b13792/win-cuda.zip",
                    "size": 250_000_000u64
                },
                {
                    "name": "llama-b13792-bin-win-vulkan-x64.zip",
                    "browser_download_url": "https://github.com/ggml-org/llama.cpp/releases/download/b13792/win-vk.zip",
                    "size": 40_000_000u64
                },
                {
                    "name": "llama-b13792-bin-win-sycl-x64.zip",
                    "browser_download_url": "https://github.com/ggml-org/llama.cpp/releases/download/b13792/win-sycl.zip",
                    "size": 50_000_000u64
                },
                {
                    "name": "llama-b13792-bin-win-rocm-10.0-x64.zip",
                    "browser_download_url": "https://github.com/ggml-org/llama.cpp/releases/download/b13792/win-rocm.zip",
                    "size": 90_000_000u64
                },
                {
                    "name": "llama-b13792-bin-win-cpu-x64.zip",
                    "browser_download_url": "https://github.com/ggml-org/llama.cpp/releases/download/b13792/win-cpu.zip",
                    "size": 27_820_007u64,
                    "digest": "sha256:1e39b545b983fac538987761af0f28989606d8886d16d9f82e7e79c3afeec4eb"
                },
                {
                    "name": "llama-b13792-bin-ubuntu-cuda-12.8-x64.tar.gz",
                    "browser_download_url": "https://github.com/ggml-org/llama.cpp/releases/download/b13792/ubu-cuda.tar.gz",
                    "size": 300_000_000u64
                },
                {
                    "name": "llama-b13792-bin-ubuntu-vulkan-x64.tar.gz",
                    "browser_download_url": "https://github.com/ggml-org/llama.cpp/releases/download/b13792/ubu-vk.tar.gz",
                    "size": 35_000_000u64
                },
                {
                    "name": "llama-b13792-bin-ubuntu-x64.tar.gz",
                    "browser_download_url": "https://github.com/ggml-org/llama.cpp/releases/download/b13792/ubu-cpu.tar.gz",
                    "size": 24_874_748u64,
                    "digest": "sha256:7529fb6e7737c5cabea88703ca02d604482d3557c81c079ae6a5c9054fac32b5"
                },
                {
                    "name": "llama-b13792-bin-linux-arm64-snapdragon.tar.gz",
                    "browser_download_url": "https://github.com/ggml-org/llama.cpp/releases/download/b13792/snap.tar.gz",
                    "size": 19_000_000u64
                },
                {
                    "name": "llama-b13792-bin-macos-arm64.tar.gz",
                    "browser_download_url": "https://github.com/ggml-org/llama.cpp/releases/download/b13792/mac-arm.tar.gz",
                    "size": 17_968_696u64
                }
            ]
        })];

        let win = select_llama_cpp_cpu_asset(&releases, "windows", "x86_64").unwrap();
        assert_eq!(win.name, "llama-b13792-bin-win-cpu-x64.zip");
        assert_eq!(
            win.sha256.as_deref(),
            Some("1e39b545b983fac538987761af0f28989606d8886d16d9f82e7e79c3afeec4eb")
        );

        let linux = select_llama_cpp_cpu_asset(&releases, "linux", "x86_64").unwrap();
        assert_eq!(linux.name, "llama-b13792-bin-ubuntu-x64.tar.gz");
        assert_eq!(
            linux.sha256.as_deref(),
            Some("7529fb6e7737c5cabea88703ca02d604482d3557c81c079ae6a5c9054fac32b5")
        );

        let mac = select_llama_cpp_cpu_asset(&releases, "macos", "aarch64").unwrap();
        assert_eq!(mac.name, "llama-b13792-bin-macos-arm64.tar.gz");
        assert!(mac.sha256.is_none());

        // Linux aarch64 must NOT match `linux-arm64-snapdragon.tar.gz`.
        assert!(select_llama_cpp_cpu_asset(&releases, "linux", "aarch64").is_err());

        // GPU-only release must be skipped completely.
        let gpu_only = vec![json!({
            "tag_name": "b13799",
            "assets": [
                {
                    "name": "llama-b13799-bin-win-cuda-12.4-x64.zip",
                    "browser_download_url": "https://github.com/ggml-org/llama.cpp/releases/download/b13799/cuda.zip"
                },
                {
                    "name": "llama-b13799-bin-win-openvino-x64.zip",
                    "browser_download_url": "https://github.com/ggml-org/llama.cpp/releases/download/b13799/ov.zip"
                }
            ]
        })];
        assert!(select_llama_cpp_cpu_asset(&gpu_only, "windows", "x86_64").is_err());
    }

    #[test]
    fn gguf_blob_selector_handles_case_insensitive_bge_m3_and_rejects_traversal() {
        let bge_meta = json!({
            "siblings": [
                { "rfilename": "bge-m3-heads-q8_0-mixed.gguf", "size": 752_473_312u64 },
                {
                    "rfilename": "bge-m3-q8_0.gguf",
                    "size": 609_676_256u64,
                    "lfs": { "sha256": "777b9a12bd606063d0af16decb6857681871a7ec4a8126fab6cec7ed4fc426a8" }
                }
            ]
        });
        let picked = select_gguf_blob(&bge_meta, EmbedderPreset::BgeM3Q8).unwrap();
        assert_eq!(picked.leaf_name, "bge-m3-q8_0.gguf");
        assert_eq!(
            picked.sha256.as_deref(),
            Some("777b9a12bd606063d0af16decb6857681871a7ec4a8126fab6cec7ed4fc426a8")
        );

        assert!(sanitize_gguf_leaf_name("../evil.gguf").is_err());
        assert!(sanitize_gguf_leaf_name(".hidden.gguf").is_err());
        assert!(sanitize_gguf_leaf_name("not-gguf.bin").is_err());
    }

    #[test]
    fn auth_guard_enforces_loopback_peer_or_token_when_bound_outside_loopback() {
        let mut cfg = Config {
            bind: "0.0.0.0:8083".parse().unwrap(),
            api_token: None,
            ..Config::default()
        };
        let empty_headers = HeaderMap::new();
        let mut spoofed_xff = HeaderMap::new();
        spoofed_xff.insert("x-forwarded-for", "127.0.0.1".parse().unwrap());

        // Remote LAN peer without token -> 401 (even with spoofed X-Forwarded-For).
        let lan_peer: SocketAddr = "10.20.30.40:54321".parse().unwrap();
        assert!(ensure_embedder_action_authorized(&cfg, &empty_headers, Some(lan_peer)).is_err());
        assert!(ensure_embedder_action_authorized(&cfg, &spoofed_xff, Some(lan_peer)).is_err());
        assert!(ensure_embedder_action_authorized(&cfg, &empty_headers, None).is_err());

        // Kernel loopback peer (`127.0.0.1` and IPv4-mapped `::ffff:127.0.0.1`) -> allowed when no token configured.
        let lo_v4: SocketAddr = "127.0.0.1:54321".parse().unwrap();
        let lo_v6_mapped: SocketAddr = "[::ffff:127.0.0.1]:54321".parse().unwrap();
        assert!(ensure_embedder_action_authorized(&cfg, &empty_headers, Some(lo_v4)).is_ok());
        assert!(
            ensure_embedder_action_authorized(&cfg, &empty_headers, Some(lo_v6_mapped)).is_ok()
        );

        // Once SFOLTIRE_API_TOKEN is configured, even loopback peer must supply it.
        cfg.api_token = Some("top-secret-token".to_string());
        assert!(ensure_embedder_action_authorized(&cfg, &empty_headers, Some(lo_v4)).is_err());
        let mut authed = HeaderMap::new();
        authed.insert("authorization", "Bearer top-secret-token".parse().unwrap());
        assert!(ensure_embedder_action_authorized(&cfg, &authed, Some(lan_peer)).is_ok());
    }

    #[test]
    fn embedder_json_descriptor_matches_tray_managed_rs_schema_byte_for_byte() {
        let desc = EmbedderJsonDescriptor::new_llama_server(
            Path::new("C:/Apps/sfoltire/llama/llama-server.exe"),
            Path::new("C:/Apps/sfoltire/data/models/harrier-oss-v1-0.6B-Q4_K_M.gguf"),
            8082,
            "last",
        );
        let serialized = serde_json::to_string_pretty(&desc).expect("serialize embedder.json");
        let raw_val: Value = serde_json::from_str(&serialized).expect("valid json");
        let obj = raw_val.as_object().expect("json object");

        // Exact 3 keys expected by `scripts/install.ps1::Write-EmbedderJson` and
        // `crates/sfoltire-tray/src/managed.rs::EmbedderConfig`.
        let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["args", "command", "port"]);
        let cmd_pos = serialized.find("\"command\"").expect("command field");
        let args_pos = serialized.find("\"args\"").expect("args field");
        let port_pos = serialized.find("\"port\"").expect("port field");
        assert!(cmd_pos < args_pos && args_pos < port_pos);
        assert_eq!(
            obj["command"].as_str(),
            Some("C:/Apps/sfoltire/llama/llama-server.exe")
        );
        assert_eq!(obj["port"].as_u64(), Some(8082));
        assert_eq!(
            obj["args"],
            json!([
                "--model",
                "C:/Apps/sfoltire/data/models/harrier-oss-v1-0.6B-Q4_K_M.gguf",
                "--host",
                "127.0.0.1",
                "--port",
                "8082",
                "--embeddings",
                "--pooling",
                "last"
            ])
        );

        let parsed = parse_embedder_json(&serialized).expect("tray-compatible parser");
        assert_eq!(parsed, desc);
    }

    #[test]
    fn running_model_signatures_map_to_matching_presets() {
        let harrier = crate::embed::embed_space_signature("microsoft/harrier-oss-v1-0.6b");
        assert_eq!(
            match_preset_for_signature(Some(&harrier), "http://127.0.0.1:8082/v1"),
            Some("harrier-q4")
        );
        let gguf = crate::embed::embed_space_signature("harrier-oss-v1-0.6B-Q4_K_M.gguf");
        assert_eq!(
            match_preset_for_signature(Some(&gguf), "http://127.0.0.1:8082/v1"),
            Some("harrier-q4")
        );
        let qwen = crate::embed::embed_space_signature("qwen3-embedding:0.6b");
        assert_eq!(
            match_preset_for_signature(Some(&qwen), "http://127.0.0.1:11434/v1"),
            Some("ollama-qwen3")
        );
        assert_eq!(
            match_preset_for_signature(Some(&qwen), "http://127.0.0.1:8082/v1"),
            Some("qwen3-q8")
        );
        let bge = crate::embed::embed_space_signature("BAAI/bge-m3");
        assert_eq!(
            match_preset_for_signature(Some(&bge), "http://127.0.0.1:8084/v1"),
            Some("bge-m3-q8")
        );
        assert_eq!(match_preset_for_signature(Some("auto"), ""), None);
        assert_eq!(match_preset_for_signature(None, ""), None);
        assert_eq!(
            match_preset_for_signature(Some("nomic-embed-text"), ""),
            None
        );
        for p in [
            EmbedderPreset::HarrierQ4,
            EmbedderPreset::Qwen3Q8,
            EmbedderPreset::BgeM3Q8,
        ] {
            assert_eq!(
                match_preset_for_signature(Some(p.expected_space_signature()), ""),
                Some(p.as_str())
            );
        }
    }

    #[test]
    fn adopt_endpoint_only_accepts_loopback_http_urls() {
        assert_eq!(
            is_strict_loopback_http_embed_url("http://127.0.0.1:8082").as_deref(),
            Some("http://127.0.0.1:8082/v1")
        );
        assert_eq!(
            is_strict_loopback_http_embed_url("http://localhost:8082/v1/").as_deref(),
            Some("http://localhost:8082/v1")
        );
        for bad in [
            "https://127.0.0.1:8082/v1",
            "http://10.0.0.5:8082/v1",
            "http://evil.example:8082/v1",
            "http://127.0.0.1/v1",
            "http://host.docker.internal:8082/v1",
            "file:///etc/passwd",
            "",
        ] {
            assert!(
                is_strict_loopback_http_embed_url(bad).is_none(),
                "must reject {bad:?} on native host"
            );
        }

        // Inside Docker/Podman, `host.docker.internal:<port>` and `host.containers.internal:<port>`
        // over HTTP are also allowed, while arbitrary LAN/public/HTTPS/userinfo/query/path URLs
        // remain strictly blocked.
        assert_eq!(
            is_allowed_local_adopt_url("http://[::1]:8082", false).as_deref(),
            Some("http://[::1]:8082/v1")
        );
        assert_eq!(
            is_allowed_local_adopt_url("http://host.docker.internal:8082", true).as_deref(),
            Some("http://host.docker.internal:8082/v1")
        );
        assert_eq!(
            is_allowed_local_adopt_url("http://host.docker.internal:8082/v1/", true).as_deref(),
            Some("http://host.docker.internal:8082/v1")
        );
        assert_eq!(
            is_allowed_local_adopt_url("http://host.containers.internal:8082", true).as_deref(),
            Some("http://host.containers.internal:8082/v1")
        );
        assert!(
            is_allowed_local_adopt_url("http://host.containers.internal:8082/v1", false).is_none()
        );
        for bad_docker in [
            "https://host.docker.internal:8082/v1",
            "http://host.docker.internal/v1",
            "http://user:pass@127.0.0.1:8082/v1",
            "http://127.0.0.1:8082/v1?foo=bar",
            "http://127.0.0.1:8082/v1#frag",
            "http://127.0.0.1:8082/admin",
            "http://10.0.0.5:8082/v1",
            "http://evil.example:8082/v1",
        ] {
            assert!(
                is_allowed_local_adopt_url(bad_docker, true).is_none(),
                "must reject {bad_docker:?} inside Docker"
            );
        }

        assert_eq!(
            is_docker_bundled_embedder_host("http://embedder:8082").as_deref(),
            Some("embedder")
        );
        assert_eq!(
            is_docker_bundled_embedder_host("http://embedder-tei:80").as_deref(),
            Some("embedder-tei")
        );
        assert_eq!(
            is_docker_bundled_embedder_host("http://host.docker.internal:8082"),
            None
        );

        assert!(is_sfoltire_gateway_health(&json!({
            "ok": true,
            "db_ok": true,
            "embedding": { "ok": true },
            "active_flags": {}
        })));
        assert!(!is_sfoltire_gateway_health(&json!({
            "status": "ok",
            "model": "microsoft/harrier-oss-v1-0.6b"
        })));
    }

    #[tokio::test]
    async fn probes_detect_dedicated_embedder_reject_sibling_sfoltire_and_cleanup_embedder_json() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let http = reqwest::Client::new();

        // 1. Dedicated Harrier embedder probe returns normalized signature + matching preset.
        let emb_srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/health"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": true,
                "model": "microsoft/harrier-oss-v1-0.6b",
                "dimensions": 1024
            })))
            .mount(&emb_srv)
            .await;
        let det = EmbedderManager::probe_dedicated_embedder_at(
            &http,
            "127.0.0.1",
            emb_srv.address().port(),
        )
        .await
        .expect("dedicated embedder must be detected");
        assert_eq!(det.model_id, "microsoft/harrier-oss-v1-0.6b");
        assert_eq!(det.dim, 1024);
        assert_eq!(det.matching_preset, Some("harrier-q4"));

        // 2. Local OpenAI LLM probe extracts chat model + context length and skips embed models.
        let llm_srv = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [
                    { "id": "microsoft/harrier-oss-v1-0.6b", "dimensions": 1024 },
                    { "id": "Qwen4-35B-A3B", "max_model_len": 131072 }
                ]
            })))
            .mount(&llm_srv)
            .await;
        let llm = EmbedderManager::probe_local_openai_llm_at(
            &http,
            "127.0.0.1",
            llm_srv.address().port(),
            "llama.cpp / TabbyAPI",
        )
        .await
        .expect("local LLM must be detected");
        assert_eq!(llm.model_id, "Qwen4-35B-A3B");
        assert_eq!(llm.max_ctx, Some(131_072));
        assert_eq!(llm.model_count, 1);

        // 3. Sibling sfoltire gateway (exposes `/health` with `active_flags`/`db_ok`/`embedding`)
        //    must NEVER be suggested as a local upstream LLM.
        let sibling_gw = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/health"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": true,
                "db_ok": true,
                "embedding": { "ok": true },
                "active_flags": { "refold_stride": 3 }
            })))
            .mount(&sibling_gw)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [{ "id": "Qwen4-35B-A3B" }]
            })))
            .mount(&sibling_gw)
            .await;
        let sibling = EmbedderManager::probe_local_openai_llm_at(
            &http,
            "127.0.0.1",
            sibling_gw.address().port(),
            "llama.cpp",
        )
        .await;
        assert!(
            sibling.is_none(),
            "sibling sfoltire gateway must be filtered out of local LLM discovery"
        );

        // 4. Adopting an external embedder removes stale `embedder.json` so tray/reboot never
        //    respawns a competing managed worker.
        let scratch =
            std::env::temp_dir().join(format!("sfoltire-adopt-clean-{}", uuid::Uuid::new_v4()));
        let exe_dir = scratch.join("exe");
        let data_dir = scratch.join("data");
        std::fs::create_dir_all(&exe_dir).unwrap();
        std::fs::create_dir_all(&data_dir).unwrap();
        let desc = EmbedderJsonDescriptor::new_llama_server(
            Path::new("/usr/bin/llama-server"),
            Path::new("/tmp/model.gguf"),
            8082,
            "last",
        );
        write_embedder_json_atomic(&exe_dir, &data_dir, &desc).unwrap();
        assert!(exe_dir.join("embedder.json").exists());

        let mgr = EmbedderManager::new(EmbedderManagerOptions {
            exe_dir: exe_dir.clone(),
            data_dir: data_dir.clone(),
            ..EmbedderManagerOptions::default()
        });
        mgr.stop_managed_embedder_if_external("http://127.0.0.1:11434/v1")
            .await;
        assert!(
            !exe_dir.join("embedder.json").exists(),
            "adopting external embedder must clean stale embedder.json"
        );
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn local_llm_and_embedder_classifiers_and_ctx_extractor_handle_major_runtimes() {
        // Embedding models stay out of LLM suggestions and inside embedder discovery.
        for emb in [
            "microsoft/harrier-oss-v1-0.6b",
            "nomic-embed-text:latest",
            "all-minilm:l6-v2",
            "qwen3-embedding:0.6b",
            "BAAI/bge-m3",
        ] {
            assert!(
                is_likely_embedding_model_name(emb),
                "must classify {emb:?} as embedding model"
            );
        }
        for llm in [
            "Qwen4-35B-A3B",
            "llama3.3:70b",
            "deepseek-r1:14b",
            "mistral-small-24b",
        ] {
            assert!(
                !is_likely_embedding_model_name(llm),
                "must NOT classify chat LLM {llm:?} as embedding model"
            );
        }

        // Context-window extraction across TabbyAPI, vLLM, LM Studio, and llama.cpp schemas.
        assert_eq!(
            extract_max_ctx_from_model_json(&json!({ "parameters": { "max_seq_len": 131072 } })),
            Some(131_072)
        );
        assert_eq!(
            extract_max_ctx_from_model_json(&json!({ "max_model_len": 65536 })),
            Some(65_536)
        );
        assert_eq!(
            extract_max_ctx_from_model_json(&json!({ "context_length": 32768 })),
            Some(32_768)
        );
        assert_eq!(
            extract_max_ctx_from_model_json(&json!({ "meta": { "n_ctx_train": 131072 } })),
            Some(131_072)
        );
        assert_eq!(
            extract_max_ctx_from_model_json(&json!({ "max_model_len": 0 })),
            None
        );
    }

    #[test]
    fn archive_name_and_download_url_guards_reject_traversal_and_ssrf_hosts() {
        for bad_name in [
            "",
            ".hidden.tar.gz",
            "../llama-b1-bin-ubuntu-x64.tar.gz",
            "sub/llama-b1-bin-ubuntu-x64.tar.gz",
            "sub\\llama-b1-bin-win-cpu-x64.zip",
            "llama-b1-bin-win-cpu-x64.exe",
            "llama-b1-bin-ubuntu-x64.tar.gz\n",
        ] {
            assert!(
                sanitize_archive_asset_name(bad_name).is_err(),
                "must reject unsafe asset name {bad_name:?}"
            );
        }
        assert_eq!(
            sanitize_archive_asset_name("llama-b13792-bin-ubuntu-x64.tar.gz").unwrap(),
            "llama-b13792-bin-ubuntu-x64.tar.gz"
        );

        for blocked_url in [
            "http://api.github.com/repos/ggml-org/llama.cpp/releases",
            "https://localhost./evil.tar.gz",
            "https://sub.localhost/evil.tar.gz",
            "https://10.0.0.5/evil.tar.gz",
            "https://[fd12:3456::1]/evil.tar.gz",
            "https://[fe80::1]/evil.tar.gz",
            "https://[::1]/evil.tar.gz",
            "https://metadata.google.internal/computeMetadata/v1/",
            "https://evil.example.com/llama.tar.gz",
        ] {
            let parsed = reqwest::Url::parse(blocked_url).unwrap();
            assert!(
                !is_url_safe_for_download(&parsed, false),
                "must block download URL {blocked_url}"
            );
        }

        for allowed_url in [
            "https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=10",
            "https://github.com/ggml-org/llama.cpp/releases/download/b1/llama.zip",
            "https://objects.githubusercontent.com/github-production-release-asset/123",
            "https://huggingface.co/SuperPauly/harrier-oss-v1-0.6b-gguf/resolve/main/m.gguf",
            "https://cas-bridge.xethub.hf.co/xet-bridge-us/123",
        ] {
            let parsed = reqwest::Url::parse(allowed_url).unwrap();
            assert!(
                is_url_safe_for_download(&parsed, false),
                "must allow official download URL {allowed_url}"
            );
        }
    }

    #[test]
    fn tar_symlink_guard_blocks_root_escape_and_allows_intra_archive_rel_links() {
        // Legitimate shared-library symlink inside `build-dir/libggml.so -> libggml.so.0`.
        assert!(validate_tar_symlink_stays_within_root(
            Path::new("llama-b1/libggml.so"),
            Path::new("libggml.so.0")
        )
        .is_ok());
        assert!(validate_tar_symlink_stays_within_root(
            Path::new("llama-b1/bin/libggml.so"),
            Path::new("../lib/libggml.so.0")
        )
        .is_ok());

        // Escaping `dest_dir` via `..` or absolute symlink target -> rejected!
        assert!(validate_tar_symlink_stays_within_root(
            Path::new("llama-b1/escape"),
            Path::new("../../etc/passwd")
        )
        .is_err());
        assert!(validate_tar_symlink_stays_within_root(
            Path::new("escape"),
            Path::new("../outside")
        )
        .is_err());
        assert!(validate_tar_symlink_stays_within_root(
            Path::new("llama-b1/abs"),
            Path::new("/etc/passwd")
        )
        .is_err());
    }
}
