// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The idle policy's part of logind: its delay before sleep (to lock
//! first, as swayidle `-w` did), its idle inhibitors (`systemd-inhibit
//! --what=idle`, and the battery applet's switch), sleep, and the
//! session's `Lock` signal (`loginctl lock-session`, as swayidle's `lock`
//! line did). And the lid, when the user's setting is not logind's: its
//! `handle-lid-switch` inhibitor, and UPower's `LidIsClosed`, which says
//! when the lid closes (logind's `LidClosed` sends no change).

use std::{os::fd::RawFd, time::Duration};

use crate::files::log;
use dbus::{Message, arg::OwnedFd, blocking::Connection, channel::Channel, message::MessageType};

const LOGIND: &str = "org.freedesktop.login1";
const PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
const USER: &str = "org.freedesktop.login1.User";
const UPOWER: &str = "org.freedesktop.UPower";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const CALL: Duration = Duration::from_secs(2);

pub struct Logind {
    connection: Connection,
    /// logind's delay before sleep, while it is held.
    delay: Option<OwnedFd>,
    /// The session whose `Lock` signal locks.
    session: Option<dbus::Path<'static>>,
    /// logind's `handle-lid-switch` inhibitor, while it is held.
    lid: Option<OwnedFd>,
}

/// What came from logind.
#[derive(Debug, PartialEq, Eq)]
pub enum Sleep {
    /// About to sleep.
    Before,
    After,
    /// Asked to lock the session (`loginctl lock-session`).
    Lock,
    /// The lid closed (UPower).
    LidClosed,
}

fn add_match(connection: &Connection, rule: String) -> Result<(), String> {
    connection
        .with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", CALL)
        .method_call::<(), _, _, _>("org.freedesktop.DBus", "AddMatch", (rule,))
        .map_err(error)
}

fn display_session(connection: &Connection) -> Result<dbus::Path<'static>, String> {
    use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
    let user = connection.with_proxy(LOGIND, "/org/freedesktop/login1/user/self", CALL);
    let (id, path): (String, dbus::Path<'static>) = user.get(USER, "Display").map_err(error)?;
    if id.is_empty() {
        return Err("logind: the user has no display session".into());
    }
    Ok(path)
}

fn error(e: dbus::Error) -> String {
    format!("logind: {}", e.message().unwrap_or("?"))
}

impl Logind {
    /// Connects to the system bus (`DBUS_SYSTEM_BUS_ADDRESS`, or the usual
    /// one), and listens for sleep.
    pub fn connect() -> Result<Logind, String> {
        let mut channel = Channel::get_private(dbus::channel::BusType::System).map_err(error)?;
        channel.set_watch_enabled(true);
        let connection: Connection = channel.into();
        let rule = format!("type='signal',sender='{LOGIND}',interface='{MANAGER}',member='PrepareForSleep'");
        add_match(&connection, rule)?;
        let rule = format!(
            "type='signal',sender='{UPOWER}',interface='{PROPERTIES}',member='PropertiesChanged',path='{UPOWER_PATH}'"
        );
        if let Err(e) = add_match(&connection, rule) {
            log(&format!("idle: the lid is not heard of: {e}"));
        }
        // This program runs in the user's manager, outside the login's
        // session: the session is the user's display session.
        let session = display_session(&connection)
            .and_then(|session| {
                let rule = format!(
                    "type='signal',sender='{LOGIND}',interface='{SESSION}',member='Lock',path='{session}'"
                );
                add_match(&connection, rule).map(|()| session)
            })
            .inspect(|session| log(&format!("idle: `loginctl lock-session` locks ({session})")))
            .inspect_err(|e| log(&format!("idle: `loginctl lock-session` does not lock: {e}")))
            .ok();
        Ok(Logind {
            connection,
            delay: None,
            session,
            lid: None,
        })
    }

    pub fn fd(&self) -> RawFd {
        self.connection.channel().watch().fd
    }

    /// Takes logind's delay before sleep, unless it is held.
    pub fn take_delay(&mut self) -> Result<(), String> {
        if self.delay.is_some() {
            return Ok(());
        }
        let manager = self.connection.with_proxy(LOGIND, PATH, CALL);
        let arguments = ("sleep", "Reika", "Locking the screen first", "delay");
        let (fd,): (OwnedFd,) = manager
            .method_call(MANAGER, "Inhibit", arguments)
            .map_err(error)?;
        self.delay = Some(fd);
        Ok(())
    }

    /// Lets sleep go on.
    pub fn release_delay(&mut self) {
        self.delay = None;
    }

    /// Holds logind's `handle-lid-switch` inhibitor, or gives it back, so
    /// that closing the lid does what the user chose instead of logind's.
    pub fn hold_lid(&mut self, hold: bool) -> Result<(), String> {
        if hold == self.lid.is_some() {
            return Ok(());
        }
        if !hold {
            self.lid = None;
            return Ok(());
        }
        let manager = self.connection.with_proxy(LOGIND, PATH, CALL);
        let arguments = ("handle-lid-switch", "Reika", "The session's lid setting", "block");
        let (fd,): (OwnedFd,) = manager
            .method_call(MANAGER, "Inhibit", arguments)
            .map_err(error)?;
        self.lid = Some(fd);
        Ok(())
    }

    /// Whether logind counts the computer as docked: an external monitor
    /// or a dock. logind leaves the lid alone then, by default.
    pub fn docked(&self) -> Result<bool, String> {
        use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
        let manager = self.connection.with_proxy(LOGIND, PATH, CALL);
        manager.get(MANAGER, "Docked").map_err(error)
    }

    /// Whether something blocks idle through logind.
    pub fn idle_blocked(&self) -> Result<bool, String> {
        use dbus::blocking::stdintf::org_freedesktop_dbus::Properties;
        let manager = self.connection.with_proxy(LOGIND, PATH, CALL);
        let blocked: String = manager.get(MANAGER, "BlockInhibited").map_err(error)?;
        Ok(blocked.split(':').any(|what| what == "idle"))
    }

    /// Asks logind to suspend. Its block inhibitors and other users'
    /// logins count; nothing is asked of the user.
    pub fn suspend(&self) -> Result<(), String> {
        let manager = self.connection.with_proxy(LOGIND, PATH, Duration::from_secs(10));
        manager
            .method_call::<(), _, _, _>(MANAGER, "Suspend", (false,))
            .map_err(error)
    }

    /// Reads what came: sleep, in the order it came.
    pub fn handle(&mut self) -> Result<Vec<Sleep>, String> {
        let channel = self.connection.channel();
        channel.flush();
        if channel.read_write(Some(Duration::ZERO)).is_err() {
            return Err("the system bus closed the connection".into());
        }
        let mut sleep = Vec::new();
        while let Some(message) = channel.pop_message() {
            if let Some(s) = prepare_for_sleep(&message) {
                sleep.push(s);
            } else if is_lock(&message, self.session.as_ref()) {
                sleep.push(Sleep::Lock);
            } else if lid_closed(&message) {
                sleep.push(Sleep::LidClosed);
            }
        }
        Ok(sleep)
    }
}

fn is_lock(message: &Message, session: Option<&dbus::Path>) -> bool {
    message.msg_type() == MessageType::Signal
        && message.interface().as_deref() == Some(SESSION)
        && message.member().as_deref() == Some("Lock")
        && session.is_some_and(|session| message.path().as_ref() == Some(session))
}

/// UPower's `LidIsClosed` changed to true.
fn lid_closed(message: &Message) -> bool {
    use dbus::arg::{PropMap, prop_cast};
    let ours = message.msg_type() == MessageType::Signal
        && message.interface().as_deref() == Some(PROPERTIES)
        && message.member().as_deref() == Some("PropertiesChanged")
        && message.path().as_deref() == Some(UPOWER_PATH);
    if !ours {
        return false;
    }
    match message.read2::<String, PropMap>() {
        Ok((interface, changed)) if interface == UPOWER => {
            prop_cast::<bool>(&changed, "LidIsClosed").copied() == Some(true)
        }
        _ => false,
    }
}

fn prepare_for_sleep(message: &Message) -> Option<Sleep> {
    let ours = message.msg_type() == MessageType::Signal
        && message.interface().as_deref() == Some(MANAGER)
        && message.member().as_deref() == Some("PrepareForSleep");
    match message.read1::<bool>() {
        Ok(true) if ours => Some(Sleep::Before),
        Ok(false) if ours => Some(Sleep::After),
        _ => None,
    }
}
