//! Spotify: OAuth 2.0 authorization code with PKCE, and the `/v1/me` profile.
//!
//! Spotify is not an OIDC provider: there is no ID token or nonce, and a Spotify
//! sign-in never counts as a second factor. Identities are linked on the Spotify user id.
//! Spotify does not say whether an email address is verified, so it never is here, and an
//! unlinked Spotify identity is never provisioned automatically.

use serde::Deserialize;

use super::{Identity, OidcError};

/// Issuer recorded on links.
pub const ISSUER: &str = "https://accounts.spotify.com";
/// Browser authorization endpoint.
pub const AUTHORIZE_URL: &str = "https://accounts.spotify.com/authorize";
/// Token endpoint.
pub const TOKEN_URL: &str = "https://accounts.spotify.com/api/token";
/// Profile of the signed-in user.
pub const PROFILE_URL: &str = "https://api.spotify.com/v1/me";
/// Scopes for the profile and email address.
pub const SCOPES: &[&str] = &["user-read-private", "user-read-email"];

#[derive(Deserialize)]
struct Profile {
    id: String,
    display_name: Option<String>,
    email: Option<String>,
}

/// The identity in a `/v1/me` response.
pub fn identity(body: &[u8]) -> Result<Identity, OidcError> {
    let profile: Profile = serde_json::from_slice(body)
        .map_err(|_| OidcError::Rejected("the Spotify profile is not valid".into()))?;
    let subject = super::idtoken::clean_subject(&profile.id)?;
    Ok(Identity {
        issuer: ISSUER.to_owned(),
        username: Some(subject.clone()),
        subject,
        email: profile.email,
        email_verified: false,
        display_name: profile.display_name,
        ..Identity::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_map_to_identities_with_unverified_email() {
        let id = identity(br#"{"id":"wizzler","display_name":"Wizzler","email":"w@example.com"}"#)
            .unwrap();
        assert_eq!(id.subject, "wizzler");
        assert!(!id.email_verified);
        assert!(identity(br#"{"id":""}"#).is_err());
    }
}
