// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The idle policy's part of the compositor: its idle notifications
//! (`ext-idle-notify-v1`, which count the compositor's idle inhibitors),
//! and turning the screens off (`wlr-output-power-management-v1`, which
//! needs the `outputs` privilege).

use std::{os::fd::AsRawFd, time::Duration};

use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::ReadEventsGuard,
    delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_output::WlOutput,
        wl_registry::{self, WlRegistry},
        wl_seat::WlSeat,
    },
};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};
use wayland_protocols_wlr::output_power_management::v1::client::{
    zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1,
    zwlr_output_power_v1::{self, Mode, ZwlrOutputPowerV1},
};

use crate::{files::log, policy::Stage};

/// `wl_output`'s version: `release` came with version 3. Older ones have no
/// request to let go of one.
const OUTPUT: u32 = 3;

pub struct Wayland {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
}

struct State {
    notifier: ExtIdleNotifierV1,
    seat: WlSeat,
    outputs: Vec<(u32, WlOutput)>,
    power: Option<ZwlrOutputPowerManagerV1>,
    /// The outputs turned off.
    off: Vec<ZwlrOutputPowerV1>,
    notifications: Vec<(Stage, ExtIdleNotificationV1)>,
    /// What came: a stage, and whether the user is idle for it.
    events: Vec<(Stage, bool)>,
}

impl Wayland {
    /// Connects to the compositor in the environment.
    pub fn connect() -> Result<Wayland, String> {
        let connection = Connection::connect_to_env().map_err(|e| format!("the compositor: {e}"))?;
        let (globals, queue) =
            registry_queue_init::<State>(&connection).map_err(|e| format!("the compositor: {e}"))?;
        let qh = queue.handle();
        fn missing(what: &'static str) -> impl Fn(wayland_client::globals::BindError) -> String {
            move |e| format!("the compositor has no {what}: {e}")
        }
        let notifier = globals
            .bind(&qh, 1..=1, ())
            .map_err(missing("ext_idle_notifier_v1"))?;
        let seat = globals.bind(&qh, 1..=1, ()).map_err(missing("wl_seat"))?;
        let power = globals.bind(&qh, 1..=1, ()).ok();
        if power.is_none() {
            log("idle: the screens are not turned off: reika-session needs the \"outputs\" privilege");
        }
        let outputs = globals.contents().with_list(|list| {
            let outputs = list.iter().filter(|g| g.interface == "wl_output");
            outputs
                .map(|g| {
                    (
                        g.name,
                        globals.registry().bind(g.name, g.version.min(OUTPUT), &qh, ()),
                    )
                })
                .collect()
        });
        let state = State {
            notifier,
            seat,
            outputs,
            power,
            off: Vec::new(),
            notifications: Vec::new(),
            events: Vec::new(),
        };
        Ok(Wayland {
            connection,
            queue,
            state,
        })
    }

    /// New idle notifications, so the times start from now. What the old
    /// ones would have said is dropped.
    pub fn watch(&mut self, times: &[(Stage, Duration)]) {
        for (_, old) in self.state.notifications.drain(..) {
            old.destroy();
        }
        self.state.events.clear();
        for &(stage, time) in times {
            self.notify(stage, time);
        }
    }

    /// The same for one stage; the others go on.
    pub fn watch_again(&mut self, stage: Stage, time: Duration) {
        self.state.notifications.retain(|(of, old)| {
            if *of == stage {
                old.destroy();
            }
            *of != stage
        });
        self.state.events.retain(|(of, _)| *of != stage);
        self.notify(stage, time);
    }

    fn notify(&mut self, stage: Stage, time: Duration) {
        let ms = u32::try_from(time.as_millis()).unwrap_or(u32::MAX);
        let qh = self.queue.handle();
        let notification = self
            .state
            .notifier
            .get_idle_notification(ms, &self.state.seat, &qh, stage);
        self.state.notifications.push((stage, notification));
    }

    /// Turns every screen off, or on again.
    pub fn screens(&mut self, on: bool) {
        if on {
            for power in self.state.off.drain(..) {
                power.set_mode(Mode::On);
                power.destroy();
            }
            return;
        }
        let Some(manager) = &self.state.power else {
            return;
        };
        let qh = self.queue.handle();
        for (_, output) in &self.state.outputs {
            let power = manager.get_output_power(output, &qh, ());
            power.set_mode(Mode::Off);
            self.state.off.push(power);
        }
    }

    pub fn flush(&self) -> Result<(), String> {
        self.connection
            .flush()
            .map_err(|e| format!("the compositor: {e}"))
    }

    /// Before waiting: what was read already is handled first.
    pub fn prepare(&mut self) -> Result<ReadEventsGuard, String> {
        loop {
            if let Some(guard) = self.queue.prepare_read() {
                return Ok(guard);
            }
            self.dispatch_pending()?;
        }
    }

    pub fn fd(guard: &ReadEventsGuard) -> i32 {
        guard.connection_fd().as_raw_fd()
    }

    pub fn read(guard: ReadEventsGuard) -> Result<(), String> {
        match guard.read() {
            Ok(_) => Ok(()),
            Err(wayland_client::backend::WaylandError::Io(e))
                if e.kind() == std::io::ErrorKind::WouldBlock =>
            {
                Ok(())
            }
            Err(e) => Err(format!("the compositor: {e}")),
        }
    }

    /// What came since the last time.
    pub fn dispatch_pending(&mut self) -> Result<Vec<(Stage, bool)>, String> {
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(|e| format!("the compositor: {e}"))?;
        Ok(std::mem::take(&mut self.state.events))
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        state: &mut State,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        qh: &QueueHandle<State>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == "wl_output" => {
                let output = registry.bind(name, version.min(OUTPUT), qh, ());
                state.outputs.push((name, output));
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.outputs.retain(|(n, output)| {
                    if *n == name && output.version() >= OUTPUT {
                        output.release();
                    }
                    *n != name
                });
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtIdleNotificationV1, Stage> for State {
    fn event(
        state: &mut State,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        stage: &Stage,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        match event {
            ext_idle_notification_v1::Event::Idled => state.events.push((*stage, true)),
            ext_idle_notification_v1::Event::Resumed => state.events.push((*stage, false)),
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputPowerV1, ()> for State {
    fn event(
        state: &mut State,
        power: &ZwlrOutputPowerV1,
        event: zwlr_output_power_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
        if let zwlr_output_power_v1::Event::Failed = event {
            log("idle: an output could not be turned off");
            state.off.retain(|p| p != power);
            power.destroy();
        }
    }
}

delegate_noop!(State: ignore WlSeat);
delegate_noop!(State: ignore WlOutput);
delegate_noop!(State: ExtIdleNotifierV1);
delegate_noop!(State: ZwlrOutputPowerManagerV1);
