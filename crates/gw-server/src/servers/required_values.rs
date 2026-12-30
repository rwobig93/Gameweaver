//! Values a server has to have before its game may start, and the passwords Gameweaver makes up
//! for them.
//!
//! The game default says which ones ([`gw_gamedef::ValueSpec`]). A new server gets a random
//! password for every one marked `generate` that its creator does not set. That happens at the
//! creation only: when an update of the game default asks for a password that an existing server
//! lacks, the server keeps running, and its next start is refused until somebody sets one or
//! asks for a generated one. A password that appears by itself would lock out the people who
//! play there, or give the server an admin password nobody knows about.
//!
//! Generated passwords are sealed like every other one. They can be shown again to those who
//! may change them; a password that a person typed is never shown.

use std::net::IpAddr;

use axum::http::StatusCode;
use gw_db::repo::game_servers::{DESIRED_RUNNING, GameServerRepo, GameServerRow, SecretColumn};
use gw_gamedef::{Definition, Placeholder, ValueSpec};
use secrecy::SecretString;

use super::config::ConfigBuilder;
use super::service::{PasswordKind, ServerAction, ServerService, coded, scope_of};
use crate::audit::AuditEvent;
use crate::error::ApiError;
use crate::rbac::manage::audit_actor;
use crate::rbac::{Authz, Verb};

/// Error code of a start without a value the game needs.
pub const VALUE_REQUIRED: &str = "value_required";
/// Error code of a password that cannot be shown.
pub const PASSWORD_NOT_SHOWN: &str = "password_not_shown";

/// The field of the API that holds `value`.
pub const fn field_of(value: Placeholder) -> &'static str {
    match value {
        Placeholder::MemoryMin => "memory_min_mb",
        Placeholder::MemoryMax => "memory_max_mb",
        other => other.name(),
    }
}

const fn label_of(value: Placeholder) -> &'static str {
    match value {
        Placeholder::Password => "a join password",
        Placeholder::AdminPassword => "an admin password",
        Placeholder::RconPassword => "an RCON password",
        Placeholder::GameToken => "a game token",
        Placeholder::MaxPlayers => "a player limit",
        Placeholder::MemoryMin => "a minimum memory",
        Placeholder::MemoryMax => "a maximum memory",
        other => other.name(),
    }
}

impl PasswordKind {
    /// Every kind.
    pub const ALL: [Self; 4] = [
        Self::Password,
        Self::AdminPassword,
        Self::RconPassword,
        Self::GameToken,
    ];

    /// The placeholder the password fills.
    pub const fn placeholder(self) -> Placeholder {
        match self {
            Self::Password => Placeholder::Password,
            Self::AdminPassword => Placeholder::AdminPassword,
            Self::RconPassword => Placeholder::RconPassword,
            Self::GameToken => Placeholder::GameToken,
        }
    }

    /// The kind stored in `column`.
    pub const fn of_column(column: SecretColumn) -> Self {
        match column {
            SecretColumn::Password => Self::Password,
            SecretColumn::AdminPassword => Self::AdminPassword,
            SecretColumn::RconPassword => Self::RconPassword,
            SecretColumn::GameToken => Self::GameToken,
        }
    }
}

fn is_set(row: &GameServerRow, value: Placeholder) -> bool {
    match value {
        Placeholder::MaxPlayers => row.max_players.is_some(),
        Placeholder::MemoryMin => row.memory_min_mb.is_some(),
        Placeholder::MemoryMax => row.memory_max_mb.is_some(),
        _ => PasswordKind::ALL
            .into_iter()
            .find(|kind| kind.placeholder() == value)
            .is_none_or(|kind| kind.current(row).is_some()),
    }
}

/// The values the game of `definition` needs and `row` lacks.
pub fn missing(row: &GameServerRow, definition: &Definition) -> Vec<Placeholder> {
    definition
        .required_values()
        .filter(|value| !is_set(row, *value))
        .collect()
}

/// What a game needs of the values of one server.
#[derive(Debug, Default)]
pub struct ValueNeeds {
    /// The values the server lacks.
    pub missing: Vec<Placeholder>,
    /// The values the definition has something to say about, and the token when the game takes
    /// one.
    pub told: Vec<(Placeholder, ValueSpec)>,
}

/// See [`ValueNeeds::told`].
pub fn told(definition: &Definition) -> Vec<(Placeholder, ValueSpec)> {
    let mut values = definition.values.clone();
    values.entry(Placeholder::GameToken).or_default();
    values
        .into_iter()
        .filter(|(value, _)| definition.uses(*value))
        .collect()
}

/// Whether the game does not start without the password `kind`.
pub(super) fn needs(definition: &Definition, kind: PasswordKind) -> bool {
    definition
        .required_values()
        .any(|value| value == kind.placeholder())
}

fn refusal(missing: &[Placeholder]) -> ApiError {
    let names: Vec<&str> = missing.iter().copied().map(label_of).collect();
    let generate = if missing.iter().any(|value| value.is_password()) {
        " or have a password generated there"
    } else {
        ""
    };
    coded(
        StatusCode::CONFLICT,
        VALUE_REQUIRED,
        format!(
            "the game does not start without {}; set it in the configuration of the server{generate}",
            names.join(" and ")
        ),
    )
}

impl ServerService {
    /// What the game of `row` needs of its values. A game without a default profile needs
    /// nothing.
    pub async fn value_needs(&self, row: &GameServerRow) -> Result<ValueNeeds, ApiError> {
        match self.effective_config(row).await {
            Ok(effective) => {
                let definition = effective.resolved.to_definition();
                Ok(ValueNeeds {
                    missing: missing(row, &definition),
                    told: told(&definition),
                })
            }
            Err(ApiError::Coded { .. }) => Ok(ValueNeeds::default()),
            Err(error) => Err(error),
        }
    }

    /// Refuses `action` when it starts the game of `row` and a value the game needs is missing.
    /// An update of a running server ends with a start as well, so it does not even stop it.
    pub(super) async fn check_required_values(
        &self,
        row: &GameServerRow,
        action: ServerAction,
    ) -> Result<(), ApiError> {
        let starts = match action {
            ServerAction::Start | ServerAction::Restart => true,
            ServerAction::Update { .. } => row.desired_state == DESIRED_RUNNING,
            _ => false,
        };
        if !starts {
            return Ok(());
        }
        let missing = self.value_needs(row).await?.missing;
        if missing.is_empty() {
            Ok(())
        } else {
            Err(refusal(&missing))
        }
    }

    /// The passwords of `row` that Gameweaver made up.
    pub async fn generated_passwords(
        &self,
        row: &GameServerRow,
    ) -> Result<Vec<PasswordKind>, ApiError> {
        let columns = self
            .repo()
            .generated_secrets(&row.id)
            .await
            .map_err(ApiError::internal)?;
        Ok(columns.into_iter().map(PasswordKind::of_column).collect())
    }

    /// Open the password `kind` of `row` for somebody who may change it. Only one that
    /// Gameweaver made up is shown.
    pub async fn reveal_password(
        &self,
        authz: &Authz,
        row: &GameServerRow,
        kind: PasswordKind,
        ip: IpAddr,
    ) -> Result<SecretString, ApiError> {
        authz.authorize(Verb::ServerEdit, Some(&scope_of(row)))?;
        if !self.generated_passwords(row).await?.contains(&kind) {
            return Err(coded(
                StatusCode::CONFLICT,
                PASSWORD_NOT_SHOWN,
                "only a password that Gameweaver generated can be shown; set a new one if this \
                 one is lost",
            ));
        }
        let value = ConfigBuilder::new(std::sync::Arc::clone(&self.secrets), 0)
            .password(row, kind)
            .await?;
        self.auth.audit(
            AuditEvent::new("server.secret.reveal", audit_actor(authz))
                .target("server", &row.id)
                .ip(ip)
                .summary(format!(
                    "showed the generated {} of server {}",
                    kind.as_str(),
                    crate::audit::summary::label(&row.name)
                )),
        );
        Ok(value)
    }
}
