#!/bin/sh
# Gameweaver installer for Linux (systemd).
#
#   sudo sh install.sh server|woven [options]
#
# Sources, in the order they apply:
#   --server URL --ca-sha256 HEX   Woven only: download from the server's bundle after pinning its CA
#   --from-file FILE               a tarball (or, with --bundle-manifest, any file of the bundle)
#   (nothing)                      run from an unpacked tarball: install the directory this script is in
#   --version X                    download release X and verify SHA256SUMS
#   (no source and no tarball dir) download this script's own release
#
# --enroll URL --ca-sha256 HEX    Woven only: after the install, enroll with that server; with any
#                                source but --server. The CA is pinned before anything is downloaded
#
# Release files come from the stamped download address. When it gives no usable answer (no
# connection, a timeout, a broken transfer or an HTTP error), all of them are fetched again from
# the stamped fallback address. A failed check (certificate, signature, hash, size, redirect)
# stops the install instead.
#
# Options:
#   --bundle-manifest FILE   woven-bundle.json signed next to it (.minisig2); offline checks of --from-file
#   --helper-file FILE       update helper package of the same bundle (deb and rpm with --from-file)
#   --kind tarball|deb|rpm   Woven server mode only; default tarball
#   --verifier PATH          signature checker; used only when its SHA-256 equals the stamped value
#   --minisign PATH          minisign 2.0 or newer, used when no pinned checker is available
#   --registry-base URL      download base (https); defaults to the stamped one. A base ending in
#                            /releases/download is read as GitHub releases, any other as a
#                            generic package registry. It is then the only source
#   --no-enroll              server mode: install but do not enroll
#   --uninstall [--purge]    run uninstall.sh from next to this script
#   --yes                    do not ask for confirmation
#
# The enrollment token comes from GW_ENROLL_TOKEN or a hidden prompt, never an argument.
# Everything below the stamped lines is the same in every release; the stamp (version, download
# addresses, release public keys, checker hashes) is written by scripts/ci/package-tarball.sh.
set -eu
# Tracing would print the token and every variable; refuse it.
case $- in *x*) set +x ;; esac
umask 022
# Taken out of the environment before the first child process; an inherited TOKEN would stay exported.
unset TOKEN
TOKEN=${GW_ENROLL_TOKEN:-}
unset GW_ENROLL_TOKEN

# stamp begin
GW_STAMP_VERSION='@GW_VERSION@' # stamp:version
GW_STAMP_PACKAGE='@GW_PACKAGE@' # stamp:package
GW_STAMP_REGISTRY='@GW_REGISTRY_BASE@' # stamp:registry
GW_STAMP_FALLBACK='@GW_FALLBACK_BASE@' # stamp:fallback
GW_STAMP_KEY_CURRENT='@GW_KEY_CURRENT@' # stamp:key-current
GW_STAMP_KEY_NEXT='@GW_KEY_NEXT@' # stamp:key-next
GW_STAMP_VERIFIER_X86_64_SHA='@GW_VERIFIER_X86_64_SHA@' # stamp:verifier-x86_64-sha
GW_STAMP_VERIFIER_X86_64_SIZE='@GW_VERIFIER_X86_64_SIZE@' # stamp:verifier-x86_64-size
GW_STAMP_VERIFIER_AARCH64_SHA='@GW_VERIFIER_AARCH64_SHA@' # stamp:verifier-aarch64-sha
GW_STAMP_VERIFIER_AARCH64_SIZE='@GW_VERIFIER_AARCH64_SIZE@' # stamp:verifier-aarch64-size
# stamp end

# GW_INSTALL_ROOT puts every path under a prefix and skips accounts, ownership and systemd, so the
# layout can be tested without root. A real install leaves it unset.
P=${GW_INSTALL_ROOT:-}
OPT=$P/opt/gameweaver
ETC_SERVER=$P/etc/gameweaver
ETC_WOVEN=$P/etc/gameweaver-woven
UNIT_DIR=$P/etc/systemd/system
RULES_DIR=$P/etc/polkit-1/rules.d
TMPFILES_DIR=$P/etc/tmpfiles.d
LOCAL_BIN=$P/usr/local/bin
SRV_WOVEN=$P/srv/gameweaver-woven
MAX_TARBALL=2147483648
MAX_SMALL=1048576
MAX_SIGNATURE=16384

SCRIPT_DIR=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
TMP=''
STTY_SAVED=''
COMPONENT=''
WANT_VERSION=''
FROM_FILE=''
BUNDLE_MANIFEST=''
HELPER_FILE=''
KIND=tarball
VERIFIER_ARG=''
MINISIGN_ARG=''
REGISTRY_ARG=''
NO_ENROLL=0
UNINSTALL=0
PURGE=0
YES=0
SERVER_URL=''
ENROLL_URL=''
CA_SHA=''
VERIFIER=''
MINISIGN=''
ARCH=''
TARGET=''
V_SHA=''
V_SIZE=''
BUNDLE_VERSION_HINT=''
HTTP_CODE=''
CA_FILE=''
HDR_FILE=''
STAGE=''
MANIFEST_ENTRIES=''
PROOF_MANIFEST=''
PROOF_SIG=''
RESOLVED=0
OFFLINE=0
SERVER_FETCH_VERIFIER=0
SERVER_HOST=''
SERVER_PORT=''
CURL_RC=0
HOST_1=''
HOST_2=''
FAILED_WHY=''
VERIFIER_DOWNLOADED=0

say() { printf '%s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

cleanup() {
    status=$?
    if [ -n "$STTY_SAVED" ] && [ -r /dev/tty ]; then
        stty "$STTY_SAVED" </dev/tty 2>/dev/null || true
    fi
    if [ -n "$TMP" ] && [ -d "$TMP" ]; then
        rm -rf -- "$TMP"
    fi
    if [ -n "${NOEXEC_DIR:-}" ] && [ -d "$NOEXEC_DIR" ]; then
        rm -rf -- "$NOEXEC_DIR"
    fi
    return "$status"
}

usage() {
    sed -n '2,/^set -eu/p' "$0" | sed -e '/^set -eu/d' -e 's/^# \{0,1\}//' -e '/^#$/s/^#//'
}

is_stamped() {
    case $1 in
    '' | @*) return 1 ;;
    esac
    return 0
}

need_value() {
    [ "$2" -ge 2 ] || die "$1 needs a value"
}

parse_args() {
    while [ $# -gt 0 ]; do
        case $1 in
        server | woven)
            [ -z "$COMPONENT" ] || die "the component is given once"
            COMPONENT=$1
            shift
            ;;
        --version)
            need_value "$1" $#
            WANT_VERSION=$2
            shift 2
            ;;
        --from-file)
            need_value "$1" $#
            FROM_FILE=$2
            shift 2
            ;;
        --bundle-manifest)
            need_value "$1" $#
            BUNDLE_MANIFEST=$2
            shift 2
            ;;
        --helper-file)
            need_value "$1" $#
            HELPER_FILE=$2
            shift 2
            ;;
        --kind)
            need_value "$1" $#
            KIND=$2
            shift 2
            ;;
        --verifier)
            need_value "$1" $#
            VERIFIER_ARG=$2
            shift 2
            ;;
        --minisign)
            need_value "$1" $#
            MINISIGN_ARG=$2
            shift 2
            ;;
        --registry-base)
            need_value "$1" $#
            REGISTRY_ARG=$2
            shift 2
            ;;
        --server)
            need_value "$1" $#
            SERVER_URL=$2
            shift 2
            ;;
        --enroll)
            need_value "$1" $#
            [ -n "$2" ] || die "--enroll needs a value"
            ENROLL_URL=$2
            shift 2
            ;;
        --ca-sha256)
            need_value "$1" $#
            CA_SHA=$2
            shift 2
            ;;
        --no-enroll)
            NO_ENROLL=1
            shift
            ;;
        --uninstall)
            UNINSTALL=1
            shift
            ;;
        --purge)
            PURGE=1
            shift
            ;;
        --yes | -y)
            YES=1
            shift
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *) die "unknown argument: $1 (see --help)" ;;
        esac
    done
    [ -n "$COMPONENT" ] || die "name the component: install.sh server|woven (see --help)"
}

# ---------------------------------------------------------------------------------------------
# Small helpers

sha_of() {
    sha256sum -- "$1" | cut -d' ' -f1
}

size_of() {
    wc -c <"$1" | tr -d ' '
}

is_hex64() {
    case $1 in
    *[!0-9a-f]*) return 1 ;;
    esac
    [ "${#1}" -eq 64 ]
}

is_number() {
    case $1 in
    '' | *[!0-9]*) return 1 ;;
    esac
    return 0
}

is_version() {
    case $1 in
    '' | *[!0-9A-Za-z.+-]*) return 1 ;;
    esac
    case $1 in
    [0-9]*.[0-9]*.[0-9]*) return 0 ;;
    esac
    return 1
}

confirm() {
    [ "$YES" -eq 0 ] || return 0
    if ! (: </dev/tty) 2>/dev/null; then
        die "no terminal to ask on; pass --yes to continue without asking"
    fi
    printf '%s [y/N] ' "$1" >&2
    answer=''
    IFS= read -r answer </dev/tty || true
    case $answer in
    y | Y | yes | YES) return 0 ;;
    esac
    die "canceled"
}

mkprivate() {
    d=$(mktemp -d "${TMPDIR:-/tmp}/gameweaver-install.XXXXXX") || die "cannot create a private temp directory"
    chmod 0700 "$d"
    printf '%s' "$d"
}

detect_target() {
    machine=$(uname -m)
    case $machine in
    x86_64 | amd64)
        ARCH=x86_64
        V_SHA=$GW_STAMP_VERIFIER_X86_64_SHA
        V_SIZE=$GW_STAMP_VERIFIER_X86_64_SIZE
        ;;
    aarch64 | arm64)
        ARCH=aarch64
        V_SHA=$GW_STAMP_VERIFIER_AARCH64_SHA
        V_SIZE=$GW_STAMP_VERIFIER_AARCH64_SIZE
        ;;
    *) die "unsupported architecture: $machine (x86_64 and aarch64 only)" ;;
    esac
    TARGET=$ARCH-unknown-linux-musl
}

require_tools() {
    for tool in tar gzip sha256sum awk sed cut tr wc mktemp cp mv chmod find; do
        command -v "$tool" >/dev/null 2>&1 || die "missing required command: $tool"
    done
}

require_root() {
    [ -n "$P" ] && return 0
    [ "$(id -u)" -eq 0 ] || die "run as root (for example with sudo)"
    command -v systemctl >/dev/null 2>&1 || die "systemd is required (systemctl not found)"
    [ -d /run/systemd/system ] || die "systemd is not the running init system"
}

# ---------------------------------------------------------------------------------------------
# Signature checking: the checker pinned by its stamped hash, or minisign 2.0 or newer

# Copies $1 into the private verifier directory and keeps it only when its size and SHA-256
# equal the stamped values. Nothing is executed before that.
try_verifier() {
    is_stamped "$V_SHA" || return 1
    [ -f "$1" ] || return 1
    mkdir -p -- "$TMP/verifier"
    chmod 0700 "$TMP/verifier"
    cp -- "$1" "$TMP/verifier/candidate" 2>/dev/null || return 1
    if [ "$(size_of "$TMP/verifier/candidate")" = "$V_SIZE" ] &&
        [ "$(sha_of "$TMP/verifier/candidate")" = "$V_SHA" ]; then
        mv -f -- "$TMP/verifier/candidate" "$TMP/verifier/gw-verify"
        chmod 0700 "$TMP/verifier/gw-verify"
        VERIFIER=$TMP/verifier/gw-verify
        return 0
    fi
    rm -f -- "$TMP/verifier/candidate"
    return 1
}

minisign_ok() {
    [ -n "$1" ] && [ -x "$1" ] || return 1
    banner=$("$1" -v 2>&1 | sed -n '1p') || return 1
    case $banner in
    *[0-9]*) ;;
    *) return 1 ;;
    esac
    major=$(printf '%s' "$banner" | sed -n 's/^[^0-9]*\([0-9][0-9]*\)\..*$/\1/p')
    [ -n "$major" ] && [ "$major" -ge 2 ]
}

find_minisign() {
    [ -z "$MINISIGN" ] || return 0
    if [ -n "$MINISIGN_ARG" ]; then
        minisign_ok "$MINISIGN_ARG" || die "--minisign must be minisign 2.0 or newer"
        MINISIGN=$MINISIGN_ARG
        return 0
    fi
    found=$(command -v minisign 2>/dev/null || true)
    if [ -n "$found" ] && minisign_ok "$found"; then
        MINISIGN=$found
        return 0
    fi
    return 1
}

check_verifier_arg() {
    if [ -n "$VERIFIER_ARG" ]; then
        try_verifier "$VERIFIER_ARG" || die "--verifier does not match the checker stamped into this script (version $GW_STAMP_VERSION)"
    fi
    if [ -n "$MINISIGN_ARG" ]; then
        find_minisign || true
    fi
}

# Local sources, in order: --verifier (already checked), a checker next to the script.
resolve_local_verifier() {
    [ -z "$VERIFIER" ] || return 0
    try_verifier "$SCRIPT_DIR/gw-verify" || true
}

# Prints the HTTP status; the exit status is curl's.
fetch_public() {
    # url out max-bytes
    curl --silent --show-error --fail --location --proto '=https' --proto-redir '=https' \
        --tlsv1.2 --max-redirs 5 --max-filesize "$3" --connect-timeout 15 --max-time 1800 \
        --write-out '%{http_code}' --output "$2" -- "$1"
}

check_base() {
    case $1 in
    https://*) ;;
    *) die "the registry address must start with https://" ;;
    esac
    case $1 in
    *[!A-Za-z0-9.:/_~-]* | *@*) die "the registry address has unexpected characters or credentials" ;;
    esac
}

# Sets HOST_1 (empty when there is no address) and HOST_2, the fallback. An address given with
# --registry-base is the only source.
release_hosts() {
    HOST_1=''
    HOST_2=''
    if [ -n "$REGISTRY_ARG" ]; then
        HOST_1=$REGISTRY_ARG
    elif is_stamped "$GW_STAMP_REGISTRY"; then
        HOST_1=$GW_STAMP_REGISTRY
        if is_stamped "$GW_STAMP_FALLBACK"; then
            HOST_2=$GW_STAMP_FALLBACK
            check_base "$HOST_2"
        fi
    else
        return 0
    fi
    check_base "$HOST_1"
}

release_url() {
    # base version name
    base=${1%/}
    case $base in
    */releases/download) printf '%s/v%s/%s' "$base" "$2" "$3" ;;
    *) printf '%s/%s/%s/%s' "$base" "$GW_STAMP_PACKAGE" "$2" "$3" ;;
    esac
}

host_of() {
    name_part=${1#https://}
    printf '%s' "${name_part%%/*}"
}

# Downloads release file $3 of version $2 from base $1 to $4 (at most $5 bytes). Returns 1, with
# FAILED_WHY set, when the host gave no usable answer; only then may another host be asked. Any
# other failure stops the install: an unknown curl exit status counts as refused.
fetch_release_file() {
    rc=0
    status=$(fetch_public "$(release_url "$1" "$2" "$3")" "$4" "$5") || rc=$?
    refused=''
    why=''
    case $rc in
    0) [ "$status" = 200 ] || why="HTTP $status" ;;
    5 | 6) why='the host name cannot be resolved' ;;
    7 | 97) why='cannot connect' ;;
    28) why='timed out' ;;
    35) why='the TLS connection failed' ;;
    16 | 18 | 52 | 55 | 56 | 92) why='the connection broke off' ;;
    22) why="HTTP $status" ;;
    1) refused='the download address is not https' ;;
    47) refused='the download was redirected more than 5 times' ;;
    51 | 60) refused='the certificate of the host is not trusted' ;;
    63)
        # The size of an error page says nothing about the file.
        case $status in
        [45]??) why="HTTP $status" ;;
        *) refused="the download is larger than the expected $5 bytes" ;;
        esac
        ;;
    *) refused="curl exit $rc" ;;
    esac
    # curl before 8.4 does not limit a body of unknown length.
    if [ -z "$refused$why" ] && [ "$(size_of "$4")" -gt "$5" ]; then
        refused="the download is larger than the expected $5 bytes"
    fi
    if [ -n "$refused" ]; then
        die "refusing $3 from $(host_of "$1"): $refused; nothing was installed"
    fi
    [ -n "$why" ] || return 0
    rm -f -- "$4"
    FAILED_WHY="$3: $why"
    return 1
}

# The script's own release publishes its checker; it is used only after the hash check. Returns 1
# when the host gave no usable answer.
fetch_release_verifier() {
    name=gameweaver-verify-$GW_STAMP_VERSION-$TARGET
    fetch_release_file "$1" "$GW_STAMP_VERSION" "$name" "$TMP/verifier-download" "$V_SIZE" || return 1
    try_verifier "$TMP/verifier-download" ||
        die "refusing $name from $(host_of "$1"): it does not match the checker stamped into this script; nothing was installed"
    rm -f -- "$TMP/verifier-download"
    VERIFIER_DOWNLOADED=1
}

checker_published() {
    is_stamped "$GW_STAMP_VERSION" && is_stamped "$V_SHA"
}

# Server mode: only the checker comes from a release host.
resolve_registry_verifier() {
    [ -z "$VERIFIER" ] || return 0
    checker_published || return 0
    command -v curl >/dev/null 2>&1 || return 0
    release_hosts
    [ -n "$HOST_1" ] || return 0
    if ! fetch_release_verifier "$HOST_1" && [ -n "$HOST_2" ]; then
        warn "no usable answer from $(host_of "$HOST_1") ($FAILED_WHY); using $(host_of "$HOST_2") instead"
        fetch_release_verifier "$HOST_2" || warn "no usable answer from $(host_of "$HOST_2") ($FAILED_WHY)"
    fi
}

no_verifier_message() {
    {
        printf 'error: no way to check the release signature, so nothing was installed.\n'
        printf '  this script is version %s' "$GW_STAMP_VERSION"
        if [ -n "$BUNDLE_VERSION_HINT" ]; then
            printf ', the server bundle is version %s (read before verification, for this message only)' "$BUNDLE_VERSION_HINT"
        fi
        printf '.\n  Fix one of:\n'
        printf '  - download install.sh from this server'\''s Add host dialog; it always matches the bundle\n'
        printf '  - pass --verifier <gw-verify of this script'\''s release>\n'
        printf '  - install minisign 2.0 or newer (or pass --minisign)\n'
    } >&2
    exit 1
}

# Runs the checker (or minisign) on a file and its signature; returns 0 only for a valid one.
verify_signature() {
    file=$1
    sig=$2
    if [ -n "$VERIFIER" ]; then
        rc=0
        "$VERIFIER" verify "$file" "$sig" >/dev/null 2>&1 || rc=$?
        if [ "$rc" -eq 126 ]; then
            # The private directory is on a noexec mount: retry once under /var/tmp.
            NOEXEC_DIR=$(mktemp -d /var/tmp/gameweaver-verify.XXXXXX) || die "no executable location for the checker; set TMPDIR to one"
            chmod 0700 "$NOEXEC_DIR"
            cp -- "$VERIFIER" "$NOEXEC_DIR/gw-verify"
            chmod 0700 "$NOEXEC_DIR/gw-verify"
            [ "$(sha_of "$NOEXEC_DIR/gw-verify")" = "$V_SHA" ] || die "the checker changed while it was copied"
            VERIFIER=$NOEXEC_DIR/gw-verify
            rc=0
            "$VERIFIER" verify "$file" "$sig" >/dev/null 2>&1 || rc=$?
            [ "$rc" -ne 126 ] || die "the checker cannot run here (noexec mount); set TMPDIR to an executable location"
        fi
        [ "$rc" -eq 0 ]
        return
    fi
    if [ -n "$MINISIGN" ]; then
        for key in "$GW_STAMP_KEY_CURRENT" "$GW_STAMP_KEY_NEXT"; do
            is_stamped "$key" || continue
            if "$MINISIGN" -V -m "$file" -x "$sig" -P "$key" >/dev/null 2>&1; then
                return 0
            fi
        done
        return 1
    fi
    no_verifier_message
}

# ---------------------------------------------------------------------------------------------
# The strict manifest format the release pipeline writes. Parsed only after the signature verified.

# Prints "version <v>" and one "entry <key> <file> <sha256> <size>" line per artifact, or fails
# on the first line that does not fit.
parse_manifest() {
    awk '
    function bad(msg) { printf "manifest line %d: %s\n", NR, msg > "/dev/stderr"; failed = 1; exit 1 }
    BEGIN { state = 0 }
    {
        line = $0
        if (state == 0) { if (line != "{") bad("expected {"); state = 1; next }
        if (state == 1) { if (line != "  \"schema\": 1,") bad("unexpected schema"); state = 2; next }
        if (state == 2) { if (line != "  \"product\": \"gameweaver\",") bad("unexpected product"); state = 3; next }
        if (state == 3) { if (line != "  \"scope\": \"woven-bundle\",") bad("scope is not woven-bundle"); state = 4; next }
        if (state == 4) { if (line !~ /^  "channel": "[a-z]+",$/) bad("unexpected channel"); state = 5; next }
        if (state == 5) {
            if (line !~ /^  "version": "[0-9A-Za-z.+-]+",$/) bad("unexpected version")
            v = line; sub(/^  "version": "/, "", v); sub(/",$/, "", v); version = v; state = 6; next
        }
        if (state == 6) { if (line !~ /^  "released_at": "[0-9TZ:.+-]+",$/) bad("unexpected released_at"); state = 7; next }
        if (state == 7) { if (line !~ /^  "min_version_allowed": "[0-9A-Za-z.+-]+",$/) bad("unexpected min_version_allowed"); state = 8; next }
        if (state == 8) {
            if (line ~ /^  "notes_url": "https:\/\/[^" \\]+",$/) { state = 9; next }
            state = 9
        }
        if (state == 9) { if (line != "  \"artifacts\": {") bad("expected artifacts"); state = 10; next }
        if (state == 10 || state == 11) {
            if (state == 11 && line == "  }") { state = 12; next }
            if (line ~ /^    "[a-z0-9._-]+": \{ "url": "[A-Za-z0-9._+-]+", "sha256": "[0-9a-f]+", "size": [0-9]+ \},?$/) {
                if (prev_nocomma) bad("an entry follows one without a comma")
                n = split(line, p, "\"")
                key = p[2]; file = p[6]; sha = p[10]; size = p[13]
                sub(/^: /, "", size); sub(/ \},?$/, "", size)
                if (length(sha) != 64) bad("sha256 is not 64 hex characters")
                if (file ~ /^\./ || file ~ /\.\./) bad("unsafe file name")
                if (key in seen) bad("duplicate key")
                seen[key] = 1
                prev_nocomma = (line !~ /,$/)
                printf "entry %s %s %s %s\n", key, file, sha, size
                count++
                state = 11
                next
            }
            bad("unexpected artifact line")
        }
        if (state == 12) { if (line != "}") bad("expected }"); state = 13; next }
        if (state == 13) bad("text after the manifest")
    }
    END {
        if (failed) exit 1
        if (state != 13 || count < 1) { print "manifest ends early" > "/dev/stderr"; exit 1 }
        if (!prev_nocomma) { print "manifest ends with a comma" > "/dev/stderr"; exit 1 }
        printf "version %s\n", version
    }
    ' "$1"
}

# Looks up a key in the parsed manifest text: prints "file sha256 size".
manifest_entry() {
    printf '%s\n' "$MANIFEST_ENTRIES" | awk -v k="$1" '$1 == "entry" && $2 == k { print $3, $4, $5; found = 1 } END { exit !found }'
}

manifest_version() {
    printf '%s\n' "$MANIFEST_ENTRIES" | sed -n 's/^version //p'
}

# Verifies manifest $1 with signature $2, then parses it into MANIFEST_ENTRIES.
load_manifest() {
    hint=$(sed -n 's/^  "version": "\([0-9A-Za-z.+-]*\)",$/\1/p' "$1" | sed -n '1p')
    BUNDLE_VERSION_HINT=$hint
    ensure_verifier
    verify_signature "$1" "$2" || die "the bundle manifest signature is not valid for this release's keys; nothing was installed"
    MANIFEST_ENTRIES=$(parse_manifest "$1") || die "the bundle manifest has an unexpected shape; nothing was installed"
    BUNDLE_VERSION_HINT=$(manifest_version)
    PROOF_MANIFEST=$1
    PROOF_SIG=$2
}

# Settles on a checker or minisign; stops with the fix list when there is none.
ensure_verifier() {
    [ "$RESOLVED" -eq 0 ] || return 0
    resolve_local_verifier
    if [ -z "$VERIFIER" ] && [ "$SERVER_FETCH_VERIFIER" -eq 1 ]; then
        fetch_server_verifier
    fi
    if [ -z "$VERIFIER" ] && [ "$OFFLINE" -eq 0 ]; then
        resolve_registry_verifier
    fi
    if [ -z "$VERIFIER" ]; then
        find_minisign || true
        [ -n "$MINISIGN" ] || no_verifier_message
    fi
    RESOLVED=1
}

# ---------------------------------------------------------------------------------------------
# Server mode (Woven): pin the CA, then talk to the Woven listener with the token in a header

# Validates the listener address $2 given with option $1 and the CA pin; sets SERVER_HOST,
# SERVER_PORT and the normalized CA_SHA.
check_listener() {
    case $2 in
    https://*) ;;
    *) die "$1 must be https://host:port" ;;
    esac
    rest=${2#https://}
    case $rest in
    *[!A-Za-z0-9.:-]*) die "$1 must be https://host:port without credentials, path or query" ;;
    *:*:*) die "$1 must name a host name or IPv4 address and a port" ;;
    esac
    case $rest in
    *:*) ;;
    *) die "$1 must include the port, for example https://gw.example.test:7443" ;;
    esac
    SERVER_HOST=${rest%%:*}
    SERVER_PORT=${rest##*:}
    [ -n "$SERVER_HOST" ] || die "$1 has no host"
    is_number "$SERVER_PORT" && [ "$SERVER_PORT" -ge 1 ] && [ "$SERVER_PORT" -le 65535 ] || die "$1 has an invalid port"
    CA_SHA=$(printf '%s' "$CA_SHA" | tr 'A-F' 'a-f' | tr -d ':')
    is_hex64 "$CA_SHA" || die "--ca-sha256 must be 64 hex characters"
}

check_server_args() {
    if [ -n "$ENROLL_URL" ]; then
        [ -z "$SERVER_URL" ] || die "--enroll and --server cannot be used together"
        [ "$NO_ENROLL" -eq 0 ] || die "--enroll and --no-enroll cannot be used together"
        [ "$COMPONENT" = woven ] || die "--enroll is for the woven component"
        [ -n "$CA_SHA" ] || die "--enroll needs --ca-sha256"
        check_listener --enroll "$ENROLL_URL"
    elif [ -n "$SERVER_URL" ]; then
        [ "$COMPONENT" = woven ] || die "--server is for the woven component"
        check_listener --server "$SERVER_URL"
    fi
}

check_kind() {
    case $KIND in
    tarball) ;;
    deb) command -v apt-get >/dev/null 2>&1 || die "--kind deb needs apt-get" ;;
    rpm) command -v dnf >/dev/null 2>&1 || die "--kind rpm needs dnf" ;;
    *) die "--kind must be tarball, deb or rpm" ;;
    esac
    if [ "$KIND" != tarball ] && [ -z "$SERVER_URL" ] && [ -z "$FROM_FILE" ]; then
        die "--kind deb and rpm are for server mode or --from-file"
    fi
}

pin_channel() {
    command -v openssl >/dev/null 2>&1 || die "openssl is required to check the server's certificate authority"
    say "Checking the certificate authority of $SERVER_HOST:$SERVER_PORT against the pin"
    sni=''
    case $SERVER_HOST in
    *[!0-9.]*) sni="-servername $SERVER_HOST" ;;
    esac
    limit=''
    if command -v timeout >/dev/null 2>&1; then limit='timeout 30'; fi
    # shellcheck disable=SC2086 # $limit and $sni are empty or fixed words around a validated host name
    $limit openssl s_client -connect "$SERVER_HOST:$SERVER_PORT" $sni -showcerts </dev/null >"$TMP/chain.txt" 2>/dev/null || true
    grep -q 'BEGIN CERTIFICATE' "$TMP/chain.txt" || die "cannot read a certificate chain from $SERVER_HOST:$SERVER_PORT; the token was not sent"
    awk -v dir="$TMP" '
        /-----BEGIN CERTIFICATE-----/ { n++; f = sprintf("%s/chain-%d.pem", dir, n); on = 1 }
        on { print > f }
        /-----END CERTIFICATE-----/ { on = 0; close(f) }
    ' "$TMP/chain.txt"
    CA_FILE=$TMP/ca.pem
    found=0
    for cert in "$TMP"/chain-*.pem; do
        [ -f "$cert" ] || continue
        got=$(openssl x509 -in "$cert" -pubkey -noout 2>/dev/null | openssl pkey -pubin -outform der 2>/dev/null | sha256sum | cut -d' ' -f1)
        if [ "$got" = "$CA_SHA" ]; then
            cp -- "$cert" "$CA_FILE"
            found=1
            break
        fi
    done
    [ "$found" -eq 1 ] || die "the server did not present a certificate authority matching --ca-sha256; the token was not sent"
}

read_token() {
    if [ -z "$TOKEN" ]; then
        (: </dev/tty) 2>/dev/null || die "no terminal for the token prompt; set GW_ENROLL_TOKEN"
        STTY_SAVED=$(stty -g </dev/tty)
        # Echo is off before the prompt shows, so nothing typed after it can appear.
        stty -echo </dev/tty
        printf 'Enrollment token (hidden): ' >&2
        IFS= read -r TOKEN </dev/tty || true
        stty "$STTY_SAVED" </dev/tty
        STTY_SAVED=''
        printf '\n' >&2
    fi
    is_hex64 "$(printf '%s' "$TOKEN" | tr 'A-F' 'a-f')" || {
        TOKEN=''
        die "the token must be 64 hex characters"
    }
}

# The header file curl reads the token from, so that it is never on a command line.
write_auth_header() {
    HDR_FILE=$TMP/auth.hdr
    (
        umask 077
        printf 'Authorization: Bearer %s\n' "$TOKEN" >"$HDR_FILE"
    )
    chmod 0600 "$HDR_FILE"
}

# Downloads bundle file $1 to $2 (at most $3 bytes); sets HTTP_CODE and CURL_RC.
server_request() {
    CURL_RC=0
    HTTP_CODE=$(curl --silent --show-error --proto '=https' --tlsv1.3 --cacert "$CA_FILE" \
        --max-redirs 0 --max-filesize "$3" --connect-timeout 15 --max-time 1800 \
        -H "@$HDR_FILE" -D "$TMP/response.hdr" --output "$2" --write-out '%{http_code}' \
        -- "$SERVER_URL/woven/v1/install/files/$1") || CURL_RC=$?
    if [ "$CURL_RC" -ne 0 ]; then
        rm -f -- "$2"
    fi
}

server_fetch() {
    server_request "$1" "$2" "$3"
    if [ "$CURL_RC" -ne 0 ]; then
        if [ "$CURL_RC" -eq 63 ]; then
            die "the server sent more than expected for $1"
        fi
        die "cannot download $1 from the server (curl exit $CURL_RC)"
    fi
    case $HTTP_CODE in
    200) ;;
    401) rm -f -- "$2"; die "the token is invalid, used, expired or over its download limit" ;;
    429 | 503)
        wait=$(sed -n 's/^[Rr]etry-[Aa]fter: *\([0-9][0-9]*\).*$/\1/p' "$TMP/response.hdr" | sed -n '1p')
        rm -f -- "$2"
        die "the server is busy or not ready; try again in ${wait:-a few} seconds"
        ;;
    404) rm -f -- "$2"; die "the server does not offer $1" ;;
    *) rm -f -- "$2"; die "the server answered $HTTP_CODE for $1" ;;
    esac
    [ "$(size_of "$2")" -le "$3" ] || {
        rm -f -- "$2"
        die "the server sent more than expected for $1"
    }
}

fetch_server_verifier() {
    is_stamped "$V_SHA" || return 0
    server_request "verifier-$TARGET" "$TMP/verifier-download" "$V_SIZE"
    if [ "$CURL_RC" -eq 0 ] && [ "$HTTP_CODE" = 200 ]; then
        if try_verifier "$TMP/verifier-download"; then
            rm -f -- "$TMP/verifier-download"
            return 0
        fi
        warn "the server's checker is another release than this script ($GW_STAMP_VERSION); trying other sources"
    fi
    rm -f -- "$TMP/verifier-download"
}

# Downloads and checks bundle entry $1 into $TMP/dl; prints the path.
fetch_bundle_file() {
    entry=$(manifest_entry "$1") || die "the bundle has no $1"
    # shellcheck disable=SC2086 # three plain words from the verified manifest
    set -- "$1" $entry
    key=$1
    size=$4
    sha=$3
    mkdir -p -- "$TMP/dl"
    dest=$TMP/dl/$key
    server_fetch "$key" "$dest" "$size"
    [ "$(size_of "$dest")" = "$size" ] || die "$key has the wrong size; nothing was installed"
    [ "$(sha_of "$dest")" = "$sha" ] || die "$key does not match the signed manifest; nothing was installed"
    printf '%s' "$dest"
}

# ---------------------------------------------------------------------------------------------
# Getting the tarball

safe_extract() {
    # tarball dest
    tar -tzf "$1" >"$TMP/list.txt" 2>/dev/null || die "$1 is not a gzip tar archive"
    if grep -q -e '^/' -e '\.\./' -e '/\.\.$' -e '^\.\.$' "$TMP/list.txt"; then
        die "the archive has paths outside its directory"
    fi
    if tar -tvzf "$1" 2>/dev/null | grep -q '^[lh]'; then
        die "the archive contains links"
    fi
    mkdir -p -- "$2"
    tar -xzf "$1" -C "$2" --no-same-owner --no-same-permissions
    top=$(sed -n '1p' "$TMP/list.txt")
    top=${top%%/*}
    [ -n "$top" ] && [ -d "$2/$top" ] || die "unexpected archive layout"
    STAGE=$2/$top
}

check_stage() {
    [ -f "$STAGE/bin/gw-$COMPONENT" ] || die "this is not the $COMPONENT tarball (bin/gw-$COMPONENT is missing)"
    [ -f "$STAGE/systemd/gameweaver-$COMPONENT.service" ] || die "the tarball has no gameweaver-$COMPONENT.service"
    if [ "$COMPONENT" = server ]; then
        [ -f "$STAGE/share/woven-bundle/woven-bundle.json" ] || die "the server tarball has no Woven bundle"
    fi
}

# Downloads and checks every file of release $2 from base $1 into $3, so that no file of another
# host is used. Returns 1 when the host gave no usable answer; with $4 (another host remains) that
# includes a missing checker when there is no minisign either.
download_from() {
    mkdir -p -- "$3" || die "cannot create $3"
    say "Downloading the signed checksums of release $2 from $(host_of "$1")"
    fetch_release_file "$1" "$2" SHA256SUMS "$3/SHA256SUMS" "$MAX_SMALL" || return 1
    fetch_release_file "$1" "$2" SHA256SUMS.minisig2 "$3/SHA256SUMS.minisig2" "$MAX_SIGNATURE" || return 1
    resolve_local_verifier
    if [ -z "$VERIFIER" ] && checker_published && ! fetch_release_verifier "$1"; then
        if ! find_minisign && [ -n "$4" ]; then
            return 1
        fi
    fi
    [ -n "$VERIFIER" ] || find_minisign || no_verifier_message
    verify_signature "$3/SHA256SUMS" "$3/SHA256SUMS.minisig2" || die "the signature of SHA256SUMS is not valid; nothing was installed"
    expected=$(awk -v f="$name_of_release" '{ n = $2; sub(/^\*/, "", n); if (n == f) { print $1; found = 1; exit } } END { exit !found }' "$3/SHA256SUMS") ||
        die "SHA256SUMS does not list $name_of_release"
    is_hex64 "$expected" || die "SHA256SUMS has an invalid entry for $name_of_release"
    say "Downloading $name_of_release"
    fetch_release_file "$1" "$2" "$name_of_release" "$3/$name_of_release" "$MAX_TARBALL" || return 1
    (cd "$3" && printf '%s  %s\n' "$expected" "$name_of_release" | sha256sum -c - >/dev/null 2>&1) ||
        die "hash mismatch for $name_of_release; nothing was installed"
}

# Drops a checker that came from the host being given up.
forget_downloaded_verifier() {
    [ "$VERIFIER_DOWNLOADED" -eq 1 ] || return 0
    VERIFIER=''
    VERIFIER_DOWNLOADED=0
    if [ -n "${NOEXEC_DIR:-}" ]; then
        rm -rf -- "$NOEXEC_DIR"
    fi
}

no_release_message() {
    die "cannot download the release from $1; nothing was installed. A develop snapshot or an unknown version has no published release files. Download the release files yourself and install with --from-file"
}

download_release() {
    command -v curl >/dev/null 2>&1 || die "curl is required to download"
    version=${WANT_VERSION:-$GW_STAMP_VERSION}
    is_stamped "$version" || die "this script is not stamped with a version; pass --version, --from-file or run it from an unpacked tarball"
    is_version "$version" || die "invalid version: $version"
    name_of_release=gameweaver-$COMPONENT-$version-$TARGET.tar.gz
    release_hosts
    [ -n "$HOST_1" ] || die "this script has no registry address; use --registry-base, --from-file or --server"
    dir=$TMP/dl/first
    if ! download_from "$HOST_1" "$version" "$dir" "$HOST_2"; then
        first="$(host_of "$HOST_1") ($FAILED_WHY)"
        [ -n "$HOST_2" ] || no_release_message "$first"
        warn "no usable answer from $first; using $(host_of "$HOST_2") instead and downloading every release file again from there"
        forget_downloaded_verifier
        dir=$TMP/dl/second
        download_from "$HOST_2" "$version" "$dir" '' ||
            no_release_message "$first or from $(host_of "$HOST_2") ($FAILED_WHY)"
    fi
    safe_extract "$dir/$name_of_release" "$TMP/stage"
}

use_from_file() {
    [ -f "$FROM_FILE" ] || die "no such file: $FROM_FILE"
    if [ -n "$BUNDLE_MANIFEST" ]; then
        OFFLINE=1
        [ -f "$BUNDLE_MANIFEST" ] && [ -f "$BUNDLE_MANIFEST.minisig2" ] || die "--bundle-manifest needs its .minisig2 next to it"
        load_manifest "$BUNDLE_MANIFEST" "$BUNDLE_MANIFEST.minisig2"
        key=$(match_manifest_file "$FROM_FILE") || die "$FROM_FILE does not match any entry of the signed manifest; nothing was installed"
        case $key in
        woven-tarball-"$TARGET") ;;
        woven-deb-"$TARGET") KIND=deb ;;
        woven-rpm-"$TARGET") KIND=rpm ;;
        *) die "$FROM_FILE is the bundle's $key, which is not the Woven package for this host ($TARGET)" ;;
        esac
        if [ "$KIND" != tarball ]; then
            [ -n "$HELPER_FILE" ] || die "$KIND installs need --helper-file with the update helper package"
            hkey=$(match_manifest_file "$HELPER_FILE") || die "$HELPER_FILE does not match any entry of the signed manifest; nothing was installed"
            [ "$hkey" = "update-helper-$KIND-$TARGET" ] || die "$HELPER_FILE is the bundle's $hkey, not the update helper for this host"
        fi
        say "Verified $FROM_FILE against the signed manifest of bundle $BUNDLE_VERSION_HINT"
    else
        warn "no signature was checked: $FROM_FILE is installed as given"
    fi
    if [ "$KIND" = tarball ]; then
        safe_extract "$FROM_FILE" "$TMP/stage"
    fi
}

# Prints the key of the manifest entry whose size and SHA-256 equal those of file $1.
match_manifest_file() {
    want_sha=$(sha_of "$1")
    want_size=$(size_of "$1")
    printf '%s\n' "$MANIFEST_ENTRIES" | awk -v s="$want_sha" -v z="$want_size" \
        '$1 == "entry" && $4 == s && $5 == z { print $2; found = 1; exit } END { exit !found }'
}

# ---------------------------------------------------------------------------------------------
# Installing from the stage

as_root() { [ -z "$P" ]; }

ensure_dir() {
    # dir mode owner group
    if [ -L "$1" ]; then
        die "$1 is a symbolic link; refusing to install through it"
    fi
    mkdir -p -- "$1"
    if as_root; then chown "$3:$4" "$1"; fi
    chmod "$2" "$1"
}

# Creates a directory the system owns (units, rules, tmpfiles, /usr/local/bin) without touching an existing one.
ensure_sys_dir() {
    if [ -L "$1" ]; then
        [ -d "$1" ] || die "$1 is a broken symbolic link"
        return 0
    fi
    mkdir -p -- "$1"
}

# Replaces $2 with a copy of $1 by rename, so a running process keeps its old file.
put() {
    # src dest mode owner group
    [ ! -d "$2" ] || die "$2 is a directory"
    tmp=$2.gw-new.$$
    cp -- "$1" "$tmp"
    if as_root; then chown "$4:$5" "$tmp"; fi
    chmod "$3" "$tmp"
    mv -f -- "$tmp" "$2"
}

add_account() {
    # name
    as_root || return 0
    if getent passwd "$1" >/dev/null 2>&1; then
        return 0
    fi
    shell=/usr/sbin/nologin
    [ -x "$shell" ] || shell=/sbin/nologin
    useradd --system --user-group --no-create-home --home-dir /nonexistent --shell "$shell" "$1"
    say "Created the system account $1"
}

install_accounts() {
    if [ "$COMPONENT" = server ]; then
        add_account gameweaver
    else
        add_account gameweaver-woven
        add_account gameweaver-game
        add_account gameweaver-steam
        if as_root; then usermod -aG gameweaver-game gameweaver-woven; fi
    fi
}

install_binaries() {
    ensure_dir "$OPT" 0755 root root
    ensure_dir "$OPT/bin" 0755 root root
    ensure_dir "$OPT/libexec" 0755 root root
    put "$STAGE/bin/gw-$COMPONENT" "$OPT/bin/gw-$COMPONENT" 0755 root root
    put "$STAGE/libexec/gw-update-helper" "$OPT/libexec/gw-update-helper" 0755 root root
    if [ "$COMPONENT" = woven ]; then
        put "$STAGE/libexec/gw-shim" "$OPT/libexec/gw-shim" 0755 root root
    fi
    printf 'tarball\n' >"$TMP/install-kind"
    put "$TMP/install-kind" "$OPT/install-kind" 0644 root root
    ensure_sys_dir "$LOCAL_BIN"
    ln -sfn "/opt/gameweaver/bin/gw-$COMPONENT" "$LOCAL_BIN/gw-$COMPONENT"
}

install_config() {
    if [ "$COMPONENT" = server ]; then
        ensure_dir "$ETC_SERVER" 0750 root gameweaver
        if [ ! -e "$ETC_SERVER/server.toml" ]; then
            put "$STAGE/config/server.example.toml" "$ETC_SERVER/server.toml" 0640 root gameweaver
        fi
    else
        ensure_dir "$ETC_WOVEN" 0755 root root
        if [ ! -e "$ETC_WOVEN/woven.toml" ]; then
            put "$STAGE/config/woven.example.toml" "$ETC_WOVEN/woven.toml" 0640 root gameweaver-woven
        fi
        ensure_dir "$SRV_WOVEN" 0755 root root
        ensure_dir "$SRV_WOVEN/servers" 2750 gameweaver-woven gameweaver-game
    fi
}

install_kek() {
    [ "$COMPONENT" = server ] || return 0
    if [ -e "$ETC_SERVER/kek" ]; then
        return 0
    fi
    "$OPT/bin/gw-server" secrets init-kek --config "$ETC_SERVER/server.toml" --out "$ETC_SERVER/kek" >/dev/null ||
        die "cannot create the key-encryption key"
    chmod 0400 "$ETC_SERVER/kek"
    if as_root; then chown gameweaver:gameweaver "$ETC_SERVER/kek"; fi
    say "Created the key-encryption key $ETC_SERVER/kek; back it up apart from database backups"
}

install_units() {
    ensure_sys_dir "$UNIT_DIR"
    put "$STAGE/systemd/gameweaver-$COMPONENT.service" "$UNIT_DIR/gameweaver-$COMPONENT.service" 0644 root root
    put "$STAGE/systemd/gameweaver-update@.service" "$UNIT_DIR/gameweaver-update@.service" 0644 root root
    if [ -d "$P/etc/polkit-1" ] || [ -n "$P" ]; then
        ensure_sys_dir "$RULES_DIR"
        put "$STAGE/polkit/60-gameweaver-update-$COMPONENT.rules" "$RULES_DIR/60-gameweaver-update-$COMPONENT.rules" 0644 root root
    elif [ "$COMPONENT" = woven ]; then
        die "polkit is required (install polkitd) so Woven can manage game server units"
    else
        warn "polkit is not installed; updating from the web app needs it (install polkitd)"
    fi
    if [ "$COMPONENT" = woven ]; then
        put "$STAGE/systemd/gw-game@.service" "$UNIT_DIR/gw-game@.service" 0644 root root
        put "$STAGE/systemd/gw-steam.socket" "$UNIT_DIR/gw-steam.socket" 0644 root root
        put "$STAGE/systemd/gw-steam@.service" "$UNIT_DIR/gw-steam@.service" 0644 root root
        put "$STAGE/polkit/50-gameweaver-woven.rules" "$RULES_DIR/50-gameweaver-woven.rules" 0644 root root
        ensure_sys_dir "$TMPFILES_DIR"
        put "$STAGE/tmpfiles.d/gameweaver-steam.conf" "$TMPFILES_DIR/gameweaver-steam.conf" 0644 root root
        if as_root; then systemd-tmpfiles --create /etc/tmpfiles.d/gameweaver-steam.conf; fi
    fi
}

# Replaces the bundle directory by rename: the new one is staged beside the live one, which is
# moved aside, so files of two bundles are never mixed in the live directory.
install_bundle() {
    [ "$COMPONENT" = server ] || return 0
    share=$OPT/share
    ensure_dir "$share" 0755 root root
    rm -rf -- "$share/woven-bundle.install-new" "$share/woven-bundle.install-old"
    cp -R -- "$STAGE/share/woven-bundle" "$share/woven-bundle.install-new"
    find "$share/woven-bundle.install-new" -type d -exec chmod 0755 {} +
    find "$share/woven-bundle.install-new" -type f -exec chmod 0644 {} +
    if as_root; then chown -R root:root "$share/woven-bundle.install-new"; fi
    if [ -e "$share/woven-bundle" ] || [ -L "$share/woven-bundle" ]; then
        mv -- "$share/woven-bundle" "$share/woven-bundle.install-old"
    fi
    mv -- "$share/woven-bundle.install-new" "$share/woven-bundle"
    rm -rf -- "$share/woven-bundle.install-old"
}

activate() {
    as_root || {
        say "Prefix install: skipped systemd."
        return 0
    }
    systemctl daemon-reload
    if [ "$COMPONENT" = woven ]; then
        systemctl enable --now gw-steam.socket
    fi
    unit=gameweaver-$COMPONENT.service
    systemctl enable "$unit"
    # An upgrade restarts only this component; gw-game@ instances run on in their own units.
    systemctl restart "$unit"
    say "Started $unit"
}

install_stage() {
    check_stage
    install_accounts
    install_binaries
    install_config
    install_units
    install_bundle
    install_kek
    activate
}

# ---------------------------------------------------------------------------------------------
# Distribution packages (Woven, server mode or offline)

install_packages() {
    # woven-package helper-package
    as_root || die "package installs need a real root install"
    case $1 in
    /*) ;;
    *) set -- "$PWD/$1" "$2" ;;
    esac
    case $2 in
    /*) ;;
    *) set -- "$1" "$PWD/$2" ;;
    esac
    case $KIND in
    deb)
        apt-get install -y "$1" "$2" || die "apt-get could not install the packages"
        ;;
    rpm)
        dnf install -y "$1" "$2" || die "dnf could not install the packages"
        ;;
    esac
}

# Keeps the installed package in the update helper's cache: package updates roll back by
# reinstalling it, and the helper never downloads. The helper verifies the package against the
# signed bundle manifest it was installed from; without one it is left to the administrator.
seed_rollback_package() {
    # package
    hint="sudo /usr/libexec/gameweaver/gw-update-helper seed-package --component $COMPONENT --package <this package> --sums SHA256SUMS"
    if [ -z "$PROOF_MANIFEST" ]; then
        warn "the package was installed unchecked, so it was not kept for rollbacks; updates are refused until you run: $hint"
        return 0
    fi
    if "$P/usr/libexec/gameweaver/gw-update-helper" seed-package --component "$COMPONENT" --package "$1" \
        --bundle-manifest "$PROOF_MANIFEST" --signature "$PROOF_SIG"; then
        return 0
    fi
    warn "the package could not be kept for rollbacks; updates are refused until you run: $hint"
}

enroll() {
    url=${ENROLL_URL:-$SERVER_URL}
    [ -n "$url" ] || return 0
    [ "$NO_ENROLL" -eq 0 ] || return 0
    if [ "$KIND" = tarball ]; then
        bin=$OPT/bin/gw-woven
    else
        bin=$P/usr/bin/gw-woven
    fi
    [ -n "$TOKEN" ] || read_token
    printf '%s\n' "$TOKEN" | "$bin" enroll --server "$url" --ca-sha256 "$CA_SHA" --token-file - ||
        die "Woven is installed but not enrolled. Retry only the enrollment with: sudo $bin enroll --server $url --ca-sha256 $CA_SHA (it asks for the token; create a new one if this one was used or expired)"
    TOKEN=''
}

# The port of http.bind in server.toml, or the default when the file does not set it.
web_port() {
    port=$(sed -n "/^\[http\]/,/^\[/s/^[[:space:]]*bind[[:space:]]*=[[:space:]]*[\"'][^\"']*:\([0-9]\{1,5\}\)[\"'].*/\1/p" "$ETC_SERVER/server.toml" 2>/dev/null) || port=''
    printf '%s' "${port:-7080}"
}

next_steps() {
    if [ "$COMPONENT" = server ]; then
        say "Installed. Edit $ETC_SERVER/server.toml, then restart with: systemctl restart gameweaver-server"
        say "Open http://127.0.0.1:$(web_port); the first-run setup token is in /var/lib/gameweaver/setup-token"
    elif [ -z "${ENROLL_URL:-$SERVER_URL}" ] || [ "$NO_ENROLL" -eq 1 ]; then
        say "Installed. Enroll this host with the command from the server's Add host dialog:"
        if [ "$KIND" = tarball ]; then
            say "  sudo $OPT/bin/gw-woven enroll --server <url> --ca-sha256 <fingerprint>"
        else
            say "  sudo /usr/bin/gw-woven enroll --server <url> --ca-sha256 <fingerprint>"
        fi
    else
        say "Installed and enrolled."
    fi
}

# -H @file needs curl 7.55 or newer.
curl_new_enough() {
    ver=$(curl --version | sed -n '1s/^curl \([0-9]*\)\.\([0-9]*\).*$/\1 \2/p')
    [ -n "$ver" ] || return 1
    # shellcheck disable=SC2086 # two plain numbers
    set -- $ver
    [ "$1" -gt 7 ] || { [ "$1" -eq 7 ] && [ "$2" -ge 55 ]; }
}

# A release or file install that enrolls afterward: the pin and the token are settled before
# anything is downloaded or installed.
prepare_enroll() {
    [ -n "$ENROLL_URL" ] || return 0
    pin_channel
    read_token
}

server_mode() {
    command -v curl >/dev/null 2>&1 || die "curl is required for --server"
    curl_new_enough || die "curl 7.55 or newer is required for --server"
    command -v openssl >/dev/null 2>&1 || die "openssl is required for --server"
    pin_channel
    read_token
    write_auth_header
    SERVER_FETCH_VERIFIER=1
    mkdir -p -- "$TMP/dl"
    server_fetch woven-bundle.json "$TMP/dl/woven-bundle.json" "$MAX_SMALL"
    server_fetch woven-bundle.json.minisig2 "$TMP/dl/woven-bundle.json.minisig2" "$MAX_SIGNATURE"
    load_manifest "$TMP/dl/woven-bundle.json" "$TMP/dl/woven-bundle.json.minisig2"
    say "Bundle version $BUNDLE_VERSION_HINT from $SERVER_URL"
    if is_stamped "$GW_STAMP_VERSION" && [ "$GW_STAMP_VERSION" != "$BUNDLE_VERSION_HINT" ]; then
        warn "this script is version $GW_STAMP_VERSION but the server's bundle is $BUNDLE_VERSION_HINT"
    fi
    confirm "Install Woven $BUNDLE_VERSION_HINT ($KIND) from this server?"
    woven_file=$(fetch_bundle_file "woven-$KIND-$TARGET")
    if [ "$KIND" = tarball ]; then
        safe_extract "$woven_file" "$TMP/stage"
        return 0
    fi
    HELPER_FILE=$(fetch_bundle_file "update-helper-$KIND-$TARGET")
    FROM_FILE=$woven_file
}

main() {
    parse_args "$@"
    if [ "$UNINSTALL" -eq 1 ]; then
        [ -f "$SCRIPT_DIR/uninstall.sh" ] || die "uninstall.sh was not found next to this script; it ships in the tarball"
        set -- "$COMPONENT"
        [ "$PURGE" -eq 0 ] || set -- "$@" --purge
        [ "$YES" -eq 0 ] || set -- "$@" --yes
        exec sh "$SCRIPT_DIR/uninstall.sh" "$@"
    fi
    require_tools
    detect_target
    check_server_args
    check_kind
    [ -z "$FROM_FILE" ] || [ -z "$SERVER_URL" ] || [ -n "$BUNDLE_MANIFEST" ] || die "--from-file with --server needs --bundle-manifest"
    require_root
    if [ -z "$P" ] && [ "$COMPONENT" = woven ] && [ ! -d /etc/polkit-1 ]; then
        die "polkit is required (install polkitd) so Woven can manage game server units"
    fi
    trap cleanup EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM HUP
    TMP=$(mkprivate)
    check_verifier_arg
    prepare_enroll
    if [ -n "$SERVER_URL" ] && [ -z "$FROM_FILE" ]; then
        server_mode
    elif [ -n "$FROM_FILE" ]; then
        use_from_file
    elif [ -f "$SCRIPT_DIR/bin/gw-$COMPONENT" ]; then
        warn "no signature was checked: installing the unpacked directory $SCRIPT_DIR"
        STAGE=$SCRIPT_DIR
    else
        download_release
    fi
    if [ "$KIND" != tarball ]; then
        install_packages "$FROM_FILE" "$HELPER_FILE"
        seed_rollback_package "$FROM_FILE"
    else
        install_stage
    fi
    enroll
    next_steps
}


# Tests source this file with GW_INSTALL_SOURCE_ONLY=1 to reach the functions.
if [ "${GW_INSTALL_SOURCE_ONLY:-0}" != 1 ]; then
    main "$@"
fi
