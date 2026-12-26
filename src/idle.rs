// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `reika-session idle`, for `reika-idle.service`: the idle policy. It
//! acts on the compositor's idle notifications (`policy`), with the times
//! of the power profile (`power`) from the session's settings
//! (`settings`), which it reloads when they change, and serves the
//! inhibitors that programs ask for on the session bus (`inhibit`). It
//! also does what the settings say when the lid closes. With the user's own
//! `~/.config/reika/idle/swayidle.conf`, it runs swayidle with that
//! instead, and none of this.
//!
//! `reika-session dim [--undo]`: dims the backlight, or puts back what it
//! was, unless the user changed it meanwhile. For the user's own swayidle.

use std::{
    fs,
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use crate::{
    bus::Bus,
    control,
    files::{Files, log},
    inhibit::Service,
    logind::{Logind, Sleep},
    policy::{Effect, Policy, Stage},
    power::{self, Profile, TimedSleep},
    settings::{LidClosed, Settings},
    sys::{self, Signals},
    wayland::Wayland,
};

/// How often the profile, and logind's idle inhibitors, are looked at.
const LOOK: Duration = Duration::from_secs(10);
/// How long a lock before sleep may take: logind waits 5 s at most.
const LOCK_BEFORE_SLEEP: Duration = Duration::from_secs(4);
const LOCK: Duration = Duration::from_secs(15);
/// The notification about sleep on `s2idle`, once per login.
const TOLD: &str = "reika-idle-sleep-told";
/// How many times it is tried, one each [`LOOK`]: the shell, which shows
/// notifications, may start after this.
const TELL_TRIES: u32 = 30;

fn own_config() -> Option<PathBuf> {
    let home = || Some(PathBuf::from(std::env::var_os("HOME")?).join(".config"));
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let dir = config.filter(|d| d.is_absolute()).or_else(home)?;
    let file = dir.join("reika/idle/swayidle.conf");
    fs::File::open(&file).is_ok().then_some(file)
}

pub fn run(swayidle: Option<&str>) -> i32 {
    crate::files::open_log(false);
    if let Some(own) = own_config() {
        log("idle: the user's own settings, with swayidle");
        let swayidle = swayidle.unwrap_or("swayidle");
        let error =
            std::os::unix::process::CommandExt::exec(Command::new(swayidle).arg("-w").arg("-C").arg(own));
        log(&format!("idle: {swayidle}: {error}"));
        return 1;
    }
    match Idle::start().and_then(|mut idle| idle.run()) {
        Ok(()) => 0,
        Err(e) => {
            log(&format!("idle: {e}"));
            1
        }
    }
}

struct Idle {
    signals: Signals,
    files: Files,
    wayland: Wayland,
    service: Service,
    /// Without it, nothing is locked before sleep, and logind's idle
    /// inhibitors do not count.
    logind: Option<Logind>,
    logind_blocks: bool,
    policy: Policy,
    profile: Profile,
    settings: Settings,
    /// Changes to the settings' files; without it, they apply at the next start.
    watcher: Option<reika_config::Watcher>,
    sleep: TimedSleep,
    /// Tries left to send the notification about sleep on `s2idle`.
    untold: u32,
}

impl Idle {
    fn start() -> Result<Idle, String> {
        let signals = Signals::catch().map_err(|e| format!("signals: {e}"))?;
        let files = Files::new()?;
        let wayland = Wayland::connect()?;
        let service = Service::start(files.dir())?;
        let logind = match Logind::connect() {
            Ok(logind) => Some(logind),
            Err(e) => {
                log(&format!("idle: no lock before sleep: {e}"));
                None
            }
        };
        if let (Some(old), Some(user)) = (power::old_timed_sleep_file(), crate::settings::user_file()) {
            crate::settings::move_timed_sleep(&old, &user);
        }
        let layers = Settings::layers();
        let settings = Settings::load(&layers).unwrap_or_else(|e| {
            log(&format!("idle: the settings' defaults: {e}"));
            Settings::builtin()
        });
        let watcher = reika_config::Watcher::new(&layers)
            .inspect_err(|e| log(&format!("idle: settings are not watched: {e}")))
            .ok();
        let sleep = power::timed_sleep(settings.when_idle());
        log(&format!("idle: timed sleep: {sleep:?}"));
        let mut idle = Idle {
            signals,
            files,
            wayland,
            service,
            logind,
            logind_blocks: false,
            policy: Policy::new(sleep == TimedSleep::On),
            profile: power::profile(),
            settings,
            watcher,
            sleep,
            untold: if sleep == TimedSleep::S2idleOnly {
                TELL_TRIES
            } else {
                0
            },
        };
        idle.hold_lid();
        idle.tell_about_sleep();
        if let Some(logind) = &mut idle.logind
            && let Err(e) = logind.take_delay()
        {
            log(&format!("idle: no lock before sleep: {e}"));
        }
        idle.look_at_logind();
        idle.watch();
        Ok(idle)
    }

    fn watch(&mut self) {
        let times = self.settings.times(self.profile);
        log(&format!(
            "idle: {:?}: dim {}, off {}, sleep {} (minutes, 0 is never)",
            self.profile, times.dim, times.off, times.sleep
        ));
        self.wayland.watch(&power::stages(times));
    }

    /// logind's lid inhibitor, unless the lid is logind's.
    fn hold_lid(&mut self) {
        let lid = self.settings.lid_closed();
        let Some(logind) = &mut self.logind else {
            return;
        };
        match logind.hold_lid(lid != LidClosed::Sleep) {
            Ok(()) => log(&format!("idle: closing the lid: {lid:?}")),
            Err(e) => log(&format!("idle: closing the lid is logind's: {e}")),
        }
    }

    /// Reads the settings again after a change; what differs applies now.
    fn reload(&mut self) -> Vec<Effect> {
        let settings = match Settings::load(&Settings::layers()) {
            Ok(settings) => settings,
            Err(e) => {
                log(&format!("idle: the settings stay as they were: {e}"));
                return vec![];
            }
        };
        if settings == self.settings {
            return vec![];
        }
        log("idle: the settings changed");
        let lid = settings.lid_closed() != self.settings.lid_closed();
        self.settings = settings;
        if lid {
            self.hold_lid();
        }
        let sleep = power::timed_sleep(self.settings.when_idle());
        if sleep != self.sleep {
            log(&format!("idle: timed sleep: {sleep:?}"));
            self.sleep = sleep;
            self.policy.set_sleeps(sleep == TimedSleep::On);
        }
        self.policy.restart()
    }

    /// The lid closed: locks, if that is the setting and the computer is
    /// not docked.
    fn lid_closed(&self) -> Vec<Effect> {
        if self.settings.lid_closed() != LidClosed::Lock {
            return vec![];
        }
        if let Some(logind) = &self.logind
            && logind.docked().unwrap_or(false)
        {
            log("idle: the lid closed, docked: nothing");
            return vec![];
        }
        log("idle: the lid closed");
        vec![Effect::Lock]
    }

    fn run(&mut self) -> Result<(), String> {
        let mut next = Instant::now() + LOOK;
        loop {
            self.wayland.flush()?;
            let guard = self.wayland.prepare()?;
            let logind = self.logind.as_ref().map_or(-1, Logind::fd);
            let settings = self.watcher.as_ref().map_or(-1, |w| {
                use std::os::fd::AsFd;
                w.as_fd().as_raw_fd()
            });
            let mut poll = [
                sys::poll_fd(self.signals.fd(), libc::POLLIN),
                sys::poll_fd(Wayland::fd(&guard), libc::POLLIN),
                sys::poll_fd(self.service.fd(), libc::POLLIN),
                sys::poll_fd(logind, libc::POLLIN),
                sys::poll_fd(settings, libc::POLLIN),
            ];
            let left = next.saturating_duration_since(Instant::now());
            sys::wait(&mut poll, Some(left)).map_err(|e| e.to_string())?;
            if self.signals.arrived() {
                let undo = self.policy_undo();
                self.apply(undo);
                return Ok(());
            }
            if poll[1].revents != 0 {
                Wayland::read(guard)?;
            } else {
                drop(guard);
            }

            let mut effects = Vec::new();
            if poll[4].revents != 0 && self.watcher.as_mut().is_some_and(|w| w.changed()) {
                effects.extend(self.reload());
            }
            let idle = self.wayland.dispatch_pending()?;
            if idle.iter().any(|(_, idle)| *idle) {
                // An idle lock may be newer than the last look.
                self.look_at_logind();
            }
            effects.extend(self.inhibited());
            for (stage, now_idle) in idle {
                let more = if now_idle {
                    self.policy.idled(stage)
                } else {
                    self.policy.resumed(stage)
                };
                effects.extend(more);
            }

            let changes = self.service.handle()?;
            if changes.activity {
                effects.extend(self.policy.restart());
            }
            if changes.lock {
                effects.push(Effect::Lock);
            }
            effects.extend(self.inhibited());

            let sleep = match &mut self.logind {
                Some(logind) => logind.handle().unwrap_or_else(|e| {
                    log(&format!("idle: {e}"));
                    self.logind = None;
                    Vec::new()
                }),
                None => Vec::new(),
            };
            for sleep in sleep {
                let more = match sleep {
                    Sleep::Before => self.policy.before_sleep(),
                    Sleep::After => self.policy.after_sleep(),
                    Sleep::Lock => {
                        log("idle: logind asks to lock");
                        vec![Effect::Lock]
                    }
                    Sleep::LidClosed => self.lid_closed(),
                };
                // Each in its order: the lock before sleep goes on.
                self.apply(std::mem::take(&mut effects));
                self.apply(more);
            }

            if Instant::now() >= next {
                next = Instant::now() + LOOK;
                self.tell_about_sleep();
                self.look_at_logind();
                effects.extend(self.inhibited());
                let profile = power::profile();
                if profile != self.profile {
                    self.profile = profile;
                    log(&format!("idle: the profile changed to {profile:?}"));
                    effects.extend(self.policy.restart());
                }
            }
            self.apply(effects);
        }
    }

    fn look_at_logind(&mut self) {
        let Some(logind) = &self.logind else { return };
        match logind.idle_blocked() {
            Ok(blocks) => {
                if blocks != self.logind_blocks {
                    log(&format!(
                        "idle: logind's idle inhibitors: {}",
                        if blocks { "some" } else { "none" }
                    ));
                }
                self.logind_blocks = blocks;
            }
            Err(e) => log(&format!("idle: {e}")),
        }
    }

    fn inhibited(&mut self) -> Vec<Effect> {
        let programs = self.service.inhibitors.count() > 0;
        let now = programs || self.logind_blocks;
        if now != self.policy.inhibited() {
            let by = if programs {
                self.service.inhibitors.programs()
            } else {
                "logind".into()
            };
            log(&if now {
                format!("idle: inhibited ({by})")
            } else {
                "idle: no longer inhibited".into()
            });
        }
        self.policy.set_inhibited(now)
    }

    fn policy_undo(&mut self) -> Vec<Effect> {
        let mut effects = self.policy.restart();
        effects.retain(|e| *e != Effect::Restart);
        effects
    }

    fn apply(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            log(&format!("idle: {effect:?}"));
            match effect {
                Effect::Dim => {
                    if let Err(e) = dim() {
                        log(&format!("idle: {e}"));
                    }
                }
                Effect::Undim => undim(),
                Effect::ScreensOff => self.wayland.screens(false),
                Effect::ScreensOn => self.wayland.screens(true),
                Effect::Lock => {
                    let socket = self.files.socket();
                    // Not waited for: the inhibitors are answered meanwhile.
                    std::thread::spawn(move || lock(&socket, LOCK));
                }
                Effect::LockAndWait => lock(&self.files.socket(), LOCK_BEFORE_SLEEP),
                Effect::Suspend => {
                    if let Some(logind) = &self.logind
                        && let Err(e) = logind.suspend()
                    {
                        log(&format!("idle: no sleep: {e}"));
                    }
                }
                Effect::ReleaseSleep => {
                    if let Some(logind) = &mut self.logind {
                        logind.release_delay();
                    }
                }
                Effect::TakeSleep => {
                    if let Some(logind) = &mut self.logind
                        && let Err(e) = logind.take_delay()
                    {
                        log(&format!("idle: no lock before the next sleep: {e}"));
                    }
                }
                Effect::Restart => self.watch(),
                Effect::RestartSleep => {
                    let stages = power::stages(self.settings.times(self.profile));
                    let sleep = stages.into_iter().find(|(stage, _)| *stage == Stage::Sleep);
                    if let Some((stage, time)) = sleep {
                        self.wayland.watch_again(stage, time);
                    }
                }
            }
        }
        if let Err(e) = self.wayland.flush() {
            log(&format!("idle: {e}"));
        }
    }

    /// Once per login: why the computer does not sleep by itself.
    fn tell_about_sleep(&mut self) {
        if self.untold == 0 {
            return;
        }
        let told = self.files.dir().join(TOLD);
        if told.exists() {
            self.untold = 0;
            return;
        }
        let text = "This computer only has s2idle sleep, without low-power idle, \
             so sleeping may save little power and has broken programs before. \
             Screens still turn off and lock. To sleep when idle anyway, \
             turn on \"Sleep when idle\" in Power settings.";
        let sent =
            Bus::connect(self.files.dir()).and_then(|bus| bus.inform("Sleeping when idle is off", text));
        match sent {
            Ok(()) => {
                let _ = fs::write(&told, "");
                self.untold = 0;
                log("idle: told that sleeping when idle is off");
            }
            Err(e) => {
                let first = self.untold == TELL_TRIES;
                self.untold -= 1;
                if first {
                    log(&format!("idle: {e}; trying again for a while"));
                } else if self.untold == 0 {
                    log(&format!("idle: {e}; not told that sleeping when idle is off"));
                }
            }
        }
    }
}

/// Asks the session to lock, and waits for the answer.
fn lock(socket: &Path, time: Duration) {
    match control::send_within(socket, "lock", time) {
        Ok(answer) if answer == "locked" => log("idle: locked"),
        Ok(answer) => log(&format!("idle: not locked: {answer}")),
        Err(e) => log(&format!("idle: not locked: {e}")),
    }
}

/// The brightness before dimming, and after: `NAME BEFORE AFTER`.
fn dim_file() -> Result<PathBuf, String> {
    Ok(Files::new()?.dir().join("reika-dim"))
}

fn session() -> Result<String, String> {
    let state = Files::new()?.load()?;
    state
        .and_then(|s| s.login)
        .ok_or_else(|| "no Reika session".into())
}

/// `reika-session dim`: dims the backlight, once.
pub fn dim() -> Result<(), String> {
    let file = dim_file()?;
    let Some(name) = power::backlight() else {
        return Ok(());
    };
    if file.exists() {
        return Ok(());
    }
    let Some(before) = power::brightness(&name) else {
        return Ok(());
    };
    let Some(after) = power::dimmed(before) else {
        return Ok(());
    };
    fs::write(&file, format!("{name} {before} {after}\n")).map_err(|e| format!("{}: {e}", file.display()))?;
    power::set_brightness(&session()?, &name, after)
}

/// `reika-session dim --undo`.
pub fn undim_now() -> Result<(), String> {
    let file = dim_file()?;
    let Ok(text) = fs::read_to_string(&file) else {
        return Ok(());
    };
    let _ = fs::remove_file(&file);
    let words: Vec<&str> = text.split_whitespace().collect();
    let [name, before, after] = words.as_slice() else {
        return Ok(());
    };
    let (Ok(before), Ok(after)) = (before.parse::<u64>(), after.parse::<u64>()) else {
        return Ok(());
    };
    // The user changed it meanwhile: that stays.
    if power::brightness(name) != Some(after) {
        return Ok(());
    }
    power::set_brightness(&session()?, name, before)
}

fn undim() {
    if let Err(e) = undim_now() {
        log(&format!("idle: {e}"));
    }
}
