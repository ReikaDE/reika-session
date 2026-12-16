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
# REIKA_SHELL is the directory of the shell's NativeAOT build, with its
# libraries, for the case with the real shell (default: the one beside this
# repository).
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

# The installed Reika packages must not take the place of what the cases
# install or take away themselves: a packaged reika-session.target, say, when
# a case removes its own. bwrap cannot remove a file, so a directory with any
# gets a tmpfs with everything else of the host's in it again.
hide=()
without() { # directory, then the names to leave out
  local dir=$1 entry name keep
  shift
  hide+=(--tmpfs "$dir")
  for entry in "$dir"/* "$dir"/.[!.]*; do
    [ -e "$entry" ] || [ -L "$entry" ] || continue
    keep=1
    for name in "$@"; do
      [ "${entry##*/}" = "$name" ] && keep=
    done
    if [ -z "$keep" ]; then
      continue
    elif [ -L "$entry" ]; then
      hide+=(--symlink "$(readlink "$entry")" "$entry")
    else
      hide+=(--ro-bind "$entry" "$entry")
    fi
  done
  hide+=(--remount-ro "$dir")
}
units=/usr/lib/systemd/user
shopt -s nullglob
names=("$units"/reika-*)
[ ${#names[@]} -eq 0 ] || without "$units" "${names[@]##*/}"
for dir in "$units"/*.d; do
  names=("$dir"/reika-*)
  [ ${#names[@]} -eq 0 ] || without "$dir" "${names[@]##*/}"
done
for file in /usr/share/xdg-desktop-portal/reika-portals.conf /usr/share/wayland-sessions/reika.desktop; do
  [ -e "$file" ] && without "${file%/*}" "${file##*/}"
done
for dir in /usr/share/reika /usr/lib/reika-shell; do
  [ -d "$dir" ] && hide+=(--tmpfs "$dir" --remount-ro "$dir")
done
# Not executable, so not found on PATH.
for file in /usr/bin/reika-session /usr/bin/reika-comp; do
  [ -e "$file" ] && hide+=(--ro-bind /dev/null "$file")
done
shopt -u nullglob

real=()
comp=${REIKA_COMP:-$repo/../reika-comp/target/debug/reika-comp}
if [ -x "$comp" ]; then
  real=(--ro-bind "$comp" /reika-comp --ro-bind "$repo/../reika-comp/tests/data/theme" /theme)
fi
shell=${REIKA_SHELL:-$repo/../reika-shell/artifacts/aot/Reika.Shell}
if [ -x "$shell/reika-shell" ]; then
  real+=(--ro-bind "$shell" /reika-shell)
fi

# LANG and LC_TIME are systemd's own, as a user's systemd gets them from
# the system's /etc/locale.conf: it cannot unset them, only set them.
# Programs that crash here must not reach the real systemd-coredump, which
# the kernel starts for them, too: not with a limit of exactly 1 byte.
# Not exec: the scope ends with this script, and so with all of the sandbox.
status=0
prlimit --core=1:1 timeout --kill-after=5 "${REIKA_SANDBOX_TIME:-900}" \
  bwrap --unshare-all --die-with-parent --new-session --clearenv \
  --ro-bind /usr /usr --ro-bind "$here/stubs/loginctl" /usr/bin/loginctl --symlink usr/bin /bin --symlink usr/lib /lib --symlink usr/lib /lib64 \
  "${hide[@]}" \
  --ro-bind /etc/passwd /etc/passwd --ro-bind /etc/group /etc/group \
  --ro-bind /etc/machine-id /etc/machine-id --ro-bind-try /etc/fonts /etc/fonts \
  --proc /proc --dev /dev --tmpfs /tmp --perms 1777 --dir /tmp/.X11-unix \
  --tmpfs /home --dir /home/test --tmpfs /run --dir /run/systemd/system \
  --dir /run/systemd/journal --dir /run/reika-sandbox --perms 0700 --dir "$runtime" \
  --bind "$cgroup" /sys/fs/cgroup \
  --ro-bind "$here" /sandbox --ro-bind "$repo/data" /data --ro-bind "$repo/target/debug/reika-session" /bin-test/reika-session \
  "${real[@]}" --chdir /home/test \
  --setenv HOME /home/test --setenv XDG_RUNTIME_DIR "$runtime" --setenv PATH /usr/bin \
  --setenv LANG C.UTF-8 --setenv LC_TIME C.UTF-8 --setenv PYTHONDONTWRITEBYTECODE 1 \
  python3 -I /sandbox/cases.py "$@" < /dev/null || status=$?
exit "$status"
