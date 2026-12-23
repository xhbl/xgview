//! Letting the streams go while nobody can see the wall.
//!
//! A minimized viewer keeps every session open and every decoder running for a
//! picture that is not drawn. On the platforms that report a minimized window,
//! the wall is parked through the same switch the blackout uses -
//! `Scheduler::set_suspended` - once every window has been minimized for
//! [`GRACE_SECS`], and brought back when one of them is restored.
//! [`MinimizePause`] is only the clock; what counts as minimized is
//! [`is_minimized`], and what else has to hold is asked by
//! `XgViewApp::update_minimized_pause`.
//!
//! [`supported`] says where a minimized window is reported at all. A Wayland
//! session never tells its clients and Android has no such state, so the pause
//! simply stays off there, as `crate::window` does for full-screen on-top.

use std::sync::OnceLock;

/// How long every window has to stay minimized before the streams go. Long
/// enough that minimizing to look at something behind the wall and coming back
/// costs no reconnect.
pub const GRACE_SECS: f64 = 10.0;

/// Whether this platform reports a minimized window. Asked once, because the
/// answer reads the environment and the pause asks it on every frame.
pub fn supported() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(detect)
}

/// [`supported`], asked of the platform.
fn detect() -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        true
    }
    #[cfg(target_os = "android")]
    {
        false
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
    {
        !crate::window::wayland_session()
    }
    #[cfg(not(any(windows, unix)))]
    {
        false
    }
}

/// Whether a window is minimized, from what its viewport reported.
///
/// A minimized macOS window is not positioned at all (both rectangles are
/// absent) and its flag is frozen, so there the rectangles are the answer.
pub fn is_minimized(viewport: &egui::ViewportInfo) -> bool {
    if cfg!(target_os = "macos") {
        viewport.inner_rect.is_none() && viewport.outer_rect.is_none()
    } else {
        viewport.minimized == Some(true)
    }
}

/// Whether the whole wall is out of sight: the main window and every
/// additional window. They share the channels, so one left up would freeze
/// with the paused wall.
pub fn all_minimized(main: bool, secondary: impl IntoIterator<Item = bool>) -> bool {
    main && secondary.into_iter().all(|minimized| minimized)
}

/// What one frame did to the pause.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    None,
    Paused,
    Resumed,
}

/// The clock of the pause.
#[derive(Debug, Clone, Copy, Default)]
pub struct MinimizePause {
    /// When the current stretch of being out of sight began.
    since: Option<f64>,
    paused: bool,
}

impl MinimizePause {
    /// Advances the clock. `wanted` is whether the pause may hold right now; the
    /// first frame on which it may not ends it, and the next stretch starts its
    /// own grace.
    pub fn update(&mut self, wanted: bool, now: f64, grace: f64) -> Change {
        if !wanted {
            self.since = None;
            return if std::mem::take(&mut self.paused) { Change::Resumed } else { Change::None };
        }
        // A clock that went backwards starts the grace again.
        let since = self.since.filter(|since| *since <= now).unwrap_or(now);
        self.since = Some(since);
        if !self.paused && now - since >= grace {
            self.paused = true;
            return Change::Paused;
        }
        Change::None
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pause_waits_out_the_grace_and_ends_at_once() {
        let mut pause = MinimizePause::default();
        assert_eq!(pause.update(true, 100.0, 10.0), Change::None);
        assert_eq!(pause.update(true, 109.9, 10.0), Change::None);
        assert!(!pause.is_paused());
        assert_eq!(pause.update(true, 110.0, 10.0), Change::Paused);
        assert_eq!(pause.update(true, 500.0, 10.0), Change::None, "said once");
        assert!(pause.is_paused());
        assert_eq!(pause.update(false, 500.5, 10.0), Change::Resumed);
        assert_eq!(pause.update(false, 501.0, 10.0), Change::None);
        assert!(!pause.is_paused());
    }

    #[test]
    fn an_interruption_restarts_the_grace() {
        let mut pause = MinimizePause::default();
        pause.update(true, 0.0, 10.0);
        assert_eq!(pause.update(false, 9.0, 10.0), Change::None, "nothing was paused yet");
        pause.update(true, 9.5, 10.0);
        assert_eq!(pause.update(true, 12.0, 10.0), Change::None, "the first stretch does not count");
        assert_eq!(pause.update(true, 19.5, 10.0), Change::Paused);
    }

    #[test]
    fn a_clock_that_goes_backwards_restarts_the_grace() {
        let mut pause = MinimizePause::default();
        pause.update(true, 1000.0, 10.0);
        assert_eq!(pause.update(true, 5.0, 10.0), Change::None);
        assert_eq!(pause.update(true, 14.9, 10.0), Change::None);
        assert_eq!(pause.update(true, 15.0, 10.0), Change::Paused);
    }

    #[test]
    fn a_window_is_minimized_by_what_its_platform_reports() {
        let rect = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0));
        let shown = egui::ViewportInfo {
            minimized: Some(false),
            inner_rect: Some(rect),
            outer_rect: Some(rect),
            ..Default::default()
        };
        assert!(!is_minimized(&shown));
        let gone = egui::ViewportInfo { minimized: Some(true), ..Default::default() };
        assert!(is_minimized(&gone));
        // A backend that says nothing must not park the wall.
        #[cfg(not(target_os = "macos"))]
        assert!(!is_minimized(&egui::ViewportInfo::default()));
    }

    #[test]
    fn the_wall_is_out_of_sight_only_when_every_window_is() {
        assert!(all_minimized(true, []));
        assert!(!all_minimized(false, []));
        assert!(all_minimized(true, [true, true]));
        assert!(!all_minimized(true, [true, false]), "one window up keeps the streams");
        assert!(!all_minimized(false, [true, true]), "the main window is up");
    }
}
