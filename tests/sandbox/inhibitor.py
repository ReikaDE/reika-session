# SPDX-FileCopyrightText: 2026 ReikaDE contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""Holds an inhibitor on the user's bus, as a game or a video player does
(needs PyGObject): inhibitor.py PATH INTERFACE. Writes the cookie; gives it
back after a line "release", and then writes "released"."""

import sys

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib  # noqa: E402

path, interface = sys.argv[1:3]
name = "org.freedesktop.PowerManagement" if "PowerManagement" in interface else "org.freedesktop.ScreenSaver"
bus = Gio.bus_get_sync(Gio.BusType.SESSION)


def call(method, arguments, answer):
    return bus.call_sync(name, path, interface, method, arguments, GLib.VariantType(answer), 0, 5000, None)


(cookie,) = call("Inhibit", GLib.Variant("(ss)", ("Holder", "a test")), "(u)").unpack()
print(cookie, flush=True)
for line in sys.stdin:
    if line.strip() == "release":
        call("UnInhibit", GLib.Variant("(u)", (cookie,)), "()")
        print("released", flush=True)
