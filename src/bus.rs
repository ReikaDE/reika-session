// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The user's systemd, D-Bus, and notifications; and logind, through
//! `loginctl`. Every call has a time limit. Values are sent over D-Bus and
//! never as arguments, which other users could read.

use std::{
    collections::HashMap,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use dbus::{
    arg::{RefArg, Variant},
    blocking::{Connection, Proxy, stdintf::org_freedesktop_dbus::Properties},
    channel::Channel,
};

use crate::environment::{Changes, Values};

const CALL: Duration = Duration::from_secs(5);
const STEP: Duration = Duration::from_millis(50);

const SYSTEMD: &str = "org.freedesktop.systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const NOTIFICATIONS: &str = "org.freedesktop.Notifications";

type Property<'a> = (&'a str, Variant<Box<dyn RefArg>>);
type ListedUnit = (
    String,
    String,
    String,
    String,
    String,
    String,
    dbus::Path<'static>,
    u32,
    String,
    dbus::Path<'static>,
);
type Job = (
    u32,
    String,
    String,
    String,
    dbus::Path<'static>,
    dbus::Path<'static>,
);

/// Who has the Secret Service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretService {
    None,
    KWallet { open: bool },
    Other,
}

pub struct Bus(Connection);

fn property<'a, T: RefArg + 'static>(name: &'a str, value: T) -> Property<'a> {
    (name, Variant(Box::new(value)))
}

impl Bus {
    /// The bus of the user's systemd, whatever the environment says.
    pub fn connect(runtime_dir: &Path) -> Result<Bus, String> {
        let address = format!("unix:path={}", runtime_dir.join("bus").display());
        let connect = || {
            let mut channel = Channel::open_private(&address)?;
            channel.register()?;
            Ok(Bus(channel.into()))
        };
        connect().map_err(|e: dbus::Error| format!("no connection to the user's D-Bus: {e}"))
    }

    fn manager(&self) -> Proxy<'_, &Connection> {
        self.0.with_proxy(SYSTEMD, "/org/freedesktop/systemd1", CALL)
    }

    pub fn environment(&self) -> Result<Values, String> {
        let list: Vec<String> = self
            .manager()
            .get(MANAGER, "Environment")
            .map_err(|e| format!("reading systemd's environment: {e}"))?;
        let split = |v: String| v.split_once('=').map(|(n, v)| (n.to_owned(), v.to_owned()));
        Ok(list.into_iter().filter_map(split).collect())
    }

    /// Applies all changes in one step, or none.
    pub fn change_environment(&self, changes: &Changes) -> Result<(), String> {
        let (mut unset, mut set) = (Vec::new(), Vec::new());
        for (name, value) in changes {
            match value {
                Some(value) => set.push(format!("{name}={value}")),
                None => unset.push(name.as_str()),
            }
        }
        // The message could have a value in it.
        let error = |e: dbus::Error| format!("changing systemd's environment: {}", e.name().unwrap_or("?"));
        self.manager()
            .method_call::<(), _, _, _>(MANAGER, "UnsetAndSetEnvironment", (unset, set))
            .map_err(error)
    }

    fn active_state(&self, unit: &str) -> Result<String, String> {
        let error = |e: dbus::Error| format!("looking at {unit}: {e}");
        let (path,): (dbus::Path,) = self
            .manager()
            .method_call(MANAGER, "LoadUnit", (unit,))
            .map_err(error)?;
        let proxy = self.0.with_proxy(SYSTEMD, path, CALL);
        proxy.get(UNIT, "ActiveState").map_err(error)
    }

    /// Running, starting, or stopping.
    pub fn is_active(&self, unit: &str) -> Result<bool, String> {
        Ok(!matches!(
            self.active_state(unit)?.as_str(),
            "inactive" | "failed"
        ))
    }

    /// Units that are loaded and not stopped.
    pub fn active_units(&self, patterns: &[&str]) -> Result<Vec<String>, String> {
        let states: Vec<&str> = vec!["active", "activating", "reloading", "deactivating"];
        let (units,): (Vec<ListedUnit>,) = self
            .manager()
            .method_call(MANAGER, "ListUnitsByPatterns", (states, patterns.to_vec()))
            .map_err(|e| format!("listing units: {e}"))?;
        Ok(units.into_iter().map(|unit| unit.0).collect())
    }

    /// Starts a unit, and waits until it is active.
    pub fn start(
        &self,
        unit: &str,
        time: Duration,
        mut interrupted: impl FnMut() -> bool,
    ) -> Result<(), String> {
        let end = Instant::now() + time;
        self.manager()
            .method_call::<(dbus::Path,), _, _, _>(MANAGER, "StartUnit", (unit, "replace"))
            .map_err(|e| format!("starting {unit}: {e}"))?;
        loop {
            match self.active_state(unit)?.as_str() {
                "active" => return Ok(()),
                "failed" => return Err(format!("{unit} failed")),
                _ if interrupted() => return Err("interrupted".into()),
                _ if Instant::now() >= end => return Err(format!("{unit} did not start in time")),
                _ => std::thread::sleep(STEP),
            }
        }
    }

    /// Stops units, and what stops with them, until `end`. Returns the
    /// units that are still there. systemd goes on stopping those.
    pub fn stop(&self, units: &[String], end: Instant) -> Vec<String> {
        for unit in units {
            // One that is gone by now needs nothing.
            let _ =
                self.manager()
                    .method_call::<(dbus::Path,), _, _, _>(MANAGER, "StopUnit", (unit, "replace"));
        }
        loop {
            let left: Vec<String> = units
                .iter()
                .filter(|unit| self.is_active(unit).unwrap_or(false))
                .cloned()
                .collect();
            if left.is_empty() && !self.stopping() || Instant::now() >= end {
                return left;
            }
            std::thread::sleep(STEP);
        }
    }

    /// Whether anything is being stopped: services stop with their target,
    /// but a target does not wait for them.
    fn stopping(&self) -> bool {
        let jobs: Result<(Vec<Job>,), dbus::Error> = self.manager().method_call(MANAGER, "ListJobs", ());
        jobs.is_ok_and(|(jobs,)| jobs.iter().any(|job| job.2 == "stop"))
    }

    pub fn kill(&self, unit: &str) {
        let arguments = (unit, "all", libc::SIGKILL);
        let _ = self
            .manager()
            .method_call::<(), _, _, _>(MANAGER, "KillUnit", arguments);
    }

    fn start_transient(&self, name: &str, properties: Vec<Property>) -> Result<(), String> {
        let others: Vec<(&str, Vec<Property>)> = Vec::new();
        self.manager()
            .method_call::<(dbus::Path,), _, _, _>(
                MANAGER,
                "StartTransientUnit",
                (name, "fail", properties, others),
            )
            .map(drop)
            .map_err(|e| format!("starting {name}: {e}"))
    }

    /// Moves a process to a scope of its own, which logging out ends.
    pub fn start_scope(&self, name: &str, pid: u32, stop: Duration) -> Result<(), String> {
        let properties = vec![
            property("PIDs", vec![pid]),
            property("Slice", "app.slice".to_string()),
            property("CollectMode", "inactive-or-failed".to_string()),
            property("TimeoutStopUSec", stop.as_micros() as u64),
        ];
        self.start_transient(name, properties)
    }

    /// Starts a service that is not part of the graphical session.
    pub fn start_service(&self, name: &str, command: &[String]) -> Result<(), String> {
        let Some(program) = command.first() else {
            return Err("no command".into());
        };
        let start: Vec<(String, Vec<String>, bool)> = vec![(program.clone(), command.to_vec(), false)];
        let properties = vec![
            property("Description", "Cleans up after a Reika session".to_string()),
            property("CollectMode", "inactive-or-failed".to_string()),
            property("Type", "exec".to_string()),
            property("ExecStart", start),
        ];
        self.start_transient(name, properties)
    }

    /// The unit of the process that has a name on the bus, if any.
    pub fn unit_of_name(&self, name: &str) -> Option<String> {
        const BUS: &str = "org.freedesktop.DBus";
        let bus = self.0.with_proxy(BUS, "/org/freedesktop/DBus", CALL);
        let (pid,): (u32,) = bus.method_call(BUS, "GetConnectionUnixProcessID", (name,)).ok()?;
        let (path,): (dbus::Path,) = self.manager().method_call(MANAGER, "GetUnitByPID", (pid,)).ok()?;
        let unit = self.0.with_proxy(SYSTEMD, path, CALL);
        unit.get(UNIT, "Id").ok()
    }

    /// Who has the Secret Service now. **This never starts one:** it only
    /// talks to the connection that has the name, and not to the name,
    /// for which D-Bus could start GNOME Keyring.
    pub fn secret_service(&self) -> Result<SecretService, String> {
        const BUS: &str = "org.freedesktop.DBus";
        const SERVICE: &str = "org.freedesktop.Secret.Service";
        const COLLECTION: &str = "org.freedesktop.Secret.Collection";
        let error = |e: dbus::Error| format!("looking at the Secret Service: {}", e.name().unwrap_or("?"));
        let time = Duration::from_secs(1);
        let bus = self.0.with_proxy(BUS, "/org/freedesktop/DBus", time);
        let owner: Result<(String,), _> = bus.method_call(BUS, "GetNameOwner", ("org.freedesktop.secrets",));
        let owner = match owner {
            Ok((owner,)) => owner,
            Err(e) if e.name() == Some("org.freedesktop.DBus.Error.NameHasNoOwner") => {
                return Ok(SecretService::None);
            }
            Err(e) => return Err(error(e)),
        };
        let (pid,): (u32,) = bus
            .method_call(BUS, "GetConnectionUnixProcessID", (&owner,))
            .map_err(error)?;
        let program = std::fs::read_link(format!("/proc/{pid}/exe"));
        let program = program.map_err(|e| format!("the Secret Service's program: {e}"))?;
        // Also if it was updated while it runs.
        let name = program.file_name().unwrap_or_default().to_string_lossy();
        if name.trim_end_matches(" (deleted)") != "ksecretd" {
            return Ok(SecretService::Other);
        }
        let service = self.0.with_proxy(&owner, "/org/freedesktop/secrets", time);
        let (default,): (dbus::Path,) = service
            .method_call(SERVICE, "ReadAlias", ("default",))
            .map_err(error)?;
        if &*default == "/" {
            return Ok(SecretService::KWallet { open: false });
        }
        let collection = self.0.with_proxy(&owner, default, time);
        let locked: bool = collection.get(COLLECTION, "Locked").map_err(error)?;
        Ok(SecretService::KWallet { open: !locked })
    }

    /// Forgets that units failed, and how often they were started.
    pub fn reset_failed(&self, units: &[&str]) {
        for unit in units {
            // One that is not loaded has nothing to forget.
            let _ = self
                .manager()
                .method_call::<(), _, _, _>(MANAGER, "ResetFailedUnit", (unit,));
        }
    }

    /// Shows a notification, in place of `replaces` (0: none). It stays
    /// until it is closed.
    pub fn notify(&self, replaces: u32, title: &str, text: &str) -> Result<u32, String> {
        let time = Duration::from_secs(1);
        let proxy = self
            .0
            .with_proxy(NOTIFICATIONS, "/org/freedesktop/Notifications", time);
        let hints: HashMap<&str, Variant<Box<dyn RefArg>>> = HashMap::from([property("urgency", 2u8)]);
        let actions: Vec<&str> = Vec::new();
        let arguments = ("Reika", replaces, "", title, text, actions, hints, 0i32);
        // The message could have a title in it.
        let error = |e: dbus::Error| format!("no notification: {}", e.name().unwrap_or("?"));
        let (id,): (u32,) = proxy
            .method_call(NOTIFICATIONS, "Notify", arguments)
            .map_err(error)?;
        Ok(id)
    }

    pub fn close_notification(&self, id: u32) {
        let time = Duration::from_secs(1);
        let proxy = self
            .0
            .with_proxy(NOTIFICATIONS, "/org/freedesktop/Notifications", time);
        let _ = proxy.method_call::<(), _, _, _>(NOTIFICATIONS, "CloseNotification", (id,));
    }
}

/// Runs `loginctl`, for at most `CALL`.
fn loginctl(arguments: &[&str]) -> Result<String, String> {
    let mut child = Command::new("loginctl")
        .args(arguments)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("loginctl: {e}"))?;
    let end = Instant::now() + CALL;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("loginctl did not answer".into());
            }
        }
    }
    // What it prints here is far less than a pipe holds.
    let output = child.wait_with_output().map_err(|e| format!("loginctl: {e}"))?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        false => Err(format!("loginctl failed ({})", output.status)),
    }
}

/// Another graphical login of this user than `own`, if there is one.
pub fn other_login(own: Option<&str>) -> Result<Option<String>, String> {
    let user = crate::sys::user_id().to_string();
    let look = || {
        let sessions = loginctl(&["show-user", &user, "--property=Sessions", "--value"])?;
        for id in sessions.split_whitespace().filter(|id| Some(*id) != own) {
            let text = loginctl(&[
                "show-session",
                id,
                "--property=Type",
                "--property=Class",
                "--property=State",
            ])?;
            if graphical(&text)? {
                return Ok(Some(id.to_owned()));
            }
        }
        Ok(None)
    };
    // One may end while this looks, which is an error.
    (0..2).find_map(|_| look().ok()).map_or_else(look, Ok)
}

/// Whether a login is a desktop, going by its properties.
fn graphical(text: &str) -> Result<bool, String> {
    let value = |name: &str| {
        let find = |line: &str| Some(line.strip_prefix(name)?.strip_prefix('=')?.to_owned());
        let value = text.lines().find_map(find).filter(|v| !v.is_empty());
        value.ok_or_else(|| format!("loginctl does not say a login's {name}"))
    };
    let (kind, class, state) = (value("Type")?, value("Class")?, value("State")?);
    let desktop = matches!(kind.as_str(), "wayland" | "x11" | "mir");
    Ok(desktop && class.starts_with("user") && state != "closing")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktops_count_and_consoles_do_not() {
        let login = |t: &str, c: &str, s: &str| graphical(&format!("Type={t}\nClass={c}\nState={s}\n"));
        assert_eq!(login("wayland", "user", "active"), Ok(true));
        assert_eq!(login("x11", "user", "online"), Ok(true));
        assert_eq!(login("wayland", "user-early", "active"), Ok(true));
        assert_eq!(login("wayland", "user", "closing"), Ok(false));
        assert_eq!(login("wayland", "greeter", "active"), Ok(false));
        assert_eq!(login("wayland", "manager", "active"), Ok(false));
        assert_eq!(login("tty", "user", "active"), Ok(false));
        assert_eq!(login("unspecified", "user", "active"), Ok(false));
        assert!(login("", "user", "active").is_err());
        assert!(graphical("").is_err());
    }
}
