#!/usr/bin/env bash
# Keeps the digest-pinned images of the release jobs in sync and checks that release jobs use
# nothing else.
#
# Usage: scripts/ci/pin-images.sh check
#        scripts/ci/pin-images.sh update [--dry-run] [NAME=REF ...]
#   check    offline: every entry of ci/image-pins.env is name[:tag]@sha256:<64 hex>, the pin block in
#            .gitlab-ci.yml and the FROM line of the server Dockerfile equal the env file, and
#            .gitlab/ci/package.yml and release.yml reference images only through the pinned variables
#            or an @sha256: literal (a job that extends .linux must set its own image)
#   update   resolves the current digest of each entry's name:tag and rewrites the env file, the pin
#            block in .gitlab-ci.yml and the Dockerfile FROM line. NAME=REF moves one entry to a
#            new name:tag (for example PIPELINE_IMAGE_DIGEST=registry.example/pipeline-web:1.5.0).
#            --dry-run prints the entries and rewrites nothing. Needs `docker buildx` (no image is
#            pulled) or skopeo.
#
# ci/image-pins.env is the source. GitLab needs the values as YAML variables because `image:` is
# resolved before any job script runs, so a dotenv file cannot feed it; the YAML pin block between
# the image-pins markers in .gitlab-ci.yml is generated from the env file and the root file wins
# over any included file.
# Exit: 0 ok; 1 a mismatch, a rejected argument or a failed lookup.
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

readonly ENV_FILE="$GW_ROOT/ci/image-pins.env"
readonly ROOT_CI="$GW_ROOT/.gitlab-ci.yml"
readonly DOCKERFILE="$GW_ROOT/packaging/docker/Dockerfile.server"
readonly BEGIN_MARK="# image-pins:begin"
readonly END_MARK="# image-pins:end"
# Entries in file order; every entry but DISTROLESS_IMAGE is written to the root variables.
readonly NAMES=(PIPELINE_IMAGE_DIGEST DIND_IMAGE TRIVY_IMAGE DISTROLESS_IMAGE FUZZ_IMAGE PLAYWRIGHT_IMAGE)
readonly YAML_NAMES=(PIPELINE_IMAGE_DIGEST DIND_IMAGE TRIVY_IMAGE FUZZ_IMAGE PLAYWRIGHT_IMAGE)
readonly PINNED_REF='^[a-z0-9][a-z0-9./_-]*(:[A-Za-z0-9._-]+)?@sha256:[0-9a-f]{64}$'
readonly UNPINNED_REF='^[a-z0-9][a-z0-9./_-]*(:[A-Za-z0-9._-]+)?$'

declare -A PINS=()

usage() { die "usage: scripts/ci/pin-images.sh check | update [--dry-run] [NAME=REF ...]"; }

is_name() { # name
    local n
    for n in "${NAMES[@]}"; do [[ "$n" == "$1" ]] && return 0; done
    return 1
}

load_pins() {
    [[ -f "$ENV_FILE" ]] || die "missing $ENV_FILE"
    local line name value
    while IFS= read -r line || [[ -n "$line" ]]; do
        [[ -z "$line" || "$line" == \#* ]] && continue
        name="${line%%=*}"
        value="${line#*=}"
        is_name "$name" || die "unknown entry in ci/image-pins.env: $name"
        PINS[$name]="$value"
    done <"$ENV_FILE"
    for name in "${NAMES[@]}"; do
        [[ -n "${PINS[$name]:-}" ]] || die "ci/image-pins.env has no $name"
    done
}

yaml_block() { # prints the generated variables block
    local name
    printf '  %s (generated from ci/image-pins.env by scripts/ci/pin-images.sh)\n' "$BEGIN_MARK"
    for name in "${YAML_NAMES[@]}"; do printf '  %s: %s\n' "$name" "${PINS[$name]}"; done
    printf '  %s\n' "$END_MARK"
}

dockerfile_from() { sed -n 's/^FROM \([^ ]*\).*/\1/p' "$DOCKERFILE" | head -n 1; }

# Prints the block between the markers of a file, markers included.
current_block() { sed -n "/^  $BEGIN_MARK/,/^  $END_MARK\$/p" "$ROOT_CI"; }

# Scans the release-producing CI files for images that are not pinned. A job block is a
# top-level key and every line below it.
unpinned_images() { # file
    awk -v file="$1" '
        function bad(line, value) { printf "%s:%d: image not pinned: %s\n", file, line, value; found = 1 }
        function allowed(v) {
            return v ~ /^\$(PIPELINE_IMAGE_DIGEST|DIND_IMAGE|TRIVY_IMAGE|CYCLONEDX_CLI_IMAGE)$/ || v ~ /@sha256:[0-9a-f]{64}$/
        }
        function flush() {
            if (job != "" && job != "release:test-scripts" && direct_linux && !has_image) {
                printf "%s:%d: job %s extends .linux without its own pinned image\n", file, job_line, job; found = 1
            }
        }
        /^[^ #]/ { flush(); job = $0; sub(/:[ ]*$/, "", job); job_line = NR; direct_linux = 0; has_image = 0; next_name = 0 }
        /^  extends:.*[[ ,]\.linux[],]/ || /^  extends: \.linux[ ]*$/ { direct_linux = 1 }
        /^  image:[ ]*$/ { has_image = 1; next_name = 1; next }
        /^  image: / { has_image = 1; v = $0; sub(/^  image: */, "", v); sub(/ *#.*/, "", v); if (!allowed(v)) bad(NR, v); next }
        next_name && /^    name: / { v = $0; sub(/^    name: */, "", v); if (!allowed(v)) bad(NR, v); next_name = 0; next }
        /^    - name: / { v = $0; sub(/^    - name: */, "", v); if (!allowed(v)) bad(NR, v) }
        END { flush(); exit found }
    '
}

cmd_check() {
    load_pins
    local name failed=0 block expected from
    for name in "${NAMES[@]}"; do
        if [[ ! "${PINS[$name]}" =~ $PINNED_REF ]]; then
            log_error "$name is not name[:tag]@sha256:<digest>: ${PINS[$name]}"
            failed=1
        fi
    done
    block="$(current_block)"
    expected="$(yaml_block)"
    if [[ "$block" != "$expected" ]]; then
        log_error ".gitlab-ci.yml pin block differs from ci/image-pins.env; run scripts/ci/pin-images.sh update"
        failed=1
    fi
    from="$(dockerfile_from)"
    if [[ "$from" != "${PINS[DISTROLESS_IMAGE]}" ]]; then
        log_error "packaging/docker/Dockerfile.server FROM differs from DISTROLESS_IMAGE; run scripts/ci/pin-images.sh update"
        failed=1
    fi
    local file
    for file in "$GW_ROOT/.gitlab/ci/package.yml" "$GW_ROOT/.gitlab/ci/release.yml"; do
        [[ -f "$file" ]] || continue
        unpinned_images "${file#"$GW_ROOT"/}" <"$file" >&2 || failed=1
    done
    [[ "$failed" -eq 0 ]] || die "image pins are not consistent"
    log_ok "image pins are consistent (${#NAMES[@]} entries)"
}

resolve_digest() { # reference (name[:tag])
    local digest=""
    if command -v docker >/dev/null 2>&1 && docker buildx version >/dev/null 2>&1; then
        digest="$(docker buildx imagetools inspect "$1" --format '{{.Manifest.Digest}}' 2>/dev/null)" || digest=""
    elif command -v skopeo >/dev/null 2>&1; then
        digest="$(skopeo inspect --raw "docker://$1" 2>/dev/null | sha256sum | sed 's/^/sha256:/; s/ .*//')" || digest=""
    else
        die "need docker buildx or skopeo to resolve digests"
    fi
    [[ "$digest" =~ ^sha256:[0-9a-f]{64}$ ]] || die "could not resolve a digest for $1"
    printf '%s' "$digest"
}

write_env() {
    local tmp name
    tmp="$(mktemp)"
    for name in "${NAMES[@]}"; do printf '%s=%s\n' "$name" "${PINS[$name]}" >>"$tmp"; done
    cat "$tmp" >"$ENV_FILE"
    rm -f "$tmp"
}

write_root_block() {
    if ! grep -q "^  $BEGIN_MARK" "$ROOT_CI" || ! grep -q "^  $END_MARK\$" "$ROOT_CI"; then
        die ".gitlab-ci.yml has no image-pins markers"
    fi
    local tmp block
    tmp="$(mktemp)"
    block="$(yaml_block)"
    awk -v begin="  $BEGIN_MARK" -v end="  $END_MARK" -v block="$block" '
        index($0, begin) == 1 { print block; skipping = 1; next }
        skipping { if ($0 == end) skipping = 0; next }
        { print }
    ' "$ROOT_CI" >"$tmp"
    cat "$tmp" >"$ROOT_CI"
    rm -f "$tmp"
}

write_dockerfile() {
    local tmp
    tmp="$(mktemp)"
    awk -v ref="${PINS[DISTROLESS_IMAGE]}" '!done && /^FROM / { print "FROM " ref; done = 1; next } { print }' "$DOCKERFILE" >"$tmp"
    cat "$tmp" >"$DOCKERFILE"
    rm -f "$tmp"
}

cmd_update() {
    local dry=0 arg name ref
    local -A moves=()
    for arg in "$@"; do
        if [[ "$arg" == --dry-run ]]; then
            dry=1
        elif [[ "$arg" =~ ^([A-Z_]+)=(.+)$ ]]; then
            name="${BASH_REMATCH[1]}"
            ref="${BASH_REMATCH[2]}"
            is_name "$name" || die "unknown entry: $name"
            [[ "$ref" =~ $UNPINNED_REF ]] || die "$name: give name[:tag] without a digest"
            moves[$name]="$ref"
        else
            usage
        fi
    done
    load_pins
    local current digest
    for name in "${NAMES[@]}"; do
        ref="${moves[$name]:-${PINS[$name]%@*}}"
        digest="$(resolve_digest "$ref")"
        current="${PINS[$name]}"
        PINS[$name]="$ref@$digest"
        if [[ "${PINS[$name]}" == "$current" ]]; then
            log_info "$name unchanged: ${PINS[$name]}"
        else
            log_info "$name: $current -> ${PINS[$name]}"
        fi
    done
    if [[ "$dry" -eq 1 ]]; then
        log_skip "dry run: nothing written"
        return 0
    fi
    write_env
    write_root_block
    write_dockerfile
    cmd_check
}

main() {
    [[ $# -ge 1 ]] || usage
    local cmd="$1"
    shift
    case "$cmd" in
        check) [[ $# -eq 0 ]] || usage; cmd_check ;;
        update) cmd_update "$@" ;;
        *) usage ;;
    esac
}

main "$@"
