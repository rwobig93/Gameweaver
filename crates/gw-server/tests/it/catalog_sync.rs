//! Where the game catalog comes from: which address is asked, which signature counts, which
//! publish is used, and what an archive may hold.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::catalog_export_api::Signer;
use crate::catalog_source::{
    INDEX, MINECRAFT, Publish, SIGNATURE, Source, VALHEIM, archive, built_in, document, tar_entry,
    tar_gz,
};
use crate::harness::with_each_backend;
use crate::woven_support::rig;

use std::path::Path;

use gw_common::net::HostAllowlist;
use gw_db::Db;
use gw_db::repo::catalog::{CatalogRepo, SqlCatalogRepo};
use gw_server::catalog::collection::CatalogGame;
use gw_server::catalog::repo_sync::state::Status;
use gw_server::catalog::repo_sync::store::CatalogStore;
use gw_server::catalog::repository::{IndexStamp, Repository};
use serde_json::json;

async fn source(db: &Db) -> Source {
    Source::new(rig(db.clone()).await.0).await
}

/// Every file below `dir`, relative and with `/`.
fn files_below(dir: &Path) -> Vec<String> {
    let (mut found, mut open) = (Vec::new(), vec![dir.to_path_buf()]);
    while let Some(next) = open.pop() {
        for entry in std::fs::read_dir(next).into_iter().flatten().flatten() {
            if entry.file_type().unwrap().is_dir() {
                open.push(entry.path());
            } else {
                let path = entry.path();
                let relative = path.strip_prefix(dir).unwrap().to_string_lossy();
                found.push(relative.replace('\\', "/"));
            }
        }
    }
    found.sort();
    found
}

#[tokio::test(flavor = "multi_thread")]
async fn a_catalog_the_repository_tools_made_is_used() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let publish = Publish::new(4);
        let dir = tempfile::tempdir().unwrap();
        for (path, bytes) in &publish.files {
            let path = dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, bytes).unwrap();
        }
        let stamp = IndexStamp::new(4, "2026-12-29T00:00:00Z", &"b".repeat(40)).unwrap();
        let scan = Repository::open(dir.path())
            .unwrap()
            .write_index(&stamp)
            .unwrap();
        assert!(scan.problems.is_empty(), "{:?}", scan.problems.list());
        let index = std::fs::read(dir.path().join(INDEX)).unwrap();
        let signature = source.current.sign(&index);
        let publish = publish
            .file(INDEX, &index)
            .file(SIGNATURE, signature.as_bytes());
        source.forge.serve("github", archive(&publish.files));

        let report = source.run().await;
        assert_eq!(report.status, Status::Current, "{report}");
        let catalog = source.catalog().await;
        assert_eq!(catalog.edition().sequence, 4);
        assert_eq!(catalog.edition().commit, "b".repeat(40));
        assert_eq!(catalog.skipped(), []);
        let ids: Vec<&str> = catalog.list().iter().map(CatalogGame::id).collect();
        assert_eq!(ids, ["minecraft-java", "valheim"]);
        assert!(catalog.servers().is_some_and(|s| s.entries().len() > 100));
        assert!(!catalog.get("valheim").unwrap().tested());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_other_address_answers_for_one_that_does_not() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        source.publish("gitlab", &Publish::new(2));
        for status in [404, 503, 500] {
            source.forge.fail("github", status);
            let report = source.run().await;
            assert_eq!(report.status, Status::Current, "{status}: {report}");
            assert!(report.message.contains("GitLab"), "{report}");
        }
        assert_eq!(source.sequence().await, 2);

        // GitLab first, and GitHub stands in.
        source.set("catalog.source", json!("gitlab")).await;
        source.forge.fail("gitlab", 503);
        source.publish("github", &Publish::new(3));
        let report = source.run().await;
        assert!(report.message.contains("GitHub"), "{report}");
        assert_eq!(source.sequence().await, 3);
        assert_eq!(source.notices().await, Vec::<String>::new());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unchanged_catalog_is_not_sent_again() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        source.publish("github", &Publish::new(1));
        source.run().await;
        assert_eq!(source.forge.asked("github"), (1, 0));
        let report = source.run().await;
        assert_eq!(report.status, Status::Current, "{report}");
        assert_eq!(source.forge.asked("github"), (2, 1));

        // Without its copy "unchanged" would leave the server with nothing.
        std::fs::remove_dir_all(source.world.app.dir.path().join("catalog")).unwrap();
        let mut source = source;
        source.restart(built_in(0, &[document(MINECRAFT)]));
        source.run().await;
        assert_eq!(source.forge.asked("github"), (3, 1));
        assert_eq!(source.sequence().await, 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_catalog_with_a_bad_signature_is_never_used() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        source.publish("github", &Publish::new(5));
        source.run().await;
        source.forge.fail("gitlab", 404);

        let next = Publish::new(6);
        let foreign = next.signed(&Signer::new(7));
        let mut other_text = next.signed(&source.current);
        other_text.insert(
            SIGNATURE.to_owned(),
            source.current.sign(b"something else").into_bytes(),
        );
        let mut unsigned = next.signed(&source.current);
        unsigned.remove(SIGNATURE);
        let mut garbage = next.signed(&source.current);
        garbage.insert(SIGNATURE.to_owned(), vec![0xff; 64]);
        for (what, files) in [
            ("a key with the same id", foreign),
            ("a signature of other text", other_text),
            ("no signature", unsigned),
            ("no text", garbage),
        ] {
            source.forge.serve("github", archive(&files));
            let reason = source.fails().await;
            assert!(!reason.is_empty(), "{what}");
            assert_eq!(source.sequence().await, 5, "{what}");
        }
        let notices = source.notices().await;
        assert!(notices.contains(&"A game catalog was refused".to_owned()));
        // The same refusal again tells nobody anything new.
        let before = notices.len();
        source.fails().await;
        source.fails().await;
        let after = source.notices().await;
        let refused = |all: &[String]| all.iter().filter(|t| t.contains("refused")).count();
        assert_eq!(refused(&after), refused(&notices), "{before}: {after:?}");
        // Only the copy in use is on disk.
        let copy = source.world.app.dir.path().join("catalog/official");
        assert!(files_below(&copy).iter().all(|f| f.starts_with("copy/")));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_keys_of_the_public_catalog_are_the_only_ones_without_a_test_store() {
    with_each_backend(|db, _| async move {
        let mut source = source(&db).await;
        source.publish("github", &Publish::new(5));
        source.world.app.state.catalog =
            std::sync::Arc::new(CatalogStore::new(source.world.app.dir.path()));
        let reason = source.fails().await;
        assert!(reason.contains("signature"), "{reason}");
        assert_eq!(source.catalog().await.edition().digest, "");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn files_that_are_not_those_of_the_index_refuse_the_whole_catalog() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let publish = Publish::new(3);
        let mut changed = publish.signed(&source.current);
        changed.insert("README.md".to_owned(), b"# Catalox\n".to_vec());
        let mut extra = publish.signed(&source.current);
        extra.insert("games/other/game.json".to_owned(), b"{}".to_vec());
        let mut missing = publish.signed(&source.current);
        missing.remove("docs/entries.md");
        let mut index = publish.index();
        let twice = index.files[0].clone();
        index.files.push(twice);
        let twice = publish.with_index(&index, &source.current);
        for (what, files, part) in [
            ("changed", changed, "README.md"),
            ("extra", extra, "games/other/game.json"),
            ("missing", missing, "docs/entries.md"),
            ("twice", twice, "README.md"),
        ] {
            source.forge.serve("github", archive(&files));
            let reason = source.fails().await;
            assert!(reason.contains(part), "{what}: {reason}");
            assert_eq!(source.sequence().await, 0, "{what}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_catalog_cannot_be_played_back() {
    with_each_backend(|db, _| async move {
        let mut source = source(&db).await;
        source.publish("github", &Publish::new(5));
        source.run().await;
        for old in [4, 1] {
            source.publish("github", &Publish::new(old));
            let report = source.run().await;
            assert_eq!(report.status, Status::Behind, "{report}");
            assert_eq!(source.sequence().await, 5);
        }
        // The number holds even when the copy is gone.
        std::fs::remove_dir_all(source.world.app.dir.path().join("catalog")).unwrap();
        source.restart(built_in(0, &[document(MINECRAFT)]));
        assert_eq!(source.run().await.status, Status::Behind);
        assert_eq!(source.sequence().await, 0);

        // One number stands for one content.
        source.publish(
            "github",
            &Publish::new(5).edit("valheim", |e| e["game"]["name"] = json!("Other")),
        );
        let reason = source.fails().await;
        assert!(reason.contains("other content"), "{reason}");
        assert_eq!(source.sequence().await, 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restored_database_brings_no_older_catalog_back() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let records = SqlCatalogRepo::new(db.clone());
        let (old, new) = (Publish::new(5), Publish::new(10));
        source.publish("github", &old);
        source.run().await;
        let trust = records.trust("official").await.unwrap().remove(0);
        let state = records.sync_state().await.unwrap().unwrap();
        source.publish("github", &new);
        source.run().await;

        source.sql("DELETE FROM catalog_trust").await;
        assert!(records.accept(&trust).await.unwrap());
        records.set_sync_state(&state, "later").await.unwrap();
        // The copy on disk is newer than the database knows, and the source lags behind it.
        for lagging in [&old, &Publish::new(7)] {
            source.publish("github", lagging);
            let report = source.run().await;
            assert_eq!(report.status, Status::Behind, "{report}");
            assert_eq!(source.sequence().await, 10);
        }
        source.publish("github", &new);
        let report = source.run().await;
        assert_eq!(report.status, Status::Current, "{report}");
        let trust = records.trust("official").await.unwrap();
        assert_eq!(trust[0].sequence, 10, "the database knows it again");
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restored_data_directory_gets_the_newest_catalog_again() {
    with_each_backend(|db, _| async move {
        let mut source = source(&db).await;
        let place = source.world.app.dir.path().join("catalog/official");
        let (copy, saved) = (
            place.join("copy"),
            source.world.app.dir.path().join("saved"),
        );
        source.publish("github", &Publish::new(5));
        source.run().await;
        std::fs::rename(&copy, &saved).unwrap();
        source.publish("github", &Publish::new(10));
        source.run().await;
        assert_eq!(source.sequence().await, 10);

        std::fs::remove_dir_all(&copy).unwrap();
        std::fs::rename(&saved, &copy).unwrap();
        source.restart(built_in(0, &[document(MINECRAFT)]));
        assert_eq!(source.sequence().await, 5);
        let report = source.run().await;
        assert_eq!(report.status, Status::Current, "{report}");
        assert_eq!(source.sequence().await, 10);
        assert_eq!(source.forge.asked("github"), (3, 0));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mirror_that_stands_still_does_not_hold_the_server_back() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        source.publish("github", &Publish::new(3).days_old(5));
        source.publish("gitlab", &Publish::new(5));
        // The first run compares both addresses.
        let report = source.run().await;
        assert!(report.message.contains("GitLab"), "{report}");
        assert_eq!(source.sequence().await, 5);
        let still = "One address of the game catalog stands still";
        assert_eq!(source.notices().await, [still]);

        // From now on the mirror is behind what the server knows, so the other one is asked.
        let report = source.run().await;
        assert_eq!(report.status, Status::Current, "{report}");
        assert_eq!(source.forge.asked("gitlab"), (2, 1));
        assert_eq!(source.sequence().await, 5);
        assert_eq!(source.notices().await, [still]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_custom_source_leaves_the_public_one_as_it_was() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        source.publish("github", &Publish::new(2));
        source.run().await;

        let own = Signer::new(9);
        source.forge.serve("custom", Publish::new(900).pack(&own));
        source
            .set("catalog.custom_url", json!("https://git.example.test/a/b"))
            .await;
        source
            .set("catalog.custom_minisign_pubkey", json!(own.public_key()))
            .await;
        source.set("catalog.source", json!("custom")).await;
        assert_eq!(source.sequence().await, 2, "nothing was fetched yet");
        source.run().await;
        assert_eq!(source.sequence().await, 900);

        // The number of the custom source says nothing about the public one.
        source.set("catalog.source", json!("github")).await;
        assert_eq!(source.sequence().await, 2);
        source.publish("github", &Publish::new(3));
        let report = source.run().await;
        assert_eq!(report.status, Status::Current, "{report}");
        assert_eq!(source.sequence().await, 3);

        // Its key signs nothing for the public one, and the other way round.
        source.forge.fail("gitlab", 404);
        source.forge.serve("github", Publish::new(901).pack(&own));
        source.fails().await;
        assert_eq!(source.sequence().await, 3);
        source.set("catalog.source", json!("custom")).await;
        source
            .forge
            .serve("custom", Publish::new(902).pack(&source.current));
        source.fails().await;
        assert_eq!(source.sequence().await, 900);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_custom_source_without_a_key_needs_a_confirmation() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let url = "https://git.example.test/a/b";
        source.set("catalog.source", json!("custom")).await;
        assert_eq!(source.run().await.status, Status::NotConfigured);
        source.set("catalog.custom_url", json!(url)).await;
        // Its archive has no index at all.
        source
            .forge
            .serve("custom", archive(&Publish::new(1).files));
        assert_eq!(source.run().await.status, Status::ConfirmationNeeded);
        source
            .set(
                "catalog.custom_unsigned_url",
                json!("https://git.example.test/a/c"),
            )
            .await;
        assert_eq!(source.run().await.status, Status::ConfirmationNeeded);
        assert_eq!(source.forge.asked("custom"), (0, 0));
        assert!(source.catalog().await.get("valheim").is_none());

        source.set("catalog.custom_unsigned_url", json!(url)).await;
        let report = source.run().await;
        assert_eq!(report.status, Status::Current, "{report}");
        assert!(source.catalog().await.get("valheim").is_some());

        // The confirmation is for one address.
        source
            .set("catalog.custom_url", json!("https://git.example.test/a/d"))
            .await;
        assert_eq!(source.run().await.status, Status::ConfirmationNeeded);
        assert!(source.catalog().await.get("valheim").is_none());

        // Release keys and http addresses are not taken.
        let release = include_str!("../../../../keys/release-signing.pub");
        assert!(!source.takes("catalog.custom_minisign_pubkey", json!(release)));
        assert!(!source.takes("catalog.custom_url", json!("http://git.example.test/a/b")));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_custom_source_reaches_private_addresses_only_from_the_allow_list() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let url = "https://git.example.test/a/b";
        source
            .forge
            .serve("custom", archive(&Publish::new(1).files));
        source.set("catalog.custom_url", json!(url)).await;
        source.set("catalog.custom_unsigned_url", json!(url)).await;
        source.set("catalog.source", json!("custom")).await;
        source.set("net.allowed_private_hosts", json!([])).await;
        source.fails().await;
        assert_eq!(source.forge.asked("custom"), (0, 0));
        assert_eq!(*source.allow.get(), HostAllowlist::default());

        source
            .set("net.allowed_private_hosts", json!(["127.0.0.0/8"]))
            .await;
        assert_eq!(source.run().await.status, Status::Current);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_public_address_that_redirects_is_not_followed() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        source.publish("elsewhere", &Publish::new(1));
        source.forge.redirect("github", "elsewhere");
        source.forge.redirect("gitlab", "elsewhere");
        source.fails().await;
        assert_eq!(source.forge.asked("elsewhere"), (0, 0));
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_newer_of_the_copy_and_the_built_in_catalog_is_used() {
    with_each_backend(|db, _| async move {
        let mut source = source(&db).await;
        source.publish("github", &Publish::new(3));
        source.run().await;
        // An upgrade brings a newer catalog, and later the network an even newer one.
        source.restart(built_in(7, &[document(VALHEIM)]));
        assert_eq!(source.sequence().await, 7);
        assert!(source.catalog().await.get("minecraft-java").is_none());
        source.restart(built_in(3, &[document(VALHEIM)]));
        assert!(
            source.catalog().await.get("minecraft-java").is_some(),
            "the copy wins over the same publish"
        );
        source.restart(built_in(7, &[document(VALHEIM)]));
        source.publish("github", &Publish::new(8));
        source.run().await;
        assert_eq!(source.sequence().await, 8);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_catalog_that_is_not_renewed_tells_admins_once() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let old = Publish::new(3).days_old(31);
        source.publish("github", &old);
        source.publish("gitlab", &old);
        for _ in 0..3 {
            assert_eq!(source.run().await.status, Status::Current);
        }
        assert_eq!(
            source.notices().await,
            ["The game catalog is not renewed any more"]
        );
        assert_eq!(source.sequence().await, 3, "it is used all the same");
        source.publish("github", &Publish::new(4).days_old(29));
        source.run().await;
        assert_eq!(source.notices().await.len(), 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_key_takes_over_and_retires_the_first() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        source.publish("github", &Publish::new(50));
        source.run().await;
        // The numbers of a new key start again.
        source
            .forge
            .serve("github", Publish::new(1).pack(&source.next));
        let report = source.run().await;
        assert_eq!(report.status, Status::Current, "{report}");
        assert_eq!(source.catalog().await.edition().rank, 1);

        source.publish("github", &Publish::new(51));
        assert_eq!(source.run().await.status, Status::Behind);
        assert_eq!(source.sequence().await, 1);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_without_a_network_uses_what_it_has() {
    with_each_backend(|db, _| async move {
        let mut source = source(&db).await;
        for name in ["github", "gitlab"] {
            source.forge.fail(name, 503);
        }
        assert!(source.catalog().await.get("minecraft-java").is_some());
        for _ in 0..4 {
            source.fails().await;
        }
        assert_eq!(
            source.notices().await,
            Vec::<String>::new(),
            "a server that never reached a catalog alarms nobody"
        );

        source.publish("github", &Publish::new(3));
        source.run().await;
        source.forge.fail("github", 503);
        let asked = source.forge.asked("github");
        source.restart(built_in(0, &[document(MINECRAFT)]));
        assert_eq!(source.sequence().await, 3, "the copy is read from disk");
        assert_eq!(source.forge.asked("github"), asked);
        for _ in 0..5 {
            source.fails().await;
        }
        assert_eq!(
            source.notices().await,
            ["The game catalog cannot be read"],
            "one notice for all the runs"
        );
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_copy_that_was_changed_on_disk_is_not_used() {
    with_each_backend(|db, _| async move {
        let mut source = source(&db).await;
        source.publish("github", &Publish::new(3));
        source.run().await;
        let copy = source.world.app.dir.path().join("catalog/official/copy");
        let entry = copy.join("games/valheim/game.json");
        let text = std::fs::read_to_string(&entry).unwrap();
        std::fs::write(
            &entry,
            text.replace("valheim_server.exe", "other_server12.exe"),
        )
        .unwrap();
        source.restart(built_in(0, &[document(MINECRAFT)]));
        assert_eq!(source.sequence().await, 0);
        // The next run brings it back.
        source.run().await;
        assert_eq!(source.sequence().await, 3);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn off_asks_nobody_and_changes_nothing() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        source.publish("github", &Publish::new(3));
        source.set("catalog.source", json!("off")).await;
        let report = source.run().await;
        assert_eq!(report.status, Status::Off);
        assert_eq!(source.forge.asked("github"), (0, 0));
        assert!(source.catalog().await.get("minecraft-java").is_some());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_catalog_nobody_published_yet_is_no_failure() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        for _ in 0..4 {
            let report = source.run().await;
            assert_eq!(report.status, Status::NotPublished, "{report}");
        }
        assert_eq!(source.notices().await, Vec::<String>::new());
        // Once there was one, a missing branch is trouble.
        source.publish("github", &Publish::new(1));
        source.run().await;
        source.forge.fail("github", 404);
        for _ in 0..3 {
            source.fails().await;
        }
        assert_eq!(source.notices().await, ["The game catalog cannot be read"]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn what_needs_a_newer_server_is_left_out_with_the_reason() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let publish = Publish::new(1);
        let mut index = publish.index();
        index.games[1].min_server_version = "0.4.0".to_owned();
        let files = publish.with_index(&index, &source.current);
        source.forge.serve("github", archive(&files));
        source.run().await;
        let catalog = source.catalog().await;
        assert_eq!(catalog.list().len(), 1);
        assert_eq!(catalog.skipped()[0].entry, "valheim");
        assert!(catalog.skipped()[0].reason.contains("0.4.0"));

        // The whole catalog for a newer server leaves the one in use alone.
        let publish = Publish::new(2);
        let mut index = publish.index();
        index.min_server_version = "0.4.0".to_owned();
        let files = publish.with_index(&index, &source.current);
        for name in ["github", "gitlab"] {
            source.forge.serve(name, archive(&files));
        }
        let report = source.run().await;
        assert_eq!(report.status, Status::NeedsNewerServer, "{report}");
        assert_eq!(source.sequence().await, 1);
        assert_eq!(source.notices().await, Vec::<String>::new());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_bad_entry_leaves_the_others_usable() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let publish = Publish::new(1)
            .edit("valheim", |e| {
                e["definition"]["launch"][0]["executable"] = json!("../../outside.exe");
            })
            .file("games/broken/game.json", b"{")
            .file("steam/servers.json", b"[]");
        source.publish("github", &publish);
        let report = source.run().await;
        assert_eq!(report.status, Status::Current, "{report}");
        let catalog = source.catalog().await;
        assert_eq!(catalog.list().len(), 1);
        assert!(catalog.get("minecraft-java").is_some());
        assert!(catalog.servers().is_none());
        let mut skipped: Vec<&str> = catalog.skipped().iter().map(|s| &*s.entry).collect();
        skipped.sort_unstable();
        assert_eq!(skipped, ["broken", "steam/servers.json", "valheim"]);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn archive_bombs_are_cut_off() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let folder = |name: &str| format!("catalog-stable/{name}");
        let zeros = vec![0; 3 * 1024 * 1024];
        let ratio: Vec<_> = (0..8)
            .map(|n| tar_entry(&folder(&format!("docs/{n}")), b'0', "", &zeros))
            .collect();
        let large = tar_entry(&folder("docs/a"), b'0', "", &vec![7; 5 * 1024 * 1024]);
        let many: Vec<_> = (0..20_050)
            .map(|n| tar_entry(&folder(&format!("docs/{n}")), b'0', "", b""))
            .collect();
        for (what, bomb) in [
            ("ratio", tar_gz(&ratio)),
            ("file size", tar_gz(&[large])),
            ("file count", tar_gz(&many)),
            ("response size", vec![0x1f; 17 * 1024 * 1024]),
            ("no archive", b"hello".to_vec()),
        ] {
            source.forge.serve("github", bomb);
            source.fails().await;
            assert_eq!(source.sequence().await, 0, "{what}");
            let left = files_below(&source.world.app.dir.path().join("catalog"));
            assert_eq!(left, Vec::<String>::new(), "{what}");
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn names_that_lead_elsewhere_refuse_the_archive() {
    with_each_backend(|db, _| async move {
        let source = source(&db).await;
        let inside = source.world.app.dir.path().to_path_buf();
        let before = files_below(&inside);
        let good = Publish::new(1).signed(&source.current);
        for (name, kind, link) in [
            ("catalog-stable/../../evil", b'0', ""),
            ("catalog-stable/docs/../../../evil", b'0', ""),
            ("/evil", b'0', ""),
            ("catalog-stable/C:/evil", b'0', ""),
            ("catalog-stable/docs\\..\\..\\evil", b'0', ""),
            ("catalog-stable/docs/link", b'2', "../../../evil"),
            ("catalog-stable/docs/hard", b'1', "../../../evil"),
            ("catalog-stable/docs/device", b'3', ""),
            ("catalog-stable/README.md:evil", b'0', ""),
            ("catalog-stable/docs/nul", b'0', ""),
        ] {
            let mut entries: Vec<_> = good
                .iter()
                .map(|(path, bytes)| tar_entry(&format!("catalog-stable/{path}"), b'0', "", bytes))
                .collect();
            let content: &[u8] = if kind == b'0' { b"evil" } else { b"" };
            entries.push(tar_entry(name, kind, link, content));
            source.forge.serve("github", tar_gz(&entries));
            let reason = source.fails().await;
            assert_eq!(source.sequence().await, 0, "{name}: {reason}");
            let after: Vec<_> = files_below(&inside)
                .into_iter()
                .filter(|f| f.contains("evil") || f.starts_with("catalog/"))
                .collect();
            assert_eq!(after, Vec::<String>::new(), "{name}");
        }
        assert!(!before.iter().any(|f| f.contains("evil")));
    })
    .await;
}
