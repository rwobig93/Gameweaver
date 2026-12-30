//! Field-level before and after summaries for audit events.
//!
//! [`diff`] compares two serialized entities and lists the fields that changed as
//! `{"field": {"before": .., "after": ..}}`. Secret fields never appear with their value:
//! they are listed in [`ENTITY_SECRETS`] per entity type, and any field whose name looks
//! like a secret is redacted as well, so a new secret column that nobody registered still
//! stays out of the trail.

use serde::Serialize;
use serde_json::{Map, Value};

/// Replacement for the value of a secret field.
pub const REDACTED: &str = "[redacted]";

/// Entity types and their field names that hold secrets or sealed values. Add one line per
/// entity that has secret fields; names are matched case-insensitively on the last path
/// segment.
pub const ENTITY_SECRETS: &[(&str, &[&str])] = &[
    ("user", &["password_hash", "password"]),
    (
        "server",
        &["rcon_password", "password", "admin_password", "game_token"],
    ),
    ("host", &["enrollment_token", "token_hash"]),
    ("token", &["secret", "token_hash", "value"]),
    ("email_token", &["token", "token_hash"]),
    ("invitation", &["token", "token_hash"]),
    ("setting", &["value_sealed"]),
    ("identity_provider", &["client_secret", "client_secret_id"]),
    (
        "mfa",
        &[
            "totp_secret",
            "totp_secret_id",
            "recovery_codes",
            "recovery_code",
            "code_hash",
        ],
    ),
];

/// Name fragments that mark a field as secret regardless of the entity.
const SECRET_FRAGMENTS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "hash",
    "api_key",
    "apikey",
    "private_key",
    "credential",
    "rcon",
    "totp",
    "recovery_code",
    "sealed",
    "ciphertext",
];

const MAX_DEPTH: usize = 8;

/// Whether `name` holds a secret for `entity`.
pub fn is_secret(entity: &str, name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    ENTITY_SECRETS
        .iter()
        .filter(|(kind, _)| kind.eq_ignore_ascii_case(entity))
        .flat_map(|(_, fields)| fields.iter())
        .any(|field| field.eq_ignore_ascii_case(&name))
        || SECRET_FRAGMENTS
            .iter()
            .any(|fragment| name.contains(fragment))
}

/// The changed fields between `before` and `after` of an `entity`.
///
/// Objects are flattened to dotted paths; arrays and scalars are compared whole. A
/// [`Value::Null`] side counts as having no fields, so `diff(entity, &Value::Null, &new)`
/// describes a creation and the reverse a deletion. Secret fields appear as
/// [`REDACTED`] on the sides that have a value, and only when they changed.
pub fn diff(entity: &str, before: &Value, after: &Value) -> Value {
    let (mut old, mut new) = (Vec::new(), Vec::new());
    flatten(entity, before, "", 0, &mut old);
    flatten(entity, after, "", 0, &mut new);

    let mut out = Map::new();
    for (path, old_value) in &old {
        let new_value = new
            .iter()
            .find(|(p, _)| p == path)
            .and_then(|(_, v)| v.as_ref());
        if new_value != old_value.as_ref() {
            out.insert(path.clone(), change(old_value.as_ref(), new_value));
        }
    }
    for (path, new_value) in &new {
        if new_value.is_some() && !old.iter().any(|(p, _)| p == path) {
            out.insert(path.clone(), change(None, new_value.as_ref()));
        }
    }
    Value::Object(out)
}

/// [`diff`] of two serializable entities; a serialization failure yields an empty diff
/// rather than a value that might carry unredacted data.
pub fn diff_of<T: Serialize>(entity: &str, before: Option<&T>, after: Option<&T>) -> Value {
    let to_value = |value: Option<&T>| {
        value
            .and_then(|v| serde_json::to_value(v).ok())
            .unwrap_or(Value::Null)
    };
    diff(entity, &to_value(before), &to_value(after))
}

/// The `changes` of an event that replaced the secret `field` of an entity: both sides are
/// [`REDACTED`], so the trail shows that it changed without any of the values.
pub fn secret_changed(field: &str) -> Value {
    serde_json::json!({ field: { "before": REDACTED, "after": REDACTED } })
}

/// Redact secret-looking fields anywhere inside free-form `changes`, as a last defense for
/// events built without [`diff`].
pub fn scrub(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map.iter_mut() {
                if is_secret("", key) {
                    if !inner.is_null() {
                        *inner = Value::String(REDACTED.to_owned());
                    }
                } else {
                    scrub(inner);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(scrub),
        _ => {}
    }
}

/// A flattened field: its dotted path and value, where `None` means redacted-null (absent).
type Field = (String, Option<Value>);

/// Flatten `value` into leaf fields, replacing secret values with [`REDACTED`] markers.
/// `None` stands for a missing or null leaf.
fn flatten(entity: &str, value: &Value, prefix: &str, depth: usize, out: &mut Vec<Field>) {
    match value {
        Value::Object(map) if depth < MAX_DEPTH => {
            for (key, inner) in map {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                if is_secret(entity, key) {
                    // The marker is compared, not the value, so an unchanged secret is
                    // omitted only when the values really are equal.
                    let marker = match inner {
                        Value::Null => None,
                        other => Some(Value::Array(vec![
                            Value::String(REDACTED.to_owned()),
                            Value::String(digest(other)),
                        ])),
                    };
                    out.push((path, marker));
                } else {
                    flatten(entity, inner, &path, depth + 1, out);
                }
            }
        }
        Value::Null if !prefix.is_empty() => out.push((prefix.to_owned(), None)),
        Value::Null => {}
        other => out.push((prefix.to_owned(), Some(other.clone()))),
    }
}

/// Stable stand-in used only to tell whether a secret changed; it is stripped before the
/// diff leaves this module.
fn digest(value: &Value) -> String {
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(value.to_string().as_bytes());
    hash.iter().fold(String::new(), |mut acc, b| {
        use std::fmt::Write;
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

/// One `{"before", "after"}` entry; redaction markers collapse to the plain marker string.
fn change(before: Option<&Value>, after: Option<&Value>) -> Value {
    let show = |v: Option<&Value>| match v {
        None => Value::Null,
        Some(Value::Array(items))
            if items.first().and_then(Value::as_str) == Some(REDACTED) && items.len() == 2 =>
        {
            Value::String(REDACTED.to_owned())
        }
        Some(other) => other.clone(),
    };
    serde_json::json!({ "before": show(before), "after": show(after) })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn lists_only_changed_fields() {
        let before = json!({ "name": "a", "slots": 8, "tags": ["x"] });
        let after = json!({ "name": "b", "slots": 8, "tags": ["x"] });
        assert_eq!(
            diff("server", &before, &after),
            json!({ "name": { "before": "a", "after": "b" } })
        );
    }

    #[test]
    fn creation_and_deletion_list_every_field() {
        let value = json!({ "name": "a", "limits": { "slots": 8 } });
        assert_eq!(
            diff("server", &Value::Null, &value),
            json!({
                "name": { "before": null, "after": "a" },
                "limits.slots": { "before": null, "after": 8 },
            })
        );
        assert_eq!(
            diff("server", &value, &Value::Null),
            json!({
                "name": { "before": "a", "after": null },
                "limits.slots": { "before": 8, "after": null },
            })
        );
    }

    #[test]
    fn rcon_password_change_is_redacted() {
        let old = "old-rcon-value";
        let new = "new-rcon-value";
        let out = diff(
            "server",
            &json!({ "rcon_password": old, "name": "a" }),
            &json!({ "rcon_password": new, "name": "a" }),
        );
        assert_eq!(
            out,
            json!({ "rcon_password": { "before": REDACTED, "after": REDACTED } })
        );
        let text = out.to_string();
        assert!(!text.contains(old) && !text.contains(new));
    }

    #[test]
    fn unchanged_secret_is_omitted_and_new_secret_has_no_before() {
        let same = json!({ "rcon_password": "same" });
        assert_eq!(diff("server", &same, &same), json!({}));
        assert_eq!(
            diff("server", &json!({}), &same),
            json!({ "rcon_password": { "before": null, "after": REDACTED } })
        );
    }

    #[test]
    fn unregistered_secret_names_are_still_redacted() {
        let out = diff(
            "widget",
            &json!({ "api_key": "k1", "nested": { "client_secret": "s1" } }),
            &json!({ "api_key": "k2", "nested": { "client_secret": "s2" } }),
        );
        let text = out.to_string();
        for leaked in ["k1", "k2", "s1", "s2"] {
            assert!(!text.contains(leaked), "{text}");
        }
        assert_eq!(text.matches(REDACTED).count(), 4);
    }

    #[test]
    fn password_hash_never_appears() {
        let out = diff(
            "user",
            &json!({ "password_hash": "$argon2id$old", "display_name": "a" }),
            &json!({ "password_hash": "$argon2id$new", "display_name": "a" }),
        );
        assert!(!out.to_string().contains("argon2"));
        assert_eq!(out["password_hash"]["after"], REDACTED);
    }

    #[test]
    fn scrub_redacts_free_form_changes() {
        let mut value = json!({ "a": { "password": "p" }, "list": [{ "token": "t" }], "ok": 1 });
        scrub(&mut value);
        assert_eq!(
            value,
            json!({ "a": { "password": REDACTED }, "list": [{ "token": REDACTED }], "ok": 1 })
        );
    }
}
