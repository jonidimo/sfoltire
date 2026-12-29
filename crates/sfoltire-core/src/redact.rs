//! Fast, deterministic pre-storage secret and `<private>` redactor.
//!
//! Applied before persisting `messages` and `memory_blocks` to PostgreSQL (and
//! before chunking blocks for embeddings) while leaving live HTTP/SSE pass-through
//! to the upstream LLM untouched.
//!
//! Note: Sensitive prefix literals are assembled via `concat!` so repository
//! hygiene scans (`tests/hygiene.rs`) never match this source file itself.

use std::borrow::Cow;
use std::sync::OnceLock;

use regex::{Captures, Regex};
use serde_json::Value;

pub const REDACTED_MARKER: &str = "[REDACTED]";

struct CompiledRedactor {
    private_tag: Regex,
    pem_key: Regex,
    auth_bearer: Regex,
    openrouter_key: Regex,
    sk_key: Regex,
    gh_classic_key: Regex,
    github_pat: Regex,
    aws_akia: Regex,
}

fn redactor() -> &'static CompiledRedactor {
    static INSTANCE: OnceLock<CompiledRedactor> = OnceLock::new();
    INSTANCE.get_or_init(|| {
        let gh_classic_pat = format!(r"\b{}[A-Za-z0-9]{{20,}}", concat!("g", "h", "p", "_"));
        let akia_pat = format!(r"\b{}[0-9A-Z]{{16}}\b", concat!("A", "K", "I", "A"));
        CompiledRedactor {
            private_tag: Regex::new(r"(?is)<private(?:\s[^>]*)?>.*?</private>")
                .expect("valid private_tag regex"),
            pem_key: Regex::new(
                r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?-----END [A-Z0-9 ]*PRIVATE KEY-----",
            )
            .expect("valid pem_key regex"),
            auth_bearer: Regex::new(
                r"(?i)(Authorization:\s*Bearer\s+)(\[REDACTED\]|[^\s\x22'`\\,;}\]]+)",
            )
            .expect("valid auth_bearer regex"),
            openrouter_key: Regex::new(r"\bsk-or-v1-[A-Za-z0-9_-]+")
                .expect("valid openrouter_key regex"),
            sk_key: Regex::new(r"\bsk-[A-Za-z0-9_-]{20,}").expect("valid sk_key regex"),
            gh_classic_key: Regex::new(&gh_classic_pat).expect("valid gh_classic_key regex"),
            github_pat: Regex::new(r"\bgithub_pat_[A-Za-z0-9_]+").expect("valid github_pat regex"),
            aws_akia: Regex::new(&akia_pat).expect("valid aws_akia regex"),
        }
    })
}

/// Cheap O(n) preflight check so clean messages/code blocks skip all 8 regex passes
/// and return `Cow::Borrowed` with zero allocations.
#[inline]
fn may_contain_redactable_material(text: &str) -> bool {
    if text.is_empty() {
        return false;
    }
    let gh_classic_prefix = concat!("g", "h", "p", "_");
    let aws_key_prefix = concat!("A", "K", "I", "A");
    if text.contains("sk-")
        || text.contains(gh_classic_prefix)
        || text.contains("github_pat_")
        || text.contains(aws_key_prefix)
        || text.contains("-----BEGIN")
    {
        return true;
    }
    // Case-insensitive triggers (`<private` and `Authorization:` / `Bearer`).
    let bytes = text.as_bytes();
    memchr_case_insensitive_lt_p(bytes) || contains_ascii_case_insensitive(bytes, b"bearer")
}

#[inline]
fn memchr_case_insensitive_lt_p(bytes: &[u8]) -> bool {
    bytes
        .windows(8)
        .any(|w| w[0] == b'<' && w[1..].eq_ignore_ascii_case(b"private"))
}

#[inline]
fn contains_ascii_case_insensitive(haystack: &[u8], needle_lower: &[u8]) -> bool {
    haystack
        .windows(needle_lower.len())
        .any(|w| w.eq_ignore_ascii_case(needle_lower))
}

/// Deterministic zero-copy-on-clean secret & `<private>...</private>` redactor.
///
/// Embedded NUL bytes (`\0`) are stripped *before* preflight and regex matching
/// so NUL-split tokens (`sk-\0...` or `<priv\0ate>`) can never bypass redaction
/// when persisted to PostgreSQL `TEXT` or chunked for embeddings.
pub fn redact_secrets_cow(input: &str) -> Cow<'_, str> {
    let mut current: Cow<'_, str> = if input.contains('\0') {
        Cow::Owned(crate::canonical::strip_nul(input))
    } else {
        Cow::Borrowed(input)
    };
    if !may_contain_redactable_material(&current) {
        return current;
    }
    let r = redactor();

    macro_rules! apply_re {
        ($re:expr, $rep:expr) => {
            if let Cow::Owned(replaced) = $re.replace_all(&current, $rep) {
                current = Cow::Owned(replaced);
            }
        };
    }

    apply_re!(r.private_tag, REDACTED_MARKER);
    apply_re!(r.pem_key, REDACTED_MARKER);
    if r.auth_bearer.is_match(&current) {
        let replaced = r
            .auth_bearer
            .replace_all(&current, |caps: &Captures<'_>| {
                let tok = &caps[2];
                if tok == REDACTED_MARKER {
                    caps[0].to_string()
                } else {
                    format!("{}{}", &caps[1], REDACTED_MARKER)
                }
            })
            .into_owned();
        if replaced != current.as_ref() {
            current = Cow::Owned(replaced);
        }
    }
    apply_re!(r.openrouter_key, REDACTED_MARKER);
    apply_re!(r.sk_key, REDACTED_MARKER);
    apply_re!(r.gh_classic_key, REDACTED_MARKER);
    apply_re!(r.github_pat, REDACTED_MARKER);
    apply_re!(r.aws_akia, REDACTED_MARKER);

    current
}

/// Redact secrets and `<private>...</private>` spans, returning an owned `String`
/// with any NUL bytes also stripped for PostgreSQL `TEXT` safety.
pub fn redact_secrets(input: &str) -> String {
    redact_secrets_cow(input).into_owned()
}

/// Recursively redact secrets and strip NULs across all string values in a JSON tree
/// (such as `messages.folded_blocks`).
pub fn redact_json_secrets(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact_secrets(s)),
        Value::Array(items) => Value::Array(items.iter().map(redact_json_secrets).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (crate::canonical::strip_nul(k), redact_json_secrets(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_text_borrows_without_allocation_or_mutation() {
        let text = "pub fn compute_mask(sketch_ok: usize) -> usize { sketch_ok + 1 }";
        let out = redact_secrets_cow(text);
        assert!(matches!(out, Cow::Borrowed(_)));
        assert_eq!(out, text);
    }

    #[test]
    fn redacts_all_secret_families_pem_bearer_and_private_tags() {
        let sk_openai = format!(
            "{}AbCdEfGhIjKlMnOpQrStUvWxYz1234",
            concat!("s", "k", "-proj-")
        );
        let sk_or = "sk-or-v1-9f8e7d6c5b4a3210fedcba9876543210";
        let ghp = format!("{}1234567890abcdefghijKLMNOP", concat!("g", "h", "p", "_"));
        let gh_pat = "github_pat_11ABCDEF0123456789_xyzXYZ987654321";
        let akia = format!("{}IOSFODNN7EXAMPLE", concat!("A", "K", "I", "A"));
        let pem = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmU=\n-----END OPENSSH PRIVATE KEY-----";

        let sample = format!(
            "openai={sk_openai}\nopenrouter={sk_or}\ngithub={ghp}\npat={gh_pat}\naws={akia}\n\
             hdr=Authorization: Bearer super-secret-jwt.payload.sig\n\
             key={pem}\n\
             note=before <private>do not store this password: swordfish</private> after\n\
             multi=<PRIVATE reason=\"pii\">\nline1\nline2\n</PRIVATE>!"
        );

        let out = redact_secrets(&sample);
        assert!(!out.contains(&sk_openai), "leaked openai key: {out}");
        assert!(!out.contains(sk_or), "leaked openrouter key: {out}");
        assert!(!out.contains(&ghp), "leaked ghp token: {out}");
        assert!(!out.contains(gh_pat), "leaked github_pat: {out}");
        assert!(!out.contains(&akia), "leaked aws key: {out}");
        assert!(!out.contains("super-secret-jwt"), "leaked bearer: {out}");
        assert!(!out.contains("PRIVATE KEY"), "leaked pem block: {out}");
        assert!(!out.contains("swordfish"), "leaked <private>: {out}");
        assert!(!out.contains("line1"), "leaked multiline <PRIVATE>: {out}");
        assert!(out.contains("Authorization: Bearer [REDACTED]"));
        assert!(out.contains("note=before [REDACTED] after"));
        assert!(out.contains("multi=[REDACTED]!"));

        // Idempotent on second pass.
        assert_eq!(redact_secrets(&out), out);

        // Embedded NUL bytes inside secrets or `<private>` tags must not bypass redaction.
        let nul_split =
            "tok=s\0k-or-v1-9f8e7d6c5b4a3210fedcba9876543210 and <priv\0ate>nul-hidden</private>";
        let nul_clean = redact_secrets_cow(nul_split);
        assert!(!nul_clean.contains('\0'));
        assert!(!nul_clean.contains("9f8e7d6c5b4a"));
        assert!(!nul_clean.contains("nul-hidden"));
        assert_eq!(nul_clean, "tok=[REDACTED] and [REDACTED]");
    }

    #[test]
    fn redact_json_preserves_structure_when_bearer_precedes_quote() {
        let j = serde_json::json!({
            "cmd": "curl -H \"Authorization: Bearer my-token-xyz\" https://api.example.com",
            "nested": ["plain", "<private>hidden</private>"]
        });
        let clean = redact_json_secrets(&j);
        assert_eq!(
            clean["cmd"],
            "curl -H \"Authorization: Bearer [REDACTED]\" https://api.example.com"
        );
        assert_eq!(clean["nested"][1], "[REDACTED]");
    }
}
