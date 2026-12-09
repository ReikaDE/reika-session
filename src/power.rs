// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Power: which idle times apply (from the kernel's power supplies), and
//! dimming the screen (a backlight, through logind).
//!
//! The times are KDE's defaults, as the owner chose (2026-12-02). The
//! screen is locked a minute after it is turned off, and before sleep.
//! Sleep is only timed where it helps (`timed_sleep`).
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

use crate::policy::Stage;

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

/// Each stage's time: locking is a minute after the screens go off.
pub fn stages(profile: Profile) -> [(Stage, Duration); 4] {
    let [dim, off, sleep] = times(profile).map(|t| Duration::from_secs(t.into()));
    let mut stages = [
        (Stage::Dim, dim),
        (Stage::Off, off),
        (Stage::Lock, off + Duration::from_secs(60)),
        (Stage::Sleep, sleep),
    ];
    // Seconds, for the sandbox's tests, and only in debug builds.
    if cfg!(debug_assertions)
        && let Some(test) = std::env::var("REIKA_SESSION_IDLE_TIMES").ok()
    {
        for (stage, text) in stages.iter_mut().zip(test.split(',')) {
            if let Ok(seconds) = text.parse() {
                stage.1 = Duration::from_secs(seconds);
            }
        }
    }
    stages
}

/// Whether the computer sleeps when idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimedSleep {
    On,
    /// The user turned it off.
    Off,
    /// Only `s2idle`, and no sign of low-power S0 idle: sleep may save
    /// little, and broke GPU jobs and the network before.
    S2idleOnly,
}

/// The user's choice: "on" or "off" in this file.
pub fn timed_sleep_file() -> Option<PathBuf> {
    let home = || Some(PathBuf::from(std::env::var_os("HOME")?).join(".config"));
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
    let dir = config.filter(|d| d.is_absolute()).or_else(home)?;
    Some(dir.join("reika/idle/timed-sleep"))
}

/// From the user's choice, `/sys/power/mem_sleep`, and the ACPI devices.
/// What cannot be read does not turn sleep off.
pub fn timed_sleep_in(own: Option<&Path>, mem_sleep: &Path, acpi: &Path) -> TimedSleep {
    match own.and_then(read).as_deref() {
        Some("on") => return TimedSleep::On,
        Some("off") => return TimedSleep::Off,
        _ => {}
    }
    let Some(modes) = read(mem_sleep) else {
        return TimedSleep::On;
    };
    let deep = modes
        .split_whitespace()
        .any(|m| m.trim_matches(['[', ']']) == "deep");
    // The kernel's low-power S0 device (drivers/acpi/x86/s2idle.c).
    let low_power = fs::read_dir(acpi).is_ok_and(|devices| {
        devices.flatten().any(|d| {
            let name = d.file_name();
            let name = name.to_string_lossy();
            name.starts_with("PNP0D80:") || name.starts_with("INT33A1:")
        })
    });
    if deep || low_power {
        TimedSleep::On
    } else {
        TimedSleep::S2idleOnly
    }
}

pub fn timed_sleep() -> TimedSleep {
    let mut sys = PathBuf::from("/sys");
    // For the sandbox's tests, and only in debug builds.
    if cfg!(debug_assertions)
        && let Some(test) = std::env::var_os("REIKA_SESSION_SYS")
    {
        sys = test.into();
    }
    let own = timed_sleep_file();
    timed_sleep_in(
        own.as_deref(),
        &sys.join("power/mem_sleep"),
        &sys.join("bus/acpi/devices"),
    )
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
    fn stage_times() {
        let minutes = |m: u64| Duration::from_secs(m * 60);
        let plugged = stages(Profile::Plugged);
        let expected = [minutes(5), minutes(10), minutes(11), minutes(15)];
        if std::env::var_os("REIKA_SESSION_IDLE_TIMES").is_none() {
            assert_eq!(plugged.map(|s| s.1), expected);
        }
        assert_eq!(plugged.map(|s| s.0), crate::policy::STAGES);
        assert_eq!(times(Profile::Battery), [120, 300, 600]);
    }

    #[test]
    fn timed_sleep_only_where_it_helps() {
        let dir = tempfile::tempdir().unwrap();
        let (mem, acpi, own) = (
            dir.path().join("mem_sleep"),
            dir.path().join("acpi"),
            dir.path().join("own"),
        );
        fs::create_dir(&acpi).unwrap();
        let check = |own: Option<&Path>| timed_sleep_in(own, &mem, &acpi);
        assert_eq!(check(None), TimedSleep::On, "nothing to read");
        fs::write(&mem, "s2idle [deep]\n").unwrap();
        assert_eq!(check(None), TimedSleep::On);
        fs::write(&mem, "[s2idle]\n").unwrap();
        assert_eq!(check(None), TimedSleep::S2idleOnly, "the desktop");
        fs::write(&own, "on\n").unwrap();
        assert_eq!(check(Some(&own)), TimedSleep::On, "the user's choice");
        fs::write(&own, "maybe\n").unwrap();
        assert_eq!(check(Some(&own)), TimedSleep::S2idleOnly);
        fs::create_dir(acpi.join("PNP0D80:00")).unwrap();
        assert_eq!(check(None), TimedSleep::On, "a laptop with low-power S0");
        fs::write(&own, "off").unwrap();
        assert_eq!(check(Some(&own)), TimedSleep::Off);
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
