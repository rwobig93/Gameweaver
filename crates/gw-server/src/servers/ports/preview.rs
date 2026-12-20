//! A read-only preview of the ports a new server would get on a host.

use gw_db::repo::port_allocations::{PortAllocationRepo, SqlPortAllocationRepo};
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use gw_db::{Db, Tx};
use gw_gamedef::Definition;

use super::{Layout, PortError, allocate, db_error, ranges_of, role_name, taken_of, transports};
use crate::error::ApiError;

/// One port a new server would get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewPort {
    /// `game`, `peer`, `query` or `rcon`.
    pub role: &'static str,
    /// The port the allocator would pick now.
    pub port: u16,
    /// `tcp` and or `udp`.
    pub transports: Vec<&'static str>,
}

/// What an allocation would do right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Preview {
    /// The game needs no ports.
    NotNeeded,
    /// The host has no port ranges, so the server would get no ports.
    NoRanges,
    /// The ranges hold no free ports for the game.
    Exhausted,
    /// The ports the server would get.
    Ports(Vec<PreviewPort>),
}

/// The definition of a game's default profile; `None` when it has none or it cannot be read.
pub async fn default_definition(db: &Db, game_id: &str) -> Result<Option<Definition>, ApiError> {
    let profile = SqlProfileRepo::new(db.clone())
        .default_for_game(game_id)
        .await
        .map_err(db_error)?;
    Ok(profile.and_then(|p| Definition::from_json(&p.definition_json).ok()))
}

/// [`default_definition`] read inside `tx`, for callers that already hold a connection.
pub async fn default_definition_in(
    tx: &mut Tx,
    db: &Db,
    game_id: &str,
) -> Result<Option<Definition>, ApiError> {
    let profile = SqlProfileRepo::new(db.clone())
        .default_for_game_in(tx, game_id)
        .await
        .map_err(db_error)?;
    Ok(profile.and_then(|p| Definition::from_json(&p.definition_json).ok()))
}

/// The ports `definition` would get on `host_id`. Nothing is reserved; a create can still
/// land on other ports when another create goes first.
pub async fn preview(db: &Db, definition: &Definition, host_id: &str) -> Result<Preview, ApiError> {
    let Some(layout) = Layout::of(definition)? else {
        return Ok(Preview::NotNeeded);
    };
    let ranges = ranges_of(db, host_id).await?;
    if ranges.is_empty() {
        return Ok(Preview::NoRanges);
    }
    let rows = SqlPortAllocationRepo::new(db.clone())
        .for_host(host_id)
        .await
        .map_err(db_error)?;
    match allocate(&layout, &ranges, &taken_of(&rows, None)) {
        Ok(assigned) => Ok(Preview::Ports(
            assigned
                .into_iter()
                .map(|(role, port)| PreviewPort {
                    role: role_name(role),
                    port,
                    transports: transports(layout.protocol(role))
                        .iter()
                        .map(|t| t.as_str())
                        .collect(),
                })
                .collect(),
        )),
        Err(PortError::Exhausted) => Ok(Preview::Exhausted),
        Err(other) => Err(other.into()),
    }
}
