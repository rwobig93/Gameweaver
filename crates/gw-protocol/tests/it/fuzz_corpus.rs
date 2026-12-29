//! Replays the committed seeds in fuzz/corpus/ through the checks of the fuzz targets, so an input
//! that once failed a target fails here before the scheduled fuzz run sees it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../../../fuzz/checks/protocol_decode.rs"]
mod protocol_decode;
#[path = "../../../../fuzz/checks/replay.rs"]
mod replay;

#[test]
fn protocol_decode_seeds() {
    replay::corpus("protocol_decode", protocol_decode::check);
}
