#!/bin/sh
# gameweaver-server postinst (deb "configure", rpm %post). Idempotent; downloads nothing.
set -eu
# @COMMON@

gw_is_configure "$1" || exit 0
gw_import_rpm_key "$1" /usr/share/gameweaver/rpm-gpg/gameweaver-server.asc

gw_add_account gameweaver
# The packaged config is root:root so that no group has to exist while files unpack.
gw_ensure_dir /etc/gameweaver 0750 root gameweaver
if [ -f /etc/gameweaver/server.toml ]; then
    chgrp gameweaver /etc/gameweaver/server.toml
    chmod 0640 /etc/gameweaver/server.toml
fi

if [ ! -e /etc/gameweaver/kek ]; then
    (
        umask 0077
        /usr/bin/gw-server secrets init-kek --config /etc/gameweaver/server.toml \
            --out /etc/gameweaver/kek >/dev/null
    ) || gw_fail "cannot create the key-encryption key"
    chown gameweaver:gameweaver /etc/gameweaver/kek
    chmod 0400 /etc/gameweaver/kek
    gw_say "Created the key-encryption key /etc/gameweaver/kek; back it up apart from database backups"
fi

gw_reload
if gw_is_upgrade "$@"; then
    # Only this component's unit; the helper of a self-update starts it again if it is stopped.
    if gw_systemd_running; then systemctl try-restart gameweaver-server.service || true; fi
else
    systemctl enable gameweaver-server.service >/dev/null 2>&1 ||
        gw_say "warning: could not enable gameweaver-server.service; run: systemctl enable gameweaver-server"
    gw_say "Installed. Edit /etc/gameweaver/server.toml, then start with: systemctl start gameweaver-server"
    gw_say "Open http://127.0.0.1:8080; the first-run setup token is in /var/lib/gameweaver/setup-token"
    gw_rollback_hint server
fi
exit 0
