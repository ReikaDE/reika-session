# SPDX-FileCopyrightText: 2026 ReikaDE contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""The cases that run.sh runs in its sandbox."""

import json
import os
import pathlib
import shutil
import signal
import socket
import subprocess
import sys
import time

TMP = pathlib.Path("/tmp")
RUNTIME = pathlib.Path(os.environ["XDG_RUNTIME_DIR"])
SESSION = "/bin-test/reika-session"
LOG = pathlib.Path.home() / ".local/state/reika/session.log"
CLOSE, CANCEL, SHOW = 16, 17, 18
OPEN, GONE, LOGOUT = 2, 3, 4
SECRET = "do-not-log-this"

# Nothing here may run anywhere else.
if (
    not pathlib.Path("/run/reika-sandbox").is_dir()
    or list(RUNTIME.iterdir())
    or pathlib.Path("/proc/1/comm").read_text().strip() != "bwrap"
):
    sys.exit("Only for the sandbox of run.sh.")

LOGIN = {
    "HOME": os.environ["HOME"],
    "USER": "test",
    "PATH": "/sandbox/stubs:/bin-test:/usr/bin",
    "LANG": "ja_JP.UTF-8",
    "XDG_RUNTIME_DIR": str(RUNTIME),
    "XDG_SESSION_ID": "1",
    "XDG_SEAT": "seat0",
    "XDG_VTNR": "2",
    "XDG_SESSION_TYPE": "wayland",
    "XDG_CURRENT_DESKTOP": "Reika",
    "DESKTOP_SESSION": "/usr/share/wayland-sessions/reika.desktop",
    "KDE_FULL_SESSION": "true",
    "SHLVL": "1",
    "ODD": f"{SECRET} \"b\" 'c' $d %e\n\tf;g",
    "LOGIN_EMPTY": "",
    "ESCAPE": "\x1b[0m",
    "LATIN": os.fsdecode(b"caf\xe9"),
}


def run(*command, check=True, timeout=30, **more):
    done = subprocess.run(command, capture_output=True, text=True, timeout=timeout, **more)
    if check and done.returncode:
        raise AssertionError(f"{command}: {done.returncode}\n{done.stdout}{done.stderr}")
    return done


def systemctl(*arguments, check=True):
    return run("systemctl", "--user", *arguments, check=check).stdout.strip()


def active(unit):
    return systemctl("is-active", unit, check=False) == "active"


def wait(what, condition, seconds=10.0):
    end = time.monotonic() + seconds
    while True:
        value = condition()
        if value:
            return value
        if time.monotonic() > end:
            log = LOG.read_text() if LOG.exists() else "(none)"
            raise AssertionError(f"not in {seconds} s: {what}\n{log}")
        time.sleep(0.02)


def environment():
    """The environment of the private systemd, exactly."""
    manager = ("org.freedesktop.systemd1", "/org/freedesktop/systemd1", "org.freedesktop.systemd1.Manager")
    text = run("busctl", "--user", "--json=short", "get-property", *manager, "Environment").stdout
    return dict(v.split("=", 1) for v in json.loads(text)["data"])


def text(name):
    path = TMP / name
    return path.read_text() if path.exists() else ""


def say(*messages):
    wait("earlier messages", lambda: not (TMP / "say").exists())
    new = TMP / "say.new"
    new.write_text("\n".join(m if isinstance(m, str) else json.dumps(m) for m in messages))
    new.rename(TMP / "say")


def alive(pid):
    try:
        return pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0] != "Z"
    except (FileNotFoundError, ProcessLookupError):
        return False


def kill_compositor():
    try:
        os.kill(int(text("comp-pid")), signal.SIGKILL)
    except ProcessLookupError:
        # The session or its cleanup was faster.
        pass


def command(*arguments, check=True):
    return run(SESSION, *arguments, check=check, env=LOGIN)


def start(login=None, ready=True, mode="ok"):
    (TMP / "mode").write_text(mode)
    # `running` must not see what an earlier session wrote.
    LOG.unlink(missing_ok=True)
    process = subprocess.Popen([SESSION], env=LOGIN if login is None else login, stdin=subprocess.DEVNULL)
    if ready:
        wait("the session", lambda: process.poll() is not None or running())
        assert process.poll() is None, LOG.read_text()
    return process


def running():
    return LOG.exists() and "the session is running" in LOG.read_text()


def services():
    out = systemctl("list-units", "--plain", "--no-legend", "reika-session-cleanup-*")
    return [line.split()[0] for line in out.splitlines()]


def assert_clean(baseline):
    """Nothing of the session is left, and the environment is as before."""
    now = environment()
    names = {n for n in {**now, **baseline} if now.get(n) != baseline.get(n)}
    assert not names, f"not as before: {names}\n{LOG.read_text()}"
    assert not (RUNTIME / "reika-session.json").exists(), LOG.read_text()
    assert not list(RUNTIME.glob("reika-session.json*"))
    for unit in ("reika-session.target", "graphical-session.target", "part.service", "xdg-desktop-portal.service"):
        assert not active(unit), unit
    pid = text("comp-pid")
    assert not pid or not alive(pid), "the compositor still runs"
    assert not systemctl("list-units", "--plain", "--no-legend", "app-reika-*.scope")


def finish(process, baseline, status=0, seconds=30):
    assert process.wait(seconds) == status, LOG.read_text()
    assert_clean(baseline)
    wait("the cleanup service", lambda: not services())
    assert not (RUNTIME / "reika-session.sock").exists()


# Cases ---------------------------------------------------------------------


def case_normal():
    """Everything is passed on, in the right order, and put back."""
    earlier = {
        "KDE_SESSION_VERSION": "6",
        "QT_IM_MODULES": "wayland;other",
        "XMODIFIERS": "",
        "REPORT_EMPTY": 'a "b" $c\nd',
        "XDG_CONFIG_DIRS": "/home/test/.config/kdedefaults:/etc/xdg",
    }
    systemctl("set-environment", *(f"{n}={v}" for n, v in earlier.items()))
    baseline = environment()
    assert all(baseline[n] == v for n, v in earlier.items())
    systemctl("start", "xdg-desktop-portal.service", "plasma-xdg-desktop-portal-kde.service")
    process = start()

    now = environment()
    expected = {
        "WAYLAND_DISPLAY": "wayland-test",
        "DISPLAY": ":5",
        "XMODIFIERS": "@im=a \"b\" 'c' $d %e\nf;g",
        "QT_IM_MODULES": "wayland;fcitx",
        "REPORT_EMPTY": "",
        "XDG_CURRENT_DESKTOP": "Reika",
        "XDG_SESSION_TYPE": "wayland",
        "XDG_CONFIG_DIRS": "/usr/share/reika/xdg:/etc/xdg",
        "QT_QPA_PLATFORMTHEME": "xdgdesktopportal",
        "ODD": LOGIN["ODD"],
        "LOGIN_EMPTY": "",
    }
    for name, value in expected.items():
        assert now.get(name) == value, name
    for name in (
        "KDE_SESSION_VERSION KDE_FULL_SESSION DESKTOP_SESSION XDG_SESSION_ID XDG_SEAT XDG_VTNR SHLVL "
        "REIKA_SESSION_FD WAYLAND_SOCKET ESCAPE LATIN REPORT_LATIN"
    ).split():
        assert name not in now, name
    assert now["PATH"] == baseline["PATH"], "systemd's own value stays"

    # Services get it, and it was there before they started.
    part = dict(v.split("=", 1) for v in wait("part.service", lambda: text("part-env")).split("\0") if v)
    for name, value in expected.items():
        assert part.get(name) == value, name
    # The compositor has its seat, and no other desktop's variables.
    comp = json.loads(text("comp-env"))
    assert comp["XDG_SEAT"] == "seat0" and comp["XDG_SESSION_ID"] == "1"
    assert comp["QT_QPA_PLATFORMTHEME"] == "xdgdesktopportal"
    assert "KDE_FULL_SESSION" not in comp and "DESKTOP_SESSION" not in comp

    assert active("reika-session.target") and active("graphical-session.target")
    assert not active("xdg-desktop-portal.service"), "old portals are stopped"
    assert not active("plasma-xdg-desktop-portal-kde.service")
    mode = (RUNTIME / "reika-session.json").stat().st_mode
    assert mode & 0o777 == 0o600

    # A portal and kded6 that started in the session have its settings.
    systemctl("start", "xdg-desktop-portal.service")
    assert "Asking" in command("logout").stdout
    wait("the request", lambda: text("asked") == "16 1\n")
    assert active("reika-session.target"), "nothing is stopped yet"
    say([GONE, "1"])
    finish(process, baseline)
    assert text("order") == "part-before-compositor\ncompositor\n", text("order")
    assert SECRET not in LOG.read_text()


def case_cancel_and_menu():
    baseline = environment()
    process = start()
    before = environment()
    say([LOGOUT])
    wait("the request", lambda: text("asked") == "16 1\n")
    say([OPEN, "1", "0", "Save?"])
    time.sleep(0.1)
    for answer, left in (("Keep waiting", True), ("", True), ("Cancel the logout", False)):
        assert "menu" in command("logout").stdout
        wait("the menu", lambda: text("menu-pid"))
        assert text("menu-choices") == "Keep waiting\nCancel the logout\nLog out anyway\n"
        assert text("menu-display") == "wayland-test\n"
        (TMP / "menu-pid").unlink()
        (TMP / "menu-new").write_text(answer + "\n")
        (TMP / "menu-new").rename(TMP / "menu-answer")
        if left:
            time.sleep(0.3)
            assert "17 1" not in text("asked"), answer
    wait("the cancel", lambda: text("asked") == "16 1\n17 1\n")
    # A late message about the first one changes nothing.
    say([GONE, "1"])
    time.sleep(0.3)
    assert process.poll() is None and environment() == before and active("part.service")
    assert "no logout" in command("logout", "--cancel").stdout

    command("logout")
    wait("the second request", lambda: text("asked").endswith("16 2\n"))
    assert "canceled" in command("logout", "--cancel").stdout
    command("logout")
    say([OPEN, "3", "0", "Hung"])
    command("logout")
    pid = wait("the menu", lambda: text("menu-pid"))
    say([OPEN, "3", "1", "Hung"])
    wait("no menu while locked", lambda: not alive(pid.strip()))
    assert "Unlock" in command("logout").stdout
    assert "Logging out" in command("logout", "--now").stdout
    finish(process, baseline)
    assert "Hung" not in LOG.read_text(), "titles are not logged"


def case_signals():
    baseline = environment()
    for number in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        for waiting in (False, True):
            reset()
            process = start()
            if waiting:
                command("logout")
                say([OPEN, "1", "1", "Save?"])
                time.sleep(0.1)
            began = time.monotonic()
            process.send_signal(number)
            process.send_signal(number)
            finish(process, baseline)
            assert time.monotonic() - began < 5


def case_never_ready():
    baseline = environment()
    for mode, message, limit in (
        ("exit", "ended before it was ready", 5),
        ("close", "closed the connection", 5),
        ("half", "closed the connection", 5),
        ("hang", "not ready in time", 25),
    ):
        reset()
        began = time.monotonic()
        process = start(ready=False, mode=mode)
        finish(process, baseline, status=1)
        assert message in LOG.read_text(), (mode, LOG.read_text())
        assert time.monotonic() - began < limit, mode
        assert not text("part-env"), "no unit was started"
    reset()
    process = start(ready=False, mode="hang")
    wait("the compositor", lambda: text("comp-pid"))
    process.send_signal(signal.SIGTERM)
    finish(process, baseline, status=1, seconds=5)
    # No program of that name at all.
    reset()
    (TMP / "empty").mkdir()
    shutil.copy("/sandbox/stubs/loginctl", "/tmp/empty/loginctl")
    process = start({**LOGIN, "PATH": "/tmp/empty:/usr/bin"}, ready=False)
    finish(process, baseline, status=1)


def case_bad_messages():
    baseline = environment()
    process = start(mode="bad")
    assert LOG.read_text().count("from the compositor") >= 6, LOG.read_text()
    say([LOGOUT])
    wait("the request", lambda: text("asked") == "16 1\n")
    say([GONE, "1"])
    finish(process, baseline)


def case_target_fails():
    """A target that cannot start undoes everything."""
    baseline = environment()
    units = pathlib.Path.home() / ".config/systemd/user"
    saved = (units / "reika-session.target").read_text()
    try:
        for new in (None, saved + "Requires=missing-unit.service\n"):
            reset()
            if new is None:
                (units / "reika-session.target").unlink()
            else:
                (units / "reika-session.target").write_text(new)
            systemctl("daemon-reload")
            finish(start(ready=False), baseline, status=1)
            assert "starting reika-session.target" in LOG.read_text(), LOG.read_text()
    finally:
        (units / "reika-session.target").write_text(saved)
        systemctl("daemon-reload")


def case_compositor_crashes():
    baseline = environment()
    for waiting in (False, True):
        reset()
        process = start()
        if waiting:
            command("logout")
            wait("the request", lambda: text("asked"))
        say("crash")
        finish(process, baseline, status=1)
        assert "compositor failed" in LOG.read_text()


def case_changed_meanwhile():
    """What another program changed is left alone."""
    systemctl("set-environment", "DISPLAY=:9", "QT_IM_MODULES=wayland;old")
    baseline = environment()
    process = start()
    systemctl("set-environment", "DISPLAY=:77", "NEW=1")
    systemctl("unset-environment", "QT_IM_MODULES")
    command("logout", "--now")
    expected = {**baseline, "DISPLAY": ":77", "NEW": "1"}
    del expected["QT_IM_MODULES"]
    finish(process, expected)


def case_own_settings():
    """The user's own values win, wherever they are set."""
    for where in ("login", "manager"):
        reset()
        own = {"QT_QPA_PLATFORMTHEME": "qt6ct", "XDG_CONFIG_DIRS": "/a:/b"}
        login = dict(LOGIN)
        if where == "login":
            login.update(own)
        else:
            systemctl("set-environment", *(f"{n}={v}" for n, v in own.items()))
        baseline = environment()
        process = start(login)
        for values in (environment(), json.loads(text("comp-env"))):
            assert values["QT_QPA_PLATFORMTHEME"] == "qt6ct"
            assert values["XDG_CONFIG_DIRS"] == "/usr/share/reika/xdg:/a:/b"
        command("logout", "--now")
        finish(process, baseline)


def scope_of(pid):
    return pathlib.Path(f"/proc/{pid}/cgroup").read_text().strip().rsplit("/", 1)[1]


def case_scopes():
    baseline = environment()
    process = start()
    code = (
        "import json, os, sys, time; json.dump([sys.argv[1:], os.getcwd(), os.getpid(), "
        "os.environ['X'], open('/proc/self/cgroup').read(), os.readlink('/proc/self/exe')], "
        "open('/tmp/p.new', 'w')); os.rename('/tmp/p.new', '/tmp/p'); time.sleep(60)"
    )
    arguments = ["a b", "", "--", "-x", "$y"]
    program = subprocess.Popen(
        [SESSION, "run", "--", "/usr/bin/python3", "-Ic", code, *arguments],
        env={**LOGIN, "X": "1"},
        cwd="/tmp",
    )
    got = json.loads(wait("the program", lambda: text("p")))
    assert got[0] == arguments and got[1] == "/tmp" and got[3] == "1", got
    assert got[2] == program.pid, "the same process"
    assert os.path.basename(got[5]).startswith("python3"), got[5]
    name = f"app-reika-python3-{program.pid}.scope"
    assert got[4].strip().endswith(f"/app.slice/{name}"), got[4]

    # Its children are in it, and end with it, also if they are stubborn.
    stubborn = subprocess.Popen(
        [SESSION, "run", "--", "sh", "-c", "trap '' TERM HUP; echo > /tmp/ready; while :; do sleep 0.1; done"],
        env=LOGIN,
    )
    wait("the stubborn program", lambda: text("ready"))
    assert scope_of(stubborn.pid).startswith("app-reika-sh-")
    assert run(SESSION, "run", "--", "/missing", check=False, env=LOGIN).returncode == 127
    assert run(SESSION, "run", "--", "/etc/passwd", check=False, env=LOGIN).returncode == 126
    assert run(SESSION, "run", "--", "sh", "-c", "exit 7", check=False, env=LOGIN).returncode == 7
    # Without systemd, it starts all the same.
    (TMP / "nothing").mkdir(exist_ok=True)
    alone = run(SESSION, "run", "--", "echo", "hello", env={**LOGIN, "XDG_RUNTIME_DIR": "/tmp/nothing"})
    assert alone.stdout == "hello\n" and "without a scope" in alone.stderr

    # One that does not end takes the limit, and not more.
    began = time.monotonic()
    command("logout", "--now")
    for child in (program, stubborn):
        child.wait(20)
    took = time.monotonic() - began
    assert 8 < took < 13, took
    finish(process, baseline)
    assert text("order").endswith("compositor\n")


def case_stuck_unit_and_compositor():
    """A unit and a compositor that do not end take their limits."""
    stuck = pathlib.Path.home() / ".config/systemd/user/part.service.d"
    stuck.mkdir()
    (stuck / "stuck.conf").write_text("[Service]\nExecStop=/usr/bin/sleep 14\nTimeoutStopSec=16\n")
    systemctl("daemon-reload")
    try:
        process = start(mode="stubborn")
        began = time.monotonic()
        command("logout", "--now")
        status = process.wait(60)
        took = time.monotonic() - began
        # 10 s for the units and 10 s for the compositor. The unit takes 14.
        assert 19 < took < 23, took
        log = LOG.read_text()
        assert "was killed" in log, log
        assert status == 0, log
        assert not alive(text("comp-pid"))
    finally:
        shutil.rmtree(stuck)
        systemctl("daemon-reload")


def case_other_desktop():
    """It refuses beside another desktop, and changes nothing."""
    baseline = environment()
    systemctl("start", "xdg-desktop-portal.service")

    def refused(reason):
        process = start(ready=False)
        assert process.wait(30) == 1, reason
        assert environment() == baseline and not text("comp-pid"), reason
        assert not services() and not (RUNTIME / "reika-session.json").exists()
        assert active("xdg-desktop-portal.service"), "portals are left alone"
        return LOG.read_text()

    for kind in ("wayland", "x11"):
        (TMP / "logins").write_text(f"1 wayland user active\n4 {kind} user online\n")
        assert "login 4" in refused(kind)
    (TMP / "logins").write_text("1 wayland user active\n")
    (TMP / "logins-fail").touch()
    assert "loginctl" in refused("loginctl fails")
    (TMP / "logins-fail").unlink()
    (TMP / "logins-hang").touch()
    assert "loginctl" in refused("loginctl hangs")
    (TMP / "logins-hang").unlink()
    (TMP / "logins").write_text("1 wayland user\n")
    (TMP / "logins").write_text("2 wayland user active\n1 wayland user active\n5 odd\n")
    assert "login 2" in refused("another one")
    (TMP / "logins").write_text("1 wayland user active\n")
    systemctl("start", "other-desktop.service")
    assert active("graphical-session.target")
    assert "graphical-session.target" in refused("the target")
    assert active("other-desktop.service")
    systemctl("stop", "other-desktop.service", "graphical-session.target", "xdg-desktop-portal.service")

    # None of these is another desktop.
    (TMP / "logins").write_text(
        "1 wayland user active\n2 wayland user closing\n3 tty user active\n"
        "4 unspecified manager active\n5 wayland greeter active\n"
    )
    process = start()
    # A second session is refused, and the first goes on.
    second = subprocess.run([SESSION], env=LOGIN, capture_output=True, text=True, timeout=30)
    assert second.returncode == 1 and "a Reika session is running" in second.stderr
    cleanup = command("cleanup", check=False)
    assert cleanup.returncode == 1 and "nothing was done" in cleanup.stderr
    assert process.poll() is None and active("reika-session.target") and running()
    command("logout", "--now")
    finish(process, baseline)


def case_other_desktop_later():
    """A desktop that starts later keeps its units, portals, and variables."""
    baseline = environment()
    # While Reika runs.
    process = start()
    (TMP / "logins").write_text("1 wayland user active\n4 wayland user active\n")
    systemctl("set-environment", "XDG_CURRENT_DESKTOP=KDE")
    systemctl("start", "other-desktop.service", "xdg-desktop-portal.service")
    with_other = environment()
    command("logout", "--now")
    assert process.wait(30) == 1
    assert environment() == with_other
    assert active("other-desktop.service") and active("xdg-desktop-portal.service")
    assert active("graphical-session.target")
    assert not active("reika-session.target") and not alive(text("comp-pid"))
    # Neither a cleanup nor a refused start changes that.
    for _ in range(2):
        assert command("cleanup", check=False).returncode == 1
        assert start(ready=False).wait(30) == 1
        assert environment() == with_other
        assert active("other-desktop.service") and active("xdg-desktop-portal.service")
    # Once it is gone, the rest is put back, except what it changed.
    (TMP / "logins").write_text("1 wayland user active\n")
    systemctl("stop", "other-desktop.service", "graphical-session.target", "xdg-desktop-portal.service")
    command("cleanup")
    assert_clean({**baseline, "XDG_CURRENT_DESKTOP": "KDE"})
    command("cleanup")


def case_crashes():
    """SIGKILL at many moments of starting and ending."""
    (pathlib.Path.home() / ".config/systemd/user").mkdir(parents=True, exist_ok=True)
    systemctl("set-environment", "KDE_SESSION_VERSION=6", "QT_IM_MODULES=wayland;old")
    baseline = environment()
    steps = set()
    before_service = []

    def crash(delay, ending, also):
        reset(keep_environment=True)
        process = start(ready=ending)
        if ending:
            command("logout", "--now")
        time.sleep(delay)
        process.kill()
        process.wait()
        if "service" in also:
            for service in services():
                systemctl("kill", "--signal=KILL", service, check=False)
        if "compositor" in also and text("comp-pid"):
            kill_compositor()
        lines = LOG.read_text().splitlines() if LOG.exists() else ["(nothing)"]
        steps.add((ending, (lines or [""])[-1].split("] ")[-1][:40]))
        if "service" in also:
            # Nobody cleans up: the next start does.
            following = start()
            command("logout", "--now")
            finish(following, baseline)
        else:
            # It died before it asked for the service, or the service must
            # clean up by itself.
            time.sleep(0.1)
            log = LOG.read_text() if LOG.exists() else ""
            started = bool(services()) or "cleaning up" in log
            wait("the cleanup service", lambda: not services(), 30)
            if (RUNTIME / "reika-session.json").exists():
                assert not started and not ending and not text("comp-pid"), LOG.read_text()
                before_service.append(delay)
                command("cleanup")
            assert_clean(baseline)

    for also in ((), ("service",), ("compositor",), ("service", "compositor")):
        for ending in (False, True):
            for step in range(16):
                crash(step * 0.012, ending, also)
    # And once it runs.
    for also in ((), ("service",), ("compositor",), ("service", "compositor")):
        reset(keep_environment=True)
        process = start()
        crash_running(process, also, baseline)
    assert len(before_service) < 6, before_service
    print("   last log lines at a crash:", *sorted(f"{'end' if e else 'start'}: {s}" for e, s in steps), sep="\n     ")


def crash_running(process, also, baseline):
    program = subprocess.Popen([SESSION, "run", "--", "sleep", "60"], env=LOGIN)
    wait("its scope", lambda: scope_of(program.pid).startswith("app-reika-sleep"))
    if "service" in also:
        for service in services():
            systemctl("kill", "--signal=KILL", service)
    process.kill()
    process.wait()
    if "compositor" in also:
        kill_compositor()
    if "service" in also:
        time.sleep(0.2)
        assert (RUNTIME / "reika-session.json").exists()
        following = start()
        assert program.wait(1) is not None, "ended by the cleanup"
        command("logout", "--now")
        finish(following, baseline)
    else:
        wait("the cleanup service", lambda: not services(), 30)
        program.wait(1)
        assert_clean(baseline)


STARTING = (
    "state service old-portals held compositor-saved compositor ready changes-saved environment target"
).split()
ENDING = "units-ended compositor-ended portals-ended environment-back state-removed".split()


def case_crashes_after_each_step():
    """The same, right after each step, and of the cleanup as well."""
    systemctl("set-environment", "KDE_SESSION_VERSION=6", "QT_IM_MODULES=wayland;old")
    baseline = environment()
    for step in STARTING + ENDING:
        for also in (False, True):
            reset(keep_environment=True)
            login = {**LOGIN, "REIKA_SESSION_CRASH_AFTER": step}
            # Until it may start, not even one that would go on alone does.
            held = step in ("held", "compositor-saved")
            process = start(login, ready=step in ENDING, mode="hang" if held else "ok")
            if step in ENDING:
                command("logout", "--now")
            assert process.wait(30) == -signal.SIGKILL, step
            if held:
                time.sleep(0.5)
                assert not text("comp-pid"), step
            if also:
                for service in services():
                    systemctl("kill", "--signal=KILL", service, check=False)
                following = start()
                command("logout", "--now")
                finish(following, baseline)
                continue
            wait("the cleanup service", lambda: not services(), 30)
            if step == "state":
                command("cleanup")
            assert_clean(baseline)
    for step in ENDING:
        reset(keep_environment=True)
        process = start()
        for service in services():
            systemctl("kill", "--signal=KILL", service)
        process.kill()
        process.wait()
        done = run(SESSION, "cleanup", check=False, env={**LOGIN, "REIKA_SESSION_CRASH_AFTER": step})
        assert done.returncode == -signal.SIGKILL, step
        command("cleanup")
        assert_clean(baseline)


def case_cleanup_is_killed():
    """Also the cleanup can die, and the next one finishes it."""
    baseline = environment()
    for step in range(12):
        reset(keep_environment=True)
        process = start()
        for service in services():
            systemctl("kill", "--signal=KILL", service)
        process.kill()
        process.wait()
        cleanup = subprocess.Popen([SESSION, "cleanup"], env=LOGIN, stderr=subprocess.DEVNULL)
        time.sleep(step * 0.012)
        cleanup.kill()
        cleanup.wait()
        command("cleanup")
        assert_clean(baseline)


def case_old_process_number():
    """A number in the state that belongs to another process by now."""
    baseline = environment()
    process = start()
    for service in services():
        systemctl("kill", "--signal=KILL", service)
    process.kill()
    process.wait()
    kill_compositor()
    innocent = subprocess.Popen(["sleep", "60"])
    path = RUNTIME / "reika-session.json"
    state = json.loads(path.read_text())
    state["compositor"]["pid"] = innocent.pid
    path.write_text(json.dumps(state))
    command("cleanup")
    assert innocent.poll() is None
    innocent.kill()
    innocent.wait()
    assert_clean(baseline)


def case_logout_without_a_session():
    for arguments in (["logout"], ["logout", "--now"], ["logout", "--cancel"]):
        done = command(*arguments, check=False)
        assert done.returncode == 1 and "no Reika session" in done.stderr
    assert command("cleanup").returncode == 0
    assert command("nonsense", check=False).returncode == 2


def case_dry_run():
    """It shows names only, and changes nothing."""
    systemctl("set-environment", "KDE_SESSION_VERSION=6")
    systemctl("start", "xdg-desktop-portal.service")

    def files():
        return sorted(str(p) for d in (RUNTIME, pathlib.Path.home()) for p in d.rglob("*"))

    before = (environment(), files(), systemctl("list-units", "--plain", "--no-legend"))
    out = command("--dry-run").stdout
    assert before == (environment(), files(), systemctl("list-units", "--plain", "--no-legend"))
    for part in ("unset KDE_SESSION_VERSION", "set ODD", "xdg-desktop-portal.service"):
        assert part in out, out
    assert SECRET not in out and not text("comp-pid")
    (TMP / "logins").write_text("4 x11 user active\n")
    assert "refuse" in command("--dry-run").stdout
    systemctl("stop", "xdg-desktop-portal.service")


def case_kded6():
    """No kded6 with Reika's settings is left."""
    baseline = environment()
    process = start()
    owner = (
        "busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus "
        "GetNameOwner s org.kde.kded6"
    ).split()
    systemctl("start", "fake-kded6.service")
    wait("kded6", lambda: run(*owner, check=False).returncode == 0)
    command("logout", "--now")
    finish(process, baseline)
    assert run(*owner, check=False).returncode != 0


def real_compositor():
    bin_dir = TMP / "real-bin"
    bin_dir.mkdir(exist_ok=True)
    wrapper = bin_dir / "reika-comp"
    wrapper.write_text(
        "#!/bin/sh\necho $$ > /tmp/comp-pid\n"
        "exec /reika-comp --backend headless --output 1280x720 --no-xwayland\n"
    )
    wrapper.chmod(0o755)
    return {
        **LOGIN,
        "PATH": f"{bin_dir}:{LOGIN['PATH']}",
        "REIKA_THEME_DIR": "/theme",
        "REIKA_CONFIG_DIR": "/tmp/nothing",
    }


def case_real_compositor_and_mako():
    """The real compositor, and the real mako with its condition (a leftover
    of Plasma must not keep it out of Reika)."""
    if not pathlib.Path("/reika-comp").exists():
        return "skipped: no reika-comp"
    if not shutil.which("mako") or not pathlib.Path("/usr/lib/systemd/user/mako.service").exists():
        return "skipped: no mako"
    drop_in = pathlib.Path.home() / ".config/systemd/user/mako.service.d/reika.conf"
    drop_in.parent.mkdir(parents=True)
    drop_in.write_text("[Unit]\nConditionEnvironment=!KDE_FULL_SESSION=true\n")
    systemctl("daemon-reload")
    notify = ("notify-send", "--expire-time=0", "hello")
    owner = (
        "busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus "
        "GetNameOwner s org.freedesktop.Notifications"
    ).split()
    try:
        systemctl("set-environment", "KDE_FULL_SESSION=true")
        baseline = environment()
        process = start(real_compositor())
        now = environment()
        assert "KDE_FULL_SESSION" not in now
        assert (RUNTIME / now["WAYLAND_DISPLAY"]).exists()
        run(*notify, env={**LOGIN, "DBUS_SESSION_BUS_ADDRESS": f"unix:path={RUNTIME}/bus"})
        assert active("mako.service") and run(*owner, check=False).returncode == 0
        assert "Asking" in command("logout").stdout
        finish(process, baseline)
        assert not active("mako.service")
        assert environment()["KDE_FULL_SESSION"] == "true"
    finally:
        shutil.rmtree(drop_in.parent)
        systemctl("daemon-reload")
    # SIGKILL for the session: the service ends the real compositor, too.
    reset()
    baseline = environment()
    process = start(real_compositor())
    assert alive(text("comp-pid").strip())
    process.kill()
    process.wait()
    wait("the cleanup service", lambda: not services(), 30)
    (TMP / "comp-pid").write_text(text("comp-pid").strip())
    assert_clean(baseline)


# ---------------------------------------------------------------------------

NAMES = "mode comp-pid comp-env asked say say.new order part-env p ready menu-pid menu-answer menu-choices"
BASELINE = {}


def reset(keep_environment=False):
    """Back to how it was at first, for the next case."""
    for name in NAMES.split():
        (TMP / name).unlink(missing_ok=True)
    shutil.rmtree(TMP / "empty", ignore_errors=True)
    for name in ("logins-fail", "logins-hang"):
        (TMP / name).unlink(missing_ok=True)
    (TMP / "logins").write_text("1 wayland user active\n")
    LOG.unlink(missing_ok=True)
    if keep_environment:
        return
    now = environment()
    if extra := [n for n in now if n not in BASELINE]:
        systemctl("unset-environment", *extra)
    if changed := [f"{n}={v}" for n, v in BASELINE.items() if now.get(n) != v]:
        systemctl("set-environment", *changed)
    assert environment() == BASELINE


def start_systemd():
    # dbus-broker writes to the journal.
    journal = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
    journal.bind("/run/systemd/journal/socket")
    home = pathlib.Path.home()
    units = home / ".config/systemd/user"
    shutil.copytree("/sandbox/units", units)
    (units / "other-desktop.service").write_text(
        "[Unit]\nBindsTo=graphical-session.target\nBefore=graphical-session.target\n"
        "[Service]\nExecStart=/usr/bin/sleep infinity\n"
    )
    (units / "fake-kded6.service").write_text(
        "[Service]\nType=dbus\nBusName=org.kde.kded6\nExecStart=/usr/bin/python3 -I /sandbox/own_name.py org.kde.kded6\n"
    )
    log = open("/tmp/systemd.log", "w")
    subprocess.Popen(["/usr/lib/systemd/systemd", "--user", "--log-target=console"], stdout=log, stderr=log)
    wait("systemd", lambda: (RUNTIME / "systemd/private").exists())
    wait("the bus", lambda: (RUNTIME / "bus").exists())
    os.environ["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={RUNTIME}/bus"
    wait("dbus-broker", lambda: run("busctl", "--user", "status", check=False).returncode == 0)
    return journal


def main():
    journal = start_systemd()
    BASELINE.update(environment())
    cases = {n.removeprefix("case_"): f for n, f in globals().items() if n.startswith("case_")}
    unknown = [n for n in sys.argv[1:] if n not in cases]
    if unknown:
        sys.exit(f"No such case: {unknown}. There are: {' '.join(cases)}")
    failed = []
    for name in sys.argv[1:] or cases:
        began = time.monotonic()
        try:
            reset()
            result = cases[name]() or "ok"
        except Exception as e:
            import traceback

            traceback.print_exc()
            failed.append(name)
            result = f"FAILED: {type(e).__name__}"
            # Later cases should not fail because of this one.
            subprocess.run(["pkill", "-KILL", "-x", "reika-session"])
            time.sleep(0.5)
            wait("the cleanup service", lambda: not services(), 40)
            command("cleanup", check=False)
            systemctl("stop", "graphical-session.target", "xdg-desktop-portal.service", check=False)
        print(f"{name}: {result} ({time.monotonic() - began:.1f} s)", flush=True)
    journal.close()
    if failed:
        sys.exit(f"FAILED: {' '.join(failed)}")
    print("All cases passed.")


main()
