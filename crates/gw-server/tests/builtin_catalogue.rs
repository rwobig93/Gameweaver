//! Adding a built-in game writes the game, its default profile and its version check, once.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../gw-db/tests/harness.rs"]
mod harness;

use gw_db::repo::game_files::{GameFileRepo, SqlGameFileRepo};
use gw_db::repo::games::{GameRepo, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use gw_gamedef::Definition;
use gw_server::catalogue::builtin::Builtins;
use gw_server::catalogue::profiles::ProfileRules;
use gw_server::error::ApiError;
use harness::with_each_backend;

#[tokio::test]
async fn adding_minecraft_java_creates_game_profile_and_check() {
    with_each_backend(|db, _| async move {
        let builtins = Builtins::load().unwrap();
        let rules = ProfileRules::with_limit(1024 * 1024);
        let game = builtins
            .add(&db, &rules, "minecraft-java", None)
            .await
            .unwrap();
        assert_eq!(game.source_kind, "manual");

        let stored = SqlGameRepo::new(db.clone()).get(&game.id).await.unwrap();
        assert!(stored.default_profile_id.is_some());
        let profile = SqlProfileRepo::new(db.clone())
            .default_for_game(&game.id)
            .await
            .unwrap()
            .expect("default profile");
        let definition = Definition::from_json(&profile.definition_json).unwrap();
        assert_eq!(definition.stop.graceful_timeout_secs, 60);

        let check = SqlGameFileRepo::new(db.clone())
            .check(&game.id)
            .await
            .unwrap()
            .expect("version check");
        assert!(check.enabled);
        assert!(
            check
                .allowed_download_hosts
                .contains("piston-data.mojang.com")
        );

        let again = builtins.add(&db, &rules, "minecraft-java", None).await;
        assert!(matches!(again, Err(ApiError::Conflict(_))));
        let unknown = builtins.add(&db, &rules, "nope", None).await;
        assert!(matches!(unknown, Err(ApiError::NotFound(_))));
    })
    .await;
}
