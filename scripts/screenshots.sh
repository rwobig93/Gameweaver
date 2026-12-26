#!/usr/bin/env bash
# Regenerates the documentation screenshots in docs/images/screenshots/.
#
# Builds the web app and a debug gw-server with the `demo` feature, starts the server on a throwaway
# SQLite database under temp/screenshots/, seeds it with `gw-server demo seed` (accounts, games,
# servers, history and three fake hosts that stay connected) and runs the Playwright
# `docs-screenshots` project against it. Everything is stopped and removed afterward.
#
# Usage: scripts/screenshots.sh [--docker] [playwright args]
#   (none)    run here, for working on the spec; fonts differ from the committed images
#   --docker  build in the pipeline image and capture in PLAYWRIGHT_IMAGE (both pinned in
#             ci/image-pins.env), then reduce the images to a palette. Only this writes images to
#             commit. Without playwright args, images the spec no longer takes are deleted.
#
# Environment:
#   GW_SHOTS_HTTP_PORT   web and API port on 127.0.0.1 (default 18180)
#   GW_SHOTS_WOVEN_PORT  Woven listener port on 127.0.0.1 (default 17543)
#   GW_SHOTS_SERVER_BIN  use this gw-server binary (built with the `demo` feature) instead of building one
#   GW_SHOTS_SKIP_BUILD  set to 1 to reuse the existing web/dist and gw-server binary
#   GW_SHOTS_KEEP        set to 1 to keep temp/screenshots/ (server.log, seed.log, data) after the run
# shellcheck source=lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

readonly IMAGES="docs/images/screenshots"

# Windows binaries need drive-letter paths; elsewhere the path is used as is.
native_path() { cygpath -m "$1" 2>/dev/null || printf '%s' "$1"; }

# Builds the server in the pipeline image, whose static binary also runs in the browser image. Shares
# the cache volumes of scripts/ci/ci-ready.sh; fresh volumes are root-owned, so they are handed to the
# image user first.
build_server_in_docker() {
    local image="$1" root="$2" target_volume="$3" name="$4" toolchain="$5"
    local volumes=(
        -v "$target_volume:/cache/target"
        -v gw-ci-ready-cargo-registry:/home/pipeline/.cargo/registry
        -v gw-ci-ready-cargo-git:/home/pipeline/.cargo/git
    )
    MSYS_NO_PATHCONV=1 docker run --rm --name "$name" --user 0 "${volumes[@]}" --entrypoint sh "$image" -c '
        for d in /cache/target /home/pipeline/.cargo/registry /home/pipeline/.cargo/git; do
            [ "$(stat -c %u "$d")" = 1000 ] || chown -R 1000:1000 "$d"
        done'
    MSYS_NO_PATHCONV=1 docker run --rm --init --name "$name" "${volumes[@]}" \
        -v "$root:/work:ro" -w /work \
        -e CARGO_TARGET_DIR=/cache/target -e CARGO_PROFILE_DEV_DEBUG=0 -e CARGO_INCREMENTAL=0 \
        -e RUSTUP_TOOLCHAIN="$toolchain" \
        "$image" bash -c '
            set -euo pipefail
            rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal --no-self-update
            cargo build -p gw-server --features demo --locked'
}

# Runs this script in the browser image. The repository is mounted read-only and copied, because the
# host's node_modules holds binaries of another platform; only the images are written back. The demo
# database lives in memory, so a slow disk cannot delay the server.
run_in_docker() {
    require_cmd docker
    local build_image browser_image root toolchain target_volume full=1
    build_image="$(image_pin PIPELINE_IMAGE_DIGEST)"
    browser_image="$(image_pin PLAYWRIGHT_IMAGE)"
    root="$(native_path "$GW_ROOT")"
    toolchain="$(sed -n 's/^channel *= *"\([^"]*\)".*/\1/p' "$GW_ROOT/rust-toolchain.toml")"
    target_volume="gw-ci-ready-target-$toolchain"
    (($# == 0)) || full=0
    local name="gw-screenshots-$$"
    # shellcheck disable=SC2064
    trap "docker rm -f $name >/dev/null 2>&1 || true" EXIT
    trap 'exit 130' INT TERM

    log_info "building gw-server with the demo feature in the pipeline image"
    build_server_in_docker "$build_image" "$root" "$target_volume" "$name" "$toolchain"

    log_info "taking the screenshots in the browser image"
    mkdir -p "$GW_ROOT/$IMAGES"
    # shellcheck disable=SC2016
    MSYS_NO_PATHCONV=1 docker run --rm --init --name "$name" \
        -v "$root:/src:ro" -v "$root/$IMAGES:/out" \
        -v "$target_volume:/cache/target:ro" \
        --tmpfs /work/temp \
        -v gw-test-ui-pnpm:/pnpm-store -e pnpm_config_store_dir=/pnpm-store \
        -e GW_SHOTS_SERVER_BIN=/cache/target/debug/gw-server -e GW_SHOTS_FULL="$full" \
        "$browser_image" bash -c '
            set -euo pipefail
            apt-get update -qq
            apt-get install -y -qq --no-install-recommends pngquant >/dev/null
            mkdir -p /work
            tar -C /src --exclude=node_modules --exclude=dist -cf - web scripts ci/image-pins.env | tar -C /work -xf -
            bash /work/scripts/screenshots.sh "$@"
            cd /work/docs/images/screenshots
            # An image that would lose visible quality is kept as it was taken
            pngquant --quality 90-100 --speed 1 --strip --force --ext .png ./*.png || (($? == 99))
            if ((GW_SHOTS_FULL)); then find /out -mindepth 1 -name "*.png" -delete; fi
            cp ./*.png /out/
        ' _ "$@"
    log_ok "screenshots written to $IMAGES/"
}

if [[ "${1:-}" == "--docker" ]]; then
    shift
    run_in_docker "$@"
    exit
fi

cd "$GW_ROOT"
if [[ -d /ms-playwright ]]; then ensure_pnpm; fi
require_cmd pnpm
require_cmd curl

HTTP_PORT="${GW_SHOTS_HTTP_PORT:-18180}"
WOVEN_PORT="${GW_SHOTS_WOVEN_PORT:-17543}"
RUN_DIR="$GW_ROOT/temp/screenshots"
URL="http://127.0.0.1:$HTTP_PORT"
server_pid=""
seed_pid=""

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
    (cd web && pnpm install --frozen-lockfile && pnpm exec vite build)
    if [[ -z "${GW_SHOTS_SERVER_BIN:-}" ]]; then
        require_cmd cargo
        log_info "building gw-server with the demo feature"
        cargo build -p gw-server --features demo --locked
    fi
fi

SERVER_BIN="${GW_SHOTS_SERVER_BIN:-${CARGO_TARGET_DIR:-$GW_ROOT/target}/debug/gw-server}"
[[ -x "$SERVER_BIN" || -x "$SERVER_BIN.exe" ]] || die "gw-server binary not found at $SERVER_BIN"

rm -rf "$RUN_DIR"
mkdir -p "$RUN_DIR/data"
DATA_DIR="$(native_path "$RUN_DIR/data")"
cat >"$RUN_DIR/server.toml" <<TOML
[http]
bind = "127.0.0.1:$HTTP_PORT"
public_url = "$URL"
web_dir = "$(native_path "$GW_ROOT/web/dist")"

[woven]
bind = "127.0.0.1:$WOVEN_PORT"
public_host = "gameweaver.example.com"

[security]
cookie_secure = false
kek_file = "$(native_path "$RUN_DIR/kek")"

[log]
level = "info"
format = "text"

[paths]
data_dir = "$DATA_DIR"
TOML

# The server and its up-to-date hosts present a release instead of 0.0.0
export GW_DEMO_RELEASE=1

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
    --config "$(native_path "$RUN_DIR/server.toml")" \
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

log_info "taking the screenshots"
(cd web && GW_SMOKE_URL="$URL" GW_DEMO_CREDENTIALS="$(native_path "$RUN_DIR/credentials.json")" pnpm exec playwright test -c playwright.config.ts --project=docs-screenshots "$@")

log_ok "screenshots written to docs/images/screenshots/"
