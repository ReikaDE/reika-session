// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The idle policy's part of logind: its delay before sleep (to lock
//! first, as swayidle `-w` did), its idle inhibitors (`systemd-inhibit
//! --what=idle`, and the battery applet's switch), and sleep.

use std::{os::fd::RawFd, time::Duration};

use dbus::{Message, arg::OwnedFd, blocking::Connection, channel::Channel, message::MessageType};

const LOGIND: &str = "org.freedesktop.login1";
const PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const CALL: Duration = Duration::from_secs(2);

pub struct Logind {
    connection: Connection,
    /// logind's delay before sleep, while it is held.
    delay: Option<OwnedFd>,
}

/// What came from logind.
#[derive(Debug, PartialEq, Eq)]
pub enum Sleep {
    /// About to sleep.
    Before,
    After,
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
        connection
            .with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", CALL)
            .method_call::<(), _, _, _>("org.freedesktop.DBus", "AddMatch", (rule,))
            .map_err(error)?;
        Ok(Logind {
            connection,
            delay: None,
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
            }
        }
        Ok(sleep)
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
