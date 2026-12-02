# reika-session

Part of [Reika DE](https://github.com/ReikaDE), a Wayland desktop environment.

`reika-session` is what the login screen starts. It starts the compositor
(`reika-comp`), gives its environment to the user's systemd, and starts
`reika-session.target`. At the end, it stops all of that, and puts the
environment back. `reika-session --help` lists its commands.

**Not ready for daily use.** It has not been run with a real login yet, and
portals and sleep are not set up.

**Do not open a browser or Electron profile in Reika that you also use in
another desktop, such as KDE, not even once.** With another place for its
passwords, the program can lose its cookies and passwords for good. Use new
profiles. **Where you use KWallet, do not install GNOME Keyring:** it takes
KWallet's place, also in Plasma.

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
- **Only the top process of each program is asked to end** (SIGTERM), and
  ends its own helpers. Chromium and Electron crash if their helpers end
  first, and move their main process out of Reika's scope. So it is also
  found there, but another desktop's programs are left alone. After 7 of
  the 10 seconds, systemd ends the rest.
- **Restart and shut down from the bar's power menu** (or `reika-session
  logout --restart` and `--shutdown`) **log out first,** with the same
  wait. logind is asked only once the session has ended, and never after a
  cancel or a signal; it respects other users' logins and inhibitors. If it
  refuses, the login screen comes back. Every choice of the menu (log out,
  suspend, restart, shut down) asks first.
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

## What it starts

`reika-session.target` starts these, in this order:

1. **KWallet's handoff and a check,** only with `kwallet-pam`. The login
   screen must give KWallet the password (`pam_kwallet5`). If the wallet is
   not open after that, or another program has its place, a notification
   says so. **It only warns,** changes nothing, and is over after 8 seconds
   (15 if something hangs). It never starts a password service.
2. `graphical-session.target`
3. **XDG autostart,** which also starts fcitx5, and these programs. Each is
   left out if it is not installed. After a crash, the first three are
   started again, up to three times in a minute. mako comes back with the
   next notification.

| Unit | Program | Your own settings |
| --- | --- | --- |
| `reika-waybar.service` | Waybar, the bar | `config.jsonc` and `style.css` in `~/.config/reika/waybar/` |
| `reika-idle.service` | swayidle, through `reika-session idle`: dims a laptop's screen, turns the screens off (wlopm), locks a minute later (swaylock), and suspends. Plugged in or without a battery: after 5, 10, 11, and 15 minutes; on battery: 2, 5, 6, and 10; at 10 % or less: 1, 2, 3, and 5 | `~/.config/reika/idle/swayidle.conf`, for every power supply (see `/usr/share/reika/idle/swayidle.example.conf`) |
| `reika-polkit-agent.service` | polkit-gnome | |
| `mako.service` | mako, notifications (mako's own unit) | `~/.config/mako/config` |

To turn one off: `systemctl --user mask reika-waybar.service`, for example.
If you have enabled Waybar's own `waybar.service`, turn one of them off, or
there are two bars.

`/usr/share/reika/comp/config.toml` has these keys, and your own settings
for the compositor win over them:

| Key | Does |
| --- | --- |
| Meta | fuzzel |
| Meta+Enter | Alacritty |
| Meta+F | Fullscreen |
| Ctrl+Alt+Backspace | Log out (one of the compositor's own keys) |

**Programs that you start with keys or from fuzzel end when you log out,**
also `tmux` and long jobs in a terminal. To keep one: `loginctl
enable-linger`, and start it with `systemd-run --user`. Keys that also work
while locked start their programs without this.

## Browsers, Electron programs, and the keyring

A browser that starts without its key makes a new one, and **can lose its
cookies and passwords for good.** So in Reika, menu entries and links of the
programs in `/usr/share/reika/keyring/programs` go through `reika-session
keyring`. It starts them only if GNOME Keyring is running and unlocked. A
locked one asks for its password, and if you cancel that, the program does
not start. A notification says why. It never starts a password service.

- Add programs in `~/.config/reika/keyring-programs`, in the same form.
  Changes to it, and newly installed programs, count from the next login.
- **Where KWallet is used, none of them start this way,** as it cannot be
  checked yet. Do not use a profile in both KDE and Reika.
- **Not checked:** your own menu entries (`~/.local/share/applications`,
  such as a browser's web apps; the session's log names those that start a
  listed program), autostart, terminals, programs that start one directly,
  programs that are not on the list, and other scripts that start one. The
  keyring can also be locked right after the check. **This lowers the risk
  and does not remove it.**

The portals' programs are in `reika-portals.conf`. GTK 3 programs, such as
the file picker, are dark if you prefer dark (`gsettings set
org.gnome.desktop.interface color-scheme prefer-dark`), from the next login.

## Installing

On Arch Linux, build the packages `reika-theme`, `reika-comp`, and
`reika-session`, in this order, each in the `packaging/arch` folder of its
repository. `REIKA_SRC` builds what is committed in a checkout. Without it,
they get the latest commit from GitHub:

```sh
REIKA_SRC=~/ReikaDE/reika-session makepkg -si
```

With Rust from rustup, add `-d`. Building needs several GB, so do not build
in a `/tmp` that is in memory. The packages change nothing in `/etc`, and
do not enable a login screen. Choose *Reika* in yours.

## Building

Requires [`just`](https://github.com/casey/just), libdbus, and pkgconf.

```sh
just build
just test
just sandbox
```

`just sandbox` tests it with a private `systemd --user` and `dbus-broker`
(`tests/sandbox/run.sh`). It needs a user session with systemd, bubblewrap,
Python with PyGObject, dbus-broker, `kwallet-pam`, and socat. The sandbox cannot reach your session's systemd and
D-Bus. It is started in a scope of its own, which is all that it asks of
them. The cases with a real compositor use `../reika-comp/target/debug`, and
are skipped without it.

See `CONTRIBUTING.md` for the rules every Reika repository follows.

## License

`GPL-3.0-or-later`, see `LICENSES/`.
