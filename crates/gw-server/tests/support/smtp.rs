//! An in-process SMTP server for tests: it listens on a loopback port, speaks enough of
//! RFC 5321 for a client to greet, sign in and deliver a message, and records what it saw.
//!
//! Include with `#[path = "support/smtp.rs"] mod smtp;`.
#![allow(dead_code, unreachable_pub, clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// How the server behaves.
#[derive(Debug, Clone)]
pub struct Behavior {
    /// The only account it accepts; `None` offers no authentication at all.
    pub account: Option<(String, String)>,
    /// Answer every connection with `421` and hang up.
    pub unavailable: bool,
    /// Wrap connections in TLS with a self-signed certificate.
    pub tls: bool,
    /// Refuse every recipient with `550`.
    pub refuse_recipients: bool,
}

impl Behavior {
    /// A server without authentication.
    pub fn open() -> Self {
        Self {
            account: None,
            unavailable: false,
            tls: false,
            refuse_recipients: false,
        }
    }

    /// A server that wants `user` and `password`.
    pub fn with_account(user: &str, password: &str) -> Self {
        Self {
            account: Some((user.to_owned(), password.to_owned())),
            ..Self::open()
        }
    }
}

/// A message the server accepted.
#[derive(Debug, Clone)]
pub struct Received {
    pub from: String,
    pub to: Vec<String>,
    pub data: String,
}

/// What the server saw.
#[derive(Debug, Default)]
pub struct Seen {
    pub connections: u32,
    pub auth_attempts: u32,
    pub messages: Vec<Received>,
}

/// A running fake server; it stops when dropped.
pub struct FakeSmtp {
    pub port: u16,
    /// The PEM certificate of the private CA that signed the server certificate; empty
    /// without TLS.
    pub ca_pem: String,
    seen: Arc<Mutex<Seen>>,
    behavior: Arc<Mutex<Behavior>>,
    task: JoinHandle<()>,
}

impl Drop for FakeSmtp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn decode_base64(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut bits, mut have) = (0_u32, 0_u32);
    for byte in text.trim().bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        bits = (bits << 6) | u32::from(value);
        have += 6;
        if have >= 8 {
            have -= 8;
            out.push(u8::try_from((bits >> have) & 0xff).unwrap());
        }
    }
    out
}

/// A private CA and a server certificate it signed for the loopback names. Nothing is
/// written to disk; the CA's private key is dropped once the leaf is signed.
fn private_ca() -> (tokio_rustls::TlsAcceptor, String) {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let mut ca_params = rcgen::CertificateParams::new(Vec::new()).unwrap();
    ca_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "Fake SMTP test CA");
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        rcgen::KeyUsagePurpose::KeyCertSign,
        rcgen::KeyUsagePurpose::CrlSign,
    ];
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();
    let issuer = rcgen::Issuer::new(ca_params, ca_key);

    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned(), "localhost".to_owned()])
        .unwrap()
        .signed_by(&key, &issuer)
        .unwrap();
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
        )
        .unwrap();
    (
        tokio_rustls::TlsAcceptor::from(Arc::new(config)),
        ca_cert.pem(),
    )
}

impl FakeSmtp {
    /// Start a server with `behavior` on a free loopback port.
    pub async fn start(behavior: Behavior) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let behavior = Arc::new(Mutex::new(behavior));
        let (acceptor, ca_pem) = if behavior.lock().unwrap().tls {
            let (acceptor, ca_pem) = private_ca();
            (Some(acceptor), ca_pem)
        } else {
            (None, String::new())
        };
        let (task_seen, task_behavior) = (Arc::clone(&seen), Arc::clone(&behavior));
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let (seen, behavior) = (Arc::clone(&task_seen), Arc::clone(&task_behavior));
                seen.lock().unwrap().connections += 1;
                match acceptor.clone() {
                    Some(acceptor) => {
                        tokio::spawn(async move {
                            if let Ok(stream) = acceptor.accept(stream).await {
                                let _ = session(stream, seen, behavior).await;
                            }
                        });
                    }
                    None => {
                        tokio::spawn(async move {
                            let _ = session(stream, seen, behavior).await;
                        });
                    }
                }
            }
        });
        Self {
            port,
            ca_pem,
            seen,
            behavior,
            task,
        }
    }

    /// Change how the server behaves from the next connection on.
    pub fn set_behavior(&self, behavior: Behavior) {
        *self.behavior.lock().unwrap() = behavior;
    }

    /// The messages accepted so far.
    pub fn messages(&self) -> Vec<Received> {
        self.seen.lock().unwrap().messages.clone()
    }

    /// Sign-in attempts so far.
    pub fn auth_attempts(&self) -> u32 {
        self.seen.lock().unwrap().auth_attempts
    }

    /// Connections accepted so far.
    pub fn connections(&self) -> u32 {
        self.seen.lock().unwrap().connections
    }
}

async fn session<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    seen: Arc<Mutex<Seen>>,
    behavior: Arc<Mutex<Behavior>>,
) -> std::io::Result<()> {
    let behavior = behavior.lock().unwrap().clone();
    let mut stream = BufReader::new(stream);
    if behavior.unavailable {
        stream
            .write_all(b"421 4.3.2 service not available\r\n")
            .await?;
        return Ok(());
    }
    stream.write_all(b"220 fake.test ESMTP ready\r\n").await?;
    let (mut from, mut to) = (String::new(), Vec::<String>::new());
    let mut line = String::new();
    loop {
        line.clear();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let command = line.trim_end().to_owned();
        let upper = command.to_ascii_uppercase();
        if upper.starts_with("EHLO") || upper.starts_with("HELO") {
            let mut reply = String::from("250-fake.test greets you\r\n");
            if behavior.account.is_some() {
                reply.push_str("250-AUTH PLAIN LOGIN\r\n");
            }
            reply.push_str("250 8BITMIME\r\n");
            stream.write_all(reply.as_bytes()).await?;
        } else if upper.starts_with("AUTH") {
            seen.lock().unwrap().auth_attempts += 1;
            let mut parts = command.split_whitespace().skip(1);
            let (mechanism, initial) = (
                parts.next().unwrap_or_default().to_ascii_uppercase(),
                parts.next().map(str::to_owned),
            );
            let credentials = if mechanism == "PLAIN" {
                let encoded = if let Some(encoded) = initial {
                    encoded
                } else {
                    stream.write_all(b"334 \r\n").await?;
                    let mut reply = String::new();
                    stream.read_line(&mut reply).await?;
                    reply
                };
                let decoded = decode_base64(&encoded);
                let mut fields = decoded.split(|b| *b == 0).skip(1);
                let user = String::from_utf8_lossy(fields.next().unwrap_or_default()).into_owned();
                let password =
                    String::from_utf8_lossy(fields.next().unwrap_or_default()).into_owned();
                Some((user, password))
            } else {
                stream.write_all(b"334 VXNlcm5hbWU6\r\n").await?;
                let mut user = String::new();
                stream.read_line(&mut user).await?;
                stream.write_all(b"334 UGFzc3dvcmQ6\r\n").await?;
                let mut password = String::new();
                stream.read_line(&mut password).await?;
                Some((
                    String::from_utf8_lossy(&decode_base64(&user)).into_owned(),
                    String::from_utf8_lossy(&decode_base64(&password)).into_owned(),
                ))
            };
            if credentials == behavior.account {
                stream
                    .write_all(b"235 2.7.0 authentication successful\r\n")
                    .await?;
            } else {
                stream
                    .write_all(b"535 5.7.8 authentication credentials invalid\r\n")
                    .await?;
            }
        } else if upper.starts_with("MAIL FROM:") {
            from = command[10..].trim().to_owned();
            stream.write_all(b"250 2.1.0 ok\r\n").await?;
        } else if upper.starts_with("RCPT TO:") {
            if behavior.refuse_recipients {
                stream.write_all(b"550 5.1.1 no such user\r\n").await?;
            } else {
                to.push(command[8..].trim().to_owned());
                stream.write_all(b"250 2.1.5 ok\r\n").await?;
            }
        } else if upper == "DATA" {
            stream
                .write_all(b"354 end data with <CR><LF>.<CR><LF>\r\n")
                .await?;
            let mut data = String::new();
            loop {
                let mut chunk = String::new();
                if stream.read_line(&mut chunk).await? == 0 {
                    return Ok(());
                }
                if chunk == ".\r\n" {
                    break;
                }
                data.push_str(&chunk);
            }
            seen.lock().unwrap().messages.push(Received {
                from: from.clone(),
                to: std::mem::take(&mut to),
                data,
            });
            stream
                .write_all(b"250 2.0.0 queued as FAKE-1234\r\n")
                .await?;
        } else if upper == "QUIT" {
            stream.write_all(b"221 2.0.0 bye\r\n").await?;
            return Ok(());
        } else if upper == "NOOP" || upper == "RSET" {
            stream.write_all(b"250 2.0.0 ok\r\n").await?;
        } else {
            stream
                .write_all(b"502 5.5.2 command not recognized\r\n")
                .await?;
        }
    }
}
