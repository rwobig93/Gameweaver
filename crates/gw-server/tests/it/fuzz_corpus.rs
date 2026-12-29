//! Replays the committed seeds in fuzz/corpus/ through the checks of the fuzz targets, so an input
//! that once failed a target fails here before the scheduled fuzz run sees it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../../../fuzz/checks/client_ip.rs"]
mod client_ip;
#[path = "../../../../fuzz/checks/csr_parse.rs"]
mod csr_parse;
#[path = "../../../../fuzz/checks/replay.rs"]
mod replay;

#[test]
fn client_ip_seeds() {
    replay::corpus("client_ip", client_ip::check);
}

#[test]
fn csr_parse_seeds() {
    replay::corpus("csr_parse", csr_parse::check);
}
