//! Replays the committed seeds in fuzz/corpus/ through the checks of the fuzz targets, so an input
//! that once failed a target fails here before the scheduled fuzz run sees it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../../../fuzz/checks/config_merge.rs"]
mod config_merge;
#[path = "../../../../fuzz/checks/gamedef_parse_validate.rs"]
mod gamedef_parse_validate;
#[path = "../../../../fuzz/checks/placeholder_render.rs"]
mod placeholder_render;
#[path = "../../../../fuzz/checks/replay.rs"]
mod replay;

#[test]
fn config_merge_seeds() {
    replay::corpus("config_merge", config_merge::check);
}

#[test]
fn gamedef_parse_validate_seeds() {
    replay::corpus("gamedef_parse_validate", gamedef_parse_validate::check);
}

#[test]
fn placeholder_render_seeds() {
    replay::corpus("placeholder_render", placeholder_render::check);
}
