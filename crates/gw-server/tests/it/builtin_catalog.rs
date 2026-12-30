//! Adding a game of the catalog writes the game, its default profile and its version check, once.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::harness;

use gw_db::repo::game_files::{GameFileRepo, SqlGameFileRepo};
use gw_db::repo::games::{GameRepo, MANAGED_CATALOG, SqlGameRepo};
use gw_db::repo::profiles::{ProfileRepo, SqlProfileRepo};
use gw_gamedef::Definition;
use gw_server::catalog::collection::Catalog;
use gw_server::catalog::link::Links;
use gw_server::catalog::profiles::ProfileRules;
use gw_server::error::ApiError;
use harness::with_each_backend;

#[tokio::test]
async fn adding_minecraft_java_creates_game_profile_and_check() {
    with_each_backend(|db, _| async move {
        let catalog = Catalog::built_in().unwrap();
        let links = Links::new(&db, ProfileRules::with_limit(1024 * 1024));
        let entry = catalog.get("minecraft-java").unwrap().link_target();
        let game = links.add(&entry, None).await.unwrap();
        let manager = SqlGameRepo::new(db.clone())
            .manager(&game.id)
            .await
            .unwrap();
        assert_eq!(manager.managed_by, MANAGED_CATALOG);
        assert_eq!(manager.catalog_entry_id.as_deref(), Some("minecraft-java"));
        assert_eq!(game.source_kind, "manual");

        let stored = SqlGameRepo::new(db.clone()).get(&game.id).await.unwrap();
        assert!(stored.default_profile_id.is_some());
        assert_eq!(game.default_profile_id, stored.default_profile_id);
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

        let again = links.add(&entry, None).await;
        assert!(matches!(again, Err(ApiError::Conflict(_))));
    })
    .await;
}
