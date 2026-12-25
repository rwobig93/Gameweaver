#!/usr/bin/env bash
# The release dry run: guards, publishing and checks of the jobs in the dryrun region of
# .gitlab/ci/release.yml. A dry run is a web pipeline on develop with RELEASE_DRY_RUN=1; it runs the
# main release path with a throwaway signing key and writes only to the gameweaver-dryrun packages.
# docs/dev/release-dry-run.md.
#
# Usage: scripts/ci/dryrun.sh guard [prepare]
#        scripts/ci/dryrun.sh publish
#        scripts/ci/dryrun.sh verify
#   guard    fails unless this is a dry-run pipeline (RELEASE_DRY_RUN=1, web, develop), no signing
#            variable and no GitHub token is set, the release has a VERSION and, except with `prepare`, every package
#            and manifest URL is stamped for gameweaver-dryrun
#   publish  clears the previous dry-run upload, uploads dist/release to gameweaver-dryrun and the
#            pointer to gameweaver-dryrun-latest (real requests), and runs create-tag.sh,
#            create-release.sh, copy-image-github.sh and publish-github.sh with --dry-run (print-only);
#            the output goes to dryrun-publish.log
#   verify   reads back what the dry run produced and writes dryrun-report.txt (one PASS, FAIL or
#            SKIP line per check); exits 1 on any FAIL
#
# verify checks:
#   - SHA256SUMS, manifest.json, manifest-github.json and woven-bundle.json verify with the test key and not with the
#     release key; no key file is part of the release
#   - every server tarball, zip, deb, rpm and both image platforms carry the signed
#     woven-bundle.json byte for byte (NSIS setups cannot be opened here)
#   - for all four targets, the checker stamped into install.sh and install.ps1 (every tarball and
#     zip), the bundled checker, the copy next to the script and the uploaded gameweaver-dryrun asset
#     are the same file; the scripts are stamped for gameweaver-dryrun and have no fallback address;
#     the x86_64 checker prints the release key IDs
#   - the gw-server in every tarball and zip checks only the dry-run pointer for updates
#   - the jobs ran in order: wave 1, bundle, bundle signature, every server package, assembly, signing
#   - dryrun-publish.log holds the expected tag, release and links and no gameweaver request
#   - it would copy the image of image-digest.txt to the version and latest-v<major> tags on GHCR,
#     before anything on GitHub
#   - its GitHub part would push main and the tag, make a draft, upload every file and publish last
#   - the uploaded files match dist/release, the dry-run pointer holds manifest.json, and no
#     gameweaver package, tag or release exists for the version
# A check that needs a job token permission the project does not grant prints SKIP with the reason;
# read it from the pipeline page instead.
#
# Env: RELEASE_DRY_RUN, CI_PIPELINE_SOURCE, CI_COMMIT_BRANCH, CI_PIPELINE_ID, CI_API_V4_URL,
#   CI_PROJECT_ID, CI_JOB_TOKEN, CI_REGISTRY, CI_REGISTRY_USER, CI_REGISTRY_PASSWORD (the image
#   check) and GW_REGISTRY_PACKAGE (gameweaver-dryrun).
# Exit: 0 guarded, published or every check passed; 1 a guard, request or check failed.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"
# shellcheck source=../lib/publish.sh
source "$GW_ROOT/scripts/lib/publish.sh"

readonly DRYRUN_PACKAGE="gameweaver-dryrun"
readonly TEST_KEY_DIR="dryrun-signing"
readonly PUBLISH_LOG="dryrun-publish.log"
readonly REPORT="dryrun-report.txt"
readonly RELEASE_DIR="dist/release"
readonly SIGNING_VARIABLES=(GW_MINISIGN_SECRET_KEY GW_MINISIGN_PASSWORD GW_RPM_SIGNING_KEY GW_RPM_SIGNING_PASSPHRASE)
# The first line of publish-github.sh --dry-run in the log; what follows is its plan.
readonly GITHUB_LOG_START="dry run: nothing is sent to GitHub"
readonly RC_SKIP=3

usage() { die "usage: scripts/ci/dryrun.sh guard [prepare] | publish | verify"; }

#region guard
cmd_guard() { # [prepare]
    local var mode="${1:-}"
    [[ -z "$mode" || "$mode" == prepare ]] || usage
    [[ "${RELEASE_DRY_RUN:-}" == 1 ]] || die "RELEASE_DRY_RUN is not 1: this is not a dry-run pipeline"
    [[ "${CI_PIPELINE_SOURCE:-}" == web && "${CI_COMMIT_BRANCH:-}" == develop ]] ||
        die "a dry run is a web pipeline on develop, not ${CI_PIPELINE_SOURCE:-?} on ${CI_COMMIT_BRANCH:-?}"
    for var in "${SIGNING_VARIABLES[@]}"; do
        [[ -z "${!var:-}" ]] || die "$var is set in a dry-run job; signing variables belong only to the release jobs on main"
    done
    [[ -z "${WT_GITHUB_MIRROR_TOKEN:-}" ]] ||
        die "WT_GITHUB_MIRROR_TOKEN is set in a dry-run job: set its environment scope to github (docs/dev/ci.md#github-token)"
    cd "$GW_ROOT" || exit 1
    [[ -f VERSION ]] || die "release:prepare wrote no VERSION: the dry run needs a releasable commit (feat, fix, perf or a breaking change) since the last release tag"
    is_plain_release "$(package_version)" || die "the dry run needs an X.Y.Z version, not $(package_version)"
    if [[ "$mode" != prepare ]]; then
        [[ "${GW_REGISTRY_PACKAGE:-}" == "$DRYRUN_PACKAGE" ]] || die "GW_REGISTRY_PACKAGE must be $DRYRUN_PACKAGE in a dry-run job"
    fi
    log_ok "dry-run guard: web pipeline on develop, no signing variable or GitHub token, version $(package_version)"
}
#endregion

#region publish
cmd_publish() {
    cmd_guard
    cd "$GW_ROOT" || exit 1
    export GW_REGISTRY_PACKAGE="$DRYRUN_PACKAGE"
    export GW_RELEASE_PUBKEY="$GW_ROOT/$TEST_KEY_DIR/test.pub"
    unset GW_DRY_RUN
    [[ -f "$GW_RELEASE_PUBKEY" ]] || die "no test public key at $GW_RELEASE_PUBKEY"
    local ci="$GW_ROOT/scripts/ci"
    {
        # Release files are immutable, and every dry run builds new bytes: start from an empty package.
        bash "$ci/cleanup-snapshots.sh" --package "$DRYRUN_PACKAGE" --days 0
        bash "$ci/upload-generic.sh" release "$RELEASE_DIR" CHANGELOG.md
        bash "$ci/create-tag.sh" --dry-run
        bash "$ci/create-release.sh" --dry-run "$RELEASE_DIR" CHANGELOG.md
        bash "$ci/upload-generic.sh" latest "$RELEASE_DIR"
        bash "$ci/copy-image-github.sh" --dry-run "$RELEASE_DIR"
        bash "$ci/publish-github.sh" --dry-run "$RELEASE_DIR" CHANGELOG.md
    } 2>&1 | tee "$PUBLISH_LOG"
}
#endregion

#region verify helpers
PASSED=0
FAILED=0
SKIPPED=0

record() { # PASS|FAIL|SKIP description
    printf '%-5s %s\n' "$1" "$2" | tee -a "$REPORT"
}

# Runs a check function in a subshell: 0 passes, 3 skips (the function says why), anything else fails.
check() { # description command...
    local description="$1" rc=0
    shift
    ("$@") || rc=$?
    case "$rc" in
        0) record PASS "$description" ;;
        "$RC_SKIP") record SKIP "$description" ;;
        *) record FAIL "$description" ;;
    esac
}

skip() {
    log_warn "$*"
    exit "$RC_SKIP"
}

have() { command -v "$1" >/dev/null 2>&1; }

key_id() { sed -n '1s/^untrusted comment: minisign2 public key \([0-9A-F]\{16\}\)$/\1/p' "$1"; }

same_bytes() { # description file-a file-b
    cmp -s "$2" "$3" || die "$1"
}

# Downloads <package>/<version>/<file> from the generic registry into $GITLAB_BODY.
registry_download() { # package version file
    local code
    code="$(gitlab_request GET "$(generic_upload_url "$1" "$2" "$3")")" || exit 1
    [[ "$code" == 200 ]] || die "GET $1/$2/$3: HTTP $code"
}

# The members of the tarballs, zips and packages of the release.
tar_member() { tar -xzOf "$1" "$2" 2>/dev/null || die "$1 has no $2"; }
zip_member() { unzip -p "$1" "$2" 2>/dev/null || die "$1 has no $2"; }

deb_member() { # deb path-below-root
    have ar || skip "ar is not installed: $1 not opened"
    local data decompress=()
    data="$(ar t "$1" | grep -E '^data\.tar(\.[a-z0-9]+)?$' | head -n 1)" || true
    [[ -n "$data" ]] || die "$1 has no data.tar member"
    case "$data" in
        data.tar) decompress=(cat) ;;
        data.tar.gz) decompress=(gzip -dc) ;;
        data.tar.xz) decompress=(xz -dc) ;;
        data.tar.zst) decompress=(zstd -dc) ;;
        *) die "$1: unknown data member $data" ;;
    esac
    have "${decompress[0]}" || skip "${decompress[0]} is not installed: $1 not opened"
    ar p "$1" "$data" | "${decompress[@]}" >"$WORK/data.tar" || die "could not read $data of $1"
    local path
    path="$(tar -tf "$WORK/data.tar" | grep -E "^(\./)?$2\$" | head -n 1)" || true
    [[ -n "$path" ]] || die "$1 has no $2"
    tar -xOf "$WORK/data.tar" "$path"
}

rpm_member() { # rpm path-below-root
    if have rpm2cpio && have cpio; then
        rpm2cpio "$1" | cpio -i --quiet --to-stdout "./$2" 2>/dev/null || die "$1 has no $2"
    elif have bsdtar; then
        bsdtar -xOf "$1" "./$2" 2>/dev/null || die "$1 has no $2"
    else
        skip "neither rpm2cpio with cpio nor bsdtar is installed: $1 not opened"
    fi
}
#endregion

#region verify checks
check_signatures() {
    local name release_key="$GW_ROOT/keys/release-signing.pub"
    for name in woven-bundle.json SHA256SUMS manifest.json manifest-github.json; do
        minisign -V -q -m "$RELEASE_DIR/$name" -x "$RELEASE_DIR/$name.minisig2" -p "$TEST_KEY_DIR/test.pub" ||
            die "$name.minisig2 does not verify with the dry-run test key"
        if minisign -V -q -m "$RELEASE_DIR/$name" -x "$RELEASE_DIR/$name.minisig2" -p "$release_key" 2>/dev/null; then
            die "$name.minisig2 verifies with the release key: the dry run signed with the real key"
        fi
    done
    [[ "$(key_id "$TEST_KEY_DIR/test.pub")" != "$(key_id "$release_key")" ]] || die "the test key has the release key ID"
    [[ -z "$(find "$RELEASE_DIR" -maxdepth 1 \( -name 'test.*' -o -name '*.key' \))" ]] || die "a key file is part of the release directory"
}

check_bundle_in_archives() {
    local component=server target top archive
    for target in "${GW_LINUX_TARGETS[@]}"; do
        archive="$RELEASE_DIR/$(artifact_file "$component" tarball "$target" "$VERSION_PKG")"
        top="gameweaver-$component-$VERSION_PKG-$target/share/woven-bundle"
        tar_member "$archive" "$top/woven-bundle.json" >"$WORK/a.json"
        tar_member "$archive" "$top/woven-bundle.json.minisig2" >"$WORK/a.sig"
        same_bytes "the bundle in $archive differs" "$WORK/a.json" "$RELEASE_DIR/woven-bundle.json"
        same_bytes "the bundle signature in $archive differs" "$WORK/a.sig" "$RELEASE_DIR/woven-bundle.json.minisig2"
    done
    for target in "${GW_WINDOWS_TARGETS[@]}"; do
        archive="$RELEASE_DIR/$(artifact_file "$component" zip "$target" "$VERSION_PKG")"
        zip_member "$archive" woven-bundle/woven-bundle.json >"$WORK/a.json"
        zip_member "$archive" woven-bundle/woven-bundle.json.minisig2 >"$WORK/a.sig"
        same_bytes "the bundle in $archive differs" "$WORK/a.json" "$RELEASE_DIR/woven-bundle.json"
        same_bytes "the bundle signature in $archive differs" "$WORK/a.sig" "$RELEASE_DIR/woven-bundle.json.minisig2"
    done
}

check_bundle_in_linux_packages() { # kind
    local target file root="usr/share/gameweaver/woven-bundle" member
    for target in "${GW_LINUX_TARGETS[@]}"; do
        file="$RELEASE_DIR/$(artifact_file server "$1" "$target" "$VERSION_PKG")"
        member="${1}_member"
        "$member" "$file" "$root/woven-bundle.json" >"$WORK/p.json"
        "$member" "$file" "$root/woven-bundle.json.minisig2" >"$WORK/p.sig"
        same_bytes "the bundle in $file differs" "$WORK/p.json" "$RELEASE_DIR/woven-bundle.json"
        same_bytes "the bundle signature in $file differs" "$WORK/p.sig" "$RELEASE_DIR/woven-bundle.json.minisig2"
    done
}

check_bundle_in_image() {
    have docker || skip "docker is not installed"
    local reference platform cid i
    reference="$(head -n 1 "$RELEASE_DIR/image-digest.txt" | tr -d '[:space:]')"
    [[ "$reference" == *@sha256:* ]] || die "image-digest.txt holds no image digest"
    for i in $(seq 1 60); do
        docker info >/dev/null 2>&1 && break
        [[ "$i" -lt 60 ]] || die "the docker daemon did not answer within 60 seconds"
        sleep 1
    done
    if [[ -n "${CI_REGISTRY_PASSWORD:-}" ]]; then
        printf '%s' "$CI_REGISTRY_PASSWORD" | docker login --username "$CI_REGISTRY_USER" --password-stdin "$CI_REGISTRY" >/dev/null ||
            die "docker login failed"
    fi
    for platform in linux/amd64 linux/arm64; do
        docker pull --quiet --platform "$platform" "$reference" >/dev/null || die "could not pull $reference for $platform"
        cid="$(docker create --platform "$platform" "$reference" /bin/true)" || die "could not create a container for $platform"
        docker cp "$cid:/usr/share/gameweaver/woven-bundle/woven-bundle.json" "$WORK/i.json" || die "$platform: no woven-bundle.json"
        docker cp "$cid:/usr/share/gameweaver/woven-bundle/woven-bundle.json.minisig2" "$WORK/i.sig" || die "$platform: no bundle signature"
        docker rm -f "$cid" >/dev/null
        same_bytes "the bundle in the $platform image differs" "$WORK/i.json" "$RELEASE_DIR/woven-bundle.json"
        same_bytes "the bundle signature in the $platform image differs" "$WORK/i.sig" "$RELEASE_DIR/woven-bundle.json.minisig2"
    done
}

# The server of an archive as built: only the dry-run pointer, and no address of a real release.
check_server_update_address() { # os(linux|windows) target archive
    local address
    address="$(default_manifest_url "$VERSION_PKG")" || exit 1
    if [[ "$1" == linux ]]; then
        tar_member "$3" "gameweaver-server-$VERSION_PKG-$2/bin/gw-server" >"$WORK/gw-server"
    else
        zip_member "$3" gw-server.exe >"$WORK/gw-server"
    fi
    check_server_addresses "$WORK/gw-server" "$address" ""
}

# Every stamped checker hash of one install script, the copy next to it and the registry asset.
check_script_stamps() { # os(linux|windows) component target archive
    local os="$1" component="$2" archive_target="$3" archive="$4" script target checker sha size stamped arch want
    if [[ "$os" == linux ]]; then
        script="$WORK/s.sh"
        tar_member "$archive" "gameweaver-$component-$VERSION_PKG-$archive_target/install.sh" >"$script"
        tar_member "$archive" "gameweaver-$component-$VERSION_PKG-$archive_target/gw-verify" >"$WORK/copy"
        [[ "$(stamp_sh "$script" package)" == "$DRYRUN_PACKAGE" ]] || die "install.sh in $archive is not stamped for $DRYRUN_PACKAGE"
        stamped="$(stamp_sh "$script" fallback)"
    else
        script="$WORK/s.ps1"
        zip_member "$archive" install.ps1 >"$script"
        zip_member "$archive" gw-verify.exe >"$WORK/copy"
        [[ "$(stamp_ps1 "$script" package)" == "$DRYRUN_PACKAGE" ]] || die "install.ps1 in $archive is not stamped for $DRYRUN_PACKAGE"
        stamped="$(stamp_ps1 "$script" fallback)"
    fi
    [[ -z "$stamped" ]] || die "the install script in $archive falls back to $stamped; a dry run has no fallback"
    for target in "${GW_LINUX_TARGETS[@]}" "${GW_WINDOWS_TARGETS[@]}"; do
        [[ ( "$os" == linux && "$target" == *-linux-* ) || ( "$os" == windows && "$target" == *-windows-* ) ]] || continue
        checker="$RELEASE_DIR/$(artifact_file gw-verify verifier "$target" "$VERSION_PKG")"
        sha="$(sha256_of "$checker")" size="$(size_of "$checker")"
        if [[ "$os" == linux ]]; then
            arch="$(short_arch "$target")"
            stamped="$(stamp_sh "$script" "verifier-$arch-sha"):$(stamp_sh "$script" "verifier-$arch-size")"
        else
            stamped="$(stamp_ps1 "$script" "verifier-$target")"
        fi
        [[ "$stamped" == "$sha:$size" ]] || die "$archive stamps '$stamped' for $target, the bundled checker is $sha:$size"
        if [[ "$target" == "$archive_target" ]]; then
            want="$(sha256_of "$WORK/copy")"
            [[ "$want" == "$sha" ]] || die "the checker next to the script in $archive is not the bundled checker"
        fi
    done
}

check_checker_assets() { # target
    local checker name
    name="$(artifact_file gw-verify verifier "$1" "$VERSION_PKG")"
    checker="$RELEASE_DIR/$name"
    registry_download "$DRYRUN_PACKAGE" "$VERSION_PKG" "$name"
    [[ "$(sha256_of "$GITLAB_BODY")" == "$(sha256_of "$checker")" ]] ||
        die "the uploaded $DRYRUN_PACKAGE/$VERSION_PKG/$name is not the bundled checker"
}

check_checker_keys() {
    local checker output current next
    checker="$RELEASE_DIR/$(artifact_file gw-verify verifier x86_64-unknown-linux-musl "$VERSION_PKG")"
    current="$(key_id "$GW_ROOT/keys/release-signing.pub")"
    next="$(key_id "$GW_ROOT/keys/release-signing-next.pub")"
    [[ -n "$current" && -n "$next" && "$current" != "$next" ]] || die "keys/release-signing*.pub do not hold two different key IDs"
    install -m 0755 "$checker" "$WORK/gw-verify"
    output="$("$WORK/gw-verify" keys)" || die "gw-verify keys failed"
    grep -qx "current $current" <<<"$output" || die "the checker does not embed the current release key $current"
    grep -qx "next $next" <<<"$output" || die "the checker does not embed the next release key $next"
    log_info "gw-verify keys: $(tr '\n' ' ' <<<"$output")"
}

check_job_order() {
    local code
    code="$(gitlab_request GET "$(gitlab_project_url)/pipelines/${CI_PIPELINE_ID:?}/jobs?per_page=1")" || exit 1
    [[ "$code" == 200 ]] || skip "the job token cannot read the pipeline jobs (HTTP $code); compare job times on the pipeline page"
    gitlab_get_all "$(gitlab_project_url)/pipelines/$CI_PIPELINE_ID/jobs" "$WORK/jobs.json"
    local errors
    # shellcheck disable=SC2016 # JavaScript
    errors="$(json_query "$WORK/jobs.json" '(() => {
        const out = [];
        const jobs = (n) => d.filter((j) => j.name === n || j.name.startsWith(n + ": ["));
        const t = (s) => (s ? Date.parse(s) : NaN);
        const need = (n) => { const l = jobs(n); if (!l.length) out.push(n + " did not run"); return l; };
        const after = (later, earlier, what) => {
            for (const a of later) for (const b of earlier) {
                if (!(t(a.started_at) >= t(b.finished_at))) out.push(a.name + " started before " + b.name + " finished (" + what + ")");
            }
        };
        const wave1 = ["package:woven-linux", "package:woven-windows-zip", "package:nsis-woven"].flatMap(need);
        const bundle = need("package:woven-bundle");
        const signBundle = need("dryrun:sign-woven-bundle");
        const server = ["package:server-linux", "package:server-windows-zip", "package:nsis-server", "package:docker"].flatMap(need);
        const assemble = need("release:assemble");
        const sign = need("dryrun:sign");
        after(bundle, wave1, "the bundle needs every Woven package");
        after(signBundle, bundle, "the bundle is signed after it is built");
        after(server, signBundle, "no server package before the bundle signature");
        after(assemble, server, "the release is assembled from every package");
        after(sign, assemble, "SHA256SUMS is signed after assembly");
        return out;
    })()')" || die "could not evaluate the job order"
    [[ -z "$errors" ]] || die "$errors"
}

# The parts of the publish log before and after publish-github.sh started.
gitlab_log() { awk -v start="$GITHUB_LOG_START" 'index($0, start) { exit } { print }' "$PUBLISH_LOG"; }
github_log() { awk -v start="$GITHUB_LOG_START" 'index($0, start) { on = 1 } on' "$PUBLISH_LOG"; }

check_publish_log() {
    local log="$WORK/gitlab.log" prefix expected links url name
    [[ -s "$PUBLISH_LOG" ]] || die "no $PUBLISH_LOG from dryrun:publish"
    gitlab_log >"$log"
    prefix="$(registry_base)/$DRYRUN_PACKAGE/$VERSION_PKG/"
    grep -qF "[dry-run] git tag -a v$VERSION_PKG " "$log" || die "the log has no print-only tag v$VERSION_PKG"
    grep -qF "[dry-run] git push " "$log" || die "the log has no print-only tag push"
    grep -Eq "\[dry-run\] POST .*/projects/[0-9]+/releases\$" "$log" || die "the log has no print-only release creation"
    grep -Eq "\"tag_name\": *\"v$VERSION_PKG\"" "$log" || die "the release body does not name the tag v$VERSION_PKG"
    ! grep -qF "/packages/generic/gameweaver/" "$PUBLISH_LOG" || die "the log mentions the real gameweaver package"
    ! grep -qF "/packages/generic/gameweaver-latest/" "$PUBLISH_LOG" || die "the log mentions the real latest pointer"
    links="$(grep -c '\[dry-run\] POST .*/releases/v[^/]*/assets/links$' "$log")" || true
    expected=$(($(release_files "$RELEASE_DIR" | wc -l) + 1 + 1))
    [[ "$links" == "$expected" ]] || die "$links release links are printed, expected $expected (every release file, CHANGELOG.md and the image)"
    while IFS= read -r url; do
        [[ "$url" == "$prefix"* || "$url" == */container_registry ]] || die "a release link points at $url"
    done < <(grep -o '"url": *"[^"]*"' "$log" | sed 's/^"url": *"//; s/"$//')
    while IFS= read -r name; do
        grep -qF "\"$prefix$name\"" "$log" || die "the release has no link for $name"
    done < <(release_files "$RELEASE_DIR"; printf 'CHANGELOG.md\n')
    log_info "release v$VERSION_PKG: $links links under $prefix"
}

# The plan of copy-image-github.sh: exactly the two tags, from the reference of this dry run.
check_image_plan() {
    local image source expected planned
    [[ -s "$PUBLISH_LOG" ]] || die "no $PUBLISH_LOG from dryrun:publish"
    image="$(github_image)" || exit 1
    source="$(<"$RELEASE_DIR/image-digest.txt")"
    [[ "$source" =~ ^[^[:space:]]+/server@sha256:[0-9a-f]{64}$ ]] || die "image-digest.txt holds no image digest"
    expected="[dry-run] docker buildx imagetools create --tag $image:$VERSION_PKG $source
[dry-run] docker buildx imagetools create --tag $image:latest-v${VERSION_PKG%%.*} $source (unless it holds a newer version)"
    planned="$(gitlab_log | grep -F '[dry-run] docker ' || true)"
    [[ "$planned" == "$expected" ]] || die "the planned image copy is '${planned:-missing}', expected '$expected'"
    log_info "GHCR: $image:$VERSION_PKG and latest-v${VERSION_PKG%%.*}"
}

# The plan of publish-github.sh: the refs, a draft, every file, and only then the release.
check_github_log() {
    local log="$WORK/github.log" api="https://api.github.com/repos/${GW_GITHUB_REPOSITORY:-}" uploads create publish names name
    uploads="https://uploads.github.com/repos/${GW_GITHUB_REPOSITORY:-}/releases/1/assets?name="
    [[ -s "$PUBLISH_LOG" ]] || die "no $PUBLISH_LOG from dryrun:publish"
    github_log >"$log"
    [[ -s "$log" ]] || die "publish-github.sh did not run"
    grep -Eq "^\[dry-run\] git push https://github\.com/[^ ]+ [0-9a-f]{40}:refs/heads/main\$" "$log" || die "the log has no print-only push of main to GitHub"
    grep -Eq "^\[dry-run\] git push https://github\.com/[^ ]+ refs/tags/v$VERSION_PKG \(not created yet\)\$" "$log" || die "the log has no print-only push of v$VERSION_PKG to GitHub"
    create="$(line_of "[dry-run] POST $api/releases" "$log")"
    publish="$(line_of "[dry-run] PATCH $api/releases/1" "$log")"
    [[ -n "$create" && -n "$publish" ]] || die "the log does not create one draft on GitHub and publish it once"
    sed -n "$create,${publish}p" "$log" >"$WORK/draft.log"
    sed -n "$publish,\$p" "$log" >"$WORK/public.log"
    grep -q '"draft": true' "$WORK/draft.log" || die "the release on GitHub is not created as a draft"
    grep -q '"draft": false' "$WORK/public.log" || die "the draft on GitHub is not published"
    names="$(release_files "$RELEASE_DIR"; printf 'CHANGELOG.md\n')"
    while IFS= read -r name; do
        grep -qF "[dry-run] POST $uploads$name (" "$WORK/draft.log" || die "$name is not uploaded to GitHub between the draft and its publication"
    done <<<"$names"
    [[ "$(grep -cF "[dry-run] POST $uploads" "$log")" == "$(wc -l <<<"$names" | tr -d ' ')" ]] || die "the log uploads a file to GitHub twice, or one that is not part of the release"
    log_info "GitHub: $(wc -l <<<"$names" | tr -d ' ') files, published last"
}

# The number of the only line that is exactly <text>, or nothing.
line_of() { # text file
    awk -v text="$1" '$0 == text { n++; line = NR } END { if (n == 1) print line }' "$2"
}

# The uploaded package matches dist/release file for file; the pointer holds the manifest.
check_uploads() {
    local code ids id name sha
    gitlab_get_all "$(gitlab_project_url)/packages?package_type=generic&package_name=$DRYRUN_PACKAGE&package_version=$VERSION_PKG" "$WORK/packages.json"
    ids="$(json_query "$WORK/packages.json" 'd.filter((p) => p.name === a[0] && p.version === a[1]).map((p) => p.id)' "$DRYRUN_PACKAGE" "$VERSION_PKG")"
    [[ "$(wc -l <<<"$ids" | tr -d ' ')" == 1 && "$ids" =~ ^[0-9]+$ ]] || die "expected one $DRYRUN_PACKAGE/$VERSION_PKG package, found: ${ids:-none}"
    id="$ids"
    gitlab_get_all "$(gitlab_project_url)/packages/$id/package_files" "$WORK/package-files.json"
    json_query "$WORK/package-files.json" 'd.filter((f) => f.status !== "pending_destruction").map((f) => f.file_name + " " + f.file_sha256)' | LC_ALL=C sort -u >"$WORK/uploaded"
    while IFS= read -r name; do
        sha="$(sha256_of "$RELEASE_DIR/$name")"
        grep -qxF "$name $sha" "$WORK/uploaded" || die "$name is not uploaded with SHA-256 $sha"
    done < <(release_files "$RELEASE_DIR")
    grep -qxF "CHANGELOG.md $(sha256_of CHANGELOG.md)" "$WORK/uploaded" || die "CHANGELOG.md is not uploaded"
    for name in manifest.json manifest.json.minisig2; do
        registry_download "${DRYRUN_PACKAGE}-latest" stable "$name"
        same_bytes "the dry-run pointer $name differs from the release" "$GITLAB_BODY" "$RELEASE_DIR/$name"
    done
    code="$(minisign -V -q -m "$RELEASE_DIR/manifest.json" -x "$RELEASE_DIR/manifest.json.minisig2" -p "$TEST_KEY_DIR/test.pub" 2>&1)" ||
        die "the pointer signature does not verify with the test key: $code"
}

# Nothing outside gameweaver-dryrun: no package, tag or release for the version.
check_isolation() {
    local code count denied=0
    code="$(gitlab_request GET "$(gitlab_project_url)/packages?package_type=generic&package_name=gameweaver&package_version=$VERSION_PKG&per_page=100")" || exit 1
    [[ "$code" == 200 ]] || die "GET the gameweaver packages: HTTP $code"
    count="$(json_query "$GITLAB_BODY" 'd.filter((p) => p.name === "gameweaver" && p.version === a[0]).length' "$VERSION_PKG")"
    [[ "$count" == 0 ]] || die "the real package gameweaver/$VERSION_PKG exists"
    code="$(gitlab_request GET "$(gitlab_project_url)/repository/tags/v$VERSION_PKG")" || exit 1
    case "$code" in
        404) ;;
        401 | 403) denied=1 ;;
        *) die "the tag v$VERSION_PKG exists or the lookup failed (HTTP $code)" ;;
    esac
    code="$(gitlab_request GET "$(gitlab_project_url)/releases/v$VERSION_PKG")" || exit 1
    case "$code" in
        404) ;;
        401 | 403) denied=1 ;;
        *) die "the release v$VERSION_PKG exists or the lookup failed (HTTP $code)" ;;
    esac
    [[ "$denied" == 0 ]] || skip "the job token cannot read tags or releases; the package check passed, confirm no v$VERSION_PKG tag or release on the project pages"
}

report_sizes() {
    local file
    log_info "sizes for docs/dev/release-dry-run.md (bytes):"
    {
        printf '  Woven bundle: %s (woven-bundle.json %s)\n' \
            "$(manifest_entries "$RELEASE_DIR/woven-bundle.json" | awk -v s="$(size_of "$RELEASE_DIR/woven-bundle.json")" '{ t += $4 } END { print t + s }')" \
            "$(size_of "$RELEASE_DIR/woven-bundle.json")"
        for file in "$RELEASE_DIR"/gameweaver-server-* "$RELEASE_DIR"/gameweaver-woven-*; do
            if [[ -f "$file" ]]; then printf '  %12s  %s\n' "$(size_of "$file")" "${file##*/}"; fi
        done
    } | tee -a "$REPORT"
}
#endregion

cmd_verify() {
    cmd_guard
    cd "$GW_ROOT" || exit 1
    require_cmd tar
    require_cmd unzip
    require_cmd minisign
    VERSION_PKG="$(package_version)"
    [[ -d "$RELEASE_DIR" ]] || die "no $RELEASE_DIR from release:assemble"
    WORK="$(mktemp -d)"
    trap 'gitlab_cleanup; rm -rf "${WORK:-}"' EXIT
    export WORK
    gitlab_init 0
    : >"$REPORT"
    log_info "dry run $VERSION_PKG, package $DRYRUN_PACKAGE"

    check "signatures verify with the test key and not with the release key" check_signatures
    check "the signed woven-bundle.json is in every server tarball and zip" check_bundle_in_archives
    check "the signed woven-bundle.json is in the server deb packages" check_bundle_in_linux_packages deb
    check "the signed woven-bundle.json is in the server rpm packages" check_bundle_in_linux_packages rpm
    check "the signed woven-bundle.json is in both server image platforms" check_bundle_in_image
    local component target
    for component in woven server; do
        for target in "${GW_LINUX_TARGETS[@]}"; do
            check "checker stamps in $component $target tarball" check_script_stamps linux "$component" "$target" \
                "$RELEASE_DIR/$(artifact_file "$component" tarball "$target" "$VERSION_PKG")"
        done
        for target in "${GW_WINDOWS_TARGETS[@]}"; do
            check "checker stamps in $component $target zip" check_script_stamps windows "$component" "$target" \
                "$RELEASE_DIR/$(artifact_file "$component" zip "$target" "$VERSION_PKG")"
        done
    done
    for target in "${GW_LINUX_TARGETS[@]}"; do
        check "the server in the $target tarball checks only the dry-run pointer" check_server_update_address linux "$target" \
            "$RELEASE_DIR/$(artifact_file server tarball "$target" "$VERSION_PKG")"
    done
    for target in "${GW_WINDOWS_TARGETS[@]}"; do
        check "the server in the $target zip checks only the dry-run pointer" check_server_update_address windows "$target" \
            "$RELEASE_DIR/$(artifact_file server zip "$target" "$VERSION_PKG")"
    done
    for target in "${GW_LINUX_TARGETS[@]}" "${GW_WINDOWS_TARGETS[@]}"; do
        check "the uploaded $DRYRUN_PACKAGE checker for $target is the bundled checker" check_checker_assets "$target"
    done
    check "the x86_64 checker prints the current and next release key IDs" check_checker_keys
    check "jobs ran in order: bundle signed before any server package" check_job_order
    check "print-only tag, release and links match the release files" check_publish_log
    check "print-only image copy to GHCR names the image of this release" check_image_plan
    check "print-only GitHub release is published after every release file" check_github_log
    check "uploads and the dry-run pointer match the release" check_uploads
    check "no gameweaver package, tag or release exists for the version" check_isolation
    report_sizes

    PASSED="$(grep -c '^PASS' "$REPORT" || true)"
    FAILED="$(grep -c '^FAIL' "$REPORT" || true)"
    SKIPPED="$(grep -c '^SKIP' "$REPORT" || true)"
    log_info "NSIS setups are not opened here: their bundle copy is covered by the packaging fixture tests and the owner's install test"
    [[ "$FAILED" == 0 ]] || die "dry run verification: $PASSED passed, $FAILED failed, $SKIPPED skipped (see $REPORT)"
    log_ok "dry run verification: $PASSED passed, $SKIPPED skipped"
}

main() {
    [[ $# -ge 1 ]] || usage
    local command="$1"
    shift
    case "$command" in
        guard) cmd_guard "$@" ;;
        publish) [[ $# -eq 0 ]] || usage; cmd_publish ;;
        verify) [[ $# -eq 0 ]] || usage; cmd_verify ;;
        *) usage ;;
    esac
}

main "$@"
