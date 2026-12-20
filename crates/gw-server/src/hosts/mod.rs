//! Who may put servers on a host and how many fit.
//!
//! - [`allotment`] holds the editable limits of a host: visibility, server limits and
//!   resource reserves, and the setting for the visibility of new hosts.
//! - [`offline`] tells a host's owner and the accounts watching it when the host goes offline.
//! - [`availability`] decides whether a server fits on a host now, for the create wizard
//!   and, inside the create transaction, for the create itself.

pub mod allotment;
pub mod availability;
pub mod offline;

use std::sync::Arc;

use anyhow::Context;

use crate::app::AppState;
use crate::servers::create::CreateHooks;

/// Register the availability guard; called once by the create hook list.
pub fn register_create_hooks(hooks: &mut CreateHooks, state: &AppState) -> anyhow::Result<()> {
    let db = state.db.clone().context("no database is attached")?;
    hooks.guard(Arc::new(availability::HostAvailability::new(
        db,
        state.woven.clone(),
    )));
    Ok(())
}
