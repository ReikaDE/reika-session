// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reika's session: what the login screen starts.

mod autostart;
mod bus;
mod control;
mod entries;
mod environment;
mod files;
mod idle;
mod inhibit;
mod keyring;
mod locale;
mod logind;
mod logout;
mod policy;
mod power;
mod programs;
mod scope;
mod session;
mod settings;
mod shell;
mod sys;
mod tray;
mod wallet;
mod wayland;
// The same file as in reika-comp, which uses the other half.
#[cfg_attr(not(test), allow(dead_code))]
mod wire;
mod words;

use std::ffi::OsString;

const USAGE: &str = "\
Usage: reika-session [COMMAND]

Without a command, it starts a Reika session (for the login screen).

Commands:
  logout             Ask the programs to close, and log out when they have.
                     Again, while it waits: a menu
  logout --cancel    Do not log out after all
  logout --now       Log out, also if programs still wait for an answer
  logout --restart   Log out as above, and then restart the computer
  logout --shutdown  Log out as above, and then shut the computer down
  power              A menu: log out, suspend, restart, or shut down
  run -- COMMAND...  Start a program that ends at logout
  keyring -- COMMAND...
                     Start a program, but only if GNOME Keyring is unlocked
  cleanup            Put everything back after a session that crashed
  --dry-run          Say what a start would do, and change nothing
  -h, --help         Show this help
  -V, --version      Show the version
";

fn main() {
    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let words: Vec<&str> = arguments.iter().map_while(|a| a.to_str()).collect();
    // A program's arguments may not be UTF-8.
    if let ["run", "--", ..] = words.as_slice() {
        std::process::exit(scope::run(&arguments[2..]));
    }
    if let ["keyring", "--", ..] = words.as_slice() {
        std::process::exit(keyring::run(&arguments[2..]));
    }
    let command = if words.len() == arguments.len() {
        words.as_slice()
    } else {
        &["?"]
    };
    let result = match command {
        [] => session::start(),
        ["logout"] => session::logout("logout"),
        ["logout", "--cancel"] => session::logout("cancel"),
        ["logout", "--now"] => session::logout("now"),
        ["logout", "--restart"] => session::logout("restart"),
        ["logout", "--shutdown"] => session::logout("shutdown"),
        ["power"] => session::power_menu(),
        ["cleanup"] => session::cleanup(false),
        ["cleanup", "--wait"] => session::cleanup(true),
        ["--dry-run"] => session::dry_run(),
        // For the session's units.
        ["wallet"] => wallet::run(),
        ["wallet-warning"] => wallet::warn(),
        ["shell-gave-up"] => shell::gave_up(),
        ["idle"] => std::process::exit(idle::run(None)),
        ["idle", swayidle] => std::process::exit(idle::run(Some(swayidle))),
        ["tray"] => tray::run(),
        ["dim"] => idle::dim(),
        ["dim", "--undo"] => idle::undim_now(),
        ["keyring", "--autostart", name] => std::process::exit(keyring::autostart(name, false)),
        ["keyring", "--autostart", name, "--unclear"] => std::process::exit(keyring::autostart(name, true)),
        [session::HOLD] => std::process::exit(session::hold()),
        ["-h" | "--help"] => {
            print!("{USAGE}");
            Ok(())
        }
        ["-V" | "--version"] => {
            println!("reika-session {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => {
            eprint!("{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("reika-session: {e}");
        std::process::exit(1);
    }
}
