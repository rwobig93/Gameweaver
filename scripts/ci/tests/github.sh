#!/usr/bin/env bash
# Tests the GitHub library (scripts/lib/github.sh) and the mirror (mirror-github.sh) against the
# GitHub stub (stub-github.mjs), which serves git over HTTP from local bare repositories. No network
# beyond 127.0.0.1, no real token; nothing outside a temporary directory is written.
#
# Usage: scripts/ci/tests/github.sh
# Needs: node, git, curl, sha256sum. CI job: release:test-publish.
#
# Cases: a dry run; the first push to an empty repository; a rerun; an update with a new tag;
# refused pushes (diverged and rewritten branches, a moved tag, workflow files, a shallow checkout,
# other refs, a refusing server, a wrong token); a checkout with hostile git settings; the
# credential helper answering for one host only; the request helpers; refused settings; and the
# token absent from the output and the arguments of every command.
# Exit: 0 every case passed; 1 a case failed.
# shellcheck source=../../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../../lib/common.sh"

require_cmd node
require_cmd git
require_cmd curl

readonly MIRROR="$GW_ROOT/scripts/ci/mirror-github.sh"
T="$(mktemp -d)"
STUB_PID=""
cleanup() {
    if [[ -n "$STUB_PID" ]]; then kill "$STUB_PID" 2>/dev/null || true; fi
    rm -rf "$T"
}
trap cleanup EXIT

FAILURES=0
fail() {
    log_error "$1"
    if [[ -s "$T/out.log" ]]; then sed "s/^/    | /" "$T/out.log" | tail -n 15 >&2; fi
    FAILURES=$((FAILURES + 1))
}
check() { # description command...
    local what="$1"
    shift
    if "$@"; then log_ok "$what"; else fail "$what"; fi
}
not() { ! "$@"; }
# The output of every command under test is kept for the token check at the end.
run() { # command...
    local rc=0
    "$@" >"$T/out.log" 2>&1 || rc=$?
    cat "$T/out.log" >>"$T/all.log"
    return "$rc"
}
fails_with() { # pattern command...
    local pattern="$1"
    shift
    if run "$@"; then return 1; fi
    grep -q -- "$pattern" "$T/out.log"
}

#region stub and fixtures
# The caller's git settings (signing, hooks, URL rewrites) stay out of the fixtures.
unset "${!GIT_@}" CI_ENVIRONMENT_NAME GW_DRY_RUN GW_REPO
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
# Without an identity git looks up the host name for every reflog entry, which can wait for DNS.
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@invalid GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@invalid

# A token-like value made at runtime; never a credential.
TOKEN="stub-$RANDOM-$RANDOM-$$-$RANDOM"
mkdir -p "$T/github/stub"
STUB_TOKEN="$TOKEN" node "$GW_ROOT/scripts/ci/tests/stub-github.mjs" "$T/port" "$T/requests.log" "$T/github" &
STUB_PID=$!
for _ in $(seq 1 100); do
    [[ -s "$T/port" ]] && break
    kill -0 "$STUB_PID" 2>/dev/null || die "the stub server exited"
    sleep 0.1
done
[[ -s "$T/port" ]] || die "the stub server did not start within 10 seconds"
STUB="http://127.0.0.1:$(cat "$T/port")"
: >"$T/requests.log"
export GW_GITHUB_TEST_URL="$STUB"
export WT_GITHUB_MIRROR_TOKEN="$TOKEN"

# git and curl record their arguments, so the token check covers the process list.
mkdir "$T/bin"
for tool in git curl; do
    real="$(command -v "$tool")"
    # shellcheck disable=SC2016 # expanded by the wrapper
    printf '#!/usr/bin/env bash\nprintf "%%s\\n" "$*" >>"%s"\nexec "%s" "$@"\n' "$T/args.log" "$real" >"$T/bin/$tool"
    chmod +x "$T/bin/$tool"
done
readonly PLAIN_PATH="$PATH"
under_test() { PATH="$T/bin:$PLAIN_PATH" "$@"; }

commit() { # repo message [file]
    if [[ -n "${3:-}" ]]; then
        mkdir -p "$1/$(dirname "$3")"
        printf '%s\n' "$2" >"$1/$3"
        git -C "$1" add -- "$3"
    fi
    git -C "$1" commit -q --allow-empty -m "$2"
}
annotated_tag() { git -C "$1" tag -a "$2" -m "$2"; }

# The GitLab side: main and develop, a feature branch, two release tags and another tag.
git init -q -b main "$T/seed"
commit "$T/seed" "feat: a" a.txt
annotated_tag "$T/seed" v0.1.0
git -C "$T/seed" checkout -q -b develop
commit "$T/seed" "feat: b" .github/ISSUE_TEMPLATE/bug.yml
annotated_tag "$T/seed" v0.2.0-rc.1
git -C "$T/seed" tag nightly
git -C "$T/seed" checkout -q -b feat/secret
commit "$T/seed" "feat: unfinished"
git -C "$T/seed" checkout -q develop

# world <name>: an own GitLab repository, its checkout as the runner leaves it (remote-tracking
# branches and tags) and an empty GitHub repository.
world() {
    GITLAB="$T/$1/gitlab"
    CHECKOUT="$T/$1/checkout"
    GITHUB="$T/github/stub/$1.git"
    mkdir "$T/$1"
    cp -R "$T/seed" "$GITLAB"
    git init -q --bare "$GITHUB"
    git init -q "$CHECKOUT"
    git -C "$CHECKOUT" remote add origin "file://$GITLAB"
    export GW_REPO="$CHECKOUT" GW_GITHUB_REPOSITORY="stub/$1"
    runner_fetch
}
runner_fetch() {
    git -C "$CHECKOUT" fetch -q --prune origin '+refs/heads/*:refs/remotes/origin/*' '+refs/tags/*:refs/tags/*'
}
mirror() { under_test bash "$MIRROR" "$@"; }
refs() { git -C "$1" for-each-ref --format='%(refname) %(objectname)' "${@:2}"; }
# GitHub holds exactly the mirrored refs of GitLab, with the same objects.
in_sync() { [[ "$(refs "$GITHUB")" == "$(refs "$GITLAB" refs/heads/main refs/heads/develop 'refs/tags/v*')" ]]; }
pushes() { grep -c '^POST .*/git-receive-pack 200$' "$T/requests.log" || true; }
# refused <pattern> [command...]: the mirror fails with the message and leaves GitHub as it was.
refused() {
    local before pattern="$1"
    shift
    [[ $# -gt 0 ]] || set -- mirror
    before="$(refs "$GITHUB")"
    fails_with "$pattern" "$@" && [[ "$(refs "$GITHUB")" == "$before" ]]
}
# Runs library functions as a script would.
# shellcheck disable=SC2016 # expanded by the inner shell
readonly LIB='source "$GW_ROOT/scripts/lib/common.sh"; source "$GW_ROOT/scripts/lib/github.sh"; trap github_cleanup EXIT; github_init; '
lib() { under_test bash -c "$LIB$1" lib "${@:2}"; }
#endregion

#region mirror
world mirror
check "a dry run succeeds without a token" run env -u WT_GITHUB_MIRROR_TOKEN bash "$MIRROR" --dry-run
check "the dry run prints the push of main" \
    grep -q "^\[dry-run\] git push $STUB/stub/mirror.git $(git -C "$GITLAB" rev-parse main):refs/heads/main$" "$T/out.log"
check "the dry run sends no request" not test -s "$T/requests.log"

check "the first push succeeds" run mirror
check "GitHub has main, develop and the v* tags, and nothing else" in_sync
check "the tag object is the one from GitLab" \
    test "$(git -C "$GITHUB" cat-file -t refs/tags/v0.1.0)" = tag
check "main is pushed first" test "$(grep -m 1 'pushed refs/' "$T/out.log" | grep -o 'refs/[^ ]*')" = refs/heads/main

before="$(pushes)"
check "a rerun succeeds" run mirror
check "the rerun pushes nothing" test "$(pushes)" = "$before"

commit "$GITLAB" "fix: c"
git -C "$GITLAB" checkout -q main
git -C "$GITLAB" merge -q --ff-only develop
annotated_tag "$GITLAB" v0.2.0
runner_fetch
check "new commits and a new tag are mirrored" run mirror
check "GitHub is in sync again" in_sync
#endregion

#region refused pushes
world diverged
run mirror || fail "the first push of the diverged case"
git clone -q "$GITHUB" "$T/diverged/foreign" -b main
commit "$T/diverged/foreign" "docs: edited on GitHub"
git -C "$T/diverged/foreign" push -q origin main
commit "$GITLAB" "fix: c"
runner_fetch
check "a branch with a foreign commit on GitHub is refused, and develop is not pushed either" \
    refused "refs/heads/main has diverged"

world rewritten
run mirror || fail "the first push of the rewritten case"
git -C "$GITLAB" commit -q --amend -m "feat: rewritten"
runner_fetch
check "a branch rewritten on GitLab is refused" refused "refs/heads/develop has diverged"

world tags
run mirror || fail "the first push of the tag case"
git -C "$GITLAB" tag -d v0.1.0 >/dev/null
annotated_tag "$GITLAB" v0.1.0 && git -C "$GITLAB" tag -f v0.2.0-rc.1 main >/dev/null 2>&1
runner_fetch
check "a tag that differs is refused" refused "refs/tags/v0.1.0 is .* tags are never moved"

world workflow
commit "$GITLAB" "ci: github" .github/workflows/ci.yml
runner_fetch
check "a workflow file is refused before the first push" refused "holds .github/workflows"
check "a dry run refuses it too" refused "holds .github/workflows" mirror --dry-run
git -C "$GITLAB" rm -q .github/workflows/ci.yml
commit "$GITLAB" "ci: drop github"
runner_fetch
check "a workflow file that was removed again is refused" refused "changes .github/workflows"

world shallow
git clone -q --depth 1 --no-single-branch "file://$GITLAB" "$T/shallow/clone"
check "a shallow checkout is refused" refused "is shallow" env GW_REPO="$T/shallow/clone" bash "$MIRROR"

world refs
for ref in refs/heads/feat/secret refs/tags/nightly refs/heads/main:refs/heads/x +refs/heads/main "--mirror"; do
    # shellcheck disable=SC2016 # expanded by the inner shell
    check "$ref is refused" refused "never pushed to GitHub" lib 'github_push_refs refs/heads/main "$1"' "$ref"
done

world server
stub_config() { curl -sS --fail -X POST --data-binary "$1" "$STUB/__config" >/dev/null; }
stub_config '{"push": false}'
check "a push GitHub refuses fails with a hint" refused "GitHub refused refs/heads/main"
stub_config '{"push": true, "permission": false}'
check "a token without push permission fails with a hint" refused "may not push to stub/server"
stub_config '{"permission": true}'
# shellcheck disable=SC2016 # expanded by the inner shell
check "git with a wrong token fails with a hint" refused "GitHub refused refs/heads/main" \
    env WT_GITHUB_MIRROR_TOKEN="x$TOKEN" bash -c "$LIB"'github_push_refs refs/heads/main'
run mirror || fail "the first push of the server case"
check "an expired token fails even when there is nothing to push" fails_with "expired or was revoked" \
    env WT_GITHUB_MIRROR_TOKEN="x$TOKEN" bash "$MIRROR"
# shellcheck disable=SC2016 # expanded by the inner shell
check "a missing repository fails with a hint" refused "could not list the refs" \
    env GW_GITHUB_REPOSITORY=stub/none bash -c "$LIB"'github_push_refs refs/heads/main'
check "a missing token fails with a hint" refused "is not set: only jobs of environment github" \
    env -u WT_GITHUB_MIRROR_TOKEN bash "$MIRROR"
check "a token with a line break is refused" refused "unexpected characters" \
    env WT_GITHUB_MIRROR_TOKEN="$TOKEN"$'\nX-Other: 1' bash "$MIRROR"
#endregion

#region isolation
world hostile
git -C "$CHECKOUT" config "url.http://127.0.0.1:1/.insteadOf" "$STUB/"
git -C "$CHECKOUT" config http.proxy "http://127.0.0.1:1"
git -C "$CHECKOUT" config credential.helper '!touch hostile-helper; false'
printf '#!/bin/sh\nexit 1\n' >"$CHECKOUT/.git/hooks/pre-push"
chmod +x "$CHECKOUT/.git/hooks/pre-push"
cp "$CHECKOUT/.git/config" "$T/hostile/gitconfig"
check "the git settings and hooks of the checkout and the user have no effect" \
    run env GIT_CONFIG_GLOBAL="$T/hostile/gitconfig" bash "$MIRROR"
check "GitHub is in sync with them" in_sync
check "the token is not written to the checkout" not grep -rqF -- "$TOKEN" "$CHECKOUT"

credential() { # protocol host
    # shellcheck disable=SC2016 # expanded by the inner shell
    lib 'printf "protocol=%s\nhost=%s\n\n" "$1" "$2" | github_git credential fill' "$1" "$2" 2>/dev/null
}
check "the credential helper answers for the GitHub host" grep -qxF "password=$TOKEN" <<<"$(credential http "${STUB#http://}" || true)"
check "it answers for no other host" not grep -qF "$TOKEN" <<<"$(credential http 127.0.0.1:1 || true)"
check "it answers for no other protocol" not grep -qF "$TOKEN" <<<"$(credential https "${STUB#http://}" || true)"

real_urls() { env -u GW_GITHUB_TEST_URL GW_DRY_RUN=1 GW_GITHUB_REPOSITORY=owner/name bash -c "$LIB"'printf "%s\n" "$GITHUB_API" "$GITHUB_UPLOADS" "$GITHUB_GIT_URL"'; }
check "without the test address the library talks to GitHub over https" run real_urls
check "the addresses are the ones of the repository" test "$(grep '^http' "$T/out.log" | tr '\n' ' ')" = \
    "https://api.github.com/repos/owner/name https://uploads.github.com/repos/owner/name https://github.com/owner/name.git "
check "the test address is refused in a job with an environment" refused "it is for the tests only" env CI_ENVIRONMENT_NAME=github bash "$MIRROR"
for url in http://example.test https://127.0.0.1:1 "http://127.0.0.1:1@example.test"; do
    check "the test address $url is refused" refused "must be http://127.0.0.1" env GW_GITHUB_TEST_URL="$url" bash "$MIRROR"
done
for name in "" name owner/.. owner/name.git owner/name/x "owner/na me"; do
    check "the repository '$name' is refused" refused "must be <owner>/<name>" env GW_GITHUB_REPOSITORY="$name" bash "$MIRROR"
done
check "shell tracing is refused" refused "shell tracing" bash -x "$MIRROR"

world traced
check "a push with git tracing in the environment succeeds" \
    run env GIT_TRACE=1 GIT_TRACE_CURL=1 GIT_CURL_VERBOSE=1 GIT_TRACE_REDACT=0 bash "$MIRROR"
check "it traced nothing, so no header with the token is printed" not grep -qi "authorization\|trace:" "$T/out.log"
#endregion

#region requests
world requests
stored_assets() {
    curl -sS --fail "$STUB/__state" >"$T/state.json"
    node -e '
        const { assets } = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
        process.stdout.write(assets.map((a) => [a.release, a.name, a.type, a.digest].join(" ")).join("\n"));
    ' "$T/state.json"
}
# shellcheck disable=SC2016 # expanded by the inner shell
{
    check "a request is authenticated and returns the status" run lib 'test "$(github_request GET "$GITHUB_API")" = 200'
    check "an HTTP error returns its status" run lib 'test "$(github_request GET "$GITHUB_API/none")" = 404'
    check "github_expect fails on another status" fails_with "listing: HTTP 404" lib \
        'code="$(github_request GET "$GITHUB_API/none")"; github_expect "$code" listing 200'
    check "a redirect is not followed" run lib 'test "$(github_request GET "$GITHUB_API/moved")" = 301'
    check "the redirect target got no request" not grep -q landed "$T/requests.log"
    for url in "https://example.test/x" '$GITHUB_API/../other/x' '$GITHUB_API/%2e%2e/other' '${GITHUB_API}x/releases'; do
        check "a request to $url is refused" fails_with "outside the repository" lib "github_request GET \"$url\""
    done
    node -e 'process.stdout.write(JSON.stringify({ releases: Array.from({ length: 150 }, (_, i) => ({ id: i + 1 })) }))' >"$T/releases.json"
    curl -sS --fail -X POST --data-binary "@$T/releases.json" "$STUB/__seed" >/dev/null
    check "github_get_all reads every page" run lib \
        'github_get_all "$GITHUB_API/releases" "$GITHUB_WORK/all"; test "$(json_query "$GITHUB_WORK/all" d.length)" = 150'

    head -c 200000 /dev/urandom >"$T/asset"
    upload='github_request POST "$(github_asset_url 7 a+b.tar.gz)" --upload "$1"'
    check "an asset upload succeeds" run lib "test \"\$($upload)\" = 201" "$T/asset"
    check "the asset arrived with its name, type and content" test "$(stored_assets)" = \
        "7 a+b.tar.gz application/octet-stream sha256:$(sha256sum <"$T/asset" | cut -d' ' -f1)"
    check "a duplicate asset returns 422" run lib "test \"\$($upload)\" = 422" "$T/asset"
    check "an asset name with a path is refused" fails_with "file name" lib 'github_asset_url 7 ../x'
    before="$(wc -l <"$T/requests.log")"
    check "a dry-run upload needs no token" run env -u WT_GITHUB_MIRROR_TOKEN GW_DRY_RUN=1 bash -c "$LIB$upload" lib "$T/asset"
    check "it prints the request" grep -q "^\[dry-run\] POST $STUB/uploads/repos/stub/requests/releases/7/assets?name=a%2Bb.tar.gz (file asset, 200000 bytes" "$T/out.log"
    check "it sends nothing" test "$(wc -l <"$T/requests.log")" = "$before"
}
#endregion

#region token
# The token as it is, and as git sends it in a Basic header ("x-access-token:" fills whole base64 groups).
encoded="$(printf '%s' "$TOKEN" | base64 | tr -d '\n=')"
leaks() { grep -qF -e "$TOKEN" -e "${encoded%?}" "$@"; }
printf 'Authorization: Basic %s\n' "$(printf 'x-access-token:%s' "$TOKEN" | base64 | tr -d '\n')" >"$T/planted"
check "the leak check finds a Basic header" leaks "$T/planted"
check "the output of the runs was recorded" test "$(wc -l <"$T/all.log")" -gt 50
check "the arguments of git and curl were recorded" grep -q " push .*:refs/heads/main$" "$T/args.log"
check "curl was recorded" grep -q "api/repos/stub/requests" "$T/args.log"
check "the token is in no output" not leaks "$T/all.log"
check "the token is in no argument" not leaks "$T/args.log"
#endregion

if [[ "$FAILURES" -gt 0 ]]; then
    die "$FAILURES case(s) failed"
fi
log_ok "every GitHub case passed"
