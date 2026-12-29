//! The pure checks of what a game stores, shared by the catalog importer and the entries of
//! the catalog repository, so both reach the same verdict on the same input.

use super::games::{
    ImagePolicy, Slug, clean_description, clean_name, is_steam_default, list_json, store_url,
};
use super::source::GameSource;

/// The descriptive fields of a game as a document gives them.
#[derive(Debug, Clone, Copy)]
pub struct GameDraft<'a> {
    /// Name shown in the UI.
    pub name: &'a str,
    /// Unique URL-safe name.
    pub slug: &'a str,
    /// Free text.
    pub description: &'a str,
    /// `steam` or `manual`.
    pub source_kind: &'a str,
    /// Steam app id of the game.
    pub steam_app_id: Option<i64>,
    /// Steam app id of the dedicated server.
    pub steam_server_app_id: Option<i64>,
    /// Cover image link; empty when none.
    pub cover_image_url: &'a str,
    /// Header image link; empty when none.
    pub header_image_url: &'a str,
    /// Store page link; empty when none.
    pub store_url: &'a str,
    /// Developers.
    pub developers: &'a [String],
    /// Publishers.
    pub publishers: &'a [String],
    /// Genres.
    pub genres: &'a [String],
}

/// The cleaned fields, in the form they are stored. A field with a problem is empty.
#[derive(Debug, Clone, Default)]
pub struct CheckedGame {
    /// Trimmed name.
    pub name: String,
    /// Slug.
    pub slug: String,
    /// Trimmed description.
    pub description: String,
    /// Cover image link; empty for none and for Steam's own image.
    pub cover_image_url: String,
    /// Header image link; empty for none and for Steam's own image.
    pub header_image_url: String,
    /// Store page link.
    pub store_url: String,
    /// Developers as stored JSON.
    pub developers: String,
    /// Publishers as stored JSON.
    pub publishers: String,
    /// Genres as stored JSON.
    pub genres: String,
    /// The game source; `None` when the text names none.
    pub source: Option<GameSource>,
    /// Every problem found, each starting with its field.
    pub problems: Vec<String>,
}

impl GameDraft<'_> {
    /// Check every field; image links must be on a host `images` allows.
    pub fn check(&self, images: &ImagePolicy) -> CheckedGame {
        let mut problems = Vec::new();
        let mut note = |result: Result<String, String>| match result {
            Ok(value) => value,
            Err(reason) => {
                problems.push(reason);
                String::new()
            }
        };
        let name = note(clean_name(self.name));
        let slug = note(Slug::check(self.slug));
        let description = note(clean_description(self.description));
        // The Steam images are the default anyway; only links somebody chose are taken.
        let link = |what: &str, url: &str| {
            if is_steam_default(url, &[self.steam_app_id, self.steam_server_app_id]) {
                Ok(String::new())
            } else {
                images.image(what, url)
            }
        };
        let cover_image_url = note(link("cover_image_url", self.cover_image_url));
        let header_image_url = note(link("header_image_url", self.header_image_url));
        let store_url = note(store_url(self.store_url));
        let developers = note(list_json("developers", self.developers));
        let publishers = note(list_json("publishers", self.publishers));
        let genres = note(list_json("genres", self.genres));
        let source = GameSource::parse(self.source_kind);
        if source.is_none() {
            problems.push("source_kind: must be steam or manual".into());
        }
        for (what, id) in [
            ("steam_app_id", self.steam_app_id),
            ("steam_server_app_id", self.steam_server_app_id),
        ] {
            if id.is_some_and(|id| id < 1) {
                problems.push(format!("{what}: must be a positive number"));
            }
        }
        if source == Some(GameSource::Steam) && self.steam_server_app_id.is_none() {
            problems.push("steam_server_app_id: required for a Steam game".into());
        }
        CheckedGame {
            name,
            slug,
            description,
            cover_image_url,
            header_image_url,
            store_url,
            developers,
            publishers,
            genres,
            source,
            problems,
        }
    }
}
