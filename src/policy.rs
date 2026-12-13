// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the idle policy does, and in which order, without the buses and the
//! compositor: `idle` feeds it what happened, and carries out its effects.
//!
//! - **Each stage acts once** when the compositor says that the user has
//!   been idle for its time, and is undone when they are back.
//! - **While anything inhibits,** idle notifications are ignored, and what
//!   was done is undone. When the last inhibitor goes, the timers start
//!   again: the compositor says "idle" only once, and that has passed.
//! - **Before sleep, the session is locked** and only then is sleep
//!   allowed to go on; after sleep, the timers start again.

/// The stages, in the order of their times.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    Dim,
    Off,
    Lock,
    Sleep,
}

#[cfg(test)]
pub const STAGES: [Stage; 4] = [Stage::Dim, Stage::Off, Stage::Lock, Stage::Sleep];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Dim,
    Undim,
    ScreensOff,
    ScreensOn,
    /// Lock, and do not wait for it.
    Lock,
    Suspend,
    /// Lock, and wait until it is locked or the time is up.
    LockAndWait,
    /// Let sleep go on (give back logind's delay).
    ReleaseSleep,
    /// Take logind's delay again.
    TakeSleep,
    /// New idle notifications, so the times start from now.
    Restart,
}

#[derive(Debug, Default)]
pub struct Policy {
    /// The stages that acted, and are not undone.
    acted: Vec<Stage>,
    inhibited: bool,
    /// Timed sleep, on this computer.
    sleeps: bool,
}

impl Policy {
    pub fn new(sleeps: bool) -> Policy {
        Policy {
            sleeps,
            ..Policy::default()
        }
    }

    /// Timed sleep turned on or off; a sleep stage that acted stays.
    pub fn set_sleeps(&mut self, sleeps: bool) {
        self.sleeps = sleeps;
    }

    pub fn inhibited(&self) -> bool {
        self.inhibited
    }

    /// The compositor says: idle for this stage's time.
    pub fn idled(&mut self, stage: Stage) -> Vec<Effect> {
        if self.inhibited || self.acted.contains(&stage) {
            return vec![];
        }
        let effect = match stage {
            Stage::Dim => Effect::Dim,
            Stage::Off => Effect::ScreensOff,
            Stage::Lock => Effect::Lock,
            Stage::Sleep if self.sleeps => Effect::Suspend,
            Stage::Sleep => return vec![],
        };
        self.acted.push(stage);
        vec![effect]
    }

    /// The compositor says: the user is back, for this stage.
    pub fn resumed(&mut self, stage: Stage) -> Vec<Effect> {
        if !self.acted.contains(&stage) {
            return vec![];
        }
        self.acted.retain(|s| *s != stage);
        undo(stage).into_iter().collect()
    }

    /// Whether anything inhibits now: a program over D-Bus, or logind's
    /// idle lock.
    pub fn set_inhibited(&mut self, now: bool) -> Vec<Effect> {
        if now == self.inhibited {
            return vec![];
        }
        self.inhibited = now;
        if now {
            self.undo_all()
        } else {
            vec![Effect::Restart]
        }
    }

    /// The times start again: new power times, or `SimulateUserActivity`.
    pub fn restart(&mut self) -> Vec<Effect> {
        let mut effects = self.undo_all();
        effects.push(Effect::Restart);
        effects
    }

    /// logind is about to suspend (from any cause).
    pub fn before_sleep(&mut self) -> Vec<Effect> {
        vec![Effect::LockAndWait, Effect::ReleaseSleep]
    }

    /// Back from sleep.
    pub fn after_sleep(&mut self) -> Vec<Effect> {
        let mut effects = vec![Effect::TakeSleep];
        effects.extend(self.restart());
        effects
    }

    fn undo_all(&mut self) -> Vec<Effect> {
        let acted = std::mem::take(&mut self.acted);
        acted.into_iter().rev().filter_map(undo).collect()
    }
}

fn undo(stage: Stage) -> Option<Effect> {
    match stage {
        Stage::Dim => Some(Effect::Undim),
        Stage::Off => Some(Effect::ScreensOn),
        // A lock stays, and sleep is over.
        Stage::Lock | Stage::Sleep => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Effect::*, *};

    #[test]
    fn each_stage_acts_once_and_is_undone() {
        let mut p = Policy::new(true);
        assert_eq!(p.idled(Stage::Dim), [Dim]);
        assert_eq!(p.idled(Stage::Dim), [], "once");
        assert_eq!(p.idled(Stage::Off), [ScreensOff]);
        assert_eq!(p.idled(Stage::Lock), [Lock]);
        assert_eq!(p.idled(Stage::Sleep), [Suspend]);
        assert_eq!(p.resumed(Stage::Sleep), []);
        assert_eq!(p.resumed(Stage::Lock), [], "a lock stays");
        assert_eq!(p.resumed(Stage::Off), [ScreensOn]);
        assert_eq!(p.resumed(Stage::Dim), [Undim]);
        assert_eq!(p.resumed(Stage::Dim), [], "nothing left to undo");
    }

    #[test]
    fn no_timed_sleep_where_it_is_off() {
        let mut p = Policy::new(false);
        assert_eq!(p.idled(Stage::Sleep), []);
        assert_eq!(p.resumed(Stage::Sleep), []);
        // Sleep from elsewhere still locks first.
        assert_eq!(p.before_sleep(), [LockAndWait, ReleaseSleep]);
    }

    #[test]
    fn inhibitors_stop_every_stage_and_undo_them() {
        let mut p = Policy::new(true);
        assert_eq!(p.idled(Stage::Dim), [Dim]);
        assert_eq!(p.idled(Stage::Off), [ScreensOff]);
        assert_eq!(p.set_inhibited(true), [ScreensOn, Undim]);
        assert_eq!(p.set_inhibited(true), [], "no change");
        for stage in STAGES {
            assert_eq!(p.idled(stage), [], "{stage:?}");
        }
        assert_eq!(p.resumed(Stage::Off), [], "undone already");
        // The idle notifications passed meanwhile: they start again.
        assert_eq!(p.set_inhibited(false), [Restart]);
        assert_eq!(p.idled(Stage::Dim), [Dim]);
    }

    #[test]
    fn locked_before_sleep_and_started_again_after() {
        let mut p = Policy::new(true);
        p.idled(Stage::Dim);
        p.idled(Stage::Off);
        p.idled(Stage::Lock);
        assert_eq!(p.idled(Stage::Sleep), [Suspend]);
        assert_eq!(p.before_sleep(), [LockAndWait, ReleaseSleep]);
        assert_eq!(p.after_sleep(), [TakeSleep, ScreensOn, Undim, Restart]);
        // The new notifications act again.
        assert_eq!(p.idled(Stage::Sleep), [Suspend]);
        // So does activity from a program.
        assert_eq!(p.restart(), [Restart]);
    }
}
