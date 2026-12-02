// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `reika-session idle SWAYIDLE`, for `reika-idle.service`: runs swayidle
//! with the times of the power profile (`power`), and again with others
//! when the profile changes. The user's own
//! `~/.config/reika/idle/swayidle.conf` is used as it is, without profiles.
//!
//! `reika-session dim [--undo]`, which swayidle runs: dims the backlight,
//! or puts back what it was, unless the user changed it meanwhile.

use std::{
    fs, io,
    path::PathBuf,
    process::{Child, Command},
    time::{Duration, Instant},
};

use crate::{
    entries,
    files::{Files, log},
    power::{self, Profile},
    sys::{self, Process, Signals},
};

/// How often the profile is looked at.
const LOOK: Duration = Duration::from_secs(10);
/// How long swayidle may take to end.
const END: Duration = Duration::from_secs(3);

fn own_config() -> Option<PathBuf> {
    let home = || Some(PathBuf::from(std::env::var_os("HOME")?).join(".config"));
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let dir = config.filter(|d| d.is_absolute()).or_else(home)?;
    let file = dir.join("reika/idle/swayidle.conf");
    fs::File::open(&file).is_ok().then_some(file)
}

fn start(swayidle: &str, config: &std::path::Path) -> io::Result<Child> {
    Command::new(swayidle).arg("-w").arg("-C").arg(config).spawn()
}

/// Its status, the way that shells give it.
fn status(child: &mut Child) -> i32 {
    match child.wait() {
        Ok(status) => status.code().unwrap_or(1),
        Err(_) => 1,
    }
}

pub fn run(swayidle: &str) -> i32 {
    if let Some(own) = own_config() {
        log("idle: the user's own settings");
        let error =
            std::os::unix::process::CommandExt::exec(Command::new(swayidle).arg("-w").arg("-C").arg(own));
        log(&format!("idle: {swayidle}: {error}"));
        return 1;
    }
    match supervise(swayidle) {
        Ok(code) => code,
        Err(e) => {
            log(&format!("idle: {e}"));
            1
        }
    }
}

fn supervise(swayidle: &str) -> Result<i32, String> {
    let mut signals = Signals::catch().map_err(|e| format!("signals: {e}"))?;
    let files = Files::new()?;
    let config = files.dir().join("reika-idle.conf");
    let this = entries::this("idle")?;
    let dim = power::backlight().is_some();
    loop {
        let profile = power::profile();
        log(&format!("idle: {profile:?}"));
        let text = power::swayidle_config(profile, dim, &this);
        let new = config.with_extension("new");
        fs::write(&new, text)
            .and_then(|()| fs::rename(&new, &config))
            .map_err(|e| format!("writing swayidle's settings: {e}"))?;
        let mut child = start(swayidle, &config).map_err(|e| format!("{swayidle}: {e}"))?;
        let handle = Process::of(child.id()).and_then(|p| p.open());
        let Some(handle) = handle else {
            // It ended already.
            undim();
            return Ok(status(&mut child));
        };
        let mut next = Instant::now() + LOOK;
        let changed: Profile = loop {
            let left = next.saturating_duration_since(Instant::now());
            let mut poll = [
                sys::poll_fd(signals.fd(), libc::POLLIN),
                sys::poll_fd(handle.fd(), libc::POLLIN),
            ];
            sys::wait(&mut poll, Some(left)).map_err(|e| e.to_string())?;
            if signals.arrived() {
                handle.end(END);
                let _ = child.wait();
                undim();
                return Ok(0);
            }
            if poll[1].revents != 0 {
                undim();
                return Ok(status(&mut child));
            }
            if Instant::now() >= next {
                next = Instant::now() + LOOK;
                let now = power::profile();
                if now != profile {
                    break now;
                }
            }
        };
        log(&format!("idle: the profile changed to {changed:?}"));
        handle.end(END);
        let _ = child.wait();
        undim();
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
