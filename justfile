set windows-shell := ["pwsh", "-NoLogo", "-NoProfile", "-Command"]

export CARGO_INCREMENTAL := "0"
export CARGO_TERM_COLOR := "always"

# List recipes
default:
    @just --list

# Install or validate the developer toolchain
setup:
    {{ if os_family() == "windows" { "./scripts/setup-dev.ps1" } else { "bash scripts/setup-dev.sh" } }}

# Run gw-server and the web dev server
dev:
    {{ if os_family() == "windows" { "./scripts/dev.ps1" } else { "bash scripts/dev.sh" } }}

# Format Rust and web code
fmt:
    cargo fmt --all
    cd web; pnpm format

# Static checks for Rust and web
lint:
    bash scripts/ci/check-rust.sh
    bash scripts/ci/check-web.sh

# Unit tests for Rust and web
test:
    bash scripts/ci/test-rust.sh
    bash scripts/ci/test-web.sh

# Build the Rust workspace and the web app
build:
    cargo build --workspace --locked
    cd web; pnpm build

# Regenerate the OpenAPI document and the web API and protocol types
gen:
    bash scripts/ci/gen.sh

# Reset the local development database (placeholder)
db-reset:
    echo "db-reset: not implemented yet"

# Install the git hooks
hooks:
    git config core.hooksPath .githooks

# Lint commit subjects in base..head
lint-commits base="origin/develop" head="HEAD":
    bash scripts/ci/lint-commits.sh {{ base }} {{ head }}

# Regenerate the documentation screenshots from seeded demo data in the pinned images (needs Docker; Windows runs it through Git Bash)
screenshots *args:
    {{ if os_family() == "windows" { "./scripts/screenshots.ps1" } else { "bash scripts/screenshots.sh --docker" } }} {{ args }}

# Lint and test
verify: lint test

# Check repository file structure against docs/dev/conventions.md
check-structure:
    bash scripts/ci/check-structure.sh

# Check that text, names and file names are in US English
check-spelling:
    bash scripts/ci/check-spelling.sh

# Visual and accessibility specs in the pinned CI browser image (Docker); --update regenerates the baselines
test-ui *args:
    bash scripts/ci/test-ui.sh --docker {{ args }}

# Build, start a real gw-server on a throwaway data directory and run the Playwright smoke specs against it
e2e-smoke *args:
    bash scripts/ci/e2e-smoke.sh {{ args }}

# Replace the built-in game catalog by a published one: the full id of a commit of its stable branch; review the diff (network, needs minisign 2)
update-catalog commit *args:
    node scripts/update-catalog.mjs {{ commit }} {{ args }}

# Test the script behind update-catalog (no network, needs minisign 2)
test-update-catalog:
    node --test scripts/ci/tests/update-catalog.mjs

# Test the next-version and release-notes scripts on throwaway repositories (needs git-cliff)
test-release-scripts:
    bash scripts/ci/tests/release-versioning.sh

# Fast pre-push check of what changed against origin/develop in the pipeline image; --full is the one-off worst-case run (see --help)
ci-ready *args:
    bash scripts/ci/ci-ready.sh {{ args }}

# Build the server image for one architecture from a local musl binary and Woven bundle directory (see --help)
docker-build *args:
    bash scripts/docker-build-local.sh {{ args }}

# Test the Windows install script helpers and zip packaging (Windows only; no elevation)
test-windows-packaging:
    ./scripts/ci/test-windows-packaging.ps1
