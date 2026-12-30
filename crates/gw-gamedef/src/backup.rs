//! What a backup of a server includes and how a running game is quiesced for it.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::model::{Definition, Os, ProfileOverlay, Resource, ResourceType};

/// Most resource keys a spec includes.
pub const MAX_BACKUP_INCLUDES: usize = 64;
/// Most exclude patterns of a spec.
pub const MAX_BACKUP_EXCLUDES: usize = 64;
/// Longest exclude pattern, in bytes.
pub const MAX_BACKUP_GLOB_BYTES: usize = 256;
/// Most console commands on each side of a quiesce.
pub const MAX_QUIESCE_COMMANDS: usize = 16;
/// Most launch steps that get the quiesce commands: every one of both systems.
pub const MAX_QUIESCE_STEPS: usize = 8;
/// Longest quiesce command, in bytes.
pub const MAX_QUIESCE_COMMAND_BYTES: usize = 1024;
/// Longest wait after the `before` commands, in seconds.
pub const MAX_QUIESCE_WAIT_SECS: u32 = 300;

/// Resource kinds a backup includes when the spec names none.
pub const DEFAULT_BACKUP_KINDS: [ResourceType; 5] = [
    ResourceType::SaveData,
    ResourceType::SavePathRoot,
    ResourceType::BackupPath,
    ResourceType::ConfigFile,
    ResourceType::ConfigPathRoot,
];

/// What a backup includes. Without a spec (or with an empty `include`), every save, backup
/// and config resource of the definition is included.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BackupSpec {
    /// Keys of the resources to archive.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    /// Patterns of paths (relative to the server directory) to leave out: `*` and `?` stay
    /// within one path segment, `**` spans segments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_globs: Vec<String>,
    /// Console commands sent around the backup of a running server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiesce: Option<QuiesceSpec>,
}

/// Console commands that pause and flush the game's saves while a backup is written, for
/// example `save-off` and `save-all flush` before and `save-on` after.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QuiesceSpec {
    /// Sent in order before the archive is written.
    #[serde(default)]
    pub before: Vec<String>,
    /// Sent in order after the archive is written, also when it failed.
    #[serde(default)]
    pub after: Vec<String>,
    /// Seconds to wait after the `before` commands.
    #[serde(default)]
    pub wait_secs: u32,
    /// Where the commands go: the game's console (default) or its RCON port.
    #[serde(default, skip_serializing_if = "QuiesceChannel::is_console")]
    pub via: QuiesceChannel,
    /// Keys of the launch steps whose consoles get the commands; the primary step's alone when
    /// empty. A step of the other system is passed over.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
}

impl QuiesceSpec {
    /// The named steps that run on `os`, in start order.
    pub fn steps_on(&self, def: &Definition, os: Os) -> Vec<String> {
        let order = crate::launch::launch_order(def, os);
        let mut keys: Vec<String> = order.into_iter().map(|step| step.key.clone()).collect();
        keys.retain(|key| self.steps.contains(key));
        keys
    }
}

/// How quiesce commands reach the game.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum QuiesceChannel {
    /// The game's console input.
    #[default]
    Console,
    /// The game's RCON port, with the server's RCON password.
    Rcon,
}

impl QuiesceChannel {
    /// Whether this is the default channel.
    pub const fn is_console(&self) -> bool {
        matches!(self, Self::Console)
    }
}

impl BackupSpec {
    /// The resources a backup of `def` includes, in definition order.
    pub fn resources<'a>(spec: Option<&Self>, def: &'a Definition) -> Vec<&'a Resource> {
        match spec.filter(|s| !s.include.is_empty()) {
            Some(spec) => def
                .resources
                .iter()
                .filter(|r| spec.include.contains(&r.key))
                .collect(),
            None => def
                .resources
                .iter()
                .filter(|r| DEFAULT_BACKUP_KINDS.contains(&r.kind))
                .collect(),
        }
    }

    /// The relative paths a backup of `def` includes on `os`, without duplicates and without
    /// paths inside another included path.
    pub fn paths(spec: Option<&Self>, def: &Definition, os: Os) -> Vec<String> {
        Self::outermost(
            Self::resources(spec, def)
                .into_iter()
                .filter_map(|r| r.path_for(os))
                .map(str::to_owned),
        )
    }

    /// `paths` sorted, without duplicates and without paths inside another one.
    pub fn outermost(paths: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut paths: Vec<String> = paths
            .into_iter()
            .map(|p| p.trim_end_matches('/').to_owned())
            .filter(|p| !p.is_empty())
            .collect();
        paths.sort();
        paths.dedup();
        let all = paths.clone();
        paths.retain(|p| {
            !all.iter()
                .any(|other| other != p && p.starts_with(&format!("{other}/")))
        });
        paths
    }

    /// The resources that the backup settings in force name and that no layer has. A change that
    /// adds one takes files out of the backups somebody chose.
    pub fn missing(
        game_default: &Definition,
        shared_profile: Option<&ProfileOverlay>,
        server_override: &ProfileOverlay,
    ) -> Vec<String> {
        let spec = server_override
            .backup
            .as_ref()
            .or_else(|| shared_profile.and_then(|overlay| overlay.backup.as_ref()))
            .or(game_default.backup.as_ref());
        let Some(spec) = spec.filter(|spec| !spec.include.is_empty()) else {
            return Vec::new();
        };
        let resolved = crate::resolve::resolve(game_default, shared_profile, server_override);
        spec.include
            .iter()
            .filter(|key| !resolved.resources.iter().any(|r| r.key == **key))
            .cloned()
            .collect()
    }

    /// Problems of the spec of `def`, as (location, message).
    pub fn issues(def: &Definition) -> Vec<(String, String)> {
        let Some(spec) = &def.backup else {
            return Vec::new();
        };
        let mut out = spec.limits();
        let steps = spec.quiesce.iter().flat_map(|q| &q.steps);
        for key in steps {
            if !def
                .launch
                .iter()
                .any(|step| step.key == *key && step.first_start.is_none())
            {
                out.push((
                    "backup.quiesce.steps".to_owned(),
                    format!("no launch step has the key `{key}`"),
                ));
            }
        }
        if let Some(quiesce) = spec.quiesce.as_ref().filter(|q| !q.steps.is_empty()) {
            for os in Os::ALL {
                let named = quiesce.steps_on(def, os);
                if named.is_empty() && !crate::launch::launch_order(def, os).is_empty() {
                    out.push((
                        "backup.quiesce.steps".to_owned(),
                        format!("no step on {} is named", os.name()),
                    ));
                }
            }
        }
        for key in &spec.include {
            if def.resource(key).is_none() {
                out.push((
                    "backup.include".to_owned(),
                    format!("no resource has the key `{key}`"),
                ));
            }
        }
        out
    }

    /// Problems of the spec on its own, as (location, message).
    pub fn limits(&self) -> Vec<(String, String)> {
        let spec = self;
        let mut out = Vec::new();
        let mut push = |at: &str, message: String| out.push((format!("backup.{at}"), message));
        if spec.include.len() > MAX_BACKUP_INCLUDES {
            push("include", format!("at most {MAX_BACKUP_INCLUDES} keys"));
        }
        if spec.exclude_globs.len() > MAX_BACKUP_EXCLUDES {
            push(
                "exclude_globs",
                format!("at most {MAX_BACKUP_EXCLUDES} patterns"),
            );
        }
        for glob in &spec.exclude_globs {
            if glob.is_empty()
                || glob.len() > MAX_BACKUP_GLOB_BYTES
                || glob.chars().any(char::is_control)
                || glob.contains('\\')
                || glob.starts_with('/')
            {
                push(
                    "exclude_globs",
                    format!(
                        "patterns are 1 to {MAX_BACKUP_GLOB_BYTES} bytes, relative, with `/` separators"
                    ),
                );
            }
        }
        if let Some(quiesce) = &spec.quiesce {
            for (side, commands) in [("before", &quiesce.before), ("after", &quiesce.after)] {
                let bad = commands.len() > MAX_QUIESCE_COMMANDS
                    || commands.iter().any(|c| {
                        c.trim().is_empty()
                            || c.len() > MAX_QUIESCE_COMMAND_BYTES
                            || c.chars().any(char::is_control)
                    });
                if bad {
                    push(
                        &format!("quiesce.{side}"),
                        format!(
                            "at most {MAX_QUIESCE_COMMANDS} single-line commands of up to {MAX_QUIESCE_COMMAND_BYTES} bytes"
                        ),
                    );
                }
            }
            let mut keys = quiesce.steps.clone();
            keys.sort();
            keys.dedup();
            if keys.len() != quiesce.steps.len() || keys.len() > MAX_QUIESCE_STEPS {
                push(
                    "quiesce.steps",
                    format!("at most {MAX_QUIESCE_STEPS} different steps"),
                );
            }
            if !quiesce.steps.is_empty() && quiesce.via != QuiesceChannel::Console {
                push(
                    "quiesce.steps",
                    "only for the console; RCON belongs to the primary step".to_owned(),
                );
            }
            if quiesce.wait_secs > MAX_QUIESCE_WAIT_SECS {
                push(
                    "quiesce.wait_secs",
                    format!("at most {MAX_QUIESCE_WAIT_SECS} seconds"),
                );
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(spec: Option<BackupSpec>) -> Definition {
        let mut def = Definition::from_json(
            &serde_json::json!({
                "schema_version": crate::SCHEMA_VERSION,
                "resources": [
                    { "key": "world", "kind": "save_path_root", "content": "binary",
                      "path_linux": "world", "path_windows": "world" },
                    { "key": "level", "kind": "save_data", "content": "binary",
                      "path_linux": "world/level.dat", "path_windows": "world/level.dat" },
                    { "key": "props", "kind": "config_file", "content": "raw",
                      "path_linux": "server.properties", "path_windows": "server.properties" },
                    { "key": "jar", "kind": "executable", "content": "binary",
                      "path_linux": "server.jar" }
                ]
            })
            .to_string(),
        )
        .expect("definition");
        def.backup = spec;
        def
    }

    #[test]
    fn default_includes_saves_and_config_without_nested_paths() {
        assert_eq!(
            BackupSpec::paths(None, &def(None), Os::Linux),
            ["server.properties", "world"]
        );
    }

    #[test]
    fn spec_names_keys_and_is_checked() {
        let spec = BackupSpec {
            include: vec!["world".into()],
            ..BackupSpec::default()
        };
        let d = def(Some(spec.clone()));
        assert_eq!(BackupSpec::paths(Some(&spec), &d, Os::Windows), ["world"]);
        assert_eq!(BackupSpec::issues(&d).len(), 0);
        let bad = def(Some(BackupSpec {
            include: vec!["nope".into()],
            exclude_globs: vec!["/abs".into()],
            quiesce: Some(QuiesceSpec {
                before: vec!["a\nb".into()],
                after: Vec::new(),
                wait_secs: 9999,
                via: QuiesceChannel::default(),
                steps: Vec::new(),
            }),
        }));
        assert_eq!(BackupSpec::issues(&bad).len(), 4);
    }
}
