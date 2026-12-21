#!/usr/bin/env bash
# Proves a branch is ready for the pipeline before it is pushed: runs the CI lint and test
# scripts inside the pipeline image on a constrained docker container, with no test retries and
# the Rust tests repeated, so timing-sensitive tests fail here instead of on the shared runner.
#
# Usage: scripts/ci/ci-ready.sh [options]      (or: just ci-ready [options])
#   --runs N          Rust test repetitions through nextest stress mode (default 3)
#   --cpus N          container CPU limit (default 4)
#   --memory SIZE     container memory limit, docker syntax (default 8g)
#   --filter EXPR     nextest filterset passed as -E (for example 'package(gw-protocol)')
#   --skip-lint       skip fmt, clippy, cargo-deny and the structure check
#   --skip-web        skip the web tests
#   --codegen         also run the generated-files drift check (builds gw-server)
#   --windows         also run the Rust tests natively on this Windows host (ready profile)
#   --postgres        also run the PostgreSQL half like the pipeline's test:rust job: a throwaway
#                     PostgreSQL container (the CI service image and flags, trust auth, on a
#                     private docker network with no published port) is removed on exit
#   --pull            pull the pipeline image before running
#   -h, --help        show this help
#
# Env: PIPELINE_IMAGE overrides the image (default: the one in .gitlab-ci.yml).
#
# The Rust tests run like the pipeline's test:rust job (test-rust.sh pipeline): one build, the
# doc tests, the SQLite run and, with --postgres, the PostgreSQL run.
#
# The repository is mounted into the container; cargo target, cargo registry
# and web/node_modules live in named docker volumes (gw-ci-ready-*), so the host
# target/ and node_modules stay untouched and reruns are warm. Remove them with
# `docker volume rm $(docker volume ls -q -f name=gw-ci-ready)`.
#
# Exit: 0 every stage passed (final line PASS); 1 any stage or run failed (final line FAIL).
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT"

runs=3 cpus=4 memory=8g filter="" skip_lint=0 skip_web=0 codegen=0 windows=0 postgres=0 pull=0 inside=0
log_file="${GW_CI_READY_LOG:-/tmp/ci-ready-tests.log}"

usage() { sed -n '2,/^# Exit:/s/^# \{0,1\}//p' "${BASH_SOURCE[0]}"; }

while (($#)); do
    case "$1" in
        --runs) runs="${2:?--runs needs a value}"; shift 2 ;;
        --cpus) cpus="${2:?--cpus needs a value}"; shift 2 ;;
        --memory) memory="${2:?--memory needs a value}"; shift 2 ;;
        --filter) filter="${2:?--filter needs a value}"; shift 2 ;;
        --skip-lint) skip_lint=1; shift ;;
        --skip-web) skip_web=1; shift ;;
        --codegen) codegen=1; shift ;;
        --windows) windows=1; shift ;;
        --postgres) postgres=1; shift ;;
        --pull) pull=1; shift ;;
        --inside) inside=1; shift ;;
        -h | --help) usage; exit 0 ;;
        *) die "unknown option: $1 (see --help)" ;;
    esac
done
[[ "$runs" =~ ^[1-9][0-9]*$ ]] || die "--runs must be a positive integer"

# --- stage helpers (both modes) ---------------------------------------------------------

declare -a stage_names=() stage_results=() stage_secs=()
failed=0

# stage <name> <command...>: runs the command, records its result and duration.
stage() {
    local name="$1" start rc=0
    shift
    log_info "stage: $name"
    start=$SECONDS
    "$@" || rc=$?
    stage_names+=("$name")
    stage_secs+=("$((SECONDS - start))")
    if ((rc == 0)); then
        stage_results+=(PASS)
        log_ok "$name ($((SECONDS - start))s)"
    else
        stage_results+=(FAIL)
        failed=1
        log_error "$name failed ($((SECONDS - start))s)"
    fi
}

print_stage_table() {
    local i
    printf '\n%-28s %-6s %s\n' STAGE RESULT SECONDS
    for i in "${!stage_names[@]}"; do
        printf '%-28s %-6s %s\n' "${stage_names[$i]}" "${stage_results[$i]}" "${stage_secs[$i]}"
    done
}

# Prints "<backend> run N: test name" for every failed test in a nextest log. test-rust.sh logs
# "nextest: <backend> run" before each run; under --stress-count each result line carries the
# iteration as [N/M] before the (i/total) counter. Plain POSIX awk, because the pipeline image
# ships busybox awk.
summarize_failures() {
    sed 's/\x1b\[[0-9;]*m//g' "$1" | awk '
        match($0, /nextest: [a-z]+ run/) { backend = substr($0, RSTART + 9, RLENGTH - 13) " " }
        /^[ \t]*(FAIL|TIMEOUT|SIGABRT|SIGSEGV|SIGKILL|LEAK-FAIL|EXEC-FAIL)[ \t]+\[/ {
            run = 1
            if (match($0, /\[[0-9]+\/[0-9]+\] \(/)) {
                tok = substr($0, RSTART + 1, RLENGTH)
                sub(/\/.*/, "", tok)
                run = tok
            }
            line = $0
            sub(/^.*\([ \t]*[0-9]+\/[0-9]+\)[ \t]*/, "", line)
            key = backend run "|" line
            if (!(key in seen)) { seen[key] = 1; print backend "run " run ": " line }
        }'
}

# --- inside the container ---------------------------------------------------------------

# Doc tests run once, never with --filter.
skip_doctests() { [[ -n "$filter" ]] && echo 1 || echo 0; }

run_tests() {
    local rc=0 backends=sqlite
    ((postgres)) && backends="sqlite postgres"
    GW_NEXTEST_PROFILE=ready GW_TEST_BACKENDS="$backends" \
        GW_NEXTEST_ARGS="--stress-count $runs" GW_NEXTEST_FILTER="$filter" \
        GW_SKIP_DOCTESTS="$(skip_doctests)" \
        bash scripts/ci/test-rust.sh pipeline 2>&1 | tee "$log_file" || rc=$?
    if ((rc != 0)); then
        local summary
        summary="$(summarize_failures "$log_file")"
        if [[ -n "$summary" ]]; then
            log_error "failing tests:"
            sed 's/^/  /' <<<"$summary" >&2
        fi
    fi
    return "$rc"
}

run_inside() {
    # The pipeline's rust-host-toolchain template, so rustup does not fetch the cross targets.
    RUSTUP_TOOLCHAIN="$(sed -n 's/^channel *= *"\([^"]*\)".*/\1/p' rust-toolchain.toml)"
    export RUSTUP_TOOLCHAIN
    git config --global --add safe.directory "$GW_ROOT"
    stage "toolchain" rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal --no-self-update \
        --component rustfmt --component clippy
    stage "preflight" bash scripts/ci/linux-preflight.sh rust cargo cargo-nextest cargo-deny node pnpm
    if ((skip_lint == 0)); then
        stage "lint:rust" bash scripts/ci/check-rust.sh
        stage "check-structure" sh scripts/ci/check-structure.sh
    fi
    if ((codegen == 1)); then
        stage "web deps" bash -c 'cd web && pnpm install --frozen-lockfile'
        stage "check-codegen" bash scripts/ci/check-codegen.sh
    fi
    stage "test:rust x$runs" run_tests
    if ((skip_web == 0)); then
        stage "test:web" bash scripts/ci/test-web.sh
    fi
    print_stage_table
    return "$failed"
}

if ((inside)); then
    run_inside
    exit $?
fi

# --- host -------------------------------------------------------------------------------

image="${PIPELINE_IMAGE:-$(sed -n 's/^ *PIPELINE_IMAGE: *//p' .gitlab-ci.yml | head -n 1)}"
[[ -n "$image" ]] || die "cannot determine the pipeline image; set PIPELINE_IMAGE"
require_cmd docker
docker info >/dev/null 2>&1 || die "docker is not running or not reachable"

if ((pull == 1)) || ! docker image inspect "$image" >/dev/null 2>&1; then
    log_info "pulling $image"
    docker pull "$image" >/dev/null || die "cannot pull $image; log in to the registry (docker login) or check the network"
fi

start_all=$SECONDS
args=(--inside --runs "$runs")
[[ -n "$filter" ]] && args+=(--filter "$filter")
((skip_lint)) && args+=(--skip-lint)
((skip_web)) && args+=(--skip-web)
((codegen)) && args+=(--codegen)
((postgres)) && args+=(--postgres)

# Fresh named volumes are root-owned; hand them to the image user once.
MSYS_NO_PATHCONV=1 docker run --rm --user 0 \
    -v gw-ci-ready-target:/cache/target \
    -v gw-ci-ready-cargo-registry:/home/pipeline/.cargo/registry \
    -v gw-ci-ready-cargo-git:/home/pipeline/.cargo/git \
    -v gw-ci-ready-node-modules:/work/web/node_modules \
    -v gw-ci-ready-pnpm-store:/pnpm/store \
    --entrypoint sh "$image" -c 'for d in /cache/target /home/pipeline/.cargo/registry /home/pipeline/.cargo/git /work/web/node_modules /pnpm/store; do [ "$(stat -c %u "$d")" = 1000 ] || chown -R 1000:1000 "$d"; done' ||
    die "cannot prepare the docker volumes"

container_name="gw-ci-ready-$$"
pg_name="gw-ci-ready-pg-$$"
network="gw-ci-ready-$$"

# Stops the test container and removes the PostgreSQL container (with its data volume) and
# network on every exit, including an interrupt or a timeout kill.
cleanup() {
    docker kill "$container_name" >/dev/null 2>&1 || true
    if ((postgres)); then
        docker rm -f -v "$pg_name" >/dev/null 2>&1 || true
        docker network rm "$network" >/dev/null 2>&1 || true
    fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM

# Waits until PostgreSQL accepts TCP connections. The image's first-start initialisation runs a
# temporary server on the unix socket only, so a TCP probe does not pass early.
wait_for_postgres() {
    local deadline=$((SECONDS + 60))
    until docker exec "$pg_name" pg_isready -q -h 127.0.0.1 -U gw_test -d gw_test; do
        ((SECONDS < deadline)) || die "PostgreSQL did not become ready within 60s (docker logs $pg_name)"
        sleep 1
    done
}

pg_env=()
if ((postgres)); then
    # The image (pinned digest) comes from the test:rust service; the flags match its command.
    pg_image="$(sed -n 's/^ *- name: \(postgres:[^ ]*\)$/\1/p' .gitlab/ci/test.yml | head -n 1)"
    [[ -n "$pg_image" ]] || die "cannot find the PostgreSQL service image in .gitlab/ci/test.yml"
    log_info "starting throwaway PostgreSQL $pg_image on network $network"
    docker network create "$network" >/dev/null || die "cannot create docker network $network"
    docker run -d --rm --name "$pg_name" --network "$network" \
        -e POSTGRES_USER=gw_test -e POSTGRES_DB=gw_test -e POSTGRES_HOST_AUTH_METHOD=trust \
        "$pg_image" postgres -c fsync=off -c synchronous_commit=off -c full_page_writes=off \
        -c max_connections=300 >/dev/null || die "cannot start PostgreSQL ($pg_image)"
    wait_for_postgres
    pg_env=(--network "$network" -e "GW_TEST_PG_URL=postgres://gw_test@$pg_name:5432/gw_test")
fi

# Same variables as .rust-test-memory in .gitlab/ci/test.yml. The container runs as the image
# user with its home on a volume-backed cargo registry; the repository is mounted read-write
# because the web and nextest steps write under it.
# MSYS_NO_PATHCONV stops Git Bash rewriting the container paths below.
log_info "docker run $image (cpus $cpus, memory $memory, runs $runs)"
container_rc=0
MSYS_NO_PATHCONV=1 docker run --rm --name "$container_name" ${pg_env[@]+"${pg_env[@]}"} \
    --cpus "$cpus" --memory "$memory" \
    -v "$GW_ROOT:/work" -w /work \
    -v gw-ci-ready-target:/cache/target \
    -v gw-ci-ready-cargo-registry:/home/pipeline/.cargo/registry \
    -v gw-ci-ready-cargo-git:/home/pipeline/.cargo/git \
    -v gw-ci-ready-node-modules:/work/web/node_modules \
    -v gw-ci-ready-pnpm-store:/pnpm/store \
    -e CARGO_TARGET_DIR=/cache/target \
    -e CARGO_BUILD_JOBS=4 \
    -e CARGO_PROFILE_DEV_DEBUG=0 \
    -e CARGO_PROFILE_TEST_DEBUG=0 \
    -e npm_config_store_dir=/pnpm/store \
    -e CI=true \
    "$image" bash scripts/ci/ci-ready.sh "${args[@]}" || container_rc=$?

windows_rc=0
if ((windows)); then
    log_info "native rust tests (ready profile, x$runs)"
    GW_NEXTEST_PROFILE=ready \
        GW_NEXTEST_ARGS="--stress-count $runs" GW_NEXTEST_FILTER="$filter" \
        GW_SKIP_DOCTESTS="$([[ -n "$filter" ]] && echo 1 || echo 0)" \
        bash scripts/ci/test-rust.sh || windows_rc=$?
fi

elapsed=$((SECONDS - start_all))
if ((container_rc == 0 && windows_rc == 0)); then
    log_ok "ci-ready PASS (${elapsed}s): ready to push"
else
    ((container_rc != 0)) && log_error "linux container checks failed (exit $container_rc)"
    ((windows_rc != 0)) && log_error "native windows tests failed (exit $windows_rc)"
    log_error "ci-ready FAIL (${elapsed}s): not ready to push"
    exit 1
fi
