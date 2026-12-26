//! The configured name patterns, which leave entries of the shipped list out.

use super::servers::KnownServer;

/// ` name ` in lower case with every run of other characters than letters and digits as one space,
/// so a phrase of whole words is found by a plain search.
fn words(name: &str) -> String {
    let lower = name.to_lowercase();
    let parts: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    format!(" {} ", parts.join(" "))
}

/// Decides by name whether an entry of the shipped list is left out.
#[derive(Debug, Clone, Default)]
pub struct Matcher {
    excluded: Vec<String>,
}

impl Matcher {
    /// A matcher leaving out entries whose names hold one of `excluded`, as whole words in any
    /// case; patterns without a letter or digit are ignored.
    pub fn new(excluded: &[String]) -> Self {
        Self {
            excluded: excluded
                .iter()
                .map(|p| words(p))
                .filter(|p| !p.trim().is_empty())
                .collect(),
        }
    }

    /// Whether no pattern occurs in a name of `entry`.
    pub fn accepts(&self, entry: &KnownServer) -> bool {
        let names = [entry.title(), &entry.game_name, &entry.server_name].map(words);
        !self
            .excluded
            .iter()
            .any(|pattern| names.iter().any(|name| name.contains(pattern.as_str())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogue::systems::Systems;

    fn accepts(excluded: &[&str], server: &str, game: &str, name: Option<&str>) -> bool {
        let excluded: Vec<String> = excluded.iter().map(|p| (*p).to_owned()).collect();
        Matcher::new(&excluded).accepts(&KnownServer {
            server_app_id: 1,
            server_name: server.to_owned(),
            game_app_id: 2,
            game_name: game.to_owned(),
            systems: Systems {
                windows: true,
                linux: true,
            },
            name: name.map(str::to_owned),
        })
    }

    #[test]
    fn patterns_match_whole_words_of_any_name() {
        for (excluded, expect) in [
            (&[][..], true),
            (&["", " ", "-"], true),
            (&["contest"], true),
            (&["TEST drive"], false),
            (&["windows"], false),
            (&["win"], true),
            (&["dedicated"], false),
        ] {
            let found = accepts(
                excluded,
                "Test Drive Dedicated Server",
                "Test-Drive",
                Some("Test-Drive (Windows)"),
            );
            assert_eq!(found, expect, "{excluded:?}");
        }
    }
}
