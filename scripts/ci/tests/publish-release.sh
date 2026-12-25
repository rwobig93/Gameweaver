#!/usr/bin/env bash
# Tests the publishing scripts (upload-generic.sh, create-tag.sh, create-release.sh,
# cleanup-snapshots.sh) and the baked update URL check against the in-memory GitLab stub
# (stub-gitlab.mjs) and a local bare git repository. No network, nothing outside a temporary
# directory is written.
#
# Usage: scripts/ci/tests/publish-release.sh
# Needs: node, git, curl, minisign (2.x), sha256sum. CI job: release:test-publish.
#
# Cases: a full publish and a rerun that changes nothing; the checker download URL; immutable
# release files; a tag on another commit; the pointer never moving back and keeping one copy per
# file; a registry that refuses duplicates (with and without the delete role); a dry run that
# sends nothing; a main pipeline without VERSION; a develop snapshot; refused release directories
# (bad checksum, foreign URL, unsigned); the cleanup of snapshots and pointer copies; the baked
# update manifest URL check.
# Exit: 0 every case passed; 1 a case failed.
# shellcheck source=../../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../../lib/common.sh"

require_cmd node
require_cmd git
require_cmd curl
require_cmd minisign

readonly CI_DIR="$GW_ROOT/scripts/ci"
T="$(mktemp -d)"
STUB_PID=""
cleanup() {
    if [[ -n "$STUB_PID" ]]; then kill "$STUB_PID" 2>/dev/null || true; fi
    rm -rf "$T"
}
trap cleanup EXIT

FAILURES=0
pass() { log_ok "$1"; }
fail() {
    log_error "$1"
    if [[ -s "$T/out.log" ]]; then sed "s/^/    | /" "$T/out.log" | tail -n 15 >&2; fi
    FAILURES=$((FAILURES + 1))
}
check() { # description command...
    local what="$1"
    shift
    : >"$T/out.log"
    if "$@"; then pass "$what"; else fail "$what"; fi
}
# Runs a command with its output in $T/out.log; true when it failed and printed the pattern.
fails_with() { # pattern command...
    local pattern="$1"
    shift
    if "$@" >"$T/out.log" 2>&1; then return 1; fi
    grep -q -- "$pattern" "$T/out.log"
}
# The same for a command that must succeed and print the pattern.
succeeds_with() { # pattern command...
    local pattern="$1"
    shift
    "$@" >"$T/out.log" 2>&1 && grep -q -- "$pattern" "$T/out.log"
}
not() { ! "$@"; }

#region stub
# A token-like value made at runtime; never a credential.
STUB_TOKEN="stub-$RANDOM-$RANDOM-$$"
export STUB_TOKEN
node "$CI_DIR/tests/stub-gitlab.mjs" "$T/port" "$T/requests.log" &
STUB_PID=$!
for _ in $(seq 1 100); do
    [[ -s "$T/port" ]] && break
    kill -0 "$STUB_PID" 2>/dev/null || die "the stub server exited"
    sleep 0.1
done
[[ -s "$T/port" ]] || die "the stub server did not start within 10 seconds"
STUB="http://127.0.0.1:$(cat "$T/port")"
: >"$T/requests.log"

stub_state() { # js expression over the state
    curl -sS --fail "$STUB/__state" >"$T/state.json"
    node -e '
        const s = JSON.parse(require("fs").readFileSync(process.argv[1], "utf8"));
        const v = new Function("s", "return (" + process.argv[2] + ");")(s);
        process.stdout.write(typeof v === "string" ? v : JSON.stringify(v));
    ' "$T/state.json" "$1"
}
stub_config() { curl -sS --fail -X POST --data-binary "$1" "$STUB/__config" >/dev/null; }
requests() { wc -l <"$T/requests.log" | tr -d ' '; }
writes() { grep -cvE '^GET ' "$T/requests.log" || true; }
#endregion

#region fixtures
export CI_JOB_TOKEN="$STUB_TOKEN"
export GW_API_URL="$STUB/api/v4"
export CI_PROJECT_ID=7
export GW_REGISTRY_BASE="https://gitlab.example.test/api/v4/projects/7/packages/generic"
export CI_PROJECT_URL="https://gitlab.example.test/group/gameweaver"
export SOURCE_DATE_EPOCH=1700000000
export GW_RELEASE_NOTES="$T/notes.md"
unset CI_COMMIT_BRANCH GW_REGISTRY_PACKAGE GW_DRY_RUN VERSION
printf '### What'"'"'s new\n\n- A feature\n' >"$GW_RELEASE_NOTES"
printf '# Changelog\n' >"$T/CHANGELOG.md"
printf 'not a release file\n' >"$T/other.txt"

mkdir -p "$T/key"
bash "$CI_DIR/sign.sh" --test-key "$T/key" "$T/other.txt" >/dev/null
export GW_RELEASE_PUBKEY="$T/key/test.pub"

# make_release <dir> <version> [package] [salt] [sign 0|1]: a small release directory as
# release:assemble and release:sign leave it.
make_release() {
    local dir="$1" version="$2" package="${3:-gameweaver}" salt="${4:-a}" sign="${5:-1}" f
    rm -rf "$dir"
    mkdir -p "$dir"
    printf 'server %s %s\n' "$version" "$salt" >"$dir/gameweaver-server-$version-x86_64-unknown-linux-musl.tar.gz"
    printf 'deb %s %s\n' "$version" "$salt" >"$dir/gameweaver-woven-$version-amd64.deb"
    printf 'zip %s %s\n' "$version" "$salt" >"$dir/gameweaver-server-$version-x86_64-pc-windows-msvc.zip"
    printf 'checker %s %s\n' "$version" "$salt" >"$dir/gameweaver-verify-$version-x86_64-unknown-linux-musl"
    printf 'checker %s %s\n' "$version" "$salt" >"$dir/gameweaver-verify-$version-x86_64-pc-windows-msvc.exe"
    printf '{}\n' >"$dir/woven-bundle.json"
    printf '{"bomFormat":"CycloneDX"}\n' >"$dir/sbom-web.cdx.json"
    printf '{}\n' >"$dir/server-linux-metadata.json"
    printf 'registry.example.test/group/gameweaver/server@sha256:%064d\n' 1 >"$dir/image-digest.txt"
    : >"$T/entries"
    for f in "$dir"/gameweaver-server-*.tar.gz "$dir"/gameweaver-woven-*.deb; do
        printf '%s %s/%s/%s/%s %s %s\n' "$(basename "$f" | tr 'A-Z_' 'a-z-' | cut -c1-40)" "$GW_REGISTRY_BASE" "$package" \
            "$version" "$(basename "$f")" "$(sha256sum "$f" | cut -d' ' -f1)" "$(wc -c <"$f" | tr -d ' ')" >>"$T/entries"
    done
    (
        # shellcheck source=../../lib/package.sh
        source "$GW_ROOT/scripts/lib/package.sh"
        write_manifest "$dir/manifest.json" release "$version" "$version" "" "$T/entries"
    )
    bash "$CI_DIR/checksums.sh" "$dir" >/dev/null
    if [[ "$sign" == 1 ]]; then
        bash "$CI_DIR/sign.sh" --test-key "$T/key" "$dir/SHA256SUMS" "$dir/manifest.json" >/dev/null
    fi
}

# A repository with one commit, pushed to a bare remote.
git init -q -b main "$T/repo"
git -C "$T/repo" -c user.name=t -c user.email=t@invalid commit -q --allow-empty -m "feat: a"
git init -q --bare "$T/remote.git"
git -C "$T/repo" push -q "file://$T/remote.git" main
export GW_REPO="$T/repo"
export GW_GIT_REMOTE="file://$T/remote.git"
CI_COMMIT_SHA="$(git -C "$T/repo" rev-parse HEAD)"
export CI_COMMIT_SHA

publish() { # dir
    bash "$CI_DIR/upload-generic.sh" release "$1" "$T/CHANGELOG.md" &&
        bash "$CI_DIR/create-tag.sh" &&
        bash "$CI_DIR/create-release.sh" "$1" "$T/CHANGELOG.md" &&
        bash "$CI_DIR/upload-generic.sh" latest "$1"
}
quiet() { "$@" >"$T/out.log" 2>&1; }
#endregion

#region release
export GW_VERSION=0.1.0
make_release "$T/r1" 0.1.0
check "a full publish of 0.1.0 succeeds" quiet publish "$T/r1"
files_r1=$(($(find "$T/r1" -type f | wc -l) + 1))
check "every release file and CHANGELOG.md is in gameweaver/0.1.0" \
    test "$(stub_state 's.packages.find(p => p.name === "gameweaver" && p.version === "0.1.0").files.length')" = "$files_r1"
check "the annotated tag v0.1.0 is on the commit" \
    test "$(git -C "$T/remote.git" rev-parse 'refs/tags/v0.1.0^{commit}')" = "$CI_COMMIT_SHA"
check "the tag is annotated" test "$(git -C "$T/remote.git" cat-file -t refs/tags/v0.1.0)" = tag
check "the release has a link per file plus the image" \
    test "$(stub_state 's.releases[0].links.length')" = "$((files_r1 + 1))"
check "links carry the registry URL and the groups" \
    test "$(stub_state 's.releases[0].links.filter(l => l.name === "Linux: gameweaver-server-0.1.0-x86_64-unknown-linux-musl.tar.gz" && l.link_type === "package" && l.url === "'"$GW_REGISTRY_BASE"'/gameweaver/0.1.0/gameweaver-server-0.1.0-x86_64-unknown-linux-musl.tar.gz").length')" = 1
check "the checker link says what it is" \
    test "$(stub_state 's.releases[0].links.some(l => l.name.startsWith("Checksums and signatures: gameweaver-verify-0.1.0-x86_64-unknown-linux-musl (signature checker"))')" = true
# shellcheck disable=SC2016 # the backticks are Markdown code spans
check "the description has the notes, the bundle sentence, the checker and the version tag of the image" \
    test "$(stub_state '["A feature", "includes the Woven bundle of the same version", "gameweaver-verify-0.1.0-<target>", "minisign 2.0 or newer", "`registry.example.test/group/gameweaver/server:0.1.0`, also tagged `latest-v0`"].every(x => s.releases[0].description.includes(x))')" = true
image_name="Docker image: registry.example.test/group/gameweaver/server:0.1.0"
image_links() { stub_state 's.releases[0].links.filter(l => l.url.endsWith("/container_registry")).map(l => l.name).join()'; }
no_digest() {
    [[ "$(stub_state 's.releases.some(r => [r.description, ...r.links.map(l => l.name)].some(x => x.includes("@sha256:")))')" == false ]]
}
check "the image link is named after the version tag" test "$(image_links)" = "$image_name"
check "neither the notes nor a link name holds a digest" no_digest
check "the pointer holds the 0.1.0 manifest and signature" \
    test "$(stub_state 's.packages.find(p => p.name === "gameweaver-latest" && p.version === "stable").files.map(f => f.file_name).sort().join(",")')" = "manifest.json,manifest.json.minisig2"

before_writes="$(writes)"
check "a rerun of the same release succeeds" quiet publish "$T/r1"
after_writes="$(writes)"
check "the rerun uploads nothing and adds no link (only the release description update)" \
    test "$((after_writes - before_writes))" = 1
check "the rerun leaves one release" test "$(stub_state 's.releases.length')" = 1

image_link_id="$(stub_state 's.releases[0].links.find(l => l.url.endsWith("/container_registry")).id')"
curl -sS --fail -X PUT --header "JOB-TOKEN: $STUB_TOKEN" --header "Content-Type: application/json" \
    --data-binary "{\"name\": \"Docker image: $(cat "$T/r1/image-digest.txt")\"}" \
    "$STUB/api/v4/projects/7/releases/v0.1.0/assets/links/$image_link_id" >/dev/null
check "a rerun over a digest-named image link succeeds" quiet bash "$CI_DIR/create-release.sh" "$T/r1" "$T/CHANGELOG.md"
check "it renames that link and adds no second one" test "$(image_links)" = "$image_name"

checker_url="$STUB/api/v4/projects/7/packages/generic/gameweaver/0.1.0/gameweaver-verify-0.1.0-x86_64-unknown-linux-musl"
curl -sS --fail --header "JOB-TOKEN: $STUB_TOKEN" -o "$T/checker" "$checker_url" || true
check "the checker downloads from gameweaver/<version>/gameweaver-verify-<version>-<target> with its SHA-256" \
    test "$(sha256sum <"$T/checker" | cut -d' ' -f1)" = "$(sha256sum <"$T/r1/gameweaver-verify-0.1.0-x86_64-unknown-linux-musl" | cut -d' ' -f1)"

make_release "$T/r1b" 0.1.0 gameweaver b
check "a different file under an existing version is refused" \
    fails_with immutable bash "$CI_DIR/upload-generic.sh" release "$T/r1b"

git -C "$T/repo" -c user.name=t -c user.email=t@invalid commit -q --allow-empty -m "fix: b"
check "a tag on another commit is refused" \
    fails_with "never moved" env CI_COMMIT_SHA="$(git -C "$T/repo" rev-parse HEAD)" bash "$CI_DIR/create-tag.sh"
#endregion

#region pointer
export GW_VERSION=0.2.0
CI_COMMIT_SHA="$(git -C "$T/repo" rev-parse HEAD)"
make_release "$T/r2" 0.2.0
check "a full publish of 0.2.0 succeeds" quiet publish "$T/r2"
check "the pointer moved to 0.2.0 and kept one copy of each file" \
    test "$(stub_state 's.packages.find(p => p.name === "gameweaver-latest").files.length')" = 2
curl -sS --fail --header "JOB-TOKEN: $STUB_TOKEN" -o "$T/pointer.json" "$STUB/api/v4/projects/7/packages/generic/gameweaver-latest/stable/manifest.json"
check "the pointer manifest resolves to 0.2.0" grep -q '"version": "0.2.0"' "$T/pointer.json"
check "a retried 0.1.0 publish does not move the pointer back" \
    succeeds_with "not moved back" env GW_VERSION=0.1.0 bash "$CI_DIR/upload-generic.sh" latest "$T/r1"

stub_config '{"duplicates": false}'
export GW_VERSION=0.3.0
make_release "$T/r3" 0.3.0
quiet bash "$CI_DIR/upload-generic.sh" release "$T/r3"
check "with duplicates refused, the pointer is replaced by delete and upload" \
    succeeds_with "deleting the old" bash "$CI_DIR/upload-generic.sh" latest "$T/r3"
curl -sS --fail --header "JOB-TOKEN: $STUB_TOKEN" -o "$T/pointer.json" "$STUB/api/v4/projects/7/packages/generic/gameweaver-latest/stable/manifest.json"
check "the pointer manifest resolves to 0.3.0" grep -q '"version": "0.3.0"' "$T/pointer.json"
stub_config '{"delete": false}'
export GW_VERSION=0.4.0
make_release "$T/r4" 0.4.0
quiet bash "$CI_DIR/upload-generic.sh" release "$T/r4"
check "with duplicates refused and no delete role, the pointer upload fails with the fix" \
    fails_with "allow duplicates for gameweaver-latest" bash "$CI_DIR/upload-generic.sh" latest "$T/r4"
stub_config '{"duplicates": true, "delete": true}'
#endregion

#region dry run and skips
export GW_VERSION=0.5.0
make_release "$T/r5" 0.5.0
dry_publish() { (export GW_DRY_RUN=1 && publish "$@") >"$T/dry.log" 2>&1; }
before="$(requests)"
check "a dry run of the whole publish succeeds" dry_publish "$T/r5"
check "the dry run sends no request" test "$(requests)" = "$before"
for pattern in "^\[dry-run\] PUT .*/packages/generic/gameweaver/0.5.0/gameweaver-verify-0.5.0-x86_64-unknown-linux-musl?select=package_file" \
    "^\[dry-run\] git push file://.* refs/tags/v0.5.0" "^\[dry-run\] POST .*/releases$" \
    "^\[dry-run\] POST .*/releases/v0.5.0/assets/links$" "^\[dry-run\] PUT .*/gameweaver-latest/stable/manifest.json"; do
    check "the dry run prints: $pattern" grep -q -- "$pattern" "$T/dry.log"
done
check "the dry run leaves no tag" not git -C "$T/remote.git" rev-parse -q --verify refs/tags/v0.5.0
check "a dry run diverted to gameweaver-dryrun prints the dry-run packages" \
    succeeds_with "gameweaver-dryrun-latest/stable/manifest.json" env GW_REGISTRY_PACKAGE=gameweaver-dryrun GW_DRY_RUN=1 \
    bash "$CI_DIR/upload-generic.sh" latest "$T/r5"

before="$(requests)"
for cmd in "upload-generic.sh release $T/r5" create-tag.sh "create-release.sh $T/r5" "upload-generic.sh latest $T/r5"; do
    # shellcheck disable=SC2086 # the command and its arguments are split on purpose
    check "a main pipeline without VERSION skips $cmd" \
        succeeds_with "nothing to release" env -u GW_VERSION CI_COMMIT_BRANCH=main bash "$CI_DIR/"$cmd
done
check "the skipped scripts send no request" test "$(requests)" = "$before"
#endregion

#region refused
make_release "$T/bad" 0.5.0
printf 'tampered\n' >>"$T/bad/gameweaver-woven-0.5.0-amd64.deb"
check "a file that does not match SHA256SUMS is refused" \
    fails_with "does not match SHA256SUMS" bash "$CI_DIR/upload-generic.sh" --dry-run release "$T/bad"
make_release "$T/bad" 0.5.0 gameweaver-dev
check "a manifest pointing at another package is refused" \
    fails_with "outside" bash "$CI_DIR/upload-generic.sh" --dry-run release "$T/bad"
make_release "$T/bad" 0.5.0 gameweaver a 0
check "an unsigned release is refused" \
    fails_with "is not signed" bash "$CI_DIR/upload-generic.sh" --dry-run release "$T/bad"
make_release "$T/bad" 0.5.0
cp "$T/other.txt" "$T/bad/extra.txt"
check "a file missing from SHA256SUMS is refused" \
    fails_with "not listed in SHA256SUMS" bash "$CI_DIR/upload-generic.sh" --dry-run release "$T/bad"
#endregion

#region snapshot and cleanup
export GW_VERSION=0.0.0-dev+abcdef123456
make_release "$T/dev" 0.0.0-dev.abcdef123456 gameweaver-dev a 0
check "an unsigned develop snapshot uploads to gameweaver-dev" \
    quiet bash "$CI_DIR/upload-generic.sh" release "$T/dev"
check "the snapshot is in gameweaver-dev/0.0.0-dev.abcdef123456" \
    test "$(stub_state 's.packages.some(p => p.name === "gameweaver-dev" && p.version === "0.0.0-dev.abcdef123456")')" = true
check "snapshots are never tagged" fails_with "not tagged" bash "$CI_DIR/create-tag.sh"
check "snapshots get no release" fails_with "no GitLab release" bash "$CI_DIR/create-release.sh" "$T/dev"
check "snapshots have no latest pointer" fails_with "no latest pointer" bash "$CI_DIR/upload-generic.sh" latest "$T/dev"
unset GW_VERSION

# A second copy of the current pointer manifest (as a registry that allows duplicates keeps it),
# plus old snapshot, dry-run and release versions.
curl -sS --fail --header "JOB-TOKEN: $STUB_TOKEN" --upload-file "$T/r3/manifest.json" \
    "$STUB/api/v4/projects/7/packages/generic/gameweaver-latest/stable/manifest.json" >/dev/null
old="$(node -e 'process.stdout.write(new Date(Date.now() - 10 * 86400000).toISOString())')"
curl -sS --fail -X POST --data-binary "{\"packages\": [
    {\"name\": \"gameweaver-dev\", \"version\": \"0.0.0-dev.0123456789ab\", \"created_at\": \"$old\", \"files\": [{\"file_name\": \"a\", \"content\": \"a\"}]},
    {\"name\": \"gameweaver-dryrun\", \"version\": \"0.1.0\", \"created_at\": \"$old\"},
    {\"name\": \"gameweaver\", \"version\": \"0.0.9\", \"created_at\": \"$old\"}]}" \
    "$STUB/__seed" >/dev/null
check "the pointer holds a duplicate before the cleanup" \
    test "$(stub_state 's.packages.find(p => p.name === "gameweaver-latest").files.length')" = 3
before="$(requests)"
check "a cleanup dry run succeeds" quiet bash "$CI_DIR/cleanup-snapshots.sh" --dry-run
check "the cleanup dry run sends no request" test "$(requests)" = "$before"
check "the cleanup succeeds" quiet bash "$CI_DIR/cleanup-snapshots.sh"
check "snapshots older than 7 days are deleted, newer ones and releases kept" \
    test "$(stub_state 's.packages.map(p => p.name + "/" + p.version).filter(n => /^gameweaver(-dev|-dryrun)?\//.test(n)).sort().join(",")')" = \
    "gameweaver-dev/0.0.0-dev.abcdef123456,gameweaver/0.0.9,gameweaver/0.1.0,gameweaver/0.2.0,gameweaver/0.3.0,gameweaver/0.4.0"
check "the pointer keeps only the newest copy of each file" \
    test "$(stub_state 's.packages.find(p => p.name === "gameweaver-latest").files.length')" = 2
curl -sS --fail --header "JOB-TOKEN: $STUB_TOKEN" -o "$T/pointer.json" "$STUB/api/v4/projects/7/packages/generic/gameweaver-latest/stable/manifest.json"
check "the pointer still resolves to 0.3.0 after the cleanup" grep -q '"version": "0.3.0"' "$T/pointer.json"

# The release dry run clears its previous upload, however recent, and nothing else.
fresh="$(node -e 'process.stdout.write(new Date().toISOString())')"
curl -sS --fail -X POST --data-binary "{\"packages\": [
    {\"name\": \"gameweaver-dryrun\", \"version\": \"0.5.0\", \"created_at\": \"$fresh\"},
    {\"name\": \"gameweaver-dev\", \"version\": \"0.0.0-dev.fedcba987654\", \"created_at\": \"$fresh\"}]}" \
    "$STUB/__seed" >/dev/null
check "--days 0 needs --package gameweaver-dryrun" fails_with "only allowed with" bash "$CI_DIR/cleanup-snapshots.sh" --days 0
check "--package refuses other packages" fails_with "usage" bash "$CI_DIR/cleanup-snapshots.sh" --package gameweaver
check "the dry-run package is cleared with --package gameweaver-dryrun --days 0" \
    quiet bash "$CI_DIR/cleanup-snapshots.sh" --package gameweaver-dryrun --days 0
check "only the dry-run versions are gone" \
    test "$(stub_state 's.packages.map(p => p.name + "/" + p.version).filter(n => /^gameweaver-(dev|dryrun)\//.test(n)).sort().join(",")')" = \
    "gameweaver-dev/0.0.0-dev.abcdef123456,gameweaver-dev/0.0.0-dev.fedcba987654"
#endregion

#region baked update URL
url="$GW_REGISTRY_BASE/gameweaver-latest/stable/manifest.json"
for target in x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-pc-windows-msvc aarch64-pc-windows-msvc; do
    bin="$T/dist/$target/gw-server"
    [[ "$target" == *-windows-* ]] && bin="$bin.exe"
    mkdir -p "$(dirname "$bin")"
    { head -c 4096 /dev/urandom; printf '%s' "$url"; head -c 4096 /dev/urandom; } >"$bin"
done
baked() { # GW_RELEASE_MANIFEST_URL
    # shellcheck disable=SC2016 # expanded by the inner shell
    env GW_RELEASE_MANIFEST_URL="$1" GW_VERSION=0.1.0 bash -c \
        'source "$1/scripts/lib/common.sh" && source "$1/scripts/lib/publish.sh" && check_baked_manifest_url "$2" 0.1.0' \
        _ "$GW_ROOT" "$T/dist"
}
check "release binaries with the pointer URL pass" succeeds_with "checks $url by default" baked "$url"
check "a wrong GW_RELEASE_MANIFEST_URL fails" fails_with "is not the pointer" baked "$GW_REGISTRY_BASE/other/stable/manifest.json"
check "a missing GW_RELEASE_MANIFEST_URL fails" fails_with "is not set" baked ""
printf 'no url\n' >"$T/dist/aarch64-pc-windows-msvc/gw-server.exe"
check "a binary built without the URL fails" fails_with "built without GW_UPDATE_MANIFEST_URL" baked "$url"
#endregion

if [[ "$FAILURES" -gt 0 ]]; then
    die "$FAILURES case(s) failed"
fi
log_ok "every publishing case passed"
