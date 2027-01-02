#!/bin/sh
# postrm shared by all three packages (deb, rpm %postun). Reloads systemd after units are
# removed. Configuration, data and the accounts are kept on every removal; purge them by hand,
# except server.toml on a deb purge.
set -eu
# @COMMON@

# The deb postinst writes server.toml, so a purge of the server package removes it here.
if [ "$1" = purge ] && [ "${DPKG_MAINTSCRIPT_PACKAGE:-}" = gameweaver-server ]; then
    rm -f /etc/gameweaver/server.toml
fi

case "$1" in
remove | purge | upgrade | 0 | [1-9]) gw_reload ;;
*) exit 0 ;;
esac
exit 0
