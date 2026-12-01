#!/bin/bash
# SPDX-FileCopyrightText: 2026 ReikaDE contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Tests reika-session with a private `systemd --user` and dbus-broker, in a
# sandbox that the real ones cannot be reached from: its own /run, home,
# processes, and network. Arguments are names of cases (default: all).
#
# The private systemd needs a cgroup that it may change. It gets a scope of
# its own, and sees nothing else. (Given the one this is started from, it
# would move the processes there.) Nothing else is asked of the real one.
#
# REIKA_COMP is the compositor for the cases with a real one (default: the
# debug build beside this repository; without one, they are skipped).
set -e
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)

if [ "$1" != --in-scope ]; then
  cargo build --locked --manifest-path "$repo/Cargo.toml"
  exec systemd-run --user --scope --quiet --collect -p Delegate=yes \
    --unit="reika-sandbox-$$" -- "$here/run.sh" --in-scope "$@"
fi
shift

cgroup=/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)
case $cgroup in
  */reika-sandbox-*.scope) ;;
  *) echo "Not in a scope of its own: $cgroup" >&2; exit 1 ;;
esac
runtime=/run/user/$(id -u)
real=()
comp=${REIKA_COMP:-$repo/../reika-comp/target/debug/reika-comp}
if [ -x "$comp" ]; then
  real=(--ro-bind "$comp" /reika-comp --ro-bind "$repo/../reika-comp/tests/data/theme" /theme)
fi

# Programs that crash here must not reach the real systemd-coredump, which
# the kernel starts for them, too: not with a limit of exactly 1 byte.
# Not exec: the scope ends with this script, and so with all of the sandbox.
status=0
prlimit --core=1:1 timeout --kill-after=5 "${REIKA_SANDBOX_TIME:-900}" \
  bwrap --unshare-all --die-with-parent --new-session --clearenv \
  --ro-bind /usr /usr --ro-bind "$here/stubs/loginctl" /usr/bin/loginctl --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
  --ro-bind /etc/passwd /etc/passwd --ro-bind /etc/group /etc/group \
  --ro-bind /etc/machine-id /etc/machine-id --ro-bind-try /etc/fonts /etc/fonts \
  --proc /proc --dev /dev --tmpfs /tmp --perms 1777 --dir /tmp/.X11-unix \
  --tmpfs /home --dir /home/test --tmpfs /run --dir /run/systemd/system \
  --dir /run/systemd/journal --dir /run/reika-sandbox --perms 0700 --dir "$runtime" \
  --bind "$cgroup" /sys/fs/cgroup \
  --ro-bind "$here" /sandbox --ro-bind "$repo/data" /data --ro-bind "$repo/target/debug/reika-session" /bin-test/reika-session \
  "${real[@]}" --chdir /home/test \
  --setenv HOME /home/test --setenv XDG_RUNTIME_DIR "$runtime" --setenv PATH /usr/bin \
  --setenv LANG C.UTF-8 --setenv PYTHONDONTWRITEBYTECODE 1 \
  python3 -I /sandbox/cases.py "$@" < /dev/null || status=$?
exit "$status"
