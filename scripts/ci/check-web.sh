#!/usr/bin/env bash
# Web static checks shared by local development and CI: typecheck and lint.
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT/web"
require_cmd pnpm

log_info "pnpm install --frozen-lockfile"
pnpm install --frozen-lockfile

log_info "pnpm typecheck"
pnpm typecheck

log_info "pnpm lint"
pnpm lint

bash "$GW_ROOT/scripts/ci/check-styles.sh"

log_ok "web checks passed"
