//! Idempotent server creation.
//!
//! A client that sends an `Idempotency-Key` header can repeat a create (a double click, a
//! retry after a lost answer) and gets the first answer back instead of a second server.
//!
//! - [`IdempotencyReplay`] is a create guard: it looks up the actor's key inside the create
//!   transaction. A key younger than [`WINDOW`] with the same request answers with the first
//!   202; the same key with another request is refused with 422 `idempotency_key_reused`.
//! - [`IdempotencyRecord`] is a create effect that runs last: it stores the key, a hash of the
//!   request and the result in the same transaction, so a rolled back create keeps no key. A
//!   key older than the window is replaced, and every expired key is purged on the way.
//!
//! The hash covers the server name, host, game, shared profile, privacy and EULA flags. The
//! passwords are not part of it: they are sealed before the hooks run and never read back.

use std::fmt::Write as _;

use axum::http::StatusCode;
use gw_db::repo::game_servers::GameServerRow;
use gw_db::repo::idempotency_keys::{IdempotencyRepo, IdempotencyRow, SqlIdempotencyRepo};
use gw_db::{DbError, Tx};
use sha2::{Digest, Sha256};
use time::Duration;

use super::create::{
    CreateContext, CreateEffect, CreateGuard, CreateRequest, GuardOutcome, HookError, HookFuture,
    ORDER_IDEMPOTENCY_RECORD, ORDER_IDEMPOTENCY_REPLAY, Replay,
};
use crate::auth::{now, timestamp};
use crate::error::ApiError;

/// How long a key is remembered.
pub const WINDOW: Duration = Duration::minutes(10);
/// Error code of a key reused with another request.
pub const KEY_REUSED: &str = "idempotency_key_reused";

/// Hash of the parts of `request` that decide what a create does.
pub fn request_hash(request: &CreateRequest) -> String {
    let mut hasher = Sha256::new();
    let limit = |value: Option<i64>| value.map_or_else(String::new, |v| v.to_string());
    let mut add = |part: &str| {
        hasher.update(part.len().to_le_bytes());
        hasher.update(part.as_bytes());
    };
    for part in [
        request.name.as_str(),
        request.host_id.as_str(),
        request.game_id.as_str(),
        request.shared_profile_id.as_deref().unwrap_or(""),
        if request.is_private { "1" } else { "0" },
        if request.eula_accepted { "1" } else { "0" },
        limit(request.limits.max_players).as_str(),
        limit(request.limits.memory_min_mb).as_str(),
        limit(request.limits.memory_max_mb).as_str(),
    ] {
        add(part);
    }
    for (name, value) in &request.variables {
        add(name);
        add(value);
    }
    hasher.finalize().iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn not_before() -> String {
    timestamp(now() - WINDOW)
}

/// The key of a request that sent one and has an account to attach it to.
fn key_of(ctx: &CreateContext) -> Option<(&str, &str)> {
    Some((ctx.actor_id()?, ctx.idempotency_key.as_deref()?))
}

/// Answers a repeated create with the first result.
#[derive(Debug, Clone, Default)]
pub struct IdempotencyReplay {
    repo: SqlIdempotencyRepo,
}

impl IdempotencyReplay {
    /// The guard.
    pub fn new() -> Self {
        Self::default()
    }
}

impl CreateGuard for IdempotencyReplay {
    fn order(&self) -> u32 {
        ORDER_IDEMPOTENCY_REPLAY
    }

    fn name(&self) -> &'static str {
        "idempotency_replay"
    }

    fn check<'a>(&'a self, tx: &'a mut Tx, ctx: &'a CreateContext) -> HookFuture<'a, GuardOutcome> {
        Box::pin(async move {
            let Some((actor, key)) = key_of(ctx) else {
                return Ok(GuardOutcome::Proceed);
            };
            let Some(found) = self.repo.find_in(tx, actor, key, &not_before()).await? else {
                return Ok(GuardOutcome::Proceed);
            };
            if found.request_hash != request_hash(&ctx.request) {
                return Err(HookError::Reject(ApiError::Coded {
                    status: StatusCode::UNPROCESSABLE_ENTITY,
                    code: KEY_REUSED,
                    message: "the Idempotency-Key was used with a different request".into(),
                }));
            }
            Ok(GuardOutcome::Replay(Replay {
                server_id: found.server_id,
                activity_id: found.activity_id,
            }))
        })
    }
}

/// Stores the key of a create that went through.
#[derive(Debug, Clone, Default)]
pub struct IdempotencyRecord {
    repo: SqlIdempotencyRepo,
}

impl IdempotencyRecord {
    /// The effect.
    pub fn new() -> Self {
        Self::default()
    }
}

impl CreateEffect for IdempotencyRecord {
    fn order(&self) -> u32 {
        ORDER_IDEMPOTENCY_RECORD
    }

    fn name(&self) -> &'static str {
        "idempotency_record"
    }

    fn apply<'a>(
        &'a self,
        tx: &'a mut Tx,
        ctx: &'a CreateContext,
        server: &'a GameServerRow,
    ) -> HookFuture<'a, ()> {
        Box::pin(async move {
            let Some((actor, key)) = key_of(ctx) else {
                return Ok(());
            };
            self.repo.purge_before_in(tx, &not_before()).await?;
            let row = IdempotencyRow {
                actor_id: actor.to_owned(),
                key: key.to_owned(),
                request_hash: request_hash(&ctx.request),
                server_id: server.id.clone(),
                activity_id: ctx.activity_id.clone(),
                created_at: timestamp(now()),
            };
            match self.repo.insert_in(tx, &row).await {
                Ok(()) => Ok(()),
                // A concurrent create with the same key won; this one rolls back and the
                // client's retry replays the winner.
                Err(DbError::Conflict) => Err(HookError::Reject(ApiError::Coded {
                    status: StatusCode::CONFLICT,
                    code: "idempotency_key_in_use",
                    message: "another request with this Idempotency-Key is still running; retry"
                        .into(),
                })),
                Err(other) => Err(other.into()),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(name: &str) -> CreateRequest {
        CreateRequest {
            name: name.into(),
            host_id: "h".into(),
            game_id: "g".into(),
            shared_profile_id: None,
            is_private: false,
            eula_accepted: false,
            limits: crate::servers::limits::ServerLimits::default(),
            variables: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn hash_follows_every_field() {
        let base = request("a");
        assert_eq!(request_hash(&base), request_hash(&request("a")));
        assert_ne!(request_hash(&base), request_hash(&request("b")));
        let mut other = request("a");
        other.eula_accepted = true;
        assert_ne!(request_hash(&base), request_hash(&other));
        other = request("a");
        other.shared_profile_id = Some("p".into());
        assert_ne!(request_hash(&base), request_hash(&other));
        other = request("a");
        other.variables.insert("map".into(), "Island".into());
        assert_ne!(request_hash(&base), request_hash(&other));
    }
}
