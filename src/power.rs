// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Power: which idle times apply (from the kernel's power supplies), and
//! dimming the screen (a backlight, through logind).
//!
//! The times are KDE's defaults, as the owner chose (2026-12-02). The
//! screen is locked a minute after it is turned off, and before sleep.
//!
//! | | Dim | Off | Lock | Sleep |
//! | --- | --- | --- | --- | --- |
//! | Plugged in, or no battery | 5 min | 10 min | 11 min | 15 min |
//! | On battery | 2 min | 5 min | 6 min | 10 min |
//! | Battery at 10 % or less | 1 min | 2 min | 3 min | 5 min |
//!
//! **What cannot be read counts as plugged in,** which has the longest
//! times. Only a backlight that the kernel has is dimmed, such as a
//! laptop's panel; other monitors are not dimmed yet.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

const SUPPLIES: &str = "/sys/class/power_supply";
const BACKLIGHTS: &str = "/sys/class/backlight";
/// At or below this, on battery, the battery is low (KDE's default).
const LOW: u32 = 10;
/// What dimming leaves of the brightness, in percent.
const DIM: u64 = 30;
const CALL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Plugged,
    Battery,
    Low,
}

/// The times in seconds: dim, off, sleep. Locking is a minute after off.
pub fn times(profile: Profile) -> [u32; 3] {
    match profile {
        Profile::Plugged => [300, 600, 900],
        Profile::Battery => [120, 300, 600],
        Profile::Low => [60, 120, 300],
    }
}

fn read(path: &Path) -> Option<String> {
    Some(fs::read_to_string(path).ok()?.trim().to_owned())
}

fn supplies_dir() -> PathBuf {
    // For the sandbox's tests, and only in debug builds.
    if cfg!(debug_assertions)
        && let Some(test) = std::env::var_os("REIKA_SESSION_POWER_SUPPLY")
    {
        return test.into();
    }
    SUPPLIES.into()
}

/// The profile, from the power supplies in `dir`.
pub fn profile_in(dir: &Path) -> Profile {
    let Ok(supplies) = fs::read_dir(dir) else {
        return Profile::Plugged;
    };
    let (mut batteries, mut online) = (Vec::new(), false);
    for supply in supplies.flatten() {
        let path = supply.path();
        match read(&path.join("type")).as_deref() {
            // A mouse's or a phone's battery says "Device".
            Some("Battery") if read(&path.join("scope")).as_deref() != Some("Device") => {
                batteries.push(path);
            }
            Some("Battery") | None => {}
            Some(_) => online |= read(&path.join("online")).as_deref() == Some("1"),
        }
    }
    let discharging = batteries
        .iter()
        .any(|b| read(&b.join("status")).as_deref() == Some("Discharging"));
    if batteries.is_empty() || online || !discharging {
        return Profile::Plugged;
    }
    let capacities: Option<Vec<u32>> = batteries
        .iter()
        .map(|b| read(&b.join("capacity"))?.parse().ok())
        .collect();
    match capacities {
        Some(c) if !c.is_empty() && c.iter().sum::<u32>() / c.len() as u32 <= LOW => Profile::Low,
        _ => Profile::Battery,
    }
}

pub fn profile() -> Profile {
    profile_in(&supplies_dir())
}

/// swayidle's settings for a profile. `this` is reika-session's path.
pub fn swayidle_config(profile: Profile, dim: bool, this: &str) -> String {
    let [dim_after, off, sleep] = times(profile);
    let mut text = format!("# Made by reika-session ({profile:?}).\n");
    if dim {
        text.push_str(&format!(
            "timeout {dim_after} '{this} dim' resume '{this} dim --undo'\n"
        ));
    }
    text.push_str(&format!(
        "timeout {off} 'wlopm --off \"*\"' resume 'wlopm --on \"*\"'\n"
    ));
    text.push_str(&format!("timeout {} 'swaylock -f'\n", off + 60));
    text.push_str(&format!(
        "timeout {sleep} 'systemctl --no-ask-password suspend'\n"
    ));
    text.push_str("lock 'swaylock -f'\nbefore-sleep 'swaylock -f'\n");
    text
}

/// The backlight to dim: the kernel's choice is the first of firmware,
/// platform, and raw ones.
pub fn backlight_in(dir: &Path) -> Option<String> {
    let mut found: Vec<(usize, String)> = Vec::new();
    for light in fs::read_dir(dir).ok()?.flatten() {
        let Some(name) = light.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let rank = match read(&light.path().join("type")).as_deref() {
            Some("firmware") => 0,
            Some("platform") => 1,
            Some("raw") => 2,
            _ => continue,
        };
        found.push((rank, name));
    }
    found.sort();
    found.into_iter().next().map(|(_, name)| name)
}

pub fn backlight() -> Option<String> {
    backlight_in(Path::new(BACKLIGHTS))
}

/// The dimmed brightness, or `None` if it is already that low.
pub fn dimmed(now: u64) -> Option<u64> {
    let dim = (now * DIM / 100).max(1);
    (dim < now).then_some(dim)
}

/// The backlight's brightness now.
pub fn brightness(name: &str) -> Option<u64> {
    read(&Path::new(BACKLIGHTS).join(name).join("brightness"))?
        .parse()
        .ok()
}

/// Sets a backlight's brightness through logind, for the login `session`.
/// Only the user of the active login may.
pub fn set_brightness(session: &str, name: &str, value: u64) -> Result<(), String> {
    use dbus::blocking::Connection;
    let error = |e: dbus::Error| format!("setting the brightness: {e}");
    let connection = Connection::new_system().map_err(error)?;
    let logind = "org.freedesktop.login1";
    let manager = connection.with_proxy(logind, "/org/freedesktop/login1", CALL);
    let (path,): (dbus::Path,) = manager
        .method_call("org.freedesktop.login1.Manager", "GetSession", (session,))
        .map_err(error)?;
    let value = u32::try_from(value).unwrap_or(u32::MAX);
    connection
        .with_proxy(logind, path, CALL)
        .method_call(
            "org.freedesktop.login1.Session",
            "SetBrightness",
            ("backlight", name, value),
        )
        .map_err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn supply(dir: &Path, name: &str, files: &[(&str, &str)]) {
        let path = dir.join(name);
        fs::create_dir_all(&path).unwrap();
        for (file, text) in files {
            fs::write(path.join(file), format!("{text}\n")).unwrap();
        }
    }

    fn profile_of(supplies: &[(&str, &[(&str, &str)])]) -> Profile {
        let dir = tempfile::tempdir().unwrap();
        for (name, files) in supplies {
            supply(dir.path(), name, files);
        }
        profile_in(dir.path())
    }

    const AC_ON: (&str, &[(&str, &str)]) = ("AC", &[("type", "Mains"), ("online", "1")]);
    const AC_OFF: (&str, &[(&str, &str)]) = ("AC", &[("type", "Mains"), ("online", "0")]);

    fn battery(status: &'static str, capacity: &'static str) -> [(&'static str, &'static str); 3] {
        [("type", "Battery"), ("status", status), ("capacity", capacity)]
    }

    #[test]
    fn profiles() {
        assert_eq!(profile_in(Path::new("/nonexistent")), Profile::Plugged);
        assert_eq!(profile_of(&[]), Profile::Plugged);
        assert_eq!(profile_of(&[AC_ON]), Profile::Plugged, "a desktop");
        let full = battery("Discharging", "80");
        let low = battery("Discharging", "10");
        let charging = battery("Charging", "5");
        assert_eq!(profile_of(&[AC_ON, ("BAT0", &charging)]), Profile::Plugged);
        assert_eq!(profile_of(&[AC_OFF, ("BAT0", &full)]), Profile::Battery);
        assert_eq!(profile_of(&[AC_OFF, ("BAT0", &low)]), Profile::Low);
        assert_eq!(
            profile_of(&[("BAT0", &full)]),
            Profile::Battery,
            "only the battery says it"
        );
        assert_eq!(profile_of(&[("BAT0", &charging)]), Profile::Plugged);
        let unknown = battery("Discharging", "x");
        assert_eq!(profile_of(&[AC_OFF, ("BAT0", &unknown)]), Profile::Battery);
        // A mouse on battery is not the computer.
        let mouse = [
            ("type", "Battery"),
            ("scope", "Device"),
            ("status", "Discharging"),
            ("capacity", "3"),
        ];
        assert_eq!(profile_of(&[AC_ON, ("hidpp", &mouse)]), Profile::Plugged);
        assert_eq!(profile_of(&[("hidpp", &mouse)]), Profile::Plugged);
        // Two batteries: their average.
        let other = battery("Discharging", "8");
        assert_eq!(
            profile_of(&[AC_OFF, ("BAT0", &low), ("BAT1", &other)]),
            Profile::Low
        );
        // Nothing readable about the battery: plugged in.
        assert_eq!(
            profile_of(&[AC_OFF, ("BAT0", &[("type", "Battery")])]),
            Profile::Plugged
        );
    }

    #[test]
    fn configs() {
        let text = swayidle_config(Profile::Plugged, true, "/r");
        assert!(
            text.contains("\ntimeout 300 '/r dim' resume '/r dim --undo'\n"),
            "{text}"
        );
        assert!(text.contains("\ntimeout 600 'wlopm --off \"*\"' resume 'wlopm --on \"*\"'\n"));
        assert!(text.contains("\ntimeout 660 'swaylock -f'\n"));
        assert!(text.contains("\ntimeout 900 'systemctl --no-ask-password suspend'\n"));
        assert!(text.ends_with("lock 'swaylock -f'\nbefore-sleep 'swaylock -f'\n"));
        let text = swayidle_config(Profile::Low, false, "/r");
        assert!(!text.contains("dim"), "{text}");
        assert!(text.contains("\ntimeout 120 'wlopm") && text.contains("\ntimeout 180 'swaylock"));
        assert!(text.contains("\ntimeout 300 'systemctl"));
        assert_eq!(times(Profile::Battery), [120, 300, 600]);
    }

    #[test]
    fn backlights() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(backlight_in(dir.path()), None);
        supply(dir.path(), "raw0", &[("type", "raw")]);
        supply(dir.path(), "amdgpu_bl1", &[("type", "firmware")]);
        supply(dir.path(), "odd", &[]);
        assert_eq!(backlight_in(dir.path()).as_deref(), Some("amdgpu_bl1"));
        assert_eq!(dimmed(100), Some(30));
        assert_eq!(dimmed(2), Some(1));
        assert_eq!(dimmed(1), None);
        assert_eq!(dimmed(0), None);
    }
}
