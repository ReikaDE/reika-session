// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Autostart entries of programs that need the keyring.
//!
//! systemd makes a unit of each autostart entry
//! (`systemd-xdg-autostart-generator`), which starts the program directly,
//! and not through `reika-session keyring`. So each unit of a listed
//! program gets a drop-in with `reika-session keyring --autostart` as a
//! condition: systemd skips the program, and the user is told why, unless
//! the keyring is unlocked. A unit whose command is not clear is skipped
//! all the same. A program with an option (`entries`) gets its command
//! again, with the option.
//!
//! The units are read where the generator wrote them, as it does not see
//! the session's environment. They may be older than the entries: the
//! generator only runs when systemd starts or reads its units again, and
//! systemd goes on running if the user logs in again soon. So systemd
//! always reads its units again (and runs the generator) once, and again
//! for the drop-ins, until nothing changes.
//! The drop-ins are in the session's runtime folder, so no file of the
//! user's is changed, and they are removed when the session ends. Their
//! check does nothing outside a Reika session.
//!
//! **This only covers what is there when the session starts:** an entry
//! that is added later is not checked, if systemd reads it.

use std::{collections::BTreeMap, fs, io, path::Path};

use crate::{
    entries::{self, Programs},
    files::{Files, log},
};

const DROP_IN: &str = "reika-keyring.conf";
const PREFIX: &str = "app-";
const SUFFIX: &str = "@autostart.service";
/// Longer than the check may take (`keyring`). systemd's default, 90
/// seconds, is shorter.
const START: &str = "150s";
/// How often systemd may read its units, until they stay the same.
const TRIES: usize = 3;

/// What becomes of the unit of a listed program.
#[derive(Debug, PartialEq, Eq)]
enum Check {
    /// Checked. With its new command, if it needs an option.
    Clear { name: String, command: Option<String> },
    /// Never started: the command is not clear.
    Unclear,
}

/// `None` if the unit starts no listed program. `raw` is its `ExecStart`,
/// which the generator writes with the same quotes as a menu entry's
/// `Exec`.
fn check(id: &str, raw: Option<&str>, programs: &Programs) -> Option<Check> {
    let by_id = programs.get(id);
    // Without `:`, or with more, it would not be as it is read here.
    let command = raw.and_then(|c| c.strip_prefix(':'));
    let command = command.filter(|c| !c.starts_with(['-', '@', '+', '!', '|', ':']));
    let words = command.and_then(entries::words);
    let program = words.as_deref().and_then(entries::program);
    let option = program.and_then(|(name, _)| programs.get(name)).or(by_id);
    match (option, program, command) {
        (Some(option), Some((name, range)), Some(command)) => {
            let name = if programs.contains_key(name) { name } else { id };
            let safe = |c: char| c.is_ascii_alphanumeric() || " -_.,:=+/@".contains(c);
            let command = match option.as_str() {
                "" => None,
                option if option.chars().all(safe) => {
                    let (start, rest) = command.split_at(range.end);
                    Some(format!(":{start} {option}{rest}"))
                }
                _ => return Some(Check::Unclear),
            };
            Some(Check::Clear {
                name: name.into(),
                command,
            })
        }
        (Some(_), _, _) => Some(Check::Unclear),
        (None, None, _) if raw.is_some_and(|c| entries::mentions(c, programs)) => Some(Check::Unclear),
        _ => None,
    }
}

/// The `ExecStart` lines of a unit.
fn exec_start(text: &str) -> Vec<String> {
    let lines = text
        .lines()
        .map(|l| l.split_once('=').map(|(k, v)| (k.trim(), v.trim())));
    lines
        .filter_map(|line| Some(line?).filter(|(k, _)| *k == "ExecStart"))
        .map(|(_, v)| v.to_owned())
        .collect()
}

/// The generator's autostart units: their IDs, and what they start.
fn found(dir: &Path) -> Vec<(String, Vec<String>)> {
    let Ok(files) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for file in files.flatten() {
        let name = file.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(id) = name.strip_prefix(PREFIX).and_then(|n| n.strip_suffix(SUFFIX)) else {
            continue;
        };
        // Not a link, which would be a unit that is turned off.
        if !file.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let Ok(bytes) = fs::read(file.path()) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        found.push((id.to_owned(), exec_start(&text)));
    }
    found.sort();
    found
}

/// A name for the notification, that systemd's command keeps as it is.
fn plain(name: &str) -> String {
    let name: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || "-_.+".contains(*c))
        .collect();
    if name.is_empty() { "program".into() } else { name }
}

fn drop_in(this: &str, check: &Check, id: &str) -> String {
    let mut text =
        String::from("# Made by reika-session for this session, and removed when it ends.\n[Service]\n");
    let condition = match check {
        Check::Clear { name, .. } => format!("{this} keyring --autostart {}", plain(name)),
        Check::Unclear => format!("{this} keyring --autostart {} --unclear", plain(id)),
    };
    text.push_str(&format!("ExecCondition={condition}\nTimeoutStartSec={START}\n"));
    if let Check::Clear {
        command: Some(command),
        ..
    } = check
    {
        text.push_str(&format!("ExecStart=\nExecStart={command}\n"));
    }
    text
}

/// The drop-ins that the units need, by ID.
fn wanted(units: &Path, programs: &Programs, this: &str) -> BTreeMap<String, String> {
    let mut wanted = BTreeMap::new();
    for (id, commands) in found(units) {
        let check = match commands.as_slice() {
            [] => check(&id, None, programs),
            [command] => check(&id, Some(command), programs),
            // Not from the generator: started only if it surely needs no
            // check.
            more => more
                .iter()
                .map(|c| check(&id, Some(c), programs))
                .find(Option::is_some)
                .map(|_| Check::Unclear),
        };
        let Some(check) = check else { continue };
        wanted.insert(id.clone(), drop_in(this, &check, &id));
    }
    wanted
}

fn write(to: &Path, wanted: &BTreeMap<String, String>) -> io::Result<()> {
    for (id, text) in wanted {
        let dir = to.join(format!("{PREFIX}{id}{SUFFIX}.d"));
        fs::create_dir_all(&dir)?;
        fs::write(dir.join(DROP_IN), text)?;
    }
    Ok(())
}

const WHAT: &str = "the autostart units of programs that need the keyring";

/// Has systemd read its units (`reload`), and writes the drop-ins anew
/// for them.
pub fn make(files: &Files, reload: impl Fn() -> Result<(), String>) -> Result<(), String> {
    let this = entries::this(WHAT)?;
    make_with(files, &entries::programs()?, &this, reload)
}

fn make_with(
    files: &Files,
    programs: &Programs,
    this: &str,
    reload: impl Fn() -> Result<(), String>,
) -> Result<(), String> {
    let generated = files.generated_dir();
    remove(files)?;
    // Also without a listed program, so that autostart has every entry.
    let mut must_reload = true;
    let mut written = BTreeMap::new();
    for _ in 0..TRIES {
        let wanted = wanted(&generated, programs, this);
        if wanted == written && !must_reload {
            if !written.is_empty() {
                log(&format!(
                    "autostart units that need the keyring: {}",
                    written.len()
                ));
            }
            return Ok(());
        }
        if wanted != written {
            remove(files)?;
            write(&files.units_dir(), &wanted).map_err(|e| format!("{WHAT}: {e}"))?;
            for (id, text) in &wanted {
                if text.contains("--unclear") {
                    log(&format!(
                        "an autostart command that is not clear is not started: {id}"
                    ));
                }
            }
            written = wanted;
        }
        reload()?;
        must_reload = false;
    }
    Err(format!("{WHAT}: they changed each time"))
}

/// Removes the drop-ins. Returns how many there were.
pub fn remove(files: &Files) -> Result<usize, String> {
    let error = |e: io::Error| format!("removing the autostart drop-ins: {e}");
    let dirs = match fs::read_dir(files.units_dir()) {
        Ok(dirs) => dirs,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(error(e)),
    };
    let mut count = 0;
    for dir in dirs.flatten() {
        let name = dir.file_name();
        let ours = name.to_str().is_some_and(|n| {
            n.strip_prefix(PREFIX)
                .and_then(|n| n.strip_suffix(".d"))
                .is_some_and(|n| n.ends_with(SUFFIX))
        });
        let file = dir.path().join(DROP_IN);
        if !ours || !file.is_file() {
            continue;
        }
        fs::remove_file(&file).map_err(error)?;
        count += 1;
        // Only if nothing else is in it.
        let _ = fs::remove_dir(dir.path());
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn programs() -> Programs {
        Programs::from([
            ("browser".into(), String::new()),
            ("app".into(), "--store=x --y".into()),
            ("org.example.Flat".into(), String::new()),
        ])
    }

    fn clear(name: &str, command: Option<&str>) -> Option<Check> {
        Some(Check::Clear {
            name: name.into(),
            command: command.map(str::to_owned),
        })
    }

    /// As the generator writes them.
    #[test]
    fn listed_programs_are_checked() {
        let p = &programs();
        let check = |id, command| check(id, Some(command), p);
        assert_eq!(check("x", ":/usr/bin/browser --a"), clear("browser", None));
        assert_eq!(check("x", ":/usr/bin/env A=1 browser"), clear("browser", None));
        assert_eq!(
            check("x", r#":/opt/app "a b" c\"d "\$e" 50%%"#),
            clear("app", Some(r#":/opt/app --store=x --y "a b" c\"d "\$e" 50%%"#))
        );
        let flat = ":/usr/bin/flatpak run org.example.Flat";
        assert_eq!(check("org.example.Flat", flat), clear("org.example.Flat", None));
        for command in [
            ":/usr/bin/other",
            ":browser2",
            ":/usr/bin/my-browser",
            ":/usr/bin/sh -c other",
        ] {
            assert_eq!(check("x", command), None, "{command}");
        }
        assert_eq!(super::check("x", None, p), None);
    }

    #[test]
    fn what_is_not_clear_never_starts() {
        let p = &programs();
        for command in [
            r#":/usr/bin/sh -c "exec browser""#,
            "/usr/bin/browser",
            ":-/usr/bin/browser",
            ":@/usr/bin/browser browser",
            ":browser 'x'",
            ":\"browser",
        ] {
            assert_eq!(check("x", Some(command), p), Some(Check::Unclear), "{command}");
        }
        assert_eq!(check("org.example.Flat", None, p), Some(Check::Unclear));
        let mut odd = programs();
        odd.insert("app".into(), "--a=\"b c\"".into());
        assert_eq!(check("x", Some(":app"), &odd), Some(Check::Unclear));
        odd.insert("app".into(), "--a=%x".into());
        assert_eq!(check("x", Some(":app"), &odd), Some(Check::Unclear));
    }

    #[test]
    fn drop_ins() {
        let check = clear("browser", None).unwrap();
        let text = drop_in("/r", &check, "x");
        assert!(
            text.contains("\n[Service]\nExecCondition=/r keyring --autostart browser\n"),
            "{text}"
        );
        assert!(
            text.contains("\nTimeoutStartSec=150s\n") && !text.contains("ExecStart"),
            "{text}"
        );
        let check = clear("app", Some(":app --y")).unwrap();
        let text = drop_in("/r", &check, "x");
        assert!(text.ends_with("ExecStart=\nExecStart=:app --y\n"), "{text}");
        let text = drop_in("/r", &Check::Unclear, "my:odd\\x2did");
        assert!(
            text.contains("ExecCondition=/r keyring --autostart myoddx2did --unclear\n"),
            "{text}"
        );
    }

    #[test]
    fn units_are_read_as_the_generator_wrote_them() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files::at(dir.path());
        let generated = files.generated_dir();
        fs::create_dir_all(generated.join("xdg-desktop-autostart.target.wants")).unwrap();
        let unit = |id: &str, text: &str| {
            fs::write(generated.join(format!("app-{id}@autostart.service")), text).unwrap();
        };
        unit(
            "web",
            "[Unit]\nDescription=browser\n[Service]\nExecStart=:/usr/bin/browser\n",
        );
        unit("plain", "[Service]\nExecStart=:/usr/bin/other browser.txt\n");
        unit(
            "two",
            "[Service]\nExecStart=:/usr/bin/other\nExecStart=:/usr/bin/browser\n",
        );
        unit(
            "two-others",
            "[Service]\nExecStart=:/usr/bin/other\nExecStart=:/usr/bin/other\n",
        );
        std::os::unix::fs::symlink("/dev/null", generated.join("app-off@autostart.service")).unwrap();
        fs::write(
            generated.join("other.service"),
            "[Service]\nExecStart=:/usr/bin/browser\n",
        )
        .unwrap();
        let wanted = wanted(&generated, &programs(), "/r");
        assert_eq!(wanted.keys().collect::<Vec<_>>(), ["two", "web"]);
        assert!(wanted["two"].contains("--unclear"));

        // Once systemd reads them, they stay.
        let reloads = std::cell::Cell::new(0);
        make_with(&files, &programs(), "/r", || {
            reloads.set(reloads.get() + 1);
            Ok(())
        })
        .unwrap();
        assert_eq!(reloads.get(), 1);
        let to = files.units_dir();
        let web = to.join("app-web@autostart.service.d");
        assert!(web.join(DROP_IN).is_file() && to.join("app-two@autostart.service.d").exists());
        assert!(!to.join("app-plain@autostart.service.d").exists());

        // A unit that only comes with the reload.
        let late = || unit("late", "[Service]\nExecStart=:/usr/bin/browser\n");
        make_with(&files, &programs(), "/r", || {
            reloads.set(reloads.get() + 1);
            late();
            Ok(())
        })
        .unwrap();
        assert_eq!(
            reloads.get(),
            3,
            "the old ones were removed, and then the new one"
        );
        assert!(to.join("app-late@autostart.service.d").join(DROP_IN).is_file());

        // Always another one.
        let more = std::cell::Cell::new(0);
        let error = make_with(&files, &programs(), "/r", || {
            more.set(more.get() + 1);
            unit(&format!("more{}", more.get()), "[Service]\nExecStart=:browser\n");
            Ok(())
        });
        assert!(error.is_err() && more.get() == TRIES);

        // What is not Reika's stays.
        fs::write(web.join("own.conf"), "").unwrap();
        fs::create_dir_all(to.join("other.service.d")).unwrap();
        fs::write(to.join("other.service.d").join(DROP_IN), "").unwrap();
        assert!(remove(&files).unwrap() > 0);
        assert_eq!(remove(&files).unwrap(), 0);
        assert!(web.join("own.conf").exists() && !web.join(DROP_IN).exists());
        assert!(!to.join("app-two@autostart.service.d").exists());
        assert!(to.join("other.service.d").join(DROP_IN).exists());

        // Without anything to check, once, for the entries that systemd
        // has not read yet.
        for path in fs::read_dir(&generated).unwrap() {
            let path = path.unwrap().path();
            if path.is_file() || path.is_symlink() {
                fs::remove_file(path).unwrap();
            }
        }
        reloads.set(0);
        let count = || {
            reloads.set(reloads.get() + 1);
            Ok(())
        };
        make_with(&files, &programs(), "/r", count).unwrap();
        assert_eq!(reloads.get(), 1);

        // The only one is one that systemd has not read yet.
        reloads.set(0);
        make_with(&files, &programs(), "/r", || {
            reloads.set(reloads.get() + 1);
            late();
            Ok(())
        })
        .unwrap();
        assert_eq!(reloads.get(), 2, "once to find it, and once for its drop-in");
        assert!(to.join("app-late@autostart.service.d").join(DROP_IN).is_file());
    }
}
