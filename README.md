# reika-session

Part of [Reika DE](https://github.com/ReikaDE), a Wayland desktop environment.

`reika-session` is what the login screen starts. It starts the compositor
(`reika-comp`), gives its environment to the user's systemd, and starts
`reika-session.target`. At the end, it stops all of that, and puts the
environment back. `reika-session --help` lists its commands.

**Not ready for daily use.** It has only been tested in virtual machines.

**Do not open a browser or Electron profile in Reika that you also use in
another desktop, such as KDE, not even once.** With another place for its
passwords, the program can lose its cookies and passwords for good. Use new
profiles. **Where you use KWallet, do not install GNOME Keyring:** it takes
KWallet's place, also in Plasma.

## How it works

- **Only one desktop for each user at a time.** The user's systemd has one
  environment, so Reika does not start beside another desktop of the same
  user, or if it cannot ask `loginctl`.
- **The language** comes from `~/.config/locale.conf` (`locale.conf(5)`,
  which Reika's settings write) when the file is there: its `LANG`,
  `LANGUAGE`, and `LC_*` win over the login's and systemd's, and the other
  locale variables are unset. Without it, the language is left as the
  login and systemd have it. Login shells read the file only when `LANG`
  is unset, and a login screen sets it, so the session reads the file
  itself, at login.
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
- **Restart and shut down from the power menu** (the launcher's or the
  bar's, or `reika-session logout --restart` and `--shutdown`) **log out
  first,** with the same wait. logind is asked only once the session has ended, and never after a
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
- **GSettings changed in Reika stay in Reika.** Programs get
  `DCONF_PROFILE=/usr/share/reika/dconf/profile`: changes go to
  `~/.config/dconf/reika`, and what is not changed there is read from the
  user's own `~/.config/dconf/user`, which other desktops use. The shell
  writes the theme there (`color-scheme`, and `gtk-theme` while it is
  Adwaita). A `DCONF_PROFILE` of the user's own wins.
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
   left out if it is not installed. After a crash, the first four are
   started again, up to three times in a minute. **If the shell crashes a
   fourth time,** Waybar and polkit-gnome start in its place (if
   installed), mako shows notifications, and a notification says where its
   log is: `journalctl --user -u reika-shell`. The compositor's keys keep
   working. The shell comes back at the next login.

| Unit | Program | Your own settings |
| --- | --- | --- |
| `reika-shell.service` | `reika-shell`: the panel, the launcher, the desktop, notifications, the power prompt, polkit's password prompts, and the theme for other toolkits | `~/.config/reika/shell/shell.toml` |
| `reika-waybar.service` | Waybar, a bar, only where the shell does not run: not installed, masked, or given up after crashes | `config.jsonc` and `style.css` in `~/.config/reika/waybar/` |
| `reika-idle.service` | `reika-session idle`: dims a laptop's screen, turns the screens off, locks a minute later (with the compositor's locker), and sleeps. Plugged in or without a battery: after 5, 10, 11, and 15 minutes; on battery: 2, 5, 6, and 10; at 10 % or less: 1, 2, 3, and 5. **No timed sleep on a computer with only `s2idle`** and no low-power idle (a notification says so once per login). It serves `org.freedesktop.ScreenSaver` and `org.freedesktop.PowerManagement.Inhibit`, so games and video players keep the screens on, and honors logind's idle inhibitors. It locks before every sleep. Closing the lid sleeps (logind's own), locks (not while docked), or does nothing | `~/.config/reika/session/session.toml`, applied when saved: the times per power supply, sleep when idle, and the lid (see `resources/session.toml`; the settings app's Power page writes it). The `timed-sleep` file of earlier versions moves into it. `~/.config/reika/idle/swayidle.conf` runs swayidle instead, for every power supply (see `/usr/share/reika/idle/swayidle.example.conf`) |
| `reika-polkit-agent.service` | polkit-gnome, only where the shell does not run (as for Waybar) | |
| `mako.service` | mako, notifications, only where the shell does not run (mako's own unit, which D-Bus starts for a notification; kept out of Plasma) | `~/.config/mako/config` |

To turn one off: `systemctl --user mask reika-idle.service`, for example.
To have Waybar, mako, and polkit-gnome instead of the shell:
`systemctl --user mask reika-shell.service`. The lock screen is the
shell's `reika-lock` (swaylock where the shell is not installed). If you have enabled Waybar's own `waybar.service`,
turn it off, or there are two bars.

`/usr/share/reika/comp/config.toml` has these keys, and your own settings
for the compositor win over them:

| Key | Does |
| --- | --- |
| Meta | The shell's launcher; fuzzel where the shell does not run |
| Meta+Enter | Alacritty |
| Meta+F | Fullscreen |
| Ctrl+Alt+Backspace | Log out (one of the compositor's own keys) |

**Programs that you start with keys, from the launcher, or from fuzzel end
when you log out,**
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

Reika is for Arch Linux and distributions based on it. It needs systemd,
and `dbus-broker` as the user's D-Bus (`dbus-broker-units`, the default on
Arch).

There are five packages. `reika-desktop` has no files: it brings in what a
working desktop needs (portals, PipeWire, Xwayland, polkit's prompt, the
bar, the launcher, locking, and a Secret Service), and names the rest as
optional. **No package changes anything in `/etc` or in your home folder,
or enables a login screen.**

**Building them:** `reika-theme`, `reika-fonts`, `reika-comp`, and
`reika-session` (which also makes `reika-desktop`), in this order, each in
the `packaging/arch` folder of its repository. Do the steps below that come
before the packages first. `REIKA_SRC` builds what is committed in a
checkout. Without it, they get the latest commit from GitHub:

```sh
REIKA_SRC=~/ReikaDE/reika-session makepkg -si
```

With Rust from rustup, add `-d`. Building needs several GB, so do not build
in a `/tmp` that is in memory. **Packages that you were given** are
installed together instead:

```sh
sudo pacman -U reika-*.pkg.tar.zst
```

### Only Reika

On a system without another desktop:

1. **Before the packages:** GNOME Keyring keeps passwords, and Alacritty
   is the terminal of Meta+Enter. Without GNOME Keyring first, pacman asks
   which password service to use.

   ```sh
   sudo pacman -S --needed gnome-keyring alacritty
   ```

2. The packages, as above.
3. **The keyring's password is your login's,** with three lines that you
   add yourself. At the end of the login screen's file in `/etc/pam.d`
   (`/etc/pam.d/greetd` for greetd):

   ```
   auth       optional   pam_gnome_keyring.so
   session    optional   pam_gnome_keyring.so auto_start
   ```

   At the end of `/etc/pam.d/passwd`, so that `passwd` changes both:

   ```
   password   optional   pam_gnome_keyring.so use_authtok
   ```

   **Without them,** every login asks for the keyring's password. Do not
   log in automatically: that leaves a prompt, or a keyring without a
   password that anyone who can read the disk can read.
4. **A login screen,** if you have none. Any that lists Wayland sessions
   works. For example, greetd with tuigreet:

   ```sh
   sudo pacman -S greetd greetd-tuigreet
   ```

   In `/etc/greetd/config.toml`, under `[default_session]`:

   ```toml
   command = "tuigreet --time --remember --remember-session --sessions /usr/share/wayland-sessions"
   ```

   Then `sudo systemctl enable greetd`, and restart.
5. Choose **Reika** in the login screen.

### Beside KDE

**Keep KWallet, and do not install GNOME Keyring:** it takes KWallet's
place, also in Plasma. `reika-desktop` takes KWallet as its Secret
Service. `kwallet-pam`, which Plasma has, opens the wallet at login.
Install the packages, log out, and choose **Reika** in the login screen.

- **mako is optional** (the shell has notifications). If it is installed,
  `reika-session` keeps it out of Plasma (`/usr/lib/systemd/user/mako.service.d/reika-not-in-plasma.conf`),
  as otherwise it can take Plasma's notifications. To use mako in Plasma
  as well, put an empty file of the same name in
  `~/.config/systemd/user/mako.service.d/`.
- **Do not open a browser or Electron profile in Reika that you also use in
  KDE.** See "Browsers, Electron programs, and the keyring", and its limits.
- **If a password prompt comes up when a browser starts, do not cancel
  it.** A browser that starts without its key can lose its cookies and
  passwords for good.

### Going back

Choose another session in the login screen. To remove Reika:

```sh
sudo pacman -Rns reika-desktop reika-session reika-comp reika-fonts reika-theme
```

Then take out the PAM lines that you added, and the login screen that you
enabled (`sudo systemctl disable greetd`, and enable the one from before).
`gnome-keyring` and `alacritty` stay installed until you remove
them, and GNOME Keyring's passwords stay in `~/.local/share/keyrings`.
Reika leaves nothing in your systemd. Its log (`~/.local/state/reika`)
and your own settings (`~/.config/reika`) stay until you delete them.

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
