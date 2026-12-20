# SPDX-FileCopyrightText: 2026 ReikaDE contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""Stand-ins on the bus (needs PyGObject).

secrets         A Secret Service. Its wallet is open while /tmp/wallet-open
                exists. reika-session goes by the program's file, so the
                tests run this with a copy of Python named ksecretd, or
                gnome-keyring-daemon. /tmp/prompt-answer is what becomes of
                its prompt: unlock, early (before the call returns), cancel,
                lies (it says that it unlocked, and did not), end, or
                elsewhere (unlocked by another prompt, and this one never
                answers).
                Otherwise, it is never answered. It writes what is asked of
                it to /tmp/prompts.
silent          One that does not answer.
notifications   Writes notifications to /tmp/notifications.
chooser         A portal backend that writes the programs it is to offer
                for a link to /tmp/choices, and chooses none."""

import os
import sys
import time

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib  # noqa: E402

XML = """<node>
<interface name="org.freedesktop.Secret.Service">
  <method name="ReadAlias"><arg type="s" direction="in"/><arg type="o" direction="out"/></method>
  <method name="Unlock">
    <arg type="ao" direction="in"/><arg type="ao" direction="out"/><arg type="o" direction="out"/>
  </method>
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
<interface name="org.freedesktop.Secret.Prompt">
  <method name="Prompt"><arg type="s" direction="in"/></method>
  <method name="Dismiss"/>
  <signal name="Completed"><arg type="b"/><arg type="v"/></signal>
</interface>
<interface name="org.freedesktop.impl.portal.AppChooser">
  <method name="ChooseApplication">
    <arg type="o" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="in"/>
    <arg type="as" direction="in"/><arg type="a{sv}" direction="in"/>
    <arg type="u" direction="out"/><arg type="a{sv}" direction="out"/>
  </method>
</interface>
</node>"""
WALLET = "/org/freedesktop/secrets/collection/kdewallet"
PROMPT = "/org/freedesktop/secrets/prompt/1"
kind = sys.argv[1]


def prompt_done(dismissed):
    value = GLib.Variant("(bv)", (dismissed, GLib.Variant("s", "")))
    bus.emit_signal(None, PROMPT, "org.freedesktop.Secret.Prompt", "Completed", value)


def answer(how):
    if how in ("unlock", "early", "elsewhere"):
        open("/tmp/wallet-open", "w").close()
    if how == "elsewhere":
        return False
    if how == "end":
        os._exit(0)
    if how:
        prompt_done(how == "cancel")


def call(_connection, _sender, _path, _interface, method, arguments, invocation):
    if kind == "silent":
        time.sleep(60)
    if method == "ReadAlias":
        path = WALLET if not os.path.exists("/tmp/wallet-none") else "/"
        invocation.return_value(GLib.Variant("(o)", (path,)))
    elif method == "Unlock":
        invocation.return_value(GLib.Variant("(aoo)", ([], PROMPT)))
    elif method in ("Prompt", "Dismiss"):
        with open("/tmp/prompts", "a") as f:
            f.write(f"{method}\n")
        try:
            how = open("/tmp/prompt-answer").read() if method == "Prompt" else ""
        except FileNotFoundError:
            how = ""
        if how == "early":
            answer(how)
        else:
            GLib.timeout_add(200, answer, how)
        invocation.return_value(None)
    elif method == "Notify":
        _app, _replaces, _icon, title, body, *_ = arguments.unpack()
        with open("/tmp/notifications", "a") as f:
            f.write(f"{title}|{body}\n")
        invocation.return_value(GLib.Variant("(u)", (1,)))
    elif method == "ChooseApplication":
        with open("/tmp/choices.new", "w") as f:
            f.write("\n".join(arguments.unpack()[3]))
        os.rename("/tmp/choices.new", "/tmp/choices")
        invocation.return_value(GLib.Variant("(ua{sv})", (1, {})))
    else:
        invocation.return_value(None)


def get(_connection, _sender, _path, _interface, _name):
    return GLib.Variant("b", not os.path.exists("/tmp/wallet-open"))


info = Gio.DBusNodeInfo.new_for_xml(XML)
bus = Gio.bus_get_sync(Gio.BusType.SESSION)
if kind == "notifications":
    bus.register_object("/org/freedesktop/Notifications", info.interfaces[2], call, None, None)
    name = "org.freedesktop.Notifications"
elif kind == "chooser":
    bus.register_object("/org/freedesktop/portal/desktop", info.interfaces[4], call, None, None)
    name = "org.freedesktop.impl.portal.desktop.test"
else:
    bus.register_object("/org/freedesktop/secrets", info.interfaces[0], call, None, None)
    bus.register_object(WALLET, info.interfaces[1], None, get, None)
    bus.register_object(PROMPT, info.interfaces[3], call, None, None)
    name = "org.freedesktop.secrets"
Gio.bus_own_name_on_connection(bus, name, Gio.BusNameOwnerFlags.NONE, None, lambda *_: os._exit(1))
GLib.MainLoop().run()
