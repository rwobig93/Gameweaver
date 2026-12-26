#!/usr/bin/env bash
# Generates THIRD_PARTY_LICENSES.md, the license inventory every package ships: the Rust crates of
# the release dependency graph (cargo-about, config in packaging/licenses/about.toml) and the
# production web packages (pnpm licenses list --prod --json), rendered by packaging/licenses/render.mjs.
#
# Usage: scripts/ci/licenses.sh [--out <file>]
#   --out   default dist/THIRD_PARTY_LICENSES.md
#
# Fails, writing nothing, when a crate or package has a license outside the allow list of deny.toml
# (plus the web-only extras in packaging/licenses/policy.json) or none, or when the accepted list of
# about.toml differs from deny.toml. cargo-about comes from PATH when it has the pinned version
# (ABOUT_VERSION in ci/tool-versions.env); on x86_64 Linux it is otherwise downloaded and checked
# against ABOUT_SHA256_X86_64_LINUX_MUSL; other hosts install it with cargo. Needs network access
# for crates.io and the npm registry (or warm caches); installs the web dependencies into web/node_modules.
#
# Exit: 0 written, or skipped on a main pipeline without VERSION; 1 a step failed.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/package.sh
source "$GW_ROOT/scripts/lib/package.sh"
# shellcheck source=../../ci/tool-versions.env
source "$GW_ROOT/ci/tool-versions.env"

readonly LICENSES_DIR="$GW_ROOT/packaging/licenses"

usage() { die "usage: scripts/ci/licenses.sh [--out <file>]"; }

# Prints the path of a cargo-about binary of the pinned version.
cargo_about() {
    local found got dir url
    if found="$(command -v cargo-about)" && got="$("$found" about --version 2>/dev/null)" && [[ "$got" == *"$ABOUT_VERSION"* ]]; then
        printf '%s' "$found"
        return 0
    fi
    dir="$WORK/cargo-about"
    mkdir -p "$dir"
    if [[ "$(uname -s)-$(uname -m)" == Linux-x86_64 ]]; then
        require_cmd curl
        url="https://github.com/EmbarkStudios/cargo-about/releases/download/$ABOUT_VERSION/cargo-about-$ABOUT_VERSION-x86_64-unknown-linux-musl.tar.gz"
        curl --fail --silent --show-error --location --proto '=https' --retry 3 --output "$dir/cargo-about.tar.gz" "$url" ||
            die "could not download cargo-about $ABOUT_VERSION"
        [[ "$(sha256sum "$dir/cargo-about.tar.gz" | cut -d' ' -f1)" == "$ABOUT_SHA256_X86_64_LINUX_MUSL" ]] ||
            die "the cargo-about $ABOUT_VERSION download does not match ABOUT_SHA256_X86_64_LINUX_MUSL"
        tar -xzf "$dir/cargo-about.tar.gz" -C "$dir" --strip-components=1 "cargo-about-$ABOUT_VERSION-x86_64-unknown-linux-musl/cargo-about"
    else
        cargo install cargo-about --locked --features cli --version "$ABOUT_VERSION" --root "$dir" >&2 || die "could not install cargo-about $ABOUT_VERSION"
        mv "$dir/bin/cargo-about" "$dir/cargo-about"
    fi
    printf '%s' "$dir/cargo-about"
}

main() {
    local out="dist/THIRD_PARTY_LICENSES.md"
    while [[ $# -gt 0 ]]; do
        [[ $# -ge 2 && "$1" == --out ]] || usage
        out="$2"
        shift 2
    done
    cd "$GW_ROOT" || exit 1
    if no_release_on_main; then return 0; fi
    require_cmd cargo
    require_cmd node
    require_cmd pnpm

    WORK="$(mktemp -d)"
    trap 'rm -rf "$WORK"' EXIT
    local about
    about="$(cargo_about)"

    log_info "cargo-about $ABOUT_VERSION: Rust crates of the four release targets"
    "$about" about generate --locked --fail --workspace --format json \
        --config "$LICENSES_DIR/about.toml" --output-file "$WORK/rust.json" ||
        die "cargo-about found a crate whose license is not on the allow list or could not be read"

    log_info "pnpm: production web packages"
    (cd web && pnpm install --frozen-lockfile >&2 && pnpm licenses list --prod --json >"$WORK/web.json") ||
        die "could not list the web licenses"

    mkdir -p "$(dirname "$out")"
    node "$LICENSES_DIR/render.mjs" --rust "$WORK/rust.json" --web "$WORK/web.json" \
        --about "$LICENSES_DIR/about.toml" --deny "$GW_ROOT/deny.toml" --policy "$LICENSES_DIR/policy.json" \
        --out "$WORK/THIRD_PARTY_LICENSES.md" || die "rendering the license inventory failed"
    install -m 0644 "$WORK/THIRD_PARTY_LICENSES.md" "$out"
    log_ok "$out ($(wc -c <"$out" | tr -d ' ') bytes)"
}

main "$@"
