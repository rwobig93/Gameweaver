//! Where the description, developers, publishers and genres of a game come from.
//!
//! A game that follows a catalog and has a Steam app has two sources for them: its entry and the
//! Steam store. `catalog.details_source` says which one wins; the other one fills what the winner
//! leaves empty. The last text of both is stored with the game, so a change of the setting needs
//! nobody else, and so a text somebody wrote here can be told from theirs: it is the one that
//! neither source has. Such a text stays until somebody clears it. Everything else about a game,
//! its name included, is up to the entry.
//!
//! Every writer locks the game first, then reads the setting and what is stored, so whoever comes
//! last writes what holds by then.

use std::collections::HashMap;

use gw_db::repo::catalog::{CatalogRepo, GameCatalogRow, SqlCatalogRepo};
use gw_db::repo::game_steam_details::{SqlSteamDetailsRepo, SteamDetailsRepo, SteamDetailsRow};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use gw_db::{Db, DbError, Tx};
use serde::{Deserialize, Serialize};
use serde_json::json;
use utoipa::ToSchema;

use super::games::list_json;
use super::steam::client::{StoreDetails, plain_text, unescape};
use crate::auth::{now, timestamp};
use crate::settings::{LiveSetting, SettingDef, SettingKind, Settings, SettingsRegistry};

/// Setting that says whose texts win.
pub const SOURCE_SETTING: &str = "catalog.details_source";

/// Register the setting.
pub fn register_settings(registry: &mut SettingsRegistry) {
    registry.add(
        SettingDef::new(
            SOURCE_SETTING,
            SettingKind::Enum {
                values: &["steam", "catalog"],
            },
            json!("steam"),
            "Whose description, developers, publishers and genres win for games of a catalog that have a Steam app: steam or catalog; the other one fills what the first leaves empty, and a text edited here stays",
        )
        .admin_only(),
    );
}

/// The source that wins.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Preference {
    /// Steam.
    #[default]
    Steam,
    /// The entry.
    Catalog,
}

/// Reads the preference at the moment it is needed.
#[derive(Debug, Clone, Default)]
pub struct Chosen(Option<LiveSetting>);

impl Chosen {
    /// The choice in `settings`; the default without them.
    pub fn of(settings: Option<&Settings>) -> Self {
        Self(settings.and_then(|s| s.live(SOURCE_SETTING)))
    }

    /// What it is now.
    pub fn now(&self) -> Preference {
        match self.0.as_ref().and_then(LiveSetting::get::<String>) {
            Some(name) if name == "catalog" => Preference::Catalog,
            _ => Preference::Steam,
        }
    }
}

/// The texts of a game as they are stored: lists are JSON arrays.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Texts {
    /// Free text.
    pub description: String,
    /// Developers.
    pub developers: String,
    /// Publishers.
    pub publishers: String,
    /// Genres.
    pub genres: String,
}

impl Texts {
    /// Those that `game` shows.
    pub fn of(game: &GameRow) -> Self {
        Self {
            description: game.description.clone(),
            developers: game.developers.clone(),
            publishers: game.publishers.clone(),
            genres: game.genres.clone(),
        }
    }

    /// Those of the entry a game last got; `None` when nobody recorded them.
    pub fn of_entry(record: &GameCatalogRow) -> Option<Self> {
        serde_json::from_str(&record.applied_info).ok()
    }

    /// Those of a store page.
    pub fn of_store(page: &StoreDetails) -> Self {
        let list = |items: &[String]| list_json("", items).unwrap_or_else(|_| "[]".to_owned());
        Self {
            description: page.description.clone(),
            developers: list(&page.developers),
            publishers: list(&page.publishers),
            genres: list(&page.genres),
        }
    }

    /// Let `game` show them.
    pub fn write_to(self, game: &mut GameRow) {
        game.description = self.description;
        game.developers = self.developers;
        game.publishers = self.publishers;
        game.genres = self.genres;
    }

    fn fields(&self) -> [&str; 4] {
        [
            &self.description,
            &self.developers,
            &self.publishers,
            &self.genres,
        ]
    }
}

impl From<&SteamDetailsRow> for Texts {
    fn from(row: &SteamDetailsRow) -> Self {
        Self {
            description: row.description.clone(),
            developers: row.developers.clone(),
            publishers: row.publishers.clone(),
            genres: row.genres.clone(),
        }
    }
}

fn is_unset(field: &str) -> bool {
    matches!(field, "" | "[]")
}

/// Whether a game shows `text` in a field that says `shown`. Earlier releases stored the text of
/// Steam with its character references.
fn is_same(shown: &str, text: &str) -> bool {
    shown == text || (shown.contains('&') && unescape(shown) == text)
}

/// Where a text of a game comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = GameTextOrigin)]
pub enum Origin {
    /// The Steam store.
    Steam,
    /// The entry of the catalog the game follows.
    Catalog,
    /// Somebody wrote it here.
    Edited,
}

/// Where the texts of a game that follows a catalog come from; null for an empty one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[schema(as = GameTextOrigins)]
pub struct Origins {
    /// The description.
    #[schema(required = true)]
    pub description: Option<Origin>,
    /// The developers.
    #[schema(required = true)]
    pub developers: Option<Origin>,
    /// The publishers.
    #[schema(required = true)]
    pub publishers: Option<Origin>,
    /// The genres.
    #[schema(required = true)]
    pub genres: Option<Origin>,
}

/// What the two sources last said about a game.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sources {
    /// The entry; `None` when nobody recorded its texts.
    pub entry: Option<Texts>,
    /// Steam.
    pub steam: Option<SteamDetailsRow>,
}

impl Sources {
    /// The same with other texts of the entry.
    #[must_use]
    pub fn with_entry(&self, entry: Texts) -> Self {
        Self {
            entry: Some(entry),
            steam: self.steam.clone(),
        }
    }

    /// Let `game` show what the sources say from now on, `next`, where it shows what they said
    /// until now or nothing. Any other text was written here and stays.
    pub fn follow(&self, next: &Self, game: &mut GameRow, prefer: Preference) {
        // The texts of an app that the game no longer has are no answer, but nobody wrote them.
        let steam = (next.steam.as_ref())
            .filter(|row| Some(row.steam_app_id) == game.steam_app_id)
            .map(Texts::from);
        let known: Vec<Texts> = [self, next]
            .into_iter()
            .flat_map(|s| [s.entry.clone(), s.steam.as_ref().map(Texts::from)])
            .flatten()
            .collect();
        let ranked = match prefer {
            Preference::Steam => [steam.as_ref(), next.entry.as_ref()],
            Preference::Catalog => [next.entry.as_ref(), steam.as_ref()],
        };
        let shown = [
            (&mut game.description, ""),
            (&mut game.developers, "[]"),
            (&mut game.publishers, "[]"),
            (&mut game.genres, "[]"),
        ];
        for (at, (field, empty)) in shown.into_iter().enumerate() {
            let theirs = |texts: &Texts| is_same(field, texts.fields()[at]);
            if !is_unset(field) && !known.iter().any(theirs) {
                continue;
            }
            let found = (ranked.into_iter().flatten())
                .map(|texts| texts.fields()[at])
                .find(|text| !is_unset(text));
            match found {
                Some(text) => text.clone_into(field),
                // Without a record of the entry nobody knows that it has nothing to say.
                None if next.entry.is_some() => empty.clone_into(field),
                None => {}
            }
        }
    }

    /// Where the texts of `game` come from.
    pub fn origins(&self, game: &GameRow, prefer: Preference) -> Origins {
        let steam = self.steam.as_ref().map(Texts::from);
        let (steam, entry) = (
            (Origin::Steam, steam.as_ref()),
            (Origin::Catalog, self.entry.as_ref()),
        );
        let ranked = match prefer {
            Preference::Steam => [steam, entry],
            Preference::Catalog => [entry, steam],
        };
        let shown = Texts::of(game);
        let of = |at: usize| {
            let field = shown.fields()[at];
            (!is_unset(field)).then(|| {
                ranked
                    .into_iter()
                    .find(|(_, texts)| texts.is_some_and(|t| is_same(field, t.fields()[at])))
                    .map_or(Origin::Edited, |(origin, _)| origin)
            })
        };
        Origins {
            description: of(0),
            developers: of(1),
            publishers: of(2),
            genres: of(3),
        }
    }

    /// What `game`, which follows an entry, tells another server: the texts of the entry and those
    /// written here. What came from Steam is left to that server to ask for.
    pub fn shared(&self, game: &GameRow) -> Texts {
        let entry = self.entry.clone().unwrap_or_default();
        let origins = self.origins(game, Preference::Catalog);
        let pick = |origin: Option<Origin>, shown: &str, entry: String| match origin {
            Some(Origin::Steam) => entry,
            _ => shown.to_owned(),
        };
        Texts {
            description: pick(origins.description, &game.description, entry.description),
            developers: pick(origins.developers, &game.developers, entry.developers),
            publishers: pick(origins.publishers, &game.publishers, entry.publishers),
            genres: pick(origins.genres, &game.genres, entry.genres),
        }
    }
}

/// The sources of several games at once.
#[derive(Debug, Default)]
pub struct StoredSources {
    entries: HashMap<String, Texts>,
    steam: HashMap<String, SteamDetailsRow>,
}

impl StoredSources {
    /// Those of the games with one of `ids`, or of every game.
    pub async fn load(db: &Db, ids: Option<&[String]>) -> Result<Self, DbError> {
        let (records, steam) = (
            SqlCatalogRepo::new(db.clone()),
            SqlSteamDetailsRepo::new(db.clone()),
        );
        let (records, steam) = match ids {
            Some(ids) => (records.for_games(ids).await?, steam.for_games(ids).await?),
            None => (records.games().await?, steam.all().await?),
        };
        Ok(Self {
            entries: records
                .iter()
                .filter_map(|row| Some((row.game_id.clone(), Texts::of_entry(row)?)))
                .collect(),
            steam: (steam.into_iter())
                .map(|row| (row.game_id.clone(), row))
                .collect(),
        })
    }

    /// Those of one game.
    pub fn of(&self, game_id: &str) -> Sources {
        Sources {
            entry: self.entries.get(game_id).cloned(),
            steam: self.steam.get(game_id).cloned(),
        }
    }
}

/// What came of [`Details::settle_all`].
#[derive(Debug, Default)]
pub struct Settled {
    /// Games that show other texts now.
    pub changed: usize,
    /// Ids of the games that could not be brought up to date, with the reason.
    pub failed: Vec<(String, DbError)>,
}

/// Keeps what the games show in step with their sources.
#[derive(Debug, Clone)]
pub struct Details {
    db: Db,
    games: SqlGameRepo,
    records: SqlCatalogRepo,
    steam: SqlSteamDetailsRepo,
    chosen: Chosen,
}

impl Details {
    /// Those in `db`, with the choice in `settings`.
    pub fn new(db: &Db, settings: Option<&Settings>) -> Self {
        Self {
            db: db.clone(),
            games: SqlGameRepo::new(db.clone()),
            records: SqlCatalogRepo::new(db.clone()),
            steam: SqlSteamDetailsRepo::new(db.clone()),
            chosen: Chosen::of(settings),
        }
    }

    /// The source that wins now.
    pub fn preference(&self) -> Preference {
        self.chosen.now()
    }

    /// The sources of a game, which `tx` has locked.
    pub async fn sources_in(&self, tx: &mut Tx, game_id: &str) -> Result<Sources, DbError> {
        Ok(Sources {
            entry: (self.records.game_in(tx, game_id).await?)
                .as_ref()
                .and_then(Texts::of_entry),
            steam: self.steam.get_in(tx, game_id).await?,
        })
    }

    /// Record what the entry of an upstream catalog says about a game, which `tx` has locked.
    pub async fn record_entry_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        entry: &Texts,
    ) -> Result<(), DbError> {
        let known = self.records.game_in(tx, game_id).await?;
        let row = GameCatalogRow {
            applied_info: serde_json::to_string(entry).unwrap_or_default(),
            ..known.unwrap_or_else(|| GameCatalogRow {
                game_id: game_id.to_owned(),
                held_details: "[]".to_owned(),
                ..GameCatalogRow::default()
            })
        };
        self.records.put_game_in(tx, &row).await
    }

    /// Let `game`, which `tx` has locked, take the texts of its entry in an upstream catalog and
    /// record them; whether the entry had others before or the game shows others now.
    pub async fn take_entry_in(
        &self,
        tx: &mut Tx,
        game: &mut GameRow,
        entry: &Texts,
    ) -> Result<bool, DbError> {
        let before = self.sources_in(tx, &game.id).await?;
        let was = Texts::of(game);
        before.follow(&before.with_entry(entry.clone()), game, self.preference());
        self.record_entry_in(tx, &game.id, entry).await?;
        Ok(before.entry.is_some_and(|known| known != *entry) || Texts::of(game) != was)
    }

    /// Let a game show what its sources and the setting say, with `answer` as what Steam said just
    /// now; whether its texts changed. A game that follows no catalog, has no Steam app or has
    /// another one than the answer is about stays as it is.
    pub async fn settle(
        &self,
        game_id: &str,
        answer: Option<SteamDetailsRow>,
    ) -> Result<bool, DbError> {
        let (this, id) = (self.clone(), game_id.to_owned());
        let done = self
            .db
            .tx(move |tx| Box::pin(async move { this.settle_in(tx, &id, answer).await }))
            .await;
        match done {
            // Somebody deleted it meanwhile.
            Err(DbError::NotFound) => Ok(false),
            other => other,
        }
    }

    async fn settle_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        answer: Option<SteamDetailsRow>,
    ) -> Result<bool, DbError> {
        let manager = self.games.manager_in(tx, game_id).await?;
        let mut game = self.games.get_in(tx, game_id).await?;
        let Some(app) = game.steam_app_id.filter(|_| manager.is_linked()) else {
            return Ok(false);
        };
        if answer.as_ref().is_some_and(|row| row.steam_app_id != app) {
            return Ok(false);
        }
        let before = self.sources_in(tx, game_id).await?;
        let mut next = before.clone();
        if answer.is_some() {
            next.steam = answer;
        } else if let Some(row) = &mut next.steam
            && row.fetched_at.is_none()
            && row.next_attempt_at.is_empty()
        {
            // A text of an earlier release may hold markup; an empty time says that nobody
            // looked at the row yet.
            row.description = plain_text(&row.description);
            row.next_attempt_at = timestamp(now());
        }
        let was = Texts::of(&game);
        before.follow(&next, &mut game, self.preference());
        if next.steam != before.steam
            && let Some(row) = &next.steam
        {
            self.steam.put_in(tx, row).await?;
        }
        if Texts::of(&game) == was {
            return Ok(false);
        }
        game.updated_at = timestamp(now());
        self.games.update_in(tx, &game).await?;
        Ok(true)
    }

    /// [`Self::settle`] for every game that follows a catalog, from what is stored, until `stop`
    /// says so. An error with one game does not hold the others back.
    pub async fn settle_all(&self, stop: impl Fn() -> bool + Send) -> Result<Settled, DbError> {
        let mut settled = Settled::default();
        for (id, _) in self.games.linked().await? {
            if stop() {
                break;
            }
            match self.settle(&id, None).await {
                Ok(changed) => settled.changed += usize::from(changed),
                Err(error) => settled.failed.push((id, error)),
            }
        }
        Ok(settled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(description: &str, genres: &str) -> GameRow {
        GameRow {
            id: "g".into(),
            name: "Game".into(),
            slug: "game".into(),
            description: description.into(),
            source_kind: "steam".into(),
            steam_app_id: Some(10),
            steam_server_app_id: Some(11),
            supports_windows: true,
            supports_linux: true,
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
            genres: genres.into(),
        }
    }

    fn entry(description: &str) -> Texts {
        Texts {
            description: description.into(),
            ..Texts::default()
        }
    }

    fn steam(app: i64, description: &str) -> SteamDetailsRow {
        SteamDetailsRow {
            game_id: "g".into(),
            steam_app_id: app,
            description: description.into(),
            developers: "[]".into(),
            publishers: "[]".into(),
            genres: r#"["RPG"]"#.into(),
            fetched_at: Some("t".into()),
            failures: 0,
            next_attempt_at: "t".into(),
        }
    }

    fn sources(
        entry: impl Into<Option<Texts>>,
        steam: impl Into<Option<SteamDetailsRow>>,
    ) -> Sources {
        Sources {
            entry: entry.into(),
            steam: steam.into(),
        }
    }

    /// The description `shown` becomes when the sources go from `was` to `is`.
    fn after(shown: &str, was: &Sources, is: &Sources, prefer: Preference) -> String {
        let mut game = game(shown, "[]");
        was.follow(is, &mut game, prefer);
        game.description
    }

    #[test]
    fn the_chosen_source_wins_and_the_other_one_fills_the_gaps() {
        use Preference::{Catalog, Steam};
        let none = Sources::default();
        for (from_entry, from_steam, by_steam, by_catalog) in [
            ("entry", Some("store"), "store", "entry"),
            ("entry", None, "entry", "entry"),
            ("entry", Some(""), "entry", "entry"),
            ("", Some("store"), "store", "store"),
            ("", None, "", ""),
        ] {
            let both = sources(entry(from_entry), from_steam.map(|t| steam(10, t)));
            assert_eq!(after("", &none, &both, Steam), by_steam);
            assert_eq!(after("", &none, &both, Catalog), by_catalog);
            for shown in [by_steam, by_catalog] {
                assert_eq!(after(shown, &both, &both, Steam), by_steam);
                assert_eq!(after(shown, &both, &both, Catalog), by_catalog);
            }
        }
    }

    #[test]
    fn only_a_text_that_neither_source_had_is_an_edit() {
        let was = sources(entry("old entry"), steam(10, "old store"));
        let is = sources(entry("entry"), steam(10, "store & more"));
        for (prefer, winner) in [
            (Preference::Steam, "store & more"),
            (Preference::Catalog, "entry"),
        ] {
            assert_eq!(after("mine", &was, &is, prefer), "mine");
            for theirs in ["old entry", "old store", "entry", "store &amp; more", ""] {
                assert_eq!(after(theirs, &was, &is, prefer), winner, "{theirs}");
            }
        }
        // Markup somebody added is an edit.
        let marked = "<b>store</b> & more";
        assert_eq!(after(marked, &was, &is, Preference::Catalog), marked);
    }

    #[test]
    fn texts_of_another_app_are_no_answer_and_an_unknown_entry_clears_nothing() {
        let other = sources(entry("entry"), steam(99, "other game"));
        assert_eq!(
            after("other game", &other, &other, Preference::Steam),
            "entry"
        );
        let unknown = sources(None, steam(10, ""));
        let was = sources(None, steam(10, "store"));
        assert_eq!(after("store", &was, &unknown, Preference::Steam), "store");
        let gone = sources(entry(""), None);
        let had = sources(entry("entry"), None);
        assert_eq!(after("entry", &had, &gone, Preference::Steam), "");
    }

    #[test]
    fn the_origin_of_each_text_is_told_and_no_text_of_steam_is_shared() {
        let both = sources(entry("entry"), steam(10, "store"));
        let shown = game("store", r#"["Mine"]"#);
        let origins = both.origins(&shown, Preference::Steam);
        assert_eq!(origins.description, Some(Origin::Steam));
        assert_eq!(origins.genres, Some(Origin::Edited));
        assert_eq!(origins.developers, None);
        let shared = both.shared(&shown);
        assert_eq!(shared.description, "entry");
        assert_eq!(shared.genres, r#"["Mine"]"#);

        let same = sources(entry("same"), steam(10, "same"));
        let shown = game("same", r#"["RPG"]"#);
        let origin = |prefer| same.origins(&shown, prefer).description;
        assert_eq!(origin(Preference::Steam), Some(Origin::Steam));
        assert_eq!(origin(Preference::Catalog), Some(Origin::Catalog));
        assert_eq!(same.shared(&shown).description, "same");
        assert_eq!(same.shared(&shown).genres, "");
    }
}
