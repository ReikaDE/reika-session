// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The user's language: `~/.config/locale.conf`, the per-user file of
//! `locale.conf(5)`, which Reika's settings write. Login shells read it only
//! when `LANG` is unset, and a display manager sets `LANG`, so the session
//! reads it itself, at login. When the file is there, it decides every
//! locale variable: those it does not set are unset, so a login's
//! `LC_TIME` or `LC_ALL` does not outlive a change of language.

use std::path::{Path, PathBuf};

use crate::environment::{Changes, Values, passable};

/// The variables of `locale(7)`, and `LC_ALL`, which the file may not set.
pub const NAMES: &[&str] = &[
    "LANG",
    "LANGUAGE",
    "LC_ADDRESS",
    "LC_ALL",
    "LC_COLLATE",
    "LC_CTYPE",
    "LC_IDENTIFICATION",
    "LC_MEASUREMENT",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NAME",
    "LC_NUMERIC",
    "LC_PAPER",
    "LC_TELEPHONE",
    "LC_TIME",
];

/// `$XDG_CONFIG_HOME/locale.conf`, else `~/.config/locale.conf`.
pub fn path() -> Option<PathBuf> {
    let var = |name| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    var("XDG_CONFIG_HOME")
        .filter(|dir| dir.is_absolute())
        .or_else(|| var("HOME").map(|home| home.join(".config")))
        .map(|dir| dir.join("locale.conf"))
}

/// The file's values, and what is wrong in it (as text without the values).
pub fn parse(text: &str) -> (Values, Vec<String>) {
    let (mut values, mut problems) = (Values::new(), Vec::new());
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        let Some((name, value)) = line.split_once('=') else {
            problems.push(format!("line {}: not NAME=value", number + 1));
            continue;
        };
        let value = unquote(value.trim());
        if name == "LC_ALL" {
            problems.push(format!(
                "line {}: LC_ALL is not allowed here, so it is left out",
                number + 1
            ));
        } else if !NAMES.contains(&name) {
            problems.push(format!("line {}: {name:?} is not a locale variable", number + 1));
        } else if !passable(name, value) {
            problems.push(format!(
                "line {}: {name}'s value has control characters",
                number + 1
            ));
        } else if !value.is_empty() {
            values.insert(name.into(), value.into());
        }
    }
    (values, problems)
}

fn unquote(value: &str) -> &str {
    for quote in ['"', '\''] {
        if let Some(inner) = value.strip_prefix(quote).and_then(|v| v.strip_suffix(quote)) {
            return inner;
        }
    }
    value
}

/// The file's values; None without the file. Problems are logged.
pub fn read(path: &Path, log: impl Fn(&str)) -> Option<Values> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(e) => {
            log(&format!("{}: {e}; the login's language is kept", path.display()));
            return None;
        }
    };
    let (values, problems) = parse(&text);
    for problem in problems {
        log(&format!("{}: {problem}", path.display()));
    }
    Some(values)
}

/// What the file changes: its values, and every other locale variable unset.
pub fn changes(file: &Values) -> Changes {
    NAMES
        .iter()
        .map(|&name| (name.to_owned(), file.get(name).cloned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_is_read_as_the_shells_read_it() {
        let (values, problems) = parse(
            "# Written by Reika's settings.\n\
             LANG=ja_JP.UTF-8\n\
             export LC_TIME=\"en_US.UTF-8\"\n\
             LC_PAPER='en_US.UTF-8'\n\
             \n\
             LC_NUMERIC=\n",
        );
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(
            values,
            Values::from([
                ("LANG".into(), "ja_JP.UTF-8".into()),
                ("LC_PAPER".into(), "en_US.UTF-8".into()),
                ("LC_TIME".into(), "en_US.UTF-8".into()),
            ])
        );
    }

    #[test]
    fn what_is_not_a_locale_variable_is_left_out() {
        let (values, problems) = parse("LANG=ja_JP.UTF-8\nLC_ALL=C\nPATH=/tmp\nnonsense\nLANGUAGE=ja\u{7}\n");
        assert_eq!(values, Values::from([("LANG".into(), "ja_JP.UTF-8".into())]));
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert!(
            problems.iter().all(|p| !p.contains("/tmp")),
            "no values in the log"
        );
    }

    #[test]
    fn the_file_decides_every_locale_variable() {
        let changes = changes(&Values::from([("LANG".into(), "ja_JP.UTF-8".into())]));
        assert_eq!(changes["LANG"].as_deref(), Some("ja_JP.UTF-8"));
        assert_eq!(changes["LC_ALL"], None);
        assert_eq!(changes["LC_TIME"], None);
        assert_eq!(changes.len(), NAMES.len());
    }
}
