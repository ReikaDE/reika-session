// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The user's systemd, D-Bus, and notifications; and logind, through
//! `loginctl`. Every call has a time limit. Values are sent over D-Bus and
//! never as arguments, which other users could read.

use std::{
    collections::HashMap,
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use dbus::{
    arg::{RefArg, Variant},
    blocking::{Connection, Proxy, stdintf::org_freedesktop_dbus::Properties},
    channel::Channel,
    message::MatchRule,
};

use crate::environment::{Changes, Values};

const CALL: Duration = Duration::from_secs(5);
/// How long systemd may take to read its units again.
const RELOAD: Duration = Duration::from_secs(30);
const STEP: Duration = Duration::from_millis(50);

const SYSTEMD: &str = "org.freedesktop.systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SECRETS_PATH: &str = "/org/freedesktop/secrets";
const SECRET_SERVICE: &str = "org.freedesktop.Secret.Service";
/// How long the Secret Service may take to answer.
const SECRETS: Duration = Duration::from_secs(1);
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

fn secrets_error(error: dbus::Error) -> String {
    // The message could have something secret in it.
    format!("looking at the Secret Service: {}", error.name().unwrap_or("?"))
}

/// Which program keeps the passwords.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store {
    GnomeKeyring,
    KWallet,
}

impl Store {
    /// For the log.
    pub fn name(self) -> &'static str {
        match self {
            Store::GnomeKeyring => "keyring",
            Store::KWallet => "wallet",
        }
    }
}

/// GNOME Keyring or KWallet, or what is there instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keyring {
    Open(Store),
    Locked(Locked),
    /// It has no default keyring or wallet.
    Missing(Store),
    NotRunning,
    Other,
}

/// A locked keyring or closed wallet, and the connection that has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locked {
    owner: String,
    path: dbus::Path<'static>,
    pub store: Store,
}

/// What `Bus::unlock` says when the time is over.
pub const NO_ANSWER: &str = "no answer in time";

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

    /// The connection that has the Secret Service, and its program's name.
    /// **This never starts one:** callers only talk to this connection and
    /// not to the name, for which D-Bus could start GNOME Keyring.
    fn secrets_owner(&self) -> Result<Option<(String, String)>, String> {
        const BUS: &str = "org.freedesktop.DBus";
        let bus = self.0.with_proxy(BUS, "/org/freedesktop/DBus", SECRETS);
        let owner: Result<(String,), _> = bus.method_call(BUS, "GetNameOwner", ("org.freedesktop.secrets",));
        let owner = match owner {
            Ok((owner,)) => owner,
            Err(e) if e.name() == Some("org.freedesktop.DBus.Error.NameHasNoOwner") => return Ok(None),
            Err(e) => return Err(secrets_error(e)),
        };
        let (pid,): (u32,) = bus
            .method_call(BUS, "GetConnectionUnixProcessID", (&owner,))
            .map_err(secrets_error)?;
        let program = match std::fs::read_link(format!("/proc/{pid}/exe")) {
            Ok(program) => program,
            // It has just ended, and its name will be free.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("the Secret Service's program: {e}")),
        };
        // Also if it was updated while it runs.
        let name = program.file_name().unwrap_or_default().to_string_lossy();
        let name = name.trim_end_matches(" (deleted)").to_string();
        Ok(Some((owner, name)))
    }

    /// The default collection, if there is one, and whether it is locked.
    fn default_collection(&self, owner: &str) -> Result<Option<(dbus::Path<'static>, bool)>, String> {
        let service = self.0.with_proxy(owner, SECRETS_PATH, SECRETS);
        let (path,): (dbus::Path<'static>,) = service
            .method_call(SECRET_SERVICE, "ReadAlias", ("default",))
            .map_err(secrets_error)?;
        if &*path == "/" {
            return Ok(None);
        }
        let collection = self.0.with_proxy(owner, &path, SECRETS);
        let locked = collection.get("org.freedesktop.Secret.Collection", "Locked");
        Ok(Some((path, locked.map_err(secrets_error)?)))
    }

    /// Who has the Secret Service now, and whether KWallet is open.
    pub fn secret_service(&self) -> Result<SecretService, String> {
        Ok(match self.secrets_owner()? {
            None => SecretService::None,
            Some((owner, name)) if name == "ksecretd" => {
                let collection = self.default_collection(&owner)?;
                let open = collection.is_some_and(|(_, locked)| !locked);
                SecretService::KWallet { open }
            }
            Some(_) => SecretService::Other,
        })
    }

    /// Whether GNOME Keyring or KWallet can be used now.
    pub fn keyring(&self) -> Result<Keyring, String> {
        let store = match self.secrets_owner()? {
            None => return Ok(Keyring::NotRunning),
            Some((owner, name)) if name == "gnome-keyring-daemon" => (owner, Store::GnomeKeyring),
            Some((owner, name)) if name == "ksecretd" => (owner, Store::KWallet),
            Some(_) => return Ok(Keyring::Other),
        };
        let (owner, store) = store;
        Ok(match self.default_collection(&owner)? {
            None => Keyring::Missing(store),
            Some((_, false)) => Keyring::Open(store),
            Some((path, true)) => Keyring::Locked(Locked { owner, path, store }),
        })
    }

    /// Asks for the password of a locked keyring, and waits for the answer
    /// until `end`. Only looking again shows whether it is unlocked.
    pub fn unlock(&self, locked: &Locked, end: Instant) -> Result<(), String> {
        const PROMPT: &str = "org.freedesktop.Secret.Prompt";
        let service = self.0.with_proxy(&*locked.owner, SECRETS_PATH, SECRETS);
        let (_, prompt): (Vec<dbus::Path<'static>>, dbus::Path<'static>) = service
            .method_call(SECRET_SERVICE, "Unlock", (vec![locked.path.clone()],))
            .map_err(secrets_error)?;
        if &*prompt == "/" {
            return Ok(());
        }
        let done = Arc::new(AtomicBool::new(false));
        let completed = done.clone();
        // Before it is shown, so that no answer is missed.
        let rule = MatchRule::new_signal(PROMPT, "Completed")
            .with_sender(locked.owner.clone())
            .with_path(prompt.clone());
        let token = self
            .0
            .add_match(rule, move |_: (), _, _| {
                completed.store(true, Ordering::Relaxed);
                false
            })
            .map_err(secrets_error)?;
        let shown = self.0.with_proxy(&*locked.owner, &prompt, SECRETS);
        let mut result = shown
            .method_call::<(), _, _, _>(PROMPT, "Prompt", ("",))
            .map_err(secrets_error);
        let mut unlocked = false;
        while result.is_ok() && !done.load(Ordering::Relaxed) {
            result = match self.0.process(Duration::from_millis(200)) {
                Err(e) => Err(secrets_error(e)),
                Ok(_) if done.load(Ordering::Relaxed) => Ok(()),
                Ok(_) if Instant::now() >= end => {
                    // GNOME Keyring cannot close its window: it stays
                    // until it is answered. KWallet's may too.
                    let _ = shown.method_call::<(), _, _, _>(PROMPT, "Dismiss", ());
                    Err(NO_ANSWER.into())
                }
                Ok(_) => match self.secrets_owner() {
                    Ok(Some((owner, _))) if owner == locked.owner => {
                        // Unlocked some other way, such as an earlier prompt
                        // that stayed: this one is only waiting behind it.
                        if self
                            .default_collection(&owner)
                            .is_ok_and(|c| c == Some((locked.path.clone(), false)))
                        {
                            unlocked = true;
                        }
                        Ok(())
                    }
                    Ok(_) => Err("it ended".into()),
                    Err(e) => Err(e),
                },
            };
            if unlocked && result.is_ok() {
                // Its own answer may be on the way.
                let wait = Instant::now() + Duration::from_millis(500);
                while !done.load(Ordering::Relaxed)
                    && Instant::now() < wait
                    && self.0.process(Duration::from_millis(100)).is_ok()
                {}
                if !done.load(Ordering::Relaxed) {
                    let _ = shown.method_call::<(), _, _, _>(PROMPT, "Dismiss", ());
                }
                break;
            }
        }
        if !done.load(Ordering::Relaxed) {
            let _ = self.0.remove_match(token);
        }
        result
    }

    /// Has systemd read its units again, and run its generators. Returns
    /// when it has.
    pub fn reload(&self) -> Result<(), String> {
        self.0
            .with_proxy(SYSTEMD, "/org/freedesktop/systemd1", RELOAD)
            .method_call::<(), _, _, _>(MANAGER, "Reload", ())
            .map_err(|e| format!("reloading systemd's units: {e}"))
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

    /// Shows an urgent notification as soon as there is a notification
    /// service, trying until `limit`: one that D-Bus starts can take a
    /// moment, and one that the graphical session starts can come later.
    pub fn notify_within(dir: &Path, title: &str, text: &str, limit: Duration) -> Result<(), String> {
        let end = Instant::now() + limit;
        loop {
            match Bus::connect(dir).and_then(|bus| bus.notify(0, title, text)) {
                Ok(_) => return Ok(()),
                Err(e) if Instant::now() >= end => return Err(e),
                Err(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        }
    }

    /// Shows a notification that is not urgent.
    pub fn inform(&self, title: &str, text: &str) -> Result<(), String> {
        let time = Duration::from_secs(1);
        let proxy = self
            .0
            .with_proxy(NOTIFICATIONS, "/org/freedesktop/Notifications", time);
        let hints: HashMap<&str, Variant<Box<dyn RefArg>>> = HashMap::from([property("urgency", 1u8)]);
        let actions: Vec<&str> = Vec::new();
        let arguments = ("Reika", 0u32, "", title, text, actions, hints, -1i32);
        let error = |e: dbus::Error| format!("no notification: {}", e.name().unwrap_or("?"));
        proxy
            .method_call::<(u32,), _, _, _>(NOTIFICATIONS, "Notify", arguments)
            .map(|_| ())
            .map_err(error)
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
    output("loginctl", arguments, CALL)
}

/// Asks logind to restart, shut down, or suspend (`systemctl VERB`;
/// `loginctl` has no such verbs). It respects other users' logins and
/// inhibitors, and asks for no password.
pub fn logind(verb: &str) -> Result<(), String> {
    // Its message says why it refused, and has no secret.
    output_and_errors("systemctl", &["--no-ask-password", verb], CALL, true).map(drop)
}

/// Whether the user prefers dark programs, read through the dconf profile
/// that programs will get. Not if that cannot be found out quickly, such as
/// without GTK's settings.
pub fn prefers_dark(profile: Option<&str>) -> bool {
    let arguments = ["get", "org.gnome.desktop.interface", "color-scheme"];
    let mut command = Command::new("gsettings");
    command.args(arguments);
    match profile {
        Some(profile) => command.env("DCONF_PROFILE", profile),
        None => command.env_remove("DCONF_PROFILE"),
    };
    command_output(command, Duration::from_secs(1)).is_ok_and(|v| v.trim() == "'prefer-dark'")
}

/// What a program prints, which must be less than a pipe holds.
fn output(program: &str, arguments: &[&str], time: Duration) -> Result<String, String> {
    output_and_errors(program, arguments, time, false)
}

/// The same; with `errors`, a failure has the first line of what the
/// program wrote to stderr.
fn output_and_errors(
    program: &str,
    arguments: &[&str],
    time: Duration,
    errors: bool,
) -> Result<String, String> {
    let mut command = Command::new(program);
    command.args(arguments);
    command_output_and_errors(command, time, errors)
}

/// What a prepared command prints, as `output` does.
fn command_output(command: Command, time: Duration) -> Result<String, String> {
    command_output_and_errors(command, time, false)
}

fn command_output_and_errors(mut command: Command, time: Duration, errors: bool) -> Result<String, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let stderr = if errors { Stdio::piped() } else { Stdio::null() };
    let mut child = command
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(stderr)
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;
    let end = Instant::now() + time;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{program} did not answer"));
            }
        }
    }
    let output = child.wait_with_output().map_err(|e| format!("{program}: {e}"))?;
    match output.status.success() {
        true => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        false => {
            let said = String::from_utf8_lossy(&output.stderr);
            let said = said.lines().next().map(str::trim).filter(|l| !l.is_empty());
            let said = said.map(|l| format!(": {}", l.chars().take(200).collect::<String>()));
            Err(format!(
                "{program} failed ({}){}",
                output.status,
                said.unwrap_or_default()
            ))
        }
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
