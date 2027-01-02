//! The game catalog: games, their metadata and version history.
//!
//! Timestamps are fixed-width RFC 3339 UTC text supplied by the caller. A game and its
//! metadata row are always written together, so reads join the two tables.

use std::future::Future;

use crate::{Db, DbError, Tx, TxConn};

/// One game with its metadata.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct GameRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// Name shown in the UI.
    pub name: String,
    /// Unique URL-safe name.
    pub slug: String,
    /// Free text.
    pub description: String,
    /// `steam` or `manual`.
    pub source_kind: String,
    /// Steam app id of the game itself.
    pub steam_app_id: Option<i64>,
    /// Steam app id of the dedicated server; required for Steam games.
    pub steam_server_app_id: Option<i64>,
    /// A Windows build exists.
    pub supports_windows: bool,
    /// A Linux build exists.
    pub supports_linux: bool,
    /// Newest known version; empty before the first check.
    pub latest_version: String,
    /// When the newest version was last checked.
    pub latest_version_checked_at: Option<String>,
    /// Profile new servers start from.
    pub default_profile_id: Option<String>,
    /// Cover image URL; empty when none.
    pub cover_image_url: String,
    /// Header image URL; empty when none.
    pub header_image_url: String,
    /// Store page URL; empty when none.
    pub store_url: String,
    /// Creation time.
    pub created_at: String,
    /// Last change.
    pub updated_at: String,
    /// Developers as a JSON array of text.
    pub developers: String,
    /// Publishers as a JSON array of text.
    pub publishers: String,
    /// Genres as a JSON array of text.
    pub genres: String,
}

/// The game and its default profile belong to this instance.
pub const MANAGED_LOCAL: &str = "local";
/// The game follows an entry of the game catalog.
pub const MANAGED_CATALOG: &str = "catalog";
/// The game follows the upstream of `catalog.upstream_url`.
pub const MANAGED_UPSTREAM: &str = "upstream";

/// Who writes a game's default profile.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct GameManager {
    /// [`MANAGED_LOCAL`], [`MANAGED_CATALOG`] or [`MANAGED_UPSTREAM`].
    pub managed_by: String,
    /// Entry the game follows; null for a local game.
    pub catalog_entry_id: Option<String>,
}

impl GameManager {
    /// A game that belongs to this instance.
    pub fn local() -> Self {
        Self {
            managed_by: MANAGED_LOCAL.to_owned(),
            catalog_entry_id: None,
        }
    }

    /// A game that follows `entry_id` of `managed_by`.
    pub fn linked(managed_by: &str, entry_id: &str) -> Self {
        Self {
            managed_by: managed_by.to_owned(),
            catalog_entry_id: Some(entry_id.to_owned()),
        }
    }

    /// Whether the default profile belongs to a catalog.
    pub fn is_linked(&self) -> bool {
        self.managed_by != MANAGED_LOCAL
    }
}

/// One row of `game_versions`.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct GameVersionRow {
    /// Row id (`UUIDv7`).
    pub id: String,
    /// The game.
    pub game_id: String,
    /// Version text.
    pub version: String,
    /// Build id; empty when the source has none.
    pub build_id: String,
    /// When the version was detected.
    pub detected_at: String,
    /// `steam`, `manual_url`, `manual_upload` or `manual`.
    pub source: String,
    /// Free text.
    pub notes: String,
    /// The version the game is at now.
    pub is_current: bool,
}

/// Sort columns of [`GameRepo::list`]; each maps to a fixed column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameSort {
    /// Name, case-insensitive.
    Name,
    /// Creation time.
    CreatedAt,
    /// Last change.
    UpdatedAt,
    /// Source kind.
    Source,
}

impl GameSort {
    fn column(self) -> &'static str {
        match self {
            Self::Name => "LOWER(g.name)",
            Self::CreatedAt => "g.created_at",
            Self::UpdatedAt => "g.updated_at",
            Self::Source => "g.source_kind",
        }
    }
}

/// Which games [`GameRepo::list`] returns and in what order.
#[derive(Debug, Clone)]
pub struct GameQuery {
    /// Case-insensitive match on name or slug.
    pub q: Option<String>,
    /// `steam` or `manual`.
    pub source_kind: Option<String>,
    /// Only games with a Windows build.
    pub windows: bool,
    /// Only games with a Linux build.
    pub linux: bool,
    /// Keep (`true`) or drop (`false`) these ids.
    pub ids: Option<(bool, Vec<String>)>,
    /// Sort column.
    pub sort: GameSort,
    /// Descending order.
    pub descending: bool,
    /// Rows to skip.
    pub offset: u64,
    /// Rows to return.
    pub limit: u64,
}

/// Storage for the catalog.
pub trait GameRepo: Send + Sync {
    /// Insert a game and its metadata; [`DbError::Conflict`] when the id or slug exists.
    fn create_in(
        &self,
        tx: &mut Tx,
        game: &GameRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Replace every editable column of a game and its metadata. An image link is dropped while the
    /// game has an uploaded image of that kind, so a row read before the upload cannot bring the
    /// link back; to set a link, delete the upload first in the same transaction.
    /// [`DbError::NotFound`] when the id is unknown, [`DbError::Conflict`] on a slug clash and
    /// [`DbError::SystemInUse`] when the game would lose a system that a host of its servers runs.
    fn update_in(
        &self,
        tx: &mut Tx,
        game: &GameRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// One game; [`DbError::NotFound`] when the id is unknown.
    fn get(&self, id: &str) -> impl Future<Output = Result<GameRow, DbError>> + Send;
    /// [`Self::get`] inside `tx`.
    fn get_in(
        &self,
        tx: &mut Tx,
        id: &str,
    ) -> impl Future<Output = Result<GameRow, DbError>> + Send;
    /// A page of games and the number of games matching the query.
    fn list(
        &self,
        query: &GameQuery,
    ) -> impl Future<Output = Result<(Vec<GameRow>, u64), DbError>> + Send;
    /// Who manages a game; [`DbError::NotFound`] when the id is unknown.
    fn manager(&self, id: &str) -> impl Future<Output = Result<GameManager, DbError>> + Send;
    /// Who manages a game, which cannot change until `tx` ends.
    fn manager_in(
        &self,
        tx: &mut Tx,
        id: &str,
    ) -> impl Future<Output = Result<GameManager, DbError>> + Send;
    /// The linked games with their managers, by game id.
    fn linked(&self) -> impl Future<Output = Result<Vec<(String, GameManager)>, DbError>> + Send;
    /// Ids of the games someone unlinked. They are local, and stay so until they are linked again.
    fn unlinked(&self) -> impl Future<Output = Result<Vec<String>, DbError>> + Send;
    /// Whether someone unlinked a game, inside `tx`.
    fn unlinked_in(
        &self,
        tx: &mut Tx,
        id: &str,
    ) -> impl Future<Output = Result<bool, DbError>> + Send;
    /// The entries that the unlinked games followed last, by game id.
    fn former(&self) -> impl Future<Output = Result<Vec<(String, GameManager)>, DbError>> + Send;
    /// The entry that a game followed last when it is unlinked, inside `tx`.
    fn former_in(
        &self,
        tx: &mut Tx,
        id: &str,
    ) -> impl Future<Output = Result<Option<GameManager>, DbError>> + Send;
    /// Change who manages a game. Making it local marks it as unlinked and keeps the entry it
    /// followed as the former one; linking it forgets that. [`DbError::NotFound`] when the id is
    /// unknown, [`DbError::Conflict`] when another game follows the entry.
    fn set_manager_in(
        &self,
        tx: &mut Tx,
        id: &str,
        manager: &GameManager,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Every pair of a game and the operating system of a host that has servers of it.
    fn systems_in_use(&self)
    -> impl Future<Output = Result<Vec<(String, String)>, DbError>> + Send;
    /// Delete a game with its metadata and versions; [`DbError::NotFound`] when unknown.
    fn delete_in(&self, tx: &mut Tx, id: &str) -> impl Future<Output = Result<(), DbError>> + Send;
    /// A game's versions, newest detection first.
    fn versions(
        &self,
        game_id: &str,
    ) -> impl Future<Output = Result<Vec<GameVersionRow>, DbError>> + Send;
    /// Record a version as the game's current one: earlier rows stop being current and the
    /// game's `latest_version` and check time follow. [`DbError::NotFound`] when the game is
    /// unknown.
    fn record_version_in(
        &self,
        tx: &mut Tx,
        version: &GameVersionRow,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
    /// Set only the time of the game's last successful version check;
    /// [`DbError::NotFound`] when the game is unknown.
    fn mark_checked_in(
        &self,
        tx: &mut Tx,
        game_id: &str,
        at: &str,
    ) -> impl Future<Output = Result<(), DbError>> + Send;
}

/// [`GameRepo`] on the configured SQLite or PostgreSQL database.
#[derive(Debug, Clone)]
pub struct SqlGameRepo {
    db: Db,
}

impl SqlGameRepo {
    /// Repository over `db`.
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    /// The managers that `query` names by game id.
    async fn managers(&self, query: &'static str) -> Result<Vec<(String, GameManager)>, DbError> {
        let rows: Vec<(String, String, Option<String>)> = match &self.db {
            Db::Sqlite(p) => sqlx::query_as(query).fetch_all(&p.reader).await?,
            Db::Postgres(p) => sqlx::query_as(query).fetch_all(&p.pool).await?,
        };
        Ok(rows
            .into_iter()
            .map(|(id, managed_by, catalog_entry_id)| {
                let manager = GameManager {
                    managed_by,
                    catalog_entry_id,
                };
                (id, manager)
            })
            .collect())
    }
}

macro_rules! columns {
    () => {
        "g.id, g.name, g.slug, g.description, g.source_kind, g.steam_app_id, \
         g.steam_server_app_id, g.supports_windows, g.supports_linux, g.latest_version, \
         g.latest_version_checked_at, g.default_profile_id, g.cover_image_url, \
         g.header_image_url, g.store_url, g.created_at, g.updated_at, \
         m.developers, m.publishers, m.genres"
    };
}

mod sql {
    pub const INSERT: &str = "INSERT INTO games (id, name, slug, description, source_kind, \
        steam_app_id, steam_server_app_id, supports_windows, supports_linux, latest_version, \
        latest_version_checked_at, default_profile_id, cover_image_url, header_image_url, \
        store_url, created_at, updated_at) \
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)";
    pub const INSERT_META: &str = "INSERT INTO game_metadata (game_id, developers, publishers, \
        genres) VALUES ($1, $2, $3, $4)";
    pub const SYSTEMS_SQLITE: &str =
        "SELECT supports_windows, supports_linux FROM games WHERE id = $1";
    /// The lock orders this change and a create that reads the systems with `FOR SHARE`: the later
    /// one sees what the other wrote.
    pub const SYSTEMS_PG: &str =
        "SELECT supports_windows, supports_linux FROM games WHERE id = $1 FOR UPDATE";
    pub const RUNS_ON: &str = "SELECT EXISTS (SELECT 1 FROM game_servers s \
        JOIN hosts h ON h.id = s.host_id WHERE s.game_id = $1 AND h.os = $2)";
    pub const SYSTEMS_IN_USE: &str = "SELECT DISTINCT s.game_id, h.os FROM game_servers s \
        JOIN hosts h ON h.id = s.host_id";
    pub const UPDATE: &str = "UPDATE games SET name = $2, slug = $3, description = $4, \
        source_kind = $5, steam_app_id = $6, steam_server_app_id = $7, supports_windows = $8, \
        supports_linux = $9, latest_version = $10, latest_version_checked_at = $11, \
        default_profile_id = $12, cover_image_url = $13, header_image_url = $14, \
        store_url = $15, updated_at = $16 WHERE id = $1";
    /// A statement of its own: it runs while the row is locked by [`UPDATE`], so on PostgreSQL it
    /// also sees an upload that was committed while the update waited for that lock.
    pub const DROP_SHADOWED_LINKS: &str = "UPDATE games SET \
        cover_image_url = CASE WHEN EXISTS (SELECT 1 FROM game_image_uploads u \
            WHERE u.game_id = games.id AND u.kind = 'cover') THEN '' ELSE cover_image_url END, \
        header_image_url = CASE WHEN EXISTS (SELECT 1 FROM game_image_uploads u \
            WHERE u.game_id = games.id AND u.kind = 'header') THEN '' ELSE header_image_url END \
        WHERE id = $1 AND (cover_image_url <> '' OR header_image_url <> '')";
    pub const UPDATE_META: &str = "UPDATE game_metadata SET developers = $2, publishers = $3, \
        genres = $4 WHERE game_id = $1";
    pub const GET: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM games g JOIN game_metadata m ON m.game_id = g.id WHERE g.id = $1"
    );
    pub const MANAGER: &str = "SELECT managed_by, catalog_entry_id FROM games WHERE id = $1";
    pub const MANAGER_PG: &str =
        "SELECT managed_by, catalog_entry_id FROM games WHERE id = $1 FOR UPDATE";
    pub const LINKED: &str = "SELECT id, managed_by, catalog_entry_id FROM games \
        WHERE managed_by <> 'local' ORDER BY id";
    pub const UNLINKED: &str = "SELECT id FROM games WHERE unlinked ORDER BY id";
    pub const IS_UNLINKED: &str = "SELECT unlinked FROM games WHERE id = $1";
    pub const SET_MANAGER: &str = "UPDATE games SET managed_by = $2, catalog_entry_id = $3, \
        unlinked = ($3 IS NULL), \
        former_managed_by = CASE WHEN $3 IS NOT NULL THEN NULL \
            WHEN managed_by <> 'local' THEN managed_by ELSE former_managed_by END, \
        former_entry_id = CASE WHEN $3 IS NOT NULL THEN NULL \
            WHEN managed_by <> 'local' THEN catalog_entry_id ELSE former_entry_id END, \
        updated_at = $4 WHERE id = $1";
    pub const FORMER: &str = "SELECT id, former_managed_by, former_entry_id FROM games \
        WHERE former_entry_id IS NOT NULL ORDER BY id";
    pub const FORMER_OF: &str = "SELECT former_managed_by AS managed_by, \
        former_entry_id AS catalog_entry_id FROM games \
        WHERE id = $1 AND former_entry_id IS NOT NULL";
    pub const DELETE: &str = "DELETE FROM games WHERE id = $1";
    pub const VERSIONS: &str = "SELECT id, game_id, version, build_id, detected_at, source, \
        notes, is_current FROM game_versions WHERE game_id = $1 \
        ORDER BY detected_at DESC, id DESC";
    pub const CLEAR_CURRENT: &str = "UPDATE game_versions SET is_current = FALSE \
        WHERE game_id = $1 AND is_current";
    pub const INSERT_VERSION: &str = "INSERT INTO game_versions (id, game_id, version, \
        build_id, detected_at, source, notes, is_current) VALUES ($1, $2, $3, $4, $5, $6, $7, TRUE)";
    pub const SET_LATEST: &str = "UPDATE games SET latest_version = $2, \
        latest_version_checked_at = $3, updated_at = $3 WHERE id = $1";
    pub const SET_CHECKED: &str = "UPDATE games SET latest_version_checked_at = $2 WHERE id = $1";
}

fn one(affected: u64) -> Result<(), DbError> {
    if affected == 0 {
        Err(DbError::NotFound)
    } else {
        Ok(())
    }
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

/// The `WHERE` clause of a query and its text parameters, in placeholder order. Only fixed
/// fragments and `$n` placeholders go into the clause; request values are always bound.
fn filter(query: &GameQuery) -> (String, Vec<String>) {
    let mut clauses: Vec<String> = Vec::new();
    let mut binds: Vec<String> = Vec::new();
    if let Some(term) = &query.q {
        binds.push(like_pattern(term));
        let n = binds.len();
        clauses.push(format!(
            "(LOWER(g.name) LIKE ${n} ESCAPE '\\' OR LOWER(g.slug) LIKE ${n} ESCAPE '\\')"
        ));
    }
    if let Some(kind) = &query.source_kind {
        binds.push(kind.clone());
        clauses.push(format!("g.source_kind = ${}", binds.len()));
    }
    if query.windows {
        clauses.push("g.supports_windows = TRUE".to_owned());
    }
    if query.linux {
        clauses.push("g.supports_linux = TRUE".to_owned());
    }
    if let Some((keep, ids)) = &query.ids {
        if ids.is_empty() {
            if *keep {
                clauses.push("1 = 0".to_owned());
            }
        } else {
            let marks: Vec<String> = ids
                .iter()
                .map(|id| {
                    binds.push(id.clone());
                    format!("${}", binds.len())
                })
                .collect();
            let op = if *keep { "IN" } else { "NOT IN" };
            clauses.push(format!("g.id {op} ({})", marks.join(", ")));
        }
    }
    let sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    (sql, binds)
}

macro_rules! bind_game {
    ($q:expr, $game:expr) => {
        $q.bind(&$game.id)
            .bind(&$game.name)
            .bind(&$game.slug)
            .bind(&$game.description)
            .bind(&$game.source_kind)
            .bind($game.steam_app_id)
            .bind($game.steam_server_app_id)
            .bind($game.supports_windows)
            .bind($game.supports_linux)
            .bind(&$game.latest_version)
            .bind(&$game.latest_version_checked_at)
            .bind(&$game.default_profile_id)
            .bind(&$game.cover_image_url)
            .bind(&$game.header_image_url)
            .bind(&$game.store_url)
    };
}

impl GameRepo for SqlGameRepo {
    async fn create_in(&self, tx: &mut Tx, game: &GameRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {{
                bind_game!(sqlx::query(sql::INSERT), game)
                    .bind(&game.created_at)
                    .bind(&game.updated_at)
                    .execute(&mut *$c)
                    .await?;
                sqlx::query(sql::INSERT_META)
                    .bind(&game.id)
                    .bind(&game.developers)
                    .bind(&game.publishers)
                    .bind(&game.genres)
                    .execute(&mut *$c)
                    .await?;
            }};
        }
        match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        }
        Ok(())
    }

    async fn update_in(&self, tx: &mut Tx, game: &GameRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr, $systems:expr) => {{
                let (windows, linux): (bool, bool) = sqlx::query_as($systems)
                    .bind(&game.id)
                    .fetch_one(&mut *$c)
                    .await?;
                for (system, dropped) in [
                    ("windows", windows && !game.supports_windows),
                    ("linux", linux && !game.supports_linux),
                ] {
                    if dropped
                        && sqlx::query_scalar::<_, bool>(sql::RUNS_ON)
                            .bind(&game.id)
                            .bind(system)
                            .fetch_one(&mut *$c)
                            .await?
                    {
                        return Err(DbError::SystemInUse(system));
                    }
                }
                let affected = bind_game!(sqlx::query(sql::UPDATE), game)
                    .bind(&game.updated_at)
                    .execute(&mut *$c)
                    .await?
                    .rows_affected();
                one(affected)?;
                sqlx::query(sql::DROP_SHADOWED_LINKS)
                    .bind(&game.id)
                    .execute(&mut *$c)
                    .await?;
                sqlx::query(sql::UPDATE_META)
                    .bind(&game.id)
                    .bind(&game.developers)
                    .bind(&game.publishers)
                    .bind(&game.genres)
                    .execute(&mut *$c)
                    .await?;
            }};
        }
        match tx.conn() {
            TxConn::Sqlite(c) => run!(c, sql::SYSTEMS_SQLITE),
            TxConn::Postgres(c) => run!(c, sql::SYSTEMS_PG),
        }
        Ok(())
    }

    async fn get(&self, id: &str) -> Result<GameRow, DbError> {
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

    async fn get_in(&self, tx: &mut Tx, id: &str) -> Result<GameRow, DbError> {
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query_as(sql::GET).bind(id).fetch_one(c).await?,
            TxConn::Postgres(c) => sqlx::query_as(sql::GET).bind(id).fetch_one(c).await?,
        })
    }

    async fn list(&self, query: &GameQuery) -> Result<(Vec<GameRow>, u64), DbError> {
        let (clause, binds) = filter(query);
        let from = " FROM games g JOIN game_metadata m ON m.game_id = g.id";
        let count_sql = format!("SELECT COUNT(*){from}{clause}");
        let list_sql = format!(
            "SELECT {}{from}{clause} ORDER BY {} {}, g.id LIMIT {} OFFSET {}",
            columns!(),
            query.sort.column(),
            if query.descending { "DESC" } else { "ASC" },
            query.limit,
            query.offset,
        );
        macro_rules! run {
            ($pool:expr) => {{
                let mut count = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(count_sql));
                let mut rows = sqlx::query_as::<_, GameRow>(sqlx::AssertSqlSafe(list_sql));
                for bind in &binds {
                    count = count.bind(bind);
                    rows = rows.bind(bind);
                }
                (count.fetch_one($pool).await?, rows.fetch_all($pool).await?)
            }};
        }
        let (total, rows) = match &self.db {
            Db::Sqlite(p) => run!(&p.reader),
            Db::Postgres(p) => run!(&p.pool),
        };
        Ok((rows, u64::try_from(total).unwrap_or(0)))
    }

    async fn manager(&self, id: &str) -> Result<GameManager, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::MANAGER)
                    .bind(id)
                    .fetch_one(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::MANAGER)
                    .bind(id)
                    .fetch_one(&p.pool)
                    .await?
            }
        })
    }

    async fn manager_in(&self, tx: &mut Tx, id: &str) -> Result<GameManager, DbError> {
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => sqlx::query_as(sql::MANAGER).bind(id).fetch_one(c).await?,
            TxConn::Postgres(c) => {
                sqlx::query_as(sql::MANAGER_PG)
                    .bind(id)
                    .fetch_one(c)
                    .await?
            }
        })
    }

    async fn linked(&self) -> Result<Vec<(String, GameManager)>, DbError> {
        self.managers(sql::LINKED).await
    }

    async fn former(&self) -> Result<Vec<(String, GameManager)>, DbError> {
        self.managers(sql::FORMER).await
    }

    async fn former_in(&self, tx: &mut Tx, id: &str) -> Result<Option<GameManager>, DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query_as(sql::FORMER_OF)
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

    async fn unlinked(&self) -> Result<Vec<String>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_scalar(sql::UNLINKED)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => sqlx::query_scalar(sql::UNLINKED).fetch_all(&p.pool).await?,
        })
    }

    async fn unlinked_in(&self, tx: &mut Tx, id: &str) -> Result<bool, DbError> {
        Ok(match tx.conn() {
            TxConn::Sqlite(c) => {
                sqlx::query_scalar(sql::IS_UNLINKED)
                    .bind(id)
                    .fetch_one(c)
                    .await?
            }
            TxConn::Postgres(c) => {
                sqlx::query_scalar(sql::IS_UNLINKED)
                    .bind(id)
                    .fetch_one(c)
                    .await?
            }
        })
    }

    async fn set_manager_in(
        &self,
        tx: &mut Tx,
        id: &str,
        manager: &GameManager,
        at: &str,
    ) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::SET_MANAGER)
                    .bind(id)
                    .bind(&manager.managed_by)
                    .bind(&manager.catalog_entry_id)
                    .bind(at)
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

    async fn systems_in_use(&self) -> Result<Vec<(String, String)>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::SYSTEMS_IN_USE)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::SYSTEMS_IN_USE)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn delete_in(&self, tx: &mut Tx, id: &str) -> Result<(), DbError> {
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

    async fn versions(&self, game_id: &str) -> Result<Vec<GameVersionRow>, DbError> {
        Ok(match &self.db {
            Db::Sqlite(p) => {
                sqlx::query_as(sql::VERSIONS)
                    .bind(game_id)
                    .fetch_all(&p.reader)
                    .await?
            }
            Db::Postgres(p) => {
                sqlx::query_as(sql::VERSIONS)
                    .bind(game_id)
                    .fetch_all(&p.pool)
                    .await?
            }
        })
    }

    async fn record_version_in(&self, tx: &mut Tx, v: &GameVersionRow) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {{
                sqlx::query(sql::CLEAR_CURRENT)
                    .bind(&v.game_id)
                    .execute(&mut *$c)
                    .await?;
                sqlx::query(sql::INSERT_VERSION)
                    .bind(&v.id)
                    .bind(&v.game_id)
                    .bind(&v.version)
                    .bind(&v.build_id)
                    .bind(&v.detected_at)
                    .bind(&v.source)
                    .bind(&v.notes)
                    .execute(&mut *$c)
                    .await?;
                sqlx::query(sql::SET_LATEST)
                    .bind(&v.game_id)
                    .bind(&v.version)
                    .bind(&v.detected_at)
                    .execute(&mut *$c)
                    .await?
                    .rows_affected()
            }};
        }
        one(match tx.conn() {
            TxConn::Sqlite(c) => run!(c),
            TxConn::Postgres(c) => run!(c),
        })
    }

    async fn mark_checked_in(&self, tx: &mut Tx, game_id: &str, at: &str) -> Result<(), DbError> {
        macro_rules! run {
            ($c:expr) => {
                sqlx::query(sql::SET_CHECKED)
                    .bind(game_id)
                    .bind(at)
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
}
