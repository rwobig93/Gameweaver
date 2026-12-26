#!/usr/bin/env bash
# Regenerates the documentation screenshots in docs/images/screenshots/.
#
# Builds the web app and a debug gw-server with the `demo` feature, starts the server on a throwaway
# SQLite database under temp/screenshots/, seeds it with `gw-server demo seed` (accounts, games,
# servers, history and three fake hosts that stay connected) and runs the Playwright
# `docs-screenshots` project against it. Everything is stopped and removed afterwards.
#
# Run it on Linux for fonts that match the committed images (the CI image is the reference).
#
# Environment:
#   GW_SHOTS_HTTP_PORT   web and API port on 127.0.0.1 (default 18180)
#   GW_SHOTS_WOVEN_PORT  Woven listener port on 127.0.0.1 (default 17543)
#   GW_SHOTS_SKIP_BUILD  set to 1 to reuse the existing web/dist and gw-server binary
#   GW_SHOTS_KEEP        set to 1 to keep temp/screenshots/ (server.log, seed.log, data) after the run
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

cd "$GW_ROOT"
require_cmd cargo
require_cmd pnpm
require_cmd curl

HTTP_PORT="${GW_SHOTS_HTTP_PORT:-18180}"
WOVEN_PORT="${GW_SHOTS_WOVEN_PORT:-17543}"
RUN_DIR="$GW_ROOT/temp/screenshots"
URL="http://127.0.0.1:$HTTP_PORT"
server_pid=""
seed_pid=""

# Windows binaries need drive-letter paths; elsewhere the path is used as is.
native_path() { cygpath -m "$1" 2>/dev/null || printf '%s' "$1"; }

# Stops a background process, waiting briefly before it is killed.
stop_process() {
    local pid="$1"
    [[ -n "$pid" ]] || return 0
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
    stop_process "$seed_pid"
    stop_process "$server_pid"
    if [[ "${GW_SHOTS_KEEP:-0}" != "1" ]]; then
        rm -rf "$RUN_DIR"
    fi
}
trap cleanup EXIT INT TERM

if curl -fs --max-time 2 "$URL/api/v1/setup" >/dev/null 2>&1; then
    die "something already answers on $URL; set GW_SHOTS_HTTP_PORT to a free port"
fi

if [[ "${GW_SHOTS_SKIP_BUILD:-0}" != "1" ]]; then
    log_info "building the web app"
    (cd web && pnpm exec vite build)
    log_info "building gw-server with the demo feature"
    cargo build -p gw-server --features demo --locked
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

# The committed images must not depend on what Steam serves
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

log_info "seeding the demo data"
"$SERVER_BIN" demo seed \
    --db "sqlite://$DATA_DIR/gameweaver.db" \
    --woven-port "$WOVEN_PORT" \
    --credentials-out "$(native_path "$RUN_DIR/credentials.json")" \
    --ready-file "$(native_path "$RUN_DIR/seed-ready")" >"$RUN_DIR/seed.log" 2>&1 &
seed_pid=$!

ready=0
for _ in $(seq 1 240); do
    kill -0 "$seed_pid" 2>/dev/null || break
    if [[ -f "$RUN_DIR/seed-ready" ]]; then
        ready=1
        break
    fi
    sleep 0.5
done
if [[ "$ready" != "1" ]]; then
    tail -n 30 "$RUN_DIR/seed.log" >&2 || true
    die "the demo seed did not finish"
fi
# Hosts need a moment after the handshake to count as online and to have reported once
sleep 8

log_info "taking the screenshots"
(cd web && GW_SMOKE_URL="$URL" GW_DEMO_CREDENTIALS="$(native_path "$RUN_DIR/credentials.json")" pnpm exec playwright test -c playwright.config.ts --project=docs-screenshots "$@")

log_ok "screenshots written to docs/images/screenshots/"
