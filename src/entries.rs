// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Menu entries of programs that need the keyring, changed so that they
//! (and links, which use them) go through `reika-session keyring`.
//!
//! They are copies in a folder of the session, which comes first in
//! `XDG_DATA_DIRS`. So nothing is changed for other desktops, and nothing
//! is written to the user's folders. An index beside them says what they
//! open. **The user's own entries win, and are not checked;** the log names
//! those. Autostart entries have a check of their own (`autostart`).
//! Terminals, and other programs that start one directly, are not checked.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
};

use crate::files::{Files, log};

const PROGRAMS: &str = "/usr/share/reika/keyring/programs";
const SHELLS: [&str; 7] = ["ash", "bash", "dash", "fish", "ksh", "sh", "zsh"];
const DEFAULT_DIRS: &str = "/usr/local/share:/usr/share";

/// Each program, and what it is started with.
pub type Programs = BTreeMap<String, String>;

fn read_programs(text: &str, programs: &mut Programs) {
    let lines = text.lines().map(str::trim);
    for line in lines.filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let (name, option) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        programs.insert(name.into(), option.trim().into());
    }
}

/// The words of a command, and where they are. `None` if it is not clear.
pub fn words(command: &str) -> Option<Vec<(String, Range<usize>)>> {
    let mut words = Vec::new();
    let mut chars = command.char_indices().peekable();
    while let Some(&(start, c)) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        let (mut word, mut end, mut quoted) = (String::new(), start, false);
        while let Some(&(at, c)) = chars.peek() {
            if c.is_whitespace() && !quoted {
                break;
            }
            chars.next();
            end = at + c.len_utf8();
            match c {
                '"' => quoted = !quoted,
                '\\' => {
                    let (at, c) = chars.next()?;
                    end = at + c.len_utf8();
                    word.push(c);
                }
                // Only in quotes by the rules, and otherwise not clear.
                '\'' | '`' | '$' if !quoted => return None,
                _ => word.push(c),
            }
        }
        if quoted {
            return None;
        }
        words.push((word, start..end));
    }
    Some(words)
}

/// Whether a command has the whole name of a listed program somewhere.
pub fn mentions(command: &str, programs: &Programs) -> bool {
    let in_name = |c: char| c.is_alphanumeric() || "-_.".contains(c);
    command
        .split(|c: char| !in_name(c))
        .any(|name| programs.contains_key(name))
}

/// The program that a command starts, past `env` and its variables. `None`
/// for a shell, which can start any other.
pub fn program(words: &[(String, Range<usize>)]) -> Option<(&str, &Range<usize>)> {
    let name = |word: &'static str| move |w: &str| w.rsplit('/').next() == Some(word);
    let mut rest = words.iter().peekable();
    if rest.next_if(|(w, _)| name("env")(w)).is_some() {
        while rest
            .next_if(|(w, _)| w.contains('=') && !w.starts_with('-'))
            .is_some()
        {}
    }
    let (word, range) = rest.next()?;
    let name = word.rsplit('/').next()?;
    let clear = !name.is_empty() && !name.starts_with('-') && !SHELLS.contains(&name);
    clear.then_some((name, range))
}

/// The entry with every command of a listed program changed, and whether
/// all of them could be read. `None` if no listed program is in it.
fn change(id: &str, text: &str, programs: &Programs, this: &str) -> Option<(String, bool)> {
    let by_id = programs.get(id);
    let (mut changed, mut clear, mut found) = (String::new(), true, by_id.is_some());
    let mut lines = Vec::new();
    for line in text.lines() {
        let Some(("Exec", command)) = line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) else {
            lines.push((line, None));
            continue;
        };
        let words = words(command);
        let program = words.as_deref().and_then(program);
        let option = program.and_then(|(name, _)| programs.get(name)).or(by_id);
        let new = match (option, program) {
            (Some(option), Some((_, range))) => {
                let (start, rest) = command.split_at(range.end);
                let space = if option.is_empty() { "" } else { " " };
                Some(format!("Exec={this} keyring -- {start}{space}{option}{rest}"))
            }
            // Not clear, and perhaps a listed program: it must not start.
            (None, None) if mentions(command, programs) => {
                clear = false;
                Some(format!("Exec={this} keyring --"))
            }
            (Some(_), None) => {
                clear = false;
                Some(format!("Exec={this} keyring --"))
            }
            (None, _) => None,
        };
        found |= new.is_some();
        lines.push((line, new));
    }
    if !found {
        return None;
    }
    for (line, new) in lines {
        let key = line.split_once('=').map(|(k, _)| k.trim());
        changed.push_str(match (&new, key) {
            (Some(new), _) => new,
            // D-Bus would start it without the command.
            (None, Some("DBusActivatable")) => "DBusActivatable=false",
            (None, _) => line,
        });
        changed.push('\n');
    }
    Some((changed, clear))
}

/// Every menu entry in a folder: its ID, which has the folders below
/// `applications`, and its file.
fn list(dir: &Path, prefix: &str, depth: u32, found: &mut Vec<(String, PathBuf)>) {
    let Ok(files) = fs::read_dir(dir) else { return };
    for file in files.flatten() {
        let (path, name) = (file.path(), file.file_name());
        let Some(name) = name.to_str() else { continue };
        if let Some(id) = name.strip_suffix(".desktop") {
            found.push((format!("{prefix}{id}"), path));
        } else if depth > 0 && path.is_dir() {
            list(&path, &format!("{prefix}{name}-"), depth - 1, found);
        }
    }
}

/// The index of what the `copied` entries open: the lines of the folders'
/// own that name one. GLib does not look in a later folder's for an entry
/// that an earlier one has, so without it they would open nothing. Each line
/// is whole, as no other program's place in it may change. `from` is the
/// folder that each entry counts in.
fn index(dirs: &[&Path], from: &BTreeMap<String, &Path>, copied: &BTreeSet<String>) -> String {
    let mut types = BTreeMap::<String, Vec<String>>::new();
    for dir in dirs {
        let Ok(bytes) = fs::read(dir.join("applications/mimeinfo.cache")) else {
            continue;
        };
        for line in String::from_utf8_lossy(&bytes).lines() {
            let Some((kind, entries)) = line.split_once('=') else {
                continue;
            };
            let all = types.entry(kind.trim().into()).or_default();
            for entry in entries.split(';').map(str::trim) {
                let here = entry
                    .strip_suffix(".desktop")
                    .is_some_and(|id| from.get(id) == Some(dir));
                if here && !all.iter().any(|e| e == entry) {
                    all.push(entry.into());
                }
            }
        }
    }
    let mut text = String::from("[MIME Cache]\n");
    for (kind, entries) in types {
        if entries
            .iter()
            .any(|e| copied.contains(e.trim_end_matches(".desktop")))
        {
            text.push_str(&format!("{kind}={};\n", entries.join(";")));
        }
    }
    text
}

/// Writes the changed entries of `dirs` to `to`, and their index. Returns
/// how many there are.
fn write(
    to: &Path,
    user: Option<&Path>,
    dirs: &[&Path],
    programs: &Programs,
    this: &str,
) -> io::Result<usize> {
    let to = to.join("applications");
    fs::create_dir_all(&to)?;
    let (mut from, mut copied) = (BTreeMap::new(), BTreeSet::new());
    for (is_user, dir) in user
        .map(|d| (true, d))
        .into_iter()
        .chain(dirs.iter().map(|d| (false, *d)))
    {
        let mut found = Vec::new();
        list(&dir.join("applications"), "", 4, &mut found);
        for (id, path) in found {
            // Only the first one with an ID counts.
            if from.contains_key(&id) {
                continue;
            }
            from.insert(id.clone(), dir);
            let Ok(bytes) = fs::read(&path) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            let Some((changed, clear)) = change(&id, &text, programs, this) else {
                continue;
            };
            if is_user {
                log(&format!("the user's own menu entry is not checked: {id}"));
                continue;
            }
            if !clear {
                log(&format!("a command that is not clear is not started: {id}"));
            }
            fs::write(to.join(format!("{id}.desktop")), changed)?;
            copied.insert(id);
        }
    }
    fs::write(to.join("mimeinfo.cache"), index(dirs, &from, &copied))?;
    Ok(copied.len())
}

/// This program's path, if it can be written in a command as it is.
pub fn this(what: &str) -> Result<String, String> {
    let this = std::env::current_exe().map_err(|e| format!("{what}: {e}"))?;
    let this = this
        .to_str()
        .filter(|p| !p.contains(|c: char| c.is_whitespace() || "\"'\\`$%".contains(c)));
    Ok(this.ok_or(format!("{what}: odd path"))?.into())
}

fn var(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

fn in_home(name: &str, below: &str) -> Option<PathBuf> {
    var(name).or_else(|| Some(var("HOME")?.join(below)))
}

/// The listed programs: Reika's, and the user's own.
pub fn programs() -> Result<Programs, String> {
    let own = in_home("XDG_CONFIG_HOME", ".config").map(|d| d.join("reika/keyring-programs"));
    read_lists([Some(list_file()), own].into_iter().flatten())
}

/// Reika's list alone. Every program in it is a browser or an Electron
/// program, and takes Chromium's `--password-store`.
pub fn reika_programs() -> Result<Programs, String> {
    read_lists([list_file()])
}

fn read_lists(paths: impl IntoIterator<Item = PathBuf>) -> Result<Programs, String> {
    let mut programs = Programs::new();
    for path in paths {
        match fs::read_to_string(&path) {
            Ok(text) => read_programs(&text, &mut programs),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("the programs that need the keyring: {e}")),
        }
    }
    Ok(programs)
}

/// Makes the folder anew. Returns it if it has an entry. `data_dirs` is
/// `XDG_DATA_DIRS`.
pub fn make(files: &Files, data_dirs: Option<&str>) -> Result<Option<String>, String> {
    let what = "the menu entries of programs that need the keyring";
    let error = |e: io::Error| format!("{what}: {e}");
    let this = this(what)?;
    remove(files);
    let programs = programs()?;
    let to = files.data_dir();
    let dirs = data_dirs.filter(|d| !d.is_empty()).unwrap_or(DEFAULT_DIRS);
    let dirs: Vec<&Path> = dirs.split(':').map(Path::new).collect();
    let dirs: Vec<&Path> = dirs
        .into_iter()
        .filter(|d| d.is_absolute() && **d != *to)
        .collect();
    let user = in_home("XDG_DATA_HOME", ".local/share");
    let count = write(&to, user.as_deref(), &dirs, &programs, &this).map_err(error)?;
    if count == 0 {
        remove(files);
        return Ok(None);
    }
    log(&format!("menu entries that need the keyring: {count}"));
    let to = to.to_str().filter(|p| !p.contains(':'));
    Ok(Some(to.ok_or("XDG_RUNTIME_DIR has an odd path")?.into()))
}

fn list_file() -> PathBuf {
    // For the sandbox's tests, and only in debug builds.
    if cfg!(debug_assertions)
        && let Some(test) = std::env::var_os("REIKA_SESSION_KEYRING_PROGRAMS")
    {
        return test.into();
    }
    PROGRAMS.into()
}

/// Removes the folder.
pub fn remove(files: &Files) {
    match fs::remove_dir_all(files.data_dir()) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => log(&format!("removing the menu entries: {e}")),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn programs() -> Programs {
        let mut programs = Programs::new();
        let text = "# comment\n\nbrowser\n  app   --store=x --y \norg.example.Flat\n";
        read_programs(text, &mut programs);
        assert_eq!(programs.len(), 3);
        assert_eq!(programs["app"], "--store=x --y");
        programs
    }

    fn changed(id: &str, exec: &str) -> Option<(String, bool)> {
        let text = format!("[Desktop Entry]\nExec={exec}\n");
        let (text, clear) = change(id, &text, &programs(), "/r")?;
        let line = text.lines().nth(1).unwrap();
        Some((line.strip_prefix("Exec=").unwrap().into(), clear))
    }

    #[test]
    fn commands_of_listed_programs_are_changed() {
        for (exec, new) in [
            ("browser %U", "/r keyring -- browser %U"),
            ("/usr/bin/browser", "/r keyring -- /usr/bin/browser"),
            ("/opt/a/app %u", "/r keyring -- /opt/a/app --store=x --y %u"),
            (
                "\"/opt/a b/app\" \"x y\"",
                "/r keyring -- \"/opt/a b/app\" --store=x --y \"x y\"",
            ),
            (
                "env A=1 B=\"2 3\" app %u",
                "/r keyring -- env A=1 B=\"2 3\" app --store=x --y %u",
            ),
            ("/usr/bin/env app", "/r keyring -- /usr/bin/env app --store=x --y"),
        ] {
            assert_eq!(changed("x", exec), Some((new.into(), true)), "{exec}");
        }
        for exec in [
            "other %U",
            "browser2",
            "my-browser",
            "other browser",
            "env A=browser other",
        ] {
            assert_eq!(changed("x", exec), None, "{exec}");
        }
        let flat = "/usr/bin/flatpak run --command=c org.example.Flat @@u %U @@";
        let new = format!("/r keyring -- {flat}");
        assert_eq!(changed("org.example.Flat", flat), Some((new, true)));
    }

    #[test]
    fn what_is_not_clear_does_not_start() {
        for exec in [
            "sh -c 'browser'",
            "\"browser",
            "browser\\",
            "env -i browser",
            "$HOME/app",
            "env A=1 -u B app",
        ] {
            assert_eq!(
                changed("x", exec),
                Some(("/r keyring --".into(), false)),
                "{exec}"
            );
        }
        assert_eq!(
            changed("org.example.Flat", "'"),
            Some(("/r keyring --".into(), false))
        );
        for exec in [
            "sh -c \"browser %U\"",
            "/bin/bash -c /opt/browser",
            "env A=1 sh -c \"exec browser;\"",
        ] {
            assert_eq!(
                changed("x", exec),
                Some(("/r keyring --".into(), false)),
                "{exec}"
            );
        }
        // Only whole names.
        for exec in [
            "sh -c 'other'",
            "sh -c \"my-browser browser2 browser.sh\"",
            "sh /opt/apps/x",
        ] {
            assert_eq!(changed("x", exec), None, "{exec}");
        }
    }

    #[test]
    fn every_command_of_an_entry_is_changed() {
        let text = "[Desktop Entry]\nName=Browser\nTryExec=browser\nDBusActivatable = true\n\
                    Exec = browser %U\nActions=new;\n\n[Desktop Action new]\nExec=browser --new\n";
        let (text, clear) = change("x", text, &programs(), "/r").unwrap();
        assert!(clear);
        assert_eq!(
            text,
            "[Desktop Entry]\nName=Browser\nTryExec=browser\nDBusActivatable=false\n\
             Exec=/r keyring -- browser %U\nActions=new;\n\n[Desktop Action new]\n\
             Exec=/r keyring -- browser --new\n"
        );
    }

    #[test]
    fn only_the_entries_that_count_are_copied() {
        let dir = tempfile::tempdir().unwrap();
        let add = |path: &str, exec: &str| {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("[Desktop Entry]\nExec={exec}\n")).unwrap();
        };
        add("user/applications/mine.desktop", "browser --mine");
        add("a/applications/mine.desktop", "browser");
        add("a/applications/first.desktop", "browser --first");
        add("b/applications/first.desktop", "browser --second");
        add("a/applications/replaced.desktop", "other");
        add("b/applications/replaced.desktop", "browser");
        add("b/applications/vendor/below.desktop", "browser");
        add("b/applications/browser.txt", "browser");
        let at = |name: &str| dir.path().join(name);
        let (a, b) = (at("a"), at("b"));
        let count = write(&at("to"), Some(&at("user")), &[&a, &b], &programs(), "/r").unwrap();
        assert_eq!(count, 2);
        let mut names: Vec<_> = fs::read_dir(at("to/applications"))
            .unwrap()
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(names, ["first.desktop", "mimeinfo.cache", "vendor-below.desktop"]);
        let first = fs::read_to_string(at("to/applications/first.desktop")).unwrap();
        assert!(first.ends_with("Exec=/r keyring -- browser --first\n"), "{first}");
    }

    /// Only for the types of copied entries, with all others in their place,
    /// and not from a folder whose entry does not count.
    #[test]
    fn the_index_keeps_every_place() {
        let dir = tempfile::tempdir().unwrap();
        let add = |path: &str, text: &str| {
            let path = dir.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        for (path, exec) in [
            ("user/applications/mine.desktop", "browser"),
            ("a/applications/first.desktop", "browser"),
            ("a/applications/viewer.desktop", "viewer"),
            ("b/applications/first.desktop", "browser"),
            ("b/applications/mine.desktop", "browser"),
            ("b/applications/second.desktop", "browser"),
        ] {
            add(path, &format!("[Desktop Entry]\nExec={exec}\n"));
        }
        add(
            "a/applications/mimeinfo.cache",
            "[MIME Cache]\ntext/html=viewer.desktop;first.desktop;\nimage/png=viewer.desktop;\n",
        );
        add(
            "b/applications/mimeinfo.cache",
            "[MIME Cache]\ntext/html=mine.desktop;second.desktop;first.desktop\n\
             text/xml=first.desktop;\nimage/gif=gone.desktop;second.desktop;\n",
        );
        let at = |name: &str| dir.path().join(name);
        let (a, b) = (at("a"), at("b"));
        write(&at("to"), Some(&at("user")), &[&a, &b], &programs(), "/r").unwrap();
        assert_eq!(
            fs::read_to_string(at("to/applications/mimeinfo.cache")).unwrap(),
            "[MIME Cache]\nimage/gif=second.desktop;\n\
             text/html=viewer.desktop;first.desktop;second.desktop;\n"
        );
    }

    /// Only Electron programs get an option (see the file).
    #[test]
    fn the_list_can_be_read() {
        let mut programs = Programs::new();
        read_programs(include_str!("../data/keyring/programs"), &mut programs);
        assert_eq!(programs["chromium"], "");
        assert_eq!(programs["microsoft-edge-stable"], "");
        assert_eq!(programs["vesktop"], "--password-store=gnome-libsecret");
        let options: BTreeSet<&str> = programs.values().map(String::as_str).collect();
        assert_eq!(options.len(), 2);
    }
}
