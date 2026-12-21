// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `reika-session tray`, for `reika-tray.service`: the list of the tray's
//! icons, `org.kde.StatusNotifierWatcher`. Programs register their icons
//! here, and the shell (or Waybar) shows them.
//!
//! **It is apart from the shell because programs register once.** Qt's and
//! others do it again only after the name had no owner. If the shell had the
//! name and crashed, the next in the bus's queue would get it: `kded6` waits
//! there for the names of all its modules, also of those it does not load,
//! and then answers nothing. No icon would show until the next login.

use std::{
    io,
    os::{
        fd::RawFd,
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixDatagram},
    },
    time::{Duration, Instant},
};

use dbus::{
    Message, MethodErr,
    arg::{PropMap, RefArg, Variant},
    blocking::{Connection, stdintf::org_freedesktop_dbus::Properties},
    message::MessageType,
};

use crate::{
    bus::Bus,
    files::{self, Files, log},
    inhibit::{call, connect},
    session::KDED,
    sys,
};

const NAME: &str = "org.kde.StatusNotifierWatcher";
const PATH: &str = "/StatusNotifierWatcher";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// What an item is at if its program gives only a name.
const ITEM_PATH: &str = "/StatusNotifierItem";
/// How long whoever has the name may take to say what it lists.
const ASK: Duration = Duration::from_secs(2);
/// How long kded6 may take to end.
const KDED_ENDS: Duration = Duration::from_secs(4);
/// How many icons one program may register, and all of them.
const PER_PROGRAM: usize = 64;
const ALL: usize = 1024;

/// An icon: what its program registered, and the name that must stay on the
/// bus for it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    service: String,
    owner: String,
}

/// The icons, in the order they came.
#[derive(Debug, Default)]
struct Items(Vec<Item>);

impl Item {
    /// Programs give a bus name, or an object path of their own connection,
    /// or both together.
    fn parse(service: &str, caller: &str) -> Option<Item> {
        let service = if service.starts_with('/') {
            format!("{caller}{service}")
        } else {
            service.to_owned()
        };
        let (owner, path) = match service.find('/') {
            Some(slash) => service.split_at(slash),
            None => (service.as_str(), ITEM_PATH),
        };
        dbus::strings::BusName::new(owner).ok()?;
        dbus::Path::new(path).ok()?;
        (path != "/").then(|| Item {
            owner: owner.to_owned(),
            service: service.clone(),
        })
    }
}

impl Items {
    /// Whether it is a new one.
    fn add(&mut self, item: Item) -> bool {
        let theirs = self.0.iter().filter(|i| i.owner == item.owner).count();
        let new = !self.0.contains(&item) && theirs < PER_PROGRAM && self.0.len() < ALL;
        if new {
            self.0.push(item);
        }
        new
    }

    /// A name left the bus: the items that went with it.
    fn left(&mut self, name: &str) -> Vec<Item> {
        let (gone, stay) = std::mem::take(&mut self.0)
            .into_iter()
            .partition(|i| i.owner == name);
        self.0 = stay;
        gone
    }

    fn services(&self) -> Vec<String> {
        self.0.iter().map(|i| i.service.clone()).collect()
    }
}

struct Tray {
    connection: Connection,
    items: Items,
}

/// `reika-session tray`: runs until it is stopped.
pub fn run() -> Result<(), String> {
    files::open_log(false);
    let files = Files::new()?;
    let error = |e: dbus::Error| format!("tray: the user's D-Bus: {e}");
    let connection = connect(files.dir()).map_err(error)?;
    let mut tray = Tray {
        connection,
        items: Items::default(),
    };
    tray.take_name(&files).map_err(error)?;
    // The shell starts after this.
    if let Err(e) = ready() {
        log(&format!("tray: telling systemd: {e}"));
    }
    loop {
        tray.handle()?;
        let mut poll = [sys::poll_fd(tray.fd(), libc::POLLIN)];
        sys::wait(&mut poll, None).map_err(|e| format!("tray: {e}"))?;
    }
}

/// `sd_notify("READY=1")`.
fn ready() -> io::Result<()> {
    let Some(path) = std::env::var_os("NOTIFY_SOCKET") else {
        return Ok(());
    };
    let bytes = path.as_encoded_bytes();
    let address = match bytes.strip_prefix(b"@") {
        Some(name) => SocketAddr::from_abstract_name(name)?,
        None => SocketAddr::from_pathname(&path)?,
    };
    UnixDatagram::unbound()?
        .send_to_addr(b"READY=1", &address)
        .map(drop)
}

impl Tray {
    fn fd(&self) -> RawFd {
        self.connection.channel().watch().fd
    }

    /// Requests the name: whether it is ours now. Without `queue`, a name
    /// that another has stays theirs, and ours is not kept for later.
    fn request(&self, queue: bool) -> Result<bool, dbus::Error> {
        let flags = if queue { 0u32 } else { 4 };
        let answer = call(&self.connection, "RequestName", (NAME, flags))?;
        // 1: ours now. 4: it was already.
        Ok(matches!(answer.read1::<u32>()?, 1 | 4))
    }

    fn owner(&self, name: &str) -> Option<String> {
        call(&self.connection, "GetNameOwner", (name,)).ok()?.read1().ok()
    }

    /// Takes the name, also from a kded6 that has it and lists nothing. From
    /// anyone else, only once they give it up.
    fn take_name(&self, files: &Files) -> Result<(), dbus::Error> {
        if !self.request(false)? && self.kded_blocks() {
            log("tray: kded6 has the tray's name and offers nothing: it ends");
            if let Ok(bus) = Bus::connect(files.dir())
                && let Some(unit) = bus.unit_of_name(KDED).filter(|u| u.ends_with(".service"))
            {
                // KDE's programs start it again when they need it.
                bus.stop(&[unit], Instant::now() + KDED_ENDS);
            }
        }
        if self.request(true)? {
            log("tray: serving the list of icons");
        } else {
            log("tray: another program has the list of icons; this one waits for its place");
        }
        Ok(())
    }

    fn kded_blocks(&self) -> bool {
        let owner = self.owner(NAME);
        if owner.is_none() || owner != self.owner(KDED) {
            return false;
        }
        let watcher = self.connection.with_proxy(NAME, PATH, ASK);
        watcher
            .get::<Vec<String>>(NAME, "RegisteredStatusNotifierItems")
            .is_err()
    }

    /// Reads what came, and answers it. Messages that came during a call
    /// wait without making the socket readable, so before every wait.
    fn handle(&mut self) -> Result<(), String> {
        let channel = self.connection.channel();
        channel.flush();
        if channel.read_write(Some(Duration::ZERO)).is_err() {
            return Err("tray: the user's D-Bus closed the connection".into());
        }
        while let Some(message) = self.connection.channel().pop_message() {
            match message.msg_type() {
                MessageType::MethodCall => {
                    let reply = self.reply(&message);
                    let reply = reply.unwrap_or_else(|e| e.to_message(&message));
                    if !message.get_no_reply() {
                        let _ = self.connection.channel().send(reply);
                    }
                }
                MessageType::Signal => self.signal(&message),
                _ => {}
            }
        }
        self.connection.channel().flush();
        Ok(())
    }

    fn signal(&mut self, message: &Message) {
        let from_bus = message.sender().as_deref() == Some("org.freedesktop.DBus");
        if !from_bus || message.member().as_deref() != Some("NameOwnerChanged") {
            return;
        }
        let Ok((name, _old, new)) = message.read3::<&str, &str, &str>() else {
            return;
        };
        if new.is_empty() {
            for item in self.items.left(name) {
                log(&format!("tray: - {}", item.service));
                self.emit("StatusNotifierItemUnregistered", Some(&item.service));
            }
        }
    }

    fn emit(&self, signal: &str, service: Option<&str>) {
        if let Ok(signal) = Message::new_signal(PATH, NAME, signal) {
            let signal = match service {
                Some(service) => signal.append1(service),
                None => signal,
            };
            let _ = self.connection.channel().send(signal);
        }
    }

    fn reply(&mut self, message: &Message) -> Result<Message, MethodErr> {
        let path = message.path().map(|p| p.to_string()).unwrap_or_default();
        let interface = message.interface().map(|i| i.to_string()).unwrap_or_default();
        let member = message.member().map(|m| m.to_string()).unwrap_or_default();
        let ours = path == PATH;
        match (interface.as_str(), member.as_str()) {
            ("org.freedesktop.DBus.Peer", "Ping") => Ok(message.method_return()),
            ("org.freedesktop.DBus.Introspectable", "Introspect") => {
                Ok(message.method_return().append1(introspect(&path)))
            }
            // Callers may leave the interface out.
            (NAME | "", "RegisterStatusNotifierItem") if ours => self.register(message),
            (NAME | "", "RegisterStatusNotifierHost") if ours => {
                self.emit("StatusNotifierHostRegistered", None);
                Ok(message.method_return())
            }
            (PROPERTIES, "Get") if ours => {
                let (_, name) = message
                    .read2::<&str, &str>()
                    .map_err(|_| MethodErr::invalid_arg("interface and property"))?;
                let value = self.properties().remove(name);
                let value = value.ok_or_else(|| MethodErr::no_property(name))?;
                Ok(message.method_return().append1(value))
            }
            (PROPERTIES, "GetAll") if ours => Ok(message.method_return().append1(self.properties())),
            (PROPERTIES, "Set") if ours => Err(MethodErr::ro_property("all of them")),
            _ => Err(MethodErr::no_method(&member)),
        }
    }

    fn properties(&self) -> PropMap {
        fn value<T: RefArg + 'static>(value: T) -> Variant<Box<dyn RefArg>> {
            Variant(Box::new(value))
        }
        PropMap::from([
            (
                "RegisteredStatusNotifierItems".into(),
                value(self.items.services()),
            ),
            // Always, as KDE says it: programs that start before the shell,
            // or while it restarts, would do without an icon otherwise.
            ("IsStatusNotifierHostRegistered".into(), value(true)),
            ("ProtocolVersion".into(), value(0i32)),
        ])
    }

    fn register(&mut self, message: &Message) -> Result<Message, MethodErr> {
        let service: &str = message.read1().map_err(|_| MethodErr::invalid_arg("service"))?;
        let caller = message.sender().map(|s| s.to_string()).unwrap_or_default();
        let item = Item::parse(service, &caller).ok_or_else(|| MethodErr::invalid_arg("service"))?;
        // One without an owner would never leave the list.
        if self.owner(&item.owner).is_none() {
            return Err(MethodErr::failed("nobody has that name"));
        }
        let service = item.service.clone();
        if self.items.add(item) {
            log(&format!("tray: + {service}"));
            self.emit("StatusNotifierItemRegistered", Some(&service));
        }
        Ok(message.method_return())
    }
}

fn introspect(path: &str) -> String {
    let body = match path {
        PATH => format!(
            r#"<interface name="{NAME}">
<method name="RegisterStatusNotifierItem"><arg name="service" type="s" direction="in"/></method>
<method name="RegisterStatusNotifierHost"><arg name="service" type="s" direction="in"/></method>
<property name="RegisteredStatusNotifierItems" type="as" access="read"/>
<property name="IsStatusNotifierHostRegistered" type="b" access="read"/>
<property name="ProtocolVersion" type="i" access="read"/>
<signal name="StatusNotifierItemRegistered"><arg type="s"/></signal>
<signal name="StatusNotifierItemUnregistered"><arg type="s"/></signal>
<signal name="StatusNotifierHostRegistered"/>
</interface>
<interface name="{PROPERTIES}">
<method name="Get"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
<method name="GetAll"><arg type="s" direction="in"/><arg type="a{{sv}}" direction="out"/></method>
</interface>"#
        ),
        "/" => format!(r#"<node name="{}"/>"#, &PATH[1..]),
        _ => String::new(),
    };
    format!(
        "<!DOCTYPE node PUBLIC \"-//freedesktop//DTD D-BUS Object Introspection 1.0//EN\" \
         \"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd\">\n<node>\n{body}\n</node>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(service: &str) -> Item {
        Item::parse(service, ":1.7").unwrap()
    }

    #[test]
    fn programs_name_their_icons_in_three_ways() {
        // Qt; libayatana-appindicator; and Steam.
        assert_eq!(
            item("org.kde.StatusNotifierItem-12-1").owner,
            "org.kde.StatusNotifierItem-12-1"
        );
        let own = item("/org/ayatana/NotificationItem/steam");
        assert_eq!(own.service, ":1.7/org/ayatana/NotificationItem/steam");
        assert_eq!(own.owner, ":1.7");
        assert_eq!(item(":1.42/StatusNotifierItem").owner, ":1.42");
        for bad in [
            "",
            "/",
            "noname",
            ":1.4/",
            ":1.4//a",
            "a b.c",
            ":1.4/a b",
            "org.a\n.b",
        ] {
            assert_eq!(Item::parse(bad, ":1.7"), None, "{bad:?}");
        }
    }

    #[test]
    fn icons_stay_until_their_name_leaves() {
        let mut items = Items::default();
        assert!(items.add(item("org.a.b")));
        assert!(items.add(item("/one")));
        assert!(items.add(item("/two")));
        assert!(!items.add(item("/two")), "once");
        assert_eq!(items.services(), ["org.a.b", ":1.7/one", ":1.7/two"]);
        assert!(items.left(":1.8").is_empty());
        assert_eq!(items.left(":1.7"), [item("/one"), item("/two")]);
        assert_eq!(items.services(), ["org.a.b"]);
    }

    #[test]
    fn there_are_limits() {
        let mut items = Items::default();
        for i in 0..PER_PROGRAM {
            assert!(items.add(item(&format!("/i{i}"))));
        }
        assert!(!items.add(item("/more")), "too many from one program");
        assert!(items.add(item(":1.8/one")), "others still may");
    }
}
