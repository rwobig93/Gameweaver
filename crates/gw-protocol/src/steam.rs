//! What Woven needs to install a Steam game server: the app, the branch and the Steam login.
//!
//! The server never puts Steam credentials in a queued command. While Woven runs a
//! `server_install` or `server_update`, it asks the Woven listener for the command's Steam
//! source (`POST /woven/v1/steam/source`); the server checks that the host holds that command
//! and that the server's owner still owns the Steam account, and only then opens the
//! password. A game that is not installed through Steam answers 404 with [`NOT_STEAM`].
//!
//! Usernames, passwords and branch names end up in a `SteamCMD` runscript, one command per
//! line, so the checks here refuse anything that could end a line or a quoted argument.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::command::Sensitive;
use crate::limits::{self, Validate, ValidationError, ValidationResult};

/// Path of the Steam source route on the Woven listener; needs the current client certificate.
pub const STEAM_SOURCE_PATH: &str = "/woven/v1/steam/source";
/// Error code of the Steam source route when the command's game is not a Steam game.
pub const NOT_STEAM: &str = "not_steam";
/// Error code when the server's owner no longer owns the selected Steam account.
pub const STEAM_ACCOUNT_FORBIDDEN: &str = "steam_account_forbidden";
/// Longest Steam account name.
pub const MAX_USERNAME: usize = 64;
/// Longest Steam password accepted.
pub const MAX_PASSWORD: usize = 128;
/// Longest branch (beta) name.
pub const MAX_BRANCH: usize = 64;
/// Largest serialized game definition carried with a source.
pub const MAX_DEFINITION_BYTES: usize = limits::MAX_DEFINITION_BYTES;

/// Body of `POST /woven/v1/steam/source`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteamSourceRequest {
    /// The `server_install` or `server_update` command Woven is running.
    pub command_id: Uuid,
}

/// How Steam Guard protects an account.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardMode {
    /// No Steam Guard, or the login is cached.
    #[default]
    None,
    /// Codes arrive by email.
    Email,
    /// Codes come from the Steam mobile authenticator.
    Mobile,
}

impl GuardMode {
    /// The stored and wire name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Email => "email",
            Self::Mobile => "mobile",
        }
    }

    /// Parses a stored name.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "none" => Some(Self::None),
            "email" => Some(Self::Email),
            "mobile" => Some(Self::Mobile),
            _ => None,
        }
    }
}

/// The Steam login an install uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SteamLogin {
    /// `login anonymous`; enough for most dedicated servers.
    Anonymous,
    /// A Steam account the server's owner stored.
    Account {
        /// The Steam account's id on the server; names its `SteamCMD` home on the host.
        account_id: Uuid,
        /// Steam account name.
        username: String,
        /// Password; only ever written into the runscript.
        password: Sensitive<String>,
        /// How Steam Guard codes arrive, for the prompt the user sees.
        #[serde(default)]
        guard_mode: GuardMode,
    },
}

impl SteamLogin {
    /// Name of the login's `SteamCMD` home: the account id, or `anonymous`.
    pub fn home_name(&self) -> String {
        match self {
            Self::Anonymous => "anonymous".to_owned(),
            Self::Account { account_id, .. } => account_id.as_hyphenated().to_string(),
        }
    }
}

/// Answer of `POST /woven/v1/steam/source`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteamSource {
    /// The Steam app to install (the dedicated server's app id).
    pub app_id: u32,
    /// The login to use.
    pub login: SteamLogin,
    /// Beta branch, when not the public one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The game's default definition, stored with a new server on the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition: Option<serde_json::Value>,
    /// Expected install size in bytes, when known; the disk check uses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_estimate_bytes: Option<u64>,
}

/// Checks a Steam account name: 1 to 64 letters, digits or underscores.
pub fn check_username(value: &str) -> ValidationResult {
    if value.is_empty() || value.len() > MAX_USERNAME {
        return Err(ValidationError::new(
            "username",
            "must be 1 to 64 characters",
        ));
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(ValidationError::new(
            "username",
            "only letters, digits and underscores",
        ));
    }
    if value.eq_ignore_ascii_case("anonymous") {
        return Err(ValidationError::new(
            "username",
            "anonymous logins need no account",
        ));
    }
    Ok(())
}

/// Checks a Steam password: 1 to 128 characters, no control characters and no double quote,
/// which would end the quoted runscript argument.
pub fn check_password(value: &str) -> ValidationResult {
    if value.is_empty() || value.chars().count() > MAX_PASSWORD {
        return Err(ValidationError::new(
            "password",
            "must be 1 to 128 characters",
        ));
    }
    if value.chars().any(|c| c.is_control() || c == '"') {
        return Err(ValidationError::new(
            "password",
            "control characters and double quotes are not supported",
        ));
    }
    Ok(())
}

/// Checks a branch name: 1 to 64 letters, digits, dots, dashes or underscores.
pub fn check_branch(value: &str) -> ValidationResult {
    if value.is_empty()
        || value.len() > MAX_BRANCH
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err(ValidationError::new(
            "branch",
            "1 to 64 letters, digits, dots, dashes or underscores",
        ));
    }
    Ok(())
}

impl Validate for SteamSource {
    fn validate(&self) -> ValidationResult {
        if self.app_id == 0 {
            return Err(ValidationError::new("app_id", "must not be zero"));
        }
        if let SteamLogin::Account {
            username, password, ..
        } = &self.login
        {
            check_username(username)?;
            check_password(password.expose())?;
        }
        if let Some(branch) = &self.branch {
            check_branch(branch)?;
        }
        if let Some(definition) = &self.definition {
            if !definition.is_object() {
                return Err(ValidationError::new("definition", "not a JSON object"));
            }
            let len = serde_json::to_vec(definition).map_or(usize::MAX, |b| b.len());
            limits::count("definition", len, MAX_DEFINITION_BYTES)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn runscript_breaking_values_are_refused() {
        assert!(check_username("gw_steam_01").is_ok());
        for bad in ["", "has space", "new\nline", "quote\"", "anonymous", "ü"] {
            assert!(check_username(bad).is_err(), "{bad:?}");
        }
        assert!(check_password("with spaces and $ymbols").is_ok());
        for bad in ["", "a\"b", "a\nb", "a\rb", "tab\there"] {
            assert!(check_password(bad).is_err(), "{bad:?}");
        }
        assert!(check_password(&"p".repeat(MAX_PASSWORD + 1)).is_err());
        assert!(check_branch("public-beta_2.1").is_ok());
        for bad in ["", "two words", "-beta x", "a;b"] {
            assert!(check_branch(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn sources_round_trip_and_never_print_the_password() {
        let source = SteamSource {
            app_id: 896_660,
            login: SteamLogin::Account {
                account_id: Uuid::nil(),
                username: "builder".to_owned(),
                password: Sensitive::new("test-placeholder".to_owned()),
                guard_mode: GuardMode::Mobile,
            },
            branch: None,
            definition: Some(serde_json::json!({"schema_version": 1})),
            size_estimate_bytes: Some(1024),
        };
        source.validate().unwrap();
        let json = serde_json::to_string(&source).unwrap();
        let back: SteamSource = serde_json::from_str(&json).unwrap();
        assert_eq!(back, source);
        assert!(!format!("{source:?}").contains("test-placeholder"));
        assert_eq!(source.login.home_name(), Uuid::nil().to_string());
        assert_eq!(SteamLogin::Anonymous.home_name(), "anonymous");
        let anonymous: SteamSource =
            serde_json::from_str(r#"{"app_id":1,"login":{"type":"anonymous"}}"#).unwrap();
        assert_eq!(anonymous.login, SteamLogin::Anonymous);
        assert!(
            serde_json::from_str::<SteamSource>(r#"{"app_id":1,"login":{"type":"x"}}"#).is_err()
        );
    }
}
