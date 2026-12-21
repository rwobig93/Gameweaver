//! The reference tables in the docs list exactly what the code defines.

use std::collections::BTreeSet;

use gw_server::events::topics::TOPICS;
use gw_server::rbac::Verb;
use gw_server::settings::SettingsRegistry;
use gw_testkit::docs_sync::{self, Report};

fn set<I: IntoIterator<Item = S>, S: ToString>(items: I) -> BTreeSet<String> {
    items.into_iter().map(|s| s.to_string()).collect()
}

#[test]
fn reference_tables_match_the_code() {
    let mut report = Report::new();

    report.compare(
        "command kinds",
        "CommandKind in gw-protocol",
        "docs/dev/protocol.md",
        "command-kinds",
        &docs_sync::command_kind_names(),
        &docs_sync::marked_names("docs/dev/protocol.md", "command-kinds", 0),
    );

    // `console:{id}:{step}` documents a second key form of the `console` topic.
    let topic_docs: BTreeSet<String> = docs_sync::marked_names("docs/dev/realtime.md", "topics", 0)
        .iter()
        .map(|key| key.split(':').next().unwrap_or(key).to_owned())
        .collect();
    report.compare(
        "event topics",
        "TOPICS in events/topics.rs",
        "docs/dev/realtime.md",
        "topics",
        &set(TOPICS.iter().map(|t| t.name)),
        &topic_docs,
    );

    let registry = SettingsRegistry::production()
        .build()
        .expect("the production settings registry is valid");
    report.compare(
        "runtime settings",
        "the settings registry",
        "docs/user/configuration.md",
        "settings",
        &set(registry.iter().map(|def| def.key)),
        &docs_sync::marked_names("docs/user/configuration.md", "settings", 0),
    );

    report.compare(
        "permission verbs",
        "Verb::ALL in rbac/catalog.rs",
        "docs/user/permissions.md",
        "permissions",
        &set(Verb::ALL.iter().map(|verb| verb.as_str())),
        &docs_sync::marked_names("docs/user/permissions.md", "permissions", 0),
    );

    report.compare(
        "database tables",
        "CREATE TABLE minus DROP TABLE in crates/gw-db/migrations/sqlite",
        "docs/dev/database.md",
        "tables",
        &docs_sync::migration_tables(),
        &set(docs_sync::marked_names("docs/dev/database.md", "tables", 1)
            .into_iter()
            .filter(|name| !name.contains('.'))),
    );

    report.finish();
}
