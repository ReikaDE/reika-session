// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! KWallet's handoff, and the check that passwords can be saved.
//!
//! Outside Plasma, nothing hands the login's password over to KWallet, and
//! its wallet stays closed. A browser that then starts may lose its cookies
//! and passwords for good. So `reika-session wallet` does the handoff, and
//! looks at the result, before autostart and other programs start. It has
//! a time limit, and **only warns**: it changes nothing else, and the
//! session always goes on. It does nothing without `kwallet-pam`.
//!
//! The warning is shown by `wallet-warning`, from a unit of its own. The
//! notification service starts after the graphical session, which waits
//! for the check. So the check itself could only wait for it in vain.

use std::{
    fs,
    io::Write,
    os::unix::{fs::OpenOptionsExt, process::CommandExt},
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use crate::{
    bus::{Bus, SecretService},
    files::{self, Files, log},
    sys,
};

/// How long the handoff may take.
const HANDOFF: Duration = Duration::from_secs(3);
/// How long after that the wallet may take to open.
const OPEN: Duration = Duration::from_secs(5);
const STEP: Duration = Duration::from_millis(100);
/// How long the notification service may take to start.
const NOTIFY: Duration = Duration::from_secs(10);

/// What is wrong.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Problem {
    /// The login screen did not give the password to KWallet.
    NoLogin,
    NotRunning,
    /// Another program has the Secret Service, such as GNOME Keyring.
    Other,
    Closed,
    /// It did not answer.
    Unknown,
}

impl Problem {
    const ALL: [Problem; 5] = [
        Problem::NoLogin,
        Problem::NotRunning,
        Problem::Other,
        Problem::Closed,
        Problem::Unknown,
    ];

    /// For the log, and for the file that the warning reads.
    fn name(self) -> &'static str {
        match self {
            Problem::NoLogin => "no-login",
            Problem::NotRunning => "not-running",
            Problem::Other => "other-service",
            Problem::Closed => "closed",
            Problem::Unknown => "unknown",
        }
    }

    fn text(self) -> &'static str {
        match self {
            Problem::NoLogin => "The login screen did not unlock KWallet.",
            Problem::NotRunning => "KWallet is not running.",
            Problem::Other => "Another program, such as GNOME Keyring, is used instead of KWallet.",
            Problem::Closed => "The wallet is closed.",
            Problem::Unknown => "KWallet did not answer.",
        }
    }
}

const TITLE: &str = "Saved passwords may not be available";
const ADVICE: &str = "Do not start browsers or similar programs whose passwords are in KWallet: \
                      they could lose them, and their cookies. If KWallet asks for your password, \
                      do not cancel.";

/// `kwallet-pam`'s program for the handoff.
fn program() -> PathBuf {
    // For the sandbox's tests, and only in debug builds.
    if cfg!(debug_assertions)
        && let Some(test) = std::env::var_os("REIKA_SESSION_WALLET_INIT")
    {
        return test.into();
    }
    "/usr/lib/pam_kwallet_init".into()
}

fn file(files: &Files) -> PathBuf {
    files.dir().join("reika-wallet-warning")
}

/// Runs the handoff. Whether it worked is seen by looking at the wallet.
///
/// KWallet gets this environment. With a platform theme, such as Reika's
/// own `xdgdesktopportal`, Qt can wait for the portal as it starts. But the
/// portal's unit waits for the graphical session, which waits for this.
/// KWallet does not need a theme.
fn hand_over() {
    let child = Command::new(program())
        .env_remove("QT_QPA_PLATFORMTHEME")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => return log(&format!("KWallet's handoff did not start: {e}")),
    };
    let end = Instant::now() + HANDOFF;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                log("KWallet's handoff did not end in time");
                // It is a script: what it started has to end as well.
                sys::kill_group(child.id());
                let _ = child.wait();
                return;
            }
        }
    }
}

/// What is wrong now, if anything.
fn look(bus: &Bus, handed_over: bool) -> Option<Problem> {
    match bus.secret_service() {
        Ok(SecretService::None) if handed_over => Some(Problem::NotRunning),
        Ok(SecretService::None) => Some(Problem::NoLogin),
        Ok(SecretService::Other) => Some(Problem::Other),
        Ok(SecretService::KWallet { open: true }) => None,
        Ok(SecretService::KWallet { open: false }) if handed_over => Some(Problem::Closed),
        Ok(SecretService::KWallet { open: false }) => Some(Problem::NoLogin),
        Err(e) => {
            log(&e);
            Some(Problem::Unknown)
        }
    }
}

fn check(bus: &Bus, handed_over: bool) -> Option<Problem> {
    let end = Instant::now() + OPEN;
    loop {
        let problem = look(bus, handed_over);
        // Only what the handoff may still change is waited for.
        let wait = handed_over && matches!(problem, Some(Problem::NotRunning | Problem::Closed));
        if !wait || Instant::now() >= end {
            return problem;
        }
        std::thread::sleep(STEP);
    }
}

/// `reika-session wallet`: the handoff and the check.
pub fn run() -> Result<(), String> {
    let files = Files::new()?;
    files::open_log(false);
    let _ = fs::remove_file(file(&files));
    if !program().exists() {
        return Ok(());
    }
    let login = std::env::var_os("PAM_KWALLET5_LOGIN").is_some_and(|v| !v.is_empty());
    if login {
        hand_over();
    }
    let problem = match Bus::connect(files.dir()) {
        Ok(bus) => check(&bus, login),
        Err(e) => {
            log(&e);
            Some(Problem::Unknown)
        }
    };
    let Some(problem) = problem else {
        log("KWallet is open");
        return Ok(());
    };
    log(&format!("a problem with KWallet: {}", problem.name()));
    let mut options = fs::OpenOptions::new();
    let write = options
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file(&files))
        .and_then(|mut f| f.write_all(problem.name().as_bytes()));
    write.map_err(|e| format!("the warning could not be written: {e}"))
}

/// `reika-session wallet-warning`: shows what `run` found.
pub fn warn() -> Result<(), String> {
    let files = Files::new()?;
    files::open_log(false);
    let path = file(&files);
    let Ok(text) = fs::read_to_string(&path) else {
        return Ok(());
    };
    let problem = Problem::ALL.into_iter().find(|p| p.name() == text);
    let problem = problem.unwrap_or(Problem::Unknown);
    let body = format!("{} {ADVICE}", problem.text());
    let end = Instant::now() + NOTIFY;
    loop {
        match Bus::connect(files.dir()).and_then(|bus| bus.notify(0, TITLE, &body)) {
            Ok(_) => {
                let _ = fs::remove_file(path);
                return Ok(());
            }
            Err(e) if Instant::now() >= end => {
                // A system without notifications is no failed unit.
                log(&format!("the warning about KWallet was not shown: {e}"));
                return Ok(());
            }
            Err(_) => std::thread::sleep(Duration::from_millis(500)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_problem_has_a_name_of_its_own() {
        for (i, problem) in Problem::ALL.into_iter().enumerate() {
            assert!(!problem.text().is_empty());
            let same = |p: &Problem| p.name() == problem.name();
            assert_eq!(Problem::ALL.iter().position(same), Some(i));
        }
    }
}
