// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `reika-session run -- COMMAND`: a program in a scope of its own.
//!
//! Without one, programs stay in the login's scope, where they could keep
//! the user's systemd (and its environment) alive after logging out. This
//! process moves itself and then becomes the program, so its number,
//! environment, folder, and file are the same as without this. The
//! compositor's allow list goes by the program's file.

use std::{
    ffi::OsString,
    fs,
    os::unix::process::CommandExt,
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

use crate::{
    bus::Bus,
    files::{Files, log},
};

/// Programs' scopes, as a pattern.
pub const PATTERN: &str = "app-reika-*.scope";

/// How long programs may take to end: less than the whole logout.
const STOP: Duration = Duration::from_secs(9);

const MOVE: Duration = Duration::from_secs(1);

/// systemd's way to write a name into a unit's name.
fn escape(name: &str) -> String {
    let mut escaped = String::new();
    for (i, byte) in name.bytes().take(60).enumerate() {
        match byte {
            b'.' if i > 0 => escaped.push('.'),
            b'_' | b'0'..=b'9' | b'a'..=b'z' | b'A'..=b'Z' => escaped.push(byte.into()),
            _ => escaped.push_str(&format!("\\x{byte:02x}")),
        }
    }
    escaped
}

fn move_to_scope(program: &OsString) -> Result<(), String> {
    let pid = std::process::id();
    let name = Path::new(program).file_name().unwrap_or(program);
    let scope = format!("app-reika-{}-{pid}.scope", escape(&name.to_string_lossy()));
    Bus::connect(Files::new()?.dir())?.start_scope(&scope, pid, STOP)?;
    // The program must not start others before it is there.
    let end = Instant::now() + MOVE;
    while !fs::read_to_string("/proc/self/cgroup").is_ok_and(|c| c.trim_end().ends_with(&scope)) {
        if Instant::now() >= end {
            return Err(format!("{scope} did not start in time"));
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}

/// Becomes the program, with or without a scope. Only returns if that
/// fails, with the status that shells use.
pub fn run(command: &[OsString]) -> i32 {
    let [program, ..] = command else {
        eprintln!("reika-session: run needs a command");
        return 2;
    };
    if let Err(e) = move_to_scope(program) {
        log(&format!("starting a program without a scope: {e}"));
    }
    become_program(command)
}

/// Only returns if that fails, with the status that shells use.
pub fn become_program(command: &[OsString]) -> i32 {
    let [program, arguments @ ..] = command else {
        return 2;
    };
    let error = Command::new(program).args(arguments).exec();
    eprintln!("reika-session: {}: {error}", program.to_string_lossy());
    if error.kind() == std::io::ErrorKind::NotFound {
        127
    } else {
        126
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_escaped() {
        assert_eq!(escape("org.kde.kate"), "org.kde.kate");
        assert_eq!(escape(".a-b c/é"), "\\x2ea\\x2db\\x20c\\x2f\\xc3\\xa9");
        assert!(escape(&"-".repeat(500)).len() <= 240);
    }
}
