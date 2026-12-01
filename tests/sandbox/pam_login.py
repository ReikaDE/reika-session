# SPDX-FileCopyrightText: 2026 ReikaDE contributors
# SPDX-License-Identifier: GPL-3.0-or-later
"""Starts the real ksecretd as pam_kwallet5 does, with a made-up hash. It
waits for the handoff at PAM_KWALLET5_LOGIN, and owns no name before that.
Prints its process number."""

import os
import socket
import subprocess

path = os.environ["PAM_KWALLET5_LOGIN"]
listener = socket.socket(socket.AF_UNIX)
listener.bind(path)
listener.listen(1)
reader, writer = os.pipe()
os.write(writer, b"K" * 56)
os.close(writer)
# Without its own PAM_KWALLET5_LOGIN, it does not wait.
names = ("HOME", "XDG_RUNTIME_DIR", "PATH", "PAM_KWALLET5_LOGIN")
process = subprocess.Popen(
    ["/usr/bin/ksecretd", "--pam-login", str(reader), str(listener.fileno())],
    pass_fds=(reader, listener.fileno()),
    env={name: os.environ[name] for name in names},
    stdout=subprocess.DEVNULL,
    stderr=subprocess.DEVNULL,
)
print(process.pid)
