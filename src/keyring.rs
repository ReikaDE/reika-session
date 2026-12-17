// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `reika-session keyring -- COMMAND`: starts a program only if GNOME
//! Keyring or KWallet is there and unlocked.
//!
//! A browser that starts without its key makes a new one, and can lose its
//! cookies and passwords for good. So this starts nothing unless it is
//! sure. A locked keyring or closed wallet asks for its password first; if
//! that is canceled, the program does not start.
//!
//! **KWallet** (Reika beside KDE): Plasma's browsers and Electron programs
//! keep their key there through Chromium's `kwallet6` store, and Reika is
//! not a desktop they know. So each one is started with
//! `--password-store=kwallet6`, whatever the list gives it, to find the same
//! key as in Plasma. That is only done for programs known to take the
//! option: those of Reika's list, and the user's own with a
//! `--password-store` option; any other does not start. Neither does an
//! autostart entry, which cannot be given the option.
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
    bus::{Bus, Keyring, NO_ANSWER, Store},
    control, entries,
    entries::Programs,
    environment,
    files::{Files, log},
    scope,
    words::{Finding, Language},
};

/// How long the user may take to enter the password.
const PROMPT: Duration = Duration::from_secs(120);

/// What KWallet's users are started with.
const KWALLET: &str = "--password-store=kwallet6";
const STORE_OPTION: &str = "--password-store=";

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
        Keyring::Open(_) => None,
        Keyring::NotRunning => Some(Finding::KeyringNotRunning),
        Keyring::Other => Some(Finding::KeyringOther),
        Keyring::Missing(Store::GnomeKeyring) => Some(Finding::KeyringMissing),
        Keyring::Missing(Store::KWallet) => Some(Finding::WalletMissing),
        Keyring::Locked(locked) if locked.store == Store::KWallet => Some(Finding::WalletClosed),
        Keyring::Locked(_) => Some(Finding::KeyringLocked),
    }
}

fn store(keyring: &Keyring) -> Option<Store> {
    match keyring {
        Keyring::Open(store) | Keyring::Missing(store) => Some(*store),
        Keyring::Locked(locked) => Some(locked.store),
        Keyring::NotRunning | Keyring::Other => None,
    }
}

/// The command with `--password-store=kwallet6` after the program (past
/// `env` and its variables), and no other `--password-store` before a
/// `--`. `None` if the program is not known to take the option: neither
/// in Reika's list (`reika`) nor with the option in the user's (`programs`).
fn with_kwallet(command: &[OsString], programs: &Programs, reika: &Programs) -> Option<Vec<OsString>> {
    let base = |word: &OsStr| {
        Path::new(word)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
    };
    let mut at = 0;
    if command.first().and_then(|w| base(w)).as_deref() == Some("env") {
        at = 1;
        while command
            .get(at)
            .is_some_and(|w| w.to_string_lossy().contains('=') && !w.to_string_lossy().starts_with('-'))
        {
            at += 1;
        }
    }
    let name = base(command.get(at)?)?;
    let known = reika.contains_key(&name) || programs.get(&name).is_some_and(|o| o.contains(STORE_OPTION));
    if !known {
        return None;
    }
    let mut changed: Vec<OsString> = command[..=at].to_vec();
    changed.push(KWALLET.into());
    let mut ended = false;
    for word in &command[at + 1..] {
        ended |= word == "--";
        if ended || !word.to_string_lossy().starts_with(STORE_OPTION) {
            changed.push(word.clone());
        }
    }
    Some(changed)
}

/// What the program may be started with, or why not. `command` is `None`
/// for an autostart entry.
fn check(bus: &Bus, words: Language, command: Option<&[OsString]>) -> Result<Option<Vec<OsString>>, String> {
    let look = || bus.keyring();
    let mut keyring = look().map_err(|e| format!("{e}."))?;
    // Before any prompt: a password for nothing would only confuse.
    let started = |keyring: &Keyring| -> Result<Option<Vec<OsString>>, String> {
        if store(keyring) != Some(Store::KWallet) {
            return Ok(command.map(<[OsString]>::to_vec));
        }
        let Some(command) = command else {
            return Err(words.finding(Finding::AutostartKWallet).into());
        };
        let lists = entries::programs().and_then(|p| Ok((p, entries::reika_programs()?)));
        let (programs, reika) = lists.map_err(|e| format!("{e}."))?;
        with_kwallet(command, &programs, &reika)
            .map(Some)
            .ok_or_else(|| words.finding(Finding::KWalletUnknownProgram).into())
    };
    started(&keyring)?;
    let mut stays = false;
    if let Keyring::Locked(locked) = &keyring {
        if let Err(e) = bus.unlock(locked, Instant::now() + prompt_time()) {
            log(&format!("unlocking the {}: {e}", locked.store.name()));
            stays = e == NO_ANSWER;
        }
        // Whatever the prompt said.
        keyring = look().map_err(|e| format!("{e}."))?;
    }
    let Some(finding) = found(&keyring) else {
        // Also if the store changed while the prompt was open.
        return started(&keyring);
    };
    let problem = words.finding(finding);
    Err(if stays && let Keyring::Locked(locked) = &keyring {
        words.join(&[problem, words.keyring_prompt_stays(locked.store)])
    } else {
        problem.to_owned()
    })
}

/// Becomes the program, or says why it does not start it. Only returns in
/// the second case, with the status that shells use.
pub fn run(command: &[OsString]) -> i32 {
    let words = Language::current();
    let bus = Files::new().and_then(|files| Bus::connect(files.dir()));
    let checked = match (&bus, command) {
        // From a menu entry (`entries`).
        (_, []) => Err(words.menu_entry_unclear().into()),
        (Ok(bus), _) => check(bus, words, Some(command)),
        (Err(e), _) => Err(format!("{e}.")),
    };
    let problem = match checked {
        Ok(Some(command)) => {
            drop(bus);
            return scope::become_program(&command);
        }
        Ok(None) => words.menu_entry_unclear().into(),
        Err(problem) => problem,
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
        Ok(bus) => check(bus, words, None).err(),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<OsString> {
        text.split(' ').map(OsString::from).collect()
    }

    fn lists() -> (Programs, Programs) {
        let reika = Programs::from([
            ("microsoft-edge-stable".into(), "".into()),
            ("vesktop".into(), "--password-store=gnome-libsecret".into()),
        ]);
        let mut programs = reika.clone();
        programs.insert(
            "my-electron".into(),
            "--password-store=gnome-libsecret --x".into(),
        );
        programs.insert("my-tool".into(), "--y".into());
        (programs, reika)
    }

    fn changed(command: &str) -> Option<String> {
        let (programs, reika) = lists();
        let changed = with_kwallet(&words(command), &programs, &reika)?;
        Some(
            changed
                .iter()
                .map(|w| w.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" "),
        )
    }

    #[test]
    fn kwallet_users_get_kwallet6_and_no_other_store() {
        assert_eq!(
            changed("/usr/bin/microsoft-edge-stable %U").unwrap(),
            "/usr/bin/microsoft-edge-stable --password-store=kwallet6 %U"
        );
        assert_eq!(
            changed("vesktop --password-store=gnome-libsecret %U").unwrap(),
            "vesktop --password-store=kwallet6 %U"
        );
        assert_eq!(
            changed("env A=1 B=2 my-electron --password-store=gnome-libsecret --x").unwrap(),
            "env A=1 B=2 my-electron --password-store=kwallet6 --x"
        );
        // After `--`, words are the program's own (a link), and stay.
        assert_eq!(
            changed("vesktop --password-store=basic -- --password-store=basic").unwrap(),
            "vesktop --password-store=kwallet6 -- --password-store=basic"
        );
    }

    #[test]
    fn programs_not_known_to_take_the_option_do_not_start() {
        assert_eq!(changed("my-tool --y"), None);
        assert_eq!(changed("flatpak run com.microsoft.Edge"), None);
        assert_eq!(changed("env A=1"), None);
        assert_eq!(changed("unlisted"), None);
    }
}
