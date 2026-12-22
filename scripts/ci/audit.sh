#!/usr/bin/env bash
# Advisory audit of Rust and web dependencies. Time-dependent, so it runs in the daily
# scheduled pipeline and in main (blocking release:publish) and develop pipelines, not on merge
# requests (see docs/dev/security.md).
#
# Usage: scripts/ci/audit.sh [deny|osv|all]      (default: all)
#   deny  cargo deny check advisories bans licenses sources (policy: deny.toml)
#   osv   osv-scanner over Cargo.lock and web/pnpm-lock.yaml (ignores: osv-scanner.toml)
#   all   both; the second still runs when the first fails
#
# Ignore entries in deny.toml and osv-scanner.toml need a reason and an expiry date.
# Needs network access (advisory databases, osv.dev, crate index).
# Exit: 0 clean; 1 any finding, tool error or bad argument.
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT"

readonly MODE="${1:-all}"
failed=0

run_deny() {
    require_cmd cargo-deny
    log_info "cargo deny check advisories bans licenses sources"
    cargo deny check advisories bans licenses sources
}

run_osv() {
    require_cmd osv-scanner
    log_info "osv-scanner scan"
    osv-scanner scan --lockfile Cargo.lock --lockfile web/pnpm-lock.yaml --config osv-scanner.toml
}

case "$MODE" in
    deny | osv | all) ;;
    *) die "usage: audit.sh [deny|osv|all]" ;;
esac

if [[ "$MODE" == deny || "$MODE" == all ]]; then
    run_deny || { log_error "cargo-deny found problems"; failed=1; }
fi
if [[ "$MODE" == osv || "$MODE" == all ]]; then
    run_osv || { log_error "osv-scanner found problems or failed"; failed=1; }
fi

[[ "$failed" -eq 0 ]] || die "audit failed"
log_ok "audit passed"
