#!/usr/bin/env bash
# Fails when the committed generated web bindings differ from a fresh generation.
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

require_cmd git
cd "$GW_ROOT"

paths=(web/src/lib/api/gen web/src/lib/protocol/gen)

bash scripts/ci/gen.sh

log_info "validate the OpenAPI document"
(cd web && pnpm exec validate-api src/lib/api/gen/openapi.json)

# Porcelain status also reports untracked and deleted files, which `git diff` alone misses.
if [[ -n "$(git status --porcelain -- "${paths[@]}")" ]]; then
    git status --short -- "${paths[@]}" >&2
    git --no-pager diff --stat -- "${paths[@]}" >&2 || true
    die "generated files are out of date: run 'just gen' and commit the result"
fi

log_ok "generated files match the committed ones"
