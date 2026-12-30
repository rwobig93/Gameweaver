//! The installed build: `steamapps/appmanifest_<id>.acf` in the install directory.
//!
//! The manifest is Valve's text key-value format: quoted keys and values, braces for nested
//! blocks. Only the top-level `buildid` of the `AppState` block is read.

use std::io::Read;

use gw_common::paths::Confined;

use super::errors::SteamError;

/// Largest manifest read.
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// Path of the manifest of `app_id`, relative to the install directory.
pub fn manifest_path(app_id: u32) -> String {
    format!("steamapps/appmanifest_{app_id}.acf")
}

/// Reads the build id of `app_id` from the install directory `root`.
pub fn read_build_id(root: &Confined, app_id: u32) -> Result<String, SteamError> {
    let rel = manifest_path(app_id);
    let missing = |detail: String| SteamError::ManifestMissing(format!("{rel}: {detail}"));
    let file = root.open_read(&rel).map_err(|e| missing(e.to_string()))?;
    let mut text = String::new();
    file.take(MAX_MANIFEST_BYTES)
        .read_to_string(&mut text)
        .map_err(|e| missing(e.to_string()))?;
    build_id(&text).ok_or_else(|| missing("no buildid".to_owned()))
}

/// The top-level `buildid` of an `AppState` manifest; `None` when there is none or it is not
/// a decimal number.
pub fn build_id(text: &str) -> Option<String> {
    let tokens = tokenize(text)?;
    let mut depth = 0_usize;
    let mut iter = tokens.iter().peekable();
    let mut key: Option<&str> = None;
    while let Some(token) = iter.next() {
        match token {
            Token::Open => {
                depth += 1;
                key = None;
            }
            Token::Close => {
                depth = depth.checked_sub(1)?;
                key = None;
            }
            Token::Text(text) => match key.take() {
                None => {
                    if matches!(iter.peek(), Some(Token::Open)) {
                        continue;
                    }
                    key = Some(text);
                }
                Some(name) => {
                    if depth == 1 && name.eq_ignore_ascii_case("buildid") {
                        let valid = !text.is_empty()
                            && text.len() <= 20
                            && text.bytes().all(|b| b.is_ascii_digit());
                        return valid.then(|| (*text).to_owned());
                    }
                }
            },
        }
    }
    None
}

#[derive(Debug, PartialEq)]
pub(crate) enum Token<'a> {
    Open,
    Close,
    Text(&'a str),
}

pub(crate) fn tokenize(text: &str) -> Option<Vec<Token<'_>>> {
    let mut tokens = Vec::new();
    let mut rest = text;
    loop {
        rest = rest.trim_start();
        let Some(first) = rest.chars().next() else {
            return Some(tokens);
        };
        match first {
            '{' => {
                tokens.push(Token::Open);
                rest = &rest[1..];
            }
            '}' => {
                tokens.push(Token::Close);
                rest = &rest[1..];
            }
            '"' => {
                let end = rest[1..].find('"')?;
                tokens.push(Token::Text(&rest[1..=end]));
                rest = &rest[end + 2..];
            }
            '/' if rest.starts_with("//") => {
                rest = rest.find('\n').map_or("", |n| &rest[n..]);
            }
            _ => {
                let end = rest
                    .find(|c: char| c.is_whitespace() || c == '{' || c == '}' || c == '"')
                    .unwrap_or(rest.len());
                tokens.push(Token::Text(&rest[..end]));
                rest = &rest[end..];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const MANIFEST: &str = r#""AppState"
{
	"appid"		"896660"
	"Universe"		"1"
	"name"		"Valheim Dedicated Server"
	"StateFlags"		"4"
	"buildid"		"16783204"
	"InstalledDepots"
	{
		"896661"
		{
			"manifest"		"1234"
			"buildid"		"1"
		}
	}
}
"#;

    #[test]
    fn the_top_level_build_id_is_read() {
        assert_eq!(build_id(MANIFEST).as_deref(), Some("16783204"));
    }

    #[test]
    fn nested_or_broken_build_ids_are_ignored() {
        let nested_only = r#""AppState" { "appid" "1" "Depots" { "buildid" "7" } }"#;
        assert_eq!(build_id(nested_only), None);
        assert_eq!(build_id(r#""AppState" { "buildid" "12x" }"#), None);
        assert_eq!(build_id(r#""AppState" { "buildid" "#), None);
        assert_eq!(build_id("}}}"), None);
    }

    #[test]
    fn the_manifest_is_read_through_the_confined_root() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("steamapps")).unwrap();
        std::fs::write(tmp.path().join(manifest_path(896_660)), MANIFEST).unwrap();
        let root = Confined::open_root(tmp.path()).unwrap();
        assert_eq!(read_build_id(&root, 896_660).unwrap(), "16783204");
        assert_eq!(
            read_build_id(&root, 1).unwrap_err().code(),
            "steam_manifest_missing"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_in_place_of_the_manifest_does_not_stall_the_reader() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("steamapps")).unwrap();
        crate::test_support::fifo(&tmp.path().join(manifest_path(1)));
        let root = Confined::open_root(tmp.path()).unwrap();
        let (done, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(read_build_id(&root, 1)));
        let result = result
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the read waits for another process");
        assert_eq!(result.unwrap_err().code(), "steam_manifest_missing");
    }
}
