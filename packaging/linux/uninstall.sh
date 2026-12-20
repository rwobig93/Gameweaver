#!/bin/sh
# Gameweaver uninstaller for Linux (systemd).
#
#   sudo sh uninstall.sh server|woven [--purge] [--yes] [--dry-run]
#
# Stops the component, removes its units, polkit rules, binaries and links, and keeps data and
# configuration. For Woven it first lists the running game server units (gw-game@*) and stops
# them after confirmation. --purge also deletes data, configuration and the system accounts
# (for the server that includes the key-encryption key, so encrypted secrets are lost).
# --dry-run prints what would be removed and changes nothing.
set -eu
case $- in *x*) set +x ;; esac

# GW_INSTALL_ROOT puts every path under a prefix and skips systemd and accounts (tests only).
P=${GW_INSTALL_ROOT:-}
OPT=$P/opt/gameweaver
UNIT_DIR=$P/etc/systemd/system
RULES_DIR=$P/etc/polkit-1/rules.d
TMPFILES_DIR=$P/etc/tmpfiles.d
LOCAL_BIN=$P/usr/local/bin

COMPONENT=''
PURGE=0
YES=0
DRY=0

say() { printf '%s\n' "$*"; }
die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

for arg in "$@"; do
    case $arg in
    server | woven)
        [ -z "$COMPONENT" ] || die "the component is given once"
        COMPONENT=$arg
        ;;
    --purge) PURGE=1 ;;
    --yes | -y) YES=1 ;;
    --dry-run) DRY=1 ;;
    -h | --help)
        sed -n '2,/^set -eu/p' "$0" | sed -e '/^set -eu/d' -e 's/^# \{0,1\}//'
        exit 0
        ;;
    *) die "unknown argument: $arg" ;;
    esac
done
[ -n "$COMPONENT" ] || die "name the component: uninstall.sh server|woven"
if [ -z "$P" ]; then
    [ "$(id -u)" -eq 0 ] || die "run as root (for example with sudo)"
fi

real() { [ -z "$P" ] && [ "$DRY" -eq 0 ]; }

# Runs or, for --dry-run, prints a command.
act() {
    if [ "$DRY" -eq 1 ]; then
        say "would run: $*"
    else
        "$@"
    fi
}

remove() {
    if [ -e "$1" ] || [ -L "$1" ]; then
        if [ "$DRY" -eq 1 ]; then
            say "would remove: $1"
        else
            rm -rf -- "$1"
        fi
    fi
}

confirm() {
    [ "$YES" -eq 0 ] || return 0
    [ "$DRY" -eq 0 ] || return 0
    (: </dev/tty) 2>/dev/null || die "no terminal to ask on; pass --yes"
    printf '%s [y/N] ' "$1" >&2
    answer=''
    IFS= read -r answer </dev/tty || true
    case $answer in
    y | Y | yes | YES) return 0 ;;
    esac
    die "cancelled"
}

other_installed() {
    if [ "$COMPONENT" = server ]; then
        [ -e "$OPT/bin/gw-woven" ]
    else
        [ -e "$OPT/bin/gw-server" ]
    fi
}

game_units() {
    [ -z "$P" ] || return 0
    systemctl list-units 'gw-game@*' --plain --no-legend --no-pager --all 2>/dev/null | awk '{ print $1 }'
}

stop_games() {
    units=$(game_units || true)
    if [ -n "$units" ]; then
        say "Running game server units:"
        printf '%s\n' "$units" | sed 's/^/  /'
        confirm "Stop these game servers and uninstall Woven?"
        printf '%s\n' "$units" | while IFS= read -r unit; do
            [ -n "$unit" ] || continue
            act systemctl stop "$unit"
        done
    else
        confirm "Uninstall Woven?"
    fi
}

purge_list() {
    if [ "$COMPONENT" = server ]; then
        say "  $P/var/lib/gameweaver (database, backups, spool)"
        say "  $P/var/log/gameweaver"
        say "  $P/etc/gameweaver (configuration and the key-encryption key: secrets become unrecoverable)"
        say "  the account gameweaver"
    else
        say "  $P/var/lib/gameweaver-woven (host identity, backups)"
        say "  $P/var/lib/gameweaver-steam"
        say "  $P/srv/gameweaver-woven (game servers and their files)"
        say "  $P/etc/gameweaver-woven"
        say "  the accounts gameweaver-woven, gameweaver-steam and gameweaver-game"
    fi
}

if [ "$COMPONENT" = woven ]; then
    stop_games
else
    confirm "Uninstall the Gameweaver server?"
fi
if [ "$PURGE" -eq 1 ]; then
    say "--purge deletes:"
    purge_list
    confirm "Delete all of the above permanently?"
fi

unit=gameweaver-$COMPONENT.service
if real; then
    systemctl disable --now "$unit" 2>/dev/null || true
    if [ "$COMPONENT" = woven ]; then
        systemctl disable --now gw-steam.socket 2>/dev/null || true
    fi
else
    say "would run: systemctl disable --now $unit"
fi

remove "$UNIT_DIR/$unit"
remove "$RULES_DIR/60-gameweaver-update-$COMPONENT.rules"
remove "$LOCAL_BIN/gw-$COMPONENT"
remove "$OPT/bin/gw-$COMPONENT"
if [ "$COMPONENT" = woven ]; then
    remove "$UNIT_DIR/gw-game@.service"
    remove "$UNIT_DIR/gw-steam.socket"
    remove "$UNIT_DIR/gw-steam@.service"
    remove "$RULES_DIR/50-gameweaver-woven.rules"
    remove "$TMPFILES_DIR/gameweaver-steam.conf"
    remove "$OPT/libexec/gw-shim"
else
    remove "$OPT/share/woven-bundle"
    remove "$OPT/share/woven-bundle.install-new"
    remove "$OPT/share/woven-bundle.install-old"
fi
if ! other_installed; then
    remove "$UNIT_DIR/gameweaver-update@.service"
    remove "$OPT/libexec/gw-update-helper"
    remove "$OPT/install-kind"
    for dir in "$OPT/bin" "$OPT/libexec" "$OPT/share" "$OPT"; do
        if [ -d "$dir" ] && [ "$DRY" -eq 0 ]; then rmdir "$dir" 2>/dev/null || true; fi
    done
fi
if real; then systemctl daemon-reload; fi

if [ "$PURGE" -eq 1 ]; then
    if [ "$COMPONENT" = server ]; then
        remove "$P/var/lib/gameweaver"
        remove "$P/var/log/gameweaver"
        remove "$P/etc/gameweaver"
        remove "$P/var/lib/gameweaver-update/server"
        remove "$P/var/lib/gameweaver-update/status/server.json"
        if real; then userdel gameweaver 2>/dev/null || true; fi
    else
        remove "$P/var/lib/gameweaver-woven"
        remove "$P/var/lib/gameweaver-steam"
        remove "$P/srv/gameweaver-woven"
        remove "$P/etc/gameweaver-woven"
        remove "$P/var/lib/gameweaver-update/woven"
        remove "$P/var/lib/gameweaver-update/status/woven.json"
        if real; then
            userdel gameweaver-woven 2>/dev/null || true
            userdel gameweaver-steam 2>/dev/null || true
            userdel gameweaver-game 2>/dev/null || true
        fi
    fi
    if ! other_installed && [ "$DRY" -eq 0 ]; then
        rmdir "$P/var/lib/gameweaver-update/status" "$P/var/lib/gameweaver-update" 2>/dev/null || true
    fi
    say "Removed $COMPONENT and its data."
else
    say "Removed $COMPONENT. Data and configuration were kept (use --purge to delete them)."
fi
