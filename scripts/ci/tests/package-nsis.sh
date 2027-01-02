#!/usr/bin/env bash
# Tests of scripts/ci/package-nsis.sh and the makensis check of linux-preflight.sh. The input
# checks and the preflight run anywhere; the compile checks need makensis 3.11 or newer on PATH
# and build real setup executables around stand-in binaries (no Windows host needed).
#
# Usage: scripts/ci/tests/package-nsis.sh
# Env: SOURCE_DATE_EPOCH (default 1700000000)
# Exit: 0 all passed; 1 a check failed.
# shellcheck source=../../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../../lib/common.sh"
# shellcheck source=../package-nsis.sh
source "$GW_ROOT/scripts/ci/package-nsis.sh"

readonly PACKAGE="$GW_ROOT/scripts/ci/package-nsis.sh"
readonly PREFLIGHT="$GW_ROOT/scripts/ci/linux-preflight.sh"
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-1700000000}"

WORK="$(mktemp -d)"
readonly WORK
trap 'rm -rf "$WORK"' EXIT
printf 'stand-in third-party license inventory\n' >"$WORK/THIRD_PARTY_LICENSES.md"
export GW_THIRD_PARTY_LICENSES="$WORK/THIRD_PARTY_LICENSES.md"

PASSED=0
FAILED=0
pass() { PASSED=$((PASSED + 1)); }
fail() {
    FAILED=$((FAILED + 1))
    log_error "$1"
}
expect_eq() { # description got want
    if [[ "$2" == "$3" ]]; then pass; else fail "$1 (got '$2', want '$3')"; fi
}
expect_ok() { # description command...
    local what="$1"
    shift
    if "$@" >"$WORK/out.log" 2>&1; then pass; else fail "$what (exit $?): $(tail -n 3 "$WORK/out.log")"; fi
}
expect_fails() { # description needle command...
    local what="$1" needle="$2"
    shift 2
    if "$@" >"$WORK/out.log" 2>&1; then
        fail "$what: expected a failure"
    elif grep -qF -- "$needle" "$WORK/out.log"; then
        pass
    else
        fail "$what: '$needle' not in: $(tail -n 3 "$WORK/out.log")"
    fi
}

# A makensis that only reports a version, first on PATH.
fake_makensis() { # version
    local dir="$WORK/fake-$1"
    mkdir -p "$dir"
    printf '#!/bin/sh\necho "%s"\n' "$1" >"$dir/makensis"
    chmod +x "$dir/makensis"
    printf '%s' "$dir"
}

# Binaries of build-windows.ps1 as stand-ins; makensis stores files without reading them.
make_dist() {
    local dist="$1" target name
    for target in x86_64-pc-windows-msvc aarch64-pc-windows-msvc; do
        mkdir -p "$dist/$target"
        for name in gw-server gw-woven gw-shim gw-update-helper; do
            printf 'stand-in %s %s\n' "$name" "$target" >"$dist/$target/$name.exe"
        done
    done
}

make_bundle() { # dir
    mkdir -p "$1"
    printf 'stand-in\n' >"$1/gameweaver-woven-1.2.3-x86_64-pc-windows-msvc.zip"
    printf '{\n  "artifacts": [\n    {\n      "url": "gameweaver-woven-1.2.3-x86_64-pc-windows-msvc.zip"\n    }\n  ]\n}\n' >"$1/woven-bundle.json"
    printf 'signature\n' >"$1/woven-bundle.json.minisig2"
}

#region service sid
# Values from `sc.exe showsid <name>`.
expect_eq "service SID of GameweaverServer" "$(service_sid GameweaverServer)" "S-1-5-80-2327617401-2611509165-2058108650-4285320739-330911328"
expect_eq "service SID of GameweaverWoven" "$(service_sid GameweaverWoven)" "S-1-5-80-2583819387-3251428046-3368340646-762398576-1710992407"
#endregion

#region preflight
# makensis below NSIS_MIN_VERSION fails on every pipeline, strict or not.
for strict in 0 1; do
    expect_fails "preflight refuses makensis 3.10 (strict=$strict)" "3.11 or newer is required" \
        env PATH="$(fake_makensis v3.10):$PATH" GW_PREFLIGHT_STRICT="$strict" bash "$PREFLIGHT" makensis
done
expect_fails "preflight refuses makensis 3.10.9" "3.11 or newer is required" \
    env PATH="$(fake_makensis v3.10.9):$PATH" GW_PREFLIGHT_STRICT=0 bash "$PREFLIGHT" makensis
expect_fails "preflight refuses an unreadable version" "could not be read" \
    env PATH="$(fake_makensis nonsense):$PATH" GW_PREFLIGHT_STRICT=0 bash "$PREFLIGHT" makensis
expect_ok "preflight accepts makensis 3.11" \
    env PATH="$(fake_makensis v3.11):$PATH" GW_PREFLIGHT_STRICT=0 bash "$PREFLIGHT" makensis
expect_ok "preflight accepts makensis 3.13" \
    env PATH="$(fake_makensis v3.13):$PATH" GW_PREFLIGHT_STRICT=1 bash "$PREFLIGHT" makensis
#endregion

#region inputs
make_dist "$WORK/dist"
make_bundle "$WORK/bundle"
OUT="$WORK/out"

expect_fails "server without a bundle" "needs --woven-bundle" bash "$PACKAGE" server 1.2.3 --dist-dir "$WORK/dist" --out-dir "$OUT"
expect_fails "woven with a bundle" "server setup only" bash "$PACKAGE" woven 1.2.3 --woven-bundle "$WORK/bundle" --dist-dir "$WORK/dist" --out-dir "$OUT"
expect_fails "a missing license inventory" "scripts/ci/licenses.sh" \
    env GW_THIRD_PARTY_LICENSES="$WORK/none.md" bash "$PACKAGE" woven 1.2.3 --dist-dir "$WORK/dist" --out-dir "$OUT"
expect_fails "invalid version" "invalid version" bash "$PACKAGE" woven 1.2 --dist-dir "$WORK/dist" --out-dir "$OUT"
expect_fails "unknown component" "usage" bash "$PACKAGE" updater 1.2.3
expect_fails "bundle without a manifest" "no woven-bundle.json" bash "$PACKAGE" server 1.2.3 --woven-bundle "$WORK" --dist-dir "$WORK/dist" --out-dir "$OUT"

make_bundle "$WORK/listed"
rm "$WORK/listed/gameweaver-woven-1.2.3-x86_64-pc-windows-msvc.zip"
expect_fails "bundle missing a listed file" "which is not in" bash "$PACKAGE" server 1.2.3 --woven-bundle "$WORK/listed" --dist-dir "$WORK/dist" --out-dir "$OUT"

make_bundle "$WORK/unsigned"
rm "$WORK/unsigned/woven-bundle.json.minisig2"
expect_fails "unsigned bundle when a signature is required" "REQUIRE_SIGNED_BUNDLE=1" \
    env REQUIRE_SIGNED_BUNDLE=1 bash "$PACKAGE" server 1.2.3 --woven-bundle "$WORK/unsigned" --dist-dir "$WORK/dist" --out-dir "$OUT"

# Pre-releases build nothing and succeed, before any input is read.
expect_ok "pre-release is skipped" bash "$PACKAGE" woven 1.2.3-rc.1 --dist-dir "$WORK/none" --out-dir "$OUT"
if [[ -e "$OUT" ]]; then fail "a pre-release wrote output"; else pass; fi
#endregion

#region uninstaller
# The uninstaller deletes what the setup wrote and nothing else: a folder can hold files of others.
NSIS_COMMON="$NSIS_DIR/common.nsh"
# shellcheck disable=SC2016 # NSIS variables
if grep -qE '^[[:space:]]*RMDir[[:space:]]+/r[[:space:]]+"\$INSTDIR"' "$NSIS_COMMON" "$NSIS_DIR/server.nsi" "$NSIS_DIR/woven.nsi"; then
    fail "the setup or the uninstaller deletes the whole install folder"
else
    pass
fi
for setup in server woven; do
    # File "${STAGE}\<name>" in the .nsi must have a Delete "$INSTDIR\<name>" in the uninstaller.
    # shellcheck disable=SC2016 # NSIS variables
    installed="$(sed -n 's/^[[:space:]]*File "${STAGE}\\\(.*\)"$/\1/p' "$NSIS_DIR/$setup.nsi")"
    expect_eq "$setup.nsi installs files" "$([[ -n "$installed" ]] && echo yes)" "yes"
    while IFS= read -r name; do
        name="${name/#gw-$setup.exe/\${BINARY\}}"
        name="${name/#$setup.example.toml/\${COMPONENT\}.example.toml}"
        if grep -qF "Delete \"\$INSTDIR\\$name\"" "$NSIS_COMMON"; then pass; else fail "the uninstaller leaves $name of the $setup setup behind"; fi
    done <<<"$installed"
done
# shellcheck disable=SC2016 # NSIS variables
for name in install-kind uninstall.exe 'Setup\gw-setup.ps1' 'UpdateHelper\bin\$R2\gw-update-helper.exe' 'woven-bundle\*.*'; do
    if grep -qF "Delete \"\$INSTDIR\\$name\"" "$NSIS_COMMON"; then pass; else fail "the uninstaller leaves $name behind"; fi
done
# Hosts installed by 0.4.0 or older get the folder for updates only from an upgrade.
if grep -qF 'service prepare-updates' "$NSIS_DIR/woven.nsi"; then pass; else fail "an upgrade of Woven does not prepare the folder for updates"; fi
#endregion

#region compile
if ! command -v makensis >/dev/null 2>&1; then
    log_skip "makensis is not installed: the compile checks were not run"
elif ! bash "$PREFLIGHT" makensis >/dev/null 2>&1; then
    log_skip "makensis is older than NSIS_MIN_VERSION: the compile checks were not run"
else
    expect_ok "woven setups build" bash "$PACKAGE" woven 1.2.3 --dist-dir "$WORK/dist" --out-dir "$OUT"
    for arch in x86_64 aarch64; do
        file="$OUT/gameweaver-woven-1.2.3-$arch-setup.exe"
        expect_eq "woven $arch setup is a PE file" "$(head -c 2 "$file" 2>/dev/null)" "MZ"
    done
    # NSIS compresses its files, so inclusion shows in the size: 16 KiB of random bytes do not compress.
    head -c 16384 /dev/urandom >"$WORK/big-licenses.md"
    expect_ok "a setup with a large license inventory builds" \
        env GW_THIRD_PARTY_LICENSES="$WORK/big-licenses.md" bash "$PACKAGE" woven 1.2.3 --arch x86_64 --dist-dir "$WORK/dist" --out-dir "$WORK/big"
    small="$(wc -c <"$OUT/gameweaver-woven-1.2.3-x86_64-setup.exe" | tr -d ' ')"
    large="$(wc -c <"$WORK/big/gameweaver-woven-1.2.3-x86_64-setup.exe" | tr -d ' ')"
    if ((large - small >= 16000)); then pass; else fail "the setup does not carry the license inventory (sizes $small and $large)"; fi
    expect_ok "server setups build" bash "$PACKAGE" server 1.2.3 --woven-bundle "$WORK/bundle" --dist-dir "$WORK/dist" --out-dir "$OUT"
    for arch in x86_64 aarch64; do
        file="$OUT/gameweaver-server-1.2.3-$arch-setup.exe"
        expect_eq "server $arch setup is a PE file" "$(head -c 2 "$file" 2>/dev/null)" "MZ"
    done
    if [[ "$(sha256sum "$OUT/gameweaver-woven-1.2.3-x86_64-setup.exe" | cut -d' ' -f1)" == "$(sha256sum "$OUT/gameweaver-woven-1.2.3-aarch64-setup.exe" | cut -d' ' -f1)" ]]; then
        fail "the x86_64 and aarch64 setups are identical"
    else
        pass
    fi

    expect_ok "develop snapshot builds" bash "$PACKAGE" woven 0.0.0-dev+abc123456789 --arch x86_64 --dist-dir "$WORK/dist" --out-dir "$OUT"
    if [[ -f "$OUT/gameweaver-woven-0.0.0-dev.abc123456789-x86_64-setup.exe" ]]; then pass; else fail "the develop snapshot setup was not written under its version"; fi

    expect_ok "a second build" bash "$PACKAGE" woven 1.2.3 --arch x86_64 --dist-dir "$WORK/dist" --out-dir "$WORK/again"
    expect_eq "the same inputs give the same bytes" \
        "$(sha256sum "$WORK/again/gameweaver-woven-1.2.3-x86_64-setup.exe" | cut -d' ' -f1)" \
        "$(sha256sum "$OUT/gameweaver-woven-1.2.3-x86_64-setup.exe" | cut -d' ' -f1)"

    # The pipeline passes no --out-dir, so the output path is relative to the repository root, not to the .nsi directory makensis works in.
    relative="temp/package-nsis-test-$$"
    expect_ok "a setup into a relative output directory" \
        bash "$PACKAGE" woven 1.2.3 --arch x86_64 --dist-dir "$WORK/dist" --out-dir "$relative"
    if [[ -f "$GW_ROOT/$relative/gameweaver-woven-1.2.3-x86_64-setup.exe" ]]; then pass; else fail "the setup was not written to the relative output directory"; fi
    rm -rf "${GW_ROOT:?}/$relative"

    expect_fails "a missing build directory" "no build output at" bash "$PACKAGE" woven 1.2.4 --dist-dir "$WORK/empty" --out-dir "$OUT"
fi
#endregion

if ((FAILED > 0)); then
    die "$FAILED of $((PASSED + FAILED)) checks failed"
fi
log_ok "$PASSED checks passed"
