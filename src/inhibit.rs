// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The inhibitors that programs ask for on the session bus:
//! `org.freedesktop.ScreenSaver` (at `/ScreenSaver` and
//! `/org/freedesktop/ScreenSaver`) and `org.freedesktop.PowerManagement.Inhibit`.
//! X11 and Proton games, SDL, Steam, and browsers use them.
//!
//! - **An inhibitor counts until it is given back, or its caller leaves the
//!   bus,** so a program that crashes does not keep the screens on.
//! - **Only its caller can give it back.**
//! - **A name that another program has** (KDE's, in a KDE session) stays
//!   theirs: the policy then only sees the inhibitors it was given.

use std::{collections::BTreeMap, os::fd::RawFd, path::Path, time::Duration};

use dbus::{Message, MethodErr, blocking::Connection, channel::Channel, message::MessageType};

use crate::files::log;

const NAMES: [&str; 3] = [
    "org.freedesktop.ScreenSaver",
    "org.freedesktop.PowerManagement",
    "org.freedesktop.PowerManagement.Inhibit",
];
const SCREENSAVER: &str = "org.freedesktop.ScreenSaver";
const SCREENSAVER_PATHS: [&str; 2] = ["/ScreenSaver", "/org/freedesktop/ScreenSaver"];
const POWER: &str = "org.freedesktop.PowerManagement.Inhibit";
const POWER_PATH: &str = "/org/freedesktop/PowerManagement/Inhibit";
const DBUS: &str = "org.freedesktop.DBus";
const CALL: Duration = Duration::from_secs(2);
/// How many inhibitors one caller may hold, and all of them.
const PER_CALLER: usize = 64;
const ALL: usize = 1024;
/// How much of a program's name and reason is kept, for the log.
const TEXT: usize = 120;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Inhibitor {
    caller: String,
    program: String,
    reason: String,
}

/// The inhibitors, by cookie.
#[derive(Debug, Default)]
pub struct Inhibitors {
    list: BTreeMap<u32, Inhibitor>,
    last: u32,
}

fn short(text: &str) -> String {
    text.chars()
        .take(TEXT)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

impl Inhibitors {
    /// A new inhibitor's cookie, or `None` when there are too many.
    pub fn add(&mut self, caller: &str, program: &str, reason: &str) -> Option<u32> {
        let theirs = self.list.values().filter(|i| i.caller == caller).count();
        if theirs >= PER_CALLER || self.list.len() >= ALL {
            return None;
        }
        loop {
            self.last = self.last.wrapping_add(1);
            if self.last != 0 && !self.list.contains_key(&self.last) {
                break;
            }
        }
        let inhibitor = Inhibitor {
            caller: caller.to_owned(),
            program: short(program),
            reason: short(reason),
        };
        self.list.insert(self.last, inhibitor);
        Some(self.last)
    }

    /// Gives one back, if `caller` holds it.
    pub fn remove(&mut self, caller: &str, cookie: u32) -> bool {
        let theirs = self.list.get(&cookie).is_some_and(|i| i.caller == caller);
        theirs && self.list.remove(&cookie).is_some()
    }

    /// `caller` left the bus: how many of its inhibitors went with it.
    pub fn left(&mut self, caller: &str) -> usize {
        let before = self.list.len();
        self.list.retain(|_, i| i.caller != caller);
        before - self.list.len()
    }

    pub fn count(&self) -> usize {
        self.list.len()
    }

    /// The programs that inhibit, for the log.
    pub fn programs(&self) -> String {
        let mut names: Vec<&str> = self.list.values().map(|i| i.program.as_str()).collect();
        names.dedup();
        names.join(", ")
    }
}

/// What a round of messages changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// The number of inhibitors went from none to some, or back.
    pub inhibited: Option<bool>,
    /// `SimulateUserActivity`.
    pub activity: bool,
    /// `org.freedesktop.ScreenSaver.Lock`.
    pub lock: bool,
}

/// The inhibitors on the session bus.
pub struct Service {
    connection: Connection,
    pub inhibitors: Inhibitors,
}

/// A connection to the user's bus (in `runtime_dir`) that hears of names
/// that come and go, and whose messages the caller reads itself.
pub fn connect(runtime_dir: &Path) -> Result<Connection, dbus::Error> {
    let address = format!("unix:path={}", runtime_dir.join("bus").display());
    let mut channel = Channel::open_private(&address)?;
    channel.register()?;
    channel.set_watch_enabled(true);
    let connection: Connection = channel.into();
    let rule = "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',\
                member='NameOwnerChanged'";
    call(&connection, "AddMatch", (rule,))?;
    Ok(connection)
}

/// Calls a method of the bus itself.
pub fn call(
    connection: &Connection,
    method: &str,
    arguments: impl dbus::arg::AppendAll,
) -> Result<Message, dbus::Error> {
    let message = Message::new_method_call(DBUS, "/org/freedesktop/DBus", DBUS, method)
        .map_err(|e| dbus::Error::new_failed(&e))?;
    let mut message = message;
    arguments.append(&mut dbus::arg::IterAppend::new(&mut message));
    connection.channel().send_with_reply_and_block(message, CALL)
}

impl Service {
    /// Connects to the user's bus (in `runtime_dir`), and takes the names
    /// that nobody else has.
    pub fn start(runtime_dir: &Path) -> Result<Service, String> {
        let error = |e: dbus::Error| format!("the user's D-Bus: {e}");
        let connection = connect(runtime_dir).map_err(error)?;
        let mut taken = Vec::new();
        for name in NAMES {
            // 4: do not queue. 1: the name is ours.
            let answer = call(&connection, "RequestName", (name, 4u32)).map_err(error)?;
            match answer.read1::<u32>() {
                Ok(1) => taken.push(name),
                _ => log(&format!("idle: {name} is another program's")),
            }
        }
        if !taken.is_empty() {
            log(&format!("idle: serving {}", taken.join(", ")));
        }
        Ok(Service {
            connection,
            inhibitors: Inhibitors::default(),
        })
    }

    pub fn fd(&self) -> RawFd {
        self.connection.channel().watch().fd
    }

    /// Reads what came, and answers it. Call it every round: messages
    /// that came during a call wait without making the socket readable.
    pub fn handle(&mut self) -> Result<Changes, String> {
        let channel = self.connection.channel();
        channel.flush();
        if channel.read_write(Some(Duration::ZERO)).is_err() {
            return Err("the user's D-Bus closed the connection".into());
        }
        let before = self.inhibitors.count() > 0;
        let mut changes = Changes::default();
        while let Some(message) = self.connection.channel().pop_message() {
            match message.msg_type() {
                MessageType::MethodCall => self.answer(&message, &mut changes),
                MessageType::Signal => self.signal(&message),
                _ => {}
            }
        }
        let after = self.inhibitors.count() > 0;
        if before != after {
            changes.inhibited = Some(after);
            self.emit_has_inhibit(after);
        }
        self.connection.channel().flush();
        Ok(changes)
    }

    fn signal(&mut self, message: &Message) {
        if message.member().as_deref() != Some("NameOwnerChanged") {
            return;
        }
        let Ok((name, _old, new)) = message.read3::<&str, &str, &str>() else {
            return;
        };
        if new.is_empty() && name.starts_with(':') {
            let gone = self.inhibitors.left(name);
            if gone > 0 {
                log(&format!(
                    "idle: {gone} inhibitor(s) ended with their program ({name})"
                ));
            }
        }
    }

    fn answer(&mut self, message: &Message, changes: &mut Changes) {
        let reply = self.reply(message, changes);
        let reply = reply.unwrap_or_else(|e| e.to_message(message));
        if !message.get_no_reply() {
            let _ = self.connection.channel().send(reply);
        }
    }

    fn reply(&mut self, message: &Message, changes: &mut Changes) -> Result<Message, MethodErr> {
        let path = message.path().map(|p| p.to_string()).unwrap_or_default();
        let interface = message.interface().map(|i| i.to_string()).unwrap_or_default();
        let member = message.member().map(|m| m.to_string()).unwrap_or_default();
        let caller = message.sender().map(|s| s.to_string()).unwrap_or_default();
        let screensaver = SCREENSAVER_PATHS.contains(&path.as_str());
        let power = path == POWER_PATH;
        match (interface.as_str(), member.as_str()) {
            ("org.freedesktop.DBus.Peer", "Ping") => Ok(message.method_return()),
            ("org.freedesktop.DBus.Introspectable", "Introspect") => {
                Ok(message.method_return().append1(introspect(&path)))
            }
            (SCREENSAVER, "Inhibit") if screensaver => self.inhibit(message, &caller),
            (POWER, "Inhibit") if power => self.inhibit(message, &caller),
            (SCREENSAVER, "UnInhibit") if screensaver => self.uninhibit(message, &caller),
            (POWER, "UnInhibit") if power => self.uninhibit(message, &caller),
            (POWER, "HasInhibit") if power => {
                Ok(message.method_return().append1(self.inhibitors.count() > 0))
            }
            (SCREENSAVER, "SimulateUserActivity") if screensaver => {
                changes.activity = true;
                Ok(message.method_return())
            }
            (SCREENSAVER, "Lock") if screensaver => {
                changes.lock = true;
                Ok(message.method_return())
            }
            // Reika has no screen saver: it is never on.
            (SCREENSAVER, "GetActive") if screensaver => Ok(message.method_return().append1(false)),
            (SCREENSAVER, "GetActiveTime") if screensaver => Ok(message.method_return().append1(0u32)),
            _ => Err(MethodErr::no_method(&member)),
        }
    }

    fn inhibit(&mut self, message: &Message, caller: &str) -> Result<Message, MethodErr> {
        let (program, reason) = message
            .read2::<&str, &str>()
            .map_err(|_| MethodErr::invalid_arg("program and reason"))?;
        let Some(cookie) = self.inhibitors.add(caller, program, reason) else {
            return Err(MethodErr::failed("too many inhibitors"));
        };
        log(&format!(
            "idle: inhibited by {} ({}): {}",
            short(program),
            caller,
            short(reason)
        ));
        Ok(message.method_return().append1(cookie))
    }

    fn uninhibit(&mut self, message: &Message, caller: &str) -> Result<Message, MethodErr> {
        let cookie: u32 = message.read1().map_err(|_| MethodErr::invalid_arg("cookie"))?;
        if self.inhibitors.remove(caller, cookie) {
            log(&format!("idle: an inhibitor was given back ({caller})"));
        }
        Ok(message.method_return())
    }

    fn emit_has_inhibit(&self, now: bool) {
        if let Ok(signal) = Message::new_signal(POWER_PATH, POWER, "HasInhibitChanged") {
            let _ = self.connection.channel().send(signal.append1(now));
        }
    }
}

fn introspect(path: &str) -> String {
    let screensaver = format!(
        r#"<interface name="{SCREENSAVER}">
<method name="Inhibit"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="u" direction="out"/></method>
<method name="UnInhibit"><arg type="u" direction="in"/></method>
<method name="SimulateUserActivity"/>
<method name="Lock"/>
<method name="GetActive"><arg type="b" direction="out"/></method>
<method name="GetActiveTime"><arg type="u" direction="out"/></method>
</interface>"#
    );
    let power = format!(
        r#"<interface name="{POWER}">
<method name="Inhibit"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="u" direction="out"/></method>
<method name="UnInhibit"><arg type="u" direction="in"/></method>
<method name="HasInhibit"><arg type="b" direction="out"/></method>
<signal name="HasInhibitChanged"><arg type="b"/></signal>
</interface>"#
    );
    let body = if SCREENSAVER_PATHS.contains(&path) {
        screensaver
    } else if path == POWER_PATH {
        power
    } else {
        String::new()
    };
    format!(
        "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \
         \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n<node>\n{body}\n</node>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inhibitors_count_until_given_back_or_their_caller_leaves() {
        let mut list = Inhibitors::default();
        let a = list.add(":1.5", "steam", "game").unwrap();
        let b = list.add(":1.5", "steam", "game").unwrap();
        let c = list.add(":1.9", "firefox", "video").unwrap();
        assert_eq!(list.count(), 3);
        assert_ne!(a, b);
        assert!(!list.remove(":1.9", a), "only its caller gives it back");
        assert!(list.remove(":1.5", a));
        assert!(!list.remove(":1.5", a), "once");
        assert_eq!(list.left(":1.5"), 1);
        assert_eq!(list.left(":1.5"), 0);
        assert_eq!(list.programs(), "firefox");
        assert!(list.remove(":1.9", c));
        assert_eq!(list.count(), 0);
    }

    #[test]
    fn there_are_limits_and_cookies_are_never_zero() {
        let mut list = Inhibitors::default();
        for _ in 0..PER_CALLER {
            assert!(list.add(":1.1", "p", "r").is_some());
        }
        assert_eq!(list.add(":1.1", "p", "r"), None, "too many from one caller");
        assert!(list.add(":1.2", "p", "r").is_some(), "others still may");
        list.last = u32::MAX;
        assert_eq!(
            list.add(":1.3", "p", "r"),
            Some(PER_CALLER as u32 + 2),
            "skips 0 and used ones"
        );
        let long = "x\n".repeat(500);
        let cookie = list.add(":1.4", &long, &long).unwrap();
        let kept = &list.list[&cookie];
        assert_eq!(kept.program.chars().count(), TEXT);
        assert!(!kept.reason.contains('\n'));
    }
}
