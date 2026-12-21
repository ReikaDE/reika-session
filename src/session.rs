// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Starting, running, and ending the session, and cleaning up after one
//! that crashed. Ending and cleaning up are the same code (`put_back`).
//!
//! **Start:** refuse beside another desktop of this user; clean up what a
//! crash left; stop old portals; start the compositor, and wait until it is
//! ready; pass the environment on; start `reika-session.target`. If a step
//! fails, everything is undone, and the login screen comes back.
//!
//! **End:** stop the target, the graphical session, and the programs'
//! scopes; end the compositor; stop the portals and what else has Reika's
//! settings; put the environment back, and check it.
//!
//! A small service of the user's systemd (`cleanup --wait`) waits for the
//! session's lock, which the kernel frees if the session dies.

use std::{
    ffi::OsString,
    fs::File,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    process::{Child, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

use crate::{
    autostart,
    bus::{self, Bus},
    control::{self, Asked, Control},
    entries,
    environment::{self, Changes, Found},
    files::{self, Files, State, log},
    locale,
    logout::{Effect, Input, Logout, Then},
    programs, scope,
    sys::{self, Handle, Process, Received, Signals},
    wire::{Event, Request},
    words::Language,
};

pub const TARGET: &str = "reika-session.target";
const GRAPHICAL: &str = "graphical-session.target";
const GRAPHICAL_PRE: &str = "graphical-session-pre.target";
const PORTALS: [&str; 2] = ["xdg-desktop-portal*.service", "*-xdg-desktop-portal-*.service"];
/// What can have failed as the compositor went away. The next login must
/// not start with that.
const BRIDGES: [&str; 9] = [
    "reika-wallet.service",
    "reika-wallet-warning.service",
    "reika-tray.service",
    "reika-shell.service",
    "reika-shell-gave-up.service",
    "reika-waybar.service",
    "reika-idle.service",
    "reika-polkit-agent.service",
    "mako.service",
];
pub const KDED: &str = "org.kde.kded6";

/// How long the compositor may take to be ready.
const READY: Duration = Duration::from_secs(15);
/// How long a compositor that closed its connection may take to end.
const CLOSING: Duration = Duration::from_millis(500);
/// How many lock commands may wait for the compositor.
const LOCKING: usize = 4;
const TARGET_START: Duration = Duration::from_secs(30);
/// How long units and programs may take to end, all together.
const UNITS: Duration = Duration::from_secs(10);
/// How much of that programs have before systemd ends the rest.
const PROGRAMS: Duration = Duration::from_secs(7);
/// How long the compositor may take after that.
const COMPOSITOR: Duration = Duration::from_secs(10);
const PORTALS_STOP: Duration = Duration::from_secs(5);
/// How long a new session waits for a cleanup.
const CLEANUP: Duration = Duration::from_secs(40);

/// The hidden command that becomes the compositor (`hold`).
pub const HOLD: &str = "hold-compositor";

fn own_login() -> Option<String> {
    std::env::var("XDG_SESSION_ID").ok().filter(|id| !id.is_empty())
}

/// Why the graphical session of the user's systemd is not the one that
/// `state` is about, if it is not.
fn other_graphical(bus: &Bus, state: Option<&State>) -> Result<Option<String>, String> {
    if !bus.is_active(GRAPHICAL)? {
        return Ok(None);
    }
    let environment = bus.environment()?;
    let desktop = environment.get("XDG_CURRENT_DESKTOP").map(String::as_str);
    let ours = state.is_some_and(|s| !s.changes.is_empty()) && desktop == Some(environment::DESKTOP);
    Ok((!ours).then(|| format!("{GRAPHICAL} is active")))
}

fn other_desktop(bus: &Bus, own: Option<&str>, state: Option<&State>) -> Result<Option<String>, String> {
    if let Some(id) = bus::other_login(own)? {
        return Ok(Some(format!("login {id} is a desktop")));
    }
    other_graphical(bus, state)
}

/// Ends everything that `state` is about, and puts everything back. Doing
/// this again changes nothing. `shared`: another desktop uses the user's
/// systemd by now, so only what is Reika's own is ended, and the state is
/// kept for later.
fn put_back(files: &Files, state: &State, compositor: Option<&Handle>, shared: bool) -> Result<(), String> {
    let mut problems = Vec::new();
    let bus = Bus::connect(files.dir());
    let end = Instant::now() + UNITS;
    programs::end(shared, PROGRAMS);
    sys::step("programs-ended");
    if let Ok(bus) = &bus {
        let mut patterns = vec![TARGET, scope::PATTERN];
        if !shared {
            patterns.extend([GRAPHICAL, GRAPHICAL_PRE]);
        }
        let units = bus.active_units(&patterns).unwrap_or_else(|e| {
            problems.push(e);
            Vec::new()
        });
        for unit in bus.stop(&units, end) {
            log(&format!("{unit} did not end in time"));
            if unit.ends_with(".scope") {
                bus.kill(&unit);
            }
        }
    }

    sys::step("units-ended");
    if let Some(compositor) = compositor
        && !compositor.end(COMPOSITOR)
    {
        log("the compositor did not end in time, and was killed");
    }

    sys::step("compositor-ended");
    let bus = bus?;
    // Programs may have started others meanwhile.
    let mut patterns = vec![scope::PATTERN];
    if !shared {
        patterns.extend(PORTALS);
    }
    let mut units = bus.active_units(&patterns).unwrap_or_else(|e| {
        problems.push(e);
        Vec::new()
    });
    if !shared && let Some(unit) = bus.unit_of_name(KDED).filter(|u| u.ends_with(".service")) {
        units.push(unit);
    }
    for unit in bus.stop(&units, Instant::now() + PORTALS_STOP) {
        log(&format!("{unit} did not end in time, and is killed"));
        bus.kill(&unit);
    }
    if !shared {
        bus.reset_failed(&BRIDGES);
    } else {
        return Err(
            "another desktop runs: its settings were left alone, and the rest is kept for later".into(),
        );
    }

    sys::step("portals-ended");
    let back = environment::back(&state.changes, &state.before, &bus.environment()?);
    if !back.is_empty() {
        bus.change_environment(&back)?;
    }
    sys::step("environment-back");
    match autostart::remove(files) {
        Ok(0) => {}
        Ok(_) => bus.reload().unwrap_or_else(|e| problems.push(e)),
        Err(e) => problems.push(e),
    }
    let left = environment::back(&state.changes, &state.before, &bus.environment()?);
    if !left.is_empty() {
        let names: Vec<&str> = left.keys().map(String::as_str).collect();
        problems.push(format!("not as before: {}", names.join(" ")));
    }
    if !problems.is_empty() {
        return Err(problems.join("; "));
    }
    entries::remove(files);
    files.remove_state()?;
    sys::step("state-removed");
    Ok(())
}

/// Cleans up after a session that crashed, for whoever has the lock.
fn clean_up_locked(files: &Files, own: Option<&str>) -> Result<(), String> {
    let Some(state) = files.load()? else {
        return Ok(());
    };
    log("cleaning up after a session that did not end as it should");
    let bus = Bus::connect(files.dir())?;
    // The login that crashed may still be there, and is not another one.
    let mut other = bus::other_login(own.or(state.login.as_deref()))?;
    if other.is_some() && other == state.login {
        other = None;
    }
    let other = match other {
        Some(id) => Some(format!("login {id} is a desktop")),
        None => other_graphical(&bus, Some(&state))?,
    };
    if let Some(other) = &other {
        log(&format!("another desktop runs: {other}"));
    }
    let compositor = state.compositor.and_then(|process| process.open());
    put_back(files, &state, compositor.as_ref(), other.is_some())?;
    log("everything is as before");
    Ok(())
}

/// `reika-session cleanup`, and the service that waits for the session.
pub fn cleanup(wait: bool) -> Result<(), String> {
    let files = Files::new()?;
    let time = (!wait).then_some(Duration::ZERO);
    let Some(_lock) = files.lock(time)? else {
        return Err("a session is running, or is being cleaned up; nothing was done".into());
    };
    files::open_log(false);
    let result = clean_up_locked(&files, own_login().as_deref());
    if let Err(e) = &result {
        log(&format!("the cleanup did not finish: {e}"));
    }
    result
}

/// `reika-session logout`.
pub fn logout(command: &str) -> Result<(), String> {
    println!("{}", control::send(&Files::new()?.socket(), command)?);
    Ok(())
}

fn login_values() -> environment::Values {
    let (login, others) = environment::readable(std::env::vars_os());
    if !others.is_empty() {
        // Names, which may be anything, without their line breaks.
        log(&format!("not passed on, as systemd refuses them: {others:?}"));
    }
    login
}

/// The user's `locale.conf`, logged: the language is the first thing to
/// look at when programs start in another one.
fn user_locale() -> Option<environment::Values> {
    let path = locale::path()?;
    let values = locale::read(&path, log)?;
    let lang = values.get("LANG").map_or("unset", String::as_str);
    let names: Vec<&str> = values.keys().map(String::as_str).collect();
    log(&format!(
        "the language is {}'s: LANG {lang}; set: {}",
        path.display(),
        names.join(" ")
    ));
    Some(values)
}

/// Says what a start would do, and changes nothing.
pub fn dry_run() -> Result<(), String> {
    let files = Files::new()?;
    let bus = Bus::connect(files.dir())?;
    let (login, manager) = (login_values(), bus.environment()?);
    let state = files.load()?;
    if control::running(&files.socket()) {
        println!("It would refuse to start: a Reika session is running.");
    } else if let Some(other) = other_desktop(&bus, own_login().as_deref(), state.as_ref())? {
        println!("It would refuse to start: {other}.");
    }
    if state.is_some() {
        println!("It would first clean up after a session that did not end as it should.");
    }
    println!("Portals to stop: {}", bus.active_units(&PORTALS)?.join(" "));
    println!("Variables to change, and those that the compositor reports:");
    // The menu entries are not made, and their folder not set.
    let dconf = std::path::Path::new(environment::DCONF_PROFILE).exists();
    let profile = environment::dconf_profile(&login, &manager, dconf);
    let found = Found {
        dark: bus::prefers_dark(profile.as_deref()),
        data_dir: None,
        dconf,
        locale: user_locale(),
    };
    for (name, value) in environment::for_manager(&login, &manager, &found, &Changes::new()) {
        println!("  {} {name}", if value.is_some() { "set" } else { "unset" });
    }
    println!("Then: start {TARGET}.");
    Ok(())
}

/// Waits for a byte, and becomes the compositor. So the session can write
/// down the compositor's number before it runs. If the session dies before
/// that, there is no byte, and the compositor never starts.
pub fn hold() -> i32 {
    let mut byte = [0];
    if !matches!(std::io::stdin().read(&mut byte), Ok(1)) {
        return 1;
    }
    let error = Command::new("reika-comp").stdin(Stdio::null()).exec();
    log(&format!("the compositor did not start: {error}"));
    127
}

struct Session {
    files: Files,
    state: State,
    signals: Signals,
    control: Control,
    /// The connection to the compositor, until it closes it.
    socket: Option<OwnedFd>,
    child: Option<(Child, Handle)>,
    /// What programs get, for the menu.
    programs: Changes,
    /// For all of the session.
    found: Found,
    menu: Option<(Child, ChildStdout)>,
    notification: u32,
    /// What comes after the session.
    then: Option<Then>,
    /// `reika-session idle`'s lock commands, and the request they wait for.
    locking: Vec<control::Command>,
    lock_id: u32,
    _lock: File,
}

/// `reika-session` without arguments. Returns when the session has ended.
pub fn start() -> Result<(), String> {
    let files = Files::new()?;
    let end = Instant::now() + CLEANUP;
    let lock = loop {
        match files.lock(Some(Duration::from_millis(200)))? {
            Some(lock) => break lock,
            None if control::running(&files.socket()) => {
                return Err("refused: a Reika session is running".into());
            }
            None if Instant::now() >= end => {
                return Err("refused: the last session is still being cleaned up".into());
            }
            None => {}
        }
    };
    files::open_log(true);
    log(concat!("version ", env!("CARGO_PKG_VERSION")));
    let result = run(files, lock);
    if let Err(e) = &result {
        log(e);
    }
    result
}

fn run(files: Files, lock: File) -> Result<(), String> {
    let error = |what: &str, e: std::io::Error| format!("{what}: {e}");
    let signals = Signals::catch().map_err(|e| error("signals", e))?;
    let login = own_login();
    let bus = Bus::connect(files.dir())?;
    let old = files.load()?;
    if let Some(other) = other_desktop(&bus, login.as_deref(), old.as_ref())? {
        return Err(format!(
            "refused: another desktop of this user is running ({other}). Log out of it first"
        ));
    }
    if old.is_some() {
        clean_up_locked(&files, login.as_deref())?;
    }
    let control = Control::listen(files.socket()).map_err(|e| error("the control socket", e))?;

    let state = State::new(login);
    files.save(&state)?;
    sys::step("state");
    let mut session = Session {
        files,
        state,
        signals,
        control,
        socket: None,
        child: None,
        programs: Changes::new(),
        found: Found::default(),
        menu: None,
        notification: 0,
        then: None,
        locking: Vec::new(),
        lock_id: 0,
        _lock: lock,
    };
    let service = format!("reika-session-cleanup-{}.service", std::process::id());
    let started = session.start_up(&bus, &service);
    drop(bus);
    let result = match started {
        Ok(()) => {
            log("the session is running");
            session.main_loop()
        }
        Err(e) => Err(format!("the session did not start: {e}")),
    };
    let ended = session.end();
    if let Ok(bus) = Bus::connect(session.files.dir()) {
        // It would only see that there is nothing to do.
        bus.stop(&[service], Instant::now() + Duration::from_secs(2));
    }
    if let Some(then) = session.then {
        // Only now: the programs have ended, and everything is put back.
        let verb = match then {
            Then::Restart => "reboot",
            Then::ShutDown => "poweroff",
        };
        log(&format!("asking logind: {verb}"));
        if let Err(e) = bus::logind(verb) {
            log(&format!("logind refused or did not answer: {e}"));
        }
    }
    match (result, ended) {
        (Ok(()), Ok(())) => {
            log("the session has ended, and everything is as before");
            Ok(())
        }
        (Err(a), Err(b)) => Err(format!("{a}; {b}")),
        (Err(e), _) | (_, Err(e)) => Err(e),
    }
}

/// Which of the choices fuzzel's menu chose, if any.
fn choose(prompt: &str, choices: &[&str]) -> Result<Option<usize>, String> {
    let mut child = Command::new("fuzzel")
        .args([
            "--dmenu",
            "--no-sort",
            &format!("--lines={}", choices.len()),
            &format!("--prompt={prompt}"),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("fuzzel: {e}"))?;
    let text = choices.iter().map(|c| format!("{c}\n")).collect::<String>();
    if let Some(mut input) = child.stdin.take() {
        input
            .write_all(text.as_bytes())
            .map_err(|e| format!("fuzzel: {e}"))?;
    }
    let output = child.wait_with_output().map_err(|e| format!("fuzzel: {e}"))?;
    let chosen = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok(choices.iter().position(|&c| c == chosen))
}

/// `reika-session power`, from the launcher or the bar: a choice, and then a
/// question.
pub fn power_menu() -> Result<(), String> {
    let words = Language::current();
    let Some(choice) = choose(words.power_prompt(), &words.power_choices())? else {
        return Ok(());
    };
    let yes = words.power_yes(choice);
    if choose(words.power_question(choice), &[&yes, words.no()])? != Some(0) {
        return Ok(());
    }
    let socket = Files::new()?.socket();
    match choice {
        0 => control::send(&socket, "logout").map(drop),
        1 => bus::logind("suspend"),
        2 => control::send(&socket, "restart").map(drop),
        _ => control::send(&socket, "shutdown").map(drop),
    }
}

impl Session {
    fn start_up(&mut self, bus: &Bus, service: &str) -> Result<(), String> {
        let program = std::env::current_exe().map_err(|e| format!("this program's file: {e}"))?;
        let path = program.to_str().ok_or("this program's path is not UTF-8")?;
        let command = [path, "cleanup", "--wait"].map(str::to_owned);
        bus.start_service(service, &command)?;
        sys::step("service");

        let portals = bus.active_units(&PORTALS)?;
        let left = bus.stop(&portals, Instant::now() + PORTALS_STOP);
        if !left.is_empty() {
            return Err(format!("old portals did not end: {}", left.join(" ")));
        }

        sys::step("old-portals");
        let login = login_values();
        let names: Vec<OsString> = std::env::vars_os().map(|(name, _)| name).collect();
        let names = names.iter().map(OsString::as_os_str);
        let before = bus.environment()?;
        self.found.dconf = std::path::Path::new(environment::DCONF_PROFILE).exists();
        let profile = environment::dconf_profile(&login, &before, self.found.dconf);
        self.found.dark = bus::prefers_dark(profile.as_deref());
        let entries = entries::make(&self.files, environment::data_dirs(&login, &before));
        self.found.data_dir = entries.unwrap_or_else(|e| {
            log(&e);
            None
        });
        self.found.locale = user_locale();
        let own = environment::for_compositor(&login, &before, &self.found, names);
        self.start_compositor(&program, &own)?;
        let report = self.wait_until_ready()?;
        log("the compositor is ready");
        sys::step("ready");
        self.programs = own;
        self.programs.extend(report.clone());

        let manager = bus.environment()?;
        self.state.changes = environment::for_manager(&login, &manager, &self.found, &report);
        self.state.before = environment::before(&self.state.changes, &manager);
        self.files.save(&self.state)?;
        sys::step("changes-saved");
        bus.change_environment(&self.state.changes)?;
        sys::step("environment");
        let names: Vec<&str> = self.state.changes.keys().map(String::as_str).collect();
        log(&format!("changed in systemd's environment: {}", names.join(" ")));
        // Before autostart. If this fails, a program could start unchecked.
        autostart::make(&self.files, || bus.reload())?;
        sys::step("autostart");
        let signals = &mut self.signals;
        bus.start(TARGET, TARGET_START, || signals.arrived())?;
        sys::step("target");
        Ok(())
    }

    fn start_compositor(&mut self, program: &std::path::Path, own: &Changes) -> Result<(), String> {
        let error = |e: std::io::Error| format!("starting the compositor: {e}");
        let (ours, theirs) = sys::socket_pair().map_err(error)?;
        sys::keep_on_exec(theirs.as_raw_fd(), true).map_err(error)?;
        let mut command = Command::new(program);
        command.arg(HOLD).stdin(Stdio::piped());
        for (name, value) in own {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        command.env("REIKA_SESSION_FD", theirs.as_raw_fd().to_string());
        let mut child = command.spawn().map_err(error)?;
        drop(theirs);
        sys::step("held");
        self.socket = Some(ours);
        let gate = child.stdin.take();
        let process = Process::of(child.id());
        let Some((process, handle)) = process.and_then(|p| Some((p, p.open()?))) else {
            drop(gate);
            let _ = child.wait();
            return Err("the compositor's process cannot be held on to".into());
        };
        self.child = Some((child, handle));
        self.state.compositor = Some(process);
        self.files.save(&self.state)?;
        sys::step("compositor-saved");
        let mut gate = gate.ok_or("no way to start the compositor")?;
        gate.write_all(&[1]).map_err(error)?;
        sys::step("compositor");
        Ok(())
    }

    /// The next good message. `None` once the connection is closed.
    fn event(&mut self) -> Option<Option<Event>> {
        let socket = self.socket.as_ref()?;
        match sys::receive(socket) {
            Ok(Received::Message(message)) => match Event::decode(&message) {
                Ok(event) => return Some(Some(event)),
                Err(e) => log(&format!("a bad message from the compositor: {e}")),
            },
            Ok(Received::TooLong) => log("a message from the compositor is too long"),
            Ok(Received::Nothing) => {}
            Ok(Received::Closed) => {
                self.socket = None;
                return None;
            }
            Err(e) => {
                log(&format!("reading from the compositor: {e}"));
                self.socket = None;
                return None;
            }
        }
        Some(None)
    }

    fn compositor_fd(&self) -> i32 {
        self.child.as_ref().map_or(-1, |(_, handle)| handle.fd())
    }

    fn socket_fd(&self) -> i32 {
        self.socket.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }

    /// Waits for what programs get, as the compositor reports it.
    fn wait_until_ready(&mut self) -> Result<Changes, String> {
        let end = Instant::now() + READY;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let mut poll = [
                sys::poll_fd(self.signals.fd(), libc::POLLIN),
                sys::poll_fd(self.compositor_fd(), libc::POLLIN),
                sys::poll_fd(self.socket_fd(), libc::POLLIN),
            ];
            sys::wait(&mut poll, Some(left)).map_err(|e| e.to_string())?;
            if self.signals.arrived() {
                return Err("interrupted by a signal".into());
            }
            if poll[1].revents != 0 {
                return Err("the compositor ended before it was ready".into());
            }
            if poll[2].revents != 0 {
                match self.event() {
                    None => {
                        // Ending closes it as well, a little earlier.
                        let ended = self.child.as_ref().is_some_and(|(_, c)| c.wait(CLOSING));
                        let what = if ended { "ended" } else { "closed the connection" };
                        return Err(format!("the compositor {what} before it was ready"));
                    }
                    Some(Some(Event::Environment(variables))) => return Ok(readable(variables)),
                    Some(_) => {}
                }
            }
            if Instant::now() >= end {
                return Err("the compositor was not ready in time".into());
            }
        }
    }

    fn main_loop(&mut self) -> Result<(), String> {
        let mut logout = Logout::new();
        loop {
            let deadline = logout.deadline();
            let left = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            let menu = self.menu.as_ref().map_or(-1, |(_, out)| out.as_raw_fd());
            let mut poll = [
                sys::poll_fd(self.signals.fd(), libc::POLLIN),
                sys::poll_fd(self.compositor_fd(), libc::POLLIN),
                sys::poll_fd(self.socket_fd(), libc::POLLIN),
                sys::poll_fd(self.control.fd(), libc::POLLIN),
                sys::poll_fd(menu, libc::POLLIN),
            ];
            sys::wait(&mut poll, left).map_err(|e| e.to_string())?;

            let mut inputs = Vec::new();
            if self.signals.arrived() {
                log("ending on a signal");
                inputs.push(Input::MustEnd);
            }
            if poll[1].revents != 0 {
                log("the compositor ended");
                inputs.push(Input::MustEnd);
            }
            if poll[2].revents != 0 {
                match self.event() {
                    None => {
                        log("the compositor closed the connection");
                        inputs.push(Input::Disconnected);
                    }
                    Some(Some(Event::Logout)) => inputs.push(Input::Logout),
                    Some(Some(Event::Gone { id })) => inputs.push(Input::Gone { id }),
                    Some(Some(Event::Open { id, locked, names })) => {
                        let text = |n: &Vec<u8>| String::from_utf8_lossy(n).into_owned();
                        let names = names.iter().map(text).collect();
                        inputs.push(Input::Open { id, locked, names });
                    }
                    Some(Some(Event::Locked { id })) => self.locked(id),
                    Some(Some(Event::Environment(variables))) => self.later_report(variables),
                    Some(None) => {}
                }
            }
            if poll[4].revents != 0 {
                inputs.push(self.menu_choice());
            }
            for input in inputs {
                let (effects, _) = logout.handle(Instant::now(), input);
                if self.apply(&mut logout, effects) {
                    self.then = logout.then();
                    return self.result();
                }
            }
            if self.socket.is_none() {
                // Nobody answers them now.
                self.locking.clear();
            }
            if poll[3].revents != 0
                && let Some(command) = self.control.command()
            {
                match command.asked.clone() {
                    Asked::Lock => self.lock(command),
                    Asked::Logout(input) => {
                        let (effects, answer) = logout.handle(Instant::now(), input);
                        command.answer(answer);
                        if self.apply(&mut logout, effects) {
                            self.then = logout.then();
                            return self.result();
                        }
                    }
                }
            }
            let effects = logout.tick(Instant::now());
            self.apply(&mut logout, effects);
        }
    }

    /// How the compositor ended, if it ended by itself.
    fn result(&mut self) -> Result<(), String> {
        let Some((child, _)) = &mut self.child else {
            return Ok(());
        };
        match child.try_wait() {
            Ok(Some(status)) if !status.success() => Err(format!("the compositor failed ({status})")),
            _ => Ok(()),
        }
    }

    /// Whether the session ends now.
    fn apply(&mut self, logout: &mut Logout, effects: Vec<Effect>) -> bool {
        for effect in effects {
            match effect {
                Effect::Ask(id) => {
                    log("logging out: asking the windows to close");
                    self.tell(Request::CloseWindows { id });
                }
                Effect::Cancel(id) => {
                    log("the logout was canceled");
                    self.tell(Request::Cancel { id });
                }
                Effect::Show(id) => self.tell(Request::Show { id }),
                Effect::Notify(names) => {
                    let names: Vec<String> = names.iter().map(|n| format!("• {}", plain(n))).collect();
                    let words = self.words();
                    let text = words.logout_waits_text(&names.join("\n"));
                    self.notify(words.logout_waits(), &text);
                }
                Effect::CloseNotification => self.close_notification(),
                Effect::OpenMenu => {
                    if let Err(e) = self.open_menu() {
                        log(&format!("no menu: {e}"));
                        let words = self.words();
                        self.notify(words.logout_no_menu(), words.logout_no_menu_text());
                        logout.handle(Instant::now(), Input::MenuClosed);
                    }
                }
                Effect::CloseMenu => self.close_menu(),
                Effect::End => return true,
            }
        }
        false
    }

    /// Asks the compositor to lock; the answer goes to `command` once it is
    /// locked. Only a few may wait: each holds a connection.
    fn lock(&mut self, command: control::Command) {
        if self.socket.is_none() {
            command.answer("There is no compositor to lock.");
            return;
        }
        self.lock_id = self.lock_id.wrapping_add(1);
        let id = self.lock_id;
        if self.locking.len() >= LOCKING {
            self.locking.remove(0);
        }
        self.locking.push(command);
        self.tell(Request::Lock { id });
    }

    /// The compositor answers the latest request, and locked is locked:
    /// every command that waits gets its answer.
    /// A later report: the compositor sends the cursor's theme and size
    /// again when they change, so that what starts later gets them. Only
    /// those are taken; logging out puts them back as they were.
    fn later_report(&mut self, variables: Vec<(Vec<u8>, Option<Vec<u8>>)>) {
        let (cursor, other): (Changes, Changes) = readable(variables)
            .into_iter()
            .partition(|(name, _)| name.starts_with("XCURSOR_"));
        if !other.is_empty() {
            let names: Vec<&str> = other.keys().map(String::as_str).collect();
            log(&format!(
                "a later report from the compositor, left out: {}",
                names.join(" ")
            ));
        }
        if cursor.is_empty() {
            return;
        }
        self.programs.extend(cursor.clone());
        let changed = Bus::connect(self.files.dir()).and_then(|bus| {
            let manager = bus.environment()?;
            bus.change_environment(&cursor)?;
            Ok(manager)
        });
        match changed {
            Ok(manager) => {
                for (name, value) in cursor {
                    if !self.state.changes.contains_key(&name) {
                        self.state
                            .before
                            .insert(name.clone(), manager.get(&name).cloned());
                    }
                    self.state.changes.insert(name, value);
                }
                let names: Vec<&str> = self
                    .state
                    .changes
                    .keys()
                    .filter(|n| n.starts_with("XCURSOR_"))
                    .map(String::as_str)
                    .collect();
                log(&format!("the cursor changed: {}", names.join(" ")));
                if let Err(e) = self.files.save(&self.state) {
                    log(&e);
                }
            }
            Err(e) => log(&e),
        }
    }

    fn locked(&mut self, id: u32) {
        log(&format!("locked ({id})"));
        for command in self.locking.drain(..) {
            command.answer("locked");
        }
    }

    fn tell(&self, request: Request) {
        let Some(socket) = &self.socket else { return };
        let sent = request
            .encode()
            .and_then(|m| sys::send(socket, &m).map_err(|e| e.to_string()));
        if let Err(e) = sent {
            log(&format!("a message to the compositor was not sent: {e}"));
        }
    }

    fn notify(&mut self, title: &str, text: &str) {
        let bus = Bus::connect(self.files.dir());
        match bus.and_then(|bus| bus.notify(self.notification, title, text)) {
            Ok(id) => self.notification = id,
            Err(e) => log(&e),
        }
    }

    /// The language of the session's programs: the user's `locale.conf`, else the login's.
    fn words(&self) -> Language {
        Language::from(|name| match self.programs.get(name) {
            Some(value) => value.clone(),
            None => std::env::var(name).ok(),
        })
    }

    fn close_notification(&mut self) {
        let id = std::mem::take(&mut self.notification);
        if id != 0
            && let Ok(bus) = Bus::connect(self.files.dir())
        {
            bus.close_notification(id);
        }
    }

    fn open_menu(&mut self) -> Result<(), String> {
        self.close_menu();
        let mut command = Command::new("fuzzel");
        let words = self.words();
        command.args([
            "--dmenu",
            "--lines=3",
            &format!("--prompt={}", words.logout_prompt()),
        ]);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        for (name, value) in &self.programs {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        let mut child = command.spawn().map_err(|e| format!("fuzzel: {e}"))?;
        let choices = format!(
            "{}\n{}\n{}\n",
            words.keep_waiting(),
            words.cancel_logout(),
            words.log_out_anyway()
        );
        // This fits into the pipe, so it does not wait for the menu.
        let written = child.stdin.take().map(|mut i| i.write_all(choices.as_bytes()));
        match (written, child.stdout.take()) {
            (Some(Ok(())), Some(out)) => {
                self.menu = Some((child, out));
                Ok(())
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                Err("fuzzel did not take the choices".into())
            }
        }
    }

    fn close_menu(&mut self) {
        if let Some((mut child, _)) = self.menu.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// What the menu printed, or that it was closed.
    fn menu_choice(&mut self) -> Input {
        let mut buffer = [0; 256];
        let read = self.menu.as_mut().map(|(_, out)| out.read(&mut buffer));
        let len = read.and_then(Result::ok).unwrap_or(0);
        self.close_menu();
        let words = self.words();
        match String::from_utf8_lossy(&buffer[..len]).trim() {
            chosen if chosen == words.cancel_logout() => Input::Cancel,
            chosen if chosen == words.log_out_anyway() => Input::Now,
            _ => Input::MenuClosed,
        }
    }

    fn end(&mut self) -> Result<(), String> {
        log("ending");
        self.close_menu();
        self.close_notification();
        let login = self.state.login.as_deref();
        let other = bus::other_login(login).unwrap_or_else(|e| {
            log(&e);
            None
        });
        let other = other.or_else(|| {
            let bus = Bus::connect(self.files.dir()).ok()?;
            other_graphical(&bus, Some(&self.state)).ok()?
        });
        if let Some(other) = &other {
            log(&format!("another desktop started meanwhile: {other}"));
        }
        let compositor = self.child.as_ref().map(|(_, handle)| handle);
        let result = put_back(&self.files, &self.state, compositor, other.is_some());
        if let Some((mut child, _)) = self.child.take() {
            let _ = child.wait();
        }
        result
    }
}

/// Notifications can have markup.
fn plain(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn readable(variables: Vec<(Vec<u8>, Option<Vec<u8>>)>) -> Changes {
    let mut changes = Changes::new();
    for (name, value) in variables {
        let name = String::from_utf8_lossy(&name).into_owned();
        let value = value.map(String::from_utf8);
        match value {
            None if environment::passable(&name, "") => changes.insert(name, None),
            Some(Ok(value)) if environment::passable(&name, &value) => changes.insert(name, Some(value)),
            _ => {
                log(&format!("not passed on, as systemd refuses it: {name:?}"));
                None
            }
        };
    }
    changes
}
