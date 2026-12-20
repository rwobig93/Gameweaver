//! Install downloads admitted per enrollment token.
//!
//! The install scripts download the Woven installers from the server with the enrollment token
//! before they enroll. That check must not consume the token, so it only reads the token row
//! and counts the admitted requests here, up to a cap. The token table is never written: the
//! token still enrolls exactly one host later. Rows cascade with their token.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// A token admitted for one more download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admitted {
    /// Row id of the token.
    pub token_id: String,
    /// The account that created the token.
    pub created_by: String,
    /// Its username, for the audit log.
    pub creator_username: String,
    /// Admitted requests for this token, including this one.
    pub attempts: i64,
}

/// Why a token was not admitted. Callers answer every reason the same way and use it only
/// for the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No token has this hash.
    Unknown,
    /// The token already enrolled a host.
    Used,
    /// The token expired.
    Expired,
    /// The account that created the token is disabled.
    DisabledCreator,
    /// The token reached the download cap.
    OverCap,
}

impl Refusal {
    /// Text for the audit log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown enrollment token",
            Self::Used => "enrollment token already used",
            Self::Expired => "enrollment token expired",
            Self::DisabledCreator => "enrollment token of a disabled account",
            Self::OverCap => "enrollment token over its download cap",
        }
    }
}

/// Download counts of enrollment tokens.
pub trait EnrollTokenDownloadRepo: Send + Sync {
    /// Admit one download for the token with `token_hash` at `now`: the token must be unused,
    /// not expired at `now`, created by an enabled account, and below `cap` admitted requests.
    /// Increments the count only when admitted. Never writes the token row.
    fn admit_in(
        &self,
        tx: &mut Tx,
        token_hash: &[u8],
        now: &str,
        cap: i64,
    ) -> impl Future<Output = Result<Result<Admitted, Refusal>, DbError>> + Send;
    /// Admitted requests of a token; `None` when it has none recorded.
    fn attempts(&self, token_id: &str)
    -> impl Future<Output = Result<Option<i64>, DbError>> + Send;
}

/// [`EnrollTokenDownloadRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlEnrollTokenDownloadRepo {
    db: Db,
}

impl SqlEnrollTokenDownloadRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    pub const TOKEN: &str = "SELECT t.id, t.created_by, t.expires_at, t.used_at, u.disabled, u.username \
        FROM enroll_tokens t JOIN users u ON u.id = t.created_by WHERE t.token_hash = $1";
    // The update applies only below the cap, so a refused request leaves the count as it is.
    pub const ADMIT: &str = "INSERT INTO enroll_token_downloads (token_id, attempts, last_attempt_at) \
        VALUES ($1, 1, $2) ON CONFLICT (token_id) DO UPDATE SET \
        attempts = enroll_token_downloads.attempts + 1, last_attempt_at = excluded.last_attempt_at \
        WHERE enroll_token_downloads.attempts < $3 \
        RETURNING CAST(attempts AS BIGINT)";
    pub const ATTEMPTS: &str =
        "SELECT CAST(attempts AS BIGINT) FROM enroll_token_downloads WHERE token_id = $1";
}

type TokenFacts = (String, String, String, Option<String>, bool, String);

impl EnrollTokenDownloadRepo for SqlEnrollTokenDownloadRepo {
    async fn admit_in(
        &self,
        tx: &mut Tx,
        token_hash: &[u8],
        now: &str,
        cap: i64,
    ) -> Result<Result<Admitted, Refusal>, DbError> {
        macro_rules! run {
            ($c:expr) => {{
                let c = $c;
                let token: Option<TokenFacts> = sqlx::query_as(sql::TOKEN)
                    .bind(token_hash)
                    .fetch_optional(&mut *c)
                    .await?;
                let Some((id, created_by, expires_at, used_at, disabled, creator_username)) = token
                else {
                    return Ok(Err(Refusal::Unknown));
                };
                if used_at.is_some() {
                    return Ok(Err(Refusal::Used));
                }
                // Fixed-width RFC 3339 UTC text orders like the times it names.
                if expires_at.as_str() <= now {
                    return Ok(Err(Refusal::Expired));
                }
                if disabled {
                    return Ok(Err(Refusal::DisabledCreator));
                }
                let attempts: Option<i64> = sqlx::query_scalar(sql::ADMIT)
                    .bind(&id)
                    .bind(now)
                    .bind(cap)
                    .fetch_optional(&mut *c)
                    .await?;
                Ok(attempts.map_or(Err(Refusal::OverCap), |attempts| {
                    Ok(Admitted {
                        token_id: id,
                        created_by,
                        creator_username,
                        attempts,
                    })
                }))
            }};
        }
        match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        }
    }

    async fn attempts(&self, token_id: &str) -> Result<Option<i64>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_scalar(sql::ATTEMPTS)
                    .bind(token_id)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_scalar(sql::ATTEMPTS)
                    .bind(token_id)
                    .fetch_optional(&p.pool)
                    .await?
            }
        })
    }
}
