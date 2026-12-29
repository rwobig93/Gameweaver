//! Replays the committed seeds in fuzz/corpus/ through the checks of the fuzz targets, so an input
//! that once failed a target fails here before the scheduled fuzz run sees it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../../../fuzz/checks/replay.rs"]
mod replay;
#[path = "../../../../fuzz/checks/shim_ipc_frame.rs"]
mod shim_ipc_frame;

#[test]
fn shim_ipc_frame_seeds() {
    replay::corpus("shim_ipc_frame", shim_ipc_frame::check);
}
