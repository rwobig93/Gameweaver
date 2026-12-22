#!/bin/sh
# gameweaver-woven postinst (deb "configure", rpm %post). Idempotent; downloads nothing.
set -eu
# @COMMON@

gw_is_configure "$1" || exit 0
gw_import_rpm_key "$1" /usr/share/gameweaver/rpm-gpg/gameweaver-woven.asc

gw_add_account gameweaver-woven
gw_add_account gameweaver-game
gw_add_account gameweaver-steam
usermod -aG gameweaver-game gameweaver-woven

# The packaged config is root:root so that no group has to exist while files unpack.
gw_ensure_dir /etc/gameweaver-woven 0755 root root
if [ -f /etc/gameweaver-woven/woven.toml ]; then
    chgrp gameweaver-woven /etc/gameweaver-woven/woven.toml
    chmod 0640 /etc/gameweaver-woven/woven.toml
fi
gw_ensure_dir /srv/gameweaver-woven 0755 root root
gw_ensure_dir /srv/gameweaver-woven/servers 2750 gameweaver-woven gameweaver-game
systemd-tmpfiles --create /usr/lib/tmpfiles.d/gameweaver-steam.conf || true

gw_reload
if gw_is_upgrade "$@"; then
    # Only Woven itself: gw-game@ instances run on in their own units with the same processes.
    if gw_systemd_running; then systemctl try-restart gameweaver-woven.service || true; fi
else
    if gw_systemd_running; then
        systemctl enable --now gw-steam.socket >/dev/null 2>&1 || true
    else
        systemctl enable gw-steam.socket >/dev/null 2>&1 || true
    fi
    systemctl enable gameweaver-woven.service >/dev/null 2>&1 ||
        gw_say "warning: could not enable gameweaver-woven.service; run: systemctl enable gameweaver-woven"
    gw_say "Installed. Enroll this host with the command from the server's Add host dialog:"
    gw_say "  sudo /usr/bin/gw-woven enroll --server <url> --ca-sha256 <fingerprint>"
    gw_say "then start Woven with: systemctl start gameweaver-woven"
    gw_rollback_hint woven
fi
exit 0
