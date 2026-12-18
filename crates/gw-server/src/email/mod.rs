//! Outbound email: SMTP settings, a durable queue with retries, templates and the checks
//! behind the "Validate" and "Send test email" buttons.
//!
//! Account flows and notifications queue mail through [`EmailService::enqueue`] (or
//! [`EmailService::prepare`] and [`EmailService::enqueue_in`] to queue it in their own
//! transaction) and gate themselves on [`EmailService::is_ready`]. A background worker
//! ([`outbox`]) sends queued messages and retries failures with growing delays.
//!
//! A message keeps only what its template needs in a public payload. A one-time token is a
//! secret variable: it is sealed with the other secrets of the server, opened when the
//! message is rendered at send time, and deleted together with the queue entry's reference
//! once the message is sent or has finally failed.

pub mod limiter;
pub mod outbox;
pub mod settings;
pub mod status;
pub mod templates;
pub mod transport;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use gw_db::repo::email_outbox::{
    EmailOutboxRepo, EmailOutboxRow, OutboxCounts, QUEUED, SqlEmailOutboxRepo,
};
use gw_db::repo::secrets::SecretRow;
use gw_db::{Db, DbError, Tx};
use lettre::Address;
use tokio::sync::Notify;

pub use outbox::{EmailWorker, OutboxOptions, ProcessReport};
pub use status::{Proof, SmtpStatus};
pub use templates::{Template, TemplateError};
pub use transport::{SmtpConfig, ValidationReport};

use self::limiter::RateWindow;
use self::status::StatusStore;
use crate::app::AppState;
use crate::auth::{now, timestamp};
use crate::crypto::{CryptoError, SecretBinding, SecretStore, SecretStoreError};
use crate::settings::{Settings, SettingsError};

/// Test messages one administrator may send per [`TEST_WINDOW`].
pub const TEST_LIMIT: usize = 5;
/// Window of [`TEST_LIMIT`].
pub const TEST_WINDOW: Duration = Duration::from_mins(10);
/// Checks one administrator may run per [`VALIDATE_WINDOW`].
pub const VALIDATE_LIMIT: usize = 10;
/// Window of [`VALIDATE_LIMIT`].
pub const VALIDATE_WINDOW: Duration = Duration::from_mins(10);

/// Failure of an email operation.
#[derive(Debug, thiserror::Error)]
pub enum EmailError {
    /// The recipient is not an email address.
    #[error("the recipient is not a valid email address")]
    InvalidAddress,
    /// The variables do not fit the template.
    #[error(transparent)]
    Template(#[from] TemplateError),
    /// The SMTP settings cannot be read or are invalid.
    #[error("the SMTP settings are invalid: {0}")]
    Config(String),
    /// A setting could not be read.
    #[error(transparent)]
    Settings(#[from] SettingsError),
    /// The database failed.
    #[error(transparent)]
    Db(#[from] DbError),
    /// A secret could not be stored or opened.
    #[error(transparent)]
    Secret(#[from] SecretStoreError),
    /// A secret could not be sealed.
    #[error(transparent)]
    Seal(#[from] CryptoError),
    /// A stored payload is not valid JSON.
    #[error("a queued message holds an unreadable payload")]
    Payload(#[from] serde_json::Error),
}

/// A message to queue.
#[derive(Debug, Clone)]
pub struct Outgoing {
    /// What to send.
    pub template: Template,
    /// Recipient address.
    pub to: String,
    /// Variables kept in the queue as given.
    pub vars: BTreeMap<String, String>,
    /// Variables kept sealed until the message is sent, such as `token`.
    pub secrets: BTreeMap<String, String>,
}

impl Outgoing {
    /// A message of `template` to `to` without variables yet.
    pub fn new(template: Template, to: impl Into<String>) -> Self {
        Self {
            template,
            to: to.into(),
            vars: BTreeMap::new(),
            secrets: BTreeMap::new(),
        }
    }

    /// Add a variable that may be kept as given.
    #[must_use]
    pub fn var(mut self, name: &str, value: impl Into<String>) -> Self {
        self.vars.insert(name.to_owned(), value.into());
        self
    }

    /// Add a variable that must stay sealed, such as the one-time token of a link.
    #[must_use]
    pub fn secret(mut self, name: &str, value: impl Into<String>) -> Self {
        self.secrets.insert(name.to_owned(), value.into());
        self
    }
}

/// A message checked and sealed, ready to be stored in a caller's transaction with
/// [`EmailService::enqueue_in`].
#[derive(Debug)]
pub struct PreparedEmail {
    row: EmailOutboxRow,
    secret: Option<SecretRow>,
}

impl PreparedEmail {
    /// Id the queue entry will have.
    pub fn id(&self) -> &str {
        &self.row.id
    }
}

/// The email system of this server process.
pub struct EmailService {
    pub(crate) db: Db,
    pub(crate) secrets: Arc<SecretStore>,
    pub(crate) settings: Arc<Settings>,
    pub(crate) public_url: Option<String>,
    pub(crate) outbox: SqlEmailOutboxRepo,
    pub(crate) status: StatusStore,
    wake: Notify,
    /// Limits the test messages per administrator.
    pub test_limit: RateWindow,
    /// Limits the checks per administrator.
    pub validate_limit: RateWindow,
}

impl std::fmt::Debug for EmailService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmailService").finish_non_exhaustive()
    }
}

impl EmailService {
    /// The service over `db`, reading `settings`; `public_url` is the base of every link.
    pub fn new(
        db: Db,
        secrets: Arc<SecretStore>,
        settings: Arc<Settings>,
        public_url: Option<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            outbox: SqlEmailOutboxRepo::new(db.clone()),
            status: StatusStore::new(db.clone(), Arc::clone(&secrets)),
            db,
            secrets,
            settings,
            public_url,
            wake: Notify::new(),
            test_limit: RateWindow::new(TEST_LIMIT, TEST_WINDOW),
            validate_limit: RateWindow::new(VALIDATE_LIMIT, VALIDATE_WINDOW),
        })
    }

    /// The current SMTP settings.
    pub fn config(&self) -> Result<SmtpConfig, EmailError> {
        let hello = self
            .public_url
            .as_deref()
            .and_then(|url| url.split_once("://"))
            .map(|(_, rest)| rest.split(['/', ':']).next().unwrap_or_default().to_owned())
            .filter(|host| !host.is_empty() && !host.starts_with('['));
        SmtpConfig::from_settings(&self.settings)
            .map(|config| config.with_hello(hello))
            .map_err(|problems| EmailError::Config(problems.join("; ")))
    }

    /// The settings with `overrides` on top, as the check of unsaved values uses them.
    pub fn config_with(&self, overrides: &transport::Overrides) -> Result<SmtpConfig, Vec<String>> {
        let hello = self.config().ok().and_then(|config| config.hello);
        SmtpConfig::resolve(&self.settings, overrides).map(|config| config.with_hello(hello))
    }

    /// How far the current settings are proven.
    pub async fn status(&self) -> Result<SmtpStatus, EmailError> {
        self.status.status(&self.config()?).await
    }

    /// Whether the SMTP settings are verified: a test message was delivered since the last
    /// change. Flows that depend on email, such as invitations and registration, wait for
    /// this. A failure to find out counts as not ready.
    pub async fn is_ready(&self) -> bool {
        matches!(self.status().await, Ok(SmtpStatus::Verified))
    }

    /// Record that the current settings passed `proof`, when `config` still is the current
    /// configuration.
    pub async fn record(&self, config: &SmtpConfig, proof: Proof) -> Result<(), EmailError> {
        self.status.record(config, proof).await
    }

    /// Check `message` and seal its secret variables.
    pub fn prepare(&self, message: Outgoing) -> Result<PreparedEmail, EmailError> {
        let Outgoing {
            template,
            to,
            vars,
            secrets,
        } = message;
        let to: Address = to.parse().map_err(|_| EmailError::InvalidAddress)?;
        if template.needs_public_url() && self.public_url.is_none() {
            return Err(TemplateError::NoPublicUrl.into());
        }
        let (public, secret) = template.check(&vars, &secrets)?;
        let id = gw_db::new_id();
        let sealed = if secret.is_empty() {
            None
        } else {
            let text = serde_json::to_string(&secret)?;
            Some(
                self.secrets
                    .seal_row(&SecretBinding::new("email_outbox", &id, "secret_id"), &text)?,
            )
        };
        let at = timestamp(now());
        Ok(PreparedEmail {
            row: EmailOutboxRow {
                id,
                to_address: to.to_string(),
                template: template.id().to_owned(),
                payload_json: serde_json::to_string(&public)?,
                secret_id: sealed.as_ref().map(|row| row.id.clone()),
                status: QUEUED.to_owned(),
                attempts: 0,
                next_attempt_at: at.clone(),
                last_error: None,
                created_at: at,
                sent_at: None,
            },
            secret: sealed,
        })
    }

    /// Queue `message`; returns the queue entry's id.
    pub async fn enqueue(&self, message: Outgoing) -> Result<String, EmailError> {
        let prepared = self.prepare(message)?;
        let id = prepared.row.id.clone();
        let (outbox, secrets) = (self.outbox.clone(), Arc::clone(&self.secrets));
        self.db
            .tx(move |tx| Box::pin(async move { store(&outbox, &secrets, tx, &prepared).await }))
            .await?;
        self.wake();
        Ok(id)
    }

    /// Queue `prepared` inside `tx`, so the message exists only if the caller's own change
    /// commits. Call [`EmailService::wake`] after the commit to send it without waiting for
    /// the next poll.
    pub async fn enqueue_in(
        &self,
        tx: &mut Tx,
        prepared: &PreparedEmail,
    ) -> Result<String, EmailError> {
        store(&self.outbox, &self.secrets, tx, prepared).await?;
        Ok(prepared.row.id.clone())
    }

    /// Ask the worker to look at the queue now.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    pub(crate) async fn woken(&self) {
        self.wake.notified().await;
    }

    /// The newest queue entries, only those with `status` when given.
    pub async fn outbox(
        &self,
        status: Option<&str>,
        limit: u32,
    ) -> Result<Vec<EmailOutboxRow>, EmailError> {
        Ok(self.outbox.list(status, limit).await?)
    }

    /// How many queue entries each status has.
    pub async fn outbox_counts(&self) -> Result<OutboxCounts, EmailError> {
        Ok(self.outbox.counts().await?)
    }
}

async fn store(
    outbox: &SqlEmailOutboxRepo,
    secrets: &SecretStore,
    tx: &mut Tx,
    prepared: &PreparedEmail,
) -> Result<(), DbError> {
    if let Some(secret) = &prepared.secret {
        secrets.insert_in(tx, secret).await?;
    }
    outbox.insert_in(tx, &prepared.row).await
}

/// Build the email service of `state`, attach it and start the worker that sends the queue.
/// Needs the database, secret store and settings. Await [`EmailWorker::join`] after the
/// shutdown token fired and before closing the database.
pub fn start(state: AppState) -> Result<(AppState, EmailWorker), EmailError> {
    let (Some(db), Some(secrets), Some(settings)) = (
        state.db.clone(),
        state.secrets.clone(),
        state.settings.clone(),
    ) else {
        return Err(EmailError::Config(
            "the database, secret store and settings must be attached first".into(),
        ));
    };
    let service = EmailService::new(db, secrets, settings, state.config.http.public_url.clone());
    let worker = EmailWorker::spawn(
        Arc::clone(&service),
        OutboxOptions::default(),
        state.shutdown.clone(),
    );
    Ok((state.with_email(service), worker))
}
