//! The messages sent to webhooks and Discord. Variables are only ever placed into JSON
//! strings by the serializer, so they cannot break out of their field; messages carry the
//! event and a link built from `http.public_url`, never a secret.

use std::fmt::Write;

use aws_lc_rs::hmac;
use serde_json::{Value, json};

use super::event::StoredEvent;

/// Header carrying `sha256=<hex>` of the HMAC-SHA-256 of `<timestamp>.<body>`.
pub const SIGNATURE_HEADER: &str = "x-gameweaver-signature";
/// Header carrying the Unix time in seconds that went into the signature.
pub const TIMESTAMP_HEADER: &str = "x-gameweaver-timestamp";
/// Header carrying the event type id.
pub const EVENT_HEADER: &str = "x-gameweaver-event";
/// Header carrying the delivery id, stable across retries.
pub const DELIVERY_HEADER: &str = "x-gameweaver-delivery";

const DISCORD_TITLE: usize = 256;
const DISCORD_DESCRIPTION: usize = 2000;

/// The absolute link of an in-app `path`, only when `public_url` is configured.
pub fn absolute_link(public_url: Option<&str>, path: Option<&str>) -> Option<String> {
    let (base, path) = (public_url?, path?);
    (!base.is_empty()).then(|| format!("{}{path}", base.trim_end_matches('/')))
}

fn clipped(text: &str, max: usize) -> String {
    let clean: String = text
        .chars()
        .map(|c| {
            if c.is_control() && !matches!(c, '\n' | '\t') {
                ' '
            } else {
                c
            }
        })
        .collect();
    if clean.chars().count() <= max {
        clean
    } else {
        let mut cut: String = clean.chars().take(max.saturating_sub(1)).collect();
        cut.push('\u{2026}');
        cut
    }
}

/// The JSON body of a generic webhook.
pub fn webhook_body(
    delivery_id: &str,
    event: &StoredEvent,
    created_at: &str,
    public_url: Option<&str>,
) -> Vec<u8> {
    let value = json!({
        "id": delivery_id,
        "event": event.kind,
        "level": event.level,
        "title": event.title,
        "body": event.body,
        "url": absolute_link(public_url, event.link.as_deref()),
        "created_at": created_at,
    });
    value.to_string().into_bytes()
}

fn discord_color(level: &str) -> u32 {
    match level {
        "success" => 0x002e_cc71,
        "warning" => 0x00f1_c40f,
        "error" => 0x00e7_4c3c,
        _ => 0x0034_98db,
    }
}

/// The JSON body of a Discord webhook: one embed, with every mention switched off.
pub fn discord_body(event: &StoredEvent, public_url: Option<&str>) -> Vec<u8> {
    let mut embed = json!({
        "title": clipped(&event.title, DISCORD_TITLE),
        "description": clipped(&event.body, DISCORD_DESCRIPTION),
        "color": discord_color(&event.level),
        "footer": { "text": "Gameweaver" },
    });
    if let (Some(url), Some(map)) = (
        absolute_link(public_url, event.link.as_deref()),
        embed.as_object_mut(),
    ) {
        map.insert("url".into(), Value::String(url));
    }
    json!({ "allowed_mentions": { "parse": [] }, "embeds": [embed] })
        .to_string()
        .into_bytes()
}

/// `sha256=<hex>` of the HMAC-SHA-256 of `<timestamp>.<body>` under `secret`.
pub fn signature(secret: &str, timestamp: &str, body: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let mut context = hmac::Context::with_key(&key);
    context.update(timestamp.as_bytes());
    context.update(b".");
    context.update(body);
    let tag = context.sign();
    let mut out = String::from("sha256=");
    for byte in tag.as_ref() {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(title: &str) -> StoredEvent {
        StoredEvent {
            kind: "backup_failed".into(),
            level: "error".into(),
            title: title.into(),
            body: "body".into(),
            link: Some("/servers/a".into()),
        }
    }

    #[test]
    fn links_use_the_public_url_only() {
        let body = webhook_body("d1", &event("t"), "2026-01-01T00:00:00.000Z", None);
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert!(parsed["url"].is_null());
        let body = webhook_body("d1", &event("t"), "x", Some("https://gw.test/"));
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["url"], "https://gw.test/servers/a");
    }

    #[test]
    fn variables_stay_inside_their_json_field() {
        let nasty = "\"},\"x\":{\"";
        let body = webhook_body("d1", &event(nasty), "x", None);
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["title"], nasty);
        assert!(parsed.get("x").is_none());
    }

    #[test]
    fn discord_messages_ping_nobody_and_are_clipped() {
        let body = discord_body(&event(&"t".repeat(400)), Some("https://gw.test"));
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(parsed["allowed_mentions"]["parse"], json!([]));
        let title = parsed["embeds"][0]["title"].as_str().unwrap();
        assert_eq!(title.chars().count(), DISCORD_TITLE);
        assert_eq!(parsed["embeds"][0]["url"], "https://gw.test/servers/a");
    }

    #[test]
    fn signatures_are_stable_and_depend_on_every_input() {
        let a = signature("k", "1", b"{}");
        assert_eq!(a, signature("k", "1", b"{}"));
        assert!(a.starts_with("sha256=") && a.len() == 7 + 64);
        assert_ne!(a, signature("k2", "1", b"{}"));
        assert_ne!(a, signature("k", "2", b"{}"));
        assert_ne!(a, signature("k", "1", b"{ }"));
    }
}
