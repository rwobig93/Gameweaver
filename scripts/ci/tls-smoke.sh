#!/usr/bin/env bash
# Toolchain smoke build for one Linux musl release target: builds the gw-testkit tls_smoke
# binary with cargo-zigbuild and runs it when the runner can execute that target.
#
# Usage: scripts/ci/tls-smoke.sh <target>
#   target  x86_64-unknown-linux-musl | aarch64-unknown-linux-musl
#
# Env:
#   RUSTUP_TOOLCHAIN       toolchain to add the target to (CI exports the rust-toolchain.toml pin)
#   AWS_LC_SYS_USE_SYSTEM  CI sets 0 so aws-lc-sys always compiles its bundled sources
#
# A target that does not match the runner architecture is built but not run.
# Exit: 0 build (and run, where possible) passed; 1 bad usage, missing tool or failure.
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT"

readonly TARGET="${1:-}"
case "$TARGET" in
    x86_64-unknown-linux-musl | aarch64-unknown-linux-musl) ;;
    *) die "usage: scripts/ci/tls-smoke.sh <x86_64-unknown-linux-musl|aarch64-unknown-linux-musl>" ;;
esac

for cmd in rustup cargo cargo-zigbuild zig; do
    require_cmd "$cmd"
done

log_info "rustup target add $TARGET"
rustup target add "$TARGET"

log_info "cargo zigbuild tls_smoke for $TARGET"
cargo zigbuild --locked -p gw-testkit --bin tls_smoke --target "$TARGET"

readonly BINARY="target/$TARGET/debug/tls_smoke"
if [[ "$TARGET" != "$(uname -m)-unknown-linux-musl" ]]; then
    log_skip "not running $TARGET on a $(uname -m) runner"
else
    log_info "running $BINARY"
    "$BINARY"
fi

log_ok "tls smoke passed for $TARGET"
