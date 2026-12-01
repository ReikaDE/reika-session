// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Asks programs to end, before systemd ends their scopes.
//!
//! systemd sends SIGTERM to all of a scope at once. Chromium and Electron
//! abort if their helpers end before their main process does, also if that
//! was asked at the same time. They also move the main process, and only
//! that, to a scope of its own. So only the process at the top of each
//! program is asked, wherever it is, and ends its helpers itself.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    time::{Duration, Instant},
};

use crate::{
    files::log,
    sys::{self, Handle, Process},
};

/// How long a process has no parent here before it is asked, too. Its
/// parent may have asked it already, and a second signal can be fatal.
const ORPHAN: Duration = Duration::from_millis(500);
const STEP: Duration = Duration::from_millis(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    /// Of `reika-session run`, with the number of the process it was for.
    Own(u32),
    Autostart,
    /// Another program's scope. It can be another desktop's.
    Other,
}

fn unit(cgroup: &str) -> Option<Unit> {
    let name = cgroup.trim_end().split('/').find(|name| {
        name.starts_with("app-") && (name.ends_with(".scope") || name.ends_with("@autostart.service"))
    })?;
    let Some(name) = name.strip_suffix(".scope") else {
        return Some(Unit::Autostart);
    };
    let pid = name.rsplit_once('-').and_then(|(_, pid)| pid.parse().ok());
    Some(match pid {
        Some(pid) if name.starts_with("app-reika-") => Unit::Own(pid),
        _ => Unit::Other,
    })
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    process: Process,
    parent: u32,
    unit: Unit,
}

/// The parent, if the process is this user's.
fn parent(pid: u32) -> Option<u32> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let field = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name))?;
        line.split_whitespace().next()?.parse::<u32>().ok()
    };
    (field("Uid:")? == sys::user_id()).then(|| field("PPid:"))?
}

fn entry(pid: u32) -> Option<Entry> {
    let process = Process::of(pid)?;
    let unit = unit(&fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?)?;
    let parent = parent(pid)?;
    // Not another process with its number by now.
    (Process::of(pid) == Some(process)).then_some(Entry {
        process,
        parent,
        unit,
    })
}

fn entries() -> BTreeMap<u32, Entry> {
    let Ok(dir) = fs::read_dir("/proc") else {
        return BTreeMap::new();
    };
    dir.flatten()
        .filter_map(|file| file.file_name().to_str()?.parse().ok())
        .filter_map(|pid| Some((pid, entry(pid)?)))
        .collect()
}

/// The processes of this session's programs. One in another scope is only
/// among them if it is sure that it moved there: **a parent alone is not
/// enough,** as `reika-session run` may be typed in another desktop's
/// terminal. With `shared`, autostart is the other desktop's.
fn ours(entries: &BTreeMap<u32, Entry>, shared: bool) -> BTreeSet<u32> {
    let mut ours: BTreeSet<u32> = entries
        .iter()
        .filter(|(_, entry)| match entry.unit {
            Unit::Own(_) => true,
            Unit::Autostart => !shared,
            Unit::Other => false,
        })
        .map(|(pid, _)| *pid)
        .collect();
    loop {
        let moved: Vec<u32> = entries
            .iter()
            .filter(|(pid, entry)| entry.unit == Unit::Other && !ours.contains(pid))
            .filter(|(pid, entry)| {
                ours.contains(&entry.parent)
                    || ours.iter().filter_map(|child| entries.get(child)).any(|child| {
                        child.parent == **pid
                            && match child.unit {
                                // The scope was made for this process.
                                Unit::Own(first) => first == **pid,
                                // Only systemd starts processes there.
                                Unit::Autostart => true,
                                Unit::Other => false,
                            }
                    })
            })
            .map(|(pid, _)| *pid)
            .collect();
        if moved.is_empty() {
            return ours;
        }
        ours.extend(moved);
    }
}

struct Program {
    handle: Handle,
    /// In a scope that systemd is not asked to end.
    moved: bool,
    asked: bool,
    orphan: Option<Instant>,
}

/// Asks the programs, and waits until they have ended, or the time is
/// over. systemd ends the rest, but not what moved away: that is killed.
pub fn end(shared: bool, time: Duration) {
    let end = Instant::now() + time;
    let entries = entries();
    let mut left: BTreeMap<u32, Program> = ours(&entries, shared)
        .into_iter()
        .filter_map(|pid| {
            let entry = entries.get(&pid)?;
            let program = Program {
                handle: entry.process.open()?,
                moved: entry.unit == Unit::Other,
                asked: false,
                orphan: None,
            };
            Some((pid, program))
        })
        .collect();
    let mut first = true;
    loop {
        left.retain(|_, program| !program.handle.wait(Duration::ZERO));
        let now = Instant::now();
        if left.is_empty() || now >= end {
            break;
        }
        let pids: BTreeSet<u32> = left.keys().copied().collect();
        for (pid, program) in &mut left {
            if program.asked || parent(*pid).is_none_or(|parent| pids.contains(&parent)) {
                continue;
            }
            let orphan = *program.orphan.get_or_insert(now);
            if first || now.duration_since(orphan) >= ORPHAN {
                program.handle.ask();
                program.asked = true;
            }
        }
        first = false;
        std::thread::sleep(STEP);
    }
    for (pid, program) in left.iter().filter(|(_, program)| program.moved) {
        log(&format!("process {pid} did not end in time, and is killed"));
        program.handle.kill();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ours_of(list: &[(u32, u32, &str)], shared: bool) -> Vec<u32> {
        let process = Process::of(std::process::id()).unwrap();
        let entries = list
            .iter()
            .filter_map(|(pid, parent, cgroup)| {
                let (parent, unit) = (*parent, unit(cgroup)?);
                Some((
                    *pid,
                    Entry {
                        process,
                        parent,
                        unit,
                    },
                ))
            })
            .collect();
        ours(&entries, shared).into_iter().collect()
    }

    #[test]
    fn units_are_told_apart() {
        let app = "0::/user.slice/user@1000.service/app.slice";
        assert_eq!(
            unit(&format!("{app}/app-reika-sh-12.scope\n")),
            Some(Unit::Own(12))
        );
        assert_eq!(
            unit(&format!("{app}/app-reika-a-12.scope/below\n")),
            Some(Unit::Own(12))
        );
        assert_eq!(
            unit(&format!("{app}/app-x@autostart.service\n")),
            Some(Unit::Autostart)
        );
        assert_eq!(
            unit(&format!("{app}/app-org.kde.konsole-12.scope\n")),
            Some(Unit::Other)
        );
        assert_eq!(unit(&format!("{app}/app-reika-x.scope\n")), Some(Unit::Other));
        assert_eq!(unit(&format!("{app}/app-org.kde.kate@12.service\n")), None);
        assert_eq!(unit(&format!("{app}/app-dbus.slice/x.service\n")), None);
        assert_eq!(unit("0::/user.slice/session-3.scope\n"), None);
    }

    #[test]
    fn a_main_process_that_moved_is_found() {
        // Started by `reika-session run`, also with "reika" in its name.
        for scope in ["/app-other-10.scope", r"/app-reika\x2dthing-10.scope"] {
            let list = [
                (10, 5, scope),
                (11, 10, "/app-reika-x-10.scope"),
                (12, 11, "/app-reika-x-10.scope"),
            ];
            assert_eq!(ours_of(&list, false), [10, 11, 12]);
            assert_eq!(ours_of(&list, true), [10, 11, 12]);
        }
        // By a script or a terminal, without helpers of its own.
        let list = [(10, 5, "/app-reika-sh-10.scope"), (11, 10, "/app-other-11.scope")];
        assert_eq!(ours_of(&list, true), [10, 11]);
        // From autostart, which can be another desktop's.
        let list = [
            (10, 1, "/app-other-10.scope"),
            (11, 10, "/app-x@autostart.service"),
        ];
        assert_eq!(ours_of(&list, false), [10, 11]);
        assert!(ours_of(&list, true).is_empty());
    }

    #[test]
    fn other_programs_are_left_alone() {
        // `reika-session run` in another desktop's terminal.
        let list = [
            (10, 1, "/app-org.kde.konsole-10.scope"),
            (11, 10, "/app-org.kde.konsole-10.scope"),
            (12, 11, "/app-reika-x-12.scope"),
            (13, 1, "/app-org.kde.kate-13.scope"),
            (14, 13, "/app-org.kde.kate-13.scope"),
            (15, 11, "/session-3.scope"),
        ];
        assert_eq!(ours_of(&list, false), [12]);
        assert_eq!(ours_of(&list, true), [12]);
    }
}
