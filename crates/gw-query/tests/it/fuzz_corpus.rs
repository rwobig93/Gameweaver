//! Replays the committed seeds in fuzz/corpus/ through the checks of the fuzz targets, so an input
//! that once failed a target fails here before the scheduled fuzz run sees it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../../../fuzz/checks/a2s_parse.rs"]
mod a2s_parse;
#[path = "../../../../fuzz/checks/replay.rs"]
mod replay;
#[path = "../../../../fuzz/checks/slp_parse.rs"]
mod slp_parse;

#[test]
fn a2s_parse_seeds() {
    replay::corpus("a2s_parse", a2s_parse::check);
}

#[test]
fn slp_parse_seeds() {
    replay::corpus("slp_parse", slp_parse::check);
}
