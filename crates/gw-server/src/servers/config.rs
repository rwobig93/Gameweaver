//! The `config_apply` files of a server: its effective configuration with the placeholder
//! values filled in, one file per resource.
//!
//! The server renders every item with `gw_gamedef::render_resource`, so values are escaped for
//! the file format before they leave the server, and Woven only merges them. Values come from
//! what the server holds: its name, ports, the license acceptance, the player and memory limits
//! and the sealed passwords.
//! Passwords are opened for the render and live in the command only as [`Sensitive`] values,
//! which the command queue seals again; nothing here logs or returns a value.
//!
//! A placeholder the server holds no value for (a port not allocated yet, a limit that is not
//! set, the install directory) leaves its item out of the command and is reported in
//! [`ConfigPlan::skipped`], so one unknown value never blocks the other items of a file.

use std::sync::Arc;

use axum::http::StatusCode;
use gw_db::repo::game_servers::{GameServerRow, SecretColumn};
use gw_gamedef::formats::raw;
use gw_gamedef::{
    ContentType, Os, Placeholder, PlaceholderValues, PortRole, RenderError, Resolved, Resource,
    render_resource,
};
use gw_protocol::command::{
    ConfigEdit, ConfigEditItem, ConfigFile, ConfigFormat, ConfigMode, Sensitive,
};
use gw_protocol::launch::LaunchValue;
use secrecy::SecretString;

use super::service::{PasswordKind, SECRET_TABLE};
use crate::crypto::{SecretBinding, SecretStore};
use crate::error::ApiError;

/// An item left out of a plan because the server holds no value for one of its placeholders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedItem {
    /// Resource key.
    pub resource: String,
    /// Item identity (locator and key; never a value).
    pub item: String,
    /// Name of the placeholder without a value.
    pub placeholder: String,
}

/// The files of one `config_apply` and what was left out of them.
#[derive(Debug, Clone, Default)]
pub struct ConfigPlan {
    /// One file per resource that has something to apply, in definition order.
    pub files: Vec<ConfigFile>,
    /// Items without a value for a placeholder.
    pub skipped: Vec<SkippedItem>,
}

/// Renders the effective configuration of servers into `config_apply` files.
#[derive(Clone)]
pub struct ConfigBuilder {
    secrets: Arc<SecretStore>,
    max_bytes: u64,
}

impl std::fmt::Debug for ConfigBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigBuilder")
            .field("max_bytes", &self.max_bytes)
            .finish_non_exhaustive()
    }
}

fn coded(code: &'static str, message: String) -> ApiError {
    ApiError::Coded {
        status: StatusCode::CONFLICT,
        code,
        message,
    }
}

/// The placeholder a render failure is about when the only problem is a missing value.
fn missing_value(error: &RenderError) -> Option<String> {
    match error {
        RenderError::MissingValue(placeholder) => Some(placeholder.name().to_owned()),
        RenderError::Variable(name) => Some(format!("var.{name}")),
        RenderError::Item { source, .. } => missing_value(source),
        _ => None,
    }
}

/// The failure as text without the rejected character, which belongs to a value that may be
/// a password.
fn safe_text(error: &RenderError) -> String {
    match error {
        RenderError::ForbiddenValueChar {
            placeholder,
            escape,
            ..
        } => format!("value of `{placeholder}` is not allowed in {escape:?} context"),
        RenderError::Item {
            resource,
            item,
            source,
        } => format!("resource `{resource}` item `{item}`: {}", safe_text(source)),
        other => other.to_string(),
    }
}

fn format_of(content: ContentType) -> Option<ConfigFormat> {
    match content {
        ContentType::Ini => Some(ConfigFormat::Ini),
        ContentType::Json => Some(ConfigFormat::Json),
        ContentType::Xml => Some(ConfigFormat::Xml),
        ContentType::Raw => Some(ConfigFormat::Raw),
        ContentType::Deleted => Some(ConfigFormat::Deleted),
        _ => None,
    }
}

/// Moves the lines of a raw file up over those that are left out.
fn close_gaps(items: &mut [ConfigEditItem]) {
    let locator = |item: &ConfigEditItem| match item.path.as_str() {
        "" => item.key.clone(),
        path => path.to_owned(),
    };
    let left_out = items.iter().filter(|item| item.remove);
    let gone: Vec<usize> = left_out
        .filter_map(|item| raw::line_number(&locator(item)))
        .collect();
    for item in items.iter_mut().filter(|item| !item.remove) {
        let moved = raw::moved_up(&locator(item), &gone);
        if item.path.is_empty() {
            item.key = moved;
        } else {
            item.path = moved;
        }
    }
}

impl ConfigBuilder {
    /// A builder that opens passwords with `secrets` and caps every file at `max_bytes`.
    pub fn new(secrets: Arc<SecretStore>, max_bytes: u64) -> Self {
        Self { secrets, max_bytes }
    }

    /// The placeholder values the server holds for `row`. An unset password renders empty.
    async fn values(&self, row: &GameServerRow) -> Result<PlaceholderValues, ApiError> {
        let mut values = PlaceholderValues::new()
            .with_server_name(&row.name)
            .with_eula_accepted(row.eula_accepted_at.is_some());
        for (role, port) in [
            (PortRole::Game, row.game_port),
            (PortRole::Peer, row.peer_port),
            (PortRole::Query, row.query_port),
            (PortRole::Rcon, row.rcon_port),
        ] {
            if let Some(port) = port.and_then(|p| u16::try_from(p).ok()) {
                values = values.with_port(role, port);
            }
        }
        if let Some(players) = row.max_players.and_then(|n| u32::try_from(n).ok()) {
            values = values.with_max_players(players);
        }
        if let Some(mb) = row.memory_min_mb {
            values = values.with_memory_min(format!("{mb}M"));
        }
        if let Some(mb) = row.memory_max_mb {
            values = values.with_memory_max(format!("{mb}M"));
        }
        let password = self
            .open(
                row,
                SecretColumn::Password,
                row.password_secret_id.as_deref(),
            )
            .await?;
        let admin = self
            .open(
                row,
                SecretColumn::AdminPassword,
                row.admin_password_secret_id.as_deref(),
            )
            .await?;
        let rcon = self
            .open(
                row,
                SecretColumn::RconPassword,
                row.rcon_password_secret_id.as_deref(),
            )
            .await?;
        let token = self
            .open(
                row,
                SecretColumn::GameToken,
                row.game_token_secret_id.as_deref(),
            )
            .await?;
        Ok(values
            .with_game_token(token)
            .with_password(password)
            .with_admin_password(admin)
            .with_rcon_password(rcon))
    }

    /// The values Woven launches `row` with: every placeholder value the server holds except
    /// the install directory, which only the host knows. Passwords are opened here and live in
    /// the command as [`Sensitive`] values.
    pub async fn launch_values(&self, row: &GameServerRow) -> Result<Vec<LaunchValue>, ApiError> {
        let values = self.values(row).await?;
        Ok(Placeholder::ALL
            .into_iter()
            .filter(|p| *p != Placeholder::InstallDir)
            .filter_map(|p| values.get(p).map(|v| (p, v)))
            // An older Woven refuses a set with a token, and most games have none.
            .filter(|(p, v)| *p != Placeholder::GameToken || !v.is_empty())
            .map(|(p, v)| LaunchValue::new(p.name(), v))
            .collect())
    }

    /// The password `kind` of `row`; empty while it is not set.
    pub(super) async fn password(
        &self,
        row: &GameServerRow,
        kind: PasswordKind,
    ) -> Result<SecretString, ApiError> {
        let id = kind.current(row).map(String::as_str);
        self.open(row, kind.column(), id).await.map(Into::into)
    }

    async fn open(
        &self,
        row: &GameServerRow,
        column: SecretColumn,
        id: Option<&str>,
    ) -> Result<String, ApiError> {
        use secrecy::ExposeSecret;
        let Some(id) = id else {
            return Ok(String::new());
        };
        let secret = self
            .secrets
            .open(
                id,
                &SecretBinding::new(SECRET_TABLE, &row.id, column.column()),
            )
            .await
            .map_err(|_| {
                ApiError::internal(anyhow::anyhow!(
                    "cannot open the {} of server {}",
                    column.column(),
                    row.id
                ))
            })?;
        Ok(secret.expose_secret().to_owned())
    }

    /// The files that bring a server of `os` to its `resolved` configuration.
    pub async fn build(
        &self,
        row: &GameServerRow,
        os: Os,
        resolved: &Resolved,
    ) -> Result<ConfigPlan, ApiError> {
        let values = self.values(row).await?;
        Self::plan(resolved, os, &values, self.max_bytes)
    }

    /// The files for `resolved` with the values given; no secret store involved.
    pub fn plan(
        resolved: &Resolved,
        os: Os,
        values: &PlaceholderValues,
        max_bytes: u64,
    ) -> Result<ConfigPlan, ApiError> {
        let values = &values.clone().with_defaults(&resolved.values);
        let mut plan = ConfigPlan::default();
        for resolved_resource in &resolved.resources {
            let resource = resolved_resource.to_resource();
            let (Some(path), Some(format)) = (resource.path_for(os), format_of(resource.content))
            else {
                continue;
            };
            let items = if format == ConfigFormat::Deleted {
                Vec::new()
            } else if resource.items.is_empty() {
                continue;
            } else {
                let skipped_before = plan.skipped.len();
                let mut items = Self::render(&resource, values, &mut plan.skipped)?;
                if !resource.load_existing && plan.skipped.len() > skipped_before {
                    // An overwrite replaces the whole file; with items missing it would
                    // write a partial file, so the file stays as it is.
                    tracing::warn!(
                        resource = %resource.key,
                        "config resource skipped: an overwrite is missing placeholder values"
                    );
                    continue;
                }
                if items.is_empty() {
                    // Everything was left out; an overwrite of nothing would empty the file.
                    continue;
                }
                if !resource.load_existing {
                    // An overwrite starts from nothing, so there is nothing to take out.
                    if format == ConfigFormat::Raw {
                        close_gaps(&mut items);
                    }
                    items.retain(|item| !item.remove);
                }
                items
            };
            plan.files.push(ConfigFile {
                path: path.to_owned(),
                content: Sensitive::new(String::new()),
                edit: Some(ConfigEdit {
                    format,
                    mode: if resource.load_existing {
                        ConfigMode::Merge
                    } else {
                        ConfigMode::Overwrite
                    },
                    items,
                    max_bytes: Some(max_bytes),
                    restart_required: resource.restart_required,
                    resource: Some(resource.key.clone()),
                }),
            });
        }
        Ok(plan)
    }

    /// Render the items of `resource`; items without a value for a placeholder go to `skipped`.
    fn render(
        resource: &Resource,
        values: &PlaceholderValues,
        skipped: &mut Vec<SkippedItem>,
    ) -> Result<Vec<ConfigEditItem>, ApiError> {
        let rendered = match render_resource(resource, values) {
            Ok(items) => items,
            Err(error) if missing_value(&error).is_some() => {
                let mut kept = Vec::new();
                for item in &resource.items {
                    let single = Resource {
                        items: vec![item.clone()],
                        ..resource.clone()
                    };
                    match render_resource(&single, values) {
                        Ok(mut one) => kept.append(&mut one),
                        Err(error) => match missing_value(&error) {
                            Some(placeholder) => skipped.push(SkippedItem {
                                resource: resource.key.clone(),
                                item: item.id().to_string(),
                                placeholder,
                            }),
                            None => {
                                return Err(coded("config_value_rejected", safe_text(&error)));
                            }
                        },
                    }
                }
                kept
            }
            Err(error) => return Err(coded("config_value_rejected", safe_text(&error))),
        };
        Ok(rendered
            .into_iter()
            .map(|item| ConfigEditItem {
                path: item.id.path,
                category: item.id.category,
                key: item.id.key,
                value: Sensitive::new(item.value),
                duplicate_key: item.duplicate_key,
                remove: item.remove,
            })
            .collect())
    }
}

/// The OS of a host as the definition names it; hosts that never reported theirs have none.
pub fn host_os(os: &str) -> Option<Os> {
    match os {
        "linux" => Some(Os::Linux),
        "windows" => Some(Os::Windows),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use gw_gamedef::{Definition, ProfileOverlay, resolve};

    use super::*;

    fn definition() -> Definition {
        let json = serde_json::json!({
            "schema_version": 1,
            "resources": [
                {
                    "key": "server-properties", "kind": "config_file", "content": "ini",
                    "path_linux": "server.properties", "restart_required": true,
                    "items": [
                        { "key": "motd", "value": "{{gw.server_name}}" },
                        { "key": "max-players", "value": "{{gw.max_players}}" },
                        { "key": "rcon.password", "value": "{{gw.rcon_password}}" }
                    ]
                },
                {
                    "key": "eula", "kind": "config_file", "content": "raw",
                    "path_linux": "eula.txt", "load_existing": false,
                    "items": [{ "path": "content", "value": "eula={{gw.eula_accepted}}" }]
                },
                { "key": "windows-only", "kind": "config_file", "content": "ini",
                  "path_windows": "w.ini",
                  "items": [{ "key": "a", "value": "b" }] },
                { "key": "jar", "kind": "executable", "content": "binary", "path_linux": "s.jar" }
            ]
        });
        Definition::from_json(&json.to_string()).expect("definition")
    }

    #[test]
    fn items_without_a_value_are_left_out_and_reported() {
        let resolved = resolve(
            &definition(),
            None,
            &ProfileOverlay::from_json(r#"{"schema_version":1}"#).expect("overlay"),
        );
        let values = PlaceholderValues::new()
            .with_server_name("Home")
            .with_rcon_password("pw1")
            .with_eula_accepted(true);
        let plan = ConfigBuilder::plan(&resolved, Os::Linux, &values, 4096).expect("plan");
        assert_eq!(plan.files.len(), 2, "{plan:?}");
        let ini = plan.files[0].edit.as_ref().expect("edit");
        assert_eq!(plan.files[0].path, "server.properties");
        assert_eq!(ini.format, ConfigFormat::Ini);
        assert_eq!(ini.mode, ConfigMode::Merge);
        assert!(ini.restart_required);
        assert_eq!(ini.max_bytes, Some(4096));
        assert_eq!(ini.resource.as_deref(), Some("server-properties"));
        let keys: Vec<_> = ini.items.iter().map(|i| i.key.as_str()).collect();
        assert_eq!(keys, ["motd", "rcon.password"]);
        assert_eq!(ini.items[0].value.expose(), "Home");
        let raw = plan.files[1].edit.as_ref().expect("edit");
        assert_eq!(raw.mode, ConfigMode::Overwrite);
        assert_eq!(raw.items[0].value.expose(), "eula=true");
        assert_eq!(
            plan.skipped,
            [SkippedItem {
                resource: "server-properties".into(),
                item: "[]max-players".into(),
                placeholder: "max_players".to_owned(),
            }]
        );
        assert!(!format!("{plan:?}").contains("pw1"));
    }

    #[test]
    fn an_item_without_its_password_is_taken_out_of_a_file_that_stays() {
        let plan_of = |load_existing: bool| {
            let json = serde_json::json!({
                "schema_version": 1,
                "resources": [{
                    "key": "ini", "kind": "config_file", "content": "ini", "path_linux": "a.ini",
                    "load_existing": load_existing,
                    "items": [{ "key": "a", "value": "{{gw.password}}", "omit_when_empty": true }]
                }]
            });
            let definition = Definition::from_json(&json.to_string()).expect("definition");
            let overlay = ProfileOverlay::default();
            let values = PlaceholderValues::new().with_password("");
            let resolved = resolve(&definition, None, &overlay);
            ConfigBuilder::plan(&resolved, Os::Linux, &values, 4096).expect("plan")
        };
        let merged = plan_of(true);
        let items = &merged.files[0].edit.as_ref().expect("edit").items;
        assert!(items[0].remove && items[0].value.expose().is_empty());
        assert_eq!(merged.skipped, []);
        // The file is written from nothing, so an older Woven writes it as well.
        let whole = plan_of(false);
        assert_eq!(whole.files[0].edit.as_ref().expect("edit").items, []);
    }

    #[test]
    fn an_overwrite_with_a_missing_value_is_skipped_whole() {
        let json = serde_json::json!({
            "schema_version": 1,
            "resources": [
                { "key": "over", "kind": "config_file", "content": "raw",
                  "path_linux": "o.txt", "load_existing": false,
                  "items": [
                      { "path": "line:1", "value": "a={{gw.server_name}}" },
                      { "path": "line:2", "value": "b={{gw.max_players}}" }
                  ] },
                { "key": "merge", "kind": "config_file", "content": "ini",
                  "path_linux": "m.ini",
                  "items": [
                      { "key": "a", "value": "{{gw.server_name}}" },
                      { "key": "b", "value": "{{gw.max_players}}" }
                  ] }
            ]
        });
        let definition = Definition::from_json(&json.to_string()).expect("definition");
        let resolved = resolve(
            &definition,
            None,
            &ProfileOverlay::from_json(r#"{"schema_version":1}"#).expect("overlay"),
        );
        let values = PlaceholderValues::new().with_server_name("Home");
        let plan = ConfigBuilder::plan(&resolved, Os::Linux, &values, 4096).expect("plan");
        let paths: Vec<_> = plan.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["m.ini"], "{plan:?}");
        let merge = plan.files[0].edit.as_ref().expect("edit");
        assert_eq!(merge.mode, ConfigMode::Merge);
        assert_eq!(merge.items.len(), 1);
        assert_eq!(plan.skipped.len(), 2, "{plan:?}");

        // A limit with a default is never missing, and the one of the user wins.
        let mut with_default = resolved;
        let spec = r#"{"max_players":{"default":16}}"#;
        with_default.values = serde_json::from_str(spec).expect("values");
        let text = |values: &PlaceholderValues| {
            let plan = ConfigBuilder::plan(&with_default, Os::Linux, values, 4096).expect("plan");
            assert_eq!(plan.skipped, []);
            let edit = plan.files[0].edit.as_ref().expect("edit");
            edit.items[1].value.expose().clone()
        };
        assert_eq!(text(&values), "b=16");
        assert_eq!(text(&values.clone().with_max_players(4)), "b=4");
    }

    #[test]
    fn a_resource_with_nothing_to_write_is_not_overwritten() {
        let resolved = resolve(
            &definition(),
            None,
            &ProfileOverlay::from_json(r#"{"schema_version":1}"#).expect("overlay"),
        );
        // No eula value at all: the overwrite of eula.txt would write an empty file.
        let plan = ConfigBuilder::plan(&resolved, Os::Linux, &PlaceholderValues::new(), 4096)
            .expect("plan");
        assert!(plan.files.is_empty(), "{plan:?}");
        assert_eq!(plan.skipped.len(), 4);
    }

    #[test]
    fn a_rejected_value_fails_without_echoing_it() {
        let resolved = resolve(
            &definition(),
            None,
            &ProfileOverlay::from_json(r#"{"schema_version":1}"#).expect("overlay"),
        );
        let values = PlaceholderValues::new()
            .with_server_name("Home")
            .with_rcon_password("line\nbreak")
            .with_eula_accepted(true);
        let Err(ApiError::Coded { code, message, .. }) =
            ConfigBuilder::plan(&resolved, Os::Linux, &values, 4096)
        else {
            panic!("expected a rejection");
        };
        assert_eq!(code, "config_value_rejected");
        assert!(message.contains("rcon_password"), "{message}");
        assert!(!message.contains("break"), "{message}");
        assert!(!message.contains('\n'), "{message}");
    }

    #[test]
    fn an_empty_line_is_left_out_of_a_raw_file_and_the_others_move_up() {
        let item = |line: u32, value: &str, omit: bool| serde_json::json!({ "path": format!("line:{line}"), "value": value, "omit_when_empty": omit });
        let definition = serde_json::json!({
            "schema_version": 1, "launch": [],
            "resources": [{
                "key": "commands", "kind": "config_file", "content": "raw",
                "path_linux": "Commands.dat", "load_existing": false,
                "items": [
                    item(1, "Name {{gw.server_name}}", false),
                    item(2, "GSLT {{gw.game_token}}", true),
                    item(3, "Password {{gw.password}}", true),
                    item(4, "Mode Easy", false),
                ],
            }],
        });
        let definition = Definition::from_json(&definition.to_string()).unwrap();
        assert!(gw_gamedef::validate_definition(&definition).is_ok());
        let resolved = resolve(&definition, None, &ProfileOverlay::default());
        let lines = |values: PlaceholderValues| -> Vec<(String, String)> {
            let values = values.with_server_name("One");
            let plan = ConfigBuilder::plan(&resolved, Os::Linux, &values, 1024).unwrap();
            let edit = plan.files[0].edit.as_ref().unwrap();
            assert!(edit.items.iter().all(|item| !item.remove));
            let shown = |i: &ConfigEditItem| (i.path.clone(), i.value.expose().to_owned());
            edit.items.iter().map(shown).collect()
        };
        let line = |at: &str, text: &str| (at.to_owned(), text.to_owned());
        let empty = PlaceholderValues::new();
        assert_eq!(
            lines(empty.clone().with_password("x")),
            [
                line("line:1", "Name One"),
                line("line:2", "Password x"),
                line("line:3", "Mode Easy")
            ]
        );
        assert_eq!(
            lines(empty),
            [line("line:1", "Name One"), line("line:2", "Mode Easy")]
        );
    }

    #[test]
    fn host_systems_map_to_definition_systems() {
        assert_eq!(host_os("linux"), Some(Os::Linux));
        assert_eq!(host_os("windows"), Some(Os::Windows));
        assert_eq!(host_os(""), None);
    }
}
