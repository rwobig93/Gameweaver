//! Discord: OAuth 2.0 authorization code with PKCE, and the `/users/@me` profile.
//!
//! Discord is used as a plain OAuth 2.0 provider: there is no ID token, so a Discord
//! sign-in never counts as a second factor. Identities are linked on the Discord user id;
//! the email address counts as verified only when Discord reports `verified`.

use serde::Deserialize;

use super::{Identity, OidcError};

/// Issuer recorded on links.
pub const ISSUER: &str = "https://discord.com";
/// Browser authorization endpoint.
pub const AUTHORIZE_URL: &str = "https://discord.com/oauth2/authorize";
/// Token endpoint.
pub const TOKEN_URL: &str = "https://discord.com/api/oauth2/token";
/// Profile of the signed-in user.
pub const PROFILE_URL: &str = "https://discord.com/api/users/@me";
/// Scopes for the id, username and email address.
pub const SCOPES: &[&str] = &["identify", "email"];

#[derive(Deserialize)]
struct Profile {
    id: String,
    username: Option<String>,
    global_name: Option<String>,
    email: Option<String>,
    #[serde(default)]
    verified: bool,
}

/// The identity in a `/users/@me` response.
pub fn identity(body: &[u8]) -> Result<Identity, OidcError> {
    let profile: Profile = serde_json::from_slice(body)
        .map_err(|_| OidcError::Rejected("the Discord profile is not valid".into()))?;
    let subject = super::idtoken::clean_subject(&profile.id)?;
    Ok(Identity {
        issuer: ISSUER.to_owned(),
        subject,
        email_verified: profile.verified && profile.email.is_some(),
        email: profile.email,
        display_name: profile.global_name.or_else(|| profile.username.clone()),
        username: profile.username,
        ..Identity::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_map_to_identities() {
        let id = identity(br#"{"id":"80351110224678912","username":"nelly","global_name":"Nelly","email":"nelly@example.com","verified":true}"#).unwrap();
        assert_eq!(id.subject, "80351110224678912");
        assert!(id.email_verified);
        assert_eq!(id.display_name.as_deref(), Some("Nelly"));
        let unverified =
            identity(br#"{"id":"1","email":"a@example.com","verified":false}"#).unwrap();
        assert!(!unverified.email_verified);
        assert!(identity(br#"{"username":"x"}"#).is_err());
    }
}
