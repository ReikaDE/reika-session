#!/bin/sh
# SPDX-FileCopyrightText: 2026 ReikaDE contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Checks the installed reika-session package: its files, and that the
# program runs (`--version`). reika-desktop has no files to check. CI runs
# it after installing the packages; ROOT checks a package unpacked
# elsewhere.
set -eu
root=${ROOT:-}

for file in usr/bin/reika-session usr/share/wayland-sessions/reika.desktop \
    usr/lib/systemd/user/reika-session.target usr/lib/systemd/user/reika-shell.service \
    usr/lib/systemd/user/reika-tray.service usr/lib/systemd/user/reika-idle.service usr/share/xdg-desktop-portal/reika-portals.conf \
    usr/share/reika/dconf/profile usr/share/reika/comp/config.toml \
    usr/share/licenses/reika-session/GPL-3.0-or-later.txt; do
    [ -e "$root/$file" ] || { echo "missing: /$file" >&2; exit 1; }
done
version=$("$root/usr/bin/reika-session" --version)
case "$version" in
    "reika-session "*) ;;
    *) echo "reika-session --version said: $version" >&2; exit 1 ;;
esac
echo "reika-session: the files are there; $version runs"
