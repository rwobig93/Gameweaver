#!/bin/sh
# gameweaver-update-helper postinst (deb "configure", rpm %post). Idempotent; downloads nothing.
# Only rpm has work here: it imports the package signing key the helper's rpm -U runs check.
set -eu
# @COMMON@

gw_is_configure "$1" || exit 0
gw_import_rpm_key "$1" /usr/share/gameweaver/rpm-gpg/gameweaver-update-helper.asc
exit 0
