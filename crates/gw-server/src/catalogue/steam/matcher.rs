//! Pairs dedicated server apps with their base game by name.
//!
//! A server app is a Steam app whose name contains one of the configured phrases (default
//! "dedicated server"). Its base game is found among the other apps by sanitised name: an
//! exact match wins, otherwise a single app whose name starts with the server's base name.
//! Builds whose name carries an excluded word (beta, test, demo, soundtrack and so on) never
//! count. Anything else is reported back as ambiguous or unmatched and is never guessed.

use std::collections::{BTreeMap, HashSet};

use super::client::SteamApp;
use super::failures::FailureReason;

/// Default phrases that mark a server app.
pub const DEFAULT_SERVER_PATTERNS: &[&str] = &["dedicated server"];
/// Default words that mark a build that is not the released game.
pub const DEFAULT_EXCLUDED_PATTERNS: &[&str] = &[
    "beta",
    "test",
    "demo",
    "playtest",
    "soundtrack",
    "sdk",
    "editor",
];
/// Word pairs that always mark a build that is not the released game.
const EXCLUDED_PAIRS: &[(&str, &str)] = &[("developer", "build"), ("dev", "build")];

/// Lowercase words of `name`: every run of letters and digits, the trademark signs dropped.
fn words(name: &str) -> Vec<String> {
    name.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether `needle` occurs as a run of consecutive words in `haystack`.
fn has_run(haystack: &[&str], needle: &[String]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|w| w.iter().zip(needle).all(|(a, b)| *a == b.as_str()))
}

/// `name` as space-joined words with the first server phrase of `patterns` it contains
/// removed.
pub fn sanitise(name: &str, patterns: &[String]) -> String {
    let mut parts = words(name);
    for pattern in patterns {
        let phrase = words(pattern);
        if !phrase.is_empty()
            && let Some(at) = parts
                .windows(phrase.len())
                .position(|window| window == phrase.as_slice())
        {
            parts.drain(at..at + phrase.len());
            break;
        }
    }
    parts.join(" ")
}

/// The phrases the matcher works with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchRules {
    /// Phrases that mark a server app, lowercase.
    pub servers: Vec<String>,
    /// Phrases that mark a build that is not the released game, lowercase.
    pub excluded: Vec<String>,
}

impl MatchRules {
    /// Rules from configured lists: entries are trimmed and lowercased and empty ones are
    /// dropped; an empty server list falls back to [`DEFAULT_SERVER_PATTERNS`].
    pub fn new(servers: &[String], excluded: &[String]) -> Self {
        let clean = |items: &[String]| -> Vec<String> {
            let mut out: Vec<String> = Vec::new();
            for item in items {
                let item = item.trim().to_lowercase();
                if !item.is_empty() && !out.contains(&item) {
                    out.push(item);
                }
            }
            out
        };
        let mut servers = clean(servers);
        if servers.is_empty() {
            servers = DEFAULT_SERVER_PATTERNS
                .iter()
                .map(|p| (*p).to_owned())
                .collect();
        }
        Self {
            servers,
            excluded: clean(excluded),
        }
    }
}

impl Default for MatchRules {
    fn default() -> Self {
        let own = |items: &[&str]| items.iter().map(|p| (*p).to_owned()).collect();
        Self {
            servers: own(DEFAULT_SERVER_PATTERNS),
            excluded: own(DEFAULT_EXCLUDED_PATTERNS),
        }
    }
}

/// A server app and the base game it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pairing {
    /// The dedicated server app.
    pub server: SteamApp,
    /// The base game.
    pub game: SteamApp,
    /// Store details of the game, once fetched.
    pub details: Option<super::client::StoreDetails>,
    /// App info of the server app, once fetched.
    pub info: Option<super::client::AppInfo>,
}

/// An app a stage turned down and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejection {
    /// The app the failure is recorded for.
    pub app_id: i64,
    /// Its name.
    pub name: String,
    /// Why it was turned down.
    pub reason: FailureReason,
}

/// Result of matching.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Matches {
    /// Server apps with their base game.
    pub pairs: Vec<Pairing>,
    /// Server apps without a usable game.
    pub rejected: Vec<Rejection>,
    /// How many server apps were looked at.
    pub servers: usize,
}

/// Finds server apps and their base games.
#[derive(Debug, Clone, Default)]
pub struct Matcher {
    rules: MatchRules,
}

impl Matcher {
    /// A matcher working with `rules`.
    pub fn new(rules: MatchRules) -> Self {
        Self { rules }
    }

    /// Whether `name` holds one of the server phrases.
    pub fn is_server(&self, name: &str) -> bool {
        let lower = name.to_lowercase();
        self.rules
            .servers
            .iter()
            .any(|p| lower.contains(p.as_str()))
    }

    /// Whether `parts` hold an excluded phrase.
    fn marks_excluded(&self, parts: &[&str]) -> bool {
        self.rules
            .excluded
            .iter()
            .any(|pattern| has_run(parts, &words(pattern)))
            || parts.windows(2).any(|pair| {
                EXCLUDED_PAIRS
                    .iter()
                    .any(|(a, b)| *a == pair[0] && *b == pair[1])
            })
    }

    /// Whether `name` carries an excluded phrase.
    pub fn is_excluded(&self, name: &str) -> bool {
        let parts = words(name);
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        self.marks_excluded(&parts)
    }

    /// Pair the server apps of `apps` with their base games. Apps in `skip` are left out as
    /// servers and as candidates; with `games`, only apps in that set may be base games.
    pub fn pair(
        &self,
        apps: &[SteamApp],
        skip: &HashSet<i64>,
        games: Option<&HashSet<i64>>,
    ) -> Matches {
        let mut out = Matches::default();
        let mut index: BTreeMap<String, Vec<&SteamApp>> = BTreeMap::new();
        let mut servers = Vec::new();
        for app in apps.iter().filter(|a| !skip.contains(&a.app_id)) {
            if self.is_server(&app.name) {
                servers.push(app);
            } else if games.is_none_or(|g| g.contains(&app.app_id)) {
                index
                    .entry(sanitise(&app.name, &self.rules.servers))
                    .or_default()
                    .push(app);
            }
        }
        let mut noted = HashSet::new();
        for server in servers {
            out.servers += 1;
            let base = sanitise(&server.name, &self.rules.servers);
            if base.is_empty() {
                continue;
            }
            let reject = |reason| Rejection {
                app_id: server.app_id,
                name: server.name.clone(),
                reason,
            };
            let (selection, unreleased) = self.select(&index, &base);
            // Soundtracks, demos and other builds next to a server are non-games for good.
            for app in unreleased {
                if noted.insert(app.app_id) {
                    out.rejected.push(Rejection {
                        app_id: app.app_id,
                        name: app.name.clone(),
                        reason: FailureReason::NotGame,
                    });
                }
            }
            match selection {
                Selection::Game(game) => out.pairs.push(Pairing {
                    server: server.clone(),
                    game: game.clone(),
                    details: None,
                    info: None,
                }),
                // A server of a beta, test or developer build has no released game to pair
                // with; it is not worth looking at again.
                _ if self.is_excluded(&base) => out.rejected.push(reject(FailureReason::NotGame)),
                Selection::None => out.rejected.push(reject(FailureReason::NoMatch)),
                Selection::Ambiguous => out.rejected.push(reject(FailureReason::Ambiguous)),
            }
        }
        out
    }

    /// The base game for `base`, and the apps that look like it but are unreleased builds.
    fn select<'a>(
        &self,
        index: &BTreeMap<String, Vec<&'a SteamApp>>,
        base: &str,
    ) -> (Selection<'a>, Vec<&'a SteamApp>) {
        let base_words: Vec<&str> = base.split(' ').collect();
        let released = |name: &String| {
            let parts: Vec<&str> = name.split(' ').collect();
            // Only words the server's own name lacks can mark a build as unreleased, so a
            // game called "Test Drive Unlimited" still matches its server.
            let extra: Vec<&str> = parts
                .iter()
                .copied()
                .filter(|w| !base_words.contains(w))
                .collect();
            !self.marks_excluded(&extra)
        };
        let prefix = format!("{base} ");
        let (mut loose, mut unreleased) = (Vec::new(), Vec::new());
        for (name, apps) in index
            .range(prefix.clone()..)
            .take_while(|(name, _)| name.starts_with(&prefix))
        {
            if released(name) {
                loose.extend(apps.iter().copied());
            } else {
                unreleased.extend(apps.iter().copied());
            }
        }
        let exact: Vec<&SteamApp> = index.get(base).into_iter().flatten().copied().collect();
        // An exact name wins over longer names; two exact names are ambiguous.
        let selection = match (exact.as_slice(), loose.as_slice()) {
            ([one], _) | ([], [one]) => Selection::Game(one),
            ([], []) => Selection::None,
            _ => Selection::Ambiguous,
        };
        (selection, unreleased)
    }
}

enum Selection<'a> {
    Game(&'a SteamApp),
    Ambiguous,
    None,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(app_id: i64, name: &str) -> SteamApp {
        SteamApp {
            app_id,
            name: name.to_owned(),
        }
    }

    fn pair(apps: &[SteamApp]) -> Matches {
        Matcher::default().pair(apps, &HashSet::new(), None)
    }

    fn servers() -> Vec<String> {
        vec!["dedicated server".to_owned()]
    }

    #[test]
    fn names_lose_the_phrase_and_punctuation() {
        assert_eq!(
            sanitise(
                "Counter-Strike: Global Offensive - Dedicated Server",
                &servers()
            ),
            "counter strike global offensive"
        );
        assert_eq!(
            sanitise("ARK: Survival Evolved", &servers()),
            "ark survival evolved"
        );
    }

    #[test]
    fn an_exact_name_beats_longer_names() {
        let found = pair(&[
            app(1, "Valheim Dedicated Server"),
            app(2, "Valheim"),
            app(3, "Valheim Soundtrack"),
            app(4, "Valheim Demo"),
        ]);
        assert_eq!(found.pairs.len(), 1);
        assert_eq!(found.pairs[0].game.app_id, 2);
        let excluded: Vec<_> = found
            .rejected
            .iter()
            .map(|r| (r.app_id, r.reason))
            .collect();
        assert_eq!(
            excluded,
            [(4, FailureReason::NotGame), (3, FailureReason::NotGame)]
        );
    }

    #[test]
    fn a_single_longer_name_is_taken_when_there_is_no_exact_one() {
        let found = pair(&[
            app(10, "ARK Dedicated Server"),
            app(11, "ARK Survival Evolved"),
            app(12, "ARK Survival Evolved Beta"),
            app(13, "ARK Developer Build"),
            app(14, "ARK Editor"),
        ]);
        assert_eq!(found.pairs.len(), 1, "{found:?}");
        assert_eq!(found.pairs[0].game.app_id, 11);
    }

    #[test]
    fn several_candidates_are_ambiguous_and_none_is_unmatched() {
        let found = pair(&[
            app(20, "Foo Dedicated Server"),
            app(21, "Foo Origins"),
            app(22, "Foo Legacy"),
            app(30, "Bar Dedicated Server"),
            app(40, "Test Drive Unlimited Dedicated Server"),
            app(41, "Test Drive Unlimited"),
        ]);
        let reason = |id| {
            found
                .rejected
                .iter()
                .find(|r| r.app_id == id)
                .map(|r| r.reason)
        };
        assert_eq!(reason(20), Some(FailureReason::Ambiguous));
        assert_eq!(reason(30), Some(FailureReason::NoMatch));
        assert_eq!(found.pairs.len(), 1);
        assert_eq!(found.pairs[0].game.app_id, 41);
        assert_eq!(found.servers, 3);
    }

    #[test]
    fn skipped_apps_are_not_considered() {
        let apps = [
            app(1, "Rust Dedicated Server"),
            app(2, "Rust"),
            app(3, "Rust DLC"),
        ];
        let skip: HashSet<i64> = [2].into();
        let found = Matcher::default().pair(&apps, &skip, None);
        assert_eq!(found.pairs.len(), 1);
        assert_eq!(found.pairs[0].game.app_id, 3);
        let skip: HashSet<i64> = [1].into();
        assert_eq!(Matcher::default().pair(&apps, &skip, None).servers, 0);
    }

    #[test]
    fn a_games_list_limits_the_base_games() {
        let apps = [
            app(1, "Rust Dedicated Server"),
            app(2, "Rust"),
            app(3, "Rust Reloaded"),
        ];
        let games: HashSet<i64> = [3].into();
        let found = Matcher::default().pair(&apps, &HashSet::new(), Some(&games));
        assert_eq!(found.pairs.len(), 1);
        assert_eq!(found.pairs[0].game.app_id, 3);
        let none: HashSet<i64> = HashSet::new();
        let found = Matcher::default().pair(&apps, &HashSet::new(), Some(&none));
        assert_eq!(found.rejected[0].reason, FailureReason::NoMatch);
    }

    #[test]
    fn a_server_of_an_excluded_build_is_not_a_game() {
        let found = pair(&[
            app(1, "Foo Beta Dedicated Server"),
            app(2, "Foo Dedicated Server SDK"),
            app(4, "Foo Dedicated Server"),
            app(3, "Foo"),
        ]);
        let reasons: Vec<_> = found
            .rejected
            .iter()
            .map(|r| (r.app_id, r.reason))
            .collect();
        assert_eq!(
            reasons,
            [(1, FailureReason::NotGame), (2, FailureReason::NotGame)]
        );
        assert_eq!(found.pairs.len(), 1);
    }

    #[test]
    fn several_phrases_and_custom_exclusions_apply() {
        let rules = MatchRules::new(
            &[" Dedicated Server ".to_owned(), "server tool".to_owned()],
            &["alpha".to_owned()],
        );
        let apps = [
            app(1, "Zed Server Tool"),
            app(2, "Zed"),
            app(3, "Zed Alpha"),
        ];
        let found = Matcher::new(rules).pair(&apps, &HashSet::new(), None);
        assert_eq!(found.pairs.len(), 1);
        assert_eq!(found.pairs[0].game.app_id, 2);
        assert_eq!(MatchRules::new(&[], &[]).servers, ["dedicated server"]);
    }
}
