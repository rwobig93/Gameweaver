//! Servers whose definition this version refuses: admins hear of them once, at the start.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use gw_server::servers::unusable;
use serde_json::json;

use crate::catalog_updates::{linked, plain};
use crate::harness::with_each_backend;
use crate::profile_layers_api::{insert_profile, insert_server, profile_row};

#[tokio::test(flavor = "multi_thread")]
async fn admins_hear_once_of_servers_with_a_refused_variable() {
    with_each_backend(|db, _| async move {
        let source = linked(&db).await;
        let host = source.world.woven_host.clone();
        insert_server(&db, &host, &plain(), None).await;
        let state = &source.world.app.state;
        let before = source.notices().await;
        unusable::report(state).await;
        assert_eq!(source.notices().await, before);

        // Such a profile was fine for the version before.
        let shared = profile_row(
            "shared",
            &json!({ "schema_version": 2, "launch": [
                { "step": "server", "env": { "DOTNET_ROOT": "/opt/dotnet" } }
            ] }),
        );
        let shared = insert_profile(&db, &shared).await;
        insert_server(&db, &host, &plain(), Some(&shared)).await;
        for _ in 0..2 {
            unusable::report(state).await;
            let mut told = vec!["Game servers cannot start".to_owned()];
            told.extend(before.clone());
            assert_eq!(source.notices().await, told);
        }
        // Another source of the catalog changes nothing about it.
        let sync = gw_server::catalog::repo_sync::state::SyncState::load(&db);
        let sync = sync.await.unwrap().for_scope("another");
        assert!(sync.told[unusable::SUBJECT].contains("DOTNET_ROOT"));
    })
    .await;
}
