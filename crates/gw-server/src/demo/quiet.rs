//! Keeps the demo server from contacting the internet: game art from Steam and the
//! catalog sync are off and every job that asks another service is disabled.

use anyhow::Context;
use gw_db::Db;
use gw_db::repo::job_runs::{JobRunRepo, JobSettingRow, SqlJobRunRepo};
use gw_db::repo::settings::{SettingRepo, SettingRow, SqlSettingRepo};

use super::clock::DemoClock;
use crate::catalog::repo_sync::SOURCE_SETTING;
use crate::catalog::steam::settings::IMAGES_ENABLED_SETTING;

/// The jobs that reach out of the server.
pub(super) const ONLINE_JOBS: [&str; 9] = [
    "catalog.sync",
    "catalog.upstream",
    "games.images",
    "manual.version_check",
    "mods.update_check",
    "steam.sync",
    "steam.version_check",
    "updates.check",
    "updates.woven_auto_rollout",
];

pub(super) async fn apply(db: &Db, clock: DemoClock) -> anyhow::Result<()> {
    let off = |key: &str, value: &str| SettingRow {
        key: key.to_owned(),
        value_json: Some(value.to_owned()),
        secret_id: None,
        version: 1,
        updated_by: None,
        updated_at: clock.text(),
    };
    let rows = [
        off(IMAGES_ENABLED_SETTING, "false"),
        off(SOURCE_SETTING, r#""off""#),
    ];
    let settings = SqlSettingRepo::new(db.clone());
    db.tx(move |tx| {
        Box::pin(async move {
            for row in &rows {
                settings.upsert_in(tx, row).await?;
            }
            Ok(())
        })
    })
    .await
    .context("cannot turn off the Steam images and the catalog")?;
    let jobs = SqlJobRunRepo::new(db.clone());
    for job in ONLINE_JOBS {
        jobs.upsert_setting(&JobSettingRow {
            job: job.to_owned(),
            enabled: false,
            schedule_override: None,
            updated_at: clock.text(),
        })
        .await
        .with_context(|| format!("cannot disable the job {job}"))?;
    }
    Ok(())
}
