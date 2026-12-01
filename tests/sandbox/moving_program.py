# SPDX-FileCopyrightText: 2026 ReikaDE contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""Like Chromium and Electron: the main process moves to a scope of its
own, its helper stays, and the program "crashes" if the helper ends first.

Arguments: NAME MODE. `slow` takes 2 seconds to end, `stuck` never does, and
`terminal` (nothing like Chromium) runs a program with `reika-session run`.
It writes `NAME started`, and then `NAME clean`, `crashed`, or `twice` (a
second signal) to /tmp/moving.
"""

import os
import signal
import subprocess
import sys
import time

name, mode = sys.argv[1:]
asked = 0


def say(what):
    with open("/tmp/moving", "a") as file:
        file.write(f"{name} {what}\n")


def on_signal(*_):
    global asked
    asked += 1


if mode == "terminal":
    helper = subprocess.Popen(["/bin-test/reika-session", "run", "--", "sleep", "7654"])
else:
    # Its own default action, which the main process changes below.
    helper = subprocess.Popen(["sleep", "8765"])
for number in (signal.SIGTERM, signal.SIGHUP):
    signal.signal(number, on_signal)
scope = f"app-{name}-{os.getpid()}.scope"
call = "busctl --user call org.freedesktop.systemd1 /org/freedesktop/systemd1 org.freedesktop.systemd1.Manager"
start = ["StartTransientUnit", "ssa(sv)a(sa(sv))", scope, "fail", "1", "PIDs", "au", "1", str(os.getpid()), "0"]
subprocess.run([*call.split(), *start], check=True, stdout=subprocess.DEVNULL)
while scope not in open("/proc/self/cgroup").read():
    time.sleep(0.01)
say("started")

if mode in ("terminal", "stuck"):
    while True:
        time.sleep(1)


def wait(done):
    while not done():
        if helper.poll() is not None:
            say("crashed")
            sys.exit(1)
        time.sleep(0.01)


wait(lambda: asked)
end = time.monotonic() + (2 if mode == "slow" else 0.1)
wait(lambda: time.monotonic() > end)
helper.terminate()
helper.wait()
say("twice" if asked > 1 else "clean")
