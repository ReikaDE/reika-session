# SPDX-FileCopyrightText: 2026 ReikaDE contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""The cases that run.sh runs in its sandbox."""

import json
import os
import pathlib
import re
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
    # In the login's language, Japanese.
    for answer, left in (("このまま待つ", True), ("", True), ("ログアウトを取り消す", False)):
        assert "menu" in command("logout").stdout
        wait("the menu", lambda: text("menu-pid"))
        assert text("menu-choices") == "このまま待つ\nログアウトを取り消す\nそれでもログアウトする\n"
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


def case_restart_and_shut_down():
    """logind is asked once, and only after the session has ended; never
    after a cancel or a signal. If it refuses, the session still ends."""
    baseline = environment()
    for verb, word in (("reboot", "--restart"), ("poweroff", "--shutdown")):
        reset()
        process = start()
        assert "Asking" in command("logout", word).stdout
        wait("the request", lambda: text("asked") == "16 1\n")
        say([OPEN, "1", "0", "Save?"])
        time.sleep(0.3)
        assert not text("logind"), "not while windows are open"
        say([GONE, "1"])
        finish(process, baseline)
        assert text("logind") == f"{verb}\n", text("logind")
        lines = [line.split("] ", 1)[-1] for line in LOG.read_text().splitlines()]
        assert lines.index(f"asking logind: {verb}") > lines.index("ending"), lines

    # A cancel cancels it, and a plain logout then is plain.
    reset()
    process = start()
    command("logout", "--restart")
    wait("the request", lambda: text("asked") == "16 1\n")
    assert "canceled" in command("logout", "--cancel").stdout
    command("logout", "--now")
    finish(process, baseline)
    assert not text("logind")

    # Chosen while a logout waits, and then "log out anyway".
    reset()
    process = start()
    command("logout")
    wait("the request", lambda: text("asked") == "16 1\n")
    command("logout", "--shutdown")
    command("logout", "--now")
    finish(process, baseline)
    assert text("logind") == "poweroff\n"

    # Refused: the login screen comes back.
    reset()
    (TMP / "logind-refuse").touch()
    process = start()
    command("logout", "--restart")
    wait("the request", lambda: text("asked") == "16 1\n")
    say([GONE, "1"])
    finish(process, baseline)
    assert text("logind") == "reboot\n" and "logind refused" in LOG.read_text()
    assert "systemctl failed (exit status: 1): Access denied" in LOG.read_text(), "with why"

    # A signal: not restarted.
    reset()
    process = start()
    command("logout", "--restart")
    wait("the request", lambda: text("asked") == "16 1\n")
    process.send_signal(signal.SIGTERM)
    finish(process, baseline)
    assert not text("logind")


def power_menu(*answers, lang="en_US.UTF-8"):
    """Runs the bar's power menu with these answers, in this language, and
    returns what each menu showed."""
    process = subprocess.Popen([SESSION, "power"], env={**LOGIN, "LANG": lang}, stdin=subprocess.DEVNULL)
    shown = []
    for answer in answers:
        wait("the menu", lambda: text("menu-pid"))
        shown.append(text("menu-choices"))
        (TMP / "menu-pid").unlink()
        (TMP / "menu-new").write_text(answer + "\n")
        (TMP / "menu-new").rename(TMP / "menu-answer")
    assert process.wait(10) == 0
    time.sleep(0.1)
    assert not (TMP / "menu-pid").exists(), "no other menu"
    return shown


def case_power_menu():
    """Each choice has a question first; restart waits for the windows."""
    baseline = environment()
    process = start()
    first = "Log out\nSuspend\nRestart\nShut down\n"
    assert power_menu("") == [first], "closed"
    assert power_menu("Shut down", "No") == [first, "Yes, shut down\nNo\n"]
    japanese = "ログアウト\nスリープ\n再起動\nシャットダウン\n"
    shown = power_menu("シャットダウン", "いいえ", lang="ja_JP.UTF-8")
    assert shown == [japanese, "はい、シャットダウンします\nいいえ\n"], shown
    power_menu("Restart", "")
    power_menu("Log out", "No")
    assert not text("asked") and not text("logind")
    power_menu("Suspend", "Yes, suspend")
    assert text("logind") == "suspend\n" and process.poll() is None
    power_menu("Restart", "Yes, restart")
    wait("the request", lambda: text("asked") == "16 1\n")
    say([GONE, "1"])
    finish(process, baseline)
    assert text("logind") == "suspend\nreboot\n"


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


def case_cursor_later():
    """The compositor reports the cursor again after a change: systemd gets
    the new theme and size, nothing else from that report, and the values
    from before logging in come back at the end."""
    systemctl("set-environment", "XCURSOR_THEME=Before")
    baseline = environment()
    process = start()
    wait("the session", lambda: environment().get("WAYLAND_DISPLAY") == "wayland-test")
    say([1, "XCURSOR_THEME=Later", "XCURSOR_SIZE=48", "WAYLAND_DISPLAY=elsewhere"])
    wait("the new cursor", lambda: environment().get("XCURSOR_THEME") == "Later")
    values = environment()
    assert values["XCURSOR_SIZE"] == "48", values
    assert values["WAYLAND_DISPLAY"] == "wayland-test", values
    log = LOG.read_text()
    assert "left out: WAYLAND_DISPLAY" in log and "the cursor changed: XCURSOR_SIZE XCURSOR_THEME" in log, log
    command("logout", "--now")
    finish(process, baseline)


def case_locale_file():
    """The user's locale.conf decides the language at login: over the
    login's and systemd's, for services and the compositor; what it does
    not set is unset, and everything is put back at the end."""
    conf = pathlib.Path.home() / ".config/locale.conf"
    conf.parent.mkdir(parents=True, exist_ok=True)
    conf.write_text(
        "# Written by Reika's settings.\n"
        "LANG=ja_JP.UTF-8\n"
        'LC_PAPER="en_US.UTF-8"\n'
        "LC_ALL=C\n"
        f"NOT_LOCALE={SECRET}\n"
    )
    try:
        systemctl("set-environment", "LANG=C.UTF-8", "LC_MESSAGES=C")
        baseline = environment()
        login = {**LOGIN, "LANG": "en_US.UTF-8", "LC_TIME": "de_DE.UTF-8", "LC_ALL": "C"}
        process = start(login)
        locale = {"LANG": "ja_JP.UTF-8", "LC_PAPER": "en_US.UTF-8"}

        # Empty is unset: systemd cannot unset its own LC_TIME (from
        # /etc/locale.conf), so it is empty for services.
        def of(values):
            return {n: v for n, v in values.items() if (n.startswith("LANG") or n.startswith("LC_")) and v}

        assert environment().get("LC_TIME") == "", environment()
        assert of(environment()) == locale, of(environment())
        assert of(json.loads(text("comp-env"))) == locale, text("comp-env")
        part = dict(v.split("=", 1) for v in wait("part.service", lambda: text("part-env")).split("\0") if v)
        assert of(part) == locale, of(part)
        log = LOG.read_text()
        assert "the language is" in log and "LANG ja_JP.UTF-8" in log, log
        assert "LC_ALL is not allowed" in log and "NOT_LOCALE" in log, log
        assert SECRET not in log
        command("logout", "--now")
        finish(process, baseline)
    finally:
        conf.unlink(missing_ok=True)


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


MOVING = ["/usr/bin/python3", "-I", "/sandbox/moving_program.py"]


def moving(*names):
    """What each of these has said last."""
    said = dict(line.split() for line in text("moving").splitlines())
    return [said.get(name) for name in names]


def case_programs_that_move():
    """Only the top of each program is asked, also if it moved away from
    its helpers, as in Chromium. Other desktops' programs are left alone."""
    baseline = environment()
    with RealUnits() as units:
        stub("moves", f"exec {' '.join(MOVING)} from-autostart quick")
        units.entry("moves", "", "moves")
        systemctl("daemon-reload")
        process = start(wallet_login("/none"))
        mine = {
            "plain": [*MOVING, "plain", "quick"],
            # It looks like one of Reika's own scopes.
            "reika-thing": [*MOVING, "reika-thing", "quick"],
            "slow": [*MOVING, "slow", "slow"],
            "script": ["sh", "-c", f"{' '.join(MOVING)} script quick; true"],
            # It asks its program itself, and that must be the only time.
            "forwards": [
                "sh",
                "-c",
                f"{' '.join(MOVING)} forwards quick & trap 'kill $!; exit' TERM; wait",
            ],
        }
        for program in mine.values():
            subprocess.Popen([SESSION, "run", "--", *program], env=LOGIN)
        terminal = subprocess.Popen([*MOVING, "org.kde.konsole", "terminal"], env=LOGIN)
        names = [*mine, "from-autostart"]
        all_started = ["started"] * (len(names) + 1)
        wait("the programs", lambda: moving(*names, "org.kde.konsole") == all_started)
        wait("the typed one", lambda: run("pgrep", "-f", "[s]leep 7654", check=False).stdout)
        began = time.monotonic()
        command("logout", "--now")
        assert process.wait(30) == 0, LOG.read_text()
        took = time.monotonic() - began
        assert moving(*names) == ["clean"] * len(names), text("moving")
        assert 2 <= took < 6, took
        assert alive(terminal.pid), "the other desktop's terminal"
        assert not run("pgrep", "-f", "[s]leep 7654", check=False).stdout
        assert "in time" not in LOG.read_text(), LOG.read_text()
        terminal.kill()
        terminal.wait()
        assert not failed_units(), failed_units()
    assert environment() == baseline


def case_moved_program_is_stuck():
    """It is killed in the end, and not left for the next session."""
    baseline = environment()
    process = start()
    stuck = subprocess.Popen([SESSION, "run", "--", *MOVING, "stuck", "stuck"], env=LOGIN)
    wait("the program", lambda: moving("stuck") == ["started"])
    began = time.monotonic()
    command("logout", "--now")
    stuck.wait(20)
    finish(process, baseline)
    took = time.monotonic() - began
    assert stuck.returncode == -signal.SIGKILL and 6 < took < 12, took
    assert f"process {stuck.pid} did not end in time" in LOG.read_text()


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
    "state service old-portals held compositor-saved compositor ready changes-saved environment autostart target"
).split()
ENDING = "programs-ended units-ended compositor-ended portals-ended environment-back state-removed".split()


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


MAKO = pathlib.Path("/data/mako/reika-not-in-plasma.conf")


def case_mako_condition():
    """The package's drop-in keeps mako out of Plasma, and an empty file of
    the same name in ~/.config takes it away, as the README says."""
    mako = "[Service]\nExecStart=/usr/bin/sleep infinity\n"
    packaged = pathlib.Path.home() / ".local/share/systemd/user"
    own = pathlib.Path.home() / ".config/systemd/user/mako.service.d" / MAKO.name
    (packaged / "mako.service.d").mkdir(parents=True)
    (packaged / "mako.service").write_text(mako)
    shutil.copy(MAKO, packaged / "mako.service.d")

    def starts(environment):
        systemctl("daemon-reload")
        systemctl("set-environment", *environment)
        systemctl("start", "mako.service")
        result = active("mako.service")
        systemctl("stop", "mako.service")
        systemctl("unset-environment", *(e.split("=")[0] for e in environment))
        return result

    try:
        assert starts(["KDE_FULL_SESSION=false"])
        assert not starts(["KDE_FULL_SESSION=true"])
        own.parent.mkdir(parents=True)
        own.write_text("")
        assert starts(["KDE_FULL_SESSION=true"])
    finally:
        shutil.rmtree(packaged)
        shutil.rmtree(own.parent, ignore_errors=True)
        systemctl("daemon-reload")


def case_real_compositor_and_mako():
    """The real compositor, and the real mako with its condition (a leftover
    of Plasma must not keep it out of Reika)."""
    if not pathlib.Path("/reika-comp").exists():
        return "skipped: no reika-comp"
    if not shutil.which("mako") or not pathlib.Path("/usr/lib/systemd/user/mako.service").exists():
        return "skipped: no mako"
    drop_in = pathlib.Path.home() / ".config/systemd/user/mako.service.d" / MAKO.name
    drop_in.parent.mkdir(parents=True)
    shutil.copy(MAKO, drop_in)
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


# The real units ------------------------------------------------------------

UNITS = pathlib.Path.home() / ".config/systemd/user"
STUBS = TMP / "bridges"
BRIDGES = {
    "/usr/lib/reika-shell/reika-shell": "shell",
    "/usr/bin/waybar": "waybar",
    "/usr/bin/reika-session idle": "idle",
    "/usr/lib/polkit-gnome/polkit-gnome-authentication-agent-1": "polkit",
}


class RealUnits:
    """Installs the real units, with other paths for their programs, and
    programs that write down when they start, with which display."""

    def __init__(self, bridges=True, mako=True):
        self.bridges, self.mako = bridges, mako

    def __enter__(self):
        self.saved = TMP / "units-before"
        shutil.rmtree(self.saved, ignore_errors=True)
        shutil.copytree(UNITS, self.saved)
        shutil.rmtree(STUBS, ignore_errors=True)
        STUBS.mkdir()
        for unit in pathlib.Path("/data/units").iterdir():
            text = unit.read_text()
            for path, name in BRIDGES.items():
                text = text.replace(path, str(STUBS / name))
            text = text.replace("/usr/bin/reika-session", SESSION).replace("/usr/share/reika", "/data")
            (UNITS / unit.name).write_text(text)
        if self.bridges:
            for name in BRIDGES.values():
                stub(name)
        mako = "[Unit]\nPartOf=graphical-session.target\nAfter=graphical-session.target\n[Service]\n"
        mako += "Type=dbus\nBusName=org.freedesktop.Notifications\n"
        mako += "ExecStart=/usr/bin/python3 -I /sandbox/fake_service.py notifications\n"
        (UNITS / "mako.service").write_text(mako if self.mako else "[Unit]\nConditionPathExists=/none\n[Service]\nExecStart=/bin/false\n")
        autostart = pathlib.Path.home() / ".config/autostart"
        shutil.rmtree(autostart, ignore_errors=True)
        autostart.mkdir()
        stub("autostart")
        self.autostart = autostart
        self.entry("plain", "")
        return self

    def entry(self, name, line, program="autostart"):
        (self.autostart / f"{name}.desktop").write_text(
            f"[Desktop Entry]\nType=Application\nName={name}\nExec={STUBS / program} {name}\n{line}\n"
        )

    def __exit__(self, error, *_):
        if error:
            # Before its units are gone.
            end_everything()
        subprocess.run(["pkill", "-f", "[f]ake_service.py"])
        shutil.rmtree(UNITS)
        shutil.copytree(self.saved, UNITS)
        shutil.rmtree(pathlib.Path.home() / ".config/autostart")
        systemctl("daemon-reload")


def stub(name, then="exec sleep infinity"):
    path = STUBS / name
    path.write_text(f'#!/bin/sh\necho "$(basename "$0") $1 $WAYLAND_DISPLAY" >> /tmp/started\n{then}\n')
    path.chmod(0o755)


def started():
    return [line.split() for line in text("started").splitlines()]


def failed_units():
    return systemctl("list-units", "--failed", "--plain", "--no-legend")


def wallet_login(init, **more):
    return {**LOGIN, "REIKA_SESSION_WALLET_INIT": str(init), **more}


def secrets(kind="secrets", program="ksecretd"):
    """Starts a Secret Service whose program has this name."""
    path = TMP / program
    if not path.exists():
        shutil.copy(os.path.realpath("/usr/bin/python3"), path)
    process = subprocess.Popen([path, "/sandbox/fake_service.py", kind])
    owner = "busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus GetNameOwner s"
    wait("the Secret Service", lambda: run(*owner.split(), "org.freedesktop.secrets", check=False).returncode == 0)
    return process


def case_real_units():
    """The order, the display for everything, and no failed unit."""
    baseline = environment()
    with RealUnits():
        systemctl("daemon-reload")
        # The handoff is slow, and everything else waits for it.
        stub("init", "sleep 1.5; echo handed-over >> /tmp/started; touch /tmp/wallet-open")
        service = secrets()
        process = start(wallet_login(STUBS / "init", PAM_KWALLET5_LOGIN="/x"))
        wait("everything", lambda: len(started()) >= 5)
        time.sleep(0.5)
        lines = started()
        assert lines[0] == ["init", "wayland-test"], lines
        assert lines[1] == ["handed-over"], lines
        rest = sorted(line[0] for line in lines[2:])
        # Waybar and polkit-gnome only where the shell does not run.
        assert rest == ["autostart", "idle", "shell"], lines
        assert not active("reika-waybar.service") and not active("reika-polkit-agent.service")
        assert all(line[-1] == "wayland-test" for line in lines if len(line) > 1), lines
        assert "KWallet is open" in LOG.read_text()
        assert not text("notifications"), "nothing to warn about"
        assert not failed_units(), failed_units()
        command("logout", "--now")
        assert process.wait(30) == 0, LOG.read_text()
        for unit in ("reika-shell.service", "mako.service", "reika-wallet.service", "app-plain@autostart.service"):
            assert not active(unit), unit
        assert not failed_units(), failed_units()
        service.kill()
        service.wait()
    assert environment() == baseline


def case_autostart():
    with RealUnits() as units:
        units.entry("only-kde", "OnlyShowIn=KDE;")
        units.entry("only-reika", "OnlyShowIn=Reika;")
        units.entry("not-reika", "NotShowIn=Reika;")
        units.entry("hidden", "Hidden=true")
        stub("fcitx5")
        units.entry("org.fcitx.Fcitx5", "X-KDE-autostart-after=panel", "fcitx5")
        systemctl("daemon-reload")
        process = start(wallet_login("/none"))
        wait("the programs", lambda: len(started()) >= 5)
        time.sleep(0.7)
        names = sorted(line[1] for line in started() if line[0] in ("autostart", "fcitx5"))
        assert names == ["only-reika", "org.fcitx.Fcitx5", "plain"], started()
        command("logout", "--now")
        assert process.wait(30) == 0 and not failed_units(), failed_units()


def spring_the_trap():
    """It must work, also right after it was sprung, or that it was never
    sprung would show nothing."""
    bus = "busctl --user --timeout=2 call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus".split()
    for _ in range(2):
        run(*bus, "StartServiceByName", "su", "org.freedesktop.secrets", "0", check=False)
        wait("the trap", lambda: (TMP / "trap").exists(), 3)
        free = [*bus, "NameHasOwner", "s", "org.freedesktop.secrets"]
        wait("its end", lambda: "false" in run(*free).stdout)
        (TMP / "trap").unlink()


def case_wallet():
    """Every result is right, in time, and the session always starts. D-Bus
    never starts a Secret Service for the check."""
    spring_the_trap()
    real = "/usr/lib/pam_kwallet_init"
    assert pathlib.Path(real).exists() and shutil.which("socat"), "needs kwallet-pam and socat"
    silent = socket.socket(socket.AF_UNIX)
    silent.bind("/tmp/silent")
    silent.listen(1)
    opens = STUBS / "opens"
    hangs = STUBS / "hangs"
    late = STUBS / "late"
    # Name, program, PAM_KWALLET5_LOGIN, service (kind, program), what the
    # log says, what the warning says, and the longest time.
    cases = [
        ("no KWallet", "/none", "/x", None, None, None, 2),
        ("no variable", opens, None, None, "no-login", "did not unlock", 2),
        ("empty variable", opens, "", None, "no-login", "did not unlock", 2),
        ("no variable, closed", opens, None, ("secrets", "ksecretd"), "no-login", "did not unlock", 2),
        ("dead socket", real, "/tmp/dead", None, "not-running", "not running", 8),
        ("silent socket", real, "/tmp/silent", None, "not-running", "not running", 10),
        ("handoff hangs", hangs, "/x", None, "not-running", "not running", 11),
        ("opens", opens, "/x", ("secrets", "ksecretd"), "is open", None, 3),
        ("opens late", late, "/x", ("secrets", "ksecretd"), "is open", None, 5),
        ("stays closed", "/usr/bin/true", "/x", ("secrets", "ksecretd"), "closed", "is closed", 8),
        ("no wallet", "/usr/bin/true", "/x", ("secrets", "ksecretd"), "closed", "is closed", 8),
        ("another one", opens, "/x", ("secrets", "gnome-keyring-d"), "other-service", "GNOME Keyring", 3),
        ("does not answer", opens, "/x", ("silent", "ksecretd"), "unknown", "did not answer", 5),
    ]
    with RealUnits():
        systemctl("daemon-reload")
        for name, program, login, service, log, warning, limit in cases:
            reset()
            stub("opens", "touch /tmp/wallet-open")
            stub("hangs", "sleep 4321")
            # It ends at once, and the wallet opens after that.
            stub("late", "(sleep 1.5; touch /tmp/wallet-open) > /dev/null 2>&1 &")
            if name == "no wallet":
                (TMP / "wallet-none").touch()
            process_service = secrets(*service) if service else None
            values = {} if login is None else {"PAM_KWALLET5_LOGIN": login}
            began = time.monotonic()
            process = start(wallet_login(program, **values))
            wait(f"{name}: autostart", lambda: any(s[0] == "autostart" for s in started()), 20)
            took = time.monotonic() - began
            assert took < limit, (name, took)
            ran = any(s[0] in ("opens", "hangs", "late") for s in started())
            assert ran == (bool(login) and program in (opens, hangs, late)), (name, started())
            if log:
                assert log in LOG.read_text(), (name, LOG.read_text())
            else:
                assert "KWallet" not in LOG.read_text(), LOG.read_text()
            if warning:
                shown = wait(f"{name}: the warning", lambda: text("notifications"))
                assert warning in shown and shown.count("\n") == 1, (name, shown)
                assert "Do not start browsers" in shown
            else:
                time.sleep(0.5)
                assert not text("notifications"), (name, text("notifications"))
            wait("the warning's file", lambda: not (RUNTIME / "reika-wallet-warning").exists())
            assert run("pgrep", "-f", "[s]leep 4321", check=False).returncode == 1, name
            assert not (TMP / "trap").exists(), f"{name}: D-Bus started a Secret Service"
            assert not failed_units(), (name, failed_units())
            command("logout", "--now")
            assert process.wait(30) == 0, (name, LOG.read_text())
            if process_service:
                process_service.kill()
                process_service.wait()
    spring_the_trap()
    silent.close()


def case_real_kwallet():
    """The real ksecretd, handoff, and portal, whose unit waits for the
    graphical session. Nothing may wait for the portal before that."""
    if not pathlib.Path("/reika-comp").exists():
        return "skipped: no reika-comp"
    needed = ("/usr/bin/ksecretd", "/usr/lib/pam_kwallet_init", "/usr/lib/systemd/user/xdg-desktop-portal.service")
    if missing := [path for path in needed if not pathlib.Path(path).exists()]:
        return f"skipped: no {missing[0]}"
    unit = pathlib.Path(needed[2]).read_text()
    assert "After=graphical-session.target" in unit, "or this test shows nothing"
    baseline = environment()
    with RealUnits():
        # Not the stand-ins.
        for name in ("xdg-desktop-portal.service", "plasma-xdg-desktop-portal-kde.service"):
            (UNITS / name).unlink()
        systemctl("daemon-reload")
        # The handoff sends lines, so no odd values.
        login = {n: v for n, v in real_compositor().items() if n not in ("ODD", "ESCAPE", "LATIN")}
        login |= {"PAM_KWALLET5_LOGIN": str(RUNTIME / "kwallet5.socket")}
        pid = run("python3", "-I", "/sandbox/pam_login.py", env=login).stdout.strip()
        try:
            time.sleep(1)
            assert alive(pid), "it must still wait for the handoff"
            secret = "busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus".split()
            secret += ["NameHasOwner", "s", "org.freedesktop.secrets"]
            assert "false" in run(*secret).stdout
            began = time.monotonic()
            process = start(login)
            assert environment()["QT_QPA_PLATFORMTHEME"] == "xdgdesktopportal", "for all other programs"
            wait("the graphical session", lambda: active("graphical-session.target"))
            took = time.monotonic() - began
            assert "KWallet is open" in LOG.read_text(), LOG.read_text()
            assert "a problem with KWallet" not in LOG.read_text()
            assert took < 3, took
            assert "true" in run(*secret).stdout
            command("logout", "--now")
            assert process.wait(30) == 0, LOG.read_text()
        finally:
            subprocess.run(["pkill", "-KILL", "-x", "ksecretd"])
            (RUNTIME / "kwallet5.socket").unlink(missing_ok=True)
            wait("ksecretd's end", lambda: not alive(pid))
        # The real portals can fail: the document portal needs FUSE, and GTK's
        # can lose its display first.
        failed = [line for line in failed_units().splitlines() if "-portal" not in line.split()[0]]
        assert not failed, failed
    assert environment() == baseline


def case_portal_choices():
    """The real portal with Reika's file, also if others' backends are
    installed. It says what it chose, and then cannot start them here."""
    portal = "/usr/lib/xdg-desktop-portal"
    backends = {"gtk", "wlr"}
    installed = {path.stem for path in pathlib.Path("/usr/share/xdg-desktop-portal/portals").glob("*.portal")}
    if not os.path.exists(portal) or not backends <= installed:
        return f"skipped: not all of {portal} and {sorted(backends)}"
    home = pathlib.Path.home() / ".local/share/xdg-desktop-portal"
    home.mkdir(parents=True, exist_ok=True)
    shutil.copy("/data/portals/reika-portals.conf", home)
    log = TMP / "portal.log"
    try:
        with open(log, "w") as out:
            env = {**os.environ, "XDG_CURRENT_DESKTOP": "Reika"}
            process = subprocess.Popen([portal, "-v", "-r"], env=env, stdout=out, stderr=out)
            try:
                chosen = "Using wlr.portal for org.freedesktop.impl.portal.Screenshot"
                wait("its choices", lambda: chosen in log.read_text(), 20)
                time.sleep(1)
            finally:
                process.kill()
                process.wait()
        found = re.findall(r"Using (\S+)\.portal for org\.freedesktop\.impl\.portal\.(\w+)", log.read_text())
    finally:
        shutil.rmtree(home)
    chosen = {interface: backend for backend, interface in found}
    assert len(chosen) == len(set(found)), found
    assert set(chosen.values()) == backends, chosen
    assert {i for i, backend in chosen.items() if backend == "wlr"} == {"ScreenCast", "Screenshot"}, chosen
    assert {"FileChooser", "Settings", "Notification", "Inhibit"} <= set(chosen), chosen
    assert "Secret" not in chosen, chosen
    others = sorted(installed - backends)
    return f"ok (also installed: {' '.join(others) or 'none'})"


def keyring(*program, **more):
    """Starts a program by `reika-session keyring`, in English unless asked."""
    env = {**LOGIN, "LANG": "en_US.UTF-8", "REIKA_SESSION_PROMPT_SECONDS": "2", **more}
    return subprocess.run([SESSION, "keyring", "--", *program], env=env, cwd="/tmp", capture_output=True, text=True, timeout=30)


def case_keyring():
    """A program only starts if GNOME Keyring is there and unlocked, and
    nothing is started to find out."""
    spring_the_trap()
    notes = subprocess.Popen(["/usr/bin/python3", "-I", "/sandbox/fake_service.py", "notifications"])
    owner = "busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus NameHasOwner s"
    wait("notifications", lambda: "true" in run(*owner.split(), "org.freedesktop.Notifications").stdout)
    daemon = "gnome-keyring-daemon"
    # Kind, program, open, no keyring, the prompt's answer; whether it
    # starts, what it says, what is asked, and the time that it may take.
    situations = [
        (None, None, False, False, None, False, "not running", "", 2),
        ("secrets", "ksecretd", True, False, None, False, "KWallet", "", 2),
        ("secrets", "ksecretd", False, False, "unlock", False, "KWallet", "", 2),
        ("secrets", "other-secrets", True, False, None, False, "Another program", "", 2),
        ("silent", daemon, True, False, None, False, "looking at the Secret Service", "", 4),
        ("secrets", daemon, True, True, None, False, "no keyring yet", "", 2),
        ("secrets", daemon, True, False, None, True, "", "", 2),
        ("secrets", daemon, False, False, "unlock", True, "", "Prompt\n", 3),
        ("secrets", daemon, False, False, "early", True, "", "Prompt\n", 3),
        ("secrets", daemon, False, False, "cancel", False, "is locked", "Prompt\n", 3),
        ("secrets", daemon, False, False, "lies", False, "is locked", "Prompt\n", 3),
        ("secrets", daemon, False, False, "end", False, "not running", "Prompt\n", 1.5),
        ("secrets", daemon, False, False, None, False, "may still be open", "Prompt\nDismiss\n", 5),
        ("secrets", daemon, False, False, "elsewhere", True, "", "Prompt\nDismiss\n", 3),
    ]
    code = "import os, sys; open('/tmp/p', 'w').write(repr([sys.argv[1:], os.getcwd(), os.environ['X']]))"
    program = ["/usr/bin/python3", "-Ic", code, "a b", "", "--", "%U"]
    try:
        for kind, name, is_open, none, prompt, starts, says, asked, limit in situations:
            what = (kind, name, is_open, none, prompt)
            for file in ("wallet-open", "wallet-none", "prompt-answer", "prompts", "p", "notifications"):
                (TMP / file).unlink(missing_ok=True)
            if is_open:
                (TMP / "wallet-open").touch()
            if none:
                (TMP / "wallet-none").touch()
            if prompt:
                (TMP / "prompt-answer").write_text(prompt)
            service = secrets(kind, name) if kind else None
            try:
                began = time.monotonic()
                done = keyring(*program, X="1")
                took = time.monotonic() - began
            finally:
                if service:
                    service.kill()
                    service.wait()
            assert (TMP / "p").exists() == starts, (what, done)
            assert done.returncode == (0 if starts else 126), (what, done)
            assert says in done.stderr and bool(done.stderr) != starts, (what, done)
            assert ("may still be open" in done.stderr) == (says == "may still be open"), (what, done)
            assert text("prompts") == asked, (what, text("prompts"))
            assert took < limit, (what, took)
            if starts:
                assert text("p") == repr([program[3:], "/tmp", "1"]), what
                assert not text("notifications"), what
            else:
                assert text("notifications").startswith("python3 was not started|"), what
                assert says in text("notifications"), what
            wait("no Secret Service", lambda: "false" in run(*owner.split(), "org.freedesktop.secrets").stdout)
            assert not (TMP / "trap").exists(), what
        # From a menu entry that could not be read.
        (TMP / "notifications").unlink(missing_ok=True)
        assert keyring().returncode == 126
        assert "cannot check" in text("notifications")
        # In the user's language: Japanese, a sentence's own full stop.
        (TMP / "notifications").unlink(missing_ok=True)
        japanese = keyring(LANG="ja_JP.UTF-8")
        assert japanese.stderr.startswith("reika-session: プログラムを起動しませんでした。"), japanese
        assert text("notifications").startswith("プログラムを起動しませんでした|"), text("notifications")
        no_bus = keyring(*program, X="1", XDG_RUNTIME_DIR="/tmp")
        assert no_bus.returncode == 126, no_bus
        spring_the_trap()
    finally:
        notes.kill()
        notes.wait()


def case_keyring_kwallet():
    """With KWallet, a listed program starts only with
    --password-store=kwallet6 in place of any other store, after the wallet
    is open; one not known to take the option does not start."""
    spring_the_trap()
    notes = subprocess.Popen(["/usr/bin/python3", "-I", "/sandbox/fake_service.py", "notifications"])
    owner = "busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus NameHasOwner s"
    wait("notifications", lambda: "true" in run(*owner.split(), "org.freedesktop.Notifications").stdout)
    programs = TMP / "programs"
    programs.write_text("test-chromium\ntest-electron --password-store=gnome-libsecret\n")
    own = pathlib.Path.home() / ".config/reika/keyring-programs"
    own.parent.mkdir(parents=True, exist_ok=True)
    own.write_text("own-electron --password-store=gnome-libsecret\nown-tool --x\n")
    for name in ("test-chromium", "test-electron", "own-electron", "own-tool"):
        path = TMP / name
        path.write_text("#!/usr/bin/python3 -I\nimport sys\nopen('/tmp/p', 'w').write(repr(sys.argv[1:]))\n")
        path.chmod(0o755)
    # Service, open, no wallet, the prompt's answer, the program and its
    # words; what it gets (None: not started), what it says, what is asked.
    kwallet6 = "--password-store=kwallet6"
    libsecret = "--password-store=gnome-libsecret"
    situations = [
        ("ksecretd", True, False, None, "test-chromium", ["%U"], [kwallet6, "%U"], "", ""),
        ("ksecretd", True, False, None, "test-electron", [libsecret, "a b"], [kwallet6, "a b"], "", ""),
        ("ksecretd", True, False, None, "own-electron", [libsecret, "--", libsecret], [kwallet6, "--", libsecret], "", ""),
        ("ksecretd", True, False, None, "own-tool", ["--x"], None, "does not know how", ""),
        ("ksecretd", False, False, "unlock", "test-electron", [libsecret], [kwallet6], "", "Prompt\n"),
        ("ksecretd", False, False, "cancel", "test-electron", [libsecret], None, "wallet is closed", "Prompt\n"),
        ("ksecretd", False, False, "end", "test-electron", [libsecret], None, "not running", "Prompt\n"),
        ("ksecretd", False, False, None, "test-electron", [libsecret], None, "after opening the wallet", "Prompt\nDismiss\n"),
        ("ksecretd", True, True, None, "test-electron", [libsecret], None, "no wallet yet", ""),
        # The not-known one is refused before any prompt.
        ("ksecretd", False, False, "unlock", "own-tool", ["--x"], None, "does not know how", ""),
        # GNOME Keyring: as the list says.
        ("gnome-keyring-daemon", True, False, None, "test-electron", [libsecret], [libsecret], "", ""),
        ("gnome-keyring-daemon", True, False, None, "own-tool", ["--x"], ["--x"], "", ""),
    ]
    try:
        for daemon, is_open, none, prompt, name, words, gets, says, asked in situations:
            what = (daemon, is_open, none, prompt, name)
            for file in ("wallet-open", "wallet-none", "prompt-answer", "prompts", "p", "notifications"):
                (TMP / file).unlink(missing_ok=True)
            if is_open:
                (TMP / "wallet-open").touch()
            if none:
                (TMP / "wallet-none").touch()
            if prompt:
                (TMP / "prompt-answer").write_text(prompt)
            service = secrets("secrets", daemon)
            try:
                done = keyring(str(TMP / name), *words, REIKA_SESSION_KEYRING_PROGRAMS=str(programs))
            finally:
                service.kill()
                service.wait()
            assert done.returncode == (126 if gets is None else 0), (what, done)
            if gets is None:
                assert not (TMP / "p").exists(), what
                assert says in done.stderr, (what, done)
                assert text("notifications").startswith(f"{name} was not started|"), (what, text("notifications"))
            else:
                assert text("p") == repr(gets), (what, text("p"))
                assert not done.stderr and not text("notifications"), (what, done)
            assert text("prompts") == asked, (what, text("prompts"))
            wait("no Secret Service", lambda: "false" in run(*owner.split(), "org.freedesktop.secrets").stdout)
            assert not (TMP / "trap").exists(), what
        # In Japanese.
        (TMP / "wallet-open").touch()
        service = secrets("secrets", "ksecretd")
        try:
            japanese = keyring(str(TMP / "own-tool"), LANG="ja_JP.UTF-8", REIKA_SESSION_KEYRING_PROGRAMS=str(programs))
        finally:
            service.kill()
            service.wait()
        assert "KWallet で起動する方法を知りません" in japanese.stderr, japanese
        spring_the_trap()
    finally:
        own.unlink(missing_ok=True)
        programs.unlink(missing_ok=True)
        notes.kill()
        notes.wait()


def case_keyring_entries():
    """Menu entries and links go through it, only in the session. Also
    those that are installed here, as GLib finds them."""
    baseline = environment()
    share, home = TMP / "share/applications", pathlib.Path.home()
    share.mkdir(parents=True, exist_ok=True)
    own = home / ".local/share/applications"
    own.mkdir(parents=True, exist_ok=True)
    browser = TMP / "test-browser"
    browser.write_text('#!/bin/sh\necho "$@" > /tmp/browsed\n')
    browser.chmod(0o755)
    entry = f"[Desktop Entry]\nType=Application\nName=Test\nExec={browser} %u\nMimeType=x-scheme-handler/reika-test;\n"
    (share / "browser.desktop").write_text(entry)
    (share / "mine.desktop").write_text(entry)
    (own / "mine.desktop").write_text(entry)
    (home / ".config").mkdir(exist_ok=True)
    mimeapps = home / ".config/mimeapps.list"
    mimeapps.write_text("[Default Applications]\nx-scheme-handler/reika-test=browser.desktop\n")
    programs = TMP / "programs"
    listed = pathlib.Path("/data/keyring/programs").read_text()
    programs.write_text(f"{listed}\ntest-browser --option\n")
    login = {**LOGIN, "XDG_DATA_DIRS": "/tmp/share:/usr/share", "REIKA_SESSION_KEYRING_PROGRAMS": str(programs)}
    look = (
        "import gi, sys; gi.require_version('GioUnix', '2.0')\n"
        "from gi.repository import Gio, GioUnix\n"
        "for i in sys.argv[1:]:\n"
        "    print(GioUnix.DesktopAppInfo.new(i + '.desktop').get_commandline())\n"
        "print(Gio.AppInfo.get_default_for_uri_scheme('reika-test').get_commandline())\n"
    )
    names = [line.split()[0] for line in listed.splitlines() if line and not line.startswith("#")]
    real = []
    for path in sorted(pathlib.Path("/usr/share/applications").glob("*.desktop")):
        commands = re.findall(r"(?m)^Exec=(\S+)", path.read_text(errors="replace"))
        if any(pathlib.Path(c.strip('"')).name in names for c in commands):
            real.append(path.stem)
    folder = RUNTIME / "reika-data"
    try:
        for crash in (False, True):
            reset()
            (TMP / "browsed").unlink(missing_ok=True)
            process = start(login)
            now = environment()
            assert now["XDG_DATA_DIRS"] == f"{folder}:/tmp/share:/usr/share", now["XDG_DATA_DIRS"]
            comp = json.loads(text("comp-env"))
            assert comp["XDG_DATA_DIRS"] == now["XDG_DATA_DIRS"], "also for what it starts"
            assert "not checked: mine" in LOG.read_text(), LOG.read_text()
            env = {**LOGIN, **now}
            lines = run("/usr/bin/python3", "-Ic", look, "browser", "mine", *real, env=env).stdout.splitlines()
            checked = f"{SESSION} keyring -- {browser} --option %u"
            assert lines[0] == checked and lines[-1] == checked, lines
            assert lines[1] == f"{browser} %u", "the user's own entry wins"
            for name, line in zip(real, lines[2:-1], strict=True):
                assert line.startswith(f"{SESSION} keyring -- "), (name, line)
                assert ("--password-store" in line) == ("edge" not in line and "chrom" not in line), (name, line)

            # A link, without a keyring and with one.
            service = None
            for unlocked in (False, True):
                if unlocked:
                    (TMP / "wallet-open").touch()
                    service = secrets("secrets", "gnome-keyring-daemon")
                run("gio", "open", "reika-test:x", env=env)
                if unlocked:
                    wait("the browser", lambda: text("browsed") == "--option reika-test:x\n")
                else:
                    time.sleep(1)
                    assert not text("browsed"), "not without a keyring"
            service.kill()
            service.wait()
            (TMP / "wallet-open").unlink()
            if crash:
                process.kill()
                process.wait()
                wait("the cleanup service", lambda: not services(), 30)
                assert_clean(baseline)
            else:
                command("logout", "--now")
                finish(process, baseline)
            assert not folder.exists()
    finally:
        shutil.rmtree(TMP / "share")
        (own / "mine.desktop").unlink()
        mimeapps.unlink()
    return f"ok (also checked: {' '.join(real) or 'none'})"


def case_keyring_links():
    """What the changed entries open stays the same without a default: for
    GLib, with the installed ones, and for the real portal's choices."""
    share = TMP / "share/applications"
    share.mkdir(parents=True)
    for name in ("another", "browser", "last"):
        program = "test-browser" if name == "browser" else "true"
        (share / f"{name}.desktop").write_text(
            f"[Desktop Entry]\nType=Application\nName=Test\nExec={program} %u\nMimeType=x-scheme-handler/reika-test;\n"
        )
    browser = TMP / "test-browser"
    browser.write_text("#!/bin/sh\n")
    browser.chmod(0o755)
    (share / "browser.desktop").write_text((share / "browser.desktop").read_text().replace("test-browser", str(browser)))
    ours = "x-scheme-handler/reika-test"
    (share / "mimeinfo.cache").write_text(f"[MIME Cache]\n{ours}=last.desktop;browser.desktop;another.desktop;\n")
    programs = TMP / "programs"
    listed = pathlib.Path("/data/keyring/programs").read_text()
    programs.write_text(f"{listed}\ntest-browser\n")
    dirs = "/tmp/share:/usr/share"
    look = (
        "import sys; from gi.repository import Gio\n"
        "for kind in sys.argv[1:]:\n"
        "    default = Gio.AppInfo.get_default_for_type(kind, False)\n"
        "    print(kind, default and default.get_id(), *(a.get_id() for a in Gio.AppInfo.get_all_for_type(kind)))\n"
    )
    reset()
    process = start({**LOGIN, "XDG_DATA_DIRS": dirs, "REIKA_SESSION_KEYRING_PROGRAMS": str(programs)})
    try:
        now = environment()
        index = (RUNTIME / "reika-data/applications/mimeinfo.cache").read_text()
        kinds = [line.split("=")[0] for line in index.splitlines()[1:]]
        assert ours in kinds, index

        def handlers(data):
            env = {**LOGIN, **now, "XDG_DATA_DIRS": data}
            return run("/usr/bin/python3", "-Ic", look, *kinds, env=env).stdout.splitlines()

        found = handlers(now["XDG_DATA_DIRS"])
        assert f"{ours} last.desktop last.desktop browser.desktop another.desktop" in found, found
        assert found == handlers(dirs), (found, handlers(dirs))
        portal = portal_choices_for("reika-test:x", {**LOGIN, **now})
        assert portal is None or portal == ["another", "browser", "last"], portal
    finally:
        command("logout", "--now")
        process.wait(30)
        shutil.rmtree(TMP / "share")
    return f"ok ({len(kinds)} types{', without the portal' if portal is None else ''})"


def portal_choices_for(uri, env):
    """The programs that the real portal offers for a link."""
    portal = "/usr/lib/xdg-desktop-portal"
    if not os.path.exists(portal):
        return None
    folder = TMP / "portals"
    folder.mkdir()
    (folder / "test.portal").write_text(
        "[portal]\nDBusName=org.freedesktop.impl.portal.desktop.test\nInterfaces=org.freedesktop.impl.portal.AppChooser;\n"
    )
    (folder / "portals.conf").write_text("[preferred]\ndefault=test\n")
    (TMP / "choices").unlink(missing_ok=True)
    chooser = subprocess.Popen(["/usr/bin/python3", "-I", "/sandbox/fake_service.py", "chooser"])
    log = open(TMP / "portal.log", "w")
    process = subprocess.Popen(
        [portal, "-v", "-r"], env={**env, "XDG_DESKTOP_PORTAL_DIR": str(folder)}, stdout=log, stderr=log
    )
    try:
        owner = "busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus NameHasOwner s"
        for name in ("org.freedesktop.impl.portal.desktop.test", "org.freedesktop.portal.Desktop"):
            wait(name, lambda: "true" in run(*owner.split(), name).stdout, 30)
        ask = (
            "import sys; from gi.repository import Gio, GLib\n"
            "bus = Gio.bus_get_sync(Gio.BusType.SESSION)\n"
            "args = GLib.Variant('(ssa{sv})', ('', sys.argv[1], {}))\n"
            "name, path = 'org.freedesktop.portal.Desktop', '/org/freedesktop/portal/desktop'\n"
            "bus.call_sync(name, path, 'org.freedesktop.portal.OpenURI', 'OpenURI', args, None, 0, 20000)\n"
            # The portal forgets a request when its program leaves the bus.
            "GLib.timeout_add(3000, sys.exit); GLib.MainLoop().run()\n"
        )
        run("/usr/bin/python3", "-Ic", ask, uri)
        wait("the portal's choices", lambda: (TMP / "choices").exists())
        return sorted(text("choices").split())
    except Exception:
        print((TMP / "portal.log").read_text()[-3000:])
        raise
    finally:
        for p in (process, chooser):
            p.kill()
            p.wait()
        log.close()
        shutil.rmtree(folder)


def case_missing_programs():
    """Without any of them, the session starts, and no unit has failed."""
    with RealUnits(bridges=False, mako=False):
        # The idle policy is reika-session itself, which is always there.
        stub("idle")
        systemctl("daemon-reload")
        stub("opens", "true")
        # Also a warning that nobody can show.
        process = start(wallet_login(STUBS / "opens"))
        wait("autostart", lambda: any(s[0] == "autostart" for s in started()))
        # reika-idle.service is reika-session itself, which is always there.
        for unit in ("reika-shell", "reika-waybar", "reika-polkit-agent"):
            assert systemctl("show", "-P", "ConditionResult", f"{unit}.service") == "no", unit
        wait("the warning to give up", lambda: "was not shown" in LOG.read_text(), 25)
        wait("the unit", lambda: not active("reika-wallet-warning.service"))
        assert not failed_units(), failed_units()
        assert active("reika-session.target") and process.poll() is None
        command("logout", "--now")
        assert process.wait(30) == 0 and not failed_units(), failed_units()


def case_bridge_crashes():
    """It comes back, and stops trying at its limit."""
    with RealUnits():
        stub("shell", "[ -e /tmp/crashed-once ] && exec sleep infinity; touch /tmp/crashed-once; exit 3")
        stub("idle", "exit 3")
        systemctl("daemon-reload")
        for _ in range(2):
            reset()
            process = start(wallet_login("/none"))
            wait("the shell, again", lambda: [s[0] for s in started()].count("shell") == 2)
            wait("the limit", lambda: "reika-idle.service" in failed_units(), 20)
            assert [s[0] for s in started()].count("idle") == 4, started()
            time.sleep(1.5)
            assert active("reika-shell.service"), "still there"
            assert "waybar" not in [s[0] for s in started()], "no second bar"
            assert [s[0] for s in started()].count("idle") == 4, "no more tries"
            # mako comes back with the next notification.
            systemctl("kill", "--signal=KILL", "mako.service")
            wait("mako to be gone", lambda: not active("mako.service"))
            names = "org.freedesktop.Notifications /org/freedesktop/Notifications org.freedesktop.Notifications"
            call = ["busctl", "--user", "call", *names.split(), "Notify", "susssasa{sv}i"]
            run(*call, "test", "0", "", "again", "text", "0", "0", "0")
            wait("mako", lambda: "again" in text("notifications") and active("mako.service"))
            command("logout", "--now")
            # The next login (the second round) can start all of them again.
            assert process.wait(30) == 0 and not failed_units(), failed_units()


WATCHER = "org.kde.StatusNotifierWatcher"


def bus_pid(name):
    """The process that has this name on the bus, or 0."""
    call = "busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus GetConnectionUnixProcessID s"
    answer = run(*call.split(), name, check=False)
    return int(answer.stdout.split()[1]) if answer.returncode == 0 else 0


def main_pid(unit):
    return int(systemctl("show", "-P", "MainPID", unit))


def tray_icons():
    """What the tray lists, or None if nobody answers."""
    out = run("busctl", "--user", "--json=short", "--timeout=2", "get-property", WATCHER,
              "/StatusNotifierWatcher", WATCHER, "RegisteredStatusNotifierItems", check=False)
    return json.loads(out.stdout)["data"] if out.returncode == 0 else None


def tray_icon(name):
    """A program that registers an icon."""
    process = subprocess.Popen(["/usr/bin/python3", "-I", "/sandbox/own_name.py", name])
    wait(name, lambda: bus_pid(name))
    run("busctl", "--user", "call", WATCHER, "/StatusNotifierWatcher", WATCHER, "RegisterStatusNotifierItem", "s", name)
    return process


def case_tray():
    """The list of the tray's icons is there before the shell, outlives its
    crash, and does not go to kded6, which has none to offer."""
    icon = "org.kde.StatusNotifierItem-77-1"
    with RealUnits():
        stub("shell", f"busctl --user status {WATCHER} > /dev/null && echo tray-first >> /tmp/started; exec sleep infinity")
        systemctl("daemon-reload")
        process = start(wallet_login("/none"))
        wait("the shell", lambda: ["tray-first"] in started())
        tray = main_pid("reika-tray.service")
        assert tray and bus_pid(WATCHER) == tray
        systemctl("start", "fake-kded6.service")
        program = tray_icon(icon)
        assert tray_icons() == [icon]
        nobody = run("busctl", "--user", "call", WATCHER, "/StatusNotifierWatcher", WATCHER,
                     "RegisterStatusNotifierItem", "s", "org.example.Nobody", check=False)
        assert nobody.returncode != 0 and tray_icons() == [icon], "nobody has that name"

        systemctl("kill", "--signal=KILL", "reika-shell.service")
        wait("the shell, again", lambda: started().count(["tray-first"]) == 2)
        assert bus_pid(WATCHER) == tray and tray_icons() == [icon]
        program.kill()
        program.wait()
        wait("the icon to go", lambda: tray_icons() == [])

        # If the list itself crashes, kded6 is next, and gives the name up.
        os.kill(tray, signal.SIGKILL)
        wait("the list, again", lambda: main_pid("reika-tray.service") not in (0, tray) and tray_icons() == [], 15)
        assert bus_pid(WATCHER) == main_pid("reika-tray.service")
        assert not active("fake-kded6.service") and active("reika-shell.service")
        assert "kded6 has the tray's name" in LOG.read_text()
        assert not failed_units(), failed_units()

        # Another tray that works keeps its place, and this one waits.
        command("logout", "--now")
        assert process.wait(30) == 0 and not failed_units(), failed_units()
        assert not bus_pid(WATCHER)
        reset()
        other = subprocess.Popen(["/usr/bin/python3", "-I", "/sandbox/own_name.py", WATCHER])
        wait("the other tray", lambda: bus_pid(WATCHER) == other.pid)
        process = start(wallet_login("/none"))
        wait("the shell", lambda: ["tray-first"] in started())
        assert bus_pid(WATCHER) == other.pid and active("reika-tray.service")
        other.kill()
        other.wait()
        wait("its turn", lambda: tray_icons() == [])
        command("logout", "--now")
        assert process.wait(30) == 0 and not failed_units(), failed_units()


def case_waybar_instead():
    """Waybar runs where the shell is not installed, or is masked."""
    with RealUnits():
        (STUBS / "shell").unlink()
        systemctl("daemon-reload")
        process = start(wallet_login("/none"))
        wait("the bar", lambda: any(s[0] == "waybar" for s in started()))
        assert systemctl("show", "-P", "ConditionResult", "reika-shell.service") == "no"
        command("logout", "--now")
        assert process.wait(30) == 0 and not failed_units(), failed_units()

        reset()
        stub("shell")
        masked = UNITS / "reika-shell.service"
        masked.unlink()
        masked.symlink_to("/dev/null")
        systemctl("daemon-reload")
        assert systemctl("show", "-P", "LoadState", "reika-shell.service") == "masked"
        process = start(wallet_login("/none"))
        wait("the bar", lambda: any(s[0] == "waybar" for s in started()))
        assert "shell" not in [s[0] for s in started()]
        command("logout", "--now")
        assert process.wait(30) == 0 and not failed_units(), failed_units()


def case_shell_first():
    """mako and polkit-gnome run only where the shell does not, as Waybar."""
    notify = "busctl --user call org.freedesktop.Notifications /org/freedesktop/Notifications"
    notify = [*notify.split(), "org.freedesktop.Notifications", "Notify", "susssasa{sv}i"]
    notify += ["test", "0", "", "hello", "text", "0", "0", "0"]
    with RealUnits():
        drop_in = UNITS / "mako.service.d"
        drop_in.mkdir()
        shutil.copy("/data/mako/reika-shell-first.conf", drop_in)
        systemctl("daemon-reload")
        process = start(wallet_login("/none"))
        wait("the shell", lambda: any(s[0] == "shell" for s in started()))
        assert run(*notify, check=False).returncode != 0, "nobody shows it"
        assert not active("mako.service") and not active("reika-polkit-agent.service")
        assert "polkit" not in [s[0] for s in started()]
        command("logout", "--now")
        assert process.wait(30) == 0 and not failed_units(), failed_units()

        reset()
        masked = UNITS / "reika-shell.service"
        masked.unlink()
        masked.symlink_to("/dev/null")
        systemctl("daemon-reload")
        process = start(wallet_login("/none"))
        wait("polkit-gnome", lambda: any(s[0] == "polkit" for s in started()))
        run(*notify)
        wait("mako", lambda: "hello" in text("notifications") and active("mako.service"))
        command("logout", "--now")
        assert process.wait(30) == 0 and not failed_units(), failed_units()


def panels():
    return text("shell-out").count("panel HEADLESS-1: opened")


def case_real_shell_crashes():
    """The real shell, crashed with SIGABRT: its panel is back soon, and a
    program started as its launcher does runs on. Past its limit, the
    fallbacks start (question 40), and a notification says where to look.
    (Not SIGSEGV: .NET's handler ignores one that kill sends. SIGABRT is
    how glibc ends a program whose heap is broken.)"""
    if not pathlib.Path("/reika-comp").exists():
        return "skipped: no reika-comp"
    if not pathlib.Path("/reika-shell/reika-shell").exists():
        return "skipped: no reika-shell (its NativeAOT build)"
    with RealUnits():
        stub("shell", "exec /reika-shell/reika-shell >> /tmp/shell-out 2>&1")
        # As installed: mako only where the shell does not run.
        drop_in = UNITS / "mako.service.d"
        drop_in.mkdir()
        shutil.copy("/data/mako/reika-shell-first.conf", drop_in)
        systemctl("daemon-reload")
        baseline = environment()
        process = start({**real_compositor(), "REIKA_SESSION_WALLET_INIT": "/none"})
        try:
            wait("the panel", lambda: panels() == 1, 30)
        except AssertionError:
            raise AssertionError(text("shell-out")[-2000:]) from None
        display = {"WAYLAND_DISPLAY": environment()["WAYLAND_DISPLAY"]}
        program = subprocess.Popen([SESSION, "run", "--", "sleep", "9876"], env={**LOGIN, **display})
        wait("the program's scope", lambda: scope_of(program.pid).startswith("app-reika-sleep-"))
        icon = "org.kde.StatusNotifierItem-88-1"
        systemctl("start", "fake-kded6.service")
        in_tray = tray_icon(icon)
        shown = lambda: text("shell-out").count(f"tray[session]: + {icon}")  # noqa: E731
        wait("the icon", lambda: shown() == 1)
        # Four starts in a minute: three crashes come back.
        took = []
        for crash in range(1, 5):
            pid = int(systemctl("show", "-P", "MainPID", "reika-shell.service"))
            assert pid > 0, crash
            began = time.monotonic()
            os.kill(pid, signal.SIGABRT)
            if crash == 4:
                break
            wait("the panel, again", lambda: panels() == crash + 1, 10)
            took.append(time.monotonic() - began)
            wait("the icon, again", lambda: shown() == crash + 1)
            assert "waybar" not in [s[0] for s in started()], "no bar while it comes back"
        # RestartSec=1, then the shell's own start.
        assert max(took) < 2, took
        wait("the shell to give up", lambda: "reika-shell.service" in failed_units(), 10)
        wait("the fallbacks", lambda: {"waybar", "polkit"} <= {s[0] for s in started()})
        wait("the notification", lambda: "journalctl --user -u reika-shell" in text("notifications"), 15)
        assert active("mako.service")
        assert [s[0] for s in started()].count("shell") == 4, started()
        assert program.poll() is None and alive(program.pid), "the program runs on"
        assert "the shell crashed too often" in LOG.read_text()
        command("logout", "--now")
        assert process.wait(30) == 0, LOG.read_text()
        program.wait(20)
        in_tray.kill()
        in_tray.wait()
        assert not failed_units(), failed_units()
        assert environment() == baseline
    return f"ok, the panel came back after {', '.join(f'{t:.1f}' for t in took)} s"


def case_scopes_and_privileges():
    """Programs that the real compositor starts get scopes, and the allow
    list still knows them, and only them. Reika's own settings are valid."""
    if not pathlib.Path("/reika-comp").exists():
        return "skipped: no reika-comp"
    if not shutil.which("wayland-info"):
        return "skipped: no wayland-info"
    info = os.path.realpath("/usr/bin/wayland-info")
    shutil.copy(info, "/tmp/other-info")
    config = TMP / "config/comp/config.toml"
    config.parent.mkdir(parents=True, exist_ok=True)
    own = pathlib.Path("/data/comp/config.toml").read_text()
    # Reika's own settings end with their [privileged] table.
    assert own.rsplit("\n[", 1)[-1].startswith("privileged]"), own
    config.write_text(f'{own}"{info}" = ["windows"]\n')
    code = "cat /proc/self/cgroup > /tmp/scope; pwd >> /tmp/scope; (cat /proc/self/cgroup) >> /tmp/scope"
    (TMP / "script").write_text(
        f"exec {info} > /tmp/info-listed; touch /tmp/info-1\n"
        "exec /tmp/other-info > /tmp/info-other; touch /tmp/info-2\n"
        f"exec {code}; touch /tmp/info-3\n"
        "exec exec sleep 8765\n"
    )
    login = real_compositor()
    wrapper = TMP / "real-bin/reika-comp"
    wrapper.write_text(wrapper.read_text().replace("--no-xwayland", "--no-xwayland --script /tmp/script"))
    baseline = environment()
    process = start({**login, "REIKA_CONFIG_DIR": "/tmp/config"})
    wait("the programs", lambda: all((TMP / f"info-{i}").exists() for i in (1, 2, 3)))
    windows = "zwlr_foreign_toplevel_manager_v1"
    assert windows in text("info-listed"), "the listed program has its privilege"
    assert "wl_compositor" in text("info-other") and windows not in text("info-other")
    lines = text("scope").splitlines()
    assert re.search(r"/app\.slice/app-reika-sh-\d+\.scope$", lines[0]), lines
    assert lines[2] == lines[0], "its child is in it, too"
    sleep = wait("the last one", lambda: run("pgrep", "-f", "[s]leep 8765", check=False).stdout.strip())
    assert scope_of(sleep).startswith("app-reika-sh-")
    log = re.sub(r"\x1b\[[0-9;]*m", "", (LOG.parent / "comp.log").read_text())
    assert not re.search(r"(WARN|ERROR).*(settings|binding)", log), log
    command("logout", "--now")
    assert process.wait(30) == 0, LOG.read_text()
    assert not alive(sleep) and environment() == baseline
    for path in TMP.glob("info-*"):
        path.unlink()


# ---------------------------------------------------------------------------

NAMES = "mode comp-pid comp-env asked say say.new order part-env p ready menu-pid menu-answer menu-choices started "
NAMES += "notifications wallet-open wallet-none trap crashed-once scope script moving prompt-answer prompts browsed"
NAMES += " logind logind-refuse idle-paths logind-events logind-idle logind-docked comp.log shell-out"
BASELINE = {}


def case_keyring_autostart():
    """Autostart entries of listed programs are checked by systemd, with
    the units that its generator makes, and only in the session. Also one
    that systemd only reads at the session's start."""
    baseline = environment()
    programs = TMP / "programs"
    programs.write_text("test-browser\ntest-app --opt=1\n")
    login = wallet_login("/none", REIKA_SESSION_KEYRING_PROGRAMS=str(programs))
    drop_ins = RUNTIME / "systemd/user"
    checked = ["web", "opt", "odd", "late"]
    try:
        with RealUnits() as units:
            stub("test-browser")
            stub("test-app")
            # As in A: the only listed one is new to systemd, which went on
            # running.
            (TMP / "wallet-open").touch()
            service = secrets("secrets", "gnome-keyring-daemon")
            units.entry("late", "", "test-browser")
            assert "app-late@" not in systemctl("list-unit-files", "app-*")
            process = start(login)
            wait("late", lambda: ["test-browser", "late"] in [line[:2] for line in started()], 20)
            assert (drop_ins / "app-late@autostart.service.d/reika-keyring.conf").is_file()
            command("logout", "--now")
            finish(process, baseline)
            service.kill()
            service.wait()
            (units.autostart / "late.desktop").unlink()
            systemctl("daemon-reload")
            units.entry("web", "", "test-browser")
            units.entry("opt", "", "test-app")
            units.entry("only-kde", "OnlyShowIn=KDE;", "test-browser")
            (units.autostart / "odd.desktop").write_text(
                f"[Desktop Entry]\nType=Application\nName=odd\nExec=sh -c \"{STUBS}/test-browser odd\"\n"
            )
            systemctl("daemon-reload")
            # Not in the session, it does nothing.
            assert command("keyring", "--autostart", "x").returncode == 0
            # Keyring, prompt answer; what starts, and what it says.
            situations = [
                (None, None, ["plain"], "not running"),
                ("open", None, ["late", "opt", "plain", "web"], ""),
                ("locked", "unlock", ["late", "opt", "plain", "web"], ""),
                ("locked", "cancel", ["plain"], "is locked"),
                # KWallet: an autostart entry cannot be given kwallet6.
                ("kwallet", None, ["plain"], "start it from the menu"),
            ]
            crashes = (False, False, False, True, False)
            for crash, (keyring, answer, starts, says) in zip(crashes, situations, strict=True):
                what = (keyring, answer)
                reset()
                for name in ("wallet-open", "prompt-answer", "prompts", "notifications", "started"):
                    (TMP / name).unlink(missing_ok=True)
                if keyring in ("open", "kwallet"):
                    (TMP / "wallet-open").touch()
                if answer:
                    (TMP / "prompt-answer").write_text(answer)
                daemon = "ksecretd" if keyring == "kwallet" else "gnome-keyring-daemon"
                service = secrets("secrets", daemon) if keyring else None
                # systemd has no unit for it yet.
                units.entry("late", "", "test-browser")
                assert "app-late@" not in systemctl("list-unit-files", "app-*")
                process = start(login)
                for name in checked:
                    conf = drop_ins / f"app-{name}@autostart.service.d/reika-keyring.conf"
                    assert conf.is_file(), (what, name)
                time_limit = systemctl("show", "-P", "TimeoutStartUSec", "app-web@autostart.service")
                assert time_limit == "2min 30s", time_limit
                assert "--opt=1" in systemctl("show", "-P", "ExecStart", "app-opt@autostart.service")
                stopped = [n for n in checked if n not in starts]
                # And the three bridges.
                enough = lambda: len(started()) >= len(starts) + 2 and text("notifications").count("\n") >= len(stopped)  # noqa: E731
                wait(what, enough, 20)
                time.sleep(0.7)
                names = sorted(line[1] for line in started() if line[0] in ("autostart", "test-browser", "test-app"))
                expected = sorted("--opt=1" if n == "opt" else n for n in starts)
                assert names == expected, (what, started())
                notes = text("notifications")
                assert notes.count("\n") == len(stopped), (what, notes)
                assert "odd was not started|Its autostart entry has a command that Reika cannot check." in notes, notes
                if says:
                    for name in ("test-browser", "test-app"):
                        assert f"{name} was not started|" in notes and says in notes, (what, notes)
                assert "only-kde" not in notes, "skipped by its own condition first"
                assert ("Prompt" in text("prompts")) == (keyring == "locked"), (what, text("prompts"))
                assert not failed_units(), failed_units()
                assert active("reika-session.target")
                # A session of another desktop: nothing.
                env = {**LOGIN, "XDG_CURRENT_DESKTOP": "KDE"}
                assert run(SESSION, "keyring", "--autostart", "x", "--unclear", env=env, check=False).returncode == 0
                assert command("keyring", "--autostart", "x", "--unclear", check=False).returncode == 126
                if crash:
                    process.kill()
                    process.wait()
                    wait("the cleanup service", lambda: not services(), 30)
                    assert_clean(baseline)
                else:
                    command("logout", "--now")
                    finish(process, baseline)
                assert not list(drop_ins.glob("*/reika-keyring.conf")), what
                assert "reika-keyring" not in systemctl("cat", "app-web@autostart.service"), what
                assert not failed_units(), failed_units()
                if service:
                    service.kill()
                    service.wait()
                (units.autostart / "late.desktop").unlink()
                systemctl("daemon-reload")
    finally:
        programs.unlink()


IDLE_OWN = pathlib.Path.home() / ".config/reika/idle"
SESSION_SETTINGS = pathlib.Path.home() / ".config/reika/session"
EFFECTS = {"Dim", "Undim", "ScreensOff", "ScreensOn", "Lock", "Suspend", "LockAndWait", "ReleaseSleep", "TakeSleep",
           "Restart", "RestartSleep"}


def idle_compositor(more=""):
    """The real compositor, with its log in /tmp/comp.log, and the
    privilege that reika-session needs to turn the screens off."""
    login = real_compositor()
    (TMP / "real-bin/reika-comp").write_text(
        "#!/bin/sh\necho $$ > /tmp/comp-pid\n"
        f"exec /reika-comp --backend headless --output 1280x720 --no-xwayland {more} 2>>/tmp/comp.log\n"
    )
    config = TMP / "idle-config/comp"
    config.mkdir(parents=True, exist_ok=True)
    (config / "config.toml").write_text(f'version = 1\n[privileged]\n"{SESSION}" = ["outputs"]\n')
    return {**login, "REIKA_CONFIG_DIR": str(TMP / "idle-config")}


class FakeLogind:
    """A private bus in place of the system bus, with logind's stand-in."""

    ADDRESS = "unix:path=/tmp/system-bus"

    def __enter__(self):
        self.bus = subprocess.Popen(["dbus-daemon", "--session", "--nofork", f"--address={self.ADDRESS}"])
        env = {"DBUS_SESSION_BUS_ADDRESS": self.ADDRESS, "PATH": "/usr/bin"}
        wait("the bus", lambda: run("busctl", f"--address={self.ADDRESS}", "status", check=False).returncode == 0)
        self.logind = subprocess.Popen(["python3", "-I", "/sandbox/fake_logind.py"], env=env)
        owner = f"busctl --address={self.ADDRESS} call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus "
        owner += "GetNameOwner s org.freedesktop.login1"
        wait("logind", lambda: run(*owner.split(), check=False).returncode == 0)
        return self

    def lock_session(self):
        run("busctl", f"--address={self.ADDRESS}", "call", "org.freedesktop.login1", "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager", "LockSession", "s", "1")

    def close_lid(self):
        run("busctl", f"--address={self.ADDRESS}", "call", "org.freedesktop.login1", "/org/freedesktop/login1",
            "org.reika.Sandbox", "CloseLid")

    def suspend(self):
        run("busctl", f"--address={self.ADDRESS}", "call", "org.freedesktop.login1", "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager", "Suspend", "b", "false")

    def __exit__(self, *_):
        for process in (self.logind, self.bus):
            process.kill()
            process.wait()


def start_idle(times=None, **more):
    """`reika-session idle` in the running session, with the compositor's
    display, and the times of the stages in seconds."""
    env = {**LOGIN, "WAYLAND_DISPLAY": environment()["WAYLAND_DISPLAY"], "DBUS_SYSTEM_BUS_ADDRESS": FakeLogind.ADDRESS}
    if times:
        env["REIKA_SESSION_IDLE_TIMES"] = times
    process = subprocess.Popen([SESSION, "idle"], env={**env, **more}, stdin=subprocess.DEVNULL)
    wait("the idle policy", lambda: "idle: serving" in LOG.read_text() or process.poll() is not None)
    assert process.poll() is None, LOG.read_text()
    return process


def stop_idle(process):
    process.terminate()
    assert process.wait(10) == 0, LOG.read_text()


def idle_lines():
    """The idle policy's lines in the log, without the time."""
    lines = (line.split("] ", 1)[-1] for line in LOG.read_text().splitlines())
    return [line.removeprefix("idle: ") for line in lines if line.startswith("idle: ")]


def effects():
    return [line for line in idle_lines() if line in EFFECTS]


def after(lines, mark):
    """What came after the last line that starts with `mark`."""
    places = [i for i, line in enumerate(lines) if line.startswith(mark)]
    assert places, (mark, lines)
    return lines[places[-1] + 1:]


def logind_events():
    return [line.split(" ", 1) for line in text("logind-events").splitlines()]


def case_idle_order():
    """Each stage in its order; a lock before sleep, from any cause, that is
    confirmed before sleep goes on; the times again after sleep; and
    logind's Lock signal (`loginctl lock-session`)."""
    if not pathlib.Path("/reika-comp").exists():
        return "skipped: no reika-comp"
    if not shutil.which("swaylock"):
        return "skipped: no swaylock, the compositor's locker"
    baseline = environment()
    try:
        with FakeLogind() as logind:
            process = start(idle_compositor())
            # The default times: nothing happens by itself here.
            idle = start_idle()
            wait("the delay", lambda: any(e[1] == "inhibit sleep delay" for e in logind_events()))
            # Sleep from elsewhere (the power menu, the lid): locked first.
            logind.suspend()
            wait("awake", lambda: any(e[1] == "woke" for e in logind_events()), 15)
            events = [e[1] for e in logind_events()]
            # Taken again after waking.
            assert events == ["inhibit sleep delay", "suspend", "released", "woke", "inhibit sleep delay"], events
            lines = idle_lines()
            order = after(lines, "LockAndWait")
            assert order[:2] == ["locked", "ReleaseSleep"], lines
            assert "session locked" in text("comp.log")
            wait("the times again", lambda: "Restart" in after(idle_lines(), "ReleaseSleep"))
            assert effects() == ["LockAndWait", "ReleaseSleep", "TakeSleep", "Restart"], effects()
            # `loginctl lock-session` (the launcher's Lock) locks.
            assert "`loginctl lock-session` locks (/org/freedesktop/login1/session/_31)" in idle_lines()
            logind.lock_session()
            wait("the lock", lambda: "logind asks to lock" in idle_lines())
            wait("the lock", lambda: effects()[-1:] == ["Lock"])
            stop_idle(idle)

            # The stages, with timed sleep turned on by the user, in the
            # file of earlier versions: it moves into the settings.
            IDLE_OWN.mkdir(parents=True, exist_ok=True)
            (IDLE_OWN / "timed-sleep").write_text("on\n")
            LOG.write_text("")
            idle = start_idle("1,2,3,4")
            assert not (IDLE_OWN / "timed-sleep").exists() and (IDLE_OWN / "timed-sleep.moved").exists()
            assert 'when-idle = "on"' in (SESSION_SETTINGS / "session.toml").read_text()
            wait("sleep", lambda: "TakeSleep" in effects(), 20)
            wait("the times again", lambda: "Restart" in effects())
            assert effects()[:10] == ["Dim", "ScreensOff", "Lock", "Suspend", "LockAndWait", "ReleaseSleep",
                                      "TakeSleep", "ScreensOn", "Undim", "Restart"], effects()
            assert "timed sleep: On" in idle_lines()
            comp = re.sub(r"\x1b\[[0-9;]*m", "", text("comp.log"))
            assert 'output power output="HEADLESS-1" on=false' in comp, comp[-2000:]
            assert any(e[1] == "suspend" for e in logind_events())
            stop_idle(idle)
            command("logout", "--now")
            finish(process, baseline)
    finally:
        shutil.rmtree(IDLE_OWN, ignore_errors=True)
        shutil.rmtree(SESSION_SETTINGS, ignore_errors=True)
        shutil.rmtree(TMP / "idle-config", ignore_errors=True)


def case_idle_unplugged():
    """The last monitor goes and comes back: the policy stays, and still
    turns the screens off."""
    if not pathlib.Path("/reika-comp").exists():
        return "skipped: no reika-comp"
    baseline = environment()
    SESSION_SETTINGS.mkdir(parents=True, exist_ok=True)
    (SESSION_SETTINGS / "session.toml").write_text('[sleep]\nwhen-idle = "off"\n')
    script = TMP / "comp-script"
    script.write_text("wait 5000\nunplug HEADLESS-1\nwait 2000\nplug 1280x720 HEADLESS-1\nwait 600000\n")
    try:
        with FakeLogind():
            process = start(idle_compositor(f"--script {script}"))
            idle = start_idle("10,11,60,90")
            wait("the monitor gone", lambda: "output removed" in text("comp.log"), 15)
            time.sleep(1)
            assert idle.poll() is None, LOG.read_text()
            wait("the screens off", lambda: "ScreensOff" in effects() or idle.poll() is not None, 25)
            assert idle.poll() is None, LOG.read_text()
            off = 'output power output="HEADLESS-1" on=false'
            wait("the new monitor off", lambda: off in re.sub(r"\x1b\[[0-9;]*m", "", text("comp.log")))
            stop_idle(idle)
            command("logout", "--now")
            finish(process, baseline)
    finally:
        shutil.rmtree(SESSION_SETTINGS, ignore_errors=True)
        shutil.rmtree(TMP / "idle-config", ignore_errors=True)
        script.unlink()


def holder(path, interface):
    process = subprocess.Popen(
        ["python3", "-I", "/sandbox/inhibitor.py", path, interface],
        env={**LOGIN, "DBUS_SESSION_BUS_ADDRESS": f"unix:path={RUNTIME}/bus"},
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
    )
    cookie = process.stdout.readline().strip()
    assert cookie.isdigit(), cookie
    return process, cookie


def held(mark):
    """Inhibited since `mark`, and nothing acted, for longer than the
    times of the first stages."""
    wait("inhibited", lambda: any(line.startswith("inhibited") for line in after(idle_lines(), mark)))
    time.sleep(3)
    since = after(idle_lines(), "inhibited")
    assert not [e for e in since if e in {"Dim", "ScreensOff", "Lock"}], since


def released(mark):
    """No longer inhibited after `mark`, and the times start again."""
    wait("released", lambda: "no longer inhibited" in after(idle_lines(), mark), 15)
    wait("dimmed again", lambda: "Dim" in after(idle_lines(), "no longer inhibited"), 10)


def case_idle_inhibitors():
    """While the screens are on, each kind of inhibitor holds every stage
    back, until it is given back or its program ends; and then the times
    start again."""
    if not pathlib.Path("/reika-comp").exists():
        return "skipped: no reika-comp"
    baseline = environment()
    SESSION_SETTINGS.mkdir(parents=True, exist_ok=True)
    (SESSION_SETTINGS / "session.toml").write_text('[sleep]\nwhen-idle = "off"\n')
    user_bus = f"--address=unix:path={RUNTIME}/bus"
    try:
        with FakeLogind():
            process = start(idle_compositor())
            # No locker: the lock stage needs none here.
            idle = start_idle("1,5,30,60")
            # A game through SDL or Steam: it crashes.
            game, _ = holder("/org/freedesktop/ScreenSaver", "org.freedesktop.ScreenSaver")
            held("serving")
            game.kill()
            game.wait()
            released("inhibited")
            assert "1 inhibitor(s) ended with their program" in "\n".join(after(idle_lines(), "inhibited"))

            # A video player, on the other path; another program cannot
            # give it back.
            player, cookie = holder("/ScreenSaver", "org.freedesktop.ScreenSaver")
            held("Dim")
            run("busctl", user_bus, "call", "org.freedesktop.ScreenSaver", "/ScreenSaver",
                "org.freedesktop.ScreenSaver", "UnInhibit", "u", cookie)
            time.sleep(0.5)
            assert "no longer inhibited" not in after(idle_lines(), "inhibited")
            player.stdin.write("release\n")
            player.stdin.flush()
            assert player.stdout.readline().strip() == "released"
            released("inhibited")
            assert "an inhibitor was given back" in "\n".join(after(idle_lines(), "inhibited"))
            player.stdin.close()
            player.wait()

            # PowerManagement, as browsers use it.
            browser, _ = holder("/org/freedesktop/PowerManagement/Inhibit", "org.freedesktop.PowerManagement.Inhibit")
            held("Dim")
            has = run("busctl", user_bus, "call", "org.freedesktop.PowerManagement",
                      "/org/freedesktop/PowerManagement/Inhibit", "org.freedesktop.PowerManagement.Inhibit",
                      "HasInhibit").stdout
            assert has.strip() == "b true", has
            browser.stdin.close()
            browser.wait()
            released("inhibited")

            # logind's idle inhibitors: the battery applet's switch.
            (TMP / "logind-idle").write_text("")
            held("Dim")
            assert "logind's idle inhibitors: some" in idle_lines()
            (TMP / "logind-idle").unlink()
            released("inhibited")

            # Activity from a program starts the times again.
            run("busctl", user_bus, "call", "org.freedesktop.ScreenSaver", "/ScreenSaver",
                "org.freedesktop.ScreenSaver", "SimulateUserActivity")
            wait("the times again", lambda: "Restart" in after(idle_lines(), "Dim"))
            stop_idle(idle)
            command("logout", "--now")
            finish(process, baseline)
    finally:
        shutil.rmtree(SESSION_SETTINGS, ignore_errors=True)
        shutil.rmtree(TMP / "idle-config", ignore_errors=True)


def case_idle_sound_at_night():
    """An inhibitor while the screens are off (a chat's sound) does not turn
    them on: it only holds sleep back, and the lock still comes. A key
    turns them on, also meanwhile."""
    if not pathlib.Path("/reika-comp").exists():
        return "skipped: no reika-comp"
    baseline = environment()
    SESSION_SETTINGS.mkdir(parents=True, exist_ok=True)
    (SESSION_SETTINGS / "session.toml").write_text('[sleep]\nwhen-idle = "on"\n')
    script = TMP / "comp-script"
    script.write_text("wait 15000\nkey space\nwait 600000\n")

    def powers():
        return re.findall(r'output (?:power|woken) output="HEADLESS-1" on=(\w+)',
                          re.sub(r"\x1b\[[0-9;]*m", "", text("comp.log")))

    def sound():
        return holder("/org/freedesktop/ScreenSaver", "org.freedesktop.ScreenSaver")[0]

    def silence(process):
        process.stdin.close()
        process.wait()

    try:
        with FakeLogind():
            process = start(idle_compositor(f"--script {script}"))
            idle = start_idle("1,2,4,7")
            wait("the screens off", lambda: "ScreensOff" in effects())
            chat = sound()
            wait("the lock", lambda: "Lock" in effects())
            # Longer than sleep's time, and nothing more came.
            time.sleep(4)
            assert effects() == ["Dim", "ScreensOff", "Lock"], effects()
            assert powers() == ["false"], powers()
            # A key, while it still sounds.
            wait("the screens on", lambda: "Undim" in effects(), 15)
            assert sorted(effects()[3:]) == ["ScreensOn", "Undim"], effects()
            assert powers() == ["false", "true"], powers()
            silence(chat)
            wait("the times again", lambda: "Restart" in effects())

            # Off again; two short sounds, and sleep a whole time after.
            LOG.write_text("")
            wait("the screens off", lambda: "ScreensOff" in effects())
            for count in (1, 2):
                silence(sound())
                wait("sleep's time again", lambda: effects().count("RestartSleep") == count)
            last = time.monotonic()
            wait("sleep", lambda: "Suspend" in effects(), 15)
            assert time.monotonic() - last > 6, effects()
            assert "ScreensOn" not in effects()[:effects().index("Suspend")], effects()
            assert powers() == ["false", "true", "false"], powers()
            # After sleep they are on.
            wait("the screens on", lambda: "ScreensOn" in effects(), 20)
            stop_idle(idle)
            command("logout", "--now")
            finish(process, baseline)
    finally:
        shutil.rmtree(SESSION_SETTINGS, ignore_errors=True)
        shutil.rmtree(TMP / "idle-config", ignore_errors=True)
        script.unlink()


def settings(text):
    """Writes the user's session settings as an editor saves: a new file,
    renamed over the old one."""
    SESSION_SETTINGS.mkdir(parents=True, exist_ok=True)
    new = SESSION_SETTINGS / ".session.toml.new"
    new.write_text(text)
    new.rename(SESSION_SETTINGS / "session.toml")


def case_idle_settings():
    """The session's settings: the times by profile from the file, changes
    applied while it runs, a broken file that changes nothing, and the lid:
    logind's own, locked (not when docked), or nothing."""
    if not pathlib.Path("/reika-comp").exists():
        return "skipped: no reika-comp"
    power = TMP / "power"
    shutil.rmtree(power, ignore_errors=True)
    (power / "AC").mkdir(parents=True)
    (power / "AC/type").write_text("Mains\n")
    (power / "AC/online").write_text("1\n")
    more = {"REIKA_SESSION_POWER_SUPPLY": str(power)}
    baseline = environment()
    try:
        with FakeLogind() as logind:
            process = start(idle_compositor())
            settings('version = 1\n[idle.plugged]\ndim = 0\noff = 20\n[sleep]\nwhen-idle = "off"\n')
            idle = start_idle(**more)
            lines = idle_lines()
            assert "Plugged: dim 0, off 20, sleep 15 (minutes, 0 is never)" in lines, lines
            assert "timed sleep: Off" in lines and "closing the lid: Sleep" in lines, lines
            assert not [e for e in logind_events() if e[1].startswith("inhibit handle-lid-switch")]

            # The lid locks: logind's lid inhibitor is held.
            settings('version = 1\n[sleep]\nwhen-idle = "on"\n[lid]\nclosed = "lock"\n')
            wait("reloaded", lambda: "the settings changed" in idle_lines())
            wait("the lid", lambda: "closing the lid: Lock" in idle_lines())
            lines = after(idle_lines(), "the settings changed")
            assert "timed sleep: On" in lines and "Restart" in lines, lines
            assert "Plugged: dim 5, off 10, sleep 15 (minutes, 0 is never)" in lines, lines
            assert "inhibit handle-lid-switch block" in [e[1] for e in logind_events()]
            logind.close_lid()
            wait("locked", lambda: "the lid closed" in idle_lines())
            wait("locked", lambda: effects()[-1:] == ["Lock"])
            # Docked (an external monitor): logind's way, nothing.
            (TMP / "logind-docked").write_text("")
            logind.close_lid()
            wait("docked", lambda: "the lid closed, docked: nothing" in idle_lines())
            (TMP / "logind-docked").unlink()

            # A broken file changes nothing.
            settings("[lid\n")
            wait("kept", lambda: any(l.startswith("the settings stay as they were") for l in idle_lines()))
            assert "closing the lid: Lock" == [l for l in idle_lines() if l.startswith("closing the lid")][-1]

            # Nothing: the inhibitor stays, and the lid does nothing.
            settings('version = 1\n[lid]\nclosed = "nothing"\n')
            wait("nothing", lambda: "closing the lid: Nothing" in idle_lines())
            mark = len(idle_lines())
            logind.close_lid()
            wait("heard", lambda: [e for e in logind_events() if e[1] == "lid closed"][2:])
            time.sleep(0.5)
            assert "Lock" not in idle_lines()[mark:], idle_lines()[mark:]

            # Back to logind's: the inhibitor is given back.
            (SESSION_SETTINGS / "session.toml").unlink()
            wait("logind's", lambda: "closing the lid: Sleep" in after(idle_lines(), "closing the lid: Nothing"))
            wait("given back", lambda: "ended handle-lid-switch" in [e[1] for e in logind_events()])
            stop_idle(idle)
            command("logout", "--now")
            finish(process, baseline)
    finally:
        shutil.rmtree(SESSION_SETTINGS, ignore_errors=True)
        shutil.rmtree(power, ignore_errors=True)
        shutil.rmtree(TMP / "idle-config", ignore_errors=True)


def case_idle_s2idle():
    """On s2idle only, no timed sleep, and a notification once per login,
    also when the notifications come later (the shell starts after it).
    The times follow the power supply. The user's own swayidle settings
    run swayidle instead."""
    if not pathlib.Path("/reika-comp").exists():
        return "skipped: no reika-comp"
    sys_dir, power = TMP / "sys", TMP / "power"
    shutil.rmtree(power, ignore_errors=True)
    (sys_dir / "power").mkdir(parents=True, exist_ok=True)
    (sys_dir / "power/mem_sleep").write_text("[s2idle]\n")
    for name, files in (("AC", {"type": "Mains", "online": "1"}),
                        ("BAT0", {"type": "Battery", "status": "Discharging", "capacity": "80"})):
        (power / name).mkdir(parents=True)
        for file, value in files.items():
            (power / name / file).write_text(value + "\n")
    baseline = environment()
    notifications = None
    more = {"REIKA_SESSION_SYS": str(sys_dir), "REIKA_SESSION_POWER_SUPPLY": str(power)}
    # As at a login, where mako does not start beside the shell: nothing
    # shows notifications until the stand-in does.
    systemctl("mask", "--runtime", "mako.service")
    try:
        with FakeLogind():
            process = start(idle_compositor())
            idle = start_idle("1,2,30,3", **more)
            wait("no notifications yet", lambda: any("trying again for a while" in l for l in idle_lines()), 30)
            notifications = subprocess.Popen(["python3", "-I", "/sandbox/fake_service.py", "notifications"],
                                             env={**LOGIN, "DBUS_SESSION_BUS_ADDRESS": f"unix:path={RUNTIME}/bus"})
            wait("told", lambda: "Sleeping when idle is off" in text("notifications"), 25)
            time.sleep(4)
            assert "Suspend" not in effects() and "timed sleep: S2idleOnly" in idle_lines(), idle_lines()
            assert not [e for e in logind_events() if e[1] == "suspend"]
            # Sleep from elsewhere still locks first.
            assert "inhibit sleep delay" in [e[1] for e in logind_events()]
            # The profile.
            assert any(l.startswith("Plugged: ") for l in idle_lines()), idle_lines()
            (power / "AC/online").write_text("0\n")
            wait("on battery", lambda: "the profile changed to Battery" in idle_lines(), 15)
            assert "Restart" in after(idle_lines(), "the profile changed")
            stop_idle(idle)
            idle = start_idle("1,2,30,3", **more)
            time.sleep(1)
            stop_idle(idle)
            assert text("notifications").count("Sleeping when idle is off") == 1, "once per login"
            # The user's own settings.
            IDLE_OWN.mkdir(parents=True, exist_ok=True)
            (IDLE_OWN / "swayidle.conf").write_text("timeout 5 'true'\n")
            stubs = TMP / "idle-bin"
            stubs.mkdir(exist_ok=True)
            (stubs / "swayidle").write_text('#!/bin/sh\necho "$3" > /tmp/idle-paths\n')
            (stubs / "swayidle").chmod(0o755)
            env = {**LOGIN, "PATH": f"{stubs}:{LOGIN['PATH']}"}
            assert subprocess.run([SESSION, "idle"], env=env, timeout=10).returncode == 0
            assert text("idle-paths").strip() == str(IDLE_OWN / "swayidle.conf")
            command("logout", "--now")
            finish(process, baseline)
    finally:
        systemctl("unmask", "--runtime", "mako.service", check=False)
        if notifications:
            notifications.kill()
            notifications.wait()
        for path in (sys_dir, power, IDLE_OWN, SESSION_SETTINGS, TMP / "idle-bin", TMP / "idle-config"):
            shutil.rmtree(path, ignore_errors=True)


def reset(keep_environment=False):
    """Back to how it was at first, for the next case."""
    for name in NAMES.split():
        (TMP / name).unlink(missing_ok=True)
    shutil.rmtree(TMP / "empty", ignore_errors=True)
    for name in ("logins-fail", "logins-hang"):
        (TMP / name).unlink(missing_ok=True)
    (TMP / "logins").write_text("1 wayland user active\n")
    LOG.unlink(missing_ok=True)
    # What an earlier case made fail.
    systemctl("reset-failed")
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
        "[Service]\nType=dbus\nBusName=org.kde.kded6\n"
        # The other name is of a module that it does not load.
        "ExecStart=/usr/bin/python3 -I /sandbox/own_name.py +org.kde.StatusNotifierWatcher org.kde.kded6\n"
    )
    # A trap: D-Bus starts this if anything calls the name without an owner.
    # (Here, dbus-broker does not read the folder in ~/.local/share.)
    names = TMP / "dbus-services"
    names.mkdir()
    pathlib.Path("/etc/dbus-1").mkdir()
    pathlib.Path("/etc/dbus-1/session-local.conf").write_text(
        f"<busconfig><servicedir>{names}</servicedir></busconfig>"
    )
    # It takes the name for a moment. Without that, D-Bus would go on
    # waiting for it, and not start it again for a while.
    trap = TMP / "trap.sh"
    trap.write_text(
        "#!/bin/sh\ntouch /tmp/trap\n"
        "exec timeout 0.7 /usr/bin/python3 -I /sandbox/own_name.py org.freedesktop.secrets\n"
    )
    trap.chmod(0o755)
    (names / "org.freedesktop.secrets.service").write_text(
        f"[D-BUS Service]\nName=org.freedesktop.secrets\nExec={trap}\n"
    )
    log = open("/tmp/systemd.log", "w")
    subprocess.Popen(["/usr/lib/systemd/systemd", "--user", "--log-target=console"], stdout=log, stderr=log)
    wait("systemd", lambda: (RUNTIME / "systemd/private").exists())
    wait("the bus", lambda: (RUNTIME / "bus").exists())
    os.environ["DBUS_SESSION_BUS_ADDRESS"] = f"unix:path={RUNTIME}/bus"
    wait("dbus-broker", lambda: run("busctl", "--user", "status", check=False).returncode == 0)
    return journal


def end_everything():
    """After a failure, so that later cases do not fail because of it."""
    subprocess.run(["pkill", "-KILL", "-x", "reika-session"])
    time.sleep(0.5)
    wait("the cleanup service", lambda: not services(), 40)
    command("cleanup", check=False)
    systemctl("stop", "graphical-session.target", "xdg-desktop-portal.service", check=False)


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
            end_everything()
        print(f"{name}: {result} ({time.monotonic() - began:.1f} s)", flush=True)
    journal.close()
    if failed:
        sys.exit(f"FAILED: {' '.join(failed)}")
    print("All cases passed.")


main()
