#!/usr/bin/env bash
# Proves a branch is ready for the pipeline before it is pushed, in the pipeline image on docker.
#
# Default (fast, run before every push; target 5 minutes or less with warm caches): checks only
# what changed against the merge base with origin/develop, in an uncapped container using every
# host core. Changed paths map to crates through cargo metadata; the checks and seeds of the fuzz
# targets (fuzz/checks/, fuzz/corpus/) map to the crates whose tests replay them.
#   - cargo fmt --check of the changed crates (the whole workspace when rustfmt.toml or
#     rust-toolchain.toml changed or a Rust file lies outside every crate)
#   - clippy (all targets, -D warnings, --locked) for the changed crates; the whole workspace when
#     a workspace-wide file changed (root Cargo.toml, Cargo.lock, .cargo/, rust-toolchain.toml,
#     rustfmt.toml, clippy.toml, deny.toml, .config/); cargo-deny when a manifest, the lockfile or
#     deny.toml changed
#   - one nextest run (ready profile: no retries, no stress, SQLite only) and the doc tests of the
#     changed crates; a workspace-wide change tests no crate beyond those it touched, because the
#     whole-workspace test run costs far more than the budget (the pipeline runs it); the docs_sync
#     tests of gw-server and gw-woven run alone, and only when a docs file they read changed (see
#     docs_sync_files) and the crate itself did not change (its full test run covers them)
#   - structure and spelling checks when anything changed; docs link check when Markdown, docs/ or web/ changed
#   - web typecheck, lint and unit tests only when web/ changed; they run before the Rust tests and
#     not beside them, because a Rust build leaves them too little CPU to finish in time
# Nothing changed: nothing runs. A missing base ref falls back to develop, origin/main, main; with
# none of them every crate counts as changed and the check is slow.
#
# Usage: scripts/ci/ci-ready.sh [options]      (or: just ci-ready [options])
#   --base REF        compare against the merge base with REF (default origin/develop); HEAD checks
#                     only uncommitted changes
#   --paths FILE      check the paths listed in FILE (one per line) instead of the git changes
#   --skip-lint       skip fmt, clippy, cargo-deny and the structure and spelling checks
#   --skip-web        skip the web checks and tests
#   --filter EXPR     nextest filterset passed as -E (for example "package(gw-protocol)")
#   --pull            pull the pipeline image before running
#   --full            the one-off worst-case check, for flaky tests and release preparation (about
#                     an hour): the whole workspace in a constrained container, Rust tests
#                     repeated through nextest stress mode, no retries. Enables these options:
#     --runs N          Rust test repetitions (default 3)
#     --cpus N          container CPU limit (default 4)
#     --memory SIZE     container memory limit, docker syntax (default 8g)
#     --codegen         also run the generated-files drift check (builds gw-server)
#     --windows         also run the Rust tests natively on this Windows host (ready profile)
#     --postgres        also run the PostgreSQL half like the pipeline test:rust job: a throwaway
#                       PostgreSQL container (the CI service image and flags, trust auth, on a
#                       private docker network with no published port) is removed on exit
#   -h, --help        show this help
#
# Env: PIPELINE_IMAGE overrides the image (default: the one in .gitlab-ci.yml).
#
# The full Rust tests run like the pipeline test:rust job (test-rust.sh pipeline): one build, the
# doc tests, the SQLite run and, with --postgres, the PostgreSQL run.
#
# The repository is mounted into the container; cargo target, cargo registry and web/node_modules
# live in named docker volumes (gw-ci-ready-*), so the host target/ and node_modules stay
# untouched and reruns are warm. The target volume is gw-ci-ready-target-<toolchain channel>, shared
# by every branch and worktree; the run prints whether it started with a cold or warm cargo cache
# (a cold gw-server run compiles every dependency and takes several times the warm time).
# The fast mode builds incrementally (GW_CARGO_INCREMENTAL=0 turns that off; --full and the
# pipelines never do). A target volume above 30 GB loses its incremental folders at the start of
# a run that no other container shares it with.
# Remove them with
# `docker volume rm $(docker volume ls -q -f name=gw-ci-ready)`. In a git worktree the git
# directories are mounted so git works inside the container.
#
# Exit: 0 every stage passed (final line PASS); 1 any stage or run failed (final line FAIL).
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

cd "$GW_ROOT"

runs=3 cpus=4 memory=8g filter="" skip_lint=0 skip_web=0 codegen=0 windows=0 postgres=0 pull=0 inside=0
full=0 base="origin/develop" changed_file="" paths_file="" full_only=()
log_file="${GW_CI_READY_LOG:-/tmp/ci-ready-tests.log}"

usage() { sed -n '2,/^# Exit:/s/^# \{0,1\}//p' "${BASH_SOURCE[0]}"; }

while (($#)); do
    case "$1" in
        --full) full=1; shift ;;
        --base) base="${2:?--base needs a value}"; shift 2 ;;
        --paths) paths_file="${2:?--paths needs a value}"; shift 2 ;;
        --changed-file) changed_file="${2:?--changed-file needs a value}"; shift 2 ;;
        --runs) runs="${2:?--runs needs a value}"; full_only+=("$1"); shift 2 ;;
        --cpus) cpus="${2:?--cpus needs a value}"; full_only+=("$1"); shift 2 ;;
        --memory) memory="${2:?--memory needs a value}"; full_only+=("$1"); shift 2 ;;
        --filter) filter="${2:?--filter needs a value}"; shift 2 ;;
        --skip-lint) skip_lint=1; shift ;;
        --skip-web) skip_web=1; shift ;;
        --codegen) codegen=1; full_only+=("$1"); shift ;;
        --windows) windows=1; full_only+=("$1"); shift ;;
        --postgres) postgres=1; full_only+=("$1"); shift ;;
        --pull) pull=1; shift ;;
        --inside) inside=1; shift ;;
        -h | --help) usage; exit 0 ;;
        *) die "unknown option: $1 (see --help)" ;;
    esac
done
[[ "$runs" =~ ^[1-9][0-9]*$ ]] || die "--runs must be a positive integer"
((full == 0 && ${#full_only[@]} > 0)) && die "${full_only[*]} need --full (see --help)"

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

# Marks the cargo target volume as filled, so the next run reports a warm cache. Called only after
# a passing run that compiled Rust.
mark_cache_warm() { touch "${CARGO_TARGET_DIR:?}/.gw-ci-ready-warm" 2>/dev/null || true; }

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
        stage "check-spelling" bash scripts/ci/check-spelling.sh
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
    ((failed == 0)) && mark_cache_warm
    return "$failed"
}

# --- inside the container: fast mode -----------------------------------------------------

# Prints "<crate name> <directory relative to the repository>" for every workspace crate.
workspace_crates() {
    cargo metadata --no-deps --format-version 1 --locked | node -e '
        const root = process.argv[1] + "/";
        const meta = JSON.parse(require("fs").readFileSync(0, "utf8"));
        for (const pkg of meta.packages) {
            const dir = pkg.manifest_path.replace(/[\\/]Cargo\.toml$/, "").replace(/\\/g, "/");
            if (dir.startsWith(root)) console.log(pkg.name + " " + dir.slice(root.length));
        }' "$GW_ROOT"
}

# Prints the directories of the crates whose tests replay a changed fuzz check or seed: their
# tests/it/fuzz_corpus.rs includes the check by its path.
fuzz_replay_dirs() {
    local file="$1" name test
    case "$file" in
        fuzz/checks/*.rs) name="$(basename "$file" .rs)" ;;
        fuzz/corpus/*/*) name="${file#fuzz/corpus/}" name="${name%%/*}" ;;
        *) return 0 ;;
    esac
    for test in crates/*/tests/it/fuzz_corpus.rs; do
        if grep -qF "/fuzz/checks/$name.rs\"" "$test"; then echo "${test%/tests/it/fuzz_corpus.rs}"; fi
    done
}

# Splits the changed files into the fast-mode scope: sets changed_crates (names), wide (1 when a
# workspace-wide Rust file changed), manifests (1 when dependencies or deny rules may have
# changed), rust, docs and web (1 when that area changed).
classify_changes() {
    local file name dir crate_list in_crate replay_dirs
    changed_crates=() wide=0 manifests=0 rust=0 docs=0 web=0 fmt_all=0
    crate_list="$(workspace_crates)"
    for file in "${changed[@]}"; do
        case "$file" in
            Cargo.toml | Cargo.lock | rust-toolchain.toml | rustfmt.toml | clippy.toml | deny.toml | .cargo/* | .config/*)
                wide=1 rust=1 ;;
        esac
        case "$file" in
            rustfmt.toml | rust-toolchain.toml) fmt_all=1 ;;
        esac
        case "$file" in
            Cargo.toml | Cargo.lock | deny.toml | */Cargo.toml) manifests=1 ;;
            docs/* | *.md) docs=1 ;;
            web/*) web=1 ;;
            *.rs) rust=1 ;;
        esac
        in_crate=0
        replay_dirs=" $(fuzz_replay_dirs "$file" | tr '\n' ' ')"
        while read -r name dir; do
            if [[ "$file" == "$dir"/* ]] || [[ "$replay_dirs" == *" $dir "* ]]; then
                rust=1 in_crate=1
                [[ " ${changed_crates[*]-} " == *" $name "* ]] || changed_crates+=("$name")
            fi
        done <<<"$crate_list"
        if [[ "$file" == *.rs && $in_crate == 0 ]]; then fmt_all=1; fi
    done
}

run_inside_fast() {
    local -a changed=() changed_crates=() pkg_args=()
    local wide manifests rust docs web fmt_all name sync_crates
    [[ -f "$changed_file" ]] || die "--changed-file needs a readable file"
    mapfile -t changed <"$changed_file"
    if ((${#changed[@]} == 0)); then
        log_ok "no changes against $base: nothing to check"
        return 0
    fi

    RUSTUP_TOOLCHAIN="$(sed -n 's/^channel *= *"\([^"]*\)".*/\1/p' rust-toolchain.toml)"
    export RUSTUP_TOOLCHAIN
    git config --global --add safe.directory "$GW_ROOT"
    git config --global --add safe.directory "$GW_ROOT/.git"
    stage "toolchain" rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal --no-self-update \
        --component rustfmt --component clippy
    classify_changes
    docs_sync_crates
    stage "preflight" bash scripts/ci/linux-preflight.sh rust cargo cargo-nextest node
    log_info "changed files: ${#changed[@]}; crates: ${changed_crates[*]:-none}; workspace-wide: $wide; docs: $docs; web: $web"
    for name in "${changed_crates[@]}"; do pkg_args+=(-p "$name"); done

    if ((skip_lint == 0)); then
        if ((rust)); then
            # Formatting reads every source file through the bind mount, so it stays on the changed crates.
            if ((fmt_all)); then
                stage "fmt" cargo fmt --all -- --check
            elif ((${#changed_crates[@]})); then
                stage "fmt" cargo fmt "${pkg_args[@]}" -- --check
            fi
            if ((wide)); then
                stage "clippy (workspace)" cargo clippy --workspace --all-targets --locked -- -D warnings
            elif ((${#changed_crates[@]})); then
                stage "clippy (${#changed_crates[@]} crates)" cargo clippy "${pkg_args[@]}" --all-targets --locked -- -D warnings
            fi
        fi
        ((manifests)) && stage "cargo-deny" cargo deny check licenses bans sources
    fi

    if ((web && skip_web == 0)); then
        stage "web (typecheck, lint, test)" run_web_fast
    fi
    if ((${#changed_crates[@]})); then
        stage "test:rust (${#changed_crates[@]} crates)" run_fast_tests "${changed_crates[*]}" "$filter" 0
    fi
    if [[ -n "$sync_crates" ]]; then
        stage "test:docs-sync" run_fast_tests "$sync_crates" "test(/docs_sync::/)" 1
    fi
    print_stage_table
    if ((failed == 0 && (wide || ${#changed_crates[@]} > 0))); then mark_cache_warm; fi
    return "$failed"
}

# The web typecheck, lint and unit tests, the same pnpm scripts as check-web.sh and test-web.sh,
# run side by side on a copy of web/ in the container filesystem: the bind mounted checkout makes
# every file read several times slower. node_modules stays on its volume.
# docs/user goes along because a test checks the guide links against its pages.
run_web_fast() {
    local tree=/tmp/web-ci work=/tmp/web-ci/web logs job rc=0 start
    local -a jobs=(typecheck lint test) pids=()
    (cd web && pnpm install --frozen-lockfile) || return 1
    rm -rf "$tree"
    mkdir -p "$work" "$tree/docs"
    tar -C web --exclude=node_modules --exclude=dist -cf - . | tar -C "$work" -xf -
    cp -r docs/user "$tree/docs/user"
    ln -s "$GW_ROOT/web/node_modules" "$work/node_modules"
    logs="$(mktemp -d)"
    cd "$work" || return 1
    for job in "${jobs[@]}"; do
        (start=$SECONDS; rc=0; pnpm "$job" >"$logs/$job.log" 2>&1 || rc=$?; echo "$((SECONDS - start))" >"$logs/$job.secs"; exit "$rc") &
        pids+=("$!")
    done
    for i in "${!jobs[@]}"; do
        job="${jobs[$i]}"
        if wait "${pids[$i]}"; then
            log_ok "web $job ($(cat "$logs/$job.secs")s)"
        else
            rc=1
            log_error "web $job failed; output:"
            cat "$logs/$job.log" >&2
        fi
    done
    cd "$GW_ROOT" || return 1
    return "$rc"
}

# The docs files each docs_sync test reads (see crates/*/tests/it/docs_sync.rs); the one place the
# mapping lives. Keep it in step with the tests.
docs_sync_files() {
    case "$1" in
        gw-server) echo "docs/dev/protocol.md docs/dev/realtime.md docs/user/configuration.md docs/user/permissions.md docs/dev/database.md" ;;
        gw-woven) echo "docs/dev/woven.md" ;;
    esac
}

# Sets sync_crates to the crates whose docs_sync tests must run on their own: a file the test reads
# changed and the crate is not already tested in full.
docs_sync_crates() {
    local crate doc file
    sync_crates=""
    for crate in gw-server gw-woven; do
        [[ " ${changed_crates[*]-} " == *" $crate "* ]] && continue
        for doc in $(docs_sync_files "$crate"); do
            for file in "${changed[@]}"; do
                if [[ "$file" == "$doc" ]]; then
                    sync_crates="${sync_crates:+$sync_crates }$crate"
                    break 2
                fi
            done
        done
    done
}

# run_fast_tests <packages> <filterset> <skip doc tests>: one SQLite nextest run, no retries.
run_fast_tests() {
    local skip_doc="$3"
    [[ -n "$2" ]] && skip_doc=1
    GW_NEXTEST_PROFILE=ready GW_TEST_BACKENDS=sqlite GW_TEST_PACKAGES="$1" \
        GW_NEXTEST_FILTER="$2" GW_SKIP_DOCTESTS="$skip_doc" \
        bash scripts/ci/test-rust.sh pipeline
}

if ((inside)); then
    if ((full)); then run_inside; else run_inside_fast; fi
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
scratch_files=()
args=(--inside --base "$base")
[[ -n "$filter" ]] && args+=(--filter "$filter")
((skip_lint)) && args+=(--skip-lint)
((skip_web)) && args+=(--skip-web)
if ((full)); then
    args+=(--full --runs "$runs")
    ((codegen)) && args+=(--codegen)
    ((postgres)) && args+=(--postgres)
fi

# Prints the files changed against the merge base with the first existing ref of the candidates
# (committed, staged, unstaged and untracked; one path per line, NUL-safe paths are not expected
# in this repository). With no usable ref every tracked file counts as changed.
changed_files() {
    local ref merge_base=""
    for ref in "$base" develop origin/main main; do
        if merge_base="$(git merge-base HEAD "$ref" 2>/dev/null)"; then
            [[ "$ref" == "$base" ]] || log_warn "base $base not found; comparing against $ref" >&2
            break
        fi
        merge_base=""
    done
    if [[ -z "$merge_base" ]]; then
        log_warn "no base ref found (tried $base, develop, origin/main, main); treating every file as changed" >&2
        git ls-files --cached --others --exclude-standard
        return
    fi
    { git diff --name-only --no-renames "$merge_base" --; git ls-files --others --exclude-standard; } | sort -u
}

# Fast mode: the changed set is computed here, where git works, and handed to the container.
if ((full == 0)); then
    mkdir -p "$GW_ROOT/temp"
    changed_list="$GW_ROOT/temp/ci-ready-changed.$$"
    scratch_files+=("$changed_list")
    if [[ -n "$paths_file" ]]; then cp "$paths_file" "$changed_list"; else changed_files >"$changed_list"; fi
    log_info "changed files against $base: $(wc -l <"$changed_list")"
    # The structure, spelling and docs link checks read every file of the tree, which is far slower through
    # the container bind mount than on the host, and need only git, grep and awk.
    if [[ -s "$changed_list" ]]; then
        if ((skip_lint == 0)); then
            stage "check-structure" sh scripts/ci/check-structure.sh
            stage "check-spelling" bash scripts/ci/check-spelling.sh
        fi
        if ((skip_lint == 0)) && grep -qE '^(packaging/docker/|scripts/ci/check-compose\.sh)' "$changed_list"; then
            stage "check-compose" bash scripts/ci/check-compose.sh
        fi
        if grep -qE '(\.md|^docs/.*|^web/.*)$' "$changed_list"; then
            stage "check-docs" bash scripts/ci/check-docs.sh
        fi
    fi
    args+=(--changed-file "/work/temp/ci-ready-changed.$$")
fi

# A git worktree has a .git file naming a host path that does not exist in the container. Mount
# the repository git directory, and a replacement .git file that points at it, so git works inside.
git_mounts=()
if [[ -f .git ]]; then
    git_common="$(git rev-parse --path-format=absolute --git-common-dir)"
    git_dir="$(git rev-parse --path-format=absolute --absolute-git-dir)"
    mkdir -p "$GW_ROOT/temp"
    git_file="$GW_ROOT/temp/ci-ready-gitfile.$$"
    scratch_files+=("$git_file")
    printf "gitdir: /gitcommon/%s\n" "${git_dir#"$git_common"/}" >"$git_file"
    git_mounts=(-v "$git_common:/gitcommon:ro" -v "$git_file:/work/.git:ro" -e GIT_OPTIONAL_LOCKS=0)
fi

# One cargo target volume per toolchain, shared by every branch and worktree: the container always
# builds at /work with the same flags, so cargo reuses the artifacts across checkouts. A toolchain
# change starts a new volume; the volumes of other toolchains (and the former unkeyed
# gw-ci-ready-target) are removed, unless a running ci-ready still holds them.
toolchain="$(sed -n 's/^channel *= *"\([^"]*\)".*/\1/p' rust-toolchain.toml)"
[[ "$toolchain" =~ ^[A-Za-z0-9._-]+$ ]] || die "cannot read a valid toolchain channel from rust-toolchain.toml"
target_volume="gw-ci-ready-target-$toolchain"
while read -r old_volume; do
    [[ "$old_volume" == "$target_volume" ]] && continue
    docker volume rm "$old_volume" >/dev/null 2>&1 && log_info "removed obsolete cache volume $old_volume"
done < <(docker volume ls -q -f name=gw-ci-ready-target)

# Fresh named volumes are root-owned; hand them to the image user once. The same container reports
# whether the target volume was filled by an earlier completed run (the marker is written at the end
# of a run).
cache_state="$(MSYS_NO_PATHCONV=1 docker run --rm --user 0 \
    -v "$target_volume":/cache/target \
    -v gw-ci-ready-cargo-registry:/home/pipeline/.cargo/registry \
    -v gw-ci-ready-cargo-git:/home/pipeline/.cargo/git \
    -v gw-ci-ready-node-modules:/work/web/node_modules \
    --entrypoint sh "$image" -c 'for d in /cache/target /home/pipeline/.cargo/registry /home/pipeline/.cargo/git /work/web/node_modules; do [ "$(stat -c %u "$d")" = 1000 ] || chown -R 1000:1000 "$d"; done; [ -f /cache/target/.gw-ci-ready-warm ] && echo warm || echo cold')" ||
    die "cannot prepare the docker volumes"
if [[ "$cache_state" == warm ]]; then
    log_info "cargo cache: warm ($target_volume)"
else
    cache_state=cold
    log_warn "cargo cache: cold ($target_volume): the first Rust build compiles every dependency (about 10 minutes for a small crate, over 20 for gw-server); every later run, on any branch, reuses the volume"
fi

# Not while another run builds in the volume: its incremental folders are in use.
if [[ -z "$(docker ps -q --filter "volume=$target_volume")" ]]; then
    MSYS_NO_PATHCONV=1 docker run --rm -v "$target_volume":/cache/target -v "$GW_ROOT:/work:ro" \
        -e CARGO_TARGET_DIR=/cache/target --entrypoint bash "$image" /work/scripts/ci/ci-cache.sh incremental-prune ||
        log_warn "could not prune $target_volume; continuing"
fi

container_name="gw-ci-ready-$$"
pg_name="gw-ci-ready-pg-$$"
network="gw-ci-ready-$$"

# Stops the test container and removes the PostgreSQL container (with its data volume) and
# network on every exit, including an interrupt or a timeout kill.
cleanup() {
    trap '' INT TERM HUP
    docker rm -f "$container_name" >/dev/null 2>&1 || true
    ((${#scratch_files[@]})) && rm -f "${scratch_files[@]}"
    if ((postgres)); then
        docker rm -f -v "$pg_name" >/dev/null 2>&1 || true
        docker network rm "$network" >/dev/null 2>&1 || true
    fi
}
trap cleanup EXIT
# Exit codes follow 128 + signal. The container runs in the background and the script waits for
# it, because bash defers a trap until a foreground command ends.
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

# Waits until PostgreSQL accepts TCP connections. The image's first-start initialization runs a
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
    pg_image="$(sed -n '/^ *- name: postgres:/{s/.*\(postgres:[^ ]*\)$/\1/p;q;}' .gitlab/ci/test.yml)"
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
# Fast mode sets no CPU or memory limit and lets cargo use every core; --full constrains the
# container like the pipeline runner.
if ((full)); then
    limit_args=(--cpus "$cpus" --memory "$memory" -e CARGO_BUILD_JOBS=4)
    log_info "docker run $image --full (cpus $cpus, memory $memory, runs $runs)"
else
    limit_args=(-e "GW_CARGO_INCREMENTAL=${GW_CARGO_INCREMENTAL:-1}")
    log_info "docker run $image (fast, no limits)"
fi
container_rc=0
MSYS_NO_PATHCONV=1 docker run --rm --init --name "$container_name" ${pg_env[@]+"${pg_env[@]}"} \
    ${limit_args[@]+"${limit_args[@]}"} ${git_mounts[@]+"${git_mounts[@]}"} \
    -v "$GW_ROOT:/work" -w /work \
    -v "$target_volume":/cache/target \
    -v gw-ci-ready-cargo-registry:/home/pipeline/.cargo/registry \
    -v gw-ci-ready-cargo-git:/home/pipeline/.cargo/git \
    -v gw-ci-ready-node-modules:/work/web/node_modules \
    -e CARGO_TARGET_DIR=/cache/target \
    -e CARGO_PROFILE_DEV_DEBUG=0 \
    -e CARGO_PROFILE_TEST_DEBUG=0 \
    -e CI=true \
    "$image" bash scripts/ci/ci-ready.sh "${args[@]}" &
wait "$!" || container_rc=$?

windows_rc=0
if ((full && windows)); then
    log_info "native rust tests (ready profile, x$runs)"
    GW_NEXTEST_PROFILE=ready \
        GW_NEXTEST_ARGS="--stress-count $runs" GW_NEXTEST_FILTER="$filter" \
        GW_SKIP_DOCTESTS="$([[ -n "$filter" ]] && echo 1 || echo 0)" \
        bash scripts/ci/test-rust.sh || windows_rc=$?
fi

elapsed=$((SECONDS - start_all))
((${#stage_names[@]})) && { log_info "host stages"; print_stage_table; }
if ((container_rc == 0 && windows_rc == 0 && failed == 0)); then
    log_ok "ci-ready PASS (${elapsed}s, cargo cache $cache_state): ready to push"
else
    ((failed != 0)) && log_error "host checks failed"
    ((container_rc != 0)) && log_error "linux container checks failed (exit $container_rc)"
    ((windows_rc != 0)) && log_error "native windows tests failed (exit $windows_rc)"
    log_error "ci-ready FAIL (${elapsed}s, cargo cache $cache_state): not ready to push"
    exit 1
fi
