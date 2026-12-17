#!/usr/bin/env bash
# Rust tests shared by local development and CI: nextest (ci profile) and doc tests.
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT"
require_cmd cargo

log_info "cargo nextest"
cargo nextest run --workspace --locked --profile ci --no-tests=pass

log_info "cargo test --doc"
cargo test --workspace --doc --locked

log_ok "rust tests passed"
