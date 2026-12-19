//! What Woven needs to install a mod into a game server, and what it reports back.
//!
//! The server builds a [`ModInstallPlan`] for every `mod_install` command: where the mod comes
//! from (a Steam Workshop item, or a file with its hash) and the directory of the server it
//! goes to. Woven records every file it places for the mod, so `mod_uninstall` removes exactly
//! those files and never anything the game or the user put there. Both ends check the plan with
//! [`Validate`]; Woven confines every path again when it writes.

use gw_common::paths::validate_relative;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::install::{Artifact, MAX_STRIP_COMPONENTS, RESERVED_DIR};
use crate::limits::{self, Validate, ValidationError, ValidationResult};

/// Where the files of a mod come from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModSource {
    /// A Steam Workshop item, downloaded with `SteamCMD` (`workshop_download_item`).
    Workshop {
        /// The Steam app whose workshop holds the item.
        app_id: u32,
        /// The published file id of the item.
        item_id: u64,
    },
    /// A file verified by its hash: a file of the server's store or an allowlisted vendor
    /// download.
    File {
        /// The version the file holds; reported as the installed version.
        version: String,
        /// What to download and the hash it must have.
        artifact: Artifact,
        /// Name the file is placed under when it is not extracted.
        file_name: String,
        /// Extract the file as an archive instead of placing it as it is.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        archive: Option<ModArchive>,
    },
}

/// How a mod archive is extracted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModArchive {
    /// Leading path components dropped from every entry.
    #[serde(default)]
    pub strip_components: u32,
    /// Cap on the extracted size in bytes; defaults to ten times the download cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_extracted_bytes: Option<u64>,
}

/// One mod install, carried by `mod_install`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModInstallPlan {
    /// The mod, as the server records it; Woven keeps its files under this id.
    pub mod_id: Uuid,
    /// Where the files come from.
    pub source: ModSource,
    /// Directory the mod's files go to, relative to the server directory. Workshop content and
    /// extracted archives keep their tree below it; a plain file is placed in it.
    pub target_dir: String,
    /// Stop the server through the runtime when it runs. Without it a running server refuses
    /// the install.
    #[serde(default)]
    pub stop_first: bool,
}

/// Checks a single path component: a file or folder name without separators.
pub fn check_component(field: &'static str, value: &str) -> ValidationResult {
    let clean = validate_relative(value)
        .map_err(|_| ValidationError::new(field, "not a valid file or folder name"))?;
    if clean.contains('/') || clean != value {
        return Err(ValidationError::new(field, "must be a single name"));
    }
    if clean.eq_ignore_ascii_case(RESERVED_DIR) {
        return Err(ValidationError::new(field, "is Woven's reserved name"));
    }
    limits::name(field, value)
}

/// Checks a mod target directory: relative, confined and outside Woven's reserved directory.
pub fn check_target_dir(value: &str) -> ValidationResult {
    let clean = validate_relative(value)
        .map_err(|_| ValidationError::new("target_dir", "not a confined relative path"))?;
    let first = clean.split('/').next().unwrap_or_default();
    if first.eq_ignore_ascii_case(RESERVED_DIR) {
        return Err(ValidationError::new(
            "target_dir",
            "inside Woven's reserved directory",
        ));
    }
    limits::path("target_dir", value)
}

impl Validate for ModSource {
    fn validate(&self) -> ValidationResult {
        match self {
            Self::Workshop { app_id, item_id } => {
                if *app_id == 0 {
                    return Err(ValidationError::new("source.app_id", "must not be zero"));
                }
                if *item_id == 0 {
                    return Err(ValidationError::new("source.item_id", "must not be zero"));
                }
                Ok(())
            }
            Self::File {
                version,
                artifact,
                file_name,
                archive,
            } => {
                limits::name("source.version", version)?;
                artifact.validate()?;
                check_component("source.file_name", file_name)?;
                if let Some(archive) = archive {
                    if archive.strip_components > MAX_STRIP_COMPONENTS {
                        return Err(ValidationError::new(
                            "source.archive.strip_components",
                            "too many",
                        ));
                    }
                    if archive.max_extracted_bytes == Some(0) {
                        return Err(ValidationError::new(
                            "source.archive.max_extracted_bytes",
                            "must not be zero",
                        ));
                    }
                }
                Ok(())
            }
        }
    }
}

impl Validate for ModInstallPlan {
    fn validate(&self) -> ValidationResult {
        check_target_dir(&self.target_dir)?;
        self.source.validate()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::install::{ArtifactSource, HashKind};

    fn file_plan() -> ModInstallPlan {
        ModInstallPlan {
            mod_id: Uuid::nil(),
            source: ModSource::File {
                version: "1.2.0".into(),
                artifact: Artifact {
                    source: ArtifactSource::ServerFile {
                        file_id: Uuid::nil(),
                    },
                    hash_kind: HashKind::Sha256,
                    hash: "ab".repeat(32),
                    max_bytes: 1024,
                },
                file_name: "plugin.jar".into(),
                archive: None,
            },
            target_dir: "plugins".into(),
            stop_first: true,
        }
    }

    #[test]
    fn plans_round_trip_and_validate() {
        let plan = file_plan();
        plan.validate().unwrap();
        let json = serde_json::to_string(&plan).unwrap();
        assert_eq!(serde_json::from_str::<ModInstallPlan>(&json).unwrap(), plan);
        let workshop = ModInstallPlan {
            source: ModSource::Workshop {
                app_id: 107_410,
                item_id: 450_814_997,
            },
            target_dir: "mods/@450814997".into(),
            ..plan
        };
        workshop.validate().unwrap();
    }

    #[test]
    fn hostile_plans_are_refused() {
        let with_target = |dir: &str| ModInstallPlan {
            target_dir: dir.into(),
            ..file_plan()
        };
        for dir in [
            "",
            "/etc",
            "../x",
            "C:\\x",
            ".gameweaver/mods",
            ".GameWeaver",
            "a/../b",
        ] {
            assert!(with_target(dir).validate().is_err(), "{dir}");
        }
        let with_name = |name: &str| {
            let mut plan = file_plan();
            if let ModSource::File { file_name, .. } = &mut plan.source {
                *file_name = name.into();
            }
            plan
        };
        for name in ["", "a/b", "..", ".gameweaver", "CON", "x:y", "a\\b"] {
            assert!(with_name(name).validate().is_err(), "{name}");
        }
        let zero = ModInstallPlan {
            source: ModSource::Workshop {
                app_id: 0,
                item_id: 1,
            },
            ..file_plan()
        };
        assert!(zero.validate().is_err());
        let mut strip = file_plan();
        if let ModSource::File { archive, .. } = &mut strip.source {
            *archive = Some(ModArchive {
                strip_components: MAX_STRIP_COMPONENTS + 1,
                max_extracted_bytes: None,
            });
        }
        assert!(strip.validate().is_err());
        assert!(
            serde_json::from_str::<ModSource>(r#"{"type":"script","path":"x"}"#).is_err(),
            "unknown sources do not parse"
        );
    }
}
