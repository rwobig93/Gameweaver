#!/usr/bin/env bash
# Runs gw-server and the web dev server together; Ctrl+C stops both.
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

cd "$GW_ROOT"
require_cmd cargo
require_cmd pnpm

pids=()

stop_all() {
    trap - INT TERM EXIT
    local pid
    for pid in "${pids[@]}"; do
        kill "$pid" 2>/dev/null || true
    done
    wait 2>/dev/null || true
}
trap stop_all INT TERM EXIT

log_info "starting gw-server"
cargo run -p gw-server -- run --config dev/server.dev.toml &
pids+=("$!")

log_info "starting web dev server"
(cd web && exec pnpm dev) &
pids+=("$!")

# Return as soon as either process exits; the trap then stops the other.
wait -n || true
