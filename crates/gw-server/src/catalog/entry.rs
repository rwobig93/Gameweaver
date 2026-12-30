//! A catalog entry: the one document type of built-in games and of `games/<slug>/game.json`
//! in the catalog repository.
//!
//! Entries update on every server without an admin looking at them, so their rules are
//! stricter than those of an admin: `https` only, no free-form extra arguments, and a file
//! is only downloaded automatically when the vendor publishes its hash.

use std::collections::{BTreeSet, HashSet};

use gw_gamedef::{
    ConfigItem, ContentType, Definition, Interpreter, ItemId, Os, Placeholder, StopSignal, formats,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;

use super::checks::{CheckedGame, GameDraft};
use super::games::{ImagePolicy, store_url};
use super::manual::files::FileFormat;
use super::manual::version_check::{CheckSetup, VersionCheckConfig};
use super::profiles::ProfileRules;
use super::source::GameSource;
use super::systems::Systems;

/// The first release that reads catalog entries.
pub const BASE_SERVER_VERSION: &str = "0.3.0";
/// The oldest Woven that runs a definition of schema version 1.
pub const BASE_WOVEN_VERSION: &str = "0.1.0";
/// The only license placeholder a definition can render.
const EULA_PLACEHOLDER: &str = "eula_accepted";
const MAX_TESTED: usize = 32;
const MAX_TESTED_VERSION: usize = 100;
const MAX_CHANGES: usize = 1000;
const MAX_KEY: usize = 256;
/// The first Woven that unpacks a tar.xz archive.
pub const TAR_XZ_WOVEN_VERSION: &str = "0.3.0";

/// Where a feature shows.
enum Used {
    /// In the definition, which can also come from a game without an entry or from a profile.
    Definition(fn(&Definition) -> bool),
    /// In the rest of the entry.
    Entry(fn(&Entry) -> bool),
}

/// Something an entry uses that older releases cannot handle.
struct Feature {
    used: Used,
    server: &'static str,
    woven: &'static str,
}

/// Features newer than the base versions. A change to the format that an older server or
/// Woven cannot read adds its row here.
const FEATURES: &[Feature] = &[
    // Addresses and versions built from what the check selected, and hash files.
    Feature {
        used: Used::Entry(|entry| {
            let check = entry.version_check.as_ref();
            check.is_some_and(|c| c.config.builds_addresses())
        }),
        server: "0.3.0",
        woven: BASE_WOVEN_VERSION,
    },
    // A license that no file of the game asks for; only the server enforces it.
    Feature {
        used: Used::Entry(|entry| entry.eula.is_some()),
        server: "0.3.0",
        woven: BASE_WOVEN_VERSION,
    },
    // XML elements picked by an attribute.
    Feature {
        used: Used::Definition(|definition| {
            let mut xml = xml_items(definition);
            xml.any(|(_, item)| formats::xml::selects(&item.id()))
        }),
        server: "0.3.0",
        woven: "0.3.0",
    },
    // Server files in a tar.xz archive.
    Feature {
        used: Used::Entry(|entry| entry.version_check.as_ref().is_some_and(fetches_tar_xz)),
        server: "0.3.0",
        woven: TAR_XZ_WOVEN_VERSION,
    },
    // A text file that is written line by line.
    Feature {
        used: Used::Definition(writes_lines),
        server: "0.3.0",
        woven: "0.3.0",
    },
    // A folder inside the archive.
    Feature {
        used: Used::Definition(|definition| definition.archive_folder.is_some()),
        server: "0.3.0",
        woven: "0.3.0",
    },
    // Programs that run on .NET.
    Feature {
        used: Used::Definition(|definition| {
            let mut steps = definition.launch.iter();
            steps.any(|step| step.interpreter == Some(Interpreter::Dotnet))
        }),
        server: "0.3.0",
        woven: "0.3.0",
    },
    // A game that stops on SIGINT.
    Feature {
        used: Used::Definition(|definition| definition.stop.signal != StopSignal::default()),
        server: "0.3.0",
        woven: "0.3.0",
    },
    // A stop of more than one command, or of its own for a step.
    Feature {
        used: Used::Definition(|definition| {
            let mut steps = definition.launch.iter();
            !definition.stop.before.is_empty() || steps.any(|step| step.stop.is_some())
        }),
        server: "0.3.0",
        woven: "0.3.0",
    },
    // A step that makes a file before the first start, with or without files that make it
    // unnecessary. An older host refuses the definition.
    Feature {
        used: Used::Definition(|definition| {
            let mut steps = definition.launch.iter();
            steps.any(|step| step.first_start.is_some())
        }),
        server: "0.3.0",
        woven: "0.3.0",
    },
    // Save commands for the consoles of named steps.
    Feature {
        used: Used::Definition(|definition| {
            let quiesce = definition.backup.as_ref().and_then(|b| b.quiesce.as_ref());
            quiesce.is_some_and(|quiesce| !quiesce.steps.is_empty())
        }),
        server: "0.3.0",
        woven: STEP_QUIESCE_WOVEN_VERSION,
    },
    // The user profile of the game inside its server folder.
    Feature {
        used: Used::Definition(|definition| definition.profile_folder.is_some()),
        server: "0.3.0",
        woven: "0.3.0",
    },
    // A Steam branch. The server names it with an install; no definition on a host has it.
    Feature {
        used: Used::Definition(|definition| definition.steam_branch.is_some()),
        server: "0.3.0",
        woven: BASE_WOVEN_VERSION,
    },
    // The Steam client library in the home folder of the game.
    Feature {
        used: Used::Definition(|definition| definition.steam_client),
        server: "0.3.0",
        woven: "0.3.0",
    },
    // A step that starts in a folder of its own.
    Feature {
        used: Used::Definition(|definition| {
            let mut steps = definition.launch.iter();
            steps.any(|step| step.working_dir.is_some())
        }),
        server: "0.3.0",
        woven: "0.3.0",
    },
    // Items and options left out while their value is empty.
    Feature {
        used: Used::Definition(Definition::omits_when_empty),
        server: "0.3.0",
        woven: "0.3.0",
    },
    // Values the user chooses. The server writes them into the definition it hands to a host.
    Feature {
        used: Used::Definition(|definition| {
            !definition.variables.is_empty() || definition.used_variables().count() > 0
        }),
        server: "0.3.0",
        woven: BASE_WOVEN_VERSION,
    },
    // What the game needs of the values of a server, and a token of its company.
    Feature {
        used: Used::Definition(|definition| {
            !definition.values.is_empty() || definition.uses(Placeholder::GameToken)
        }),
        server: "0.3.0",
        woven: "0.3.0",
    },
];

fn version(text: &str) -> semver::Version {
    semver::Version::parse(text).unwrap_or_else(|_| semver::Version::new(u64::MAX, 0, 0))
}

/// Lowest Woven that sends the save commands of a backup to the launch steps they name. An older
/// one would send them to the primary step only and say nothing.
pub const STEP_QUIESCE_WOVEN_VERSION: &str = "0.3.0";

/// The lowest Woven version that can run a server with `definition`.
pub fn woven_for(definition: &Definition) -> semver::Version {
    let used = FEATURES.iter().filter(|f| match f.used {
        Used::Definition(used) => used(definition),
        Used::Entry(_) => false,
    });
    used.fold(version(BASE_WOVEN_VERSION), |woven, f| {
        woven.max(version(f.woven))
    })
}

/// Whether numbered lines may be written past the end of a file. An older Woven adds only one:
/// more than the first need a newer one when the file starts empty, and two in a row when it
/// may exist, because it can be missing or end before the first of them.
fn writes_lines(definition: &Definition) -> bool {
    let number = |item: &ConfigItem| {
        let locator = if item.path.is_empty() {
            &item.key
        } else {
            &item.path
        };
        locator.strip_prefix("line:")?.parse::<usize>().ok()
    };
    let files = definition.resources.iter();
    files
        .filter(|file| file.content == ContentType::Raw)
        .any(|file| {
            let lines: HashSet<usize> = file.items.iter().filter_map(number).collect();
            let mut each = lines.iter();
            if file.load_existing {
                each.any(|line| lines.contains(&line.saturating_add(1)))
            } else {
                each.any(|line| *line > 1)
            }
        })
}

/// Whether the check downloads an archive that only a newer Woven unpacks.
fn fetches_tar_xz(check: &EntryCheck) -> bool {
    let config = &check.config;
    // The host answers with what the selector finds, which nobody knows before.
    [&config.file_name_template, &config.download_url_template]
        .into_iter()
        .flatten()
        .any(|name| FileFormat::from_filename(name) == FileFormat::TarXz)
}

/// Every item of an XML file with the key of its resource.
fn xml_items(definition: &Definition) -> impl Iterator<Item = (&str, &ConfigItem)> {
    let files = definition.resources.iter();
    files
        .filter(|resource| resource.content == ContentType::Xml)
        .flat_map(|resource| resource.items.iter().map(|item| (&*resource.key, item)))
}

/// Catalog metadata of a game.
#[derive(Debug, Clone, Deserialize, Serialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GameInfo {
    /// Unique URL-safe name the game gets in the catalog.
    pub slug: String,
    /// Name shown in the UI.
    pub name: String,
    /// Free text.
    pub description: String,
    /// A Windows build exists.
    pub supports_windows: bool,
    /// A Linux build exists.
    pub supports_linux: bool,
    /// Store or project page.
    pub store_url: String,
    /// Developers.
    pub developers: Vec<String>,
    /// Publishers.
    pub publishers: Vec<String>,
    /// Genres.
    pub genres: Vec<String>,
    /// Cover image link on a Steam image host.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cover_image_url: String,
    /// Header image link on a Steam image host.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub header_image_url: String,
}

/// A license agreement a user must accept explicitly for each server, before it is installed or
/// started; it is never accepted automatically.
#[derive(Debug, Clone, Deserialize, Serialize, ToSchema, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Eula {
    /// Where the agreement is published.
    pub url: String,
    /// The definition placeholder that renders the acceptance (`true` or `false`), for a game that
    /// reads it from a file. The definition does not have to use it.
    pub placeholder: String,
}

/// How new versions of the server files are found.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EntryCheck {
    /// Hosts every request and redirect must stay within.
    pub allowed_download_hosts: Vec<String>,
    /// A new file is downloaded and stored; only where the vendor publishes its hash.
    #[serde(default)]
    pub auto_fetch: bool,
    /// What to fetch.
    pub config: VersionCheckConfig,
}

/// A combination somebody ran the entry on.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Tested {
    /// Version of the game.
    pub game_version: String,
    /// Operating system of the host.
    pub os: Os,
    /// Day of the test, `YYYY-MM-DD`.
    pub date: String,
}

/// The identity of a config item; absent parts are empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ItemRef {
    /// Format-specific locator.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// INI section.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub category: String,
    /// Key inside the section or path.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub key: String,
}

impl From<ItemId> for ItemRef {
    fn from(id: ItemId) -> Self {
        Self {
            path: id.path,
            category: id.category,
            key: id.key,
        }
    }
}

/// A part of a definition that servers may have their own settings for.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Element {
    /// A resource.
    Resource {
        /// Resource key.
        key: String,
    },
    /// A config item.
    Item {
        /// Key of its resource.
        resource: String,
        /// Its identity.
        item: ItemRef,
    },
    /// A launch step.
    Step {
        /// Step key.
        key: String,
    },
    /// A launch option.
    Option {
        /// Key of its step.
        step: String,
        /// Option key.
        key: String,
    },
}

impl Element {
    /// Every element of `definition`.
    pub fn all(definition: &Definition) -> HashSet<Self> {
        let mut all = HashSet::new();
        for resource in &definition.resources {
            all.insert(Self::Resource {
                key: resource.key.clone(),
            });
            all.extend(resource.items.iter().map(|item| Self::Item {
                resource: resource.key.clone(),
                item: item.id().into(),
            }));
        }
        for step in &definition.launch {
            all.insert(Self::Step {
                key: step.key.clone(),
            });
            all.extend(step.options.iter().map(|option| Self::Option {
                step: step.key.clone(),
                key: option.key.clone(),
            }));
        }
        all
    }

    fn parent(&self) -> Option<Self> {
        match self {
            Self::Item { resource, .. } => Some(Self::Resource {
                key: resource.clone(),
            }),
            Self::Option { step, .. } => Some(Self::Step { key: step.clone() }),
            Self::Resource { .. } | Self::Step { .. } => None,
        }
    }

    /// This child below `parent`, the new name of its parent.
    fn moved_to(&self, parent: Self) -> Self {
        match (self, parent) {
            (Self::Item { item, .. }, Self::Resource { key }) => Self::Item {
                resource: key,
                item: item.clone(),
            },
            (Self::Option { key, .. }, Self::Step { key: step }) => Self::Option {
                step,
                key: key.clone(),
            },
            _ => self.clone(),
        }
    }

    fn keys(&self) -> Vec<&str> {
        match self {
            Self::Resource { key } | Self::Step { key } => vec![key],
            Self::Option { step, key } => vec![step, key],
            Self::Item { resource, item } => {
                let name = if item.key.is_empty() {
                    &item.path
                } else {
                    &item.key
                };
                vec![resource, name]
            }
        }
    }
}

impl std::fmt::Display for Element {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Resource { key } => write!(f, "resource `{key}`"),
            Self::Item { resource, item } => write!(
                f,
                "item `{}[{}]{}` of resource `{resource}`",
                item.path, item.category, item.key
            ),
            Self::Step { key } => write!(f, "launch step `{key}`"),
            Self::Option { step, key } => write!(f, "option `{key}` of launch step `{step}`"),
        }
    }
}

/// A renamed element; servers move their own settings from the old name to the new one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Rename {
    /// A renamed resource.
    Resource {
        /// New key.
        key: String,
        /// Old key.
        renamed_from: String,
    },
    /// A renamed config item.
    Item {
        /// Key of its resource, after any rename of the resource.
        resource: String,
        /// New identity.
        item: ItemRef,
        /// Old identity.
        renamed_from: ItemRef,
    },
    /// A renamed launch step.
    Step {
        /// New key.
        key: String,
        /// Old key.
        renamed_from: String,
    },
    /// A renamed launch option.
    Option {
        /// Key of its step, after any rename of the step.
        step: String,
        /// New key.
        key: String,
        /// Old key.
        renamed_from: String,
    },
}

impl Rename {
    /// The element before the rename.
    pub fn old(&self) -> Element {
        match self.clone() {
            Self::Resource { renamed_from, .. } => Element::Resource { key: renamed_from },
            Self::Item {
                resource,
                renamed_from,
                ..
            } => Element::Item {
                resource,
                item: renamed_from,
            },
            Self::Step { renamed_from, .. } => Element::Step { key: renamed_from },
            Self::Option {
                step, renamed_from, ..
            } => Element::Option {
                step,
                key: renamed_from,
            },
        }
    }

    /// The element after the rename.
    pub fn new_name(&self) -> Element {
        match self.clone() {
            Self::Resource { key, .. } => Element::Resource { key },
            Self::Item { resource, item, .. } => Element::Item { resource, item },
            Self::Step { key, .. } => Element::Step { key },
            Self::Option { step, key, .. } => Element::Option { step, key },
        }
    }
}

/// What became of an element of an older version of an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Destination {
    /// It is there, under this name.
    Present(Element),
    /// It was removed on purpose.
    Removed,
    /// The records do not say.
    Unknown,
}

/// Everything an entry ever renamed or removed. Records stay, because a server may skip
/// many versions of an entry.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Changes {
    /// Renamed elements.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub renamed: Vec<Rename>,
    /// Elements removed on purpose.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<Element>,
}

impl Changes {
    fn is_empty(&self) -> bool {
        self.renamed.is_empty() && self.removed.is_empty()
    }

    /// Whether `element` is one of `present`, was removed on purpose, or leads there
    /// through the renames.
    pub fn accounts_for(&self, element: &Element, present: &HashSet<Element>) -> bool {
        self.destination(element, present) != Destination::Unknown
    }

    /// Where `element` is among `present`, following the renames.
    pub fn destination(&self, element: &Element, present: &HashSet<Element>) -> Destination {
        let renamed = |old: &Element| {
            self.renamed
                .iter()
                .find(|r| r.old() == *old)
                .map(Rename::new_name)
        };
        let mut current = element.clone();
        // Every step uses a record, so more steps than records mean a cycle.
        for _ in 0..=self.renamed.len() * 2 {
            let parent = current.parent();
            if present.contains(&current) {
                return Destination::Present(current);
            }
            if self.removed.contains(&current)
                || parent.as_ref().is_some_and(|p| self.removed.contains(p))
            {
                return Destination::Removed;
            }
            current = match renamed(&current) {
                Some(next) => next,
                None => match parent.as_ref().and_then(renamed) {
                    Some(next) => current.moved_to(next),
                    None => return Destination::Unknown,
                },
            };
        }
        Destination::Unknown
    }

    fn check(&self, definition: &Definition, problems: &mut Vec<String>) {
        if self.renamed.len() + self.removed.len() > MAX_CHANGES {
            problems.push(format!("changes: at most {MAX_CHANGES} records"));
            return;
        }
        let present = Element::all(definition);
        let bad_key = |element: &Element| {
            element
                .keys()
                .iter()
                .any(|k| k.is_empty() || k.len() > MAX_KEY || k.chars().any(char::is_control))
        };
        let mut old_names = HashSet::new();
        for rename in &self.renamed {
            let (old, new) = (rename.old(), rename.new_name());
            if bad_key(&old) || bad_key(&new) {
                problems.push("changes.renamed: a key is empty or unusable".into());
            } else if present.contains(&old) {
                problems.push(format!("changes.renamed: the old {old} still exists"));
            } else if !old_names.insert(old.clone()) {
                problems.push(format!("changes.renamed: {old} is renamed twice"));
            } else if !self.accounts_for(&new, &present) {
                problems.push(format!("changes.renamed: {new} does not exist"));
            }
        }
        for element in &self.removed {
            if bad_key(element) {
                problems.push("changes.removed: a key is empty or unusable".into());
            } else if present.contains(element) {
                problems.push(format!("changes.removed: {element} still exists"));
            }
        }
    }
}

/// The document of one game.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// Stable id; equal to the slug and to the name of the entry's folder.
    pub id: String,
    /// Catalog metadata.
    pub game: GameInfo,
    /// Steam app id of the game.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_app_id: Option<i64>,
    /// Steam app id of the dedicated server; an entry with one is a Steam game.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_server_app_id: Option<i64>,
    /// License agreement the user must accept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eula: Option<Eula>,
    /// Version check of a game that does not come from Steam.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_check: Option<EntryCheck>,
    /// Where the entry was tried; empty means untested.
    #[serde(default)]
    pub tested: Vec<Tested>,
    /// Raised by every change of the save or backup paths; such an update waits for an admin.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub paths_revision: u32,
    /// Renamed and removed parts of the definition.
    #[serde(default, skip_serializing_if = "Changes::is_empty")]
    pub changes: Changes,
    /// The definition of the default profile.
    #[schemars(with = "Definition")]
    pub definition: Value,
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde skip_serializing_if passes a reference"
)]
const fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// An entry that passed every rule.
#[derive(Debug, Clone)]
pub struct CheckedEntry {
    /// The cleaned descriptive fields.
    pub game: CheckedGame,
    /// The parsed definition.
    pub definition: Definition,
    /// The version check, normalized.
    pub version_check: Option<CheckSetup>,
}

impl Entry {
    /// `steam` when the entry names a dedicated server app, else `manual`.
    pub const fn source(&self) -> GameSource {
        if self.steam_server_app_id.is_some() {
            GameSource::Steam
        } else {
            GameSource::Manual
        }
    }

    /// The descriptive fields, as the importer's checks take them.
    fn draft(&self) -> GameDraft<'_> {
        let game = &self.game;
        GameDraft {
            name: &game.name,
            slug: &game.slug,
            description: &game.description,
            source_kind: self.source().as_str(),
            steam_app_id: self.steam_app_id,
            steam_server_app_id: self.steam_server_app_id,
            cover_image_url: &game.cover_image_url,
            header_image_url: &game.header_image_url,
            store_url: &game.store_url,
            developers: &game.developers,
            publishers: &game.publishers,
            genres: &game.genres,
        }
    }

    /// The lowest server and Woven version that can use this entry.
    pub fn minimum_versions(&self) -> (semver::Version, semver::Version) {
        let definition = self.parsed();
        let used = FEATURES.iter().filter(|f| match f.used {
            Used::Definition(used) => definition.as_ref().is_some_and(used),
            Used::Entry(used) => used(self),
        });
        used.fold(
            (version(BASE_SERVER_VERSION), version(BASE_WOVEN_VERSION)),
            |(server, woven), f| (server.max(version(f.server)), woven.max(version(f.woven))),
        )
    }

    /// Check every rule of an entry; all problems are reported, each starting with its field.
    pub fn check(&self, rules: &ProfileRules) -> Result<CheckedEntry, Vec<String>> {
        let mut game = self.draft().check(&ImagePolicy::steam());
        let mut problems = std::mem::take(&mut game.problems);
        if self.id != self.game.slug {
            problems.push("id: must equal game.slug".into());
        }
        let systems = Systems {
            windows: self.game.supports_windows,
            linux: self.game.supports_linux,
        };
        if let Err(reason) = systems.check() {
            problems.push(format!("game: {reason}"));
        }
        if let Some(eula) = &self.eula {
            if eula.url.is_empty() || store_url(&eula.url).is_err() {
                problems.push("eula.url: must be an https URL without credentials or port".into());
            }
            if eula.placeholder != EULA_PLACEHOLDER {
                problems.push(format!("eula.placeholder: must be {EULA_PLACEHOLDER}"));
            }
        }
        let version_check = self.check_version_check(&mut problems);
        self.check_tested(systems, &mut problems);
        let definition = match rules.check_default(&self.definition) {
            Ok(checked) => Definition::from_json(&checked.json)
                .map_err(|e| problems.push(format!("definition: {e}")))
                .ok(),
            Err(error) => {
                problems.push(format!("definition: {error}"));
                None
            }
        };
        if let Some(definition) = &definition {
            for step in definition
                .launch
                .iter()
                .filter(|s| !s.extra_args.is_empty())
            {
                problems.push(format!(
                    "definition: launch step `{}`: extra_args are not allowed in the catalog",
                    step.key
                ));
            }
            for (resource, item) in xml_items(definition) {
                if let Err(error) = formats::xml::check_locator(&item.id()) {
                    problems.push(format!("definition: resource `{resource}`: {error}"));
                }
            }
            for value in definition.values.keys().filter(|v| !definition.uses(**v)) {
                problems.push(format!(
                    "definition: values.{value}: no config item, argument or environment variable \
                     uses it"
                ));
            }
            let chosen: HashSet<&str> = definition.used_variables().collect();
            for name in definition.variables.keys() {
                if !chosen.contains(name.as_str()) {
                    problems.push(format!(
                        "definition: variables.{name}: no config item, argument or environment \
                         variable uses it"
                    ));
                }
            }
            for (name, variable) in &definition.variables {
                if variable.required && (variable.label.is_none() || variable.help.is_none()) {
                    problems.push(format!(
                        "definition: variables.{name}: a required value needs `label` and `help`, \
                         because every creator of a server is asked for it"
                    ));
                }
            }
            if definition.steam_branch.is_some() && self.source() == GameSource::Manual {
                problems.push("definition: steam_branch: only for Steam games".to_owned());
            }
            if definition.steam_client && self.source() == GameSource::Manual {
                problems.push("definition: steam_client: only for Steam games".to_owned());
            }
            let token = definition.values.get(&Placeholder::GameToken);
            if definition.uses(Placeholder::GameToken)
                && !token.is_some_and(|spec| spec.help.is_some() && spec.url.is_some())
            {
                problems.push(
                    "definition: values.game_token: say with `help` and `url` where to get the \
                     token"
                        .to_owned(),
                );
            }
            self.changes.check(definition, &mut problems);
        }
        match definition {
            Some(definition) if problems.is_empty() => Ok(CheckedEntry {
                game,
                definition,
                version_check,
            }),
            _ => Err(problems),
        }
    }

    /// The definition, when it can be read.
    fn parsed(&self) -> Option<Definition> {
        Definition::from_json(&self.definition.to_string()).ok()
    }

    fn check_version_check(&self, problems: &mut Vec<String>) -> Option<CheckSetup> {
        let check = self.version_check.as_ref()?;
        if self.source() == GameSource::Steam {
            problems.push("version_check: a Steam game is checked through Steam".into());
        }
        if !check.config.url.trim().starts_with("https://") {
            problems.push("version_check: config.url: must be https".into());
        }
        CheckSetup {
            enabled: true,
            auto_fetch: check.auto_fetch,
            allowed_download_hosts: check.allowed_download_hosts.clone(),
            config: check.config.clone(),
        }
        .validated()
        .map_err(|e| problems.push(format!("version_check: {e}")))
        .ok()
    }

    fn check_tested(&self, systems: Systems, problems: &mut Vec<String>) {
        if self.tested.len() > MAX_TESTED {
            problems.push(format!("tested: at most {MAX_TESTED} entries"));
            return;
        }
        let mut seen = BTreeSet::new();
        for (i, tested) in self.tested.iter().enumerate() {
            let version = tested.game_version.as_str();
            if version.trim().is_empty()
                || version.chars().count() > MAX_TESTED_VERSION
                || version.chars().any(char::is_control)
            {
                problems.push(format!("tested[{i}].game_version: missing or unusable"));
            }
            if tested.date.len() != 10 || tested.date.parse::<jiff::civil::Date>().is_err() {
                problems.push(format!("tested[{i}].date: must be YYYY-MM-DD"));
            }
            let supported = match tested.os {
                Os::Windows => systems.windows,
                Os::Linux => systems.linux,
            };
            if !supported {
                problems.push(format!("tested[{i}].os: the game does not support it"));
            }
            if !seen.insert((version, tested.os)) {
                problems.push(format!("tested[{i}]: listed twice"));
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests {
    use super::*;

    fn resource(key: &str) -> Element {
        Element::Resource { key: key.into() }
    }

    fn item(resource: &str, key: &str) -> Element {
        Element::Item {
            resource: resource.into(),
            item: ItemRef {
                key: key.into(),
                ..ItemRef::default()
            },
        }
    }

    #[test]
    fn renames_are_followed_through_parents_and_chains() {
        let changes: Changes = serde_json::from_value(serde_json::json!({
            "renamed": [
                {"type": "resource", "key": "b", "renamed_from": "a"},
                {"type": "resource", "key": "c", "renamed_from": "b"},
                {"type": "item", "resource": "b", "item": {"key": "new"},
                 "renamed_from": {"key": "old"}},
            ],
            "removed": [{"type": "resource", "key": "gone"}],
        }))
        .expect("changes parse");
        let present = HashSet::from([resource("c"), item("c", "new"), item("c", "same")]);
        for found in [
            resource("a"),
            item("a", "old"),
            item("a", "same"),
            item("gone", "x"),
        ] {
            assert!(changes.accounts_for(&found, &present), "{found}");
        }
        assert!(!changes.accounts_for(&item("a", "other"), &present));
        assert!(!changes.accounts_for(&resource("d"), &present));
    }

    #[test]
    fn a_cycle_of_renames_ends() {
        let changes: Changes = serde_json::from_value(serde_json::json!({"renamed": [
            {"type": "resource", "key": "b", "renamed_from": "a"},
            {"type": "resource", "key": "a", "renamed_from": "b"},
        ]}))
        .expect("changes parse");
        assert!(!changes.accounts_for(&resource("a"), &HashSet::new()));
    }
}
