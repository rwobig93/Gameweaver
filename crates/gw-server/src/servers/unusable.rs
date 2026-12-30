//! Tells admins about servers whose definition this version refuses. The rules get stricter with
//! a version, and such a server keeps running but does not start again, so somebody has to hear
//! of it before its next start.

use std::sync::Arc;

use gw_db::repo::game_servers::{GameServerQuery, GameServerRepo, SqlGameServerRepo};
use gw_db::repo::games::{GameRepo, SqlGameRepo};

use crate::app::AppState;
use crate::catalog::repo_sync::state::SyncState;
use crate::catalog::repo_sync::tell_admins;
use crate::error::ApiError;

/// What this is stored under among the things admins were told.
pub const SUBJECT: &str = "servers:unusable";
/// Most servers named in the notification.
const MAX_NAMED: usize = 20;

/// Look at every server and tell admins once about those that cannot start with their definition.
/// Best effort: a failure is logged.
pub async fn report(state: &AppState) {
    if let Err(error) = check(state).await {
        tracing::warn!(%error, "cannot check the definitions of the game servers");
    }
}

async fn check(state: &AppState) -> Result<(), ApiError> {
    let (db, service) = (state.db()?, state.servers()?);
    let rows = SqlGameServerRepo::new(db.clone())
        .list(&GameServerQuery::all())
        .await
        .map_err(ApiError::internal)?;
    let mut found = Vec::new();
    for row in rows {
        let problem = match service.effective_config(&row).await {
            Ok(effective) => effective.issues.first().map(ToString::to_string),
            // A game without a profile yet is no work of an update.
            Err(ApiError::Coded { .. }) => None,
            Err(error) => {
                tracing::warn!(%error, server = %row.id, "cannot read the definition of a server");
                None
            }
        };
        let Some(problem) = problem else { continue };
        let game = SqlGameRepo::new(db.clone())
            .get(&row.game_id)
            .await
            .map_err(ApiError::internal)?;
        tracing::warn!(server = %row.id, game = %game.id, %problem, "the server cannot start");
        found.push(format!("{} ({}): {problem}", row.name, game.name));
    }
    let mut told = SyncState::load(db).await.map_err(ApiError::internal)?;
    if found.is_empty() {
        if !told.told.contains_key(SUBJECT) {
            return Ok(());
        }
        told.settled(SUBJECT);
    } else if told.tell(SUBJECT, &found.join("\n")) {
        let more = found.len().saturating_sub(MAX_NAMED);
        let mut lines = vec![
            "This version refuses something in the profiles of these servers. They cannot start \
             or update until the profile is corrected:"
                .to_owned(),
        ];
        lines.extend(found.into_iter().take(MAX_NAMED));
        if more > 0 {
            lines.push(format!("and {more} more, see the log"));
        }
        tell_admins(
            db,
            &Arc::clone(&state.events),
            "Game servers cannot start",
            &lines.join("\n"),
            "/servers",
        )
        .await;
    } else {
        return Ok(());
    }
    told.save(db).await.map_err(ApiError::internal)
}
