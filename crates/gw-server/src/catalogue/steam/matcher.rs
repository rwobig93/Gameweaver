//! The configured name patterns, which narrow the shipped list of dedicated servers.

use super::servers::KnownServer;

/// Default phrases that mark a server app. `scripts/lib/steam-server-list.mjs` reads this list
/// and [`DEFAULT_EXCLUDED_PATTERNS`] from here.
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

/// Decides by name whether an entry of the shipped list counts.
#[derive(Debug, Clone, Default)]
pub struct Matcher {
    rules: MatchRules,
}

impl Matcher {
    /// A matcher working with `rules`.
    pub fn new(rules: MatchRules) -> Self {
        Self { rules }
    }

    /// Whether the server's name holds one of the server phrases and neither name marks another
    /// build of the game. Only words that one of the two names lacks can mark a build, so a game
    /// called "Test Drive Unlimited" still passes with its server.
    pub fn accepts(&self, entry: &KnownServer) -> bool {
        let (server, game) = (words(&entry.server_name), words(&entry.game_name));
        self.is_server(&entry.server_name)
            && !self.marks_build(&server, &game)
            && !self.marks_build(&game, &server)
    }

    fn is_server(&self, name: &str) -> bool {
        let lower = name.to_lowercase();
        self.rules
            .servers
            .iter()
            .any(|p| lower.contains(p.as_str()))
    }

    /// Whether the words `own` has beyond `other` hold an excluded phrase.
    fn marks_build(&self, own: &[String], other: &[String]) -> bool {
        let extra: Vec<&str> = own
            .iter()
            .filter(|w| !other.contains(w))
            .map(String::as_str)
            .collect();
        self.rules
            .excluded
            .iter()
            .any(|pattern| has_run(&extra, &words(pattern)))
            || extra
                .windows(2)
                .any(|pair| EXCLUDED_PAIRS.contains(&(pair[0], pair[1])))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepts(rules: MatchRules, server: &str, game: &str) -> bool {
        Matcher::new(rules).accepts(&KnownServer {
            server_app_id: 1,
            server_name: server.to_owned(),
            game_app_id: 2,
            game_name: game.to_owned(),
        })
    }

    #[test]
    fn the_default_patterns_turn_down_other_builds_only() {
        for (server, game, expect) in [
            ("Foo Dedicated Server", "Foo", true),
            ("FOO: Bar - DEDICATED SERVER", "Foo: Bar", true),
            (
                "Test Drive Unlimited Dedicated Server",
                "Test Drive Unlimited",
                true,
            ),
            ("Contest Dedicated Server", "Contest!", true),
            ("Foo Beta Dedicated Server", "Foo", false),
            ("Foo Dedicated Server SDK", "Foo", false),
            ("Foo Developer Build Dedicated Server", "Foo", false),
            ("Foo Dedicated Server", "Foo Demo", false),
            ("Foo Server", "Foo", false),
        ] {
            assert_eq!(
                accepts(MatchRules::default(), server, game),
                expect,
                "{server} for {game}"
            );
        }
    }

    #[test]
    fn configured_patterns_replace_the_defaults() {
        let rules = || {
            MatchRules::new(
                &[" Server Tool ".to_owned(), String::new()],
                &["Early Alpha".to_owned()],
            )
        };
        assert!(accepts(rules(), "Zed Server Tool", "Zed"));
        assert!(accepts(rules(), "Zed Beta Server Tool", "Zed"));
        assert!(!accepts(rules(), "Zed Early Alpha Server Tool", "Zed"));
        assert!(!accepts(rules(), "Zed Dedicated Server", "Zed"));
        assert_eq!(MatchRules::new(&[], &[]).servers, ["dedicated server"]);
    }
}
