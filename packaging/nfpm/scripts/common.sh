# shellcheck shell=sh
# Shared by the maintainer scripts. scripts/ci/package-nfpm.sh inlines this file at the
# "# @COMMON@" line of each script, because a package carries its scripts as standalone files.
# The helpers mirror packaging/linux/install.sh so a package and the tarball create the same
# accounts and directories.

gw_say() { printf '%s\n' "$*"; }
gw_fail() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

# deb passes "configure <previous version>" (empty on a first install), rpm the number of
# installed instances after the transaction (1 first install, 2 or more upgrade).
gw_is_configure() {
    case "$1" in
    configure | 1 | 2) return 0 ;;
    *) return 1 ;;
    esac
}

gw_is_upgrade() {
    case "$1" in
    configure) [ -n "${2:-}" ] ;;
    1) return 1 ;;
    [2-9]) return 0 ;;
    *) return 1 ;;
    esac
}

# deb prerm: "remove" or "deconfigure" removes the package, "upgrade" and "failed-upgrade"
# replace it. rpm preun: 0 removes the package, 1 or more upgrades it.
gw_is_removal() {
    case "$1" in
    remove | deconfigure | 0) return 0 ;;
    *) return 1 ;;
    esac
}

gw_systemd_running() { [ -d /run/systemd/system ]; }

# The port of http.bind in a server.toml, or the default when the file does not set it.
gw_web_port() {
    # file
    port=$(sed -n "/^\[http\]/,/^\[/s/^[[:space:]]*bind[[:space:]]*=[[:space:]]*[\"'][^\"']*:\([0-9]\{1,5\}\)[\"'].*/\1/p" "$1" 2>/dev/null) || port=''
    printf '%s' "${port:-7080}"
}

gw_add_account() {
    # name
    if getent passwd "$1" >/dev/null 2>&1; then
        return 0
    fi
    shell=/usr/sbin/nologin
    [ -x "$shell" ] || shell=/sbin/nologin
    useradd --system --user-group --no-create-home --home-dir /nonexistent --shell "$shell" "$1" ||
        gw_fail "cannot create the system account $1"
    gw_say "Created the system account $1"
}

gw_ensure_dir() {
    # dir mode owner group
    if [ -L "$1" ]; then
        gw_fail "$1 is a symbolic link; refusing to use it"
    fi
    mkdir -p -- "$1"
    chown "$3:$4" "$1"
    chmod "$2" "$1"
}

gw_reload() {
    if gw_systemd_running; then systemctl daemon-reload || true; fi
}

# Package updates roll back by reinstalling the installed package, which a maintainer script
# cannot keep because it never sees the package file.
gw_rollback_hint() {
    # component
    gw_say "Updates from the web app roll back by reinstalling this package; unless install.sh installed it, keep a verified copy with:"
    gw_say "  sudo /usr/libexec/gameweaver/gw-update-helper seed-package --component $1 --package <this package> --sums SHA256SUMS"
}

# rpm %post on a first install only (rpm passes 1, deb "configure"): trust the release rpm signing
# key the package ships, so the update helper's later `rpm -U` runs verify package signatures. rpm
# holds its keyring lock for the whole transaction (rpm 6 refuses an import from %post and
# %posttrans), so one detached job per transaction (the /run marker directory) retries the import
# every second for up to ten minutes and stops at the first success. Upgrades import nothing: a
# release that changes the rpm key must say so in its upgrade notes.
gw_import_rpm_key() {
    # first-argument key-file
    [ "$1" = 1 ] || return 0
    [ -f "$2" ] && command -v rpmkeys >/dev/null 2>&1 || return 0
    gw_say "The package signing key $2 is imported into the rpm keyring when this transaction ends; if updates later report NOKEY, run: rpm --import $2"
    mkdir /run/gameweaver-rpm-key-import 2>/dev/null || return 0
    gw_detach sh -c 'i=0; while [ "$i" -lt 600 ]; do rpmkeys --import "$1" && break; i=$((i + 1)); sleep 1; done; rmdir /run/gameweaver-rpm-key-import' gw-import-key "$2"
}

# Runs a command in its own session with no terminal or output, so the package manager does not
# wait for it.
gw_detach() {
    if command -v setsid >/dev/null 2>&1; then
        setsid "$@" </dev/null >/dev/null 2>&1 &
    else
        "$@" </dev/null >/dev/null 2>&1 &
    fi
}
