//! The SMTP connection: configuration from the settings, the staged check behind the
//! "Validate" button, and sending one message.
//!
//! Errors that leave this module are short, fixed texts or, for a refusal by the server, its
//! reply line. A connection failure never says why (refused, filtered, timed out), so the
//! check cannot be used to map the hosts and ports the server can reach.

use std::collections::BTreeMap;
use std::error::Error as _;
use std::time::Duration;

use lettre::message::{Mailbox, MultiPart};
use lettre::transport::smtp::authentication::Credentials;
use lettre::transport::smtp::client::{Certificate, Tls, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use lettre::{Address, AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use secrecy::{ExposeSecret, SecretString};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use utoipa::ToSchema;

use super::settings::{
    CA_CERTIFICATE, FROM_ADDRESS, FROM_NAME, HOST, PASSWORD, PORT, TIMEOUT_SECS, TLS_MODE,
    TRUST_ALL_CERTIFICATES, TlsMode, USERNAME,
};
use crate::settings::{FromSetting, Settings};

/// Longest reply text kept: replies are shown to administrators and stored with a failed
/// message.
const MAX_LINE: usize = 200;

/// Addresses of a host tried before the connection step fails.
const MAX_ADDRESSES: usize = 4;

/// The step of the check a result belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// The values are complete and well formed.
    Config,
    /// The host name resolves.
    Dns,
    /// A connection opens.
    Connect,
    /// The connection is encrypted as configured and the certificate is accepted.
    Tls,
    /// The server accepts the credentials.
    Auth,
}

/// How a step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StageOutcome {
    /// The step passed.
    Ok,
    /// The step failed; later steps did not run.
    Failed,
    /// The step does not apply to this configuration.
    Skipped,
}

/// The result of one step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct StageResult {
    /// The step.
    pub stage: Stage,
    /// How it ended.
    pub outcome: StageOutcome,
    /// What happened, in words for people.
    pub message: String,
}

impl StageResult {
    fn new(stage: Stage, outcome: StageOutcome, message: impl Into<String>) -> Self {
        Self {
            stage,
            outcome,
            message: message.into(),
        }
    }
}

/// Every step of a check that ran, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct ValidationReport {
    /// The steps, ending with the first that failed.
    pub stages: Vec<StageResult>,
}

impl ValidationReport {
    /// No step failed.
    pub fn passed(&self) -> bool {
        self.stages
            .iter()
            .all(|s| s.outcome != StageOutcome::Failed)
    }

    fn push(&mut self, stage: Stage, outcome: StageOutcome, message: impl Into<String>) {
        self.stages.push(StageResult::new(stage, outcome, message));
    }
}

/// Why a message was not delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendFailure {
    /// The server refused the message for good; retrying cannot help.
    pub permanent: bool,
    /// Short text without secrets: the server's reply line or a fixed description.
    pub message: String,
}

/// A message ready to send.
#[derive(Debug, Clone)]
pub struct Mail {
    /// Recipient.
    pub to: Address,
    /// Subject line.
    pub subject: String,
    /// Plain text body.
    pub text: String,
    /// HTML body.
    pub html: String,
}

/// Values that replace saved settings for one check, keyed by setting key.
pub type Overrides = BTreeMap<&'static str, Value>;

/// The SMTP settings in use.
#[derive(Debug, Clone)]
pub struct SmtpConfig {
    /// Server host, without brackets around an IPv6 address.
    pub host: String,
    /// Server port.
    pub port: u16,
    /// How the connection is secured.
    pub tls: TlsMode,
    /// Account name; empty when the server needs no sign-in.
    pub username: String,
    /// Account password.
    pub password: Option<SecretString>,
    /// Sender address.
    pub from_address: String,
    /// Sender display name.
    pub from_name: String,
    /// Time allowed per connection step.
    pub timeout: Duration,
    /// PEM certificates trusted for this server besides the bundled public roots; empty for none.
    pub ca_certificate: String,
    /// Accept any certificate and host name from the server.
    pub trust_all_certificates: bool,
    /// Name announced in EHLO; the client default (`localhost`) when absent.
    pub hello: Option<String>,
}

fn read<T: FromSetting>(
    settings: &Settings,
    overrides: &Overrides,
    key: &'static str,
    problems: &mut Vec<String>,
) -> Option<T> {
    let value = match overrides.get(key) {
        Some(value) => match settings.def(key).map(|def| def.kind.validate(value)) {
            Some(Ok(value)) => value,
            Some(Err(reason)) => {
                problems.push(format!("{key} {reason}"));
                return None;
            }
            None => return None,
        },
        None => return settings.get::<T>(key).ok(),
    };
    let converted = T::from_setting(&value);
    if converted.is_none() {
        problems.push(format!("{key} has the wrong type"));
    }
    converted
}

impl SmtpConfig {
    /// The saved settings.
    pub fn from_settings(settings: &Settings) -> Result<Self, Vec<String>> {
        Self::resolve(settings, &Overrides::new())
    }

    /// The saved settings with `overrides` on top. The stored password is reused only when
    /// the server and account are the saved ones, so a check against another server cannot
    /// make the server send it there.
    pub fn resolve(settings: &Settings, overrides: &Overrides) -> Result<Self, Vec<String>> {
        let mut problems = Vec::new();
        let host: Option<String> = read(settings, overrides, HOST, &mut problems);
        let port: Option<i64> = read(settings, overrides, PORT, &mut problems);
        let tls: Option<String> = read(settings, overrides, TLS_MODE, &mut problems);
        let username: Option<String> = read(settings, overrides, USERNAME, &mut problems);
        let from_address: Option<String> = read(settings, overrides, FROM_ADDRESS, &mut problems);
        let from_name: Option<String> = read(settings, overrides, FROM_NAME, &mut problems);
        let timeout: Option<std::time::Duration> =
            read(settings, overrides, TIMEOUT_SECS, &mut problems);
        let ca_certificate: Option<String> =
            read(settings, overrides, CA_CERTIFICATE, &mut problems);
        let trust_all: Option<bool> =
            read(settings, overrides, TRUST_ALL_CERTIFICATES, &mut problems);

        let target_changed = [HOST, PORT, TLS_MODE, USERNAME]
            .iter()
            .any(|key| overrides.contains_key(key) && !overrides_match(settings, overrides, key));
        let password = match overrides.get(PASSWORD) {
            Some(value) => match settings.def(PASSWORD).map(|def| def.kind.validate(value)) {
                Some(Ok(Value::String(text))) if !text.is_empty() => Some(SecretString::from(text)),
                Some(Ok(_)) | None => None,
                Some(Err(reason)) => {
                    problems.push(format!("{PASSWORD} {reason}"));
                    None
                }
            },
            None if target_changed => {
                let saved = settings.get_secret(PASSWORD).ok().flatten().is_some();
                if saved && username.as_deref().is_some_and(|name| !name.is_empty()) {
                    problems.push(
                        "enter the password again to check a different server or account"
                            .to_owned(),
                    );
                }
                None
            }
            None => settings.get_secret(PASSWORD).ok().flatten(),
        };
        let (Some(host), Some(port), Some(tls), Some(username)) = (host, port, tls, username)
        else {
            return Err(problems);
        };
        let (Some(from_address), Some(from_name), Some(timeout)) =
            (from_address, from_name, timeout)
        else {
            return Err(problems);
        };
        let (Some(ca_certificate), Some(trust_all_certificates)) = (ca_certificate, trust_all)
        else {
            return Err(problems);
        };
        let (Ok(port), Some(tls)) = (u16::try_from(port), TlsMode::parse(&tls)) else {
            problems.push("the port or TLS mode is invalid".to_owned());
            return Err(problems);
        };
        if !problems.is_empty() {
            return Err(problems);
        }
        Ok(Self {
            host: host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_owned(),
            port,
            tls,
            username,
            password,
            from_address,
            from_name,
            timeout,
            ca_certificate,
            trust_all_certificates,
            hello: None,
        })
    }

    /// Announce `name` in EHLO.
    #[must_use]
    pub fn with_hello(mut self, name: Option<String>) -> Self {
        self.hello = name;
        self
    }

    /// Whether the settings are complete enough to try sending: a host and a sender.
    pub fn is_configured(&self) -> bool {
        !self.host.is_empty() && !self.from_address.is_empty()
    }

    /// The first problem that makes the settings unusable.
    pub fn check(&self) -> Result<(), String> {
        if self.host.is_empty() {
            return Err("the SMTP host is not set".to_owned());
        }
        if self.from_address.is_empty() {
            return Err("the sender address is not set".to_owned());
        }
        if self.from_address.parse::<Address>().is_err() {
            return Err("the sender address is not a valid email address".to_owned());
        }
        if !self.username.is_empty() && self.password.is_none() {
            return Err("a user name needs a password".to_owned());
        }
        Ok(())
    }

    /// A digest of every value, password included, that changes whenever any of them does.
    /// It is only ever stored sealed.
    pub fn digest(&self) -> String {
        let mut hash = Sha256::new();
        let mut field = |bytes: &[u8]| {
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
        };
        field(self.host.as_bytes());
        field(&self.port.to_be_bytes());
        field(self.tls.as_str().as_bytes());
        field(self.username.as_bytes());
        field(
            self.password
                .as_ref()
                .map_or(&[][..], |p| p.expose_secret().as_bytes()),
        );
        field(self.from_address.as_bytes());
        field(self.from_name.as_bytes());
        field(&self.timeout.as_secs().to_be_bytes());
        field(self.ca_certificate.as_bytes());
        field(&[u8::from(self.trust_all_certificates)]);
        hash.finalize()
            .iter()
            .fold(String::with_capacity(64), |mut out, byte| {
                use std::fmt::Write;
                let _ = write!(out, "{byte:02x}");
                out
            })
    }

    /// Whether certificates are not verified at all: the connection is encrypted but the
    /// server is not authenticated. Never true without TLS.
    pub fn verification_off(&self) -> bool {
        self.trust_all_certificates && self.tls != TlsMode::InsecurePlain
    }

    /// The bundled public roots plus the pasted CA certificates, or, with trust-all, no
    /// certificate or host name check. lettre's permissive mode still verifies the handshake
    /// signature with the aws-lc-rs algorithms.
    fn tls_parameters(&self) -> Result<TlsParameters, String> {
        let fail = || "the TLS settings could not be prepared".to_owned();
        let mut builder = TlsParameters::builder(self.host.clone());
        if self.verification_off() {
            tracing::warn!(
                "SMTP certificate verification is off (smtp.trust_all_certificates); the server is not authenticated"
            );
            builder = builder
                .dangerous_accept_invalid_certs(true)
                .dangerous_accept_invalid_hostnames(true);
        } else if !self.ca_certificate.trim().is_empty() {
            let cert = Certificate::from_pem(self.ca_certificate.as_bytes()).map_err(|_| fail())?;
            builder = builder.add_root_certificate(cert);
        }
        builder.build_rustls().map_err(|_| fail())
    }

    fn transport(
        &self,
        with_credentials: bool,
    ) -> Result<AsyncSmtpTransport<Tokio1Executor>, String> {
        let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&self.host)
            .port(self.port)
            .timeout(Some(self.timeout));
        if let Some(name) = &self.hello {
            builder = builder.hello_name(ClientId::Domain(name.clone()));
        }
        builder = builder.tls(match self.tls {
            TlsMode::Implicit => Tls::Wrapper(self.tls_parameters()?),
            TlsMode::Starttls => Tls::Required(self.tls_parameters()?),
            TlsMode::InsecurePlain => Tls::None,
        });
        if with_credentials
            && !self.username.is_empty()
            && let Some(password) = &self.password
        {
            builder = builder.credentials(Credentials::new(
                self.username.clone(),
                password.expose_secret().to_owned(),
            ));
        }
        Ok(builder.build())
    }

    /// Run the staged check: configuration, name resolution, connection, encryption and
    /// sign-in. Nothing is sent. Stops at the first step that fails.
    pub async fn validate(&self) -> ValidationReport {
        let mut report = ValidationReport { stages: Vec::new() };
        if let Err(message) = self.check() {
            report.push(Stage::Config, StageOutcome::Failed, message);
            return report;
        }
        report.push(Stage::Config, StageOutcome::Ok, "the settings are complete");

        let budget = self.timeout;
        let target = (self.host.as_str(), self.port);
        let resolved = tokio::time::timeout(budget, tokio::net::lookup_host(target)).await;
        let addresses: Vec<_> = match resolved {
            Ok(Ok(found)) => found.take(MAX_ADDRESSES).collect(),
            _ => Vec::new(),
        };
        if addresses.is_empty() {
            report.push(
                Stage::Dns,
                StageOutcome::Failed,
                "the host name did not resolve",
            );
            return report;
        }
        report.push(Stage::Dns, StageOutcome::Ok, "the host name resolves");

        let mut connected = false;
        for address in addresses {
            let tcp = tokio::time::timeout(budget, tokio::net::TcpStream::connect(address)).await;
            if matches!(tcp, Ok(Ok(_))) {
                connected = true;
                break;
            }
        }
        if !connected {
            report.push(
                Stage::Connect,
                StageOutcome::Failed,
                "could not connect to the server on that port",
            );
            return report;
        }
        report.push(
            Stage::Connect,
            StageOutcome::Ok,
            "the server accepts connections",
        );

        let Ok(bare) = self.transport(false) else {
            report.push(
                Stage::Tls,
                StageOutcome::Failed,
                "the TLS settings could not be prepared",
            );
            return report;
        };
        let handshake = tokio::time::timeout(budget * 3, bare.test_connection()).await;
        match (handshake, self.tls) {
            (Ok(Ok(_)), TlsMode::InsecurePlain) => report.push(
                Stage::Tls,
                StageOutcome::Skipped,
                "the connection is not encrypted (insecure_plain)",
            ),
            (Ok(Ok(_)), _) => report.push(
                Stage::Tls,
                StageOutcome::Ok,
                if self.verification_off() {
                    "the connection is encrypted but the certificate was not verified (trust all certificates is on)"
                } else {
                    "the connection is encrypted and the certificate is accepted"
                },
            ),
            (Ok(Err(error)), TlsMode::InsecurePlain) => {
                tracing::debug!(%error, "smtp check: handshake failed");
                report.push(
                    Stage::Tls,
                    StageOutcome::Failed,
                    "the server did not complete the SMTP greeting",
                );
                return report;
            }
            (Ok(Err(error)), TlsMode::Starttls) if error.is_client() => {
                report.push(
                    Stage::Tls,
                    StageOutcome::Failed,
                    "the server does not offer STARTTLS; the connection was not downgraded",
                );
                return report;
            }
            (Ok(Err(error)), mode) if error.is_tls() || mode == TlsMode::Implicit => {
                tracing::debug!(%error, "smtp check: tls failed");
                report.push(
                    Stage::Tls,
                    StageOutcome::Failed,
                    "the TLS handshake failed or the certificate was not accepted for this host name",
                );
                return report;
            }
            _ => {
                report.push(
                    Stage::Tls,
                    StageOutcome::Failed,
                    "the server did not complete the secure SMTP session",
                );
                return report;
            }
        }

        if self.username.is_empty() {
            report.push(
                Stage::Auth,
                StageOutcome::Skipped,
                "no user name is configured, so no sign-in was tried",
            );
            return report;
        }
        let Ok(signed_in) = self.transport(true) else {
            report.push(
                Stage::Auth,
                StageOutcome::Failed,
                "the credentials could not be prepared",
            );
            return report;
        };
        match tokio::time::timeout(budget * 3, signed_in.test_connection()).await {
            Ok(Ok(_)) => report.push(
                Stage::Auth,
                StageOutcome::Ok,
                "the server accepted the credentials",
            ),
            Ok(Err(error)) => {
                let message = reply_line(&error).map_or_else(
                    || "the server did not accept the sign-in".to_owned(),
                    |line| format!("the server refused the sign-in: {line}"),
                );
                report.push(Stage::Auth, StageOutcome::Failed, message);
            }
            Err(_) => report.push(
                Stage::Auth,
                StageOutcome::Failed,
                "the server did not answer the sign-in in time",
            ),
        }
        report
    }

    /// Send `mail`; returns the server's reply line.
    pub async fn send(&self, mail: &Mail) -> Result<String, SendFailure> {
        let fail = |message: &str| SendFailure {
            permanent: false,
            message: message.to_owned(),
        };
        self.check().map_err(|m| fail(&m))?;
        let from = self
            .from_address
            .parse::<Address>()
            .map_err(|_| fail("the sender address is not valid"))?;
        let name = (!self.from_name.is_empty()).then(|| self.from_name.clone());
        let message = Message::builder()
            .from(Mailbox::new(name, from))
            .to(Mailbox::new(None, mail.to.clone()))
            .subject(mail.subject.clone())
            .multipart(MultiPart::alternative_plain_html(
                mail.text.clone(),
                mail.html.clone(),
            ))
            .map_err(|_| fail("the message could not be built"))?;
        let transport = self.transport(true).map_err(|m| fail(&m))?;
        match tokio::time::timeout(self.timeout * 4, transport.send(message)).await {
            Ok(Ok(response)) => Ok(sanitize_line(&format!(
                "{} {}",
                response.code(),
                response.first_line().unwrap_or_default()
            ))),
            Ok(Err(error)) => {
                tracing::debug!(%error, "smtp send failed");
                Err(SendFailure {
                    permanent: error.is_permanent(),
                    message: reply_line(&error).unwrap_or_else(|| {
                        if error.is_tls() {
                            "the TLS handshake failed".to_owned()
                        } else if error.is_timeout() {
                            "the server did not answer in time".to_owned()
                        } else {
                            "the server could not be reached or closed the connection".to_owned()
                        }
                    }),
                })
            }
            Err(_) => Err(fail("the server did not answer in time")),
        }
    }
}

/// Whether the override of `key` equals the saved value.
fn overrides_match(settings: &Settings, overrides: &Overrides, key: &'static str) -> bool {
    let saved = settings
        .views()
        .into_iter()
        .find(|view| view.key == key)
        .map(|view| view.value);
    overrides.get(key) == saved.as_ref()
}

/// The reply code and text of a refusal by the server, cleaned for display.
fn reply_line(error: &lettre::transport::smtp::Error) -> Option<String> {
    let code = error.status()?;
    let text = error.source().map_or_else(String::new, ToString::to_string);
    Some(sanitize_line(&format!("{code} {text}")))
}

/// One printable line of at most [`MAX_LINE`] characters.
pub fn sanitize_line(text: &str) -> String {
    let line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_LINE)
        .collect();
    line.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> SmtpConfig {
        SmtpConfig {
            host: "smtp.example.com".into(),
            port: 587,
            tls: TlsMode::Starttls,
            username: "user".into(),
            password: Some(SecretString::from("p".to_owned())),
            from_address: "gw@example.com".into(),
            from_name: "Gameweaver".into(),
            timeout: Duration::from_secs(15),
            ca_certificate: String::new(),
            trust_all_certificates: false,
            hello: None,
        }
    }

    #[test]
    fn every_value_changes_the_digest() {
        let base = config().digest();
        let mut variants = Vec::new();
        let mut c = config();
        c.host = "other.example.com".into();
        variants.push(c);
        let mut c = config();
        c.port = 465;
        variants.push(c);
        let mut c = config();
        c.tls = TlsMode::Implicit;
        variants.push(c);
        let mut c = config();
        c.username = "other".into();
        variants.push(c);
        let mut c = config();
        c.password = Some(SecretString::from("q".to_owned()));
        variants.push(c);
        let mut c = config();
        c.from_address = "x@example.com".into();
        variants.push(c);
        let mut c = config();
        c.from_name = "Other".into();
        variants.push(c);
        let mut c = config();
        c.timeout = Duration::from_secs(20);
        variants.push(c);
        let mut c = config();
        c.ca_certificate = "pem".into();
        variants.push(c);
        let mut c = config();
        c.trust_all_certificates = true;
        variants.push(c);
        for variant in variants {
            assert_ne!(variant.digest(), base);
        }
        assert_eq!(config().digest(), base);
        assert_eq!(base.len(), 64);
    }

    #[test]
    fn verification_is_only_off_with_tls() {
        let mut c = config();
        assert!(!c.verification_off());
        c.trust_all_certificates = true;
        assert!(c.verification_off());
        c.tls = TlsMode::InsecurePlain;
        assert!(!c.verification_off());
    }

    #[test]
    fn check_reports_the_first_problem() {
        assert!(config().check().is_ok());
        let mut c = config();
        c.host.clear();
        assert!(c.check().unwrap_err().contains("host"));
        let mut c = config();
        c.from_address = "nope".into();
        assert!(c.check().unwrap_err().contains("sender"));
        let mut c = config();
        c.password = None;
        assert!(c.check().unwrap_err().contains("password"));
    }

    #[test]
    fn reply_lines_are_single_and_bounded() {
        let line = sanitize_line(&format!("535 bad\r\nINJECT {}", "x".repeat(400)));
        assert!(!line.contains('\n') && !line.contains('\r'));
        assert!(line.chars().count() <= MAX_LINE);
    }
}
