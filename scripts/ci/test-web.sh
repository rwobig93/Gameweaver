#!/usr/bin/env bash
# Web unit tests shared by local development and CI.
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT/web"
require_cmd pnpm

log_info "pnpm install --frozen-lockfile"
pnpm install --frozen-lockfile

log_info "pnpm test $*"
pnpm test "$@"

log_ok "web tests passed"
