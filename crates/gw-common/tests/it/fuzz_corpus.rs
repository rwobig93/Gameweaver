//! Replays the committed seeds in fuzz/corpus/ through the checks of the fuzz targets, so an input
//! that once failed a target fails here before the scheduled fuzz run sees it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../../../fuzz/checks/archive_extract.rs"]
mod archive_extract;
#[path = "../../../../fuzz/checks/paths_validate.rs"]
mod paths_validate;
#[path = "../../../../fuzz/checks/replay.rs"]
mod replay;

#[test]
fn archive_extract_seeds() {
    replay::corpus("archive_extract", archive_extract::check);
}

#[test]
fn paths_validate_seeds() {
    replay::corpus("paths_validate", paths_validate::check);
}
