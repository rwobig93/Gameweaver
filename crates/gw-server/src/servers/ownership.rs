//! Ownership transfer of a game server: the owner grant, the owner column and the cost move
//! in one transaction, so a failed transfer changes none of them. Cached grants are dropped
//! and the audit events recorded after the commit.

use std::net::IpAddr;
use std::sync::Arc;

use gw_db::repo::game_servers::GameServerRow;

use super::ServerService;
use super::service::scope_of;
use crate::app::AppState;
use crate::currency::{Currency, LedgerError, policy};
use crate::error::ApiError;
use crate::rbac::Authz;
use crate::rbac::manage::{OwnerTransfer, Rbac, transfer_error};

/// A checked transfer of one server.
pub struct ServerTransfer<'a> {
    rbac: Rbac<'a>,
    authz: &'a Authz,
    service: Arc<ServerService>,
    currency: Currency,
    server: GameServerRow,
    owner: OwnerTransfer,
    ip: IpAddr,
}

impl<'a> ServerTransfer<'a> {
    /// Check that the actor may give `server` to `new_owner`. Nothing changes yet.
    pub async fn check(
        state: &'a AppState,
        authz: &'a Authz,
        server: GameServerRow,
        new_owner: &str,
        ip: IpAddr,
    ) -> Result<Self, ApiError> {
        let rbac = Rbac::new(state)?;
        let owner = rbac
            .check_transfer(authz, &scope_of(&server), new_owner, ip)
            .await?;
        Ok(Self {
            rbac,
            authz,
            service: Arc::clone(state.servers()?),
            currency: Currency::of(state)?,
            server,
            owner,
            ip,
        })
    }

    /// Transfer the server; `false` when the account already owns it. 402 when the new owner
    /// cannot pay the cost that moves along, 409 when the owner changed since
    /// [`Self::check`]; nothing changes then.
    ///
    /// The owner grant and the owner column can name different accounts, for example after a
    /// transfer of an earlier version broke off. When the grant names the account already, only
    /// the column is corrected: the cost went along with the grant or was not to move.
    pub async fn commit(self) -> Result<bool, ApiError> {
        let config = self.currency.config();
        let name = config.name.clone();
        let (service, currency, owner, server_id, actor) = (
            Arc::clone(&self.service),
            self.currency.clone(),
            self.owner.clone(),
            self.server.id.clone(),
            self.authz.account_id().map(str::to_owned),
        );
        let transferred = self
            .currency
            .ledger()
            .transaction(move |tx| {
                Box::pin(async move {
                    service.lock_owner_in(tx, &server_id).await?;
                    let granted = owner.apply_in(tx).await?;
                    let moved = if granted {
                        currency
                            .move_cost_in(
                                tx,
                                &config,
                                &server_id,
                                owner.new_owner(),
                                actor.as_deref(),
                            )
                            .await?
                    } else {
                        None
                    };
                    let recorded = service
                        .record_owner_in(tx, &server_id, owner.new_owner())
                        .await?;
                    Ok((granted || recorded).then_some(moved))
                })
            })
            .await
            .map_err(|error| match error {
                LedgerError::Db(error) => transfer_error(error),
                other => policy::api_error(other, &name),
            })?;
        let Some(moved) = transferred else {
            return Ok(false);
        };
        self.rbac
            .owner_transferred(self.authz, &self.owner, self.ip);
        if let Some(moved) = moved {
            self.currency
                .cost_moved(self.authz, &self.server, &moved, self.ip);
        }
        Ok(true)
    }
}
