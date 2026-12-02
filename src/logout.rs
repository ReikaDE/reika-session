// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The first step of logging out: waiting for programs. This only decides
//! what to do (`Effect`), and `session.rs` does it.
//!
//! There is no time limit. Only the user goes on without an answer, or a
//! signal, as nobody may be there to answer. Each wait has a number, so
//! that a late message about an earlier one changes nothing. Whatever is
//! handled first decides: a cancel or the last window's closing, not both.
//!
//! **Restart and shut down log out first,** and logind is asked only once
//! the session has ended (`then`). A cancel cancels them, too, and so does
//! the end by a signal or a compositor that ended.

use std::time::{Duration, Instant};

/// When the user is told what is still open.
pub const NOTIFY_AFTER: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// The keys, or `reika-session logout`.
    Logout,
    /// From the power menu, or `reika-session logout --restart` and
    /// `--shutdown`: a logout, and then this.
    LogoutThen(Then),
    /// From the menu, or `reika-session logout --cancel`.
    Cancel,
    /// From the menu, or `reika-session logout --now`.
    Now,
    /// The menu was closed without a choice, or "keep waiting".
    MenuClosed,
    Open {
        id: u32,
        locked: bool,
        names: Vec<String>,
    },
    Gone {
        id: u32,
    },
    /// The compositor closed the connection.
    Disconnected,
    /// A signal, or the compositor ended.
    MustEnd,
}

/// What happens after the session has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Then {
    Restart,
    ShutDown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Ask(u32),
    Cancel(u32),
    Show(u32),
    /// Tell the user what is open, instead of what was told before.
    Notify(Vec<String>),
    CloseNotification,
    OpenMenu,
    CloseMenu,
    /// The second step, which cannot be canceled.
    End,
}

#[derive(Debug)]
struct Waiting {
    id: u32,
    since: Instant,
    locked: bool,
    names: Vec<String>,
    notified: Option<Vec<String>>,
    menu: bool,
}

#[derive(Debug)]
enum Phase {
    Running,
    Waiting(Waiting),
    Ending,
}

#[derive(Debug)]
pub struct Logout {
    phase: Phase,
    last_id: u32,
    connected: bool,
    then: Option<Then>,
}

impl Logout {
    pub fn new() -> Logout {
        Logout {
            phase: Phase::Running,
            last_id: 0,
            connected: true,
            then: None,
        }
    }

    /// What to do once the session has ended.
    pub fn then(&self) -> Option<Then> {
        self.then.filter(|_| matches!(self.phase, Phase::Ending))
    }

    /// What to do, and what to tell whoever asked (for a command).
    pub fn handle(&mut self, now: Instant, input: Input) -> (Vec<Effect>, &'static str) {
        if matches!(self.phase, Phase::Ending) {
            return (vec![], "The session is already ending.");
        }
        if input == Input::Disconnected {
            self.connected = false;
        }
        let input = match input {
            Input::LogoutThen(then) => {
                self.then = Some(then);
                Input::Logout
            }
            input => input,
        };
        match (&mut self.phase, input) {
            (_, Input::MustEnd) => {
                self.then = None;
                (self.end(), "Logging out.")
            }
            (_, Input::Now) => (self.end(), "Logging out."),
            (Phase::Running, Input::Logout) => {
                self.last_id = self.last_id.wrapping_add(1);
                let id = self.last_id;
                let menu = !self.connected;
                self.phase = Phase::Waiting(Waiting {
                    id,
                    since: now,
                    locked: false,
                    names: Vec::new(),
                    notified: None,
                    menu,
                });
                if menu {
                    // The windows cannot be asked: only the user decides.
                    return (
                        vec![Effect::OpenMenu],
                        "The windows cannot be asked to close. Choose in the menu, or use --now or --cancel.",
                    );
                }
                (vec![Effect::Ask(id)], "Asking the programs to close.")
            }
            (Phase::Running, Input::Cancel) => (vec![], "There is no logout to cancel."),
            (Phase::Running, _) => (vec![], ""),
            (Phase::Waiting(w), Input::Logout) if w.locked => {
                (vec![], "Still waiting. Unlock the session to choose.")
            }
            (Phase::Waiting(w), Input::Logout) => {
                let effects = if w.menu { vec![] } else { vec![Effect::OpenMenu] };
                w.menu = true;
                (
                    effects,
                    "Still waiting. Choose in the menu, or use --now or --cancel.",
                )
            }
            (Phase::Waiting(w), Input::Cancel) => {
                let mut effects = vec![Effect::Cancel(w.id)];
                effects.extend(leave(w));
                self.phase = Phase::Running;
                self.then = None;
                (effects, "The logout was canceled.")
            }
            (Phase::Waiting(w), Input::Disconnected) => {
                let effects = leave(w);
                self.phase = Phase::Running;
                self.then = None;
                (effects, "")
            }
            (Phase::Waiting(w), Input::MenuClosed) => {
                w.menu = false;
                (vec![], "")
            }
            (Phase::Waiting(w), Input::Gone { id }) if id == w.id => (self.end(), ""),
            (Phase::Waiting(w), Input::Open { id, locked, names }) if id == w.id => {
                w.names = names;
                w.locked = locked;
                let mut effects = Vec::new();
                if locked && std::mem::take(&mut w.menu) {
                    effects.push(Effect::CloseMenu);
                }
                effects.extend(self.tick(now));
                (effects, "")
            }
            // About an earlier wait.
            (Phase::Waiting(_), Input::Gone { .. } | Input::Open { .. }) => (vec![], ""),
            (_, Input::LogoutThen(_)) | (Phase::Ending, _) => unreachable!("handled above"),
        }
    }

    /// Tells the user what is open once it is time, and when that changes.
    /// Not while locked: that waits for the next change, which unlocking is.
    pub fn tick(&mut self, now: Instant) -> Vec<Effect> {
        let Phase::Waiting(w) = &mut self.phase else {
            return vec![];
        };
        let early = now.duration_since(w.since) < NOTIFY_AFTER;
        if early || w.locked || w.names.is_empty() || w.notified.as_ref() == Some(&w.names) {
            return vec![];
        }
        let first = w.notified.is_none();
        w.notified = Some(w.names.clone());
        let mut effects = vec![Effect::Notify(w.names.clone())];
        if first {
            effects.push(Effect::Show(w.id));
        }
        effects
    }

    /// When `tick` has something to do, if nothing happens before.
    pub fn deadline(&self) -> Option<Instant> {
        match &self.phase {
            Phase::Waiting(w) if w.notified.is_none() && !w.locked && !w.names.is_empty() => {
                Some(w.since + NOTIFY_AFTER)
            }
            _ => None,
        }
    }

    fn end(&mut self) -> Vec<Effect> {
        let phase = std::mem::replace(&mut self.phase, Phase::Ending);
        let mut effects = match phase {
            Phase::Waiting(mut w) => leave(&mut w),
            _ => Vec::new(),
        };
        effects.push(Effect::End);
        effects
    }
}

fn leave(w: &mut Waiting) -> Vec<Effect> {
    let mut effects = Vec::new();
    if w.menu {
        effects.push(Effect::CloseMenu);
    }
    if w.notified.is_some() {
        effects.push(Effect::CloseNotification);
    }
    effects
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: Duration = Duration::from_secs(3600);

    fn open(id: u32, locked: bool, names: &[&str]) -> Input {
        Input::Open {
            id,
            locked,
            names: names.iter().map(|n| n.to_string()).collect(),
        }
    }

    fn waiting(now: Instant) -> Logout {
        let mut logout = Logout::new();
        assert_eq!(logout.handle(now, Input::Logout).0, [Effect::Ask(1)]);
        logout
    }

    #[test]
    fn restart_and_shut_down_come_after_the_logout() {
        let now = Instant::now();
        let restart = || Input::LogoutThen(Then::Restart);
        let mut logout = Logout::new();
        assert_eq!(logout.handle(now, restart()).0, [Effect::Ask(1)]);
        assert_eq!(logout.then(), None, "not before the end");
        assert_eq!(logout.handle(now, Input::Gone { id: 1 }).0, [Effect::End]);
        assert_eq!(logout.then(), Some(Then::Restart));

        // A cancel cancels it, and a plain logout afterward is plain.
        let mut logout = Logout::new();
        logout.handle(now, Input::LogoutThen(Then::ShutDown));
        logout.handle(now, Input::Cancel);
        logout.handle(now, Input::Logout);
        logout.handle(now, Input::Gone { id: 2 });
        assert_eq!(logout.then(), None);

        // Chosen while waiting, and "log out anyway".
        let mut logout = waiting(now);
        assert_eq!(
            logout.handle(now, Input::LogoutThen(Then::ShutDown)).0,
            [Effect::OpenMenu]
        );
        assert_eq!(logout.handle(now, Input::Now).0, [Effect::CloseMenu, Effect::End]);
        assert_eq!(logout.then(), Some(Then::ShutDown));

        // Not after a signal, or without the compositor.
        let mut logout = Logout::new();
        logout.handle(now, restart());
        logout.handle(now, Input::MustEnd);
        assert_eq!(logout.then(), None);
        let mut logout = Logout::new();
        logout.handle(now, restart());
        logout.handle(now, Input::Disconnected);
        assert_eq!(logout.then(), None);
        // Refused while it ends.
        logout.handle(now, Input::Now);
        assert_eq!(logout.handle(now, restart()).0, []);
        assert_eq!(logout.then(), None);
    }

    #[test]
    fn it_ends_when_every_window_is_gone() {
        let now = Instant::now();
        let mut logout = waiting(now);
        assert_eq!(logout.handle(now, Input::Gone { id: 0 }).0, []);
        assert_eq!(logout.handle(now, Input::Gone { id: 1 }).0, [Effect::End]);
    }

    #[test]
    fn it_waits_without_a_limit() {
        let start = Instant::now();
        let mut logout = waiting(start);
        assert_eq!(logout.handle(start, open(1, false, &["Save?"])).0, []);
        assert_eq!(logout.deadline(), Some(start + NOTIFY_AFTER));
        let before = start + NOTIFY_AFTER - Duration::from_millis(1);
        assert_eq!(logout.tick(before), []);
        assert_eq!(
            logout.tick(start + NOTIFY_AFTER),
            [Effect::Notify(vec!["Save?".into()]), Effect::Show(1)]
        );
        assert_eq!(logout.deadline(), None);
        for hours in 1..100 {
            assert_eq!(logout.tick(start + HOUR * hours), []);
        }
        // A changed list is told again, but nothing is shown again.
        let late = start + HOUR * 100;
        assert_eq!(
            logout.handle(late, open(1, false, &["Other"])).0,
            [Effect::Notify(vec!["Other".into()])]
        );
        assert_eq!(
            logout.handle(late, Input::Gone { id: 1 }).0,
            [Effect::CloseNotification, Effect::End]
        );
    }

    #[test]
    fn logging_out_again_opens_one_menu() {
        let now = Instant::now();
        let mut logout = waiting(now);
        assert_eq!(logout.handle(now, Input::Logout).0, [Effect::OpenMenu]);
        assert_eq!(logout.handle(now, Input::Logout).0, [], "it is open");
        assert_eq!(logout.handle(now, Input::MenuClosed).0, []);
        assert_eq!(logout.handle(now, Input::Logout).0, [Effect::OpenMenu]);
        assert_eq!(logout.handle(now, Input::Now).0, [Effect::CloseMenu, Effect::End]);
    }

    #[test]
    fn a_cancel_and_the_last_window_have_one_result() {
        let now = Instant::now();
        let mut logout = waiting(now);
        assert_eq!(logout.handle(now, Input::Cancel).0, [Effect::Cancel(1)]);
        assert_eq!(logout.handle(now, Input::Gone { id: 1 }).0, [], "too late");
        assert_eq!(logout.handle(now, Input::Cancel).0, [], "nothing to cancel");
        assert_eq!(logout.handle(now, Input::Logout).0, [Effect::Ask(2)]);
        assert_eq!(logout.handle(now, Input::Gone { id: 1 }).0, [], "the first's");
        assert_eq!(logout.handle(now, open(1, true, &["x"])).0, []);
        assert_eq!(logout.handle(now, Input::Gone { id: 2 }).0, [Effect::End]);
        for input in [Input::Cancel, Input::Now, Input::Logout, Input::MustEnd] {
            assert_eq!(logout.handle(now, input).0, [], "refused while it ends");
        }
    }

    #[test]
    fn nothing_is_shown_while_locked() {
        let start = Instant::now();
        let late = start + HOUR;
        let mut logout = waiting(start);
        logout.handle(start, Input::Logout);
        assert_eq!(logout.handle(start, open(1, true, &["a"])).0, [Effect::CloseMenu]);
        assert_eq!(logout.deadline(), None);
        assert_eq!(logout.tick(late), []);
        assert_eq!(logout.handle(late, Input::Logout).0, [], "no menu");
        assert_eq!(logout.handle(late, open(1, true, &["b"])).0, []);
        assert_eq!(
            logout.handle(late, open(1, false, &["b"])).0,
            [Effect::Notify(vec!["b".into()]), Effect::Show(1)]
        );
        logout.handle(late, open(1, true, &["c"]));
        assert_eq!(
            logout.handle(late, Input::Gone { id: 1 }).0,
            [Effect::CloseNotification, Effect::End]
        );
    }

    #[test]
    fn a_signal_ends_it_at_once() {
        let now = Instant::now();
        assert_eq!(Logout::new().handle(now, Input::MustEnd).0, [Effect::End]);
        let mut logout = waiting(now);
        logout.handle(now, open(1, true, &["a"]));
        assert_eq!(logout.handle(now, Input::MustEnd).0, [Effect::End]);
    }

    #[test]
    fn without_the_connection_only_the_user_goes_on() {
        let now = Instant::now();
        let mut logout = waiting(now);
        logout.handle(now, Input::Logout);
        assert_eq!(
            logout.handle(now, Input::Disconnected).0,
            [Effect::CloseMenu],
            "the compositor goes on as before, and so does this"
        );
        assert_eq!(logout.handle(now, Input::Logout).0, [Effect::OpenMenu]);
        assert_eq!(logout.tick(now + HOUR), []);
        assert_eq!(logout.handle(now, Input::Now).0, [Effect::CloseMenu, Effect::End]);
    }
}
