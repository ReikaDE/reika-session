// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The session's files in `$XDG_RUNTIME_DIR`, and its log.
//!
//! - `reika-session.lock` is locked while a session runs or is cleaned up.
//!   The kernel unlocks it, also after a crash.
//! - `reika-session.json` is what a cleanup needs. It is written before
//!   anything changes, and removed when everything is as before. It has
//!   values of variables, so only the user can read it.
//! - `reika-data` has changed menu entries (`entries`).
//! - `reika-session.sock` takes the commands of `reika-session logout`.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};

use crate::{
    environment::Changes,
    sys::{self, Process},
};

const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    version: u32,
    /// logind's name for the login.
    pub login: Option<String>,
    pub compositor: Option<Process>,
    /// What the session sets and unsets, and the values before that.
    pub changes: Changes,
    pub before: Changes,
}

impl State {
    pub fn new(login: Option<String>) -> State {
        State {
            version: VERSION,
            login,
            compositor: None,
            changes: Changes::new(),
            before: Changes::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Files {
    dir: PathBuf,
}

impl Files {
    pub fn new() -> Result<Files, String> {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let dir = dir.filter(|d| d.is_absolute() && d.is_dir());
        Ok(Files {
            dir: dir.ok_or("XDG_RUNTIME_DIR is not set, or not a folder")?,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn socket(&self) -> PathBuf {
        self.dir.join("reika-session.sock")
    }

    #[cfg(test)]
    pub fn at(dir: &Path) -> Files {
        Files { dir: dir.into() }
    }

    /// Where systemd looks for units that are only there until it ends.
    pub fn units_dir(&self) -> PathBuf {
        self.dir.join("systemd/user")
    }

    /// Where systemd's late generators, such as the one for autostart, write.
    pub fn generated_dir(&self) -> PathBuf {
        self.dir.join("systemd/generator.late")
    }

    pub fn data_dir(&self) -> PathBuf {
        self.dir.join("reika-data")
    }

    fn state(&self) -> PathBuf {
        self.dir.join("reika-session.json")
    }

    fn lock_file(&self) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(false).mode(0o600);
        options.open(self.dir.join("reika-session.lock"))
    }

    /// Takes the lock, and keeps it until the file is closed. Waits as long
    /// as `time`, or for as long as it takes.
    pub fn lock(&self, time: Option<Duration>) -> Result<Option<File>, String> {
        let error = |e: io::Error| format!("locking: {e}");
        let file = self.lock_file().map_err(error)?;
        let Some(time) = time else {
            sys::lock(&file, true).map_err(error)?;
            return Ok(Some(file));
        };
        let end = Instant::now() + time;
        loop {
            if sys::lock(&file, false).map_err(error)? {
                return Ok(Some(file));
            }
            if Instant::now() >= end {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// The state that a session left, if it did not end as it should.
    pub fn load(&self) -> Result<Option<State>, String> {
        let text = match fs::read(self.state()) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("reading the state file: {e}")),
        };
        // The parser's messages can have values in them.
        let state: State = serde_json::from_slice(&text)
            .map_err(|e| format!("the state file is damaged: {:?}", e.classify()))?;
        match state.version {
            VERSION => Ok(Some(state)),
            other => Err(format!("the state file has version {other}, not {VERSION}")),
        }
    }

    /// Replaces the state in one step.
    pub fn save(&self, state: &State) -> Result<(), String> {
        let new = self.dir.join("reika-session.json.new");
        let write = || -> io::Result<()> {
            let text = serde_json::to_vec(state)?;
            match fs::remove_file(&new) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
            let mut options = OpenOptions::new();
            let mut file = options.write(true).create_new(true).mode(0o600).open(&new)?;
            file.write_all(&text)?;
            fs::rename(&new, self.state())
        };
        write().map_err(|e| format!("writing the state file: {e}"))
    }

    pub fn remove_state(&self) -> Result<(), String> {
        match fs::remove_file(self.state()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(format!("removing the state file: {e}")),
            _ => Ok(()),
        }
    }
}

static LOG: OnceLock<File> = OnceLock::new();

/// From now on, messages also go to `~/.local/state/reika/session.log`. A
/// new session keeps the last one's as `session.log.old`.
pub fn open_log(new: bool) {
    let home = || Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state"));
    let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    let Some(dir) = state.filter(|d| d.is_absolute()).or_else(home) else {
        return;
    };
    let dir = dir.join("reika");
    let path = dir.join("session.log");
    let _ = fs::create_dir_all(&dir);
    if new {
        let _ = fs::rename(&path, dir.join("session.log.old"));
    }
    let mut options = OpenOptions::new();
    match options.append(true).create(true).mode(0o600).open(&path) {
        Ok(file) => drop(LOG.set(file)),
        Err(e) => log(&format!("no log file: {e}")),
    }
}

/// Never pass a variable's value or a window's title here.
pub fn log(message: &str) {
    eprintln!("reika-session: {message}");
    if let Some(mut file) = LOG.get() {
        let time = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
        let (seconds, millis) = (time.as_secs(), time.subsec_millis());
        let line = format!("{seconds}.{millis:03} [{}] {message}\n", std::process::id());
        let _ = file.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn the_state_is_private_and_comes_back_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files {
            dir: dir.path().into(),
        };
        assert_eq!(files.load(), Ok(None));
        let mut state = State::new(Some("3".into()));
        state.compositor = Process::of(std::process::id());
        assert!(state.compositor.is_some());
        let odd = "wayland;fcitx \"a\" 'b' $c %d\ne\tf é";
        state.changes = Changes::from([("A".into(), Some(odd.into())), ("B".into(), None)]);
        state.before = Changes::from([("A".into(), None), ("B".into(), Some(String::new()))]);
        // A leftover of a crash, which others can read.
        let new = dir.path().join("reika-session.json.new");
        fs::write(&new, "x").unwrap();
        for _ in 0..2 {
            files.save(&state).unwrap();
            assert_eq!(files.load(), Ok(Some(state.clone())));
            let mode = fs::metadata(files.state()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            assert!(!new.exists());
        }
        files.remove_state().unwrap();
        files.remove_state().unwrap();
        assert_eq!(files.load(), Ok(None));
    }

    #[test]
    fn a_bad_state_is_an_error_without_its_values() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files {
            dir: dir.path().into(),
        };
        for text in ["", "{\"version\": \"secret\"}", "secret"] {
            fs::write(files.state(), text).unwrap();
            let error = files.load().unwrap_err();
            assert!(!error.contains("secret"), "{error}");
        }
        let mut other = State::new(None);
        other.version = VERSION + 1;
        files.save(&other).unwrap();
        assert!(files.load().is_err());
    }

    #[test]
    fn only_one_has_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files {
            dir: dir.path().into(),
        };
        let short = Some(Duration::from_millis(60));
        let first = files.lock(short).unwrap();
        assert!(first.is_some());
        assert!(files.lock(short).unwrap().is_none());
        drop(first);
        assert!(files.lock(None).unwrap().is_some());
    }
}
