// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `reika-session keyring -- COMMAND`: starts a program only if GNOME
//! Keyring is there and unlocked.
//!
//! A browser that starts without its key makes a new one, and can lose its
//! cookies and passwords for good. So this starts nothing unless it is
//! sure. A locked keyring asks for its password first; if that is canceled,
//! the program does not start. KWallet is not supported yet, so nothing
//! starts where it is used.
//!
//! `reika-session keyring --autostart NAME`: the same check, as systemd's
//! condition for an autostart entry (`autostart`). It starts nothing.
//!
//! **This lowers the risk and does not remove it:** the keyring can be
//! locked again right after the check, and a program that is started
//! without this is not checked.

use std::{
    ffi::{OsStr, OsString},
    path::Path,
    time::{Duration, Instant},
};

use crate::{
    bus::{Bus, Keyring, NO_ANSWER},
    control, environment,
    files::{Files, log},
    scope,
    words::{Finding, Language},
};

/// How long the user may take to enter the password.
const PROMPT: Duration = Duration::from_secs(120);

fn prompt_time() -> Duration {
    // For the sandbox's tests, and only in debug builds.
    if cfg!(debug_assertions)
        && let Ok(test) = std::env::var("REIKA_SESSION_PROMPT_SECONDS")
        && let Ok(seconds) = test.parse()
    {
        return Duration::from_secs(seconds);
    }
    PROMPT
}

/// What is wrong with the keyring, if anything.
fn found(keyring: &Keyring) -> Option<Finding> {
    match keyring {
        Keyring::Open => None,
        Keyring::NotRunning => Some(Finding::KeyringNotRunning),
        Keyring::KWallet => Some(Finding::KeyringKWallet),
        Keyring::Other => Some(Finding::KeyringOther),
        Keyring::Missing => Some(Finding::KeyringMissing),
        Keyring::Locked(_) => Some(Finding::KeyringLocked),
    }
}

/// Nothing if the program may start, else why not.
fn problem(bus: &Bus, words: Language) -> Option<String> {
    let look = || bus.keyring();
    let mut keyring = match look() {
        Ok(keyring) => keyring,
        Err(e) => return Some(format!("{e}.")),
    };
    let mut stays = false;
    if let Keyring::Locked(locked) = &keyring {
        if let Err(e) = bus.unlock(locked, Instant::now() + prompt_time()) {
            log(&format!("unlocking the keyring: {e}"));
            stays = e == NO_ANSWER;
        }
        // Whatever the prompt said.
        keyring = match look() {
            Ok(keyring) => keyring,
            Err(e) => return Some(format!("{e}.")),
        };
    }
    let problem = words.finding(found(&keyring)?);
    Some(if stays && matches!(keyring, Keyring::Locked(_)) {
        words.join(&[problem, words.keyring_prompt_stays()])
    } else {
        problem.to_owned()
    })
}

/// Becomes the program, or says why it does not start it. Only returns in
/// the second case, with the status that shells use.
pub fn run(command: &[OsString]) -> i32 {
    let words = Language::current();
    let bus = Files::new().and_then(|files| Bus::connect(files.dir()));
    let problem = match (&bus, command) {
        // From a menu entry (`entries`).
        (_, []) => Some(words.menu_entry_unclear().into()),
        (Ok(bus), _) => problem(bus, words),
        (Err(e), _) => Some(format!("{e}.")),
    };
    let Some(problem) = problem else {
        drop(bus);
        return scope::become_program(command);
    };
    let program = command
        .first()
        .map_or(OsStr::new(words.the_program()), OsString::as_os_str);
    let name = Path::new(program)
        .file_name()
        .unwrap_or(program)
        .to_string_lossy();
    refuse(bus.ok(), &name, &problem, words)
}

/// systemd's condition for an autostart entry: 0 if it may start. Always
/// 0 outside a Reika session. `unclear`: its command could not be read.
pub fn autostart(name: &str, unclear: bool) -> i32 {
    let reika = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d == environment::DESKTOP);
    let files = Files::new();
    if !reika || !files.as_ref().is_ok_and(|f| control::running(&f.socket())) {
        return 0;
    }
    let bus = files.and_then(|files| Bus::connect(files.dir()));
    let words = Language::current();
    let problem = match &bus {
        _ if unclear => Some(words.autostart_entry_unclear().into()),
        Ok(bus) => problem(bus, words),
        Err(e) => Some(format!("{e}.")),
    };
    match problem {
        Some(problem) => refuse(bus.ok(), name, &problem, words),
        None => 0,
    }
}

/// Says why a program was not started. Returns the status for that.
fn refuse(bus: Option<Bus>, name: &str, problem: &str, words: Language) -> i32 {
    let (title, advice) = (words.not_started(name), words.keyring_advice());
    let body = words.join(&[problem, advice]);
    eprintln!("reika-session: {title}{} {body}", words.full_stop());
    if let Some(bus) = bus
        && let Err(e) = bus.notify(0, &title, &body)
    {
        eprintln!("reika-session: {e}");
    }
    126
}
