# SPDX-FileCopyrightText: 2026 ReikaDE contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""Owns names on the bus, until it is ended; for a name with a + before it,
it queues, as kded6 does. It never answers a call. It speaks just enough
D-Bus for that, as Python has no library for it."""

import os
import socket
import struct
import sys
import time

bus = socket.socket(socket.AF_UNIX)
bus.connect(f"{os.environ['XDG_RUNTIME_DIR']}/bus")
user = str(os.getuid()).encode().hex()
bus.send(b"\0AUTH EXTERNAL " + user.encode() + b"\r\n")
assert bus.recv(100).startswith(b"OK")
bus.send(b"BEGIN\r\n")


def pad(data, to):
    return data + b"\0" * (-len(data) % to)


def text(value):
    return struct.pack("<I", len(value)) + value.encode() + b"\0"


def call(serial, member, signature="", body=b""):
    fields = b""
    parts = [(1, "o", "/org/freedesktop/DBus"), (2, "s", "org.freedesktop.DBus")]
    parts += [(3, "s", member), (6, "s", "org.freedesktop.DBus")]
    for code, kind, value in parts:
        fields = pad(fields, 8) + bytes([code, 1]) + kind.encode() + b"\0" + text(value)
    if signature:
        fields = pad(fields, 8) + bytes([8, 1]) + b"g\0"
        fields += bytes([len(signature)]) + signature.encode() + b"\0"
    head = b"l\x01\x00\x01" + struct.pack("<III", len(body), serial, len(fields))
    bus.send(pad(head + fields, 8) + body)


call(1, "Hello")
for serial, name in enumerate(sys.argv[1:], 2):
    flags = 0 if name.startswith("+") else 4
    call(serial, "RequestName", "su", pad(text(name.removeprefix("+")), 4) + struct.pack("<I", flags))
while bus.recv(4096):
    pass
time.sleep(60)
