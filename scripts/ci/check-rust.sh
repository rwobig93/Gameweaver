#!/usr/bin/env bash
# Rust static checks shared by local development and CI: fmt, clippy, cargo-deny.
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT"
require_cmd cargo

log_info "cargo fmt --check"
cargo fmt --all -- --check

log_info "cargo clippy"
cargo clippy --workspace --all-targets --locked -- -D warnings

log_info "cargo deny"
cargo deny check licenses bans sources

log_ok "rust checks passed"
