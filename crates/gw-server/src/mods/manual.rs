//! Manual mods: files of the game's file store that game managers upload.
//!
//! A manual mod is named after its file name; its newest version is the newest file of that
//! name, so uploading a new version of a mod is uploading a file with the same name. Hosts
//! download it from the server's file store, verified by its SHA-256.

use gw_db::Db;
use gw_db::repo::game_files::{GameFileRepo, GameFileRow, SqlGameFileRepo};
use gw_db::repo::mods::{ModRepo, SqlModRepo};
use gw_protocol::install::{Artifact, ArtifactSource, HashKind};
use gw_protocol::mods::{ModArchive, ModSource, check_component};
use uuid::Uuid;

use super::coded_conflict;
use crate::error::ApiError;

/// Archive extensions taken off a file name to name the mod's folder.
const ARCHIVE_SUFFIXES: [&str; 6] = [".tar.gz", ".tgz", ".tar.xz", ".txz", ".zip", ".tar"];

/// Whether `file` is an archive Woven extracts.
pub fn is_archive(file: &GameFileRow) -> bool {
    matches!(file.format.as_str(), "zip" | "tar_gz" | "tar_xz")
}

/// The name of the folder a mod from `file_name` gets: the name without an archive suffix.
pub fn folder_of(file_name: &str, archive: bool) -> &str {
    if !archive {
        return file_name;
    }
    let lower = file_name.to_ascii_lowercase();
    ARCHIVE_SUFFIXES
        .iter()
        .find(|suffix| lower.ends_with(*suffix) && lower.len() > suffix.len())
        .map_or(file_name, |suffix| {
            &file_name[..file_name.len() - suffix.len()]
        })
}

/// The file name of `file` when it can name a file and a folder on a host.
pub fn usable_name(file: &GameFileRow) -> Result<&str, ApiError> {
    check_component("file_name", &file.filename)
        .and_then(|()| check_component("file_name", folder_of(&file.filename, is_archive(file))))
        .map(|()| file.filename.as_str())
        .map_err(|_| {
            coded_conflict(
                "mod_file_name_unusable",
                "the file's name cannot be used as a file name on hosts; upload it under a plain name",
            )
        })
}

/// The newest file of `game_id` named `filename`.
pub async fn newest(
    db: &Db,
    game_id: &str,
    filename: &str,
) -> Result<Option<GameFileRow>, ApiError> {
    let repo = SqlModRepo::new(db.clone());
    let Some((id, _)) = repo
        .newest_file_named(game_id, filename)
        .await
        .map_err(ApiError::internal)?
    else {
        return Ok(None);
    };
    match SqlGameFileRepo::new(db.clone()).get(game_id, &id).await {
        Ok(file) => Ok(Some(file)),
        Err(gw_db::DbError::NotFound) => Ok(None),
        Err(other) => Err(ApiError::internal(other)),
    }
}

/// The install source of `file`.
pub fn source_of(file: &GameFileRow) -> Result<ModSource, ApiError> {
    let name = usable_name(file)?;
    let max_bytes = u64::try_from(file.size)
        .ok()
        .filter(|size| *size > 0)
        .ok_or_else(|| coded_conflict("mod_file_empty", "the mod's file is empty"))?;
    Ok(ModSource::File {
        version: file.version.clone(),
        artifact: Artifact {
            source: ArtifactSource::ServerFile {
                file_id: Uuid::parse_str(&file.id).map_err(ApiError::internal)?,
            },
            hash_kind: HashKind::Sha256,
            hash: file.sha256.clone(),
            max_bytes,
        },
        file_name: name.to_owned(),
        archive: is_archive(file).then_some(ModArchive {
            strip_components: 0,
            max_extracted_bytes: None,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_suffixes_name_the_folder() {
        assert_eq!(folder_of("Better Trees.zip", true), "Better Trees");
        assert_eq!(folder_of("pack.TAR.GZ", true), "pack");
        assert_eq!(folder_of("plugin.jar", false), "plugin.jar");
        assert_eq!(folder_of(".zip", true), ".zip");
    }
}
