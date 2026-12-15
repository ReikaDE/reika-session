// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which variables the session passes on, and how they are put back. This
//! only decides: nothing here changes anything, or logs a value.
//!
//! The user's systemd has one environment, which every service gets (also
//! those that D-Bus starts: `dbus-broker` uses systemd's). It outlives the
//! session, so every value is written down before it is changed. At the
//! end, a value goes back only if it still is the one the session set.

use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
};

/// Set variables.
pub type Values = BTreeMap<String, String>;
/// Values to set, or to unset.
pub type Changes = BTreeMap<String, Option<String>>;

pub const DESKTOP: &str = "Reika";
/// Settings that only Reika's session reads, such as its `kded5rc`.
pub const CONFIG_DIR: &str = "/usr/share/reika/xdg";
/// The same, for users who prefer dark.
pub const DARK_DIR: &str = "/usr/share/reika/xdg-dark";
/// GSettings' databases in Reika: its own first, then the user's.
pub const DCONF_PROFILE: &str = "/usr/share/reika/dconf/profile";

/// Belongs to one login, service, or terminal.
const OF_ONE_LOGIN: &[&str] = &[
    "COLORTERM",
    "DESKTOP_STARTUP_ID",
    "GPG_TTY",
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "LISTEN_FDNAMES",
    "LISTEN_FDS",
    "LISTEN_PID",
    "MAINPID",
    "MANAGERPID",
    "NOTIFY_SOCKET",
    "REIKA_SESSION_FD",
    "SYSTEMD_EXEC_PID",
    "TERM",
    "WATCHDOG_PID",
    "WATCHDOG_USEC",
    "WAYLAND_SOCKET",
    "WINDOWID",
    "XDG_ACTIVATION_TOKEN",
    "XDG_SEAT",
    "XDG_SEAT_PATH",
    "XDG_SESSION_CLASS",
    "XDG_SESSION_ID",
    "XDG_SESSION_PATH",
    "XDG_VTNR",
];

const OF_SHELLS: &[&str] = &["OLDPWD", "PWD", "SHLVL", "_"];

/// Other desktops' variables, and what belongs to their displays. Programs
/// take Reika for another desktop if one of these is left.
const FOREIGN: &[&str] = &[
    "DESKTOP_SESSION",
    "DISPLAY",
    "GNOME_DESKTOP_SESSION_ID",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "I3SOCK",
    "NIRI_SOCKET",
    "SWAYSOCK",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "XDG_MENU_PREFIX",
    "XDG_SESSION_DESKTOP",
];

fn foreign(name: &str) -> bool {
    FOREIGN.contains(&name) || name.starts_with("KDE_") || name.starts_with("PLASMA_")
}

/// What systemd takes. It refuses all values if one of them is bad.
pub fn passable(name: &str, value: &str) -> bool {
    let first = |c: char| c.is_ascii_alphabetic() || c == '_';
    name.starts_with(first)
        && name.chars().all(|c| first(c) || c.is_ascii_digit())
        && !value
            .chars()
            .any(|c| c.is_ascii_control() && c != '\n' && c != '\t')
}

/// The values that can be passed on, and the names of the others.
pub fn readable(variables: impl IntoIterator<Item = (OsString, OsString)>) -> (Values, Vec<String>) {
    let (mut values, mut others) = (Values::new(), Vec::new());
    for (name, value) in variables {
        match (name.to_str(), value.to_str()) {
            (Some(name), Some(value)) if passable(name, value) => {
                values.insert(name.into(), value.into());
            }
            _ => others.push(name.to_string_lossy().into_owned()),
        }
    }
    (values, others)
}

/// What a session has found out, for all of its settings.
#[derive(Debug, Clone, Default)]
pub struct Found {
    /// Whether the user prefers dark.
    pub dark: bool,
    /// The folder of changed menu entries, if there are any.
    pub data_dir: Option<String>,
    /// Whether Reika's dconf profile is installed.
    pub dconf: bool,
    /// The user's `locale.conf`, when there is one.
    pub locale: Option<Values>,
}

/// The dconf profile programs get: the user's own, else Reika's when it is
/// installed; None for dconf's default (the user's database alone).
pub fn dconf_profile(login: &Values, manager: &Values, installed: bool) -> Option<String> {
    own("DCONF_PROFILE", login, manager)
        .cloned()
        .or_else(|| installed.then(|| DCONF_PROFILE.into()))
}

/// The user's `XDG_DATA_DIRS`.
pub fn data_dirs<'a>(login: &'a Values, manager: &'a Values) -> Option<&'a str> {
    own("XDG_DATA_DIRS", login, manager).map(String::as_str)
}

/// The user's own value: not an empty one, which programs take as unset.
fn own<'a>(name: &str, login: &'a Values, manager: &'a Values) -> Option<&'a String> {
    let find = |values: &'a Values| values.get(name).filter(|v| !v.is_empty());
    find(manager).or_else(|| find(login))
}

/// What only Reika's session sets, for its services and its programs.
fn own_settings(login: &Values, manager: &Values, found: &Found) -> Values {
    let dirs = own("XDG_CONFIG_DIRS", login, manager).map_or("/etc/xdg", String::as_str);
    // Plasma's own defaults, if it left them there.
    let others = |dir: &&str| {
        !dir.is_empty() && ![CONFIG_DIR, DARK_DIR].contains(dir) && !dir.ends_with("/kdedefaults")
    };
    let mut others: Vec<&str> = dirs.split(':').filter(others).collect();
    if others.is_empty() {
        others.push("/etc/xdg");
    }
    let ours = [CONFIG_DIR].into_iter().chain(found.dark.then_some(DARK_DIR));
    let dirs: Vec<&str> = ours.chain(others).collect();
    let theme = own("QT_QPA_PLATFORMTHEME", login, manager).cloned();
    let mut settings = Values::from([
        ("XDG_CURRENT_DESKTOP".into(), DESKTOP.into()),
        ("XDG_SESSION_TYPE".into(), "wayland".into()),
        ("XDG_CONFIG_DIRS".into(), dirs.join(":")),
        (
            "QT_QPA_PLATFORMTHEME".into(),
            theme.unwrap_or_else(|| "xdgdesktopportal".into()),
        ),
    ]);
    if let Some(profile) = dconf_profile(login, manager, found.dconf) {
        settings.insert("DCONF_PROFILE".into(), profile);
    }
    if let Some(ours) = &found.data_dir {
        let dirs = data_dirs(login, manager).unwrap_or("/usr/local/share:/usr/share");
        let others = dirs.split(':').filter(|d| !d.is_empty() && d != ours);
        let dirs: Vec<&str> = [ours.as_str()].into_iter().chain(others).collect();
        settings.insert("XDG_DATA_DIRS".into(), dirs.join(":"));
    }
    settings
}

/// What to change in the compositor's environment. It keeps what belongs to
/// this login, such as its seat.
pub fn for_compositor<'a>(
    login: &Values,
    manager: &Values,
    found: &Found,
    names: impl IntoIterator<Item = &'a OsStr>,
) -> Changes {
    let names = names.into_iter().filter_map(OsStr::to_str);
    let mut changes: Changes = names
        .filter(|name| foreign(name))
        .map(|name| (name.into(), None))
        .collect();
    let own = own_settings(login, manager, found).into_iter();
    changes.extend(own.map(|(name, value)| (name, Some(value))));
    changes.extend(
        found
            .locale
            .as_ref()
            .map(crate::locale::changes)
            .unwrap_or_default(),
    );
    changes
}

/// A locale variable the file leaves out but systemd has: systemd cannot
/// unset its own (from `/etc/locale.conf`, or its default `LC_CTYPE`), only
/// what was set over D-Bus, so it gets an empty value, which glibc and
/// gettext take as unset.
fn blank_if_kept(manager: &Values, name: String, value: Option<String>) -> (String, Option<String>) {
    match value {
        None if manager.contains_key(&name) => (name, Some(String::new())),
        value => (name, value),
    }
}

/// What to change in the environment of the user's systemd. `report` is
/// what the compositor sets and unsets for programs.
pub fn for_manager(login: &Values, manager: &Values, found: &Found, report: &Changes) -> Changes {
    let passed = |name: &&String| {
        let name = name.as_str();
        !manager.contains_key(name)
            && !foreign(name)
            && !OF_ONE_LOGIN.contains(&name)
            && !OF_SHELLS.contains(&name)
    };
    let mut changes: Changes = manager
        .keys()
        .filter(|name| foreign(name))
        .map(|name| (name.clone(), None))
        .collect();
    let login_values = login.iter().filter(|(name, _)| passed(name));
    changes.extend(login_values.map(|(name, value)| (name.clone(), Some(value.clone()))));
    let own = own_settings(login, manager, found).into_iter();
    changes.extend(own.map(|(name, value)| (name, Some(value))));
    changes.extend(
        found
            .locale
            .as_ref()
            .map(crate::locale::changes)
            .unwrap_or_default()
            .into_iter()
            .map(|(name, value)| blank_if_kept(manager, name, value)),
    );
    changes.extend(report.clone());
    changes.retain(|name, value| manager.get(name) != value.as_ref());
    changes
}

/// The earlier values of what `changes` changes.
pub fn before(changes: &Changes, manager: &Values) -> Changes {
    let value = |name: &String| (name.clone(), manager.get(name).cloned());
    changes.keys().map(value).collect()
}

/// How to go back: only what still is as the session set it. Doing this
/// again changes nothing.
pub fn back(changes: &Changes, before: &Changes, manager: &Values) -> Changes {
    changes
        .iter()
        .filter(|(name, ours)| manager.get(*name) == ours.as_ref())
        .filter_map(|(name, _)| Some((name.clone(), before.get(name)?.clone())))
        .filter(|(name, value)| manager.get(name) != value.as_ref())
        .collect()
}

/// For tests, and for looking at what would happen.
#[cfg(test)]
pub fn apply(changes: &Changes, values: &mut Values) {
    for (name, value) in changes {
        match value {
            Some(value) => values.insert(name.clone(), value.clone()),
            None => values.remove(name),
        };
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStringExt;

    use super::*;

    fn values(list: &[(&str, &str)]) -> Values {
        list.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
    }

    fn report() -> Changes {
        Changes::from([
            ("WAYLAND_DISPLAY".into(), Some("wayland-1".into())),
            ("DISPLAY".into(), Some(":0".into())),
            ("WAYLAND_SOCKET".into(), None),
            ("XDG_SESSION_TYPE".into(), Some("wayland".into())),
        ])
    }

    /// The user's `locale.conf` wins over the login's and systemd's locale,
    /// and what it does not set is unset (empty where systemd has it), for
    /// programs and the compositor.
    #[test]
    fn the_users_locale_file_decides_the_language() {
        let login = values(&[
            ("LANG", "en_US.UTF-8"),
            ("LC_TIME", "de_DE.UTF-8"),
            ("LC_ALL", "C"),
        ]);
        let manager = values(&[("LANG", "C.UTF-8"), ("LC_MESSAGES", "C")]);
        let found = Found {
            locale: Some(values(&[("LANG", "ja_JP.UTF-8"), ("LC_PAPER", "en_US.UTF-8")])),
            ..Found::default()
        };
        let mut services = manager.clone();
        apply(
            &for_manager(&login, &manager, &found, &Changes::new()),
            &mut services,
        );
        // systemd's own LC_MESSAGES cannot be unset, so it is empty.
        assert_eq!(services["LC_MESSAGES"], "");
        let locale: Values = services
            .into_iter()
            .filter(|(name, value)| {
                (name.starts_with("LANG") || name.starts_with("LC_")) && !value.is_empty()
            })
            .collect();
        assert_eq!(
            locale,
            values(&[("LANG", "ja_JP.UTF-8"), ("LC_PAPER", "en_US.UTF-8")])
        );

        let names = ["LANG", "LC_TIME", "LC_ALL", "PATH"].map(OsStr::new);
        let comp = for_compositor(&login, &manager, &found, names);
        assert_eq!(comp["LANG"].as_deref(), Some("ja_JP.UTF-8"));
        assert_eq!(comp["LC_TIME"], None);
        assert_eq!(comp["LC_ALL"], None);

        // Without the file, as before: systemd's own LANG stays, and the
        // login's LC_TIME is passed on.
        let changes = for_manager(&login, &manager, &Found::default(), &Changes::new());
        assert!(!changes.contains_key("LANG"));
        assert_eq!(changes["LC_TIME"].as_deref(), Some("de_DE.UTF-8"));
        assert!(!for_compositor(&login, &manager, &Found::default(), names).contains_key("LANG"));
    }

    #[test]
    fn only_what_every_program_needs_is_passed_on() {
        let odd = "a \"b\" 'c' $d %e\nf\tg=h";
        let mut login = values(&[
            ("PATH", "/login"),
            ("LANG", "ja_JP.UTF-8"),
            ("ODD", odd),
            ("EMPTY", ""),
        ]);
        for name in OF_ONE_LOGIN.iter().chain(OF_SHELLS).chain(FOREIGN) {
            login.insert(name.to_string(), "login".into());
        }
        login.insert("KDE_FULL_SESSION".into(), "true".into());
        login.insert("PLASMA_USE_QT_SCALING".into(), "1".into());
        let manager = values(&[("PATH", "/manager")]);
        let changes = for_manager(&login, &manager, &Found::default(), &report());
        let expected: Changes = [
            ("LANG", Some("ja_JP.UTF-8")),
            ("ODD", Some(odd)),
            ("EMPTY", Some("")),
            ("WAYLAND_DISPLAY", Some("wayland-1")),
            ("DISPLAY", Some(":0")),
            ("XDG_SESSION_TYPE", Some("wayland")),
            ("XDG_CURRENT_DESKTOP", Some("Reika")),
            ("XDG_CONFIG_DIRS", Some("/usr/share/reika/xdg:/etc/xdg")),
            ("QT_QPA_PLATFORMTHEME", Some("xdgdesktopportal")),
        ]
        .map(|(n, v)| (n.to_string(), v.map(str::to_string)))
        .into();
        assert_eq!(changes, expected);
    }

    #[test]
    fn gsettings_go_to_reikas_own_database_and_come_back() {
        let found = Found {
            dconf: true,
            ..Found::default()
        };
        let manager = values(&[("PATH", "/manager")]);
        let changes = for_manager(&Values::new(), &manager, &found, &report());
        assert_eq!(changes["DCONF_PROFILE"].as_deref(), Some(DCONF_PROFILE));
        // At the end it goes, as the session's other values do.
        let mut after = manager.clone();
        apply(&changes, &mut after);
        let undo = back(&changes, &before(&changes, &manager), &after);
        apply(&undo, &mut after);
        assert_eq!(after, manager);
        // Not installed: dconf's default, never a profile that is missing.
        let changes = for_manager(&Values::new(), &manager, &Found::default(), &report());
        assert!(!changes.contains_key("DCONF_PROFILE"));
        // The user's own profile wins.
        let own = values(&[("DCONF_PROFILE", "mine")]);
        assert_eq!(dconf_profile(&own, &manager, true).as_deref(), Some("mine"));
        assert_eq!(
            for_manager(&own, &manager, &found, &report())["DCONF_PROFILE"].as_deref(),
            Some("mine")
        );
    }

    #[test]
    fn what_systemd_would_refuse_is_left_out() {
        let list = [
            (b"GOOD".to_vec(), b"a\nb\tc".to_vec()),
            (b"LATIN".to_vec(), b"caf\xe9".to_vec()),
            (b"ESCAPE".to_vec(), b"\x1b[0m".to_vec()),
            (b"BASH_FUNC_x%%".to_vec(), b"() { :; }".to_vec()),
            (b"1ST".to_vec(), b"x".to_vec()),
        ];
        let list = list.map(|(n, v)| (OsString::from_vec(n), OsString::from_vec(v)));
        let (values, others) = readable(list);
        assert_eq!(values.keys().collect::<Vec<_>>(), ["GOOD"]);
        assert_eq!(others, ["LATIN", "ESCAPE", "BASH_FUNC_x%%", "1ST"]);
    }

    #[test]
    fn leftovers_of_other_desktops_go() {
        let manager = values(&[
            ("KDE_FULL_SESSION", "true"),
            ("KDE_SESSION_VERSION", "6"),
            ("PLASMA_X", "1"),
            ("XDG_MENU_PREFIX", "plasma-"),
            ("DESKTOP_SESSION", "/usr/share/wayland-sessions/plasma.desktop"),
            ("XDG_SESSION_DESKTOP", "KDE"),
            ("XDG_CURRENT_DESKTOP", "KDE"),
            ("XAUTHORITY", "/run/x"),
            ("XDG_CONFIG_DIRS", "/home/a/.config/kdedefaults:/etc/xdg"),
        ]);
        let changes = for_manager(&Values::new(), &manager, &Found::default(), &report());
        let mut after = manager.clone();
        apply(&changes, &mut after);
        let expected = values(&[
            ("XDG_CURRENT_DESKTOP", "Reika"),
            ("XDG_SESSION_TYPE", "wayland"),
            ("XDG_CONFIG_DIRS", "/usr/share/reika/xdg:/etc/xdg"),
            ("QT_QPA_PLATFORMTHEME", "xdgdesktopportal"),
            ("WAYLAND_DISPLAY", "wayland-1"),
            ("DISPLAY", ":0"),
        ]);
        assert_eq!(after, expected);
    }

    #[test]
    fn the_login_screens_names_do_not_matter() {
        let reference = for_manager(&Values::new(), &Values::new(), &Found::default(), &report());
        for login in [
            values(&[("DESKTOP_SESSION", "reika"), ("XDG_SESSION_DESKTOP", "reika")]),
            values(&[
                ("DESKTOP_SESSION", "/usr/share/wayland-sessions/reika.desktop"),
                ("XDG_SESSION_DESKTOP", "Reika"),
                ("XDG_SESSION_CLASS", "user"),
                ("XDG_CURRENT_DESKTOP", "Reika"),
            ]),
        ] {
            assert_eq!(
                for_manager(&login, &Values::new(), &Found::default(), &report()),
                reference
            );
            let names: Vec<OsString> = login.keys().map(Into::into).collect();
            let names = names.iter().map(OsString::as_os_str);
            let changes = for_compositor(&login, &Values::new(), &Found::default(), names);
            assert_eq!(changes["DESKTOP_SESSION"], None);
            assert_eq!(changes["XDG_SESSION_DESKTOP"], None);
            assert!(!changes.contains_key("XDG_SESSION_CLASS"));
        }
    }

    #[test]
    fn the_dark_folder_is_only_there_for_dark() {
        let both = format!("{CONFIG_DIR}:{DARK_DIR}:/a");
        for old in ["/a", both.as_str(), "/home/u/.config/kdedefaults:/a"] {
            let manager = values(&[("XDG_CONFIG_DIRS", old)]);
            for (dark, dirs) in [(true, both.clone()), (false, format!("{CONFIG_DIR}:/a"))] {
                let found = Found {
                    dark,
                    ..Found::default()
                };
                let mut services = manager.clone();
                apply(
                    &for_manager(&Values::new(), &manager, &found, &report()),
                    &mut services,
                );
                assert_eq!(services["XDG_CONFIG_DIRS"], dirs, "{old}");
                let changes = for_compositor(&Values::new(), &manager, &found, []);
                assert_eq!(changes["XDG_CONFIG_DIRS"], Some(dirs), "{old}");
            }
        }
    }

    #[test]
    fn menu_entries_come_first_and_only_once() {
        let found = Found {
            dark: false,
            data_dir: Some("/run/r".into()),
            dconf: false,
            locale: None,
        };
        for (old, new) in [
            ("", "/run/r:/usr/local/share:/usr/share"),
            ("/a:/b", "/run/r:/a:/b"),
            ("/a:/run/r:/b", "/run/r:/a:/b"),
        ] {
            let manager = values(&[("XDG_DATA_DIRS", old)]);
            let changes = for_manager(&Values::new(), &manager, &found, &report());
            assert_eq!(changes["XDG_DATA_DIRS"], Some(new.into()), "{old}");
            let changes = for_compositor(&Values::new(), &manager, &found, []);
            assert_eq!(changes["XDG_DATA_DIRS"], Some(new.into()), "{old}");
            let changes = for_manager(&Values::new(), &manager, &Found::default(), &report());
            assert!(!changes.contains_key("XDG_DATA_DIRS"));
        }
    }

    #[test]
    fn the_users_own_settings_win() {
        let set = values(&[("QT_QPA_PLATFORMTHEME", "qt6ct"), ("XDG_CONFIG_DIRS", "/a:/b")]);
        let empty = values(&[("QT_QPA_PLATFORMTHEME", ""), ("XDG_CONFIG_DIRS", "")]);
        let none = Values::new();
        for (login, manager, theme, dirs) in [
            (&set, &none, "qt6ct", "/usr/share/reika/xdg:/a:/b"),
            (&none, &set, "qt6ct", "/usr/share/reika/xdg:/a:/b"),
            (&empty, &set, "qt6ct", "/usr/share/reika/xdg:/a:/b"),
            (
                &empty,
                &empty,
                "xdgdesktopportal",
                "/usr/share/reika/xdg:/etc/xdg",
            ),
        ] {
            let mut services = manager.clone();
            apply(
                &for_manager(login, manager, &Found::default(), &report()),
                &mut services,
            );
            let mut programs = login.clone();
            apply(
                &for_compositor(login, manager, &Found::default(), []),
                &mut programs,
            );
            for after in [services, programs] {
                assert_eq!(after["QT_QPA_PLATFORMTHEME"], theme);
                assert_eq!(after["XDG_CONFIG_DIRS"], dirs);
            }
        }
    }

    #[test]
    fn everything_goes_back_to_what_it_was() {
        let earlier = values(&[
            ("PATH", "/bin"),
            ("KDE_FULL_SESSION", "true"),
            ("QT_IM_MODULES", "wayland;fcitx"),
            ("QT_QPA_PLATFORMTHEME", ""),
            ("DISPLAY", ":7"),
        ]);
        let login = values(&[("LANG", "C"), ("TERM", "linux")]);
        let changes = for_manager(&login, &earlier, &Found::default(), &report());
        let before = before(&changes, &earlier);
        let mut manager = earlier.clone();

        // Nothing was changed yet, or everything was.
        assert_eq!(back(&changes, &before, &manager), Changes::new());
        apply(&changes, &mut manager);
        assert_ne!(manager, earlier);
        apply(&back(&changes, &before, &manager), &mut manager);
        assert_eq!(manager, earlier);
        assert_eq!(back(&changes, &before, &manager), Changes::new(), "again");
    }

    #[test]
    fn what_others_changed_meanwhile_stays() {
        let earlier = values(&[("DISPLAY", ":7"), ("SAME", "1")]);
        let changes = for_manager(&values(&[("LANG", "C")]), &earlier, &Found::default(), &report());
        let before = before(&changes, &earlier);
        let mut manager = earlier.clone();
        apply(&changes, &mut manager);
        manager.insert("DISPLAY".into(), ":9".into());
        manager.insert("SAME".into(), "2".into());
        manager.insert("NEW".into(), "3".into());
        manager.remove("LANG");
        apply(&back(&changes, &before, &manager), &mut manager);
        let expected = values(&[("DISPLAY", ":9"), ("SAME", "2"), ("NEW", "3")]);
        assert_eq!(manager, expected);
    }
}
