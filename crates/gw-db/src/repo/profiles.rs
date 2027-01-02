//! Profiles: game default definitions, shared overlays and per-server overrides.
//!
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller. `definition_json`
//! holds a definition for the `default` kind and an overlay for the others; this layer stores
//! it as given and the API validates it. A game has at most one `default` profile, and
//! `games.default_profile_id` follows it. The default profile of a game that a catalog manages is
//! written through [`ProfileRepo::write_managed_default_in`] only; every other write of it fails
//! with [`DbError::GameLinked`].

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// Kind of the one profile per game that holds the full definition.
pub const KIND_DEFAULT: &str = "default";
/// Kind of a profile servers can inherit from.
pub const KIND_SHARED: &str = "shared";
/// Kind of a profile that belongs to one server.
pub const KIND_SERVER: &str = "server";

/// Origin of a profile created natively.
pub const ORIGIN_NATIVE: &str = "native";
/// Origin of a profile converted from an original `GameWeaver` export.
pub const ORIGIN_LEGACY: &str = "legacy";

/// One profile.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ProfileRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// The game the profile belongs to.
    pub game_id: String,
    /// `default`, `shared` or `server`.
    pub kind: String,
    /// Name shown in the UI.
    pub name: String,
    /// The account that created it; null once that account is gone.
    pub owner_id: Option<String>,
    /// A shared profile no server uses may be removed by the cleanup job.
    pub allow_auto_delete: bool,
    /// `native`, or `legacy` for a conversion of an original `GameWeaver` export.
    pub origin: String,
    /// A converted profile stays marked until someone with the edit right has reviewed it.
    pub review_required: bool,
    /// The definition or overlay as JSON.
    pub definition_json: String,
    /// Schema version of the document.
    pub schema_version: i64,
    /// Optimistic concurrency counter, bumped by every update.
    pub version: i64,
    /// Creation time.
    pub created_at: String,
    /// Last change.
    pub updated_at: String,
}

/// A profile without its document, for lists.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ProfileSummaryRow {
    /// Row id.
    pub id: String,
    /// The game the profile belongs to.
    pub game_id: String,
    /// `default`, `shared` or `server`.
    pub kind: String,
    /// Name shown in the UI.
    pub name: String,
    /// The account that created it.
    pub owner_id: Option<String>,
    /// A shared profile no server uses may be removed by the cleanup job.
    pub allow_auto_delete: bool,
    /// `native` or `legacy`.
    pub origin: String,
    /// Whether the profile still needs a review.
    pub review_required: bool,
    /// Schema version of the document.
    pub schema_version: i64,
    /// Optimistic concurrency counter.
    pub version: i64,
    /// Size of the stored document in bytes.
    pub size_bytes: i64,
    /// Servers that use the profile; see [`ProfileRepo::ids_in_use`].
    pub server_count: i64,
    /// Creation time.
    pub created_at: String,
    /// Last change.
    pub updated_at: String,
}

/// Sort columns of [`ProfileRepo::list`]; each maps to a fixed column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileSort {
    /// Name, case-insensitive.
    Name,
    /// Creation time.
    CreatedAt,
    /// Last change.
    UpdatedAt,
    /// Kind.
    Kind,
}

impl ProfileSort {
    fn column(self) -> &'static str {
        match self {
            Self::Name => "LOWER(name)",
            Self::CreatedAt => "created_at",
            Self::UpdatedAt => "updated_at",
            Self::Kind => "kind",
        }
    }
}

/// Which profiles [`ProfileRepo::list`] returns and in what order.
#[derive(Debug, Clone)]
pub struct ProfileQuery {
    /// Case-insensitive match on the name.
    pub q: Option<String>,
    /// Only profiles of this game.
    pub game_id: Option<String>,
    /// Only profiles of this kind.
    pub kind: Option<String>,
    /// Sort column.
    pub sort: ProfileSort,
    /// Descending order.
    pub descending: bool,
}

/// Storage for profiles.
pub trait ProfileRepo: Send + Sync {
    /// Insert a profile. A `default` profile also becomes the game's `default_profile_id`.
    /// [`DbError::Conflict`] when the id exists, the game does not, or the game already has a
    /// default profile, [`DbError::GameLinked`] for the default of a linked game.
    fn create_in(
        &self,
        tx: &mut Tx,
        profile: &ProfileRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Replace name, auto-delete flag, origin, review mark, document, schema version and update
    /// time of the profile when its version is `expected_version`, and bump the version;
    /// [`DbError::VersionConflict`] otherwise. [`DbError::GameLinked`] for the default of a
    /// linked game.
    fn update_in(
        &self,
        tx: &mut Tx,
        profile: &ProfileRow,
        expected_version: i64,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Write the default profile of a game on behalf of its manager: insert it when the game has
    /// none (`expected_version` is `None`), otherwise like [`Self::update_in`]. The caller has
    /// checked with [`GameRepo::manager_in`](super::games::GameRepo::manager_in) that it manages
    /// the game.
    fn write_managed_default_in(
        &self,
        tx: &mut Tx,
        profile: &ProfileRow,
        expected_version: Option<i64>,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// The `shared` and `server` profiles of a game inside `tx`, with their documents.
    fn overlays_of_game_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
    ) -> impl Future<Output = Result<Vec<ProfileRow>, DbError>> + Send;
    /// One profile; [`DbError::NotFound`] when the id is unknown.
    fn get(&self, id: &str) -> impl Future<Output = Result<ProfileRow, DbError>> + Send;
    /// One profile inside `tx`.
    fn get_in(
        &self,
        tx: &mut Tx,
        id: &str,
    ) -> impl Future<Output = Result<ProfileRow, DbError>> + Send;
    /// The default profile of a game, if it has one.
    fn default_for_game(
        &self,
        game_id: &str,
    ) -> impl Future<Output = Result<Option<ProfileRow>, DbError>> + Send;
    /// The default profile of a game inside `tx`, if it has one.
    fn default_for_game_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
    ) -> impl Future<Output = Result<Option<ProfileRow>, DbError>> + Send;
    /// Every profile matching the query, without documents.
    fn list(
        &self,
        query: &ProfileQuery,
    ) -> impl Future<Output = Result<Vec<ProfileSummaryRow>, DbError>> + Send;
    /// Ids of the profiles at least one server uses: as its own or shared profile, or as the
    /// default profile of its game.
    fn ids_in_use(&self) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
    /// Delete a profile; the game's `default_profile_id` is cleared when it pointed here.
    /// [`DbError::NotFound`] when unknown, [`DbError::GameLinked`] for the default of a linked
    /// game.
    fn delete_in(&self, tx: &mut Tx, id: &str) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Ids of shared profiles that allow auto-delete and were last changed before `cutoff`,
    /// oldest first, at most `limit`.
    fn stale_auto_delete(
        &self,
        cutoff: &str,
        limit: u32,
    ) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
}

/// [`ProfileRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlProfileRepo {
    db: Db,
}

impl SqlProfileRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

/// One row per server and profile it uses. The list counts these rows and the delete check
/// reads them, so both follow one rule.
macro_rules! profile_uses {
    () => {
        "SELECT override_profile_id AS profile_id FROM game_servers \
         UNION ALL SELECT shared_profile_id FROM game_servers WHERE shared_profile_id IS NOT NULL \
         UNION ALL SELECT d.id FROM profiles d JOIN game_servers s ON s.game_id = d.game_id \
         WHERE d.kind = 'default'"
    };
}

mod sql {
    pub const IDS_IN_USE: &str = concat!(
        "SELECT DISTINCT profile_id FROM (",
        profile_uses!(),
        ") AS uses ORDER BY profile_id"
    );
    pub const INSERT: &str = "INSERT INTO profiles (id, game_id, kind, name, owner_id, \
        allow_auto_delete, origin, review_required, definition_json, schema_version, version, \
        created_at, updated_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)";
    pub const SET_DEFAULT: &str = "UPDATE games SET default_profile_id = $2 WHERE id = $1";
    pub const UPDATE: &str = "UPDATE profiles SET name = $2, allow_auto_delete = $3, \
        definition_json = $4, schema_version = $5, updated_at = $6, origin = $8, \
        review_required = $9, version = version + 1 WHERE id = $1 AND version = $7";
    pub const GET: &str = concat!(
        "SELECT id, game_id, kind, name, owner_id, allow_auto_delete, origin, review_required, ",
        "definition_json, schema_version, version, created_at, updated_at ",
        "FROM profiles WHERE id = $1"
    );
    pub const DEFAULT_FOR_GAME: &str = concat!(
        "SELECT id, game_id, kind, name, owner_id, allow_auto_delete, origin, review_required, ",
        "definition_json, schema_version, version, created_at, updated_at FROM profiles ",
        "WHERE game_id = $1 AND kind = 'default'"
    );
    pub const OVERLAYS_OF_GAME: &str = concat!(
        "SELECT id, game_id, kind, name, owner_id, allow_auto_delete, origin, review_required, ",
        "definition_json, schema_version, version, created_at, updated_at FROM profiles ",
        "WHERE game_id = $1 AND kind <> 'default' ORDER BY id"
    );
    pub const GAME_LOCAL: &str = "SELECT managed_by = 'local' FROM games WHERE id = $1";
    /// The lock keeps the game from being linked before this write commits.
    pub const GAME_LOCAL_PG: &str =
        "SELECT managed_by = 'local' FROM games WHERE id = $1 FOR UPDATE";
    pub const DEFAULT_OF: &str = "SELECT game_id FROM profiles WHERE id = $1 AND kind = 'default'";
    pub const DELETE: &str = "DELETE FROM profiles WHERE id = $1";
    pub const STALE: &str = "SELECT id FROM profiles WHERE kind = 'shared' \
        AND allow_auto_delete AND updated_at < $1 ORDER BY updated_at, id LIMIT $2";
}

/// `%term%` with the `LIKE` wildcards of `term` escaped, in lower case.
fn like_pattern(term: &str) -> String {
    let mut out = String::from("%");
    for c in term.to_lowercase().chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('%');
    out
}

/// The `WHERE` clause of a query and its parameters, in placeholder order. Only fixed
/// fragments and `$n` placeholders go into the clause; request values are always bound.
fn filter(query: &ProfileQuery) -> (String, Vec<String>) {
    let mut clauses: Vec<String> = Vec::new();
    let mut binds: Vec<String> = Vec::new();
    if let Some(term) = &query.q {
        binds.push(like_pattern(term));
        clauses.push(format!("LOWER(name) LIKE ${} ESCAPE '\\'", binds.len()));
    }
    if let Some(game) = &query.game_id {
        binds.push(game.clone());
        clauses.push(format!("game_id = ${}", binds.len()));
    }
    if let Some(kind) = &query.kind {
        binds.push(kind.clone());
        clauses.push(format!("kind = ${}", binds.len()));
    }
    let sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    (sql, binds)
}

fn one(affected: u64) -> Result<(), DbError> {
    if affected == 0 {
        Err(DbError::NotFound)
    } else {
        Ok(())
    }
}

/// [`DbError::GameLinked`] when a catalog manages the game. An unknown game passes: the write
/// itself reports it.
async fn check_local(tx: &mut Tx, game_id: &str) -> Result<(), DbError> {
    macro_rules! run {
        ($c:expr, $sql:expr) => {
            sqlx::query_scalar::<_, bool>($sql)
                .bind(game_id)
                .fetch_optional($c)
                .await?
        };
    }
    let local = match tx.conn() {
        TxConn::Sqlite(c) => run!(c, sql::GAME_LOCAL),
        TxConn::Postgres(c) => run!(c, sql::GAME_LOCAL_PG),
    };
    if local == Some(false) {
        Err(DbError::GameLinked)
    } else {
        Ok(())
    }
}

/// The game whose default profile `id` is, if it is one.
async fn default_of(tx: &mut Tx, id: &str) -> Result<Option<String>, DbError> {
    macro_rules! run {
        ($c:expr) => {
            sqlx::query_scalar(sql::DEFAULT_OF)
                .bind(id)
                .fetch_optional($c)
                .await?
        };
    }
    Ok(match tx.conn() {
        TxConn::Sqlite(c) => run!(c),
        TxConn::Postgres(c) => run!(c),
    })
}

impl SqlProfileRepo {
    async fn insert(tx: &mut Tx, p: &ProfileRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {{
                sqlx::query(sql::INSERT)
                    .bind(&p.id)
                    .bind(&p.game_id)
                    .bind(&p.kind)
                    .bind(&p.name)
                    .bind(&p.owner_id)
                    .bind(p.allow_auto_delete)
                    .bind(&p.origin)
                    .bind(p.review_required)
                    .bind(&p.definition_json)
                    .bind(p.schema_version)
                    .bind(p.version)
                    .bind(&p.created_at)
                    .bind(&p.updated_at)
                    .execute(&mut *$c)
                    .await?;
                if p.kind == KIND_DEFAULT {
                    sqlx::query(sql::SET_DEFAULT)
                        .bind(&p.game_id)
                        .bind(&p.id)
                        .execute(&mut *$c)
                        .await?;
                }
            }};
        }
        match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        }
        Ok(())
    }

    async fn update(tx: &mut Tx, p: &ProfileRow, expected_version: i64) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::UPDATE)
                    .bind(&p.id)
                    .bind(&p.name)
                    .bind(p.allow_auto_delete)
                    .bind(&p.definition_json)
                    .bind(p.schema_version)
                    .bind(&p.updated_at)
                    .bind(expected_version)
                    .bind(&p.origin)
                    .bind(p.review_required)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        let affected = match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        };
        DbError::expect_version_match(affected)
    }
}

impl ProfileRepo for SqlProfileRepo {
    async fn create_in(&self, tx: &mut Tx, p: &ProfileRow) -> Result<(), DbError> {
        if p.kind == KIND_DEFAULT {
            check_local(tx, &p.game_id).await?;
        }
        Self::insert(tx, p).await
    }

    async fn update_in(
        &self,
        tx: &mut Tx,
        p: &ProfileRow,
        expected_version: i64,
    ) -> Result<(), DbError> {
        if let Some(game) = default_of(tx, &p.id).await? {
            check_local(tx, &game).await?;
        }
        Self::update(tx, p, expected_version).await
    }

    async fn write_managed_default_in(
        &self,
        tx: &mut Tx,
        p: &ProfileRow,
        expected_version: Option<i64>,
    ) -> Result<(), DbError> {
        match expected_version {
            Some(version) => Self::update(tx, p, version).await,
            None => Self::insert(tx, p).await,
        }
    }

    async fn overlays_of_game_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
    ) -> Result<Vec<ProfileRow>, DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query_as(sql::OVERLAYS_OF_GAME)
                    .bind(game_id)
                    .fetch_all($c)
                    .await?
            };
        }
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }

    async fn get(&self, id: &str) -> Result<ProfileRow, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::GET)
                    .bind(id)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => sqlx::query_as(sql::GET).bind(id).fetch_one(&p.pool).await?,
        })
    }

    async fn get_in(&self, tx: &mut Tx, id: &str) -> Result<ProfileRow, DbError> {
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query_as(sql::GET).bind(id).fetch_one(c).await?,
            TxConn::Postgres(c) => sqlx::query_as(sql::GET).bind(id).fetch_one(c).await?,
        })
    }

    async fn default_for_game(&self, game_id: &str) -> Result<Option<ProfileRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::DEFAULT_FOR_GAME)
                    .bind(game_id)
                    .fetch_optional(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::DEFAULT_FOR_GAME)
                    .bind(game_id)
                    .fetch_optional(&p.pool)
                    .await?
            }
        })
    }

    async fn default_for_game_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
    ) -> Result<Option<ProfileRow>, DbError> {
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => {
                sqlx::query_as(sql::DEFAULT_FOR_GAME)
                    .bind(game_id)
                    .fetch_optional(c)
                    .await?
            }
            TxConn::Postgres(c) => {
                sqlx::query_as(sql::DEFAULT_FOR_GAME)
                    .bind(game_id)
                    .fetch_optional(c)
                    .await?
            }
        })
    }

    async fn list(&self, query: &ProfileQuery) -> Result<Vec<ProfileSummaryRow>, DbError> {
        let (clause, binds) = filter(query);
        let list_sql = format!(
            "SELECT id, game_id, kind, name, owner_id, allow_auto_delete, origin, \
             review_required, schema_version, version, CAST(length(definition_json) AS BIGINT) AS size_bytes, created_at, updated_at, \
             COALESCE(counted.servers, 0) AS server_count \
             FROM profiles LEFT JOIN (SELECT profile_id, COUNT(*) AS servers FROM ({}) AS uses \
             GROUP BY profile_id) AS counted ON counted.profile_id = profiles.id{clause} \
             ORDER BY {} {}, id",
            profile_uses!(),
            query.sort.column(),
            if query.descending { "DESC" } else { "ASC" },
        );
        macro_rules! run {
            ($pool:expr) => {{
                let mut rows =
                    sqlx::query_as::<_, ProfileSummaryRow>(sqlx::AssertSqlSafe(list_sql));
                for bind in &binds {
                    rows = rows.bind(bind);
                }
                rows.fetch_all($pool).await?
            }};
        }
        Ok(match &self.db {
            Db::Sqlite(p) => run!(&p.reader),
            Db::Postgres(p) => run!(&p.pool),
        })
    }

    async fn ids_in_use(&self) -> Result<Vec<String>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_scalar(sql::IDS_IN_USE)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_scalar(sql::IDS_IN_USE)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn delete_in(&self, tx: &mut Tx, id: &str) -> Result<(), DbError> {
        if let Some(game) = default_of(tx, id).await? {
            check_local(tx, &game).await?;
        }
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::DELETE)
                    .bind(id)
                    .execute($c)
                    .await?
                    .rows_affected()
            };
        }
        one(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }

    async fn stale_auto_delete(&self, cutoff: &str, limit: u32) -> Result<Vec<String>, DbError> {
        let limit = i64::from(limit);
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_scalar(sql::STALE)
                    .bind(cutoff)
                    .bind(limit)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_scalar(sql::STALE)
                    .bind(cutoff)
                    .bind(limit)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }
}
