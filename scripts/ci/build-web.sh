#!/usr/bin/env bash
# Builds the web app once into web/dist, which gw-server embeds at compile time and the Linux
# release builds receive as a job artifact.
#
# Usage: scripts/ci/build-web.sh
#
# Env:
#   GW_VERSION      version stamped into web/package.json (see set-version.sh)
#   GW_BUILD_ID     build id baked into the bundle, [A-Za-z0-9._-]{1,64}; default is the short
#                   commit hash (vite.config.ts)
#
# After the build it checks that web/dist/build-id.txt holds a valid id and that the same id is
# present in the JavaScript bundle, because the server compares the two at run time.
# Exit: 0 built and checked; 1 missing tool, failed install or build, or an id mismatch.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=set-version.sh
source "$(dirname "${BASH_SOURCE[0]}")/set-version.sh"

cd "$GW_ROOT" || exit 1

require_cmd node
require_cmd pnpm

set_version

cd web || exit 1
log_info "pnpm install --frozen-lockfile"
pnpm install --frozen-lockfile

log_info "pnpm build"
pnpm build

readonly ID_FILE="dist/build-id.txt"
[[ -f "$ID_FILE" ]] || die "web/$ID_FILE was not written"
build_id="$(tr -d '[:space:]' <"$ID_FILE")"
[[ "$build_id" =~ ^[A-Za-z0-9._-]{1,64}$ ]] || die "web/$ID_FILE holds an invalid build id: '$build_id'"
grep -rqF --include='*.js' -- "$build_id" dist/assets || die "build id $build_id is not in the bundle"

log_ok "web build $build_id ($(du -sh dist | cut -f1), $(find dist -type f | wc -l) files)"
