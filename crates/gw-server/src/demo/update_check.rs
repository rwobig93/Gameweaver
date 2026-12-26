//! The result of an update check that already ran, so the updates page shows one without the
//! server asking anyone.

use std::path::Path;

use anyhow::Context;

use super::RELEASE;
use super::clock::DemoClock;
use crate::config::ServerConfig;
use crate::updates::UpdatePaths;
use crate::updates::check::{CheckCache, LatestRelease, UpdateCheckResult};

pub(super) fn record(config: &Path, clock: DemoClock) -> anyhow::Result<()> {
    let config = ServerConfig::load(Some(config)).context("cannot read the server config")?;
    let cache = CheckCache {
        checked_at: Some(clock.ago(180)),
        result: Some(UpdateCheckResult::UpToDate),
        latest: Some(LatestRelease {
            version: RELEASE.to_owned(),
            released_at: clock.ago(9 * 24 * 60),
            notes_url: None,
        }),
        ..CheckCache::default()
    };
    super::write_private(
        &UpdatePaths::for_config(&config).check_cache(),
        &serde_json::to_vec_pretty(&cache)?,
    )
}
