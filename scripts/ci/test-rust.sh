#!/usr/bin/env bash
# Rust tests shared by local development and CI: nextest and doc tests.
#
# Env (all optional; CI uses the defaults):
#   GW_NEXTEST_PROFILE  nextest profile, default ci
#   GW_NEXTEST_ARGS     extra nextest arguments, split on spaces (for example --stress-count 3)
#   GW_NEXTEST_FILTER   nextest filterset, passed as one -E argument
#   GW_SKIP_DOCTESTS    1 = skip the doc tests
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT"
require_cmd cargo

profile="${GW_NEXTEST_PROFILE:-ci}"
extra=()
if [[ -n "${GW_NEXTEST_FILTER:-}" ]]; then
    extra+=(-E "$GW_NEXTEST_FILTER")
fi
if [[ -n "${GW_NEXTEST_ARGS:-}" ]]; then
    read -r -a more <<<"$GW_NEXTEST_ARGS"
    extra+=("${more[@]}")
fi

log_info "cargo nextest (profile $profile)"
cargo nextest run --workspace --locked --profile "$profile" --no-tests=pass ${extra[@]+"${extra[@]}"}

if [[ "${GW_SKIP_DOCTESTS:-0}" == "1" ]]; then
    log_skip "cargo test --doc"
else
    log_info "cargo test --doc"
    cargo test --workspace --doc --locked
fi

log_ok "rust tests passed"
