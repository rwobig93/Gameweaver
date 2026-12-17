#!/usr/bin/env bash
# Installs or validates the developer toolchain. Idempotent; prints what it skipped.
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

cd "$GW_ROOT"

# Pinned cargo tools as name@version; just and sqlx-cli are handled separately.
readonly CARGO_TOOLS=(
    "cargo-nextest@0.9.154"
    "cargo-deny@0.22.3"
    "cargo-llvm-cov@0.9.4"
    "git-cliff@2.14.2"
)

installed_version() {
    cargo install --list | sed -n "s/^$1 v\([^ :]*\).*/\1/p" | head -n 1
}

setup_rust() {
    require_cmd rustup
    local channel
    channel="$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)"
    if rustc --version | grep -q "^rustc $channel "; then
        log_skip "rust toolchain $channel already active"
    else
        log_info "installing rust toolchain $channel"
        rustup toolchain install
    fi
}

# Node is validated, not installed. The exact .node-version is preferred; any
# major at or above the web/package.json engines minimum is accepted with a warning.
setup_node() {
    require_cmd node
    local wanted actual min_major
    wanted="$(tr -d '[:space:]' <.node-version)"
    actual="$(node --version)"
    actual="${actual#v}"
    min_major="$(sed -n 's/.*"node": *">=\([0-9]*\).*/\1/p' web/package.json)"
    if [[ "$actual" == "$wanted" ]]; then
        log_skip "node $actual matches .node-version"
    elif ((${actual%%.*} >= ${min_major:-0})); then
        log_warn "node $actual differs from .node-version $wanted (engines >=$min_major satisfied)"
    else
        die "node $actual is below the required major $min_major (.node-version $wanted)"
    fi
}

# pnpm is provided by corepack from the packageManager field when available.
setup_pnpm() {
    local wanted
    wanted="$(sed -n 's/.*"packageManager": *"pnpm@\([^"]*\)".*/\1/p' web/package.json)"
    if command -v corepack >/dev/null 2>&1; then
        log_info "enabling pnpm via corepack"
        corepack enable pnpm || log_warn "corepack enable failed; continuing with the pnpm on PATH"
    fi
    require_cmd pnpm
    local actual
    actual="$(cd web && pnpm --version)"
    if [[ "$actual" == "$wanted" ]]; then
        log_skip "pnpm $actual matches packageManager"
    else
        log_warn "pnpm $actual differs from packageManager $wanted"
    fi
}

setup_cargo_tools() {
    require_cmd cargo
    local spec name version current
    for spec in "${CARGO_TOOLS[@]}"; do
        name="${spec%@*}"
        version="${spec#*@}"
        current="$(installed_version "$name")"
        if [[ "$current" == "$version" ]]; then
            log_skip "$name $version already installed"
        else
            log_info "installing $name $version (installed: ${current:-none})"
            cargo install --locked "$name" --version "$version"
        fi
    done

    if [[ -n "$(installed_version just)" ]]; then
        log_skip "just already installed"
    else
        log_info "installing just"
        cargo install --locked just
    fi

    if [[ -n "$(installed_version sqlx-cli)" ]]; then
        log_skip "sqlx-cli already installed"
    else
        log_info "installing sqlx-cli"
        cargo install --locked sqlx-cli --no-default-features --features sqlite,postgres,rustls
    fi
}

setup_hooks() {
    if [[ "$(git config --get core.hooksPath || true)" == ".githooks" ]]; then
        log_skip "git hooks already configured"
    else
        log_info "configuring git hooks"
        git config core.hooksPath .githooks
    fi
}

setup_rust
setup_node
setup_pnpm
setup_cargo_tools
setup_hooks
log_ok "dev environment ready"
