#!/usr/bin/env bash
# Builds the web app and a debug gw-server, starts the server on a throwaway data directory and
# runs the Playwright smoke specs (web/e2e/smoke-*.spec.ts) against it.
#
# A second server is reached by a host name over plain HTTP (public_url http://gameweaver.test:<port>),
# which the browser maps to 127.0.0.1: unlike localhost, such a page is not a secure context.
#
# The specs read the first-run setup token from the data directory and expect a server that has
# not been set up yet, so every run starts from an empty directory under temp/e2e-smoke/.
#
# Environment:
#   GW_SMOKE_HTTP_PORT   web and API port on 127.0.0.1 (default 18080)
#   GW_SMOKE_WOVEN_PORT  Woven listener port on 127.0.0.1 (default 17443)
#   GW_SMOKE_NAMED_HTTP_PORT   web and API port of the second server (default 18081)
#   GW_SMOKE_NAMED_WOVEN_PORT  Woven listener port of the second server (default 17444)
#   GW_SMOKE_SKIP_BUILD  set to 1 to reuse the existing web/dist and gw-server binary
#   GW_SMOKE_KEEP        set to 1 to keep temp/e2e-smoke/ (server.log, data) after the run
#   GW_SMOKE_CONFIG      Playwright config to run (default playwright.smoke.config.ts)
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT"
require_cmd pnpm
require_cmd curl

HTTP_PORT="${GW_SMOKE_HTTP_PORT:-18080}"
WOVEN_PORT="${GW_SMOKE_WOVEN_PORT:-17443}"
RUN_DIR="$GW_ROOT/temp/e2e-smoke"
NAMED_HTTP_PORT="${GW_SMOKE_NAMED_HTTP_PORT:-18081}"
NAMED_WOVEN_PORT="${GW_SMOKE_NAMED_WOVEN_PORT:-17444}"
URL="http://127.0.0.1:$HTTP_PORT"
NAMED_URL="http://gameweaver.test:$NAMED_HTTP_PORT"
server_pids=()

# Windows binaries need drive-letter paths; elsewhere the path is used as is.
native_path() { cygpath -m "$1" 2>/dev/null || printf '%s' "$1"; }

stop_server() {
    local pid="$1"
    kill "$pid" 2>/dev/null || true
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        kill -0 "$pid" 2>/dev/null || break
        sleep 0.5
    done
    if kill -0 "$pid" 2>/dev/null; then
        local winpid
        winpid="$(cat "/proc/$pid/winpid" 2>/dev/null || true)"
        if [[ -n "$winpid" ]]; then
            taskkill //PID "$winpid" //F >/dev/null 2>&1 || true
        else
            kill -9 "$pid" 2>/dev/null || true
        fi
    fi
    wait "$pid" 2>/dev/null || true
}

cleanup() {
    trap - EXIT INT TERM
    local pid
    for pid in "${server_pids[@]}"; do
        stop_server "$pid"
    done
    if [[ "${GW_SMOKE_KEEP:-0}" != "1" ]]; then
        rm -rf "$RUN_DIR"
    fi
}
trap cleanup EXIT INT TERM

for port in "$HTTP_PORT" "$NAMED_HTTP_PORT"; do
    if curl -fs --max-time 2 "http://127.0.0.1:$port/api/v1/setup" >/dev/null 2>&1; then
        die "something already answers on port $port; set GW_SMOKE_HTTP_PORT or GW_SMOKE_NAMED_HTTP_PORT to a free port"
    fi
done

if [[ "${GW_SMOKE_SKIP_BUILD:-0}" != "1" ]]; then
    require_cmd cargo
    log_info "building the web app"
    (cd web && pnpm exec vite build)
    log_info "building gw-server"
    cargo build -p gw-server --locked
fi

SERVER_BIN="${CARGO_TARGET_DIR:-$GW_ROOT/target}/debug/gw-server"
[[ -x "$SERVER_BIN" || -x "$SERVER_BIN.exe" ]] || die "gw-server binary not found at $SERVER_BIN"

# Starts a server in its own directory: <directory> <http port> <woven port> <public_url>
start_server() {
    local dir="$1" port="$2" woven_port="$3" public_url="$4"
    local local_url="http://127.0.0.1:$port"
    mkdir -p "$dir/data"
    cat >"$dir/server.toml" <<TOML
[http]
bind = "127.0.0.1:$port"
public_url = "$public_url"

[woven]
bind = "127.0.0.1:$woven_port"

[security]
kek_file = "$(native_path "$dir/kek")"

[log]
level = "info"
format = "text"

[paths]
data_dir = "$(native_path "$dir/data")"
TOML

    log_info "starting gw-server for $public_url on port $port"
    "$SERVER_BIN" run --config "$(native_path "$dir/server.toml")" >"$dir/server.log" 2>&1 &
    local pid=$!
    server_pids+=("$pid")

    local ready=0
    for _ in $(seq 1 120); do
        kill -0 "$pid" 2>/dev/null || break
        if curl -fs --max-time 2 "$local_url/api/v1/setup" >/dev/null 2>&1; then
            ready=1
            break
        fi
        sleep 0.5
    done
    if [[ "$ready" != "1" ]]; then
        tail -n 30 "$dir/server.log" >&2 || true
        die "gw-server did not become ready"
    fi
    [[ -s "$dir/data/setup-token" ]] || die "gw-server did not write the setup token"
}

rm -rf "$RUN_DIR"

# One setting is forced from the environment so the settings page can be checked for a read-only field
export GW_SETTING__COMMANDS__RETENTION_DAYS=45
# No spec may depend on images fetched from Steam
export GW_SETTING__STEAM__IMAGES_ENABLED=false
# The specs count and name the games they make, and a first sync would contact the public catalog
export GW_SETTING__CATALOG__AUTO_ADD=false

start_server "$RUN_DIR" "$HTTP_PORT" "$WOVEN_PORT" "$URL"
start_server "$RUN_DIR/named" "$NAMED_HTTP_PORT" "$NAMED_WOVEN_PORT" "$NAMED_URL"
DATA_DIR="$(native_path "$RUN_DIR/data")"
NAMED_DATA_DIR="$(native_path "$RUN_DIR/named/data")"

log_info "running the smoke specs"
(cd web && GW_SMOKE_URL="$URL" GW_SMOKE_DATA_DIR="$DATA_DIR" \
    GW_SMOKE_NAMED_URL="$NAMED_URL" GW_SMOKE_NAMED_DATA_DIR="$NAMED_DATA_DIR" pnpm exec playwright test -c "${GW_SMOKE_CONFIG:-playwright.smoke.config.ts}" "$@")

log_ok "e2e smoke passed"
