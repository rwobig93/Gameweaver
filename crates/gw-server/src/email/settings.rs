//! The SMTP settings. They are runtime settings, so an administrator changes them in the UI
//! and an operator can force them with `GW_SETTING__SMTP__<NAME>` variables, which lets a
//! container install provide mail without ever opening the settings page.

use serde_json::json;

use crate::settings::{SettingDef, SettingKind, SettingsRegistry};

/// The group of every SMTP setting.
pub const GROUP: &str = "smtp";
/// The prefix of every SMTP setting key.
pub const PREFIX: &str = "smtp.";

/// Server host name or address.
pub const HOST: &str = "smtp.host";
/// Server port.
pub const PORT: &str = "smtp.port";
/// How the connection is secured.
pub const TLS_MODE: &str = "smtp.tls_mode";
/// Account name for authentication; empty for a relay that needs none.
pub const USERNAME: &str = "smtp.username";
/// Password of the account; sealed at rest.
pub const PASSWORD: &str = "smtp.password";
/// Sender address.
pub const FROM_ADDRESS: &str = "smtp.from_address";
/// Sender display name.
pub const FROM_NAME: &str = "smtp.from_name";
/// Time allowed for one connection step and for one message.
pub const TIMEOUT_SECS: &str = "smtp.timeout_secs";
/// Most messages the server sends per minute.
pub const MAX_PER_MINUTE: &str = "smtp.max_per_minute";
/// CA certificate (PEM) of a relay with a private or self-signed certificate, trusted for SMTP
/// in addition to the bundled public roots.
pub const CA_CERTIFICATE: &str = "smtp.ca_certificate";
/// Accept any certificate from the relay without verifying it.
pub const TRUST_ALL_CERTIFICATES: &str = "smtp.trust_all_certificates";

/// Longest PEM text accepted for [`CA_CERTIFICATE`], in characters.
pub const MAX_CA_CHARS: usize = 64 * 1024;
/// Most certificates in [`CA_CERTIFICATE`].
const MAX_CA_CERTIFICATES: usize = 10;

/// How the SMTP connection is secured.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    /// TLS from the first byte, usually port 465.
    Implicit,
    /// A plain connection that must upgrade with STARTTLS, usually port 587; the session
    /// fails when the server does not offer it.
    Starttls,
    /// No encryption at all, for a relay on a trusted network. Credentials and mail travel
    /// in the clear.
    InsecurePlain,
}

impl TlsMode {
    /// The setting value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Implicit => "implicit",
            Self::Starttls => "starttls",
            Self::InsecurePlain => "insecure_plain",
        }
    }

    /// Read a setting value.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "implicit" => Some(Self::Implicit),
            "starttls" => Some(Self::Starttls),
            "insecure_plain" => Some(Self::InsecurePlain),
            _ => None,
        }
    }
}

/// Letters, digits, dots, hyphens and colons (IPv6) with brackets: a host name or address.
fn host(value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Ok(());
    }
    let allowed = |c: char| c.is_ascii_alphanumeric() || ".-:[]%_".contains(c);
    if value.chars().all(allowed) {
        Ok(())
    } else {
        Err("must be a host name or address".to_owned())
    }
}

/// An address of the form `local@domain` without spaces, angle brackets or quotes.
pub fn address(value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Ok(());
    }
    value
        .parse::<lettre::Address>()
        .map(|_| ())
        .map_err(|_| "must be an email address such as gameweaver@example.com".to_owned())
}

/// A display name that cannot break a header.
fn display_name(value: &str) -> Result<(), String> {
    if value.contains(['<', '>', '"', '\\']) {
        Err("must not contain < > \" or \\".to_owned())
    } else {
        Ok(())
    }
}

/// The certificates of a PEM text that holds nothing but `CERTIFICATE` blocks. A private key
/// or any other block is refused, so a key pasted by mistake is never stored.
pub fn parse_ca_certificates(
    value: &str,
) -> Result<Vec<rustls::pki_types::CertificateDer<'static>>, String> {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;

    for line in value.lines() {
        if let Some(label) = line.trim().strip_prefix("-----BEGIN ")
            && label != "CERTIFICATE-----"
        {
            return Err(
                "must hold only CERTIFICATE blocks; remove private keys and other items".to_owned(),
            );
        }
    }
    let certs = CertificateDer::pem_slice_iter(value.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "is not valid PEM".to_owned())?;
    if certs.is_empty() {
        return Err(
            "must hold at least one PEM certificate (-----BEGIN CERTIFICATE-----)".to_owned(),
        );
    }
    if certs.len() > MAX_CA_CERTIFICATES {
        return Err(format!(
            "must hold at most {MAX_CA_CERTIFICATES} certificates"
        ));
    }
    let mut store = rustls::RootCertStore::empty();
    for cert in &certs {
        store
            .add(cert.clone())
            .map_err(|_| "holds a certificate that cannot be used as a CA".to_owned())?;
    }
    Ok(certs)
}

/// An empty value (no extra CA) or PEM text of CA certificates.
fn ca_certificate(value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Ok(());
    }
    parse_ca_certificates(value).map(|_| ())
}

fn text(max_len: usize, check: Option<crate::settings::StringCheck>) -> SettingKind {
    SettingKind::String { max_len, check }
}

/// Add the SMTP settings.
pub fn register(registry: &mut SettingsRegistry) {
    // Only Admins change them: a changed host or sender would redirect password reset mail.
    let defs = [
        SettingDef::new(
            HOST,
            text(253, Some(host)),
            json!(""),
            "SMTP server host name or address",
        ),
        SettingDef::new(
            PORT,
            SettingKind::Int { min: 1, max: 65535 },
            json!(587),
            "SMTP server port (465 for implicit TLS, 587 for STARTTLS)",
        ),
        SettingDef::new(
            TLS_MODE,
            SettingKind::Enum {
                values: &["implicit", "starttls", "insecure_plain"],
            },
            json!("starttls"),
            "How the connection is secured: implicit TLS, STARTTLS (required) or insecure_plain for a trusted LAN relay",
        ),
        SettingDef::new(
            USERNAME,
            text(255, None),
            json!(""),
            "SMTP account name; leave empty when the server needs no sign-in",
        ),
        SettingDef::new(
            PASSWORD,
            text(512, None),
            json!(""),
            "SMTP account password",
        )
        .sensitive(),
        SettingDef::new(
            FROM_ADDRESS,
            text(254, Some(address)),
            json!(""),
            "Address the emails are sent from",
        ),
        SettingDef::new(
            FROM_NAME,
            text(100, Some(display_name)),
            json!("Gameweaver"),
            "Name shown as the sender of the emails",
        ),
        SettingDef::new(
            TIMEOUT_SECS,
            SettingKind::Duration {
                min_secs: 1,
                max_secs: 120,
            },
            json!(15),
            "Seconds the server may take to answer before an SMTP step fails",
        ),
        SettingDef::new(
            MAX_PER_MINUTE,
            SettingKind::Int { min: 1, max: 600 },
            json!(30),
            "Most emails sent per minute; the rest wait in the queue",
        ),
        SettingDef::new(
            CA_CERTIFICATE,
            SettingKind::Text {
                max_len: MAX_CA_CHARS,
                check: Some(ca_certificate),
            },
            json!(""),
            "CA certificate (PEM) of an SMTP relay with a private or self-signed certificate; trusted for SMTP only, in addition to the public roots. Safer than trusting all certificates",
        ),
        SettingDef::boolean(
            TRUST_ALL_CERTIFICATES,
            false,
            "Trust all certificates: the relay's certificate and host name are not verified at all, so the connection is encrypted but the relay is not authenticated and anyone on the path can impersonate it. Paste the relay's CA certificate instead where possible. Applies to implicit TLS and STARTTLS only",
        ),
    ];
    for def in defs {
        registry.add(def.admin_only());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smtp_definitions_are_valid_and_the_password_is_sensitive() {
        let mut registry = SettingsRegistry::new();
        register(&mut registry);
        let registry = registry.build().expect("valid definitions");
        for def in registry.iter() {
            assert_eq!(def.group(), GROUP, "{}", def.key);
            assert!(def.admin_only, "{}", def.key);
            assert_eq!(def.sensitive, def.key == PASSWORD, "{}", def.key);
        }
        assert_eq!(registry.iter().count(), 11);
    }

    #[test]
    fn hosts_and_addresses_are_checked() {
        assert!(host("smtp.example.com").is_ok());
        assert!(host("[::1]").is_ok());
        assert!(host("evil host").is_err());
        assert!(host("a/b").is_err());
        assert!(address("ops@example.com").is_ok());
        assert!(address("").is_ok());
        assert!(address("ops").is_err());
        assert!(address("a b@example.com").is_err());
    }

    #[test]
    fn tls_modes_round_trip() {
        for mode in [TlsMode::Implicit, TlsMode::Starttls, TlsMode::InsecurePlain] {
            assert_eq!(TlsMode::parse(mode.as_str()), Some(mode));
        }
        assert_eq!(TlsMode::parse("none"), None);
    }
}
