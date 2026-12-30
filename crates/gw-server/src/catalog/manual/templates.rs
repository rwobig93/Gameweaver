//! Addresses, versions and file names a version check builds from what it selected, and the
//! hash it finds in a file the vendor publishes.
//!
//! What is built decides what a server downloads. So a placeholder never stands in the scheme
//! or host, a value holds plain characters only, and the finished address is parsed again: it
//! must be `https`, on the host of its template and as deep as written, because a value of dots
//! could otherwise climb out of the path.

use std::collections::BTreeMap;

use gw_common::net::Url;

use super::files::{HashAlgo, MAX_FILENAME_LEN, clean_version};

/// Longest template.
pub const MAX_TEMPLATE_LEN: usize = 1024;
/// Longest name of a value.
pub const MAX_NAME_LEN: usize = 32;
/// The value every check has.
pub const VERSION: &str = "version";
/// The vendor's name of the operating system a download is for.
pub const OS: &str = "os";
/// Stands in for every value while a template is checked.
const SAMPLE: &str = "1";

/// The values placeholders stand for, by name. Each passed [`clean_version`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Values(BTreeMap<String, String>);

impl Values {
    /// Every name of `names` with a sample, for checking templates.
    pub fn sample<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        Self(
            names
                .into_iter()
                .chain([VERSION])
                .map(|name| (name.to_owned(), SAMPLE.to_owned()))
                .collect(),
        )
    }

    /// Set `name` to `text`, which must hold plain characters only.
    pub fn set(&mut self, name: &str, text: &str) -> Result<(), String> {
        let value = clean_version(text)?;
        if value.bytes().all(|b| b == b'.') {
            return Err("version: only dots".into());
        }
        self.0.insert(name.to_owned(), value);
        Ok(())
    }

    /// The values with `os` for one more operating system.
    pub fn with_os(&self, name: &str) -> Result<Self, String> {
        let mut all = self.clone();
        all.set(OS, name).map(|()| all)
    }

    /// `template` with every `{name}` replaced.
    pub fn fill(&self, template: &str) -> Result<String, String> {
        if template.is_empty() || template.len() > MAX_TEMPLATE_LEN {
            return Err(format!("must be 1 to {MAX_TEMPLATE_LEN} characters"));
        }
        let mut out = String::with_capacity(template.len());
        let mut rest = template;
        while let Some(at) = rest.find(['{', '}']) {
            out.push_str(&rest[..at]);
            let name = rest[at..]
                .strip_prefix('{')
                .and_then(|tail| tail.split_once('}'))
                .ok_or("has a brace that is no placeholder")?;
            let value = self
                .0
                .get(name.0)
                .ok_or_else(|| format!("{{{}}} is not a known value", name.0))?;
            out.push_str(value);
            rest = name.1;
        }
        out.push_str(rest);
        Ok(out)
    }

    /// The address `template` names. With `plain_http` an `http` template is accepted, which
    /// only tests ask for.
    pub fn fill_url(&self, template: &str, plain_http: bool) -> Result<Url, String> {
        let is_https = template.starts_with("https://");
        if !(is_https || plain_http && template.starts_with("http://")) {
            return Err("must start with https://".into());
        }
        let authority = template.split_once("://").map_or("", |(_, rest)| {
            rest.split(['/', '?', '#']).next().unwrap_or("")
        });
        if authority.contains(['{', '}', '@', '\\']) || template.contains('#') {
            return Err("needs a fixed host, no credentials and no fragment".into());
        }
        let parse = |text: &str| Url::parse(text).map_err(|_| "is not a valid URL".to_owned());
        // The template with a harmless value says which host and how many parts are meant.
        let names = self.0.keys().map(String::as_str);
        let meant = parse(&Self::sample(names).fill(template)?)?;
        let url = parse(&self.fill(template)?)?;
        let parts = |url: &Url| url.path_segments().map_or(0, Iterator::count);
        if url.origin() != meant.origin() || parts(&url) != parts(&meant) {
            return Err("leads elsewhere with the selected values".into());
        }
        Ok(url)
    }

    /// The file name `template` names: plain characters only.
    pub fn fill_file_name(&self, template: &str) -> Result<String, String> {
        let name = self.fill(template)?;
        let plain = name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'));
        if !plain || name.starts_with('.') || name.len() > MAX_FILENAME_LEN {
            return Err(
                "must be a plain file name of letters, digits and . _ + - without a leading dot"
                    .into(),
            );
        }
        Ok(name)
    }
}

/// Splits a pattern at its one `{version}`. What surrounds it are characters of a file name.
fn around_version(pattern: &str) -> Result<(&str, &str), String> {
    let plain = |text: &str| {
        text.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-' | b' '))
    };
    match pattern.split_once("{version}") {
        Some((before, after))
            if plain(before) && plain(after) && pattern.len() <= MAX_FILENAME_LEN =>
        {
            Ok((before, after))
        }
        _ => Err("must be a file name with one {version}".into()),
    }
}

/// Check a pattern for [`version_in`].
pub fn check_pattern(pattern: &str) -> Result<(), String> {
    around_version(pattern).map(|_| ())
}

/// What stands at `{version}` of `pattern` in the last part of `text`, a file name or an
/// address without a query.
pub fn version_in(text: &str, pattern: &str) -> Result<String, String> {
    let (before, after) = around_version(pattern)?;
    text.trim()
        .rsplit('/')
        .next()
        .and_then(|name| name.strip_prefix(before)?.strip_suffix(after))
        .map(str::to_owned)
        .ok_or_else(|| "the selected text does not end with such a file name".into())
}

/// Whether `name` can name a value: a lower-case letter, then letters, digits and `_`.
pub fn is_value_name(name: &str) -> bool {
    name.len() <= MAX_NAME_LEN
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// The digest `text` holds, lower case; GitHub writes the algorithm before it.
pub fn digest(text: &str, algo: HashAlgo) -> Option<String> {
    let text = text.trim().to_ascii_lowercase();
    let hex = text.strip_prefix(algo.prefix()).unwrap_or(&text);
    (hex.len() == algo.hex_len() && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| hex.to_owned())
}

/// The digest of `file` in `text`: the file next to a download that holds nothing but its
/// digest, or a list with a digest and a file name per line, as `sha256sum` writes it.
pub fn published_digest(text: &str, file: &str, algo: HashAlgo) -> Result<String, String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if let [only] = lines.as_slice()
        && let Some(found) = digest(only, algo)
    {
        return Ok(found);
    }
    let mut found: Option<String> = None;
    for line in lines {
        let Some((first, name)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let name = name.trim_start();
        let name = name.strip_prefix('*').unwrap_or(name);
        if name.rsplit(['/', '\\']).next() != Some(file) {
            continue;
        }
        let Some(hash) = digest(first, algo) else {
            continue;
        };
        if found.as_ref().is_some_and(|known| *known != hash) {
            return Err(format!("names several digests for {file}"));
        }
        found = Some(hash);
    }
    found.ok_or_else(|| format!("has no {} digest for {file}", algo.name()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values(pairs: &[(&str, &str)]) -> Values {
        let mut values = Values::default();
        for (name, value) in pairs {
            values.set(name, value).unwrap();
        }
        values
    }

    #[test]
    fn addresses_of_known_vendors_are_built() {
        let fabric = values(&[
            ("version", "1.21.4"),
            ("loader", "0.16.9"),
            ("installer", "1.0.1"),
        ]);
        assert_eq!(
            fabric
                .fill_url(
                    "https://meta.fabricmc.net/v2/versions/loader/{version}/{loader}/{installer}/server/jar",
                    false
                )
                .unwrap()
                .as_str(),
            "https://meta.fabricmc.net/v2/versions/loader/1.21.4/0.16.9/1.0.1/server/jar"
        );
        let factorio = values(&[("version", "2.0.28")]);
        assert_eq!(
            factorio
                .fill_file_name("factorio-headless_linux_{version}.tar.xz")
                .unwrap(),
            "factorio-headless_linux_2.0.28.tar.xz"
        );
    }

    #[test]
    fn a_value_cannot_steer_an_address() {
        for bad in [
            "../x", "a/b", "1?x", "1#x", "a@b", "a%2e", "a b", "a\\b", "{x}", "",
        ] {
            assert!(Values::default().set("version", bad).is_err(), "{bad}");
        }
        // Dots are plain characters, but a part of nothing else climbs up.
        for dots in [".", "..", "..."] {
            assert!(Values::default().set("version", dots).is_err(), "{dots}");
            let forced = Values([("version".to_owned(), dots.to_owned())].into());
            let url = forced.fill_url("https://a.example/x/{version}/y", false);
            assert_eq!(url.is_err(), dots.len() < 3, "{dots}: {url:?}");
        }
        let url = values(&[("version", "1..2")]).fill_url("https://a.example/x/{version}", false);
        assert_eq!(url.unwrap().as_str(), "https://a.example/x/1..2");
    }

    #[test]
    fn a_template_has_a_fixed_https_host() {
        let known = Values::sample([]);
        for bad in [
            "http://a.example/{version}",
            "ftp://a.example/{version}",
            "HTTPS://a.example/{version}",
            "https://{version}.example/x",
            "https://a.example{version}/x",
            "https://user@a.example/{version}",
            "https://a.example\\{version}",
            "https://a.example/{version}#x",
            "https://a.example/{other}",
            "https://a.example/{version",
            "https://a.example/version}",
            "https://a.example/{}",
            "https://",
            "",
            &format!("https://a.example/{}", "x".repeat(MAX_TEMPLATE_LEN)),
        ] {
            assert!(known.fill_url(bad, false).is_err(), "{bad}");
        }
        assert!(known.fill_url("http://a.example/{version}", true).is_ok());
        assert!(
            known
                .fill_url("https://a.example:8443/a?v={version}", false)
                .is_ok()
        );
    }

    #[test]
    fn a_version_is_read_out_of_a_file_name() {
        let bedrock = "https://www.minecraft.net/bedrockdedicatedserver/bin-linux/bedrock-server-1.26.71.1.zip";
        for (text, pattern, version) in [
            (bedrock, "bedrock-server-{version}.zip", "1.26.71.1"),
            (
                "terraria-server-1462.zip",
                "terraria-server-{version}.zip",
                "1462",
            ),
            ("v2026.10.3.1", "v{version}", "2026.10.3.1"),
        ] {
            assert_eq!(version_in(text, pattern).unwrap(), version);
        }
        for text in [
            "terraria-server-1462.exe",
            "https://a.example/terraria-server-1462.zip?x=1",
            "terraria-server-.zi",
            "",
        ] {
            assert!(
                version_in(text, "terraria-server-{version}.zip").is_err(),
                "{text}"
            );
        }
        for bad in ["", "a.zip", "{version}{version}", "a/{version}", "{other}"] {
            assert!(check_pattern(bad).is_err(), "{bad}");
        }
        // What is found is a version only when `Values::set` accepts it.
        let odd = version_in("a-1 2.zip", "a-{version}.zip").unwrap();
        assert!(Values::default().set(VERSION, &odd).is_err());
    }

    #[test]
    fn file_names_are_plain() {
        let known = values(&[("version", "1.2")]);
        for bad in [
            "a/{version}",
            "..",
            ".hidden",
            "a b",
            "a\\b",
            "",
            "caf\u{e9}",
        ] {
            assert!(known.fill_file_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_digest_may_name_its_algorithm() {
        let hex = "AB".repeat(32);
        let want = Some("ab".repeat(32));
        assert_eq!(digest(&hex, HashAlgo::Sha256), want);
        assert_eq!(digest(&format!("sha256:{hex}\n"), HashAlgo::Sha256), want);
        for bad in [
            format!("sha1:{hex}"),
            format!("sha512:{hex}"),
            format!("sha256:sha256:{hex}"),
            format!("sha256:{}", "ab".repeat(20)),
            format!("sha256 {hex}"),
            "zz".repeat(32),
        ] {
            assert_eq!(digest(&bad, HashAlgo::Sha256), None, "{bad}");
        }
        assert_eq!(digest(&hex, HashAlgo::Sha1), None);
    }

    #[test]
    fn a_digest_is_read_from_a_side_file_or_a_list() {
        let (a, b) = ("aa".repeat(32), "bb".repeat(32));
        let read = |text: &str| published_digest(text, "game_2.tar.xz", HashAlgo::Sha256);
        assert_eq!(read(&format!("{a}\n")), Ok(a.clone()));
        assert_eq!(read(&format!("{a}  dist/game_2.tar.xz\r\n")), Ok(a.clone()));
        let list = format!("{b}  game_2.tar.xz.sig\n{a} *game_2.tar.xz\n\n{b}  game_1.tar.xz\n");
        assert_eq!(read(&list), Ok(a.clone()));
        assert_eq!(
            read(&format!("{a}  game_2.tar.xz\n{a}  game_2.tar.xz")),
            Ok(a.clone())
        );
        for bad in [
            String::new(),
            "<html>not found</html>".to_owned(),
            // The digest of another file, or of a file nobody names.
            format!("{a}  game_1.tar.xz"),
            format!("{a}\n{b}"),
            format!("{a}  game_2.tar.xz\n{b}  game_2.tar.xz"),
            format!("{}  game_2.tar.xz", "aa".repeat(20)),
        ] {
            assert!(read(&bad).is_err(), "{bad}");
        }
    }
}
