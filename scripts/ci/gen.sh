#!/usr/bin/env bash
# Regenerate the committed web bindings: the OpenAPI document and its TypeScript types
# (web/src/lib/api/gen) and the ts-rs protocol types (web/src/lib/protocol/gen).
# Shared by `just gen` and scripts/ci/check-codegen.sh.
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT"
require_cmd cargo
require_cmd pnpm

api_gen=web/src/lib/api/gen
protocol_gen=web/src/lib/protocol/gen

# Clear both outputs so a removed route or type leaves no stale file behind.
rm -rf "${GW_ROOT:?}/$api_gen" "${GW_ROOT:?}/$protocol_gen"

log_info "gen_openapi -> $api_gen/openapi.json"
cargo run --quiet --locked -p gw-server --bin gen_openapi

log_info "gw-protocol export_bindings -> $protocol_gen"
cargo test --quiet --locked -p gw-protocol export_bindings

cd "$GW_ROOT/web"
log_info "pnpm install --frozen-lockfile"
pnpm install --frozen-lockfile

log_info "openapi-typescript -> src/lib/api/gen/schema.d.ts"
pnpm exec openapi-typescript src/lib/api/gen/openapi.json -o src/lib/api/gen/schema.d.ts

# ts-rs output is canonical for src/lib/protocol/gen (every cargo test rewrites it), so it is not reformatted.
log_info "biome format"
pnpm exec biome format --write src/lib/api/gen

log_ok "generated files are up to date"
