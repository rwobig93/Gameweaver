#!/usr/bin/env bash
# Visual and accessibility specs (web/e2e/visual.spec.ts, a11y.spec.ts) in the pinned browser image.
# The committed baselines in web/e2e/visual/ only match that image, so nothing else may write them.
#
# Usage: scripts/ci/test-ui.sh [--docker] [--update] [-- playwright args]
#   (none)    run inside the image, as the test:web-ui job does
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
while (($# > 0)); do
    case "$1" in
        --docker) docker_mode=1 ;;
        --update) update=1 ;;
        --)
            shift
            break
            ;;
        *) die "usage: scripts/ci/test-ui.sh [--docker] [--update] [-- playwright args]" ;;
    esac
    shift
done

# Runs this script in the image. The repository is mounted read-only and copied, because the host's
# node_modules holds binaries of another platform; only results and new baselines are written back.
run_in_docker() {
    require_cmd docker
    local image root args=() writable=()
    image="$(sed -n 's/^PLAYWRIGHT_IMAGE=//p' "$GW_ROOT/ci/image-pins.env")"
    [[ -n "$image" ]] || die "ci/image-pins.env has no PLAYWRIGHT_IMAGE"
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

# The image ships Node and npm; pnpm comes at the version web/package.json names.
ensure_pnpm() {
    local want
    want="$(sed -n 's/.*"packageManager" *: *"pnpm@\([^"+]*\).*/\1/p' "$GW_ROOT/web/package.json")"
    [[ -n "$want" ]] || die "web/package.json names no pnpm version"
    if [[ "$(pnpm --version 2>/dev/null || true)" != "$want" ]]; then
        npm install --global --no-fund --no-audit "pnpm@$want"
    fi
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

args=(--project=a11y --project=visual --workers="${GW_UI_WORKERS:-4}" --reporter=line)
if ((update)); then
    # A full update starts from nothing, so no baseline outlives its scene
    (($# > 0)) || rm -rf "${GW_ROOT:?}/$BASELINES"
    args+=(--update-snapshots)
fi

log_info "playwright test ${args[*]} $*"
GW_VISUAL=1 pnpm exec playwright test "${args[@]}" "$@"

log_ok "visual and accessibility specs passed"
