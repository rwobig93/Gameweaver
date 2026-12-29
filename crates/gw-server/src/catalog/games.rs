//! Rules for what a game stores: names, slugs, image and store URLs, metadata lists, and the
//! registry of features that know which games have servers.

use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock};

use gw_db::DbError;
use gw_db::repo::games::{GameQuery, GameRepo, GameRow, GameSort, SqlGameRepo};

use super::{DEFAULT_IMAGE_HOSTS, IMAGE_HOSTS_SETTING};
use crate::settings::Settings;

/// Longest game name, in characters.
pub const MAX_NAME: usize = 128;
/// Longest slug, in characters.
pub const MAX_SLUG: usize = 64;
/// Longest description, in characters.
pub const MAX_DESCRIPTION: usize = 4000;
/// Longest stored URL, in characters.
pub const MAX_URL: usize = 512;
/// Most entries of a metadata list.
pub const MAX_LIST_ITEMS: usize = 16;
/// Longest metadata list entry, in characters.
pub const MAX_LIST_ITEM: usize = 100;

fn plain(value: &str, what: &str, max: usize, multiline: bool) -> Result<(), String> {
    let allowed = |c: char| multiline && matches!(c, '\n' | '\r' | '\t');
    if value.chars().count() > max || value.chars().any(|c| c.is_control() && !allowed(c)) {
        return Err(format!(
            "{what}: at most {max} characters without control characters"
        ));
    }
    Ok(())
}

/// A trimmed, non-empty name.
pub fn clean_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("name: must not be empty".into());
    }
    plain(name, "name", MAX_NAME, false)?;
    Ok(name.to_owned())
}

/// A trimmed description.
pub fn clean_description(raw: &str) -> Result<String, String> {
    let text = raw.trim();
    plain(text, "description", MAX_DESCRIPTION, true)?;
    Ok(text.to_owned())
}

/// URL-safe game names: lowercase letters and digits separated by single hyphens.
#[derive(Debug, Clone, Copy)]
pub struct Slug;

impl Slug {
    /// The slug of `name`: lowercase ASCII letters and digits, other runs become one hyphen.
    /// `None` when nothing usable is left.
    pub fn from_name(name: &str) -> Option<String> {
        let mut out = String::new();
        for c in name.chars() {
            if c.is_ascii_alphanumeric() {
                out.push(c.to_ascii_lowercase());
            } else if !out.is_empty() && !out.ends_with('-') {
                out.push('-');
            }
        }
        out.truncate(MAX_SLUG);
        let out = out.trim_matches('-').to_owned();
        (!out.is_empty()).then_some(out)
    }

    /// `slug` with `-<number>` appended, shortened to fit.
    pub fn numbered(slug: &str, number: i64) -> String {
        let suffix = format!("-{number}");
        let keep = MAX_SLUG.saturating_sub(suffix.len());
        let stem: String = slug.chars().take(keep).collect();
        format!("{}{suffix}", stem.trim_end_matches('-'))
    }

    /// Check an explicit slug.
    pub fn check(slug: &str) -> Result<String, String> {
        let valid = !slug.is_empty()
            && slug.len() <= MAX_SLUG
            && slug.split('-').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            });
        if valid {
            Ok(slug.to_owned())
        } else {
            Err(format!(
                "slug: lowercase letters and digits separated by single hyphens, at most {MAX_SLUG} characters"
            ))
        }
    }
}

/// Entries of a metadata list as the JSON array that is stored.
pub fn list_json(what: &str, items: &[String]) -> Result<String, String> {
    if items.len() > MAX_LIST_ITEMS {
        return Err(format!("{what}: at most {MAX_LIST_ITEMS} entries"));
    }
    let mut clean = Vec::with_capacity(items.len());
    for item in items {
        let item = item.trim();
        if item.is_empty() {
            return Err(format!("{what}: entries must not be empty"));
        }
        plain(item, what, MAX_LIST_ITEM, false)?;
        clean.push(item);
    }
    serde_json::to_string(&clean).map_err(|e| e.to_string())
}

/// The entries of a stored JSON array; empty when the text is not one.
pub fn list_from_json(text: &str) -> Vec<String> {
    serde_json::from_str(text).unwrap_or_default()
}

/// Check one entry of the allowed image hosts: a lowercase DNS name of at least two labels,
/// without scheme, port, path or wildcard.
pub fn check_image_host(host: &str) -> Result<(), String> {
    let bad = || "must be a lowercase host name such as cdn.example.com".to_owned();
    if host.len() > 253 || host.split('.').count() < 2 {
        return Err(bad());
    }
    let label_ok = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    if host.split('.').all(label_ok) {
        Ok(())
    } else {
        Err(bad())
    }
}

/// The host of an `https` URL with no credentials, port, fragment or odd characters.
fn https_host(url: &str) -> Result<String, String> {
    let bad = || "must be an https URL without credentials or port".to_owned();
    let rest = url.strip_prefix("https://").ok_or_else(bad)?;
    if url.len() > MAX_URL
        || url
            .bytes()
            .any(|b| b <= b' ' || b >= 0x7f || matches!(b, b'\\' | b'"' | b'<' | b'>' | b'`'))
    {
        return Err(bad());
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains(['@', ':', '[']) || authority.is_empty() {
        return Err(bad());
    }
    let host = authority.to_ascii_lowercase();
    check_image_host(&host).map_err(|_| bad())?;
    Ok(host)
}

/// Which hosts image URLs may point at.
#[derive(Debug, Clone)]
pub struct ImagePolicy {
    hosts: Vec<String>,
}

impl ImagePolicy {
    /// A policy allowing `hosts`.
    pub fn new(hosts: Vec<String>) -> Self {
        Self { hosts }
    }

    /// The policy of `ui.allowed_image_hosts`, or its default without settings.
    pub fn from_settings(settings: Option<&Settings>) -> Self {
        settings
            .and_then(|s| s.get::<Vec<String>>(IMAGE_HOSTS_SETTING).ok())
            .map_or_else(Self::steam, Self::new)
    }

    /// A policy allowing Steam's image hosts only.
    pub fn steam() -> Self {
        Self::new(
            DEFAULT_IMAGE_HOSTS
                .iter()
                .map(|h| (*h).to_owned())
                .collect(),
        )
    }

    /// Whether `url` is an `https` URL without credentials or port on an allowed host.
    pub fn allows(&self, url: &str) -> bool {
        https_host(url).is_ok_and(|host| self.hosts.contains(&host))
    }

    /// An image URL: empty (none) or an `https` URL on an allowed host.
    pub fn image(&self, what: &str, raw: &str) -> Result<String, String> {
        let url = raw.trim();
        if url.is_empty() {
            return Ok(String::new());
        }
        let host = https_host(url).map_err(|e| format!("{what}: {e}"))?;
        if self.hosts.contains(&host) {
            Ok(url.to_owned())
        } else {
            Err(format!(
                "{what}: host {host} is not in ui.allowed_image_hosts"
            ))
        }
    }
}

/// Whether `url` is one of Steam's own images of an app in `app_ids`: the default the server
/// fetches by itself, not somebody's choice.
pub fn is_steam_default(url: &str, app_ids: &[Option<i64>]) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    ImagePolicy::steam().allows(url.trim())
        && app_ids
            .iter()
            .flatten()
            .any(|id| path.contains(&format!("/apps/{id}/")))
}

/// A store page URL: empty (none) or an `https` URL. It is a link, not loaded by the page.
pub fn store_url(raw: &str) -> Result<String, String> {
    let url = raw.trim();
    if url.is_empty() {
        return Ok(String::new());
    }
    https_host(url).map_err(|e| format!("store_url: {e}"))?;
    Ok(url.to_owned())
}

/// Boxed future of a [`GameUsage`].
pub type UsageFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<String>, DbError>> + Send + 'a>>;

/// Tells which games servers use. A game with servers cannot be deleted.
pub trait GameUsage: Send + Sync + fmt::Debug {
    /// Ids of the games that have at least one server.
    fn game_ids_with_servers(&self) -> UsageFuture<'_>;
}

static USAGE: RwLock<Vec<Arc<dyn GameUsage>>> = RwLock::new(Vec::new());

/// The registered [`GameUsage`] sources.
#[derive(Debug, Clone, Copy)]
pub struct GameUsages;

impl GameUsages {
    /// Add a source. The server feature registers one at startup.
    pub fn register(source: Arc<dyn GameUsage>) {
        USAGE
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .push(source);
    }

    /// Ids of the games that have servers according to any source.
    pub async fn with_servers() -> Result<BTreeSet<String>, DbError> {
        let sources: Vec<Arc<dyn GameUsage>> =
            USAGE.read().unwrap_or_else(PoisonError::into_inner).clone();
        let mut ids = BTreeSet::new();
        for source in sources {
            ids.extend(source.game_ids_with_servers().await?);
        }
        Ok(ids)
    }
}

/// Every game, by name.
pub async fn every_game(repo: &SqlGameRepo) -> Result<Vec<GameRow>, DbError> {
    const PAGE: u64 = 500;
    let mut games = Vec::new();
    loop {
        let (page, total) = repo
            .list(&GameQuery {
                q: None,
                source_kind: None,
                windows: false,
                linux: false,
                ids: None,
                sort: GameSort::Name,
                descending: false,
                offset: games.len() as u64,
                limit: PAGE,
            })
            .await?;
        let done = page.is_empty();
        games.extend(page);
        if done || games.len() as u64 >= total {
            return Ok(games);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> ImagePolicy {
        ImagePolicy::new(vec!["cdn.example.com".into()])
    }

    #[test]
    fn images_must_be_https_on_an_allowed_host() {
        assert_eq!(policy().image("cover", "").unwrap_or_default(), "");
        assert!(
            policy()
                .image("cover", "https://CDN.example.com/a/b.jpg?x=1")
                .is_ok()
        );
        for bad in [
            "http://cdn.example.com/a.jpg",
            "https://other.example.com/a.jpg",
            "https://cdn.example.com.evil.test/a.jpg",
            "https://cdn.example.com@evil.test/a.jpg",
            "https://evil.test@cdn.example.com/a.jpg",
            "https://cdn.example.com:8443/a.jpg",
            "https://cdn.example.com\\@evil.test/a.jpg",
            "https://cdn.example.com/a b.jpg",
            "//cdn.example.com/a.jpg",
            "data:image/png;base64,AAAA",
            "javascript:alert(1)",
        ] {
            assert!(policy().image("cover", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn steam_defaults_are_told_from_chosen_links() {
        let own = "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/10/a.jpg?t=1";
        assert!(is_steam_default(own, &[None, Some(10)]));
        assert!(!is_steam_default(own, &[Some(1), None]));
        assert!(!is_steam_default(own, &[]));
        for chosen in [
            "",
            "https://img.example.com/steam/apps/10/a.jpg",
            "https://shared.akamai.steamstatic.com/steam/apps/100/a.jpg",
            "https://shared.akamai.steamstatic.com/a.jpg?x=/apps/10/",
            "https://x@shared.akamai.steamstatic.com/steam/apps/10/a.jpg",
        ] {
            assert!(!is_steam_default(chosen, &[Some(10)]), "{chosen}");
        }
    }

    #[test]
    fn store_urls_only_need_https() {
        assert!(store_url("https://store.example.com/app/1").is_ok());
        assert!(store_url("http://store.example.com/app/1").is_err());
        assert_eq!(store_url("").unwrap_or_default(), "");
    }

    #[test]
    fn slugs_derive_and_validate() {
        assert_eq!(
            Slug::from_name(" Conan  Exiles: 2! ").as_deref(),
            Some("conan-exiles-2")
        );
        assert_eq!(Slug::from_name("!!!"), None);
        assert!(Slug::check("conan-exiles").is_ok());
        for bad in ["", "-a", "a-", "a--b", "A", "a_b", "a b"] {
            assert!(Slug::check(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn image_hosts_are_plain_lowercase_names() {
        assert!(check_image_host("cdn.example.com").is_ok());
        for bad in [
            "localhost",
            "CDN.example.com",
            "*.example.com",
            "a.com/x",
            "a.com:1",
            "-a.com",
            "a..com",
        ] {
            assert!(check_image_host(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn lists_are_cleaned_and_bounded() {
        assert_eq!(
            list_json("genres", &[" RPG ".into(), "Survival".into()]).unwrap_or_default(),
            r#"["RPG","Survival"]"#
        );
        assert!(list_json("genres", &[String::new()]).is_err());
        assert!(list_json("genres", &vec!["x".to_owned(); MAX_LIST_ITEMS + 1]).is_err());
        assert_eq!(list_from_json("not json"), Vec::<String>::new());
    }
}
