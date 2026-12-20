#!/bin/sh
# postrm shared by all three packages (deb, rpm %postun). Reloads systemd after units are
# removed. Configuration, data and the accounts are kept on every removal; purge them by hand.
set -eu
# @COMMON@

case "$1" in
remove | purge | upgrade | 0 | [1-9]) gw_reload ;;
*) exit 0 ;;
esac
exit 0
