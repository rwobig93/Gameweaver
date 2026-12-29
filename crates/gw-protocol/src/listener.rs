//! The Woven listener's HTTP surface and session close codes: the enrollment and renewal
//! bodies with their paths and error codes, the paths of the install scripts and the session
//! WebSocket, and the WebSocket close codes the server sends. The server and Woven both build
//! on these, so the two sides cannot drift apart.

use serde::{Deserialize, Serialize};

/// Path of the enrollment route; no client certificate.
pub const ENROLL_PATH: &str = "/woven/v1/enroll";
/// Path of the Linux install script; no client certificate and no token.
pub const INSTALL_SH_PATH: &str = "/woven/v1/install/script/install.sh";
/// Path of the Windows install script; no client certificate and no token.
pub const INSTALL_PS1_PATH: &str = "/woven/v1/install/script/install.ps1";
/// Path of the renewal route; needs the current client certificate.
pub const RENEW_PATH: &str = "/woven/v1/renew";
/// Path of the session WebSocket; needs the current client certificate.
pub const WS_PATH: &str = "/woven/v1/ws";
/// Error code of a renewal before two thirds of the certificate's validity have passed.
pub const RENEWAL_NOT_DUE: &str = "renewal_not_due";

/// Body of `POST /woven/v1/enroll`.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollRequest {
    /// The one-time enrollment token.
    pub token: String,
    /// PEM CSR over a key generated on the host (ECDSA P-256 or Ed25519).
    pub csr_pem: String,
    /// The host's name; used as the host name unless the token has a label.
    pub hostname: String,
    /// Operating system, such as `linux` or `windows`.
    pub os: String,
    /// CPU architecture, such as `x86_64` or `aarch64`.
    pub arch: String,
    /// Woven version.
    pub woven_version: String,
}

impl std::fmt::Debug for EnrollRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrollRequest")
            .field("hostname", &self.hostname)
            .field("os", &self.os)
            .field("arch", &self.arch)
            .field("woven_version", &self.woven_version)
            .finish_non_exhaustive()
    }
}

/// Answer of `POST /woven/v1/enroll`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EnrollResponse {
    /// The new host's id, also the common name of its certificate.
    pub host_id: String,
    /// The client certificate, PEM.
    pub cert_pem: String,
    /// Every trusted CA certificate, PEM; Woven trusts only these for the server.
    pub ca_bundle_pem: String,
}

/// Body of `POST /woven/v1/renew`.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RenewRequest {
    /// PEM CSR over a new key.
    pub csr_pem: String,
}

impl std::fmt::Debug for RenewRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RenewRequest([redacted])")
    }
}

/// Answer of `POST /woven/v1/renew`.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RenewResponse {
    /// The new client certificate, PEM.
    pub cert_pem: String,
    /// Every trusted CA certificate, PEM.
    pub ca_bundle_pem: String,
}

/// WebSocket close codes the server sends to Woven.
pub mod close_code {
    /// Normal closure: the session was replaced or ended by the server.
    pub const NORMAL: u16 = 1000;
    /// The server is shutting down; reconnect later.
    pub const GOING_AWAY: u16 = 1001;
    /// Woven broke the protocol, a limit or its admission; see the reason text.
    pub const POLICY: u16 = 1008;
    /// The server could not keep up; reconnect with backoff.
    pub const TRY_AGAIN_LATER: u16 = 1013;
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn debug_output_never_shows_the_token_or_csr() {
        let request = EnrollRequest {
            token: "a".repeat(64),
            csr_pem: "csr-body".into(),
            hostname: "box".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            woven_version: "0.1.0".into(),
        };
        let text = format!("{request:?}");
        assert!(
            !text.contains(&"a".repeat(64)) && !text.contains("csr-body"),
            "{text}"
        );
        let renew = RenewRequest {
            csr_pem: "csr-body".into(),
        };
        assert!(!format!("{renew:?}").contains("csr-body"));
    }

    #[test]
    fn unknown_request_fields_are_refused() {
        let body = r#"{"csr_pem":"x","extra":1}"#;
        assert!(serde_json::from_str::<RenewRequest>(body).is_err());
    }
}
