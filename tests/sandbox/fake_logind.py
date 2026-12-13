# SPDX-FileCopyrightText: 2026 ReikaDE contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""A stand-in for logind's manager, on the bus in DBUS_SESSION_BUS_ADDRESS
(a private bus that stands in for the system bus; needs PyGObject).

Inhibit          Gives the write end of a pipe, and keeps the read end: an
                 inhibitor ends when its holder closes it.
Suspend          Emits PrepareForSleep(true), waits until every delay is
                 given back (5 s at most, as logind), then emits
                 PrepareForSleep(false).
BlockInhibited   "idle" while /tmp/logind-idle exists.
Docked           True while /tmp/logind-docked exists.
LockSession      Emits Lock on the session (`loginctl lock-session`).
user/self        Display: session 1, the one LockSession locks.
UPower           Owns org.freedesktop.UPower too. org.reika.Sandbox.CloseLid
                 (on the manager's path) emits UPower's PropertiesChanged
                 with LidIsClosed true.

Each step goes to /tmp/logind-events, after the time (as in the session's
log): suspend, released or timeout, woke; inhibit WHAT MODE; and, for a
block inhibitor, ended WHAT when its holder gives it back."""

import fcntl
import os
import time

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib  # noqa: E402

PATH = "/org/freedesktop/login1"
MANAGER = "org.freedesktop.login1.Manager"
SESSION_PATH = "/org/freedesktop/login1/session/_31"
XML = f"""<node>
<interface name="{MANAGER}">
  <method name="Inhibit">
    <arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/>
    <arg type="s" direction="in"/><arg type="h" direction="out"/>
  </method>
  <method name="Suspend"><arg type="b" direction="in"/></method>
  <method name="LockSession"><arg type="s" direction="in"/></method>
  <signal name="PrepareForSleep"><arg type="b"/></signal>
  <property name="BlockInhibited" type="s" access="read"/>
  <property name="Docked" type="b" access="read"/>
</interface>
<interface name="org.reika.Sandbox">
  <method name="CloseLid"/>
</interface>
</node>"""
USER_XML = """<node>
<interface name="org.freedesktop.login1.User">
  <property name="Display" type="(so)" access="read"/>
</interface>
</node>"""
LIMIT = 5.0
delays = []
blocks = []


def event(text):
    with open("/tmp/logind-events", "a") as f:
        f.write(f"{time.time():.3f} {text}\n")


def given_back(fd):
    try:
        return os.read(fd, 1) == b""
    except BlockingIOError:
        return False


def sleep(value):
    bus.emit_signal(None, PATH, MANAGER, "PrepareForSleep", GLib.Variant("(b)", (value,)))


def wait_for_delays(since):
    waiting = [fd for fd in delays if not given_back(fd)]
    for fd in delays:
        if fd not in waiting:
            os.close(fd)
    delays[:] = waiting
    if waiting and time.monotonic() - since < LIMIT:
        return True
    event("timeout" if waiting else "released")
    GLib.timeout_add(300, woke)
    return False


def watch_blocks():
    for what, fd in list(blocks):
        if given_back(fd):
            os.close(fd)
            blocks.remove((what, fd))
            event(f"ended {what}")
    return True


def woke():
    event("woke")
    sleep(False)
    return False


def call(_connection, _sender, _path, _interface, method, arguments, invocation):
    if method == "Inhibit":
        what, _who, _why, mode = arguments.unpack()
        event(f"inhibit {what} {mode}")
        read, write = os.pipe()
        fcntl.fcntl(read, fcntl.F_SETFL, os.O_NONBLOCK)
        if mode == "delay":
            delays.append(read)
        else:
            blocks.append((what, read))
        fds = Gio.UnixFDList.new()
        index = fds.append(write)
        os.close(write)
        invocation.return_value_with_unix_fd_list(GLib.Variant("(h)", (index,)), fds)
    elif method == "LockSession":
        event("lock-session")
        invocation.return_value(None)
        bus.emit_signal(None, SESSION_PATH, "org.freedesktop.login1.Session", "Lock", None)
    elif method == "CloseLid":
        event("lid closed")
        invocation.return_value(None)
        changed = GLib.Variant("(sa{sv}as)", ("org.freedesktop.UPower", {"LidIsClosed": GLib.Variant("b", True)}, []))
        bus.emit_signal(None, "/org/freedesktop/UPower", "org.freedesktop.DBus.Properties", "PropertiesChanged", changed)
    elif method == "Suspend":
        event("suspend")
        invocation.return_value(None)
        sleep(True)
        since = time.monotonic()
        GLib.timeout_add(20, wait_for_delays, since)


def get(_connection, _sender, _path, _interface, name):
    if name == "Docked":
        return GLib.Variant("b", os.path.exists("/tmp/logind-docked"))
    return GLib.Variant("s", "sleep:idle" if os.path.exists("/tmp/logind-idle") else "")


info = Gio.DBusNodeInfo.new_for_xml(XML)
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
bus.register_object(PATH, info.interfaces[0], call, get, None)
bus.register_object(PATH, info.interfaces[1], call, None, None)
GLib.timeout_add(100, watch_blocks)
user = Gio.DBusNodeInfo.new_for_xml(USER_XML)
bus.register_object("/org/freedesktop/login1/user/self", user.interfaces[0], None,
                    lambda *_: GLib.Variant("(so)", ("1", SESSION_PATH)), None)
Gio.bus_own_name_on_connection(bus, "org.freedesktop.UPower", Gio.BusNameOwnerFlags.NONE, None, lambda *_: os._exit(1))
Gio.bus_own_name_on_connection(bus, "org.freedesktop.login1", Gio.BusNameOwnerFlags.NONE, None, lambda *_: os._exit(1))
GLib.MainLoop().run()
