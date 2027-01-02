#!/usr/bin/env bash
# Tests of the .deb and .rpm packages built by scripts/ci/package-nfpm.sh, with stand-in
# binaries and a stand-in Woven bundle. No systemd runs in the containers, so the scripts' systemd
# branches are covered by the owner checks; everything else (files, modes, accounts, upgrade,
# downgrade, dependency rules, removal) runs here.
#
# Usage:
#   scripts/ci/test-nfpm-packages.sh keys <dir>    needs gpg; writes throwaway rpm signing keys to <dir>/keys
#   scripts/ci/test-nfpm-packages.sh build <dir>   needs nfpm and <dir>/keys; writes the test packages to <dir>
#   scripts/ci/test-nfpm-packages.sh deb <dir>     root in Ubuntu or Debian; installs from <dir>
#   scripts/ci/test-nfpm-packages.sh rpm <dir>     root in Fedora or Rocky; installs from <dir> with rpm
#                                                  signature checks on (never --nosignature)
#   scripts/ci/test-nfpm-packages.sh lint <dir>    lintian (deb) and rpmlint (rpm) when present
# The rpm packages are signed with a throwaway key made by the keys mode (Fedora has gpg); the
# build copies the checkout without target/, node_modules/, temp/ and .git/; the pipeline image
# has nfpm:
#   docker run --rm -v "$PWD:/w:ro" -v "$PWD/temp/pkgs:/out" fedora:latest bash /w/scripts/ci/test-nfpm-packages.sh keys /out
#   docker run --rm -v "$PWD:/w:ro" -v "$PWD/temp/pkgs:/out" --entrypoint bash <pipeline-web image> -c \
#     'mkdir /tmp/w && tar -C /w --exclude=./target --exclude=./web/node_modules --exclude=./temp --exclude=./.git -cf - . | tar -C /tmp/w -xf - && bash /tmp/w/scripts/ci/test-nfpm-packages.sh build /out'
#   docker run --rm -v "$PWD/temp/pkgs:/pkgs:ro" -v "$PWD:/w:ro" ubuntu:24.04 bash /w/scripts/ci/test-nfpm-packages.sh deb /pkgs
#   docker run --rm -v "$PWD/temp/pkgs:/pkgs:ro" -v "$PWD:/w:ro" fedora:latest bash /w/scripts/ci/test-nfpm-packages.sh rpm /pkgs
# Exit: 0 all passed; 1 a check failed.
# The stand-in scripts are written from single-quoted text on purpose.
# shellcheck disable=SC2016
# shellcheck source=../lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/../lib/common.sh"

readonly OLD=1.2.0 NEW=1.3.0 RC=1.4.0-rc.1
# The stand-in license inventory every package must carry unchanged.
readonly LICENSES_TEXT="stand-in third-party license inventory"
PASSED=0
FAILED=0
pass() { PASSED=$((PASSED + 1)); }
fail() {
    FAILED=$((FAILED + 1))
    log_error "$1"
}
check() { # description command...
    local description="$1"
    shift
    if "$@" >/dev/null 2>&1; then pass; else fail "$description"; fi
}
check_not() {
    local description="$1"
    shift
    if "$@" >/dev/null 2>&1; then fail "$description"; else pass; fi
}
expect_eq() { # description got want
    if [[ "$2" == "$3" ]]; then pass; else fail "$1 (got: $2; want: $3)"; fi
}
finish() {
    log_info "$PASSED passed, $FAILED failed"
    [[ "$FAILED" -eq 0 ]]
}

# Throwaway rpm signing keys: "test" signs the packages and ships in them, "other" signs one
# package that a host trusting only "test" must refuse. Never real keys; delete <dir>/keys after.
make_keys() {
    local dir="$1/keys" name
    require_cmd gpg
    mkdir -p "$dir"
    GNUPGHOME="$(mktemp -d)"
    export GNUPGHOME
    trap 'rm -rf "$GNUPGHOME"' RETURN
    for name in test other; do
        head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n' >"$dir/$name.pass"
        gpg --batch --quiet --pinentry-mode loopback --passphrase-file "$dir/$name.pass" \
            --quick-gen-key "Gameweaver rpm $name key (throwaway)" rsa3072 sign never
        gpg --batch --quiet --pinentry-mode loopback --passphrase-file "$dir/$name.pass" --armor \
            --export-secret-keys "Gameweaver rpm $name key (throwaway)" >"$dir/$name.asc"
        gpg --batch --quiet --armor --export "Gameweaver rpm $name key (throwaway)" >"$dir/$name.pub.asc"
    done
    log_ok "throwaway rpm signing keys in $dir"
}

# Signs the rpm packages of the following package-nfpm.sh calls with throwaway key $2.
use_rpm_key() { # keys-dir name
    GW_RPM_SIGNING_KEY="$(base64 -w0 <"$1/$2.asc")"
    GW_RPM_SIGNING_PASSPHRASE="$(cat "$1/$2.pass")"
    export GW_RPM_SIGNING_KEY GW_RPM_SIGNING_PASSPHRASE REQUIRE_SIGNED_RPM=1
    export GW_RPM_PUBLIC_KEY_FILE="$1/$2.pub.asc"
}

build() {
    local out="$1" work arch version keys="$1/keys"
    [[ -f "$keys/test.asc" && -f "$keys/other.asc" ]] || die "no throwaway keys in $keys; run the keys mode first"
    work="$(mktemp -d)"
    trap 'rm -rf "$work"' RETURN
    use_rpm_key "$keys" test
    mkdir -p "$work/bin" "$out"
    printf '%s\n' "$LICENSES_TEXT" >"$work/THIRD_PARTY_LICENSES.md"
    export GW_THIRD_PARTY_LICENSES="$work/THIRD_PARTY_LICENSES.md"
    cat >"$work/bin/gw-server" <<'SH'
#!/bin/sh
if [ "$1" = secrets ]; then
    while [ $# -gt 0 ]; do [ "$1" = --out ] && out=$2; shift; done
    head -c 32 /dev/urandom >"$out"
    exit 0
fi
echo "gw-server $GW_STAND_IN_VERSION"
SH
    for name in gw-woven gw-shim gw-update-helper; do
        printf '#!/bin/sh\necho "%s stand-in"\n' "$name" >"$work/bin/$name"
    done
    chmod 0755 "$work/bin/"*
    export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-1700000000}"
    for version in "$OLD" "$NEW" "$RC"; do
        mkdir -p "$work/bundle-$version"
        printf '{\n  "artifacts": {\n    "w": { "url": "woven-%s.tar.gz", "sha256": "0", "size": 1 }\n  }\n}\n' "$version" \
            >"$work/bundle-$version/woven-bundle.json"
        echo "bundle $version" >"$work/bundle-$version/woven-$version.tar.gz"
        echo signature >"$work/bundle-$version/woven-bundle.json.minisig2"
        for arch in x86_64 aarch64; do
            for component in update-helper woven; do
                bash "$GW_ROOT/scripts/ci/package-nfpm.sh" "$component" "$arch" "$version" \
                    --bin-dir "$work/bin" --out-dir "$out" >/dev/null
            done
            bash "$GW_ROOT/scripts/ci/package-nfpm.sh" server "$arch" "$version" \
                --bin-dir "$work/bin" --out-dir "$out" --woven-bundle "$work/bundle-$version" >/dev/null
        done
    done
    # The same package signed by a key no host trusts.
    use_rpm_key "$keys" other
    bash "$GW_ROOT/scripts/ci/package-nfpm.sh" woven x86_64 "$NEW" --bin-dir "$work/bin" \
        --out-dir "$out/foreign" --format rpm >/dev/null
    log_ok "packages in $out"
}

# Shared by both formats: what an installed system must look like.
mode_of() { stat -c '%a %U:%G' "$1"; }

check_installed() { # kind version
    local kind="$1" version="$2"
    expect_eq "install kind" "$(cat /usr/lib/gameweaver/install-kind)" "$kind"
    expect_eq "gw-server mode" "$(mode_of /usr/bin/gw-server)" "755 root:root"
    expect_eq "gw-shim mode" "$(mode_of /usr/libexec/gameweaver/gw-shim)" "755 root:root"
    expect_eq "helper mode" "$(mode_of /usr/libexec/gameweaver/gw-update-helper)" "755 root:root"
    expect_eq "server config" "$(mode_of /etc/gameweaver/server.toml)" "640 root:gameweaver"
    expect_eq "server config dir" "$(mode_of /etc/gameweaver)" "750 root:gameweaver"
    expect_eq "kek" "$(mode_of /etc/gameweaver/kek)" "400 gameweaver:gameweaver"
    expect_eq "woven config" "$(mode_of /etc/gameweaver-woven/woven.toml)" "640 root:gameweaver-woven"
    expect_eq "woven config dir" "$(mode_of /etc/gameweaver-woven)" "755 root:root"
    expect_eq "servers dir" "$(mode_of /srv/gameweaver-woven/servers)" "2750 gameweaver-woven:gameweaver-game"
    expect_eq "bundle dir" "$(mode_of /usr/share/gameweaver/woven-bundle)" "755 root:root"
    expect_eq "bundle file" "$(mode_of "/usr/share/gameweaver/woven-bundle/woven-$version.tar.gz")" "644 root:root"
    check "gameweaver-woven is in gameweaver-game" bash -c 'id -nG gameweaver-woven | tr " " "\n" | grep -qx gameweaver-game'
    for account in gameweaver gameweaver-woven gameweaver-game gameweaver-steam; do
        check "account $account has no login shell" bash -c "getent passwd $account | grep -Eq ':/(usr/)?sbin/nologin\$'"
    done
    local unit
    for unit in gameweaver-server gameweaver-woven gameweaver-update@ gw-game@ gw-steam@; do
        check "$unit.service is installed" test -f "/usr/lib/systemd/system/$unit.service"
    done
    check "gw-steam.socket is installed" test -f /usr/lib/systemd/system/gw-steam.socket
    local package
    for package in server woven update-helper; do
        expect_eq "$package license inventory mode" "$(mode_of "/usr/share/doc/gameweaver-$package/THIRD_PARTY_LICENSES.md")" "644 root:root"
        expect_eq "$package license inventory" "$(cat "/usr/share/doc/gameweaver-$package/THIRD_PARTY_LICENSES.md")" "$LICENSES_TEXT"
    done
    check "server unit names /usr/bin" grep -qx 'ExecStart=/usr/bin/gw-server run --config /etc/gameweaver/server.toml' /usr/lib/systemd/system/gameweaver-server.service
    check "woven unit names /usr/bin" grep -qx 'ExecStart=/usr/bin/gw-woven run' /usr/lib/systemd/system/gameweaver-woven.service
    check "game unit names the shim" grep -q '^ExecStart=/usr/libexec/gameweaver/gw-shim ' /usr/lib/systemd/system/gw-game@.service
    check "steam unit names /usr/bin" grep -qx 'ExecStart=/usr/bin/gw-woven steam-task' /usr/lib/systemd/system/gw-steam@.service
    check "helper unit names the helper" grep -qx 'ExecStart=/usr/libexec/gameweaver/gw-update-helper run --component %i' /usr/lib/systemd/system/gameweaver-update@.service
    check_not "no unit names /opt outside a comment" bash -c "grep -hv '^[[:space:]]*#' /usr/lib/systemd/system/gameweaver-*.service /usr/lib/systemd/system/gw-* | grep -q /opt/gameweaver"
    local rule
    for rule in 50-gameweaver-woven 60-gameweaver-update-server 60-gameweaver-update-woven; do
        expect_eq "$rule" "$(mode_of "/usr/share/polkit-1/rules.d/$rule.rules")" "644 root:root"
    done
    check "tmpfiles file is installed" test -f /usr/lib/tmpfiles.d/gameweaver-steam.conf
    expect_eq "gw-server version" "$(GW_STAND_IN_VERSION=$version /usr/bin/gw-server)" "gw-server $version"
}

check_conflicts_free() { # package-file...
    # Both component packages and the helper package own no path in common except directories.
    local listing dup
    listing="$("$@")"
    dup="$(grep -v '/$' <<<"$listing" | sort | uniq -d)"
    expect_eq "no file is in two packages" "$dup" ""
}

run_deb() {
    local dir; dir="$(realpath -- "$1")"
    pkg() { printf '%s/gameweaver-%s-%s-amd64.deb' "$dir" "$1" "$2"; }
    export DEBIAN_FRONTEND=noninteractive
    # The Ubuntu container image excludes /usr/share/doc from every install; drop that so the
    # license inventory under /usr/share/doc is unpacked as it is on a normal system.
    rm -f /etc/dpkg/dpkg.cfg.d/excludes
    apt-get update -qq >/dev/null
    log_info "install $OLD with apt"
    apt-get install -y -qq "$(pkg update-helper "$OLD")" "$(pkg woven "$OLD")" "$(pkg server "$OLD")" >/dev/null ||
        fail "apt-get could not install the $OLD packages"
    check_installed deb "$OLD"
    check "server.toml is written from the example" cmp /usr/share/gameweaver/server.example.toml /etc/gameweaver/server.toml
    check_not "server.toml is not a conffile" bash -c "dpkg-query -W -f '\${Conffiles}' gameweaver-server | grep -F server.toml"
    check "dpkg -L lists the bundle" bash -c "dpkg -L gameweaver-server | grep -qx /usr/share/gameweaver/woven-bundle/woven-$OLD.tar.gz"
    check_conflicts_free bash -c "for p in update-helper woven server; do dpkg-deb -c $dir/gameweaver-\$p-$OLD-amd64.deb | awk '{print \$6}'; done"
    check "enabled server" test -L /etc/systemd/system/multi-user.target.wants/gameweaver-server.service
    check "enabled woven" test -L /etc/systemd/system/multi-user.target.wants/gameweaver-woven.service
    local kek_hash
    kek_hash="$(sha256sum /etc/gameweaver/kek)"
    echo '# edited by the administrator' >>/etc/gameweaver/server.toml
    echo '# edited by the administrator' >>/etc/gameweaver-woven/woven.toml

    log_info "a running process survives a Woven upgrade"
    sleep 600 &
    local sleeper=$!
    log_info "upgrade to $NEW with dpkg -i, as the update helper does"
    dpkg -i "$(pkg update-helper "$NEW")" "$(pkg woven "$NEW")" >/dev/null || fail "dpkg -i woven $NEW"
    dpkg -i "$(pkg update-helper "$NEW")" "$(pkg server "$NEW")" >/dev/null || fail "dpkg -i server $NEW"
    check "the process kept running" kill -0 "$sleeper"
    kill "$sleeper" 2>/dev/null || true
    check_installed deb "$NEW"
    expect_eq "config kept" "$(tail -n 1 /etc/gameweaver/server.toml)" "# edited by the administrator"
    expect_eq "woven config kept" "$(tail -n 1 /etc/gameweaver-woven/woven.toml)" "# edited by the administrator"
    expect_eq "kek kept" "$(sha256sum /etc/gameweaver/kek)" "$kek_hash"
    check_not "the old bundle file is gone" test -e "/usr/share/gameweaver/woven-bundle/woven-$OLD.tar.gz"
    expect_eq "server version" "$(dpkg-query -W -f '${Version}' gameweaver-server)" "$NEW"

    log_info "a newer helper with an older Woven"
    dpkg -i "$(pkg update-helper "$RC")" >/dev/null || fail "dpkg -i helper $RC"
    expect_eq "helper version" "$(dpkg-query -W -f '${Version}' gameweaver-update-helper)" "${RC/-/\~}"
    expect_eq "woven stays" "$(dpkg-query -W -f '${Version}' gameweaver-woven)" "$NEW"
    check "dpkg --audit is clean" bash -c '[ -z "$(dpkg --audit)" ]'
    log_info "downgrade the server package only, keeping the newer helper"
    dpkg -i "$(pkg server "$OLD")" >/dev/null || fail "dpkg -i server $OLD (downgrade)"
    expect_eq "server rolled back" "$(dpkg-query -W -f '${Version}' gameweaver-server)" "$OLD"
    expect_eq "helper kept" "$(dpkg-query -W -f '${Version}' gameweaver-update-helper)" "${RC/-/\~}"
    check "the bundle matches the rolled back server" test -f "/usr/share/gameweaver/woven-bundle/woven-$OLD.tar.gz"
    check "a package pins the helper at its own version" bash -c "dpkg-deb -f $(pkg server "$RC") Depends | grep -F 'gameweaver-update-helper (>= ${RC/-/\~})'"
    check "a pre-release sorts before its release" dpkg --compare-versions "${RC/-/\~}" lt 1.4.0

    log_info "remove and purge"
    dpkg -r gameweaver-server gameweaver-woven gameweaver-update-helper >/dev/null || fail "dpkg -r"
    check_not "binaries are gone" test -e /usr/bin/gw-server
    check_not "the license inventory is gone" test -e /usr/share/doc/gameweaver-server/THIRD_PARTY_LICENSES.md
    check_not "units are gone" test -e /usr/lib/systemd/system/gameweaver-server.service
    check_not "the bundle is gone" test -e /usr/share/gameweaver/woven-bundle
    check "config stays after remove" test -f /etc/gameweaver/server.toml
    check "kek stays after remove" test -f /etc/gameweaver/kek
    check "accounts stay after remove" getent passwd gameweaver
    dpkg -P gameweaver-server gameweaver-woven gameweaver-update-helper >/dev/null || fail "dpkg -P"
    check_not "conffile is gone after purge" test -e /etc/gameweaver/server.toml
    check "kek stays after purge" test -f /etc/gameweaver/kek
    expect_eq "no package left installed" "$(dpkg -l 'gameweaver-*' 2>/dev/null | grep -c '^ii' || true)" "0"
}

run_rpm() {
    # The packages are signed with the throwaway "test" key and ship its public half, which their
    # %post imports; every rpm call below checks signatures as the update helper does (rpm 6 on
    # Fedora enforces them by default). A package signed with the "other" key must be refused.
    # --replacepkgs lets the helper package, already at the new version after a Woven update, be
    # passed again: without it rpm refuses the whole transaction as "already installed".
    local dir; dir="$(realpath -- "$1")"
    pkg() { printf '%s/gameweaver-%s-%s-x86_64.rpm' "$dir" "$1" "$2"; }
    check_not "a signed package does not verify before its key is imported" rpm -K "$(pkg update-helper "$OLD")"
    dnf install -y -q "$(pkg update-helper "$OLD")" "$(pkg woven "$OLD")" "$(pkg server "$OLD")" >/dev/null ||
        fail "dnf could not install the $OLD packages"
    # The %post import runs once the transaction has released the keyring lock; wait for its job
    # to finish (bounded), because a running import briefly holds the keyring lock.
    local waited=0
    until [[ ! -d /run/gameweaver-rpm-key-import || "$waited" -ge 60 ]]; do
        sleep 1
        waited=$((waited + 1))
    done
    check_installed rpm "$OLD"
    local name
    for name in server woven update-helper; do
        expect_eq "$name ships the signing key" "$(mode_of "/usr/share/gameweaver/rpm-gpg/gameweaver-$name.asc")" "644 root:root"
    done
    local file
    for file in "$dir"/*.rpm; do
        check "rpm -K reports the signature of $(basename "$file") OK after the %post import" rpm -K "$file"
    done
    check_not "rpm -K refuses a package signed by another key" rpm -K "$dir/foreign/gameweaver-woven-$NEW-x86_64.rpm"
    check_not "rpm -U refuses a package signed by another key" rpm -U --test "$dir/foreign/gameweaver-woven-$NEW-x86_64.rpm"
    check "re-importing a key that is already present succeeds" rpmkeys --import /usr/share/gameweaver/rpm-gpg/gameweaver-server.asc
    local kek_hash
    kek_hash="$(sha256sum /etc/gameweaver/kek)"
    echo '# edited by the administrator' >>/etc/gameweaver/server.toml
    echo '# edited by the administrator' >>/etc/gameweaver-woven/woven.toml
    rpm -U --replacepkgs "$(pkg update-helper "$NEW")" "$(pkg woven "$NEW")" || fail "rpm -U woven $NEW"
    rpm -U --replacepkgs "$(pkg update-helper "$NEW")" "$(pkg server "$NEW")" || fail "rpm -U server $NEW"
    check_installed rpm "$NEW"
    expect_eq "config kept" "$(tail -n 1 /etc/gameweaver/server.toml)" "# edited by the administrator"
    expect_eq "kek kept" "$(sha256sum /etc/gameweaver/kek)" "$kek_hash"
    check_not "the old bundle file is gone" test -e "/usr/share/gameweaver/woven-bundle/woven-$OLD.tar.gz"
    expect_eq "rpm version" "$(rpm -q --qf '%{VERSION}' gameweaver-server)" "$NEW"
    rpm -U --replacepkgs "$(pkg update-helper "$RC")" || fail "rpm -U helper $RC"
    check "woven's helper requirement holds" rpm -V --nofiles gameweaver-woven
    rpm -U --oldpackage --replacepkgs "$(pkg server "$OLD")" || fail "rpm -U --oldpackage server $OLD"
    expect_eq "server rolled back" "$(rpm -q --qf '%{VERSION}' gameweaver-server)" "$OLD"
    expect_eq "helper kept" "$(rpm -q --qf '%{VERSION}' gameweaver-update-helper)" "${RC/-/\~}"
    rpm -e gameweaver-server gameweaver-woven gameweaver-update-helper || fail "rpm -e"
    check_not "binaries are gone" test -e /usr/bin/gw-server
    check "an edited config is kept as .rpmsave after erase" test -f /etc/gameweaver/server.toml.rpmsave
}

run_lint() {
    local dir="$1" file
    if command -v lintian >/dev/null 2>&1; then
        for file in "$dir"/*-"$NEW"-amd64.deb "$dir"/*-"$NEW"-arm64.deb; do
            lintian --fail-on error "$file" || fail "lintian reports errors in $file"
        done
    else
        log_skip "lintian is not installed"
    fi
    if command -v rpmlint >/dev/null 2>&1; then
        for file in "$dir"/*-"$NEW"-x86_64.rpm "$dir"/*-"$NEW"-aarch64.rpm; do
            rpmlint "$file" || fail "rpmlint reports errors in $file"
        done
    else
        log_skip "rpmlint is not installed"
    fi
}

[[ $# -eq 2 ]] || die "usage: scripts/ci/test-nfpm-packages.sh keys|build|deb|rpm|lint <dir>"
case "$1" in
    keys) make_keys "$2" ;;
    build) build "$2" ;;
    deb) run_deb "$2" ;;
    rpm) run_rpm "$2" ;;
    lint) run_lint "$2" ;;
    *) die "unknown mode $1" ;;
esac
[[ "$1" == build || "$1" == keys ]] || finish
