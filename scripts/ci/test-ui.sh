#!/usr/bin/env bash
# Playwright specs in the pinned browser image. By default the visual and accessibility specs
# (web/e2e/visual.spec.ts, a11y.spec.ts); the committed baselines in web/e2e/visual/ only match that
# image, so nothing else may write them.
#
# Usage: scripts/ci/test-ui.sh [--mocked | --smoke] [--docker] [--update] [-- playwright args]
#   (none)    run inside the image, as the test:web-ui job does
#   --mocked  the mocked specs (Playwright project "mocked") instead, as test:e2e-mocked does; one
#             retry, and specs that passed only on it are listed as flaky
#   --smoke   scripts/ci/e2e-smoke.sh against the built server in dist/e2e/debug/ and web/dist, as
#             test:e2e-smoke does; runs inside the image only
#   --docker  start PLAYWRIGHT_IMAGE of ci/image-pins.env and run there, on a copy of web/
#   --update  rewrite the baselines; without playwright args, baselines of removed scenes are deleted
#   Diff images and traces of a failing run land in temp/playwright/.
#
# Env:
#   GW_UI_WORKERS  parallel browsers, default 4
# Exit: 0 all specs passed; otherwise the status of the failing step.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

readonly BASELINES="web/e2e/visual"
readonly RESULTS="temp/playwright"

docker_mode=0
update=0
suite=ui
while (($# > 0)); do
    case "$1" in
        --mocked) suite=mocked ;;
        --smoke) suite=smoke ;;
        --docker) docker_mode=1 ;;
        --update) update=1 ;;
        --)
            shift
            break
            ;;
        *) die "usage: scripts/ci/test-ui.sh [--mocked | --smoke] [--docker] [--update] [-- playwright args]" ;;
    esac
    shift
done
[[ "$suite" == ui ]] || ((!update)) || die "--update rewrites visual baselines; it takes no --$suite"
[[ "$suite" != smoke ]] || ((!docker_mode)) || die "--smoke needs a built server; locally run scripts/ci/e2e-smoke.sh"

# Runs this script in the image. The repository is mounted read-only and copied, because the host's
# node_modules holds binaries of another platform; only results and new baselines are written back.
run_in_docker() {
    require_cmd docker
    local image root args=() writable=()
    [[ "$suite" == ui ]] || args+=("--$suite")
    image="$(image_pin PLAYWRIGHT_IMAGE)"
    root="$(cygpath -m "$GW_ROOT" 2>/dev/null || printf '%s' "$GW_ROOT")"
    mkdir -p "$GW_ROOT/$RESULTS" "$GW_ROOT/$BASELINES"
    writable=(-v "$root/$RESULTS:/out/results")
    if ((update)); then
        args+=(--update)
        writable+=(-v "$root/$BASELINES:/out/baselines")
    fi
    local name="gw-test-ui-$$"
    # shellcheck disable=SC2064
    trap "docker rm -f $name >/dev/null 2>&1 || true" EXIT
    trap 'exit 130' INT TERM
    # shellcheck disable=SC2016
    MSYS_NO_PATHCONV=1 docker run --rm --init --name "$name" \
        -v "$root:/src:ro" "${writable[@]}" \
        -v gw-test-ui-pnpm:/pnpm-store \
        -e pnpm_config_store_dir=/pnpm-store \
        -e GW_UI_WORKERS="${GW_UI_WORKERS:-4}" \
        "$image" bash -c '
            set -euo pipefail
            mkdir -p /work
            tar -C /src --exclude=node_modules --exclude=dist -cf - web scripts/ci/test-ui.sh scripts/lib/common.sh | tar -C /work -xf -
            status=0
            bash /work/scripts/ci/test-ui.sh "$@" || status=$?
            find /out/results -mindepth 1 -delete
            if [[ -d /work/temp/playwright ]]; then cp -r /work/temp/playwright/. /out/results/; fi
            if [[ -d /out/baselines && $status -eq 0 ]]; then
                find /out/baselines -mindepth 1 -delete
                cp /work/web/e2e/visual/*.png /out/baselines/
            fi
            exit "$status"
        ' _ "${args[@]}" -- "$@"
}

if ((docker_mode)); then
    run_in_docker "$@"
    exit
fi

[[ -d /ms-playwright ]] || die "not the browser image; run scripts/ci/test-ui.sh --docker (just test-ui)"
ensure_pnpm
cd "$GW_ROOT/web"

log_info "pnpm install --frozen-lockfile"
pnpm install --frozen-lockfile

if [[ "$suite" == smoke ]]; then
    export CARGO_TARGET_DIR="$GW_ROOT/dist/e2e" GW_WEB_DIR="$GW_ROOT/web/dist"
    [[ -x "$CARGO_TARGET_DIR/debug/gw-server" ]] || die "no gw-server in $CARGO_TARGET_DIR/debug"
    [[ -f "$GW_WEB_DIR/index.html" ]] || die "no web build in $GW_WEB_DIR"
    GW_SMOKE_SKIP_BUILD=1 bash "$GW_ROOT/scripts/ci/e2e-smoke.sh" --reporter=line --trace=retain-on-failure "$@"
    exit
fi

if [[ "$suite" == mocked ]]; then
    log_info "playwright test --project=mocked $*"
    pnpm exec playwright test --project=mocked --workers="${GW_UI_WORKERS:-4}" --reporter=line \
        --retries=1 --trace=retain-on-failure "$@"
    log_ok "mocked specs passed"
    exit
fi

args=(--project=a11y --project=visual --workers="${GW_UI_WORKERS:-4}" --reporter=line)
if ((update)); then
    # A full update starts from nothing, so no baseline outlives its scene
    (($# > 0)) || rm -rf "${GW_ROOT:?}/$BASELINES"
    args+=(--update-snapshots)
fi

log_info "playwright test ${args[*]} $*"
GW_VISUAL=1 pnpm exec playwright test "${args[@]}" "$@"

log_ok "visual and accessibility specs passed"
