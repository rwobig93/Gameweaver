//! How a game's newest version is found.
//!
//! A game has one [`GameSource`]; each source has a [`VersionSource`] strategy that looks the
//! version up. The strategies are registered by the features that implement them.

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use gw_db::repo::games::GameRow;

/// Where a game comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GameSource {
    /// A Steam dedicated server installed through `SteamCMD`.
    Steam,
    /// Files the owner supplies, from a URL or an upload.
    Manual,
}

impl GameSource {
    /// Stored and wire form.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Steam => "steam",
            Self::Manual => "manual",
        }
    }

    /// Parse the stored form.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "steam" => Some(Self::Steam),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }
}

/// A version a source found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionInfo {
    /// Version text.
    pub version: String,
    /// Build id; empty when the source has none.
    pub build_id: String,
    /// Free text from the source.
    pub notes: String,
}

/// Why a version check failed.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// The source could not be reached or answered something unusable.
    #[error("version check failed: {0}")]
    Check(String),
}

/// Boxed future of a [`VersionSource`].
pub type CheckFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<VersionInfo>, SourceError>> + Send + 'a>>;

/// Looks up the newest version of games from one source.
pub trait VersionSource: Send + Sync + fmt::Debug {
    /// The newest version of `game`, or `None` when the source has none to report.
    fn check<'a>(&'a self, game: &'a GameRow) -> CheckFuture<'a>;
}

/// The registered strategy of each source.
#[derive(Debug, Default)]
pub struct VersionSources {
    sources: BTreeMap<GameSource, Arc<dyn VersionSource>>,
}

impl VersionSources {
    /// No strategies registered.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register the strategy for `source`, replacing an earlier one.
    pub fn register(&mut self, source: GameSource, strategy: Arc<dyn VersionSource>) {
        self.sources.insert(source, strategy);
    }

    /// The newest version of `game` by the strategy of its source. `None` when the game has
    /// an unknown source, no strategy is registered or the strategy has nothing to report.
    pub async fn check(&self, game: &GameRow) -> Result<Option<VersionInfo>, SourceError> {
        let Some(strategy) =
            GameSource::parse(&game.source_kind).and_then(|source| self.sources.get(&source))
        else {
            return Ok(None);
        };
        strategy.check(game).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct Fixed(&'static str);

    impl VersionSource for Fixed {
        fn check<'a>(&'a self, _game: &'a GameRow) -> CheckFuture<'a> {
            Box::pin(async move {
                Ok(Some(VersionInfo {
                    version: self.0.to_owned(),
                    build_id: String::new(),
                    notes: String::new(),
                }))
            })
        }
    }

    fn game(kind: &str) -> GameRow {
        GameRow {
            id: "g".into(),
            name: "G".into(),
            slug: "g".into(),
            description: String::new(),
            source_kind: kind.into(),
            steam_app_id: None,
            steam_server_app_id: None,
            supports_windows: false,
            supports_linux: false,
            latest_version: String::new(),
            latest_version_checked_at: None,
            default_profile_id: None,
            cover_image_url: String::new(),
            header_image_url: String::new(),
            store_url: String::new(),
            created_at: String::new(),
            updated_at: String::new(),
            developers: "[]".into(),
            publishers: "[]".into(),
            genres: "[]".into(),
        }
    }

    #[tokio::test]
    async fn each_game_uses_the_strategy_of_its_own_source() {
        let mut sources = VersionSources::new();
        sources.register(GameSource::Steam, Arc::new(Fixed("steam-1")));
        let found = sources.check(&game("steam")).await.unwrap_or_default();
        assert_eq!(found.map(|v| v.version).as_deref(), Some("steam-1"));
        assert_eq!(sources.check(&game("manual")).await.ok(), Some(None));
        assert_eq!(sources.check(&game("other")).await.ok(), Some(None));
    }

    #[test]
    fn sources_round_trip() {
        for source in [GameSource::Steam, GameSource::Manual] {
            assert_eq!(GameSource::parse(source.as_str()), Some(source));
        }
        assert_eq!(GameSource::parse("Steam"), None);
    }
}
