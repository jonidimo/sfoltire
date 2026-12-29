//! Runtime & `.env` management for named secondary upstreams (`/u/<alias>/v1`).
//!
//! Security invariants:
//! - Raw API keys are **NEVER** persisted to PostgreSQL (`gateway_settings` or any
//!   other table) and **NEVER** returned in HTTP responses (`GET`, `POST`, `DELETE`).
//! - Mutations reject the reserved `default` alias, enforce `[a-z0-9_-]+` on
//!   aliases, reject `\r` / `\n` / `\0` across every field (anti-`.env` injection),
//!   and require a valid `SFOLTIRE_API_TOKEN` whenever `SFOLTIRE_BIND` is non-loopback.
//! - `.env` updates create a non-clobbering `<path>.bak` backup first (`0600` on
//!   Unix) and atomically replace `<path>` via a `0600` temporary sibling. When
//!   `.env` is unwritable (e.g. inside Docker without a writable `.env` bind mount),
//!   the runtime upstream map still hot-reloads in memory and the response carries
//!   `env_persisted: false` plus a masked `env_snippet` (`CHANGE_ME`) for manual copy.

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};

use axum::http::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::{
    normalize_v1_base_url, same_origin, upstream_alias_env_key, Config, ReasoningEffortMap,
    ThinkingToggleMode, UpstreamProfile,
};
use crate::db::store;
use crate::error::GatewayError;
use crate::Gateway;

/// Public, non-secret representation of a configured secondary upstream.
/// Never carries raw API keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpstreamListItem {
    pub alias: String,
    pub url: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_ctx: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort_map: Option<String>,
    pub has_api_key: bool,
    pub env_snippet: String,
}

impl UpstreamListItem {
    pub fn from_profile(profile: &UpstreamProfile) -> Self {
        let has_api_key = profile.resolve_api_key().is_some();
        let thinking_mode = profile.thinking_toggle_mode.map(|m| m.as_str().to_string());
        let reasoning_effort_map = profile.reasoning_effort_map.map(|m| m.as_str().to_string());
        Self {
            alias: profile.alias.clone(),
            url: profile.base_url.clone(),
            base_url: profile.base_url.clone(),
            max_ctx: profile.max_ctx,
            model: profile.default_model.clone(),
            thinking_mode,
            reasoning_effort_map,
            has_api_key,
            env_snippet: format_upstream_env_snippet(profile, true),
        }
    }
}

/// Request body for `POST /v1/upstreams`.
#[derive(Clone, Default, Deserialize)]
pub struct UpsertUpstreamInput {
    pub alias: String,
    #[serde(alias = "base_url")]
    pub url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub clear_api_key: bool,
    #[serde(default)]
    pub max_ctx: Option<usize>,
    #[serde(default, alias = "default_model")]
    pub model: Option<String>,
    #[serde(default, alias = "thinking_toggle_mode")]
    pub thinking_mode: Option<String>,
    #[serde(default)]
    pub reasoning_effort_map: Option<String>,
}

impl fmt::Debug for UpsertUpstreamInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpsertUpstreamInput")
            .field("alias", &self.alias)
            .field("url", &self.url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("clear_api_key", &self.clear_api_key)
            .field("max_ctx", &self.max_ctx)
            .field("model", &self.model)
            .field("thinking_mode", &self.thinking_mode)
            .field("reasoning_effort_map", &self.reasoning_effort_map)
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct ValidatedUpstreamInput {
    pub alias: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub clear_api_key: bool,
    pub max_ctx: Option<usize>,
    pub default_model: Option<String>,
    pub thinking_toggle_mode: Option<ThinkingToggleMode>,
    pub reasoning_effort_map: Option<ReasoningEffortMap>,
}

fn reject_ctl_or_newline(field: &str, raw: &str) -> Result<(), GatewayError> {
    if raw.contains(['\r', '\n', '\0']) {
        return Err(GatewayError::bad_request(format!(
            "{field} must not contain CR, LF, or NUL characters"
        )));
    }
    Ok(())
}

/// Strict `[a-z0-9_-]+` validation for dynamic upstream management (`POST`/`DELETE /v1/upstreams`).
pub fn validate_managed_alias(raw: &str) -> Result<String, GatewayError> {
    reject_ctl_or_newline("alias", raw)?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Err(GatewayError::bad_request(
            "upstream alias must be 1..=64 characters matching [a-z0-9_-]+",
        ));
    }
    if trimmed.eq_ignore_ascii_case("default") {
        return Err(GatewayError::bad_request(
            "upstream alias 'default' is reserved for SFOLTIRE_UPSTREAM",
        ));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(GatewayError::bad_request(
            "upstream alias must match [a-z0-9_-]+ (lowercase ASCII letters, digits, '_' or '-')",
        ));
    }
    Ok(trimmed.to_string())
}

pub fn validate_upsert_input(
    input: &UpsertUpstreamInput,
) -> Result<ValidatedUpstreamInput, GatewayError> {
    let alias = validate_managed_alias(&input.alias)?;
    reject_ctl_or_newline("url", &input.url)?;
    let trimmed_url = input.url.trim();
    if trimmed_url.is_empty() || trimmed_url.chars().any(char::is_whitespace) {
        return Err(GatewayError::bad_request(
            "url must be a valid http:// or https:// base URL without whitespace",
        ));
    }
    let parsed_url = reqwest::Url::parse(trimmed_url)
        .map_err(|e| GatewayError::bad_request(format!("invalid upstream url: {e}")))?;
    if !matches!(parsed_url.scheme(), "http" | "https")
        || parsed_url.host_str().unwrap_or("").is_empty()
    {
        return Err(GatewayError::bad_request(
            "url must use http:// or https:// with a non-empty host",
        ));
    }
    let base_url = normalize_v1_base_url(trimmed_url);

    let api_key = match &input.api_key {
        Some(raw) => {
            reject_ctl_or_newline("api_key", raw)?;
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        None => None,
    };

    let default_model = match &input.model {
        Some(raw) => {
            reject_ctl_or_newline("model", raw)?;
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        }
        None => None,
    };

    let thinking_toggle_mode = match &input.thinking_mode {
        Some(raw) => {
            reject_ctl_or_newline("thinking_mode", raw)?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(ThinkingToggleMode::parse(trimmed).ok_or_else(|| {
                    GatewayError::bad_request(format!(
                        "invalid thinking_mode {trimmed:?} (expected auto|tabby|llamacpp|openai_effort|ollama|none)"
                    ))
                })?)
            }
        }
        None => None,
    };

    let reasoning_effort_map = match &input.reasoning_effort_map {
        Some(raw) => {
            reject_ctl_or_newline("reasoning_effort_map", raw)?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(ReasoningEffortMap::parse(trimmed).ok_or_else(|| {
                    GatewayError::bad_request(format!(
                        "invalid reasoning_effort_map {trimmed:?} (expected passthrough|medium_to_low|medium_to_high|strip)"
                    ))
                })?)
            }
        }
        None => None,
    };

    Ok(ValidatedUpstreamInput {
        alias,
        base_url,
        api_key,
        clear_api_key: input.clear_api_key,
        max_ctx: input.max_ctx.filter(|&c| c > 0),
        default_model,
        thinking_toggle_mode,
        reasoning_effort_map,
    })
}

/// Require valid `SFOLTIRE_API_TOKEN` whenever configured OR whenever the gateway
/// bind address is non-loopback (`0.0.0.0`, LAN IP, `[::]`). Loopback (`127.0.0.1`
/// or `::1`) without a configured token is allowed.
pub fn ensure_upstream_mutation_authorized(
    cfg: &Config,
    headers: &HeaderMap,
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
            if cfg.bind.ip().is_loopback() {
                Ok(())
            } else {
                Err(GatewayError::Unauthorized(
                    "SFOLTIRE_API_TOKEN is required to modify upstreams when SFOLTIRE_BIND is non-loopback".to_string(),
                ))
            }
        }
    }
}

fn format_dotenv_value(val: &str) -> String {
    let needs_quotes = val.is_empty()
        || val.contains(|c: char| {
            c.is_whitespace() || matches!(c, '#' | '"' | '\'' | '\\' | '$' | '`')
        });
    if !needs_quotes {
        return val.to_string();
    }
    let mut out = String::with_capacity(val.len() + 4);
    out.push('"');
    for ch in val.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            // Escape `$` as `\$` so `dotenvy` never performs `$VAR` / `${VAR}`
            // substitution against `DATABASE_URL` or `SFOLTIRE_API_TOKEN` on reload.
            '$' => out.push_str("\\$"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Format the `.env` block for one `UpstreamProfile`.
///
/// When `mask_secret == true` (used for ALL HTTP responses and UI snippets),
/// any configured API key is rendered as `CHANGE_ME` so raw secrets are never
/// echoed over HTTP.
pub fn format_upstream_env_snippet(profile: &UpstreamProfile, mask_secret: bool) -> String {
    let key = upstream_alias_env_key(&profile.alias);
    let mut lines = vec![
        format!(
            "# sfoltire upstream: {} (/u/{}/v1)",
            profile.alias, profile.alias
        ),
        format!(
            "SFOLTIRE_UPSTREAM_{key}_URL={}",
            format_dotenv_value(&profile.base_url)
        ),
    ];
    let resolved_secret = profile.resolve_api_key();
    if let Some(secret) = resolved_secret {
        let shown = if mask_secret {
            "CHANGE_ME".to_string()
        } else {
            format_dotenv_value(&secret)
        };
        lines.push(format!("SFOLTIRE_UPSTREAM_{key}_API_KEY={shown}"));
    }
    if let Some(max_ctx) = profile.max_ctx.filter(|&c| c > 0) {
        lines.push(format!("SFOLTIRE_UPSTREAM_{key}_MAX_CTX={max_ctx}"));
    }
    if let Some(ref model) = profile.default_model {
        if !model.trim().is_empty() {
            lines.push(format!(
                "SFOLTIRE_UPSTREAM_{key}_MODEL={}",
                format_dotenv_value(model.trim())
            ));
        }
    }
    if let Some(mode) = profile.thinking_toggle_mode {
        lines.push(format!(
            "SFOLTIRE_UPSTREAM_{key}_THINKING_MODE={}",
            mode.as_str()
        ));
    }
    if let Some(effort_map) = profile.reasoning_effort_map {
        lines.push(format!(
            "SFOLTIRE_UPSTREAM_{key}_REASONING_EFFORT_MAP={}",
            effort_map.as_str()
        ));
    }
    lines.join("\n")
}

fn is_controlled_alias_line(line: &str, alias: &str, env_key: &str) -> bool {
    let trimmed = line.trim();
    if let Some(rest) = trimmed.strip_prefix("# sfoltire upstream:") {
        let tag = rest.trim();
        if tag == alias
            || tag
                .strip_prefix(alias)
                .is_some_and(|tail| tail.starts_with(char::is_whitespace))
        {
            return true;
        }
    }
    if trimmed.starts_with('#') {
        return false;
    }
    let body = trimmed
        .strip_prefix("export")
        .filter(|r| r.starts_with(char::is_whitespace))
        .map(str::trim_start)
        .unwrap_or(trimmed);
    let Some((var_name, _)) = body.split_once('=') else {
        return false;
    };
    let var_name = var_name.trim();
    matches!(
        var_name,
        n if n == format!("SFOLTIRE_UPSTREAM_{env_key}_URL")
            || n == format!("SFOLTIRE_UPSTREAM_{env_key}_API_KEY")
            || n == format!("SFOLTIRE_UPSTREAM_{env_key}_MAX_CTX")
            || n == format!("SFOLTIRE_UPSTREAM_{env_key}_MODEL")
            || n == format!("SFOLTIRE_UPSTREAM_{env_key}_THINKING_MODE")
            || n == format!("SFOLTIRE_UPSTREAM_{env_key}_REASONING_EFFORT_MAP")
    )
}

/// Pure `.env` content transformer: strips any previous `SFOLTIRE_UPSTREAM_<KEY>_*`
/// lines for `alias` and (when `replacement` is `Some`) appends the updated block.
pub fn rewrite_dotenv_for_upstream(
    existing: &str,
    alias: &str,
    replacement: Option<&UpstreamProfile>,
) -> String {
    let env_key = upstream_alias_env_key(alias);
    let mut kept: Vec<&str> = existing
        .lines()
        .filter(|line| !is_controlled_alias_line(line, alias, &env_key))
        .collect();
    while kept.last().is_some_and(|l| l.trim().is_empty()) {
        kept.pop();
    }
    let mut out = kept.join("\n");
    if let Some(profile) = replacement {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&format_upstream_env_snippet(profile, false));
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Atomically write `contents` to `path` with `0600` permissions on Unix,
/// creating a non-clobbering `<path>.bak` (`0600`) backup first when `path`
/// already exists.
pub fn write_dotenv_atomic_with_backup(path: &Path, contents: &str) -> std::io::Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp = dir.join(format!(
        ".env.tmp.{}.{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let write_res = (|| -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }

    if path.exists() {
        let backup = PathBuf::from(format!("{}.bak", path.display()));
        if !backup.exists() {
            let existing_bytes = match std::fs::read(path) {
                Ok(b) => b,
                Err(err) => {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(err);
                }
            };
            let bak_res = (|| -> std::io::Result<()> {
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let mut bak_file = options.open(&backup)?;
                bak_file.write_all(&existing_bytes)?;
                bak_file.sync_all()?;
                Ok(())
            })();
            if let Err(err) = bak_res {
                if err.kind() != std::io::ErrorKind::AlreadyExists {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(err);
                }
            }
        }
    }

    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(_first_err) => {
            #[cfg(windows)]
            {
                if path.exists() {
                    let _ = std::fs::remove_file(path);
                }
                if std::fs::rename(&tmp, path).is_ok() {
                    return Ok(());
                }
            }
            let _ = std::fs::remove_file(&tmp);
            Err(_first_err)
        }
    }
}

async fn clear_legacy_db_upstreams_override(gw: &Gateway) {
    if let Ok(mut saved) = store::load_gateway_settings(&gw.pool).await {
        if let Some(Value::Object(mut runtime_obj)) = saved.remove("runtime") {
            if runtime_obj.remove("upstreams").is_some() {
                let _ =
                    store::save_gateway_setting(&gw.pool, "runtime", &Value::Object(runtime_obj))
                        .await;
            }
        }
    }
}

pub fn list_upstreams(cfg: &Config) -> Value {
    let items: Vec<UpstreamListItem> = cfg
        .upstreams
        .values()
        .map(UpstreamListItem::from_profile)
        .collect();
    json!({ "upstreams": items })
}

pub async fn upsert_upstream(
    gw: &Gateway,
    headers: &HeaderMap,
    raw_input: UpsertUpstreamInput,
) -> Result<Value, GatewayError> {
    let _guard = gw.upstream_env_lock.lock().await;
    let current_cfg = gw.config();
    ensure_upstream_mutation_authorized(&current_cfg, headers)?;
    let valid = validate_upsert_input(&raw_input)?;

    let target_env_key = upstream_alias_env_key(&valid.alias);
    if let Some(colliding) = current_cfg.upstreams.keys().find(|existing| {
        *existing != &valid.alias && upstream_alias_env_key(existing) == target_env_key
    }) {
        return Err(GatewayError::Conflict(format!(
            "alias '{}' collides with existing alias '{}' on SFOLTIRE_UPSTREAM_{}_*",
            valid.alias, colliding, target_env_key
        )));
    }

    // Use `Some(String::new())` when no key is active (cleared, origin changed,
    // or newly created without a key) so `UpstreamProfile::resolve_api_key`
    // never falls back to a stale boot-time `std::env` variable populated by `dotenvy`.
    let effective_key = if valid.clear_api_key {
        Some(String::new())
    } else if let Some(explicit) = valid.api_key.clone() {
        Some(explicit)
    } else {
        let kept = current_cfg.upstreams.get(&valid.alias).and_then(|prev| {
            same_origin(&prev.base_url, &valid.base_url)
                .then(|| prev.resolve_api_key())
                .flatten()
        });
        Some(kept.unwrap_or_default())
    };

    let suppress_default_env = effective_key.as_deref().is_none_or(str::is_empty);

    let profile = UpstreamProfile {
        alias: valid.alias.clone(),
        base_url: valid.base_url,
        api_key_env: None,
        api_key: effective_key,
        max_ctx: valid.max_ctx,
        thinking_toggle_mode: valid.thinking_toggle_mode,
        reasoning_effort_map: valid.reasoning_effort_map,
        default_model: valid.default_model,
        suppress_default_env,
    };

    let mut next_cfg = (*current_cfg).clone();
    if suppress_default_env {
        next_cfg
            .suppressed_upstream_env_keys
            .insert(target_env_key.clone());
    } else {
        next_cfg
            .suppressed_upstream_env_keys
            .remove(&target_env_key);
    }
    next_cfg
        .upstreams
        .insert(valid.alias.clone(), profile.clone());

    let (env_persisted, env_warning) = match &next_cfg.env_file_path {
        Some(path) => {
            let existing = if path.exists() {
                std::fs::read_to_string(path).ok()
            } else {
                Some(String::new())
            };
            match existing {
                Some(prev_text) => {
                    let updated_text =
                        rewrite_dotenv_for_upstream(&prev_text, &valid.alias, Some(&profile));
                    match write_dotenv_atomic_with_backup(path, &updated_text) {
                        Ok(()) => (true, None),
                        Err(err) => (false, Some(format!("could not write {}: {err}", path.display()))),
                    }
                }
                None => (
                    false,
                    Some(format!("could not read existing {}", path.display())),
                ),
            }
        }
        None => (
            false,
            Some(".env path is not configured or writable in this runtime; copy the .env block manually to persist across restarts".to_string()),
        ),
    };

    gw.apply_config(next_cfg.clone())?;
    if env_persisted {
        clear_legacy_db_upstreams_override(gw).await;
    }

    let item = UpstreamListItem::from_profile(&profile);
    let all: Vec<UpstreamListItem> = next_cfg
        .upstreams
        .values()
        .map(UpstreamListItem::from_profile)
        .collect();

    Ok(json!({
        "saved": true,
        "hot_reloaded": true,
        "env_persisted": env_persisted,
        "env_warning": env_warning,
        "env_snippet": item.env_snippet,
        "upstream": item,
        "upstreams": all,
    }))
}

pub async fn delete_upstream(
    gw: &Gateway,
    headers: &HeaderMap,
    raw_alias: &str,
) -> Result<Value, GatewayError> {
    let _guard = gw.upstream_env_lock.lock().await;
    let current_cfg = gw.config();
    ensure_upstream_mutation_authorized(&current_cfg, headers)?;
    let alias = validate_managed_alias(raw_alias)?;

    let mut next_cfg = (*current_cfg).clone();
    let Some(removed) = next_cfg.upstreams.remove(&alias) else {
        return Err(GatewayError::NotFound(format!(
            "upstream alias '{alias}' not found"
        )));
    };

    let (env_persisted, env_warning) = match &next_cfg.env_file_path {
        Some(path) => {
            if !path.exists() {
                (true, None)
            } else {
                match std::fs::read_to_string(path) {
                    Ok(prev_text) => {
                        let updated_text = rewrite_dotenv_for_upstream(&prev_text, &alias, None);
                        match write_dotenv_atomic_with_backup(path, &updated_text) {
                            Ok(()) => (true, None),
                            Err(err) => (
                                false,
                                Some(format!("could not update {}: {err}", path.display())),
                            ),
                        }
                    }
                    Err(err) => (
                        false,
                        Some(format!("could not read {}: {err}", path.display())),
                    ),
                }
            }
        }
        None => (
            false,
            Some(".env path is not configured or writable in this runtime; remove SFOLTIRE_UPSTREAM_<ALIAS>_* lines manually to persist across restarts".to_string()),
        ),
    };

    gw.apply_config(next_cfg.clone())?;
    if env_persisted {
        clear_legacy_db_upstreams_override(gw).await;
    }

    let removed_snippet = format_upstream_env_snippet(&removed, true);
    let all: Vec<UpstreamListItem> = next_cfg
        .upstreams
        .values()
        .map(UpstreamListItem::from_profile)
        .collect();

    Ok(json!({
        "deleted": true,
        "alias": alias,
        "hot_reloaded": true,
        "env_persisted": env_persisted,
        "env_warning": env_warning,
        "removed_env_snippet": removed_snippet,
        "upstreams": all,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_upsert_rejects_default_bad_charset_and_crlf_injection() {
        let base = UpsertUpstreamInput {
            alias: "openrouter".to_string(),
            url: "https://openrouter.ai/api/v1".to_string(),
            api_key: None,
            clear_api_key: false,
            max_ctx: Some(163_840),
            model: None,
            thinking_mode: None,
            reasoning_effort_map: None,
        };
        assert!(validate_upsert_input(&base).is_ok());

        for bad_alias in [
            "default", "DEFAULT", "Upper", "bad.dot", "a/b", "a b", "ok\nX=1",
        ] {
            let mut item = base.clone();
            item.alias = bad_alias.to_string();
            assert!(
                validate_upsert_input(&item).is_err(),
                "expected rejection for alias {bad_alias:?}"
            );
        }

        for injected in [
            "https://openrouter.ai/api/v1\nSFOLTIRE_API_TOKEN=evil",
            "https://openrouter.ai/api/v1\r\n",
            "ftp://openrouter.ai/v1",
        ] {
            let mut item = base.clone();
            item.url = injected.to_string();
            assert!(validate_upsert_input(&item).is_err());
        }

        let mut bad_key = base.clone();
        bad_key.api_key = Some("secret\nDATABASE_URL=evil".to_string());
        assert!(validate_upsert_input(&bad_key).is_err());
    }

    #[test]
    fn rewrite_dotenv_preserves_other_vars_and_never_exposes_key_in_masked_snippet() {
        let initial = "# Header comment\nDATABASE_URL=postgres://sfoltire:CHANGE_ME@127.0.0.1:5433/sfoltire\nSFOLTIRE_UPSTREAM_OPENROUTER_URL=https://old.example/v1\nSFOLTIRE_UPSTREAM_OPENROUTER_API_KEY=old-key\n";
        let profile = UpstreamProfile {
            alias: "openrouter".to_string(),
            base_url: "https://openrouter.ai/api/v1".to_string(),
            api_key_env: None,
            api_key: Some("super-secret-value-123".to_string()),
            max_ctx: Some(163_840),
            thinking_toggle_mode: Some(ThinkingToggleMode::OpenAiEffort),
            reasoning_effort_map: None,
            default_model: Some("anthropic/claude-sonnet-4".to_string()),
            suppress_default_env: false,
        };
        let rewritten = rewrite_dotenv_for_upstream(initial, "openrouter", Some(&profile));
        assert!(rewritten.contains("# Header comment"));
        assert!(rewritten.contains("DATABASE_URL=postgres://"));
        assert!(!rewritten.contains("old.example"));
        assert!(!rewritten.contains("old-key"));
        assert!(rewritten.contains("SFOLTIRE_UPSTREAM_OPENROUTER_URL=https://openrouter.ai/api/v1"));
        assert!(rewritten.contains("SFOLTIRE_UPSTREAM_OPENROUTER_API_KEY=super-secret-value-123"));
        assert!(rewritten.contains("SFOLTIRE_UPSTREAM_OPENROUTER_MAX_CTX=163840"));

        let masked = format_upstream_env_snippet(&profile, true);
        assert!(!masked.contains("super-secret-value-123"));
        assert!(masked.contains("SFOLTIRE_UPSTREAM_OPENROUTER_API_KEY=CHANGE_ME"));

        let removed = rewrite_dotenv_for_upstream(&rewritten, "openrouter", None);
        assert!(!removed.contains("SFOLTIRE_UPSTREAM_OPENROUTER_"));
        assert!(removed.contains("DATABASE_URL=postgres://"));
    }

    #[test]
    fn dotenv_dollar_values_round_trip_literally_without_expanding_secrets() {
        let base_env = "DATABASE_URL=postgres://admin:TOP_SECRET_DB_PASS@127.0.0.1:5433/sfoltire\n\
                        SFOLTIRE_API_TOKEN=TOP_SECRET_GW_TOKEN\n";
        let profile = UpstreamProfile {
            alias: " dollar-test ".trim().to_string(),
            base_url: "https://example.com/v1".to_string(),
            api_key_env: None,
            api_key: Some("lit$key${SFOLTIRE_API_TOKEN}unclosed${".to_string()),
            max_ctx: None,
            thinking_toggle_mode: None,
            reasoning_effort_map: None,
            default_model: Some("${DATABASE_URL}".to_string()),
            suppress_default_env: false,
        };
        let written = rewrite_dotenv_for_upstream(base_env, "dollar-test", Some(&profile));
        let parsed: std::collections::HashMap<String, String> =
            dotenvy::from_read_iter(written.as_bytes())
                .map(|r| r.expect("dotenvy must parse escaped dollar values cleanly"))
                .collect();
        assert_eq!(
            parsed
                .get("SFOLTIRE_UPSTREAM_DOLLAR_TEST_MODEL")
                .map(String::as_str),
            Some("${DATABASE_URL}"),
            "dotenvy must not expand ${{DATABASE_URL}} into model"
        );
        assert_eq!(
            parsed
                .get("SFOLTIRE_UPSTREAM_DOLLAR_TEST_API_KEY")
                .map(String::as_str),
            Some("lit$key${SFOLTIRE_API_TOKEN}unclosed${"),
            "dotenvy must preserve literal '$' and unclosed '${{' in api_key"
        );
    }

    #[test]
    fn cleared_or_origin_reset_profile_suppresses_process_env_fallback() {
        let env_var = "SFOLTIRE_UPSTREAM_BOOTENVTEST_API_KEY";
        std::env::set_var(env_var, "boot-env-secret-value");
        let inherited = UpstreamProfile {
            alias: "bootenvtest".to_string(),
            base_url: "https://a.example/v1".to_string(),
            api_key_env: None,
            api_key: None,
            max_ctx: None,
            thinking_toggle_mode: None,
            reasoning_effort_map: None,
            default_model: None,
            suppress_default_env: false,
        };
        assert_eq!(
            inherited.resolve_api_key().as_deref(),
            Some("boot-env-secret-value")
        );

        let cleared = UpstreamProfile {
            api_key: Some(String::new()),
            base_url: "https://b.example/v1".to_string(),
            ..inherited
        };
        assert_eq!(
            cleared.resolve_api_key(),
            None,
            "Some(\"\") tombstone must suppress boot-time std::env fallback"
        );
        std::env::remove_var(env_var);
    }
}
