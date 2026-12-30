//! Selectors that pick a value out of a version check response.
//!
//! A selector is `.` (the whole body as text) or a `JSONPath` query (RFC 9535). A path that does
//! not start with `$` is a shorthand: `downloads.server.sha1` is `$.downloads.server.sha1`
//! and `[]` stands for `[*]`. The first match must be a string or a number.

use serde_json::Value;
use serde_json_path::JsonPath;

/// Longest selector text.
pub const MAX_SELECTOR_LEN: usize = 256;

/// Why a selector could not be used or found nothing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SelectorError {
    /// The selector text is not valid.
    #[error("selector {selector:?}: {reason}")]
    Invalid {
        /// The selector as written.
        selector: String,
        /// What is wrong with it.
        reason: String,
    },
    /// The response is not JSON but the selector needs JSON.
    #[error("the response is not JSON")]
    NotJson,
    /// The selector matched nothing.
    #[error("selector {0:?} matched nothing")]
    NoMatch(String),
    /// The first match is an object, array, boolean or null.
    #[error("selector {0:?} matched something that is not text or a number")]
    NotScalar(String),
}

#[derive(Debug, Clone)]
enum Kind {
    Whole,
    Path(JsonPath),
}

/// A parsed selector.
#[derive(Debug, Clone)]
pub struct Selector {
    text: String,
    kind: Kind,
}

impl Selector {
    /// Parse `text`.
    pub fn parse(text: &str) -> Result<Self, SelectorError> {
        let text = text.trim();
        let invalid = |reason: &str| SelectorError::Invalid {
            selector: text.to_owned(),
            reason: reason.to_owned(),
        };
        if text.is_empty() {
            return Err(invalid("is empty"));
        }
        if text.len() > MAX_SELECTOR_LEN || text.chars().any(char::is_control) {
            return Err(invalid("is too long or has control characters"));
        }
        if text == "." {
            return Ok(Self {
                text: text.to_owned(),
                kind: Kind::Whole,
            });
        }
        let path = if text.starts_with('$') {
            text.to_owned()
        } else if text.starts_with('[') {
            format!("${}", text.replace("[]", "[*]"))
        } else {
            format!("$.{}", text.replace("[]", "[*]"))
        };
        let path = JsonPath::parse(&path).map_err(|e| invalid(&e.to_string()))?;
        Ok(Self {
            text: text.to_owned(),
            kind: Kind::Path(path),
        })
    }

    /// The selector as written.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Whether the selector needs a JSON response.
    pub fn needs_json(&self) -> bool {
        matches!(self.kind, Kind::Path(_))
    }

    /// The selected value of `body`.
    pub fn select(&self, body: &Body) -> Result<String, SelectorError> {
        let Kind::Path(path) = &self.kind else {
            return Ok(body.text.trim().to_owned());
        };
        let json = body.json.as_ref().ok_or(SelectorError::NotJson)?;
        let found = path
            .query(json)
            .first()
            .ok_or_else(|| SelectorError::NoMatch(self.text.clone()))?;
        match found {
            Value::String(text) => Ok(text.trim().to_owned()),
            Value::Number(number) => Ok(number.to_string()),
            _ => Err(SelectorError::NotScalar(self.text.clone())),
        }
    }
}

/// A response body: the text and, when it parses, the JSON.
#[derive(Debug, Clone)]
pub struct Body {
    text: String,
    json: Option<Value>,
}

impl Body {
    /// The body of a response; invalid UTF-8 is replaced.
    pub fn new(bytes: &[u8]) -> Self {
        let text = String::from_utf8_lossy(bytes).into_owned();
        let json = serde_json::from_slice(bytes).ok();
        Self { text, json }
    }

    /// The body as text.
    pub fn text(&self) -> &str {
        &self.text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shape of Mojang's version manifest and version document.
    const VERSION_DOC: &str = r#"{
        "id": "1.21.4",
        "downloads": {
            "client": {"sha1": "aaaa", "size": 1, "url": "https://piston-data.example/client.jar"},
            "server": {"sha1": "bbbb11", "size": 2, "url": "https://piston-data.example/server.jar"}
        }
    }"#;
    const MANIFEST: &str = r#"{
        "latest": {"release": "1.21.4", "snapshot": "25w01a"},
        "versions": [
            {"id": "25w01a", "url": "https://piston-meta.example/v/25w01a.json"},
            {"id": "1.21.4", "url": "https://piston-meta.example/v/1.21.4.json"}
        ]
    }"#;

    fn pick(selector: &str, doc: &str) -> Result<String, SelectorError> {
        Selector::parse(selector)?.select(&Body::new(doc.as_bytes()))
    }

    #[test]
    fn a_mojang_shaped_document_yields_version_url_and_sha1() {
        assert_eq!(pick("id", VERSION_DOC).unwrap(), "1.21.4");
        assert_eq!(
            pick("downloads.server.url", VERSION_DOC).unwrap(),
            "https://piston-data.example/server.jar"
        );
        assert_eq!(
            pick("$.downloads.server.sha1", VERSION_DOC).unwrap(),
            "bbbb11"
        );
        assert_eq!(pick("downloads.server.size", VERSION_DOC).unwrap(), "2");
    }

    #[test]
    fn the_manifest_selects_the_latest_release_and_its_document_url() {
        assert_eq!(pick("latest.release", MANIFEST).unwrap(), "1.21.4");
        assert_eq!(
            pick("$.versions[?@.id=='1.21.4'].url", MANIFEST).unwrap(),
            "https://piston-meta.example/v/1.21.4.json"
        );
        assert_eq!(pick("versions[].id", MANIFEST).unwrap(), "25w01a");
        assert_eq!(pick("[0]", "[\"x\"]").unwrap(), "x");
    }

    #[test]
    fn a_dot_is_the_whole_body_as_text() {
        assert_eq!(pick(".", " 1.2.3\n").unwrap(), "1.2.3");
    }

    #[test]
    fn bad_selectors_and_misses_are_errors() {
        assert!(matches!(
            pick("downloads.server.nope", VERSION_DOC),
            Err(SelectorError::NoMatch(_))
        ));
        assert!(matches!(
            pick("downloads", VERSION_DOC),
            Err(SelectorError::NotScalar(_))
        ));
        assert!(matches!(
            pick("id", "not json"),
            Err(SelectorError::NotJson)
        ));
        for bad in ["", "   ", "$.[", "a\nb", &"a".repeat(MAX_SELECTOR_LEN + 1)] {
            assert!(
                matches!(Selector::parse(bad), Err(SelectorError::Invalid { .. })),
                "{bad:?}"
            );
        }
    }
}
