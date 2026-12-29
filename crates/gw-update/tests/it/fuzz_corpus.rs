//! Replays the committed seeds in fuzz/corpus/ through the checks of the fuzz targets, so an input
//! that once failed a target fails here before the scheduled fuzz run sees it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../../../fuzz/checks/manifest_parse.rs"]
mod manifest_parse;
#[path = "../../../../fuzz/checks/replay.rs"]
mod replay;
#[path = "../../../../fuzz/checks/update_verify.rs"]
mod update_verify;

#[test]
fn manifest_parse_seeds() {
    replay::corpus("manifest_parse", manifest_parse::check);
}

#[test]
fn update_verify_seeds() {
    replay::corpus("update_verify", update_verify::check);
}
