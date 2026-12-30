//! Best-effort conversion of the original `GameWeaver` game export (`GameExport` with its
//! `GameProfileExport`, `LocalResourceExport` and `ConfigurationItemExport`) into a catalog
//! bundle game.
//!
//! The original export is untrusted input of an unverified shape: keys are read without regard
//! to case, enums as numbers or names, and anything that does not map is dropped and reported
//! instead of failing the whole file. Each converted piece is validated on its own so one bad
//! resource never costs the rest; the importer then validates the whole definition again.
//!
//! Mapping:
//! - `LocalResource` becomes a `gw-gamedef` resource (`ResourceType` and `ContentType` 1:1;
//!   `Lua`, `Python` and `VisualBasic` become `raw`, or are dropped on script resources).
//! - `%%%X%%%` placeholders become `{{gw.x}}`; unknown tokens drop the item.
//! - `Startup`, `StartupPriority` and `Args` of a resource become launch steps.
//! - `SteamGameId` and `SteamToolId` become the Steam app id and dedicated server app id.

use std::collections::BTreeSet;

use gw_gamedef::{
    ConfigItem, ContentType, Definition, Interpreter, LaunchStep, Os, Resource, ResourceType,
    Template, validate_definition,
};
use serde::Deserialize;
use serde_json::Value;

use super::export::{BundleGame, BundleMetadata};
use super::games::{ImagePolicy, Slug, clean_description, clean_name, store_url};

/// Deepest JSON nesting the key normalization follows.
const MAX_DEPTH: usize = 16;
/// Most notes returned; the rest are summarized.
const MAX_NOTES: usize = 200;
/// Most validation issues quoted per dropped piece.
const ISSUES_PER_PIECE: usize = 3;
/// Longest resource and launch step key.
const MAX_KEY: usize = 64;
/// Longest description kept.
const MAX_DESCRIPTION_CHARS: usize = 4000;

/// A converted game and what was lost or changed on the way.
#[derive(Debug)]
pub struct Converted {
    /// The game in catalog bundle form, ready for the importer.
    pub game: BundleGame,
    /// Everything dropped, mapped lossy or needing a look.
    pub notes: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LegacyGame {
    #[serde(rename = "friendlyname")]
    friendly_name: String,
    #[serde(rename = "steamgameid")]
    steam_game_id: Value,
    #[serde(rename = "steamtoolid")]
    steam_tool_id: Value,
    #[serde(rename = "defaultgameprofile")]
    profile: Option<LegacyProfile>,
    #[serde(rename = "urlbackground")]
    url_background: String,
    #[serde(rename = "urllogo")]
    url_logo: String,
    #[serde(rename = "urlwebsite")]
    url_website: String,
    #[serde(rename = "descriptionshort")]
    description_short: String,
    #[serde(rename = "supportswindows")]
    supports_windows: bool,
    #[serde(rename = "supportslinux")]
    supports_linux: bool,
    #[serde(rename = "sourcetype")]
    source_type: Value,
    #[serde(rename = "manualversionurlcheck")]
    version_url_check: String,
    #[serde(rename = "manualversionurldownload")]
    version_url_download: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LegacyProfile {
    resources: Vec<LegacyResource>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LegacyResource {
    name: String,
    #[serde(rename = "pathwindows")]
    path_windows: String,
    #[serde(rename = "pathlinux")]
    path_linux: String,
    #[serde(rename = "pathmac")]
    path_mac: String,
    startup: bool,
    #[serde(rename = "startuppriority")]
    startup_priority: Value,
    #[serde(rename = "type")]
    kind: Value,
    #[serde(rename = "contenttype")]
    content_type: Value,
    args: String,
    #[serde(rename = "loadexisting")]
    load_existing: bool,
    configuration: Vec<LegacyItem>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct LegacyItem {
    #[serde(rename = "duplicatekey")]
    duplicate_key: bool,
    ignore: bool,
    path: String,
    category: String,
    key: String,
    value: String,
    #[serde(rename = "friendlyname")]
    friendly_name: String,
}

/// Lower-case every object key so the .NET property casing never matters.
fn lower_keys(value: Value, depth: usize) -> Value {
    if depth > MAX_DEPTH {
        return value;
    }
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), lower_keys(v, depth + 1)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|v| lower_keys(v, depth + 1))
                .collect(),
        ),
        other => other,
    }
}

/// An enum given as its number or its name, case-insensitive.
fn enum_index(value: &Value, names: &[&str]) -> Option<usize> {
    match value {
        Value::Number(n) => n
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| *n < names.len()),
        Value::String(s) => names.iter().position(|n| n.eq_ignore_ascii_case(s.trim())),
        _ => None,
    }
}

fn number(value: &Value) -> i64 {
    match value {
        Value::Number(n) => n.as_i64().unwrap_or(0),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

const RESOURCE_TYPES: [&str; 10] = [
    "ModPathRoot",
    "ConfigPathRoot",
    "LogPathRoot",
    "LogFile",
    "ConfigFile",
    "ScriptFile",
    "Executable",
    "SaveData",
    "SavePathRoot",
    "BackupPath",
];

const RESOURCE_KINDS: [ResourceType; 10] = [
    ResourceType::ModPathRoot,
    ResourceType::ConfigPathRoot,
    ResourceType::LogPathRoot,
    ResourceType::LogFile,
    ResourceType::ConfigFile,
    ResourceType::ScriptFile,
    ResourceType::Executable,
    ResourceType::SaveData,
    ResourceType::SavePathRoot,
    ResourceType::BackupPath,
];

const CONTENT_TYPES: [&str; 12] = [
    "Raw",
    "Ini",
    "Json",
    "Xml",
    "Ignore",
    "Batch",
    "Lua",
    "Powershell",
    "Python",
    "VisualBasic",
    "Binary",
    "Deleted",
];

/// What a legacy content type becomes; `None` for the dropped script types.
const CONTENT_KINDS: [Option<ContentType>; 12] = [
    Some(ContentType::Raw),
    Some(ContentType::Ini),
    Some(ContentType::Json),
    Some(ContentType::Xml),
    Some(ContentType::Ignore),
    Some(ContentType::Batch),
    None,
    Some(ContentType::Powershell),
    None,
    None,
    Some(ContentType::Binary),
    Some(ContentType::Deleted),
];

/// Whether `document` looks like an original game export.
pub fn is_legacy(document: &Value) -> bool {
    document.as_object().is_some_and(|map| {
        map.keys().any(|k| {
            k.eq_ignore_ascii_case("friendlyName") || k.eq_ignore_ascii_case("defaultGameProfile")
        })
    })
}

fn is_script(kind: ResourceType) -> bool {
    matches!(kind, ResourceType::ScriptFile | ResourceType::Executable)
}

fn secret_like(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    ["password", "secret", "token", "passwd"]
        .iter()
        .any(|word| key.contains(word))
}

/// A resource or launch step key made of the characters definitions allow.
fn make_key(name: &str, fallback: &str, taken: &mut BTreeSet<String>) -> String {
    let mut base = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '.') {
            base.push(c.to_ascii_lowercase());
        } else if !base.is_empty() && !base.ends_with('-') {
            base.push('-');
        }
    }
    let mut base = base.trim_matches(['-', '.']).to_owned();
    if base.is_empty() {
        fallback.clone_into(&mut base);
    }
    base.truncate(MAX_KEY - 8);
    let mut key = base.clone();
    let mut n = 2;
    while !taken.insert(key.clone()) {
        key = format!("{base}-{n}");
        n += 1;
    }
    key
}

fn clean_path(raw: &str) -> Option<String> {
    let path = raw.trim().replace('\\', "/");
    (!path.is_empty()).then_some(path)
}

/// Split an argument string on whitespace; double quotes group words. `None` when a quote is
/// left open.
fn split_args(raw: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    for c in raw.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if quoted {
        return None;
    }
    if started {
        args.push(current);
    }
    Some(args)
}

fn interpreter_for(path: &str) -> Option<Interpreter> {
    let ext = path.rsplit_once('.')?.1.to_ascii_lowercase();
    [
        Interpreter::Java,
        Interpreter::Dotnet,
        Interpreter::Powershell,
        Interpreter::Bash,
        Interpreter::Cmd,
    ]
    .into_iter()
    .find(|i| i.script_extensions().contains(&ext.as_str()))
}

/// Converts original game exports.
#[derive(Debug)]
pub struct LegacyConverter {
    images: ImagePolicy,
}

impl LegacyConverter {
    /// A converter that keeps image URLs `images` allows.
    pub fn new(images: ImagePolicy) -> Self {
        Self { images }
    }

    /// Convert an original game export. Fails only when the document has no usable game name.
    pub fn convert(&self, document: Value) -> Result<Converted, String> {
        let legacy: LegacyGame = serde_json::from_value(lower_keys(document, 0))
            .map_err(|e| format!("not a readable GameWeaver game export: {e}"))?;
        let mut notes = Vec::new();
        let name = clean_name(&legacy.friendly_name)
            .map_err(|e| format!("friendlyName: {}", e.trim_start_matches("name: ")))?;
        let slug = Slug::from_name(&name)
            .ok_or_else(|| "friendlyName: no letters or digits to build a slug from".to_owned())?;

        let steam = enum_index(&legacy.source_type, &["Steam", "Manual"]).unwrap_or(0) == 0;
        let (app, server) = (number(&legacy.steam_game_id), number(&legacy.steam_tool_id));
        let positive = |id: i64| (id > 0).then_some(id);
        if !steam && (positive(app).is_some() || positive(server).is_some()) {
            notes.push("a manual game's Steam ids were kept for matching".to_owned());
        }
        if !legacy.version_url_check.is_empty() || !legacy.version_url_download.is_empty() {
            notes.push(
                "the manual version check and download URLs were not imported; set them up \
                 under the game's version check"
                    .to_owned(),
            );
        }

        let default_profile = legacy
            .profile
            .map(|profile| Self::definition(profile, &mut notes))
            .filter(|d| !d.resources.is_empty() || !d.launch.is_empty())
            .map(|d| serde_json::to_value(&d))
            .transpose()
            .map_err(|e| e.to_string())?;
        if default_profile.is_none() {
            notes.push(
                "the export holds no usable resources; the game has no default profile".into(),
            );
        } else {
            notes.push(
                "ports, stop, readiness and query settings do not exist in the original and \
                 keep their defaults; review them before creating servers"
                    .to_owned(),
            );
        }

        let mut image = |what: &str, url: &str| match self.images.image(what, url) {
            Ok(url) => url,
            Err(reason) => {
                notes.push(format!("{reason}; the image was dropped"));
                String::new()
            }
        };
        let cover_image_url = image("cover_image_url", &legacy.url_logo);
        let header_image_url = image("header_image_url", &legacy.url_background);
        let store = match positive(app) {
            Some(id) if steam => format!("https://store.steampowered.com/app/{id}"),
            _ => legacy.url_website.trim().to_owned(),
        };
        let store_url = match store_url(&store) {
            Ok(url) => url,
            Err(reason) => {
                notes.push(format!("{reason}; the link was dropped"));
                String::new()
            }
        };
        let description: String = legacy
            .description_short
            .chars()
            .take(MAX_DESCRIPTION_CHARS)
            .collect();
        let description = clean_description(&description).unwrap_or_else(|reason| {
            notes.push(format!("{reason}; the description was dropped"));
            String::new()
        });
        if notes.len() > MAX_NOTES {
            let more = notes.len() - MAX_NOTES;
            notes.truncate(MAX_NOTES);
            notes.push(format!("and {more} more"));
        }
        Ok(Converted {
            game: BundleGame {
                slug,
                name,
                source_kind: if steam { "steam" } else { "manual" }.to_owned(),
                steam_app_id: positive(app),
                steam_server_app_id: positive(server),
                metadata: BundleMetadata {
                    description,
                    supports_windows: legacy.supports_windows,
                    supports_linux: legacy.supports_linux,
                    cover_image_url,
                    header_image_url,
                    store_url,
                    ..BundleMetadata::default()
                },
                default_profile,
                eula_url: None,
                updated_at: String::new(),
            },
            notes,
        })
    }

    fn definition(profile: LegacyProfile, notes: &mut Vec<String>) -> Definition {
        let mut definition = Definition::empty();
        let mut resource_keys = BTreeSet::new();
        let mut step_keys = BTreeSet::new();
        for mut legacy in profile.resources {
            let configuration = std::mem::take(&mut legacy.configuration);
            let label = if legacy.name.trim().is_empty() {
                "(unnamed)".to_owned()
            } else {
                legacy.name.chars().take(80).collect()
            };
            let Some(kind) = enum_index(&legacy.kind, &RESOURCE_TYPES).map(|i| RESOURCE_KINDS[i])
            else {
                notes.push(format!("resource `{label}`: unknown ResourceType; dropped"));
                continue;
            };
            let Some(content_at) = enum_index(&legacy.content_type, &CONTENT_TYPES) else {
                notes.push(format!("resource `{label}`: unknown ContentType; dropped"));
                continue;
            };
            let content = match CONTENT_KINDS[content_at] {
                Some(content) => content,
                None if is_script(kind) => {
                    notes.push(format!(
                        "resource `{label}`: {} scripts have no supported interpreter; dropped",
                        CONTENT_TYPES[content_at]
                    ));
                    continue;
                }
                None => {
                    notes.push(format!(
                        "resource `{label}`: content type {} became raw",
                        CONTENT_TYPES[content_at]
                    ));
                    ContentType::Raw
                }
            };
            if !legacy.path_mac.trim().is_empty() {
                notes.push(format!("resource `{label}`: the macOS path was dropped"));
            }
            let (windows, linux) = (
                clean_path(&legacy.path_windows),
                clean_path(&legacy.path_linux),
            );
            let mut resource = Resource {
                key: make_key(&legacy.name, "resource", &mut resource_keys),
                kind,
                content,
                path_windows: windows.clone(),
                path_linux: linux.clone(),
                load_existing: legacy.load_existing,
                restart_required: false,
                items: Vec::new(),
            };
            if content.accepts_items() {
                resource.items = Self::items(&label, configuration, notes);
            } else if !configuration.is_empty() {
                notes.push(format!(
                    "resource `{label}`: {} items do not apply to this content type; dropped",
                    configuration.len()
                ));
            }

            let mut steps = Vec::new();
            if legacy.startup {
                steps = Self::steps(
                    &label,
                    &legacy,
                    windows.as_ref(),
                    linux.as_ref(),
                    &mut step_keys,
                    notes,
                );
                if content.writes_file() {
                    notes.push(format!(
                        "resource `{label}`: it starts the server, so it became a launch step only"
                    ));
                    for step in steps {
                        Self::keep_step(&mut definition, &label, step, notes);
                    }
                    continue;
                }
            }
            if Self::keep_resource(&mut definition, &label, resource, notes) {
                for step in steps {
                    Self::keep_step(&mut definition, &label, step, notes);
                }
            }
        }
        definition
    }

    fn items(label: &str, items: Vec<LegacyItem>, notes: &mut Vec<String>) -> Vec<ConfigItem> {
        let mut out = Vec::new();
        for item in items {
            let at = format!("resource `{label}` item `{}`", item.key);
            if item.ignore {
                notes.push(format!("{at}: marked ignore; dropped"));
                continue;
            }
            let value = match Template::from_legacy(&item.value) {
                Ok(value) => value,
                Err(error) => {
                    notes.push(format!("{at}: {error}; dropped"));
                    continue;
                }
            };
            if secret_like(&item.key) && !item.value.is_empty() && value.is_literal() {
                notes.push(format!(
                    "{at}: holds a literal value; use a placeholder such as {{{{gw.password}}}} \
                     so no secret is stored in the definition"
                ));
            }
            let friendly = item.friendly_name.trim();
            out.push(ConfigItem {
                path: item.path,
                category: item.category,
                key: item.key,
                value,
                duplicate_key: item.duplicate_key,
                friendly_name: (!friendly.is_empty()).then(|| friendly.to_owned()),
                omit_when_empty: false,
            });
        }
        out
    }

    fn steps(
        label: &str,
        legacy: &LegacyResource,
        windows: Option<&String>,
        linux: Option<&String>,
        keys: &mut BTreeSet<String>,
        notes: &mut Vec<String>,
    ) -> Vec<LaunchStep> {
        let args = split_args(&legacy.args).unwrap_or_else(|| {
            notes.push(format!(
                "resource `{label}`: the arguments have an unbalanced quote; dropped"
            ));
            Vec::new()
        });
        let mut templates = Vec::new();
        for arg in args {
            match Template::from_legacy(&arg) {
                Ok(template) => templates.push(template),
                Err(error) => notes.push(format!(
                    "resource `{label}`: argument `{}`: {error}; dropped",
                    arg.chars().take(40).collect::<String>()
                )),
            }
        }
        let priority =
            u16::try_from(number(&legacy.startup_priority).clamp(0, i64::from(u16::MAX)))
                .unwrap_or(0);
        let mut paths: Vec<(Option<Os>, &String)> = Vec::new();
        match (windows, linux) {
            (Some(w), Some(l))
                if w == l && interpreter_for(w).and_then(Interpreter::only_os).is_none() =>
            {
                paths.push((None, w));
            }
            (w, l) => {
                paths.extend(w.map(|p| (Some(Os::Windows), p)));
                paths.extend(l.map(|p| (Some(Os::Linux), p)));
            }
        }
        let mut steps = Vec::new();
        for (os, path) in paths {
            let interpreter = interpreter_for(path);
            let blocked = match (interpreter.and_then(Interpreter::only_os), os) {
                (Some(only), Some(os)) => only != os,
                _ => false,
            };
            if blocked {
                notes.push(format!(
                    "resource `{label}`: `{path}` cannot run on that operating system; dropped"
                ));
                continue;
            }
            steps.push(LaunchStep {
                key: make_key(&legacy.name, "server", keys),
                os,
                executable: path.clone(),
                working_dir: None,
                interpreter,
                interpreter_args: Vec::new(),
                args: templates.clone(),
                priority,
                env: std::collections::BTreeMap::new(),
                options: Vec::new(),
                extra_args: Vec::new(),
                primary: None,
                stop: None,
                first_start: None,
            });
        }
        steps
    }

    fn keep_resource(
        definition: &mut Definition,
        label: &str,
        resource: Resource,
        notes: &mut Vec<String>,
    ) -> bool {
        let mut probe = Definition::empty();
        probe.resources.push(resource.clone());
        if let Some(issues) = Self::issues(&probe, "resources[0]") {
            notes.push(format!("resource `{label}`: {issues}; dropped"));
            return false;
        }
        definition.resources.push(resource);
        true
    }

    fn keep_step(
        definition: &mut Definition,
        label: &str,
        step: LaunchStep,
        notes: &mut Vec<String>,
    ) {
        let mut probe = Definition::empty();
        probe.launch.push(step.clone());
        if let Some(issues) = Self::issues(&probe, "launch[0]") {
            notes.push(format!(
                "resource `{label}`: launch step: {issues}; dropped"
            ));
            return;
        }
        definition.launch.push(step);
    }

    /// The issues of `probe` located under `prefix`, joined; `None` when there are none.
    fn issues(probe: &Definition, prefix: &str) -> Option<String> {
        let errors = validate_definition(probe).err()?;
        let own: Vec<String> = errors
            .issues
            .iter()
            .filter(|i| i.location.starts_with(prefix))
            .take(ISSUES_PER_PIECE)
            .map(ToString::to_string)
            .collect();
        (!own.is_empty()).then(|| own.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn converter() -> LegacyConverter {
        LegacyConverter::new(ImagePolicy::new(vec!["cdn.example.test".to_owned()]))
    }

    #[test]
    fn keys_are_read_without_regard_to_case() {
        assert!(is_legacy(&json!({ "FriendlyName": "x" })));
        assert!(is_legacy(&json!({ "friendlyName": "x" })));
        assert!(!is_legacy(&json!({ "format": "gameweaver-catalog" })));
        assert!(!is_legacy(&json!([])));
    }

    #[test]
    fn arguments_split_on_spaces_and_quotes() {
        assert_eq!(
            split_args(r#"-log "-name=My Server" -x"#).unwrap(),
            ["-log", "-name=My Server", "-x"]
        );
        assert_eq!(split_args(r#"-a """#).unwrap(), ["-a", ""]);
        assert!(split_args("\"open").is_none());
    }

    #[test]
    fn the_fixture_converts_with_placeholders_mapped() {
        let document: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/legacy_game_export.json"))
                .unwrap();
        let converted = LegacyConverter::new(ImagePolicy::new(vec![
            "cdn.fastly.steamstatic.com".to_owned(),
        ]))
        .convert(document)
        .unwrap();
        let game = &converted.game;
        assert_eq!(game.slug, "legacy-survival");
        assert_eq!(game.source_kind, "steam");
        assert_eq!(game.steam_app_id, Some(100_001));
        assert_eq!(game.steam_server_app_id, Some(100_002));
        assert!(game.metadata.supports_windows && game.metadata.supports_linux);
        assert!(game.metadata.header_image_url.ends_with("header.jpg"));
        assert!(game.metadata.cover_image_url.is_empty(), "host not allowed");
        assert_eq!(
            game.metadata.store_url,
            "https://store.steampowered.com/app/100001"
        );

        let definition: Definition =
            serde_json::from_value(game.default_profile.clone().unwrap()).unwrap();
        validate_definition(&definition).unwrap();
        let settings = definition.resource("game-settings").unwrap();
        let values: Vec<(&str, &str)> = settings
            .items
            .iter()
            .map(|i| (i.key.as_str(), i.value.as_str()))
            .collect();
        assert_eq!(
            values,
            [
                ("ServerName", "{{gw.server_name}}"),
                ("ServerPassword", "{{gw.password}}"),
                ("AdminPassword", "{{gw.admin_password}}"),
                ("QueryPort", "{{gw.query_port}}"),
                ("PeerPort", "{{gw.peer_port}}"),
                (
                    "Motd",
                    "Welcome to {{gw.server_name}} on port {{gw.game_port}}"
                ),
            ]
        );
        assert_eq!(
            settings.items[0].friendly_name.as_deref(),
            Some("Server Name")
        );
        assert_eq!(settings.items[5].friendly_name, None);
        assert!(
            definition
                .resource("notes")
                .is_some_and(|r| r.content == ContentType::Raw)
        );
        assert!(definition.resource("old-script").is_none());

        assert_eq!(definition.launch.len(), 2);
        let windows = definition
            .launch
            .iter()
            .find(|s| s.os == Some(Os::Windows))
            .unwrap();
        assert_eq!(windows.executable, "bin/server.exe");
        let linux = definition
            .launch
            .iter()
            .find(|s| s.os == Some(Os::Linux))
            .unwrap();
        assert_eq!(linux.executable, "bin/server");
        let args: Vec<&str> = linux.args.iter().map(Template::as_str).collect();
        assert_eq!(
            args,
            ["-log", "-port={{gw.game_port}}", "-name={{gw.server_name}}"]
        );
        assert_eq!(linux.extra_args.len(), 0);

        let notes = converted.notes.join("\n");
        for want in [
            "MYSTERY_TOKEN",
            "marked ignore",
            "Lua scripts have no supported interpreter",
            "content type VisualBasic became raw",
            "unknown ResourceType",
            "macOS path",
            "not in ui.allowed_image_hosts",
        ] {
            assert!(notes.contains(want), "{want} in {notes}");
        }
        assert!(!notes.contains("literal value"), "{notes}");
    }

    #[test]
    fn a_literal_secret_like_value_is_flagged() {
        let converted = converter()
            .convert(json!({
                "friendlyName": "Flag",
                "sourceType": "Manual",
                "defaultGameProfile": { "resources": [{
                    "name": "cfg", "pathLinux": "a.ini", "type": 4, "contentType": 1,
                    "loadExisting": true,
                    "configuration": [{ "category": "S", "key": "AdminPassword", "value": "x-literal" }]
                }]}
            }))
            .unwrap();
        assert!(converted.notes.iter().any(|n| n.contains("literal value")));
    }

    #[test]
    fn unknown_enum_values_are_reported_not_fatal() {
        let converted = converter()
            .convert(json!({
                "FriendlyName": "Odd",
                "SourceType": 1,
                "DefaultGameProfile": { "Resources": [
                    { "Name": "bad type", "Type": 99, "ContentType": 0 },
                    { "Name": "bad content", "Type": 4, "ContentType": 99 },
                    { "Name": "py", "Type": 5, "ContentType": 8, "PathLinux": "run.py" },
                ]}
            }))
            .unwrap();
        assert!(converted.game.default_profile.is_none());
        let text = converted.notes.join("\n");
        assert!(text.contains("unknown ResourceType"), "{text}");
        assert!(text.contains("unknown ContentType"), "{text}");
        assert!(text.contains("no supported interpreter"), "{text}");
    }
}
