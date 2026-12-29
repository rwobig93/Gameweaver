#!/usr/bin/env bash
# Tests of the rescan mode of scripts/ci/container-scan.sh with a stub wget (registry) and a stub
# trivy. No network.
#
# Usage: scripts/ci/tests/container-scan.sh
# Exit: 0 all passed; 1 a check failed.
# shellcheck source=../../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../../lib/common.sh"

readonly SCAN="$GW_ROOT/scripts/ci/container-scan.sh"

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf "$WORK"' EXIT
mkdir "$WORK/bin"

# The stub registry. STUB_TOKEN_FAILS and STUB_TAGS_FAILS are how many leading requests fail,
# STUB_TAGS_STATUS the status of those tag listing failures, STUB_TAGS the tags array.
cat >"$WORK/bin/wget" <<'EOF'
#!/bin/sh
for url; do :; done
case "$url" in
    */jwt/auth*) kind=token fails="$STUB_TOKEN_FAILS" status="500 Internal Server Error" ;;
    *) kind=tags fails="$STUB_TAGS_FAILS" status="$STUB_TAGS_STATUS" ;;
esac
echo "$url" >>"$STUB_DIR/$kind"
if [ "$(wc -l <"$STUB_DIR/$kind")" -le "$fails" ]; then
    echo "wget: server returned error: HTTP/1.1 $status" >&2
    exit 1
fi
if [ "$kind" = token ]; then
    printf '{"token":"stub","expires_in":300}'
else
    printf '{"name":"group/project/server","tags":%s}' "$STUB_TAGS"
fi
EOF
cat >"$WORK/bin/trivy" <<'EOF'
#!/bin/sh
for reference; do :; done
echo "$reference" >>"$STUB_DIR/trivy"
EOF
chmod +x "$WORK/bin/wget" "$WORK/bin/trivy"

PASSED=0
FAILED=0
pass() { PASSED=$((PASSED + 1)); }
fail() {
    FAILED=$((FAILED + 1))
    log_error "$1"
}

# rescan <token failures> <tag listing failures> <tag listing status> <tags array>
rescan() {
    rm -f "$WORK/token" "$WORK/tags" "$WORK/trivy"
    touch "$WORK/token" "$WORK/tags" "$WORK/trivy"
    OUTPUT="$(env -u GW_IMAGE -u GW_SCAN_PLATFORMS -u CI_REGISTRY_PASSWORD \
        PATH="$WORK/bin:$PATH" STUB_DIR="$WORK" STUB_TOKEN_FAILS="$1" STUB_TAGS_FAILS="$2" \
        STUB_TAGS_STATUS="$3" STUB_TAGS="$4" GW_SCAN_RETRY_PAUSE=0 \
        CI_REGISTRY=registry.example CI_REGISTRY_IMAGE=registry.example/group/project \
        CI_SERVER_URL=https://gitlab.example CI_JOB_TOKEN="job-$RANDOM" \
        sh "$SCAN" rescan 2>&1)" && RESULT=0 || RESULT=$?
}

# expect <case> <exit code> <token requests> <tag listings> <trivy runs> <text in the output>
expect() {
    local got
    got="$RESULT $(($(wc -l <"$WORK/token"))) $(($(wc -l <"$WORK/tags"))) $(($(wc -l <"$WORK/trivy")))"
    if [[ "$got" == "$2 $3 $4 $5" ]] && grep -qF -- "$6" <<<"$OUTPUT"; then
        pass
    else
        fail "$1: wanted '$2 $3 $4 $5' and '$6', got '$got' and: $OUTPUT"
    fi
}

readonly TAGS='["1.2.0","develop","latest","latest-v1"]'
readonly UNAVAILABLE="503 Service Unavailable"

# Three trivy runs (two reports and the gate) for each of two tags on two platforms
rescan 0 0 "$UNAVAILABLE" "$TAGS"
expect "both tags are scanned" 0 1 1 12 "rescan scan finished"
rescan 1 1 "$UNAVAILABLE" "$TAGS"
expect "a failed request is tried again" 0 2 2 12 "rescan scan finished"
rescan 3 0 "$UNAVAILABLE" "$TAGS"
expect "no registry token" 1 3 0 0 "could not get a registry token"
rescan 0 3 "$UNAVAILABLE" "$TAGS"
expect "a failed tag listing" 1 1 3 0 "could not list the tags"
rescan 0 0 "$UNAVAILABLE" '[]'
expect "an empty tag list" 1 1 1 0 "nothing was scanned"
rescan 0 0 "$UNAVAILABLE" 'null'
expect "a null tag list" 1 1 1 0 "nothing was scanned"
rescan 0 0 "$UNAVAILABLE" '["1.2.0","latest"]'
expect "no tag to scan" 1 1 1 0 "nothing was scanned"
rescan 0 1 "404 Not Found" "$TAGS"
expect "no repository" 0 1 1 0 "no image was pushed yet"

log_info "$PASSED passed, $FAILED failed"
((FAILED == 0)) || die "container-scan.sh tests failed"
log_ok "container-scan.sh tests passed"
