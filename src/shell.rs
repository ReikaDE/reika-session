// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the session does when the shell has crashed too often:
//! `reika-shell.service` stops restarting it after four starts in a minute,
//! and its `OnFailure=` starts Waybar, polkit-gnome, and
//! `reika-shell-gave-up.service`, which runs `reika-session shell-gave-up`.

use std::time::Duration;

use crate::{
    bus::Bus,
    files::{self, Files, log},
};

/// mako, which D-Bus starts now that the shell is gone, can take a moment.
const NOTIFY: Duration = Duration::from_secs(10);
const TITLE: &str = "The shell stopped";
const TEXT: &str = "It crashed several times in a row, so the panel and the launcher are gone \
                    until the next login. The compositor's keys still work. To see why: \
                    journalctl --user -u reika-shell";

/// `reika-session shell-gave-up`: says so in a notification, if anything
/// can show one, and in the session's log.
pub fn gave_up() -> Result<(), String> {
    let files = Files::new()?;
    files::open_log(false);
    log("the shell crashed too often; the fallbacks start");
    if let Err(e) = Bus::notify_within(files.dir(), TITLE, TEXT, NOTIFY) {
        // A system without notifications is no failed unit.
        log(&format!(
            "the notification that the shell stopped was not shown: {e}"
        ));
    }
    Ok(())
}
