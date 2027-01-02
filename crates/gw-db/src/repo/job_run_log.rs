//! Progress and log of background job runs.
//!
//! Lines are numbered from 1 per run. The first [`LOG_HEAD`] and the last [`LOG_TAIL`] lines stay;
//! those in between are removed as more come in, so a gap in the numbers is a shortened log.

use std::future::Future;

use sqlx::QueryBuilder;

use crate::{Db, DbError, TxConn};

/// Lines kept from the start of a run.
pub const LOG_HEAD: i64 = 100;
/// Lines kept from the end of a run.
pub const LOG_TAIL: i64 = 900;
/// Rows per statement; five values each stay far below the limits of both databases.
const ROWS_PER_INSERT: usize = 100;

/// How many of `lines` lines do not fit in a log.
pub const fn dropped(lines: i64) -> i64 {
    let over = lines - LOG_HEAD - LOG_TAIL;
    if over > 0 { over } else { 0 }
}

/// Severity of a log line.
pub mod level {
    /// Something happened.
    pub const INFO: &str = "info";
    /// Something went wrong and the run goes on.
    pub const WARNING: &str = "warning";
    /// Something failed.
    pub const ERROR: &str = "error";
}

/// One line of `job_run_log`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct JobLogRow {
    /// Number within the run, from 1.
    pub seq: i64,
    /// When the job reported it.
    pub at: String,
    /// One of the [`level`] values.
    pub level: String,
    /// The text, without secrets.
    pub text: String,
}

/// How far a run is, stored in its `job_runs` row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JobProgressRow {
    /// What the run is busy with.
    pub stage: String,
    /// Items of the stage that are done.
    pub done: i64,
    /// Items of the stage, when known.
    pub total: Option<i64>,
    /// What the job does now.
    pub message: String,
    /// Counts as a JSON object of numbers.
    pub counters: String,
    /// Number of the last line the job reported, written or not.
    pub log_lines: i64,
    /// The time of the report.
    pub at: String,
}

/// Storage for the progress and the log of job runs.
pub trait JobRunLogRepo: Send + Sync {
    /// Store the progress of the run `id` with its new lines, oldest first, and remove the lines
    /// that no longer fit. Changes nothing and answers `false` when the run is not running.
    fn save(
        &self,
        id: &str,
        progress: &JobProgressRow,
        lines: &[JobLogRow],
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Record the run `id` as interrupted with `text` as its message and, when it has a log, as
    /// its last line. Changes nothing and answers `false` when the run is not running.
    fn interrupt(
        &self,
        id: &str,
        at: &str,
        text: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// Up to `limit` lines of the run `id` after number `after`, oldest first.
    fn lines(
        &self,
        id: &str,
        after: i64,
        limit: i64,
    ) -> impl Future<Output = Result<Vec<JobLogRow>, DbError>> + Send;
}

/// [`JobRunLogRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlJobRunLogRepo {
    db: Db,
}

impl SqlJobRunLogRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

mod sql {
    pub const SAVE: &str = "UPDATE job_runs SET stage = $1, done = $2, total = $3, message = $4, \
        counters = $5, log_lines = $6, log_dropped = $7, progress_at = $8 \
        WHERE id = $9 AND outcome = 'running'";
    pub const INTERRUPT: &str = "UPDATE job_runs SET outcome = 'interrupted', finished_at = $1, \
        message = $2, log_lines = CASE WHEN log_lines > 0 THEN log_lines + 1 ELSE 0 END \
        WHERE id = $3 AND outcome = 'running' RETURNING log_lines";
    pub const SET_DROPPED: &str = "UPDATE job_runs SET log_dropped = $1 WHERE id = $2";
    /// A line written twice, because the answer to the first write got lost, stays as it is.
    pub const INSERT: &str = "INSERT INTO job_run_log (run_id, seq, at, level, text) ";
    pub const INSERT_END: &str = " ON CONFLICT (run_id, seq) DO NOTHING";
    pub const TRIM: &str = "DELETE FROM job_run_log WHERE run_id = $1 AND seq > $2 AND seq <= $3";
    pub const LINES: &str = "SELECT seq, at, level, text FROM job_run_log \
        WHERE run_id = $1 AND seq > $2 ORDER BY seq LIMIT $3";
}

/// Insert `lines` and remove the ones that no longer fit in a log whose last number is `last`.
macro_rules! write_lines {
    ($db:ty, $conn:expr, $id:expr, $lines:expr, $last:expr) => {{
        for chunk in $lines.chunks(ROWS_PER_INSERT) {
            let mut insert = QueryBuilder::<$db>::new(sql::INSERT);
            insert.push_values(chunk, |mut row, line| {
                row.push_bind($id.to_owned())
                    .push_bind(line.seq)
                    .push_bind(line.at.clone())
                    .push_bind(line.level.clone())
                    .push_bind(line.text.clone());
            });
            insert.push(sql::INSERT_END);
            insert.build().execute(&mut *$conn).await?;
        }
        if dropped($last) > 0 {
            sqlx::query(sql::TRIM)
                .bind($id)
                .bind(LOG_HEAD)
                .bind($last - LOG_TAIL)
                .execute(&mut *$conn)
                .await?;
        }
    }};
}

impl JobRunLogRepo for SqlJobRunLogRepo {
    async fn save(
        &self,
        id: &str,
        progress: &JobProgressRow,
        lines: &[JobLogRow],
    ) -> Result<bool, DbError> {
        let (id, progress, lines) = (id.to_owned(), progress.clone(), lines.to_vec());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    macro_rules! run {
                        ($db:ty, $conn:expr) => {{
                            let changed = sqlx::query(sql::SAVE)
                                .bind(&progress.stage)
                                .bind(progress.done)
                                .bind(progress.total)
                                .bind(&progress.message)
                                .bind(&progress.counters)
                                .bind(progress.log_lines)
                                .bind(dropped(progress.log_lines))
                                .bind(&progress.at)
                                .bind(&id)
                                .execute(&mut *$conn)
                                .await?
                                .rows_affected();
                            if changed == 0 {
                                return Ok(false);
                            }
                            write_lines!($db, $conn, &id, lines, progress.log_lines);
                        }};
                    }
                    match tx.conn() {
                        TxConn::Sqlite(c) => run!(sqlx::Sqlite, c),
                        TxConn::Postgres(c) => run!(sqlx::Postgres, c),
                    }
                    Ok(true)
                })
            })
            .await
    }

    async fn interrupt(&self, id: &str, at: &str, text: &str) -> Result<bool, DbError> {
        let (id, at, text) = (id.to_owned(), at.to_owned(), text.to_owned());
        self.db
            .tx(move |tx| {
                Box::pin(async move {
                    macro_rules! run {
                        ($db:ty, $conn:expr) => {{
                            let row: Option<(i64,)> = sqlx::query_as(sql::INTERRUPT)
                                .bind(&at)
                                .bind(&text)
                                .bind(&id)
                                .fetch_optional(&mut *$conn)
                                .await?;
                            let Some((last,)) = row else {
                                return Ok(false);
                            };
                            if last > 0 {
                                let line = [JobLogRow {
                                    seq: last,
                                    at,
                                    level: level::ERROR.to_owned(),
                                    text,
                                }];
                                write_lines!($db, $conn, &id, line, last);
                                sqlx::query(sql::SET_DROPPED)
                                    .bind(dropped(last))
                                    .bind(&id)
                                    .execute(&mut *$conn)
                                    .await?;
                            }
                        }};
                    }
                    match tx.conn() {
                        TxConn::Sqlite(c) => run!(sqlx::Sqlite, c),
                        TxConn::Postgres(c) => run!(sqlx::Postgres, c),
                    }
                    Ok(true)
                })
            })
            .await
    }

    async fn lines(&self, id: &str, after: i64, limit: i64) -> Result<Vec<JobLogRow>, DbError> {
        macro_rules! run {
            ($e:expr) => {
                sqlx::query_as(sql::LINES)
                    .bind(id)
                    .bind(after)
                    .bind(limit)
                    .fetch_all($e)
                    .await?
            };
        }
        Ok(match &self.db {
            Db::Sqlite(p) => run!(&p.reader),
            Db::Postgres(p) => run!(&p.pool),
        })
    }
}
