#!/bin/sh
# gameweaver-woven prerm (deb, rpm %preun). On removal it stops Woven and every game server
# unit; on an upgrade it touches nothing, so game servers keep running.
set -eu
# @COMMON@

gw_is_removal "$1" || exit 0

if gw_systemd_running; then
    games=$(systemctl list-units 'gw-game@*' --plain --no-legend --no-pager --all 2>/dev/null |
        awk '{ print $1 }') || games=
    if [ -n "$games" ]; then
        gw_say "Removing gameweaver-woven stops the running game servers:"
        for unit in $games; do
            gw_say "  stopping $unit"
            systemctl stop "$unit" || true
        done
    fi
    systemctl stop gameweaver-woven.service || true
    systemctl stop 'gw-steam@*.service' gw-steam.socket 2>/dev/null || true
fi
systemctl disable gameweaver-woven.service gw-steam.socket >/dev/null 2>&1 || true
exit 0
