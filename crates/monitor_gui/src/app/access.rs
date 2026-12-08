//! The runtime half of the PIN gate: whether this session is authorized, and
//! what to do once a PIN has been verified.
//!
//! None of this is written to disk. The PIN record and the session mode live in
//! [`AppConfig`]; what is kept here is the state of *this* run - when the last
//! protected action happened, what is waiting on a PIN, and how long the
//! viewer has to wait after too many wrong guesses. A restart starts it fresh.
//!
//! The state machine and the intent variants are landed before their callers:
//! wiring the gates is the next step, so an unused item until then is expected
//! rather than a mistake.

#![allow(dead_code)]

use std::time::{Duration, Instant};

use monitor_core::config::SessionMode;
use monitor_core::layout::GridLayout;

use super::{SettingsTab, TileBarAction};

/// The digits typed so far in a verification prompt.
#[derive(Debug, Default)]
pub(super) struct PinPrompt {
    pub(super) entered: String,
    /// Error line under the keypad, already translated for this frame.
    pub(super) error: Option<String>,
    /// Remaining seconds of a cooldown, shown on the keypad instead of a PIN.
    pub(super) cooldown_secs: Option<u64>,
}

/// What the PIN setup window is asking for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PinSetupKind {
    /// First time: two copies of a new PIN, no current one.
    Create,
    /// After verifying the current PIN: two copies of a new one.
    Change,
}

/// The two password boxes of a PIN setup.
#[derive(Debug)]
pub(super) struct PinSetup {
    pub(super) kind: PinSetupKind,
    pub(super) first: String,
    pub(super) second: String,
    pub(super) error: Option<String>,
}

impl PinSetup {
    pub(super) fn new(kind: PinSetupKind) -> Self {
        Self { kind, first: String::new(), second: String::new(), error: None }
    }
}

/// How many wrong guesses buy a wait, and how long the wait is. Five is
/// generous for a stray hand and short enough that the owner is not locked out
/// of their own wall; the wait is a pause, never a permanent lock.
pub const MAX_FAILURES: u32 = 5;
pub const COOLDOWN: Duration = Duration::from_secs(30);

/// The action a PIN was asked for, carried through the prompt and back.
///
/// A verification is useless if the thing the viewer asked for is forgotten:
/// the prompt has to reopen the panel, magnify the camera or place the camera
/// where it was dragged to. The payload travels here rather than in the modal,
/// whose value is taken out for drawing and may be dropped when it closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PendingIntent {
    Settings(SettingsTab),
    Devices,
    LayoutPicker(Option<u64>),
    SetLayout(GridLayout),
    ZoomChannel(usize),
    ZoomHere,
    Playback,
    TileBar(TileBarAction),
    /// Opening a tile's context menu.
    ContextMenu,
    Swap,
    /// The settings switch being turned off: verify before clearing the PIN.
    DisableAccess,
    /// The PIN being changed: verify the current one before asking for a new.
    ChangePin,
}

/// The gate's state for this run.
#[derive(Debug, Default)]
pub(super) struct AccessState {
    /// When a protected action last succeeded. `None` before any verification
    /// in this run, which is what makes the first one ask.
    pub(super) authorized_at: Option<Instant>,
    /// The same clock for `Timeout`, refreshed by protected actions only:
    /// watching and paging deliberately do not keep a session alive.
    pub(super) last_protected_at: Option<Instant>,
    /// What is waiting on the prompt, if it is up.
    pub(super) pending: Option<PendingIntent>,
    /// Wrong guesses since the last success.
    pub(super) failures: u32,
    /// Until when a further guess is refused.
    pub(super) cooldown_until: Option<Instant>,
}

impl AccessState {
    /// Whether guesses are being refused right now.
    pub(super) fn cooling_down(&self, now: Instant) -> bool {
        self.cooldown_until.is_some_and(|until| now < until)
    }

    /// Whether this run is authorized under `mode`.
    ///
    /// `Remembered` starts authorized: its whole point is to carry the answer
    /// across a restart, and that answer lives on in the configuration. The
    /// other two modes start locked. An expired `Timeout` is answered here
    /// rather than cleared, so a watcher leaving and coming back does not have
    /// its state rewritten on every frame.
    pub(super) fn authorized(&self, mode: SessionMode, timeout: Duration, now: Instant) -> bool {
        match mode {
            SessionMode::Remembered => true,
            SessionMode::Session => self.authorized_at.is_some(),
            SessionMode::Timeout => self.last_protected_at.is_some_and(|at| {
                now.saturating_duration_since(at) <= timeout
            }),
        }
    }

    /// Records a successful verification.
    pub(super) fn authorize(&mut self, now: Instant) {
        self.authorized_at = Some(now);
        self.last_protected_at = Some(now);
        self.failures = 0;
        self.cooldown_until = None;
        self.pending = None;
    }

    /// Refreshes the idle clock on a protected action that did not need a PIN.
    pub(super) fn touched(&mut self, now: Instant) {
        self.last_protected_at = Some(now);
    }

    /// Records a wrong guess, starting a wait once there have been enough.
    pub(super) fn failed(&mut self, now: Instant) {
        self.failures += 1;
        if self.failures >= MAX_FAILURES {
            self.cooldown_until = Some(now + COOLDOWN);
            self.failures = 0;
        }
    }

    /// Clears the authorization: the viewer has locked the wall explicitly.
    pub(super) fn lock(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> Instant {
        Instant::now() + Duration::from_secs(seconds)
    }

    #[test]
    fn a_fresh_run_is_locked_except_in_remembered_mode() {
        let state = AccessState::default();
        let timeout = Duration::from_secs(15 * 60);
        let now = at(0);
        assert!(!state.authorized(SessionMode::Session, timeout, now));
        assert!(!state.authorized(SessionMode::Timeout, timeout, now));
        assert!(state.authorized(SessionMode::Remembered, timeout, now));
    }

    #[test]
    fn a_verified_session_lasts_until_locked() {
        let mut state = AccessState::default();
        let timeout = Duration::from_secs(15 * 60);
        state.authorize(at(0));
        assert!(state.authorized(SessionMode::Session, timeout, at(3600)));
        state.lock();
        assert!(!state.authorized(SessionMode::Session, timeout, at(3600)));
    }

    #[test]
    fn a_timeout_expires_but_watching_does_not_renew_it() {
        let mut state = AccessState::default();
        let timeout = Duration::from_secs(15 * 60);
        state.authorize(at(0));
        assert!(state.authorized(SessionMode::Timeout, timeout, at(14 * 60)));
        assert!(!state.authorized(SessionMode::Timeout, timeout, at(16 * 60)));
        // A `touch` is what a protected action makes; a watcher does not call it.
        state.authorize(at(20 * 60));
        assert!(state.authorized(SessionMode::Timeout, timeout, at(21 * 60)));
    }

    #[test]
    fn five_wrong_guesses_start_a_cooldown_that_ends() {
        let mut state = AccessState::default();
        let start = at(0);
        for _ in 0..MAX_FAILURES - 1 {
            state.failed(start);
            assert!(!state.cooling_down(start));
        }
        state.failed(start);
        assert!(state.cooling_down(start));
        assert!(state.cooling_down(start + COOLDOWN - Duration::from_secs(1)));
        assert!(!state.cooling_down(start + COOLDOWN));
        // A success clears both the count and the wait.
        state.failed(start + COOLDOWN);
        state.authorize(start + COOLDOWN + Duration::from_secs(1));
        assert_eq!(state.failures, 0);
        assert!(!state.cooling_down(start + COOLDOWN + Duration::from_secs(1)));
    }
}
