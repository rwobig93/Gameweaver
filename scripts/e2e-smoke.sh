#!/usr/bin/env bash
# Builds the web app and a debug gw-server, starts the server on a throwaway data directory and
# runs the Playwright smoke specs (web/e2e/smoke-*.spec.ts) against it.
#
# The specs read the first-run setup token from the data directory and expect a server that has
# not been set up yet, so every run starts from an empty directory under temp/e2e-smoke/.
#
# Environment:
#   GW_SMOKE_HTTP_PORT   web and API port on 127.0.0.1 (default 18080)
#   GW_SMOKE_WOVEN_PORT  Woven listener port on 127.0.0.1 (default 17443)
#   GW_SMOKE_SKIP_BUILD  set to 1 to reuse the existing web/dist and gw-server binary
#   GW_SMOKE_KEEP        set to 1 to keep temp/e2e-smoke/ (server.log, data) after the run
#   GW_SMOKE_CONFIG      Playwright config to run (default playwright.smoke.config.ts)
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

cd "$GW_ROOT"
require_cmd cargo
require_cmd pnpm
require_cmd curl

HTTP_PORT="${GW_SMOKE_HTTP_PORT:-18080}"
WOVEN_PORT="${GW_SMOKE_WOVEN_PORT:-17443}"
RUN_DIR="$GW_ROOT/temp/e2e-smoke"
URL="http://127.0.0.1:$HTTP_PORT"
server_pid=""

# Windows binaries need drive-letter paths; elsewhere the path is used as is.
native_path() { cygpath -m "$1" 2>/dev/null || printf '%s' "$1"; }

stop_server() {
    [[ -n "$server_pid" ]] || return 0
    kill "$server_pid" 2>/dev/null || true
    for _ in 1 2 3 4 5 6 7 8 9 10; do
        kill -0 "$server_pid" 2>/dev/null || break
        sleep 0.5
    done
    if kill -0 "$server_pid" 2>/dev/null; then
        local winpid
        winpid="$(cat "/proc/$server_pid/winpid" 2>/dev/null || true)"
        if [[ -n "$winpid" ]]; then
            taskkill //PID "$winpid" //F >/dev/null 2>&1 || true
        else
            kill -9 "$server_pid" 2>/dev/null || true
        fi
    fi
    wait "$server_pid" 2>/dev/null || true
    server_pid=""
}

cleanup() {
    trap - EXIT INT TERM
    stop_server
    if [[ "${GW_SMOKE_KEEP:-0}" != "1" ]]; then
        rm -rf "$RUN_DIR"
    fi
}
trap cleanup EXIT INT TERM

if curl -fs --max-time 2 "$URL/api/v1/setup" >/dev/null 2>&1; then
    die "something already answers on $URL; set GW_SMOKE_HTTP_PORT to a free port"
fi

if [[ "${GW_SMOKE_SKIP_BUILD:-0}" != "1" ]]; then
    log_info "building the web app"
    (cd web && pnpm exec vite build)
    log_info "building gw-server"
    cargo build -p gw-server --locked
fi

SERVER_BIN="${CARGO_TARGET_DIR:-$GW_ROOT/target}/debug/gw-server"
[[ -x "$SERVER_BIN" || -x "$SERVER_BIN.exe" ]] || die "gw-server binary not found at $SERVER_BIN"

rm -rf "$RUN_DIR"
mkdir -p "$RUN_DIR/data"
DATA_DIR="$(native_path "$RUN_DIR/data")"
cat >"$RUN_DIR/server.toml" <<TOML
[http]
bind = "127.0.0.1:$HTTP_PORT"
public_url = "$URL"

[woven]
bind = "127.0.0.1:$WOVEN_PORT"

[security]
cookie_secure = false
kek_file = "$(native_path "$RUN_DIR/kek")"

[log]
level = "info"
format = "text"

[paths]
data_dir = "$DATA_DIR"
TOML

# One setting is forced from the environment so the settings page can be checked for a read-only field
export GW_SETTING__COMMANDS__RETENTION_DAYS=45
# No spec may depend on images fetched from Steam
export GW_SETTING__STEAM__IMAGES_ENABLED=false

log_info "starting gw-server on $URL"
"$SERVER_BIN" run --config "$(native_path "$RUN_DIR/server.toml")" >"$RUN_DIR/server.log" 2>&1 &
server_pid=$!

ready=0
for _ in $(seq 1 120); do
    kill -0 "$server_pid" 2>/dev/null || break
    if curl -fs --max-time 2 "$URL/api/v1/setup" >/dev/null 2>&1; then
        ready=1
        break
    fi
    sleep 0.5
done
if [[ "$ready" != "1" ]]; then
    tail -n 30 "$RUN_DIR/server.log" >&2 || true
    die "gw-server did not become ready"
fi
[[ -s "$RUN_DIR/data/setup-token" ]] || die "gw-server did not write the setup token"

log_info "running the smoke specs"
(cd web && GW_SMOKE_URL="$URL" GW_SMOKE_DATA_DIR="$DATA_DIR" pnpm exec playwright test -c "${GW_SMOKE_CONFIG:-playwright.smoke.config.ts}" "$@")

log_ok "e2e smoke passed"
