# reika-session

Part of [Reika DE](https://github.com/ReikaDE), a Wayland desktop environment.

`reika-session` is what the login screen starts. It starts the compositor
(`reika-comp`), gives its environment to the user's systemd, and starts
`reika-session.target`. At the end, it stops all of that, and puts the
environment back. `reika-session --help` lists its commands.

**Not complete yet:** the target, the session file for the login screen, and
the packages do not exist yet.

## How it works

- **Only one desktop for each user at a time.** The user's systemd has one
  environment, so Reika does not start beside another desktop of the same
  user, or if it cannot ask `loginctl`.
- **Starting:** it waits up to 15 seconds for the compositor to be ready. If
  a step fails, everything is undone, and it ends with an error. It does not
  try again.
- **Logging out has two steps.** First, the compositor asks every window to
  close, and the session waits **without a time limit**, so that programs
  can ask about unsaved work. After 10 seconds, a notification names the
  open windows. Logging out again opens a menu (fuzzel): keep waiting,
  cancel, or log out anyway. `reika-session logout --cancel` and `--now` do
  the same without it. Then everything is ended, which cannot be canceled:
  units and programs get 10 seconds, and then the compositor gets 10.
- **Signals skip the first step,** as nobody may be there to answer. So
  **`systemctl poweroff` and the power button do not wait for programs.**
  Neither does a crash of the compositor, which ends the session.
- **After a crash of the session,** a small service puts everything back. If
  that fails, the next start does, or `reika-session cleanup`.
- **Values that another program changed meanwhile are left alone.** If
  another desktop has started, so are its units, portals, and variables.
- Only values that systemd accepts are passed on: UTF-8, without control
  characters other than tabs and line breaks. The log names the others.
- It expects `dbus-broker`, which uses systemd's environment. `dbus-daemon`
  has one of its own, which is not changed.

The log is `~/.local/state/reika/session.log` (the last session's is
`session.log.old`). It has names of variables, but no values, and no window
titles. `$XDG_RUNTIME_DIR/reika-session.json` has the values, for putting
them back, and only the user can read it.

`src/wire.rs` has the messages between the session and the compositor.
**`reika-comp` has the same file** (`src/session/wire.rs`): change both, and
the version in them.

## Building

Requires [`just`](https://github.com/casey/just), libdbus, and pkgconf.

```sh
just build
just test
just sandbox
```

`just sandbox` tests it with a private `systemd --user` and `dbus-broker`
(`tests/sandbox/run.sh`). It needs a user session with systemd, bubblewrap,
Python, and dbus-broker. The sandbox cannot reach your session's systemd and
D-Bus. It is started in a scope of its own, which is all that it asks of
them. The cases with a real compositor use `../reika-comp/target/debug`, and
are skipped without it.

See `CONTRIBUTING.md` for the rules every Reika repository follows.

## License

`GPL-3.0-or-later`, see `LICENSES/`.
