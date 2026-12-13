// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The session's settings, `~/.config/reika/session/session.toml`, through
//! `reika-config`: built-in defaults (`resources/session.toml`), then
//! `/usr/share/reika/session/session.toml`, then the user's. The idle
//! policy reloads them when a file changes.
//!
//! The `timed-sleep` file of earlier versions
//! (`~/.config/reika/idle/timed-sleep`) is read once: its choice goes into
//! the user's file, and it is renamed.

use std::{
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

use reika_config::{Layers, Loaded, Schema};
use serde::Deserialize;

use crate::{files::log, power::Profile};

const DEFAULTS: &str = include_str!("../resources/session.toml");
const SCHEMA: Schema = Schema {
    defaults: DEFAULTS,
    version: 1,
    free_tables: &[],
};

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Settings {
    pub idle: Idle,
    pub sleep: Sleep,
    pub lid: Lid,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Idle {
    pub plugged: Times,
    pub battery: Times,
    pub low: Times,
}

/// Minutes; 0 is never.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Times {
    pub dim: u32,
    pub off: u32,
    pub sleep: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Sleep {
    pub when_idle: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "kebab-case")]
pub struct Lid {
    pub closed: String,
}

/// Whether the computer sleeps when idle, as the user chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhenIdle {
    On,
    Off,
    /// As the computer's sleep allows (`power::timed_sleep`).
    Auto,
}

/// What closing the lid does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LidClosed {
    /// logind's own setting: no inhibitor.
    Sleep,
    Lock,
    Nothing,
}

impl Settings {
    pub fn builtin() -> Settings {
        reika_config::load(&SCHEMA, &Layers::none())
            .expect("built-in settings")
            .value
    }

    pub fn layers() -> Layers {
        Layers::standard("session", "session.toml")
    }

    /// Loads every layer, logging warnings and values that are not known
    /// (those count as the default).
    pub fn load(layers: &Layers) -> Result<Settings, String> {
        let Loaded { value, warnings } =
            reika_config::load::<Settings>(&SCHEMA, layers).map_err(|e| e.to_string())?;
        for warning in warnings {
            log(&format!("settings: {warning}"));
        }
        if value.when_idle_parsed().is_none() {
            log(&format!(
                "settings: sleep.when-idle: \"{}\" is not on, off, or auto",
                value.sleep.when_idle
            ));
        }
        if value.lid_parsed().is_none() {
            log(&format!(
                "settings: lid.closed: \"{}\" is not sleep, lock, or nothing",
                value.lid.closed
            ));
        }
        Ok(value)
    }

    fn when_idle_parsed(&self) -> Option<WhenIdle> {
        match self.sleep.when_idle.as_str() {
            "on" => Some(WhenIdle::On),
            "off" => Some(WhenIdle::Off),
            "auto" => Some(WhenIdle::Auto),
            _ => None,
        }
    }

    fn lid_parsed(&self) -> Option<LidClosed> {
        match self.lid.closed.as_str() {
            "sleep" => Some(LidClosed::Sleep),
            "lock" => Some(LidClosed::Lock),
            "nothing" => Some(LidClosed::Nothing),
            _ => None,
        }
    }

    pub fn when_idle(&self) -> WhenIdle {
        self.when_idle_parsed().unwrap_or(WhenIdle::Auto)
    }

    pub fn lid_closed(&self) -> LidClosed {
        self.lid_parsed().unwrap_or(LidClosed::Sleep)
    }

    pub fn times(&self, profile: Profile) -> Times {
        match profile {
            Profile::Plugged => self.idle.plugged,
            Profile::Battery => self.idle.battery,
            Profile::Low => self.idle.low,
        }
    }
}

/// The user's file.
pub fn user_file() -> Option<PathBuf> {
    Some(reika_config::user_dir()?.join("session/session.toml"))
}

/// Moves the old `timed-sleep` file's choice into the user's file, once.
/// The old file is renamed, so it is not read again.
pub fn move_timed_sleep(old: &Path, user: &Path) {
    let Ok(text) = fs::read_to_string(old) else {
        return;
    };
    let choice = match text.trim() {
        choice @ ("on" | "off") => Some(choice),
        _ => None,
    };
    let moved = old.with_file_name("timed-sleep.moved");
    if let Some(choice) = choice {
        match add_when_idle(user, choice) {
            Ok(true) => log(&format!(
                "settings: timed-sleep's \"{choice}\" is now sleep.when-idle in {}",
                user.display()
            )),
            Ok(false) => log(&format!(
                "settings: timed-sleep's \"{choice}\" is left out: {} has [sleep]",
                user.display()
            )),
            Err(e) => {
                log(&format!(
                    "settings: timed-sleep not moved: {}: {e}",
                    user.display()
                ));
                return;
            }
        }
    }
    if let Err(e) = fs::rename(old, &moved) {
        log(&format!("settings: {}: {e}", old.display()));
    }
}

/// Adds `[sleep] when-idle` to the user's file, unless it has `[sleep]`;
/// true when added. Its other lines stay as they are.
fn add_when_idle(user: &Path, choice: &str) -> std::io::Result<bool> {
    let text = match fs::read_to_string(user) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let table: toml::Table = toml::from_str(&text).map_err(std::io::Error::other)?;
    if table.contains_key("sleep") {
        return Ok(false);
    }
    let mut out = text;
    if out.is_empty() {
        out.push_str("version = 1\n");
    } else if !out.ends_with('\n') {
        out.push('\n');
    }
    let _ = write!(out, "\n[sleep]\nwhen-idle = \"{choice}\"\n");
    if let Some(dir) = user.parent() {
        fs::create_dir_all(dir)?;
    }
    reika_config::write_atomic(user, &out)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_todays_times() {
        let s = Settings::builtin();
        let t = |dim, off, sleep| Times { dim, off, sleep };
        assert_eq!(s.times(Profile::Plugged), t(5, 10, 15));
        assert_eq!(s.times(Profile::Battery), t(2, 5, 10));
        assert_eq!(s.times(Profile::Low), t(1, 2, 5));
        assert_eq!(s.when_idle(), WhenIdle::Auto);
        assert_eq!(s.lid_closed(), LidClosed::Sleep);
    }

    #[test]
    fn the_users_file_wins_key_by_key() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("session.toml");
        fs::write(
            &file,
            "version = 1\n[idle.battery]\noff = 0\n[sleep]\nwhen-idle = \"off\"\n[lid]\nclosed = \"lock\"\n",
        )
        .unwrap();
        let s = Settings::load(&Layers {
            paths: vec![file.clone()],
        })
        .unwrap();
        assert_eq!(
            s.times(Profile::Battery),
            Times {
                dim: 2,
                off: 0,
                sleep: 10
            }
        );
        assert_eq!(s.when_idle(), WhenIdle::Off);
        assert_eq!(s.lid_closed(), LidClosed::Lock);
        // An unknown word counts as the default; a wrong type is an error.
        fs::write(&file, "[lid]\nclosed = \"hibernate\"\n").unwrap();
        let s = Settings::load(&Layers {
            paths: vec![file.clone()],
        })
        .unwrap();
        assert_eq!(s.lid_closed(), LidClosed::Sleep);
        fs::write(&file, "[idle.plugged]\noff = \"ten\"\n").unwrap();
        assert!(Settings::load(&Layers { paths: vec![file] }).is_err());
    }

    #[test]
    fn the_old_timed_sleep_file_moves_once() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("idle/timed-sleep");
        let user = dir.path().join("session/session.toml");
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        fs::write(&old, "on\n").unwrap();
        move_timed_sleep(&old, &user);
        assert!(!old.exists() && old.with_file_name("timed-sleep.moved").exists());
        let s = Settings::load(&Layers {
            paths: vec![user.clone()],
        })
        .unwrap();
        assert_eq!(s.when_idle(), WhenIdle::On);

        // A file with its own [sleep] keeps it; comments stay.
        fs::write(&user, "# mine\n[sleep]\nwhen-idle = \"auto\"\n").unwrap();
        fs::write(&old, "off").unwrap();
        move_timed_sleep(&old, &user);
        assert_eq!(
            fs::read_to_string(&user).unwrap(),
            "# mine\n[sleep]\nwhen-idle = \"auto\"\n"
        );
        assert!(!old.exists());

        // Other tables stay, and [sleep] is added after them.
        fs::write(&user, "[lid]\nclosed = \"nothing\"").unwrap();
        fs::write(&old, "off").unwrap();
        move_timed_sleep(&old, &user);
        let s = Settings::load(&Layers {
            paths: vec![user.clone()],
        })
        .unwrap();
        assert_eq!(
            (s.when_idle(), s.lid_closed()),
            (WhenIdle::Off, LidClosed::Nothing)
        );
    }
}
