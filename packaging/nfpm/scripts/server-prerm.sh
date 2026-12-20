#!/bin/sh
# gameweaver-server prerm (deb, rpm %preun). Stops and disables the service only when the
# package is removed, never on an upgrade.
set -eu
# @COMMON@

gw_is_removal "$1" || exit 0

if gw_systemd_running; then
    systemctl stop gameweaver-server.service || true
fi
systemctl disable gameweaver-server.service >/dev/null 2>&1 || true
exit 0
