//! Asking Steam for the texts of the games that follow a catalog: one request per Steam app, the
//! games that have servers first, again after 30 days.
//!
//! When Steam does not answer or wants fewer requests, the rest waits for the next run, like the
//! images.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use gw_common::net::NetError;
use gw_db::repo::game_steam_details::{SqlSteamDetailsRepo, SteamDetailsRepo, SteamDetailsRow};
use gw_db::repo::games::{GameRepo, GameRow, SqlGameRepo};
use tokio::time::timeout_at;

use super::refresh::{GIVE_UP_AFTER, Progress, RefreshRun};
use super::{GameImages, REFRESH_AFTER, RETRY_SOON, later, retry_after};
use crate::catalog::details::{Details, Texts};
use crate::catalog::steam::client::{SteamError, StoreLookup};
use crate::jobs::clock::stamp;

/// A Steam app with the games that are about it.
#[derive(Debug, Default)]
struct App {
    games: Vec<(String, Option<SteamDetailsRow>)>,
    has_servers: bool,
    /// When the first of its games is due; empty for a game that was never looked at.
    due_at: String,
}

/// Whether `error` says nothing about the app that was asked for, so it is asked for again soon.
fn is_silence(error: &SteamError) -> bool {
    match error {
        SteamError::RateLimited | SteamError::Status(429 | 500..=599) => true,
        SteamError::Net(error) => matches!(error, NetError::Timeout | NetError::Transport(_)),
        _ => false,
    }
}

/// Whether `error` says that the next question has no answer either.
fn is_end(error: &SteamError) -> bool {
    matches!(
        error,
        SteamError::RateLimited | SteamError::Status(429) | SteamError::Net(NetError::Transport(_))
    )
}

impl GameImages {
    /// Ask Steam for the texts that are missing or old and give them to the games. `first` are the
    /// ids of those that have servers.
    pub(super) async fn refresh_details(
        &self,
        run: &RefreshRun<'_>,
        games: &HashMap<String, GameRow>,
        first: &BTreeSet<String>,
        progress: &mut Progress,
    ) -> anyhow::Result<()> {
        let due = due(run, games, first).await?;
        if due.is_empty() || run.stopped() || progress.steam_down || !run.steam_enabled() {
            return Ok(());
        }
        run.progress.stage("details of games", Some(due.len()));
        let client = self.steam_client()?.for_run(run.progress, run.cancel);
        let details = Details::new(run.db, run.settings);
        let mut failed_in_a_row = 0;
        for (app_id, app) in due {
            if run.stopped() || !run.steam_enabled() {
                break;
            }
            // Steam may want a pause that outlasts the run.
            let asked = timeout_at(run.deadline.into(), client.store_details(app_id)).await;
            let answer = match asked {
                Ok(Err(SteamError::Canceled)) => break,
                Err(_) => {
                    progress.report.unanswered = true;
                    break;
                }
                Ok(answer) => answer,
            };
            let silent = answer.as_ref().is_err_and(is_silence);
            for (game_id, known) in &app.games {
                let row = next_row(game_id, app_id, known.as_ref(), &answer, run);
                details.settle(game_id, Some(row)).await?;
            }
            let (key, trouble) = match answer {
                Ok(answer) => {
                    failed_in_a_row = 0;
                    match answer {
                        StoreLookup::Found(_) => {
                            progress.report.details += 1;
                            ("read", None)
                        }
                        StoreLookup::Missing => ("not available", None),
                    }
                }
                Err(error) => {
                    failed_in_a_row += 1;
                    let names: Vec<&str> = (app.games.iter())
                        .filter_map(|(id, _)| games.get(id).map(|game| game.name.as_str()))
                        .collect();
                    run.progress
                        .warn(&format!("the details of {}: {error}", names.join(", ")));
                    tracing::debug!(app_id, %error, "cannot read the details of a game");
                    (
                        "failed",
                        (is_end(&error) || failed_in_a_row >= GIVE_UP_AFTER).then_some(error),
                    )
                }
            };
            progress.report.unanswered |= silent;
            progress.done(key, 1);
            if let Some(error) = trouble {
                progress.steam_down = true;
                progress.trouble(format!(
                    "cannot read the details of games at Steam: {error}"
                ));
                break;
            }
        }
        Ok(())
    }
}

/// The apps to ask about: those of games that follow a catalog, when one of the games never got an
/// answer about its app or the time for another one has come.
async fn due(
    run: &RefreshRun<'_>,
    games: &HashMap<String, GameRow>,
    first: &BTreeSet<String>,
) -> anyhow::Result<Vec<(i64, App)>> {
    let mut known: HashMap<String, SteamDetailsRow> = SqlSteamDetailsRepo::new(run.db.clone())
        .all()
        .await?
        .into_iter()
        .map(|row| (row.game_id.clone(), row))
        .collect();
    let mut apps: BTreeMap<i64, App> = BTreeMap::new();
    for (id, _) in SqlGameRepo::new(run.db.clone()).linked().await? {
        let Some(app_id) = games.get(&id).and_then(|game| game.steam_app_id) else {
            continue;
        };
        let row = known.remove(&id);
        let due_at = (row.as_ref())
            .filter(|row| row.steam_app_id == app_id)
            .map_or("", |row| &row.next_attempt_at);
        let app = apps.entry(app_id).or_default();
        if app.games.is_empty() || due_at < app.due_at.as_str() {
            due_at.clone_into(&mut app.due_at);
        }
        app.has_servers |= first.contains(&id);
        app.games.push((id, row));
    }
    let now = stamp(run.now);
    let mut due: Vec<(i64, App)> = apps
        .into_iter()
        .filter(|(_, app)| app.due_at <= now)
        .collect();
    // An app that gave no answer last time is later than those nobody asked about.
    due.sort_by(|(_, a), (_, b)| (!a.has_servers, &a.due_at).cmp(&(!b.has_servers, &b.due_at)));
    Ok(due)
}

/// What to store for a game after `answer`. Without a page the texts of an earlier one stay.
fn next_row(
    game_id: &str,
    app_id: i64,
    known: Option<&SteamDetailsRow>,
    answer: &Result<StoreLookup, SteamError>,
    run: &RefreshRun<'_>,
) -> SteamDetailsRow {
    let mut row = known
        .filter(|row| row.steam_app_id == app_id)
        .cloned()
        .unwrap_or_else(|| SteamDetailsRow {
            game_id: game_id.to_owned(),
            steam_app_id: app_id,
            description: String::new(),
            developers: "[]".to_owned(),
            publishers: "[]".to_owned(),
            genres: "[]".to_owned(),
            fetched_at: None,
            failures: 0,
            next_attempt_at: String::new(),
        });
    match answer {
        Ok(StoreLookup::Found(page)) => {
            let texts = Texts::of_store(page);
            row.description = texts.description;
            row.developers = texts.developers;
            row.publishers = texts.publishers;
            row.genres = texts.genres;
            row.fetched_at = Some(stamp(run.now));
            row.failures = 0;
            row.next_attempt_at = later(run.now, REFRESH_AFTER);
        }
        Err(error) if is_silence(error) => row.next_attempt_at = later(run.now, RETRY_SOON),
        Ok(StoreLookup::Missing) | Err(_) => {
            row.failures = row.failures.saturating_add(1);
            row.next_attempt_at = later(run.now, retry_after(row.failures));
        }
    }
    row
}
