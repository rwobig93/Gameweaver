//! The Steam branch a game's servers are installed from.
//!
//! The default profile of a game names it per operating system. `SteamCMD` keeps a server on the
//! branch it was installed from until it is told another one, so a game that goes back to the
//! default branch has to name that one from then on.

use gw_db::Db;
use gw_db::repo::games::GameRow;
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use gw_db::repo::steam_branches::{SqlSteamBranchRepo, SteamBranchRepo, SteamBranchRow};
use gw_gamedef::{Definition, Os, PerSystem};

use super::client::{AppInfo, DEFAULT_BRANCH};
use crate::catalog::systems::Systems;

const ALL: [Os; 2] = [Os::Windows, Os::Linux];

const fn name(os: Os) -> &'static str {
    match os {
        Os::Windows => "windows",
        Os::Linux => "linux",
    }
}

/// A new build of a branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchBuild {
    /// The hosts that get it.
    pub os: Os,
    /// Name of the branch.
    pub branch: String,
    /// The build before; empty for the first one.
    pub from: String,
    /// The build now.
    pub to: String,
}

/// What a check of the branches found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchCheck {
    /// The branches with a new build.
    pub news: Vec<BranchBuild>,
    /// A branch that is not listed or has a password.
    pub refused: Option<String>,
}

/// The branches of one Steam game.
#[derive(Debug, Clone)]
pub struct SteamBranches {
    repo: SqlSteamBranchRepo,
    game_id: String,
    systems: Systems,
    wanted: PerSystem,
}

impl SteamBranches {
    /// The branches the default profile of `game` names.
    pub async fn of(db: &Db, game: &GameRow) -> anyhow::Result<Self> {
        let mut wanted = PerSystem::default();
        if let Some(id) = &game.default_profile_id {
            let row = SqlProfileRepo::new(db.clone()).get(id).await?;
            let definition = Definition::from_json(&row.definition_json)?;
            wanted = definition.steam_branch.unwrap_or_default();
        }
        Ok(Self {
            repo: SqlSteamBranchRepo::new(db.clone()),
            game_id: game.id.clone(),
            systems: Systems::of(game),
            wanted,
        })
    }

    /// The branch an install or update on a host with `os` has to name, which is remembered.
    /// `None` for a game that always was on the default branch.
    pub async fn for_install(&self, os: Os) -> anyhow::Result<Option<String>> {
        if let Some(branch) = self.wanted.for_os(os) {
            self.repo.note(&self.game_id, name(os), branch).await?;
            return Ok(Some(branch.to_owned()));
        }
        let known = self.repo.list(&self.game_id).await?;
        let left = known.iter().any(|row| row.os == name(os));
        Ok(left.then(|| DEFAULT_BRANCH.to_owned()))
    }

    /// The newest known build for hosts with `os`, whose default branch is at `default`.
    pub async fn newest(&self, os: Os, default: &str) -> anyhow::Result<Option<String>> {
        let build = match self.wanted.for_os(os) {
            None => Some(default.to_owned()),
            Some(branch) => {
                let known = self.repo.list(&self.game_id).await?;
                let mut known = known.into_iter();
                known
                    .find(|row| row.os == name(os) && row.branch == branch)
                    .map(|row| row.build_id)
            }
        };
        Ok(build.filter(|build| !build.is_empty()))
    }

    /// Whether servers on some supported system get the default branch.
    pub fn uses_default(&self) -> bool {
        let Systems { windows, linux } = self.systems;
        ALL.iter()
            .zip([windows, linux])
            .any(|(os, supported)| supported && self.wanted.for_os(*os).is_none())
    }

    /// Store the builds that `info` lists for the branches in use and answer the new ones.
    pub async fn check(&self, info: &AppInfo, at: &str) -> anyhow::Result<BranchCheck> {
        let known = self.repo.list(&self.game_id).await?;
        let mut check = BranchCheck::default();
        for os in ALL {
            let Some(branch) = self.wanted.for_os(os) else {
                continue;
            };
            let listed = info.branches.get(branch);
            let Some(found) = listed.filter(|b| !b.password && !b.build_id.is_empty()) else {
                check.refused.get_or_insert_with(|| branch.to_owned());
                continue;
            };
            let before = known
                .iter()
                .find(|row| row.os == name(os) && row.branch == branch)
                .map_or("", |row| &row.build_id);
            self.repo
                .record(&SteamBranchRow {
                    game_id: self.game_id.clone(),
                    os: name(os).to_owned(),
                    branch: branch.to_owned(),
                    build_id: found.build_id.clone(),
                    checked_at: Some(at.to_owned()),
                })
                .await?;
            if before != found.build_id {
                check.news.push(BranchBuild {
                    os,
                    branch: branch.to_owned(),
                    from: before.to_owned(),
                    to: found.build_id.clone(),
                });
            }
        }
        Ok(check)
    }
}
