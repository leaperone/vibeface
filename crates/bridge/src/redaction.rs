//! Pure credential detection and progress redaction helpers for provider output.

use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Whether a variable of this name holds a key, token or password.
pub fn credential_name(name: &str) -> bool {
    ["_KEY", "_TOKEN", "_SECRET", "_PASSWORD"]
        .iter()
        .any(|suffix| name.ends_with(suffix))
}

fn has_marker(lower: &str) -> bool {
    const MARKERS: &[&str] = &[
        "-----begin",
        "bearer ",
        "password=",
        "password:",
        "passwd=",
        "secret=",
        "api_key=",
        "apikey=",
        "token=",
    ];
    MARKERS.iter().any(|marker| lower.contains(marker))
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| c.is_whitespace() || "\"'`,;()[]{}<>".contains(c))
}

fn key_shaped_word(word: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "sk-",
        "sk_",
        "ghp_",
        "gho_",
        "ghs_",
        "ghu_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "xapp-",
        "akia",
        "aiza",
        "glpat-",
        "hf_",
        "npm_",
    ];
    let lower = word.to_ascii_lowercase();
    (word.len() >= 20 && PREFIXES.iter().any(|prefix| lower.starts_with(prefix)))
        || (word.len() >= 32
            && word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_+/=".contains(c))
            && word.chars().any(|c| c.is_ascii_digit())
            && word.chars().any(|c| c.is_ascii_uppercase())
            && word.chars().any(|c| c.is_ascii_lowercase()))
}

/// Obvious credentials: private key blocks, bearer tokens, secret assignments, well-known key
/// prefixes and long unbroken runs that mix cases and digits as keys do.
pub fn looks_secret(text: &str) -> bool {
    has_marker(&text.to_lowercase()) || words(text).any(key_shaped_word)
}

/// Catch pasted credentials from other Nodes without suppressing the surrounding diagnostic.
pub fn redact_pasted_credentials(text: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;
    if text.to_ascii_lowercase().contains("-----begin") {
        return Cow::Owned("[redacted]".to_string());
    }
    let mut result = String::new();
    let mut cursor = 0;
    let mut redact_next = false;
    let mut offset = 0;
    for chunk in text.split_inclusive(char::is_whitespace) {
        let start = offset;
        offset += chunk.len();
        let word = chunk.trim_end();
        if word.is_empty() {
            continue;
        }
        let lower = word.to_ascii_lowercase();
        let marker = has_marker(&lower) || lower == "bearer";
        if redact_next
            || marker
            || words(word).any(|part| {
                url_with_password(part) || (!part.starts_with('/') && key_shaped_word(part))
            })
        {
            result.push_str(&text[cursor..start]);
            result.push_str("[redacted]");
            cursor = start + word.len();
        }
        redact_next = marker && (word.ends_with(['=', ':']) || lower == "bearer");
    }
    if cursor == 0 {
        return Cow::Borrowed(text);
    }
    result.push_str(&text[cursor..]);
    Cow::Owned(result)
}

/// Whether an environment value is a credential worth hiding in shared records. Ordinary values
/// such as `DEBUG=1` or a workspace path must not be replaced, or every "1" in a reply vanishes.
pub(crate) fn credential_value(name: &str, value: &str) -> bool {
    value.len() >= 8
        && (credential_name(name)
            || has_marker(&value.to_ascii_lowercase())
            || words(value).any(|word| url_with_password(word) || key_shaped_word(word)))
}

/// A connection string such as `postgres://user:pass@host/db` carries its password in the
/// authority, so the whole value is a credential whatever its variable is called.
fn url_with_password(word: &str) -> bool {
    let Some((_, rest)) = word.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority.rsplit_once('@').is_some_and(|(userinfo, _)| {
        userinfo
            .split_once(':')
            .is_some_and(|(_, pass)| !pass.is_empty())
    })
}

pub fn redact_text(text: String, secrets: &[impl AsRef<str>]) -> String {
    if secrets.is_empty() || text.is_empty() {
        return text;
    }
    let mut first_mask = [0u64; 4];
    let mut has_non_empty = false;
    for secret in secrets {
        if let Some(&b) = secret.as_ref().as_bytes().first() {
            first_mask[(b >> 6) as usize] |= 1u64 << (b & 63);
            has_non_empty = true;
        }
    }
    if !has_non_empty {
        return text;
    }
    let bytes = text.as_bytes();
    let mut first_hit: Option<usize> = None;
    for (index, &b) in bytes.iter().enumerate() {
        if (first_mask[(b >> 6) as usize] & (1u64 << (b & 63))) != 0
            && text.is_char_boundary(index)
            && secrets.iter().any(|s| {
                let s = s.as_ref();
                !s.is_empty() && text[index..].starts_with(s)
            })
        {
            first_hit = Some(index);
            break;
        }
    }
    if first_hit.is_none() {
        return text;
    }
    redact_prefix_masked(&text, secrets, text.len(), 0, &first_mask).0
}

fn redact_prefix(
    text: &str,
    secrets: &[impl AsRef<str>],
    split: usize,
    redacted_until: usize,
) -> (String, usize) {
    let mut first_mask = [0u64; 4];
    for secret in secrets {
        if let Some(&b) = secret.as_ref().as_bytes().first() {
            first_mask[(b >> 6) as usize] |= 1u64 << (b & 63);
        }
    }
    redact_prefix_masked(text, secrets, split, redacted_until, &first_mask)
}

fn redact_prefix_masked(
    text: &str,
    secrets: &[impl AsRef<str>],
    split: usize,
    mut redacted_until: usize,
    first_mask: &[u64; 4],
) -> (String, usize) {
    let mut clean = String::with_capacity(split);
    let bytes = text.as_bytes();
    for (index, ch) in text[..split].char_indices() {
        let b = bytes[index];
        let end = if (first_mask[(b >> 6) as usize] & (1u64 << (b & 63))) != 0 {
            secrets
                .iter()
                .map(AsRef::as_ref)
                .filter(|secret| !secret.is_empty() && text[index..].starts_with(secret))
                .map(|secret| index + secret.len())
                .max()
                .unwrap_or(index)
        } else {
            index
        };
        if end > index {
            if index >= redacted_until {
                clean.push_str("[redacted]");
            }
            redacted_until = redacted_until.max(end);
        } else if index >= redacted_until {
            clean.push(ch);
        }
    }
    (clean, redacted_until.saturating_sub(split))
}

pub fn redact_progress(value: Value, secrets: &[impl AsRef<str>]) -> Value {
    match value {
        Value::String(text) => Value::String(redact_text(text, secrets)),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| redact_progress(item, secrets))
                .collect(),
        ),
        Value::Object(items) => Value::Object(
            items
                .into_iter()
                .map(|(key, value)| (key, redact_progress(value, secrets)))
                .collect(),
        ),
        value => value,
    }
}

#[derive(Default)]
pub(crate) struct PendingRedaction {
    text: String,
    redacted_until: usize,
}

pub(crate) fn redact_stream_progress(
    mut value: Value,
    secrets: &[&str],
    pending: &mut BTreeMap<String, PendingRedaction>,
) -> Value {
    if let Some(item) = value
        .get("item_id")
        .and_then(Value::as_str)
        .map(str::to_owned)
    {
        if value["type"] == "text_snapshot" {
            pending.remove(&item);
        }
        if value["type"] == "text_delta"
            && let Some(text) = value.get("text").and_then(Value::as_str)
        {
            let buffered = pending.entry(item).or_default();
            buffered.text.push_str(text);
            let max_prefix = secrets
                .iter()
                .map(|secret| secret.len().saturating_sub(1))
                .max()
                .unwrap_or(0);
            let split = buffered
                .text
                .char_indices()
                .map(|(index, _)| index)
                .filter(|index| buffered.text.len() - index <= max_prefix)
                .find(|index| {
                    secrets.iter().any(|secret| {
                        secret.len() > buffered.text.len() - index
                            && secret.starts_with(&buffered.text[*index..])
                    })
                })
                .unwrap_or(buffered.text.len());
            let (text, redacted_until) =
                redact_prefix(&buffered.text, secrets, split, buffered.redacted_until);
            buffered.text = buffered.text[split..].to_owned();
            buffered.redacted_until = redacted_until;
            if let Some(obj) = value.as_object_mut() {
                for (key, field) in obj.iter_mut() {
                    if key == "text" {
                        *field = json!(text);
                    } else {
                        let taken = std::mem::replace(field, Value::Null);
                        *field = redact_progress(taken, secrets);
                    }
                }
            } else {
                value = redact_progress(value, secrets);
                value["text"] = json!(text);
            }
            return value;
        }
    }
    redact_progress(value, secrets)
}

#[cfg(test)]
mod tests {
    use super::{
        credential_value, looks_secret, redact_pasted_credentials, redact_progress,
        redact_stream_progress,
    };
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn redaction_preserves_keys_and_masks_overlapping_secrets() {
        let secrets = [
            "synthetic-sensitive",
            "synthetic-sensitive-token",
            "token-suffix",
            "",
            "redacted",
        ];
        assert_eq!(
            redact_progress(
                json!({
                    "synthetic-sensitive-token": [
                        "prefix synthetic-sensitive-token-suffix ✓",
                        {"nested": "synthetic-sensitive"},
                    ],
                    "literal": true,
                    "number": 7,
                    "null": null,
                }),
                &secrets,
            ),
            json!({
                "synthetic-sensitive-token": [
                    "prefix [redacted] ✓",
                    {"nested": "[redacted]"},
                ],
                "literal": true,
                "number": 7,
                "null": null,
            }),
        );
    }

    #[test]
    fn redaction_buffers_nested_and_overlapping_secrets_across_frames() {
        let secrets = [
            "synthetic-sensitive",
            "synthetic-sensitive-token",
            "aba",
            "秘密🙂",
        ];
        for text in [
            "before synthetic-sensitive-token after",
            "before synthetic-sensitive after",
            "before ababa after",
            "before 秘密🙂 after",
        ] {
            let mut pending = BTreeMap::new();
            let mut streamed = String::new();
            for ch in text.chars() {
                let update = redact_stream_progress(
                    json!({"type": "text_delta", "item_id": "reply", "text": ch.to_string()}),
                    &secrets,
                    &mut pending,
                );
                streamed.push_str(update["text"].as_str().unwrap());
            }
            assert_eq!(streamed, "before [redacted] after");
            let snapshot = redact_stream_progress(
                json!({"type": "text_snapshot", "item_id": "reply", "text": text}),
                &secrets,
                &mut pending,
            );
            assert_eq!(snapshot["text"], "before [redacted] after");
            assert!(pending.is_empty());
        }
    }

    #[test]
    fn redaction_keeps_periodic_overlap_streams_bounded() {
        let secrets = ["aba"];
        let mut pending = BTreeMap::new();
        let mut streamed = String::new();
        for ch in format!("{}a end", "ab".repeat(4096)).chars() {
            let update = redact_stream_progress(
                json!({"type": "text_delta", "item_id": "reply", "text": ch.to_string()}),
                &secrets,
                &mut pending,
            );
            let buffered = pending["reply"].text.len();
            assert!(buffered <= 2, "pending grew to {buffered} bytes");
            streamed.push_str(update["text"].as_str().unwrap());
        }
        assert_eq!(streamed, "[redacted] end");
    }

    #[test]
    fn redaction_keeps_items_separate_and_does_not_reprocess_stream_markers() {
        let secrets = ["aba", "秘密🙂", "redacted"];
        let mut pending = BTreeMap::new();
        let mut streamed = BTreeMap::<&str, String>::new();
        for (item, chunk) in [
            ("left", "ab"),
            ("right", "秘"),
            ("left", "aba"),
            ("right", "密🙂 "),
            ("left", " "),
        ] {
            let update = redact_stream_progress(
                json!({"type": "text_delta", "item_id": item, "text": chunk}),
                &secrets,
                &mut pending,
            );
            streamed
                .entry(item)
                .or_default()
                .push_str(update["text"].as_str().unwrap());
        }
        assert_eq!(streamed["left"], "[redacted] ");
        assert_eq!(streamed["right"], "[redacted] ");
        let snapshot = redact_stream_progress(
            json!({"type": "text_snapshot", "item_id": "left", "text": "ababa"}),
            &secrets,
            &mut pending,
        );
        assert_eq!(snapshot["text"], "[redacted]");
        assert!(!pending.contains_key("left"));
        assert!(pending.contains_key("right"));
    }

    #[test]
    fn redact_pasted_keys_without_losing_context() {
        for (text, expected) in [
            (
                "sandbox unavailable token=synthetic-value",
                "sandbox unavailable [redacted]",
            ),
            ("bearer fixture-value end", "[redacted] [redacted] end"),
            ("Password:   fixture-value", "[redacted]   [redacted]"),
            (
                "read postgres://user:fixture@example.invalid/data",
                "read [redacted]",
            ),
            ("-----BEGIN PRIVATE KEY-----\nfixture", "[redacted]"),
            ("编译 A，检查输出", "编译 A，检查输出"),
        ] {
            assert_eq!(redact_pasted_credentials(text), expected);
        }
    }

    #[test]
    fn shared_text_and_environment_values_keep_distinct_policies() {
        assert!(looks_secret("token="));
        assert!(!credential_value("DEBUG", "token="));
        let database = "postgres://test:fixture@localhost/db";
        assert!(credential_value("DATABASE_URL", database));
        assert!(!looks_secret(database));
    }

    #[test]
    fn credential_values_are_selected_by_name_or_shape_only() {
        assert!(credential_value("CURSOR_API_KEY", "k!secret1"));
        assert!(!credential_value("FOO_TOKEN", "1"));
        assert!(credential_value(
            "DATABASE_URL",
            "postgres://app:s3cret@db.internal/app"
        ));
        assert!(credential_value(
            "X",
            "ghp_abcdefghijklmnopqrstuvwxyz0123456789"
        ));
        assert!(!credential_value("DEBUG", "1"));
        assert!(!credential_value("NODE_ENV", "production"));
        assert!(!credential_value("HOME", "/Users/me/project"));
        assert!(!credential_value("API_BASE", "http://host:8080/path"));
        assert!(!credential_value("ORIGIN", "user@example.com"));
    }
}
