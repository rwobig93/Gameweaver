//! The license agreement of a game, accepted by a user for each server.
//!
//! A game has one when its catalog entry names it (`game_licenses`) or when its definition renders
//! `{{gw.eula_accepted}}`, as those of Minecraft do for a file the game itself reads. Gameweaver
//! never accepts it for anybody: [`ServerService::check_license`] refuses every install, update,
//! start and restart until somebody who may change the server accepted it, for Steam games and
//! others alike.
//!
//! A server that runs when its game gets a license keeps running. Its host starts it again after a
//! crash or a reboot, as before, because the server only decides about what people and schedules
//! ask for. A refused restart or update does not stop it either.

use axum::http::StatusCode;
use gw_db::Db;
use gw_db::repo::game_servers::GameServerRow;
use gw_db::repo::licenses::{GameLicenseRepo, SqlGameLicenseRepo};
use gw_gamedef::{Definition, Placeholder};

use super::service::{ServerAction, ServerService, coded};
use crate::error::ApiError;

/// Error code: the game's license was not accepted for the server.
pub const ACCEPTANCE_REQUIRED: &str = "acceptance_required";

/// A license agreement that a user has to accept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct License {
    /// Where it is published, when the catalog entry says so.
    pub url: Option<String>,
}

impl License {
    /// The license of a game with `definition`, if it has one.
    pub async fn of(
        db: &Db,
        game_id: &str,
        definition: Option<&Definition>,
    ) -> Result<Option<Self>, ApiError> {
        let url = SqlGameLicenseRepo::new(db.clone())
            .url(game_id)
            .await
            .map_err(ApiError::internal)?;
        let rendered = definition.is_some_and(|d| d.uses(Placeholder::EulaAccepted));
        Ok((url.is_some() || rendered).then_some(Self { url }))
    }

    /// Refuse until it was accepted for `row`.
    pub fn check(&self, row: &GameServerRow) -> Result<(), ApiError> {
        if row.eula_accepted_at.is_some() {
            return Ok(());
        }
        let at = self.url.as_deref();
        let at = at.map_or_else(String::new, |url| format!(" ({url})"));
        Err(coded(
            StatusCode::CONFLICT,
            ACCEPTANCE_REQUIRED,
            format!(
                "the game has a license agreement{at} that somebody must accept for this server \
                 first (eula_accepted)"
            ),
        ))
    }
}

impl ServerService {
    /// The license agreement of the game of `row`, if it has one.
    pub async fn license(&self, row: &GameServerRow) -> Result<Option<License>, ApiError> {
        let definition = match self.effective_config(row).await {
            Ok(effective) => Some(effective.resolved.to_definition()),
            // A game without a default profile can still have a license.
            Err(ApiError::Coded { .. }) => None,
            Err(error) => return Err(error),
        };
        License::of(&self.db, &row.game_id, definition.as_ref()).await
    }

    /// Refuses `action` when it brings or starts the game of `row` and nobody accepted its
    /// license.
    pub(super) async fn check_license(
        &self,
        row: &GameServerRow,
        action: ServerAction,
    ) -> Result<(), ApiError> {
        let uses_game = match action {
            ServerAction::Install
            | ServerAction::Update { .. }
            | ServerAction::Start
            | ServerAction::Restart => true,
            ServerAction::Stop | ServerAction::Kill | ServerAction::Rollback => false,
        };
        if !uses_game || row.eula_accepted_at.is_some() {
            return Ok(());
        }
        self.license(row)
            .await?
            .map_or(Ok(()), |license| license.check(row))
    }
}
