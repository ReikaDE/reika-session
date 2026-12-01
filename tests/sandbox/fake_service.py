# SPDX-FileCopyrightText: 2026 ReikaDE contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""Stand-ins on the bus (needs PyGObject).

secrets         A Secret Service. Its wallet is open while /tmp/wallet-open
                exists. reika-session goes by the program's file, so the
                tests run this with a copy of Python named ksecretd.
silent          One that does not answer.
notifications   Writes notifications to /tmp/notifications."""

import os
import sys
import time

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib  # noqa: E402

XML = """<node>
<interface name="org.freedesktop.Secret.Service">
  <method name="ReadAlias"><arg type="s" direction="in"/><arg type="o" direction="out"/></method>
</interface>
<interface name="org.freedesktop.Secret.Collection">
  <property name="Locked" type="b" access="read"/>
</interface>
<interface name="org.freedesktop.Notifications">
  <method name="Notify">
    <arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="in"/>
    <arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="as" direction="in"/>
    <arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="out"/>
  </method>
  <method name="CloseNotification"><arg type="u" direction="in"/></method>
</interface>
</node>"""
WALLET = "/org/freedesktop/secrets/collection/kdewallet"
kind = sys.argv[1]


def call(_connection, _sender, _path, _interface, method, arguments, invocation):
    if kind == "silent":
        time.sleep(60)
    if method == "ReadAlias":
        path = WALLET if not os.path.exists("/tmp/wallet-none") else "/"
        invocation.return_value(GLib.Variant("(o)", (path,)))
    elif method == "Notify":
        _app, _replaces, _icon, title, body, *_ = arguments.unpack()
        with open("/tmp/notifications", "a") as f:
            f.write(f"{title}|{body}\n")
        invocation.return_value(GLib.Variant("(u)", (1,)))
    else:
        invocation.return_value(None)


def get(_connection, _sender, _path, _interface, _name):
    return GLib.Variant("b", not os.path.exists("/tmp/wallet-open"))


info = Gio.DBusNodeInfo.new_for_xml(XML)
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
if kind == "notifications":
    bus.register_object("/org/freedesktop/Notifications", info.interfaces[2], call, None, None)
    name = "org.freedesktop.Notifications"
else:
    bus.register_object("/org/freedesktop/secrets", info.interfaces[0], call, None, None)
    bus.register_object(WALLET, info.interfaces[1], None, get, None)
    name = "org.freedesktop.secrets"
Gio.bus_own_name_on_connection(bus, name, Gio.BusNameOwnerFlags.NONE, None, lambda *_: os._exit(1))
GLib.MainLoop().run()
