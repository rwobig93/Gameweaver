//! Database start-up and the readiness probe.

use gw_db::{Db, DbConfig, DbError};

use crate::app::{ProbeFuture, ReadinessProbe};
use crate::config::ServerConfig;

/// Connection settings for `config`: `database.url` (or the contents of `database.url_file`),
/// else a SQLite file in the data directory.
pub fn db_config(config: &ServerConfig) -> DbConfig {
    DbConfig {
        url: config.database_url(),
        max_connections: config.database.max_connections,
        ..DbConfig::new("")
    }
}

/// Connect and apply pending migrations; the pools are closed again when migration fails.
///
/// Errors never contain the URL. [`DbError::SchemaNewer`] means the database was migrated by
/// a newer server and this one must not run against it; [`DbError::SchemaReplaced`] that a
/// fresh installation is needed.
pub async fn open(config: &ServerConfig) -> Result<Db, DbError> {
    let db = Db::connect(&db_config(config)).await?;
    if let Err(error) = db.migrate().await {
        db.close().await;
        return Err(error);
    }
    Ok(db)
}

/// Readiness probe that pings the database.
#[derive(Debug, Clone)]
pub struct DbProbe(pub Db);

impl ReadinessProbe for DbProbe {
    fn name(&self) -> &'static str {
        "database"
    }

    fn check(&self) -> ProbeFuture {
        let db = self.0.clone();
        Box::pin(async move { db.ping().await.map_err(|e| e.to_string()) })
    }
}
