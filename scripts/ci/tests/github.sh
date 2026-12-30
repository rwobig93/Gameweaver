#!/usr/bin/env bash
# Tests the GitHub library (scripts/lib/github.sh), the mirror (mirror-github.sh) and the releases
# (publish-github.sh, fetch-release.sh) against the GitHub stub (stub-github.mjs), which serves git over
# HTTP from local bare repositories, the GitLab stub (stub-gitlab.mjs) and, for the image copy
# (copy-image-github.sh), the docker stub (stub-docker.sh). No network beyond 127.0.0.1, no real
# token; nothing outside a temporary directory is written.
#
# Usage: scripts/ci/tests/github.sh
# Needs: node, git, git-cliff, curl, minisign (2.x), sha256sum. CI job: release:test-publish.
#
# Cases: a dry run; the first push to an empty repository; a rerun; an update with a new tag;
# refused pushes (diverged and rewritten branches, a moved tag, workflow files, a shallow checkout,
# other refs, a refusing server, a wrong token); a branch on which GitHub is already ahead, for the
# mirror and a release; a branch that moves on GitHub during the push (ahead, behind, diverged); a checkout with hostile git settings; the
# credential helper answering for one host only; the request helpers; refused settings.
# Releases: the dry run; draft, upload and publish; a rerun; every kind of failed upload and lost answer
# and the rerun after it; a published file that differs; older versions and pre-releases never the
# latest; refused release directories; a release fetched from GitLab and published.
# Image copy: the dry run; first copy and rerun; a version tag with other content; latest-v<major>
# never moving back; a digest that changes; an image GitLab no longer has; a private package.
# Last, the tokens are absent from the output and the arguments of every command.
# Exit: 0 every case passed; 1 a case failed.
# shellcheck source=../../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../../lib/common.sh"

require_cmd node
require_cmd git
require_cmd curl
require_cmd minisign
git cliff --version >/dev/null 2>&1 || die "missing required command: git-cliff"

readonly MIRROR="$GW_ROOT/scripts/ci/mirror-github.sh"
T="$(mktemp -d)"
STUB_PID=""
GITLAB_STUB_PID=""
cleanup() {
    if [[ -n "$STUB_PID" ]]; then kill "$STUB_PID" 2>/dev/null || true; fi
    if [[ -n "$GITLAB_STUB_PID" ]]; then kill "$GITLAB_STUB_PID" 2>/dev/null || true; fi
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

# A newer run mirrored main after this job fetched: GitHub has a commit the checkout lacks.
newer_mirror() {
    git -C "$GITLAB" checkout -q main
    commit "$GITLAB" "fix: newer"
    git -C "$GITLAB" push -q "$GITHUB" main
}
# main_kept <command...>: the command passes, reports main as ahead and leaves it on GitHub.
main_kept() {
    local before
    before="$(refs "$GITHUB" refs/heads/main)"
    run "$@" && grep -q "refs/heads/main is already ahead" "$T/out.log" &&
        [[ "$(refs "$GITHUB" refs/heads/main)" == "$before" ]]
}

world ahead
run mirror || fail "the first push of the ahead case"
newer_mirror
# The fetch from GitLab fails here if it can see the GitHub token.
# shellcheck disable=SC2016 # expanded by the shell git starts
git -C "$CHECKOUT" config remote.origin.uploadpack 'test -z "$WT_GITHUB_MIRROR_TOKEN" && git-upload-pack'
check "a branch GitHub is ahead on, with commits of GitLab, is left as it is" main_kept mirror
git -C "$CHECKOUT" config remote.origin.url "file://$T/ahead/none"
check "a failed fetch from GitLab is reported as such" refused "could not fetch refs/heads/main from GitLab again"

# Another run moves main on GitHub between the comparison and the push: a one-time hook of the
# GitHub repository moves the branch while the push is received, so git refuses the push.
# move_during_push <commit> <repository holding it>
move_during_push() {
    local target
    target="$(git -C "$2" rev-parse "$1")"
    # The objects have to be on GitHub; the mirror never looks at this branch.
    git -C "$2" push -q "$GITHUB" "$target:refs/heads/elsewhere"
    git -C "$GITHUB" update-ref -d refs/heads/elsewhere
    printf '%s\n' '#!/bin/sh' \
        "rm -- '$GITHUB/hooks/pre-receive'" \
        'unset GIT_QUARANTINE_PATH' \
        "git --git-dir='$GITHUB' update-ref refs/heads/main $target" >"$GITHUB/hooks/pre-receive"
    chmod +x "$GITHUB/hooks/pre-receive"
}
github_main() { git -C "$GITHUB" rev-parse refs/heads/main; }
gitlab_commit() { git -C "$GITLAB" rev-parse "$1"; }

# The job under test fetched the first of two new commits only.
world race-ahead
run mirror || fail "the first push of the race-ahead case"
git -C "$GITLAB" checkout -q main
commit "$GITLAB" "fix: ours"
runner_fetch
commit "$GITLAB" "fix: newer"
move_during_push main "$GITLAB"
check "a branch that moves ahead during the push is left as it is" run mirror
check "it is reported as ahead" grep -q "refs/heads/main moved ahead" "$T/out.log"
check "GitHub keeps the newer commit" test "$(github_main)" = "$(gitlab_commit main)"

world race-behind
run mirror || fail "the first push of the race-behind case"
git -C "$GITLAB" checkout -q main
commit "$GITLAB" "fix: older"
commit "$GITLAB" "fix: ours"
runner_fetch
move_during_push main~1 "$GITLAB"
check "a branch that moves during the push but stays behind is pushed again" run mirror
check "it is reported as moved" grep -q "refs/heads/main moved on GitHub" "$T/out.log"
check "GitHub has our commit" test "$(github_main)" = "$(gitlab_commit main)"

world race-diverged
run mirror || fail "the first push of the race-diverged case"
git clone -q "$GITHUB" "$T/race-diverged/foreign" -b main
commit "$T/race-diverged/foreign" "docs: edited on GitHub"
git -C "$GITLAB" checkout -q main
commit "$GITLAB" "fix: ours"
runner_fetch
move_during_push HEAD "$T/race-diverged/foreign"
check "a branch that diverges during the push is refused" fails_with "refs/heads/main has diverged" mirror
check "GitHub keeps the foreign commit" test "$(github_main)" = "$(git -C "$T/race-diverged/foreign" rev-parse HEAD)"

world foreign
run mirror || fail "the first push of the foreign case"
git clone -q "$GITHUB" "$T/foreign/clone" -b main
commit "$T/foreign/clone" "docs: edited on GitHub"
git -C "$T/foreign/clone" push -q origin main
check "a foreign commit on top of ours is refused" refused "refs/heads/main has diverged"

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

#region publish
readonly PUBLISH="$GW_ROOT/scripts/ci/publish-github.sh"
readonly DRY_PLAN="git push $STUB/stub/publish.git [0-9a-f]*:refs/heads/main
git push $STUB/stub/publish.git [0-9a-f]*:refs/tags/v0.2.0
POST $STUB/api/repos/stub/publish/releases
POST $STUB/uploads/repos/stub/publish/releases/1/assets
PATCH $STUB/api/repos/stub/publish/releases/1"
export GW_REGISTRY_BASE="https://gitlab.example.test/api/v4/projects/7/packages/generic"
export CI_PROJECT_URL="https://gitlab.example.test/group/gameweaver"
export SOURCE_DATE_EPOCH=1700000000 GW_GITHUB_DELAY=0 GW_RELEASE_NOTES="$T/notes.md"
unset CI_COMMIT_BRANCH GW_REGISTRY_PACKAGE GW_VERSION
GITHUB_RELEASES="https://github.com/stub/publish/releases"
# shellcheck source=release-fixture.sh
source "$GW_ROOT/scripts/ci/tests/release-fixture.sh"

world publish
git -C "$GITLAB" checkout -q main
commit "$GITLAB" "feat: c"
for version in 0.2.0 0.3.0 0.3.1 0.4.0-rc.1 0.5.0; do annotated_tag "$GITLAB" "v$version"; done
runner_fetch
printf '# Changelog\n' >"$T/CHANGELOG.md"
cat >"$T/notes.md" <<'NOTES'
### Fixes

- **Api:** Thank @octocat and @org/team, see #12 and GH-13 ([abc1234](https://gitlab.example.test/group/gameweaver/-/commit/abc1234abc1234abc1234abc1234abc1234abc12))
- **web:** Mail a@example.test, `@types/node`, &#64;octocat, &commat;octocat and a &lt;b> tag
NOTES

publish() { # dir version [command prefix...]
    under_test env GW_VERSION="$2" "${@:3}" bash "$PUBLISH" "$1" "$T/CHANGELOG.md"
}
control() { curl -sS --fail -X POST --data-binary "$2" "$STUB/__$1" >/dev/null; }
faults() { control faults "$1"; }
state() { # js expression over the state
    curl -sS --fail "$STUB/__state" >"$T/state.json"
    node -e '
        const s = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
        const tag = (t) => s.releases.find((r) => r.tag_name === t);
        const v = new Function("s", "tag", "return (" + process.argv[2] + ");")(s, tag);
        process.stdout.write(typeof v === "string" ? v : String(JSON.stringify(v)));
    ' "$T/state.json" "$1"
}
is() { [[ "$(state "$1")" == "$2" ]]; } # js-expression value
# What everybody sees: the published releases, and the latest one.
public() { is 's.releases.filter(r => !r.draft).map(r => r.tag_name).sort().join() + " latest " + (s.releases.find(r => r.id === s.latest) || {}).tag_name' "$1"; }
writes() { grep -cE '^(POST|PATCH|DELETE) /(api|uploads)/' "$T/requests.log" || true; }
uploads() { grep -cE '^POST /uploads/.* 201$' "$T/requests.log" || true; }
# The release has exactly the files of the directory and the changelog, byte for byte.
has_files() { # tag dir
    local file
    for file in "$2"/* "$T/CHANGELOG.md"; do
        printf '%s %s sha256:%s\n' "${file##*/}" "$(wc -c <"$file" | tr -d ' ')" "$(sha256sum <"$file" | cut -d' ' -f1)"
    done | LC_ALL=C sort >"$T/want"
    state "s.assets.filter(a => a.release === tag('$1').id && a.state === 'uploaded').map(a => a.name + ' ' + a.size + ' ' + a.digest).join('\n')" | LC_ALL=C sort >"$T/got"
    printf '\n' >>"$T/got"
    diff <(grep . "$T/want") <(grep . "$T/got") >"$T/out.log"
}
# It had all of them at the moment it became public.
was_complete() { is "tag('$1').publishedWith.length" "$(($(find "$2" -type f | wc -l) + 1))"; }
# unchanged <command...>: the command leaves every release and asset as it was.
unchanged() {
    local before
    before="$(state s)"
    "$@" && [[ "$(state s)" == "$before" ]]
}

control reset ''
make_release "$T/r2" 0.2.0
file_count=$(($(find "$T/r2" -type f | wc -l) + 1))
: >"$T/requests.log"
check "a dry run succeeds without a token" run env -u WT_GITHUB_MIRROR_TOKEN GW_VERSION=0.2.0 bash "$PUBLISH" --dry-run "$T/r2" "$T/CHANGELOG.md"
check "it sends no request" not test -s "$T/requests.log"
check "it pushes, makes a draft, uploads and publishes, in this order" \
    test "$(sed -n 's/^\[dry-run\] \(git push\|POST\|PATCH\) /\1 /p' "$T/out.log" | sed 's/?name=.*//; s/ [0-9a-f]\{40\}:/ [0-9a-f]*:/' | uniq)" = "$DRY_PLAN"
check "it names every upload" test "$(grep -c '^\[dry-run\] POST .*/assets?name=' "$T/out.log")" = "$file_count"

check "a release is published" run publish "$T/r2" 0.2.0
check "it is public and the latest" public "v0.2.0 latest v0.2.0"
check "it has every file with the same bytes" has_files v0.2.0 "$T/r2"
check "it was complete when it became public" was_complete v0.2.0 "$T/r2"
check "the tag on GitHub is the tag object of GitLab" \
    test "$(git -C "$GITHUB" rev-parse refs/tags/v0.2.0)" = "$(git -C "$GITLAB" rev-parse refs/tags/v0.2.0)"
check "it is no pre-release and has the usual name" is 'tag("v0.2.0").prerelease + " " + tag("v0.2.0").name' "false Gameweaver v0.2.0"
state 'tag("v0.2.0").body' >"$T/body"
check "the notes link the commit on the mirror" \
    grep -qF ' ([abc1234](https://github.com/stub/publish/commit/abc1234abc1234abc1234abc1234abc1234abc12))' "$T/body"
check "and not on GitLab" not grep -qF 'gameweaver/-/commit/' "$T/body"
check "the install guide is the one of the tag" grep -qF '(https://github.com/stub/publish/blob/v0.2.0/docs/user/README.md)' "$T/body"
check "the notes name the image on GHCR" grep -qF "\`ghcr.io/stub/publish:latest-v0\` now points at this release" "$T/body"
check "the image is pulled by version" grep -qxF 'docker pull ghcr.io/stub/publish:0.2.0' "$T/body"
no_references() {
    node -e '
        const text = require("fs").readFileSync(process.argv[1], "utf8");
        process.exit(/(^|[^A-Za-z0-9])@[A-Za-z0-9]|#[0-9]|GH-[0-9]|&(?!lt;)#?[A-Za-z0-9]+;/i.test(text) ? 1 : 0);
    ' "$1"
}
check "the check for mentions finds them in the notes file" not no_references "$T/notes.md"
check "the notes on GitHub mention nobody and link no issue" no_references "$T/body"
check "an address and an escaped tag stay as they are" grep -qF 'Mail a@example.test, `@' "$T/body"
check "the escaped tag stays escaped" grep -qF 'a &lt;b> tag' "$T/body"

before="$(writes)"
check "a rerun succeeds" unchanged run publish "$T/r2" 0.2.0
check "the rerun writes nothing" test "$(writes)" = "$before"
make_release "$T/r2b" 0.2.0 gameweaver b
check "a published file is never replaced" unchanged fails_with "published files are never replaced" publish "$T/r2b" 0.2.0
check "the refused run wrote nothing" test "$(writes)" = "$before"
#endregion

#region publish after a failure
make_release "$T/r3" 0.3.0
bundle=gameweaver-woven-0.3.0-amd64.deb
faults '[{"on": "'"$bundle"'", "do": "error", "times": 4}]'
before="$(uploads)"
check "a file that cannot be uploaded fails the run" fails_with "uploading $bundle failed 4 times" publish "$T/r3" 0.3.0
check "some files were uploaded before" test "$(uploads)" -gt "$before"
check "the incomplete release is not public" public "v0.2.0 latest v0.2.0"
control seed '{"assets": [{"release": '"$(state 'tag("v0.3.0").id')"', "name": "'"$bundle"'", "state": "starter", "size": 0, "digest": null}]}'
check "a rerun finishes the release" run publish "$T/r3" 0.3.0
check "it deleted what the broken upload had left" grep -q "deleting $bundle from v0.3.0" "$T/out.log"
check "the finished release is the latest" public "v0.2.0,v0.3.0 latest v0.3.0"
check "it has every file" has_files v0.3.0 "$T/r3"
check "it was complete when it became public" was_complete v0.3.0 "$T/r3"
check "every file was uploaded once" test "$(uploads)" = "$((before + file_count))"
check "there is one release of the tag" is 's.releases.filter(r => r.tag_name === "v0.3.0").length' 1

make_release "$T/r1" 0.1.0
check "an older version is published" run publish "$T/r1" 0.1.0
check "it does not become the latest" public "v0.1.0,v0.2.0,v0.3.0 latest v0.3.0"
check "it has every file" has_files v0.1.0 "$T/r1"
make_release "$T/rc" 0.4.0-rc.1
check "a pre-release is published" run publish "$T/rc" 0.4.0-rc.1
check "it is marked as one and does not become the latest" public "v0.1.0,v0.2.0,v0.3.0,v0.4.0-rc.1 latest v0.3.0"
check "GitHub has it as a pre-release" is 'tag("v0.4.0-rc.1").prerelease' true
control seed '{"latest": '"$(state 'tag("v0.2.0").id')"'}'
check "a newest release that is not the latest fails a rerun" unchanged fails_with "update checks do not see v0.3.0" publish "$T/r3" 0.3.0
control seed '{"latest": '"$(state 'tag("v0.1.0").id')"'}'
check "an older release that is the latest fails a rerun" unchanged fails_with "a newer version is published" publish "$T/r1" 0.1.0

# one_draft: v0.5.0 exists once and is not public.
one_draft() { is 's.releases.filter(r => r.tag_name === "v0.5.0").map(r => r.draft).join()' true; }
published_well() { public "v0.5.0 latest v0.5.0" && has_files v0.5.0 "$T/r5" && was_complete v0.5.0 "$T/r5" && is 's.releases.length' 1; }
make_release "$T/r5" 0.5.0
bundle=gameweaver-woven-0.5.0-amd64.deb

control reset ''
faults '[{"on": "create", "do": "lost", "times": 1}, {"on": "'"$bundle"'", "do": "lost", "times": 1},
    {"on": "SHA256SUMS", "do": "starter", "times": 2}, {"on": "publish", "do": "lost", "times": 1}]'
check "lost answers and broken uploads do not fail a run" run publish "$T/r5" 0.5.0
check "the release is complete and there is no second one" published_well

control reset ''
faults '[{"on": "create", "do": "limit", "times": 1}, {"on": "'"$bundle"'", "do": "limit", "times": 1}, {"on": "publish", "do": "error", "times": 1}]'
check "a rate limit is waited for" run publish "$T/r5" 0.5.0
check "the log says so" grep -q "repeating the POST in 1 seconds" "$T/out.log"
check "the release is complete" published_well

control reset ''
faults '[{"on": "publish", "do": "error", "times": 4}]'
check "a release that cannot be published fails the run" fails_with "still a draft" publish "$T/r5" 0.5.0
check "it stays a draft" one_draft
check "a rerun publishes it" run publish "$T/r5" 0.5.0
check "the release is complete after the rerun" published_well

control reset ''
faults '[{"on": "'"$bundle"'", "do": "corrupt", "times": 1}]'
check "a file that arrives with other bytes fails the run" fails_with "different \[[0-9]* $bundle\]" publish "$T/r5" 0.5.0
check "the release stays a draft" one_draft
check "a rerun replaces the file in the draft" run publish "$T/r5" 0.5.0
check "the release is complete with the right bytes" published_well

control reset ''
faults '[{"on": "'"$bundle"'", "do": "unhashed", "times": 1}]'
check "a file without a digest fails the run" fails_with "without a SHA-256 \[$bundle\]" publish "$T/r5" 0.5.0
check "the unverified release stays a draft" one_draft

control reset ''
faults '[{"on": "'"$bundle"'", "do": "rename", "times": 1}]'
check "a renamed file fails the run" fails_with "GitHub renamed $bundle to x.$bundle" publish "$T/r5" 0.5.0
check "a rerun fails on the asset that is no release file" fails_with "x.$bundle, which is no file of this release" publish "$T/r5" 0.5.0
check "the release with it stays a draft" one_draft

control reset ''
control seed '{"releases": [{"id": 12, "tag_name": "v0.5.0", "draft": true}, {"id": 11, "tag_name": "v0.5.0", "draft": true}]}'
check "with two drafts of the tag, one is used" run publish "$T/r5" 0.5.0
check "the other one is named and left" grep -q "more than one release for v0.5.0" "$T/out.log"
check "one release is public" public "v0.5.0 latest v0.5.0"
#endregion

#region refused releases
control reset ''
refused_release() { # pattern command...
    local before
    before="$(writes)"
    unchanged fails_with "$@" && [[ "$(writes)" == "$before" ]]
}
cp -R "$T/r5" "$T/bad"
printf 'x\n' >>"$T/bad/$bundle"
check "a file that does not match SHA256SUMS is refused" refused_release "does not match SHA256SUMS" publish "$T/bad" 0.5.0
make_release "$T/bad" 0.5.0 gameweaver a 0
check "an unsigned release is refused" refused_release "is not signed" publish "$T/bad" 0.5.0
check "a release of another version is refused" refused_release "manifest.json is for version 0.5.0" publish "$T/r5" 0.3.1
make_release "$T/r9" 0.9.0
check "a version without a tag is refused" refused_release "refs/tags/v0.9.0 is not in" publish "$T/r9" 0.9.0
check "another registry package is refused" refused_release "only releases of the package gameweaver" publish "$T/r5" 0.5.0 GW_REGISTRY_PACKAGE=gameweaver-dryrun
check "another signing key is refused in a job of the environment" refused_release "GW_RELEASE_PUBKEY is set in a job" \
    publish "$T/r5" 0.5.0 CI_ENVIRONMENT_NAME=github
check "missing notes are refused" refused_release "no release notes" publish "$T/r5" 0.5.0 GW_RELEASE_NOTES="$T/none"
check "a snapshot is refused" refused_release "snapshots are never published" publish "$T/r5" 0.0.0-dev.abc
check "a wrong token is refused" refused_release "expired or was revoked" publish "$T/r5" 0.5.0 WT_GITHUB_MIRROR_TOKEN="x$TOKEN"
check "a main pipeline without VERSION publishes nothing" run env CI_COMMIT_BRANCH=main bash "$PUBLISH" "$T/r5"
check "it says so" grep -q "nothing to release" "$T/out.log"
#endregion

#region image copy
readonly COPY="$GW_ROOT/scripts/ci/copy-image-github.sh"
export STUB_DOCKER="$T/docker"
mkdir "$STUB_DOCKER"
printf '%s' "$TOKEN" >"$STUB_DOCKER/password"
cp "$GW_ROOT/scripts/ci/tests/stub-docker.sh" "$T/bin/docker"
chmod +x "$T/bin/docker"
export CI_REGISTRY=registry.example.test CI_REGISTRY_USER=gitlab-ci-token CI_REGISTRY_PASSWORD="$TOKEN"
export CI_REGISTRY_IMAGE="$CI_REGISTRY/group/gameweaver"
readonly SOURCE_IMAGE="$CI_REGISTRY_IMAGE/server"

# with_image <dir> <version> [salt]: an image of the version in the GitLab registry, and the release
# directory signed again so that image-digest.txt names it.
with_image() {
    local hex
    printf 'index\n%s\n%s\n' "$2" "${3:-a}" >"$T/manifest"
    hex="$(sha256sum <"$T/manifest" | cut -d' ' -f1)"
    mkdir -p "$STUB_DOCKER/manifests/$SOURCE_IMAGE"
    cp "$T/manifest" "$STUB_DOCKER/manifests/$SOURCE_IMAGE/$hex"
    printf '%s@sha256:%s\n' "$SOURCE_IMAGE" "$hex" >"$1/image-digest.txt"
    seal "$1"
}
copy() { # dir version [command prefix...]
    under_test env GW_VERSION="$2" "${@:3}" bash "$COPY" "$1"
}
digest_of() { sed 's/.*@sha256://' "$1/image-digest.txt"; }
ghcr_tag() { cat "$STUB_DOCKER/tags/$1/$2" 2>/dev/null || true; }
holds() { [[ "$(ghcr_tag "$GHCR_IMAGE" "$1")" == "$(digest_of "$2")" ]]; } # tag dir
copies() { grep -c '^buildx imagetools create ' "$STUB_DOCKER/args" || true; }
config_gone() { local dir; while read -r dir; do [[ ! -e "$dir" ]] || return 1; done <"$STUB_DOCKER/configs"; }
refused_copy() { # pattern command...
    local before
    before="$(copies)"
    fails_with "$@" && [[ "$(copies)" == "$before" ]]
}

GHCR_IMAGE="ghcr.io/stub/publish"
cp -R "$T/r2" "$T/i2"
with_image "$T/i2" 0.2.0
: >"$STUB_DOCKER/args"
check "a dry run of the copy succeeds without a token or a login" \
    run env -u WT_GITHUB_MIRROR_TOKEN -u CI_REGISTRY_PASSWORD GW_VERSION=0.2.0 bash "$COPY" --dry-run "$T/i2"
check "it prints the version tag and latest-v0 with the signed reference" test "$(grep '^\[dry-run\]' "$T/out.log")" = \
    "[dry-run] docker buildx imagetools create --tag $GHCR_IMAGE:0.2.0 $(cat "$T/i2/image-digest.txt")
[dry-run] docker buildx imagetools create --tag $GHCR_IMAGE:latest-v0 $(cat "$T/i2/image-digest.txt") (unless it holds a newer version)"
check "it calls no docker" not test -s "$STUB_DOCKER/args"

check "the first copy succeeds" run copy "$T/i2" 0.2.0
check "the version tag has the digest of GitLab" holds 0.2.0 "$T/i2"
check "latest-v0 has it too" holds latest-v0 "$T/i2"
check "a private package is warned about and does not fail the run" grep -q "CANNOT BE PULLED WITHOUT A LOGIN" "$T/out.log"
check "no daemon is reachable for the logins" test "$(sort -u "$STUB_DOCKER/hosts")" = unix:///nonexistent/docker.sock
check "the logins are removed" config_gone
before="$(copies)"
touch "$STUB_DOCKER/public"
check "a rerun succeeds" run copy "$T/i2" 0.2.0
check "the rerun copies nothing" test "$(copies)" = "$before"
check "a public package is reported as such" grep -q "can be pulled without a login" "$T/out.log"

cp -R "$T/r2" "$T/i2b"
with_image "$T/i2b" 0.2.0 b
check "a version tag with other content is refused" refused_copy "release tags are never overwritten" copy "$T/i2b" 0.2.0
check "the tag keeps its content" holds 0.2.0 "$T/i2"

with_image "$T/r3" 0.3.0
check "a newer version is copied" run copy "$T/r3" 0.3.0
check "latest-v0 moves to it" holds latest-v0 "$T/r3"
rm -r "$STUB_DOCKER/tags/$GHCR_IMAGE/0.2.0"
check "an older version is copied after it" run copy "$T/i2" 0.2.0
check "it has its version tag" holds 0.2.0 "$T/i2"
check "latest-v0 does not move back" holds latest-v0 "$T/r3"
with_image "$T/rc" 0.4.0-rc.1
check "a pre-release is copied" run copy "$T/rc" 0.4.0-rc.1
check "it does not move latest-v0" holds latest-v0 "$T/r3"
with_image "$T/r1" 0.1.0
printf '%s' "$(digest_of "$T/rc")" >"$STUB_DOCKER/tags/$GHCR_IMAGE/latest-v0"
cp "$STUB_DOCKER/manifests/$SOURCE_IMAGE/$(digest_of "$T/rc")" "$STUB_DOCKER/manifests/$GHCR_IMAGE/"
check "a latest-v0 without a release version stops the run" fails_with "not a 0.x.y release" copy "$T/r1" 0.1.0
check "and is left alone" holds latest-v0 "$T/rc"

with_image "$T/r5" 0.5.0
touch "$STUB_DOCKER/broken"
check "a tag that cannot be read is not written" refused_copy "could not read $GHCR_IMAGE:0.5.0" copy "$T/r5" 0.5.0
rm "$STUB_DOCKER/broken"
touch "$STUB_DOCKER/corrupt"
check "a digest that changes in the copy fails the run" fails_with "after the copy, not sha256:$(digest_of "$T/r5")" copy "$T/r5" 0.5.0
rm "$STUB_DOCKER/corrupt" "$STUB_DOCKER/tags/$GHCR_IMAGE/0.5.0"
check "a wrong token fails with a hint" refused_copy "check WT_GITHUB_MIRROR_TOKEN" copy "$T/r5" 0.5.0 WT_GITHUB_MIRROR_TOKEN="x$TOKEN"
check "the logins are removed after failures too" config_gone
printf '%s@sha256:%064d\n' "$SOURCE_IMAGE" 7 >"$T/i2b/image-digest.txt"
seal "$T/i2b"
check "an image GitLab no longer has fails clearly" refused_copy "GitLab's registry no longer has $SOURCE_IMAGE@sha256:" copy "$T/i2b" 0.2.0
printf 'evil.example.test/x@sha256:%064d\n' 1 >"$T/i2b/image-digest.txt"
seal "$T/i2b"
check "a reference to another repository is refused" refused_copy "image-digest.txt must hold" copy "$T/i2b" 0.2.0
printf '%s@sha256:%064d\n' "$SOURCE_IMAGE" 1 >"$T/i2b/image-digest.txt"
check "an unsigned change of the reference is refused" refused_copy "does not match SHA256SUMS" copy "$T/i2b" 0.2.0
#endregion

#region publish behind a newer mirror
world behind
git -C "$GITLAB" checkout -q main
commit "$GITLAB" "feat: c"
annotated_tag "$GITLAB" v0.2.0
runner_fetch
newer_mirror
GITHUB_RELEASES="https://github.com/stub/behind/releases"
make_release "$T/behind-r2" 0.2.0
control reset ''
check "a release is published when GitHub's main is already ahead" main_kept publish "$T/behind-r2" 0.2.0
check "its tag is pushed" \
    test "$(git -C "$GITHUB" rev-parse refs/tags/v0.2.0)" = "$(git -C "$GITLAB" rev-parse refs/tags/v0.2.0)"
check "it is public and the latest" public "v0.2.0 latest v0.2.0"
check "it has every file" has_files v0.2.0 "$T/behind-r2"
#endregion

#region backfill
world backfill
GHCR_IMAGE="ghcr.io/stub/backfill"
rm -f "$STUB_DOCKER/public"
GITHUB_RELEASES="https://github.com/stub/backfill/releases"
JOB="job-$RANDOM-$RANDOM-$$"
STUB_TOKEN="$JOB" node "$GW_ROOT/scripts/ci/tests/stub-gitlab.mjs" "$T/gitlab-port" "$T/gitlab-requests.log" &
GITLAB_STUB_PID=$!
for _ in $(seq 1 100); do
    [[ -s "$T/gitlab-port" ]] && break
    kill -0 "$GITLAB_STUB_PID" 2>/dev/null || die "the GitLab stub exited"
    sleep 0.1
done
[[ -s "$T/gitlab-port" ]] || die "the GitLab stub did not start within 10 seconds"
export CI_JOB_TOKEN="$JOB" CI_PROJECT_ID=7
GW_API_URL="http://127.0.0.1:$(cat "$T/gitlab-port")/api/v4"
export GW_API_URL
unset GITLAB_TOKEN

git -C "$GITLAB" checkout -q main
commit "$GITLAB" "fix(api): second release"
annotated_tag "$GITLAB" v0.2.0
commit "$GITLAB" "feat(web): third release"
annotated_tag "$GITLAB" v0.3.0
runner_fetch
git -C "$CHECKOUT" checkout -q --detach v0.3.0
printf '# Changelog as published\n' >"$T/CHANGELOG.md"
for version in 0.1.0 0.2.0; do
    make_release "$T/gitlab-$version" "$version"
    with_image "$T/gitlab-$version" "$version"
    GW_VERSION="$version" run bash "$GW_ROOT/scripts/ci/upload-generic.sh" release "$T/gitlab-$version" "$T/CHANGELOG.md" ||
        fail "seeding GitLab with $version"
done

fetch() { # version out
    under_test env GW_OUT_DIR="$2" bash "$GW_ROOT/scripts/ci/fetch-release.sh" "$1"
}
backfill() { # version out: the three lines of release:github-backfill
    fetch "$1" "$2" && copy "$2/dist/release" "$1" && publish_fetched "$1" "$2"
}
publish_fetched() {
    under_test env GW_VERSION="$(cat "$2/VERSION")" GW_RELEASE_NOTES="$2/RELEASE_NOTES.md" bash "$PUBLISH" "$2/dist/release" "$2/CHANGELOG.md"
}
control reset ''
before="$(grep -cv '^GET ' "$T/gitlab-requests.log")"
check "a release is copied from GitLab to GitHub" run backfill 0.2.0 "$T/back2"
check "the fetched files are the ones of GitLab" diff -r "$T/gitlab-0.2.0" "$T/back2/dist/release"
check "GitHub has the same bytes" has_files v0.2.0 "$T/gitlab-0.2.0"
check "the image is on GHCR with its digest" holds 0.2.0 "$T/gitlab-0.2.0"
check "the changelog is the published one" cmp "$T/CHANGELOG.md" "$T/back2/CHANGELOG.md"
sha="$(git -C "$GITLAB" rev-parse 'v0.2.0^{commit}')"
check "the notes are made from the commits of the tag, with their category" \
    test "$(grep '^- ' "$T/back2/RELEASE_NOTES.md")" = "- **Api:** Second release ([${sha:0:7}]($CI_PROJECT_URL/-/commit/$sha))"
check "nothing was written to GitLab" test "$(grep -cv '^GET ' "$T/gitlab-requests.log")" = "$before"
check "the first release is copied after it" run backfill 0.1.0 "$T/back1"
check "it has notes too" grep -qE '^- \*\*General:\*\* A \(\[[0-9a-f]{7}\]\(' "$T/back1/RELEASE_NOTES.md"
check "the newer one stays the latest" public "v0.1.0,v0.2.0 latest v0.2.0"
check "latest-v0 stays at the newer image" holds latest-v0 "$T/gitlab-0.2.0"
check "a second backfill changes nothing" unchanged run backfill 0.1.0 "$T/back1b"
rm "$STUB_DOCKER/manifests/$SOURCE_IMAGE/$(digest_of "$T/gitlab-0.1.0")"
before="$(writes)"
check "a backfill without the image on GitLab fails" fails_with "GitLab's registry no longer has" backfill 0.1.0 "$T/back1c"
check "and writes nothing to GitHub" test "$(writes)" = "$before"

before="$(wc -l <"$T/gitlab-requests.log")"
check "the notes alone need no token" run env -u CI_JOB_TOKEN GW_OUT_DIR="$T/notes-only" bash "$GW_ROOT/scripts/ci/fetch-release.sh" --notes-only 0.2.0
check "they are the same" cmp "$T/back2/RELEASE_NOTES.md" "$T/notes-only/RELEASE_NOTES.md"
check "nothing else was read or written" test "$(wc -l <"$T/gitlab-requests.log") $(ls "$T/notes-only")" = "$before RELEASE_NOTES.md"

check "a version GitLab has not released is refused" fails_with "GitLab has no release 0.3.0" fetch 0.3.0 "$T/none"
check "a version without a tag is refused" fails_with "no tag v0.4.0" fetch 0.4.0 "$T/none"
for version in "" ../x 0.2 v0.2.0 0.2.0-rc.1 "0.2.0 x" $'0.2.0\n0.1.0'; do
    check "the version '${version//$'\n'/ | }' is refused" fails_with "not a release version" fetch "$version" "$T/none"
done
check "an existing release directory is refused" fails_with "exists already" fetch 0.2.0 "$T/back2"
curl -sS --fail -X PUT --header "JOB-TOKEN: $JOB" --data-binary 'other bytes' \
    "$GW_API_URL/projects/7/packages/generic/gameweaver/0.2.0/gameweaver-woven-0.2.0-amd64.deb" >/dev/null
check "a file on GitLab that does not match SHA256SUMS is refused" fails_with "does not match SHA256SUMS" fetch 0.2.0 "$T/none"
check "no refused fetch leaves a release or a VERSION" not test -e "$T/none/dist" -o -e "$T/none/VERSION"
#endregion

#region token
# The GitHub and the job token as they are, and the GitHub token as git sends it in a Basic header ("x-access-token:" fills whole base64 groups).
encoded="$(printf '%s' "$TOKEN" | base64 | tr -d '\n=')"
leaks() { grep -qF -e "$TOKEN" -e "${encoded%?}" -e "$JOB" "$@"; }
printf 'Authorization: Basic %s\n' "$(printf 'x-access-token:%s' "$TOKEN" | base64 | tr -d '\n')" >"$T/planted"
check "the leak check finds a Basic header" leaks "$T/planted"
check "the output of the runs was recorded" test "$(wc -l <"$T/all.log")" -gt 50
check "the arguments of git and curl were recorded" grep -q " push .*:refs/heads/main$" "$T/args.log"
check "the arguments of docker were recorded" grep -q "^login --username stub --password-stdin ghcr.io$" "$STUB_DOCKER/args"
check "the token is in no argument of docker" not leaks "$STUB_DOCKER/args"
check "curl was recorded" grep -q "api/repos/stub/requests" "$T/args.log"
check "the uploads of the releases were recorded" grep -q "uploads/repos/stub/backfill/releases/.*name=SHA256SUMS$" "$T/args.log"
check "the token is in no output" not leaks "$T/all.log"
check "the token is in no argument" not leaks "$T/args.log"
#endregion

if [[ "$FAILURES" -gt 0 ]]; then
    die "$FAILURES case(s) failed"
fi
log_ok "every GitHub case passed"
