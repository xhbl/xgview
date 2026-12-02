//! The wall in more than one window.
//!
//! A window is a viewport on a screen of its own showing one page of the active
//! group. Pages and windows are two different things: the cameras are cut into
//! pages by the layout, and a window only decides where one of those pages is
//! drawn. So a window holds a page number and a cursor, never cameras - and
//! opening a second window does not make the group any longer.
//!
//! Everything else - the layout, the channel plan, the magnification, the
//! recording being played - belongs to the wall and stays where it was. That is
//! what lets the drawing code and the toolbar be the same ones: a window is
//! painted by swapping its page and cursor into the wall's own state for the
//! length of one frame, and swapping the wall's back afterwards. Nothing else
//! in the program has to know a second window exists.

use super::*;

use monitor_core::workspace::{
    self, Placement, Screen, WindowRect, WindowState, WindowsFile,
};

/// How many windows the wall may have open at once.
///
/// Each one costs the decoders of the page it shows, and the box driving two
/// screens already runs the plan of one. Four is the ceiling the plan commits
/// to; a group without enough pages cannot reach it anyway.
pub(super) const MAX_WINDOWS: usize = 4;

/// The smallest a window may be.
///
/// The bar is one row of controls and needs this much before it would have to
/// wrap; a wrapped bar costs a row of the wall to say nothing more. The number
/// lives with the placement rules, which have to squeeze a saved rectangle into
/// a screen and may not squeeze it below this.
const MIN_SIZE: egui::Vec2 = egui::vec2(
    monitor_core::workspace::MIN_WINDOW.0,
    monitor_core::workspace::MIN_WINDOW.1,
);

/// The size a window opens at.
const DEFAULT_SIZE: egui::Vec2 = egui::vec2(
    monitor_core::workspace::DEFAULT_WINDOW.0,
    monitor_core::workspace::DEFAULT_WINDOW.1,
);

/// How long a change waits before the window memory is written.
///
/// A window being dragged reports a rectangle every frame; writing each one
/// would churn the disk for nothing, and the last one is the only one that
/// matters.
const WINDOW_WRITE_COALESCE: Duration = Duration::from_millis(800);

/// How long the wall keeps looking for a display that was not there yet.
///
/// A machine switched on at the plug can take a second or two before every
/// display answers: the HDMI run through an amplifier, the dock, the virtual
/// display of a hypervisor. A window placed while its screen was missing would
/// stay on the wrong one until a person moved it, which is exactly what an
/// unattended wall cannot rely on.
const RESTORE_SETTLE: Duration = Duration::from_secs(10);

/// How often the displays are asked again while settling.
const SETTLE_INTERVAL: Duration = Duration::from_millis(500);

/// How far a window may be from where the wall put it before the viewer is
/// taken to have moved it.
///
/// The platform reports the window's own rectangle, decorations and all, so a
/// couple of points of drift are its own doing. Beyond this, the viewer's hands
/// have been on it, and the wall stops moving it back.
const MOVED_TOLERANCE: f32 = 4.0;

/// How long after the wall asks for a rectangle it stops being suspicious of
/// what the platform reports.
///
/// A window does not move in the same frame it is asked to: the platform has to
/// carry the request out, and until it has the old rectangle comes back - which
/// would read as the viewer having dragged it.
const SETTLE_QUIET: Duration = Duration::from_secs(2);

/// How long a rectangle has to keep disagreeing with the wall's belief before
/// the viewer is taken to have moved the window.
///
/// A drag reports a new rectangle every frame and never repeats one, so it does
/// not need long. The two readings a viewport hands back - the parent's pass and
/// its own - alternate between the same pair and would keep any per-frame test
/// rattling; staying power is what tells them apart.
const MOVED_TOLERANCE_TIME: Duration = Duration::from_millis(700);

/// Where the wall is in putting its windows back.
///
/// The windows are opened before the first frame, so a start looks settled
/// rather than jumping into place. The second phase is for the displays that
/// were not there yet; when it ends, moving stops for good - a wall somebody is
/// watching must not rearrange itself under them.
pub(super) enum RestorePhase {
    Initial,
    Settling { until: Instant, checked: Instant },
    Done,
}

/// One window, apart from the state it borrows while it is painted.
pub(super) struct WallWindow {
    /// Monotonic and never reused: egui remembers a viewport's geometry by its
    /// id, so a reused one opens with the last window's history.
    pub(super) id: u64,
    /// The page the viewer chose for this window. `page` is that number clamped
    /// to the pages the group has right now; the wish is kept, so a page taken
    /// away by a layout change comes back when the pages do.
    wanted_page: usize,
    page: usize,
    focus: Option<usize>,
    fullscreen: bool,
    slide: Slide,
    nav: Nav,
    /// What the title bar last said, so the command is only sent when it
    /// changes.
    title: String,
    /// When this window last saw a press or a key. The bar is drawn over the
    /// picture, and goes away when nobody is using it - the same idle the
    /// wall's own chrome keeps.
    idle_since: Instant,
    /// Where the window stood when it was last seen, in desktop points.
    ///
    /// Read from the platform every frame and kept for the file: a window that
    /// was moved by the viewer opens there next time. Not updated while the
    /// window is full screen, where the rectangle is the screen's and would
    /// take the window's own size and place away.
    geometry: Option<egui::Rect>,
    /// What the file said about this window, kept while the wall is still
    /// waiting to see whether the display it belongs on turns up.
    saved: Option<WindowState>,
    /// The screen it belongs on, while the wall knows.
    screen: Option<usize>,
    /// True while it stands on a fallback screen: what is here is not where it
    /// belongs, and must not be written back over where it belongs.
    degraded: bool,
    /// The viewer has moved or resized it. From then on the wall keeps out of
    /// the way, and what the viewer chose is what is remembered.
    moved: bool,
    /// Whether the platform has been told it is full screen yet.
    fullscreen_sent: bool,
    /// Where the window is made, while it is being carried to the display it
    /// belongs on. `None` once it has arrived, and for a window that is made
    /// where it belongs.
    ///
    /// See [`XgViewApp::place_on_arrival`] for why a window of another scaling
    /// is not made where it is going.
    born: Option<egui::Rect>,
    /// Whether it is being kept out of sight while it is carried.
    hidden: bool,
    /// Commands to hand this window on its next frame: a window cannot be moved
    /// from outside its own viewport.
    pending: Vec<egui::ViewportCommand>,
    /// A move in progress, for a window that already exists.
    ///
    /// It takes two frames, and that is not an accident. The platform carries
    /// out what it is given in points using the scaling the window has at that
    /// moment: the position is acted on while the window is still on the screen
    /// it is leaving, so it has to be given in that screen's points; the size is
    /// acted on after the window has arrived, so it has to be given in the new
    /// screen's. One frame each, and the window comes out the same apparent
    /// size on either screen.
    pending_move: Option<PendingMove>,
    /// When the wall last put it somewhere, so the platform has a moment to
    /// carry the request out before what it reports is read as a drag.
    placed_at: Instant,
    /// When the rectangle first disagreed with the wall's belief, if it does.
    drift_since: Option<Instant>,
}

impl WallWindow {
    /// The page this window is showing, as last clamped to the group's pages.
    pub(super) fn page(&self) -> usize {
        self.page
    }

    /// What has to survive a restart: where it stood, whether it was full
    /// screen, and the page the viewer chose - the wish, not the clamp, so a
    /// page hidden by a layout change is still the page it goes back to.
    ///
    /// A window standing on a fallback screen reports what the file already
    /// said about it: a display switched off at the plug is not a wall
    /// rearranged, and writing the fallback down would lose the arrangement for
    /// good (6.4.1 ⑥). Once the viewer has moved it, their hands win.
    fn state(&self, screens: &[Screen], remembers_place: bool) -> WindowState {
        if !remembers_place {
            // Nothing was positioned by this program, so there is nothing to
            // remember about where it stands - and recording a rectangle that
            // was never applied would be a promise nothing keeps.
            return WindowState { fullscreen: self.fullscreen, ..Default::default() };
        }
        if self.degraded && !self.moved {
            let mut state = self.saved.clone().unwrap_or_default();
            state.fullscreen = self.fullscreen;
            return state;
        }
        // To whole points. The platform reports half-point positions and sizes,
        // so a window that has not moved comes back a little different every
        // start - which would be a write for nothing, and a file that never
        // settles. A point is finer than anyone can see.
        let geometry = self.geometry.map(|rect| WindowRect {
            x: rect.min.x.round(),
            y: rect.min.y.round(),
            width: rect.width().round(),
            height: rect.height().round(),
        });
        let mut state = WindowState {
            geometry,
            fullscreen: self.fullscreen,
            ..Default::default()
        };
        if let Some(rect) = geometry {
            // The screen showing most of it, not the first one it touches: a
            // window straddling the join between two displays belongs to the
            // one it is mostly on.
            if let Some(index) = workspace::screen_at(rect, screens) {
                let screen = &screens[index];
                state.monitor = screen.name.clone();
                state.monitor_edid = screen.id.clone();
                state.monitor_rect =
                    Some([screen.work.x, screen.work.y, screen.work.width, screen.work.height]);
                state.fraction = Some(workspace::fraction_of(rect, screen));
            }
        }
        state
    }

    fn restore(id: u64, page: usize, state: &WindowState, remembers_place: bool) -> Self {
        let mut window = Self::new(id, page);
        // A compositor that places windows itself would ignore the request, so
        // the window is not given one: only the count, the page and the full
        // screen flag are honoured there, and those it can honour.
        if remembers_place {
            window.geometry = state.geometry.map(rect_to_egui);
        }
        window.fullscreen = state.fullscreen;
        window.saved = Some(state.clone());
        window
    }

    /// Records where the window belongs, for one that does not exist yet.
    ///
    /// The builder is given this rectangle when the viewport is created, and
    /// the platform creates the window on the screen that rectangle names - so
    /// nothing has to be moved afterwards, and a start does not show a window
    /// jumping into place.
    fn place(&mut self, placement: Placement) {
        self.geometry = Some(rect_to_egui(placement.rect));
        self.screen = Some(placement.screen);
        self.degraded = placement.degraded;
        self.moved = false;
        self.placed_at = Instant::now();
        self.drift_since = None;
        self.fullscreen_sent = false;
        // It is made where it belongs: nothing to carry, nothing to hide.
        self.born = None;
        self.hidden = false;
        self.pending_move = None;
    }

    /// Puts a window that does not exist yet where it belongs, and says how it
    /// gets there.
    ///
    /// A window that belongs on a display of the same scaling as the one it
    /// would be made on is simply made there. One that belongs on a display of
    /// another scaling is not: Windows gives a window the scaling of the display
    /// it is made on and keeps it, so a window made straight onto a 100% display
    /// from a program running at 200% is a 200% window standing on a 100%
    /// display - its picture laid out twice too large for a window half the
    /// size, and its first frames not drawn at all, which is a window the task
    /// bar lists and the desk does not show.
    ///
    /// What corrects that is the window moving from one display to another,
    /// which is what a person saw happen when they dragged one there by hand.
    /// So such a window is made beside the wall - hidden, on the display whose
    /// scaling it can honour - and moved to its own display the way a window is
    /// moved when its display turns up late.
    fn place_on_arrival(
        &mut self,
        born: Option<egui::Rect>,
        placement: Placement,
        beside: Option<f32>,
    ) {
        if beside.map_or(true, |beside| (placement.scale - beside).abs() < 0.01) {
            self.place(placement);
            return;
        }
        self.geometry = Some(rect_to_egui(placement.rect));
        self.screen = Some(placement.screen);
        self.degraded = placement.degraded;
        self.moved = false;
        self.placed_at = Instant::now();
        self.drift_since = None;
        self.fullscreen_sent = false;
        self.born = born;
        self.hidden = true;
        self.pending_move = Some(PendingMove {
            rect: placement.rect,
            scale: placement.scale,
            positioned: false,
            waited: 0,
        });
    }

    /// Moves a window that is already up, for a display that turned up late.
    fn move_to(&mut self, placement: Placement) {
        // A full screen window has to leave full screen to be moved: the
        // platform will not move one, and its rectangle is the screen's.
        if self.fullscreen {
            self.pending.push(egui::ViewportCommand::Fullscreen(false));
        }
        self.pending_move = Some(PendingMove {
            rect: placement.rect,
            scale: placement.scale,
            positioned: false,
            waited: 0,
        });
        if self.fullscreen {
            self.pending.push(egui::ViewportCommand::Fullscreen(true));
        }
        self.geometry = Some(rect_to_egui(placement.rect));
        self.screen = Some(placement.screen);
        self.degraded = placement.degraded;
        self.moved = false;
        self.placed_at = Instant::now();
        self.drift_since = None;
        self.fullscreen_sent = self.fullscreen;
        // It is already on screen: the move carries it, it is not made again.
        self.born = None;
        self.hidden = false;
    }

    /// Settles this window's own page slide, one frame's worth.
    ///
    /// A window turns its own pages with the same slide the wall does, and the
    /// slide is the window's: the wall settles its own and this one's alike,
    /// because a slide left alone is a page that never arrives.
    pub(super) fn settle_animations(&mut self, dt: f32) {
        XgViewApp::settle_slide(&mut self.slide, dt);
    }

    /// Whether a page of this window is still moving.
    pub(super) fn is_animating(&self) -> bool {
        self.slide.is_animating()
    }

    fn new(id: u64, page: usize) -> Self {
        Self {
            id,
            wanted_page: page,
            page,
            focus: None,
            fullscreen: false,
            slide: Slide::default(),
            // A window walks its own bar: one row, and nothing above or below
            // it to step into - Back is the way out, as on the wall's bar. The
            // layout picker it opens is walked with the same scopes the wall's
            // is.
            nav: {
                let mut scopes: Vec<(&'static str, ScopeDef)> =
                    vec![("toolbar", ScopeDef::new(Axis::Row))];
                scopes.extend(super::pickers::layout_picker_scopes());
                Nav::new(&scopes)
            },
            title: String::new(),
            idle_since: Instant::now(),
            geometry: None,
            saved: None,
            screen: None,
            degraded: false,
            moved: false,
            fullscreen_sent: false,
            born: None,
            hidden: false,
            pending: Vec::new(),
            pending_move: None,
            placed_at: Instant::now(),
            drift_since: None,
        }
    }
}

/// A window being moved from one screen to another, one frame at a time.
struct PendingMove {
    /// Where it goes, in points at the target screen's scaling.
    rect: WindowRect,
    /// That screen's scaling, for the frame that gives the position in physical
    /// pixels.
    scale: f32,
    /// Whether the position has been sent: the size goes on the frame after.
    positioned: bool,
    /// How many frames it has waited for the platform to report the scaling of
    /// the screen it has arrived on. The size cannot be given before that - it
    /// would be converted with the scaling of the screen being left - but a
    /// platform that never says must not leave the window unsized for ever.
    waited: u32,
}

/// How long a move waits for the platform to report the scaling of the screen
/// the window has arrived on, in frames.
///
/// The answer follows the move by a frame or two on the platforms that give one
/// at all; a platform that does not is one whose screens do not scale
/// differently in the first place. The count is only there so that a window is
/// never left unsized and unseen by a platform that keeps quiet.
const SCALE_WAIT_FRAMES: u32 = 120;

fn rect_of(rect: egui::Rect) -> WindowRect {
    WindowRect {
        x: rect.min.x,
        y: rect.min.y,
        width: rect.width(),
        height: rect.height(),
    }
}

fn rect_to_egui(rect: WindowRect) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(rect.x, rect.y),
        egui::vec2(rect.width, rect.height),
    )
}

/// The wall's state a window borrows while it is painted.
struct Borrowed {
    page: usize,
    wanted_page: usize,
    focus: Option<usize>,
    zoom: Option<usize>,
}

impl XgViewApp {
    /// Why the "new window" control cannot open one, or `None` when it can.
    ///
    /// The two reasons a viewer can do something about: the group is one page
    /// long, or the ceiling has been reached.
    pub(super) fn window_blocker(&self) -> Option<&'static str> {
        if self.windows.len() >= MAX_WINDOWS {
            return Some("window-full");
        }
        if self.scheduler.page_count() <= 1 {
            return Some("window-one-page");
        }
        if self.free_page().is_none() {
            return Some("window-all-shown");
        }
        None
    }

    /// The first page with no window on it, if there is one.
    ///
    /// The wall counts as showing its page, and a window whose page was
    /// squeezed away still counts: it will come back to that page when the
    /// pages return, so opening another window there would show the same
    /// picture twice.
    fn free_page(&self) -> Option<usize> {
        let pages = self.scheduler.page_count();
        let shown: Vec<usize> = std::iter::once(self.scheduler.wanted_page())
            .chain(self.windows.iter().map(|window| window.wanted_page))
            .collect();
        (0..pages).find(|page| !shown.contains(page))
    }

    /// The reason the control is muted, in the viewer's language, if it is.
    pub(super) fn blocker_text(&self) -> Option<String> {
        self.window_blocker().map(monitor_i18n::tr)
    }

    /// Opens a window on the first page no window is showing.
    ///
    /// A one-off starting point, not an arrangement: once open it turns its own
    /// pages. When every page already has a window there is nothing to open -
    /// falling back to the last page would put a second window on it.
    pub(super) fn open_window(&mut self) {
        if self.window_blocker().is_some() {
            return;
        }
        // The blocker already asked this, but a caller that opens windows
        // directly must not be able to duplicate the last page either.
        let Some(page) = self.free_page() else {
            return;
        };
        // A display may have been plugged in since the last look: the window
        // should go where the desk is now, not where it was at start up.
        self.refresh_screens();
        let id = self.next_window_id;
        self.next_window_id += 1;
        let mut window = WallWindow::new(id, page);
        // Where to put it: the screens answer when the platform can be asked.
        // When it cannot - a compositor places windows itself - the platform
        // chooses, and the only thing worth saying is "not exactly on top of
        // the wall".
        let open: Vec<WindowRect> = self
            .windows
            .iter()
            .filter_map(|other| other.geometry)
            .map(rect_of)
            .collect();
        match workspace::place_new_window(&self.screens, self.main_rect.map(rect_of), &open) {
            Some(placement) => {
                let beside = self.wall_scaling();
                window.place_on_arrival(self.main_rect, placement, beside);
            }
            None => {
                if let (Some(main), true) = (self.main_rect, self.caps.remembers_place()) {
                    let step = 32.0 * (self.windows.len() as f32 + 1.0);
                    let rect = egui::Rect::from_min_size(
                        main.min + egui::vec2(step, step),
                        DEFAULT_SIZE,
                    );
                    window.geometry = Some(rect);
                }
            }
        }
        self.windows.push(window);
        // The page it shows comes alive with it: the plan is the union of every
        // window's page, and this one has just joined it.
        self.needs_sync = true;
        self.mark_dirty();
    }

    /// The scaling of the display the wall is standing on.
    ///
    /// A window made beside the wall is made at this scaling, which is what
    /// decides whether it can be made where it belongs or has to be carried
    /// there.
    fn wall_scaling(&self) -> Option<f32> {
        let index = self
            .main_rect
            .and_then(|rect| workspace::screen_at(rect_of(rect), &self.screens))
            .or_else(|| self.screens.iter().position(|screen| screen.primary));
        self.screens.get(index?).map(|screen| screen.scale)
    }

    /// Closes windows showing pages the group no longer has.
    ///
    /// A layout change can take pages away: 2x2 may need three pages and 3x3
    /// only one. A window on a page that is gone has nothing to draw but the
    /// page it is clamped to, so it is closed with the others. Windows that
    /// still have a page keep their place - including the page the viewer
    /// moved them to, which is why this looks at the page chosen rather than
    /// the one last drawn.
    pub(super) fn prune_windows(&mut self) {
        if self.windows.is_empty() {
            return;
        }
        let pages = self.scheduler.page_count();
        let mut changed = false;
        let mut index = 0;
        while index < self.windows.len() {
            if self.windows[index].wanted_page < pages {
                index += 1;
                continue;
            }
            self.windows.remove(index);
            for row in &mut self.group_pages {
                if index < row.len() {
                    row.remove(index);
                }
            }
            changed = true;
        }
        if changed {
            if self.active_view.is_some_and(|id| !self.windows.iter().any(|w| w.id == id)) {
                self.active_view = None;
            }
            self.flush_windows();
            self.needs_sync = true;
            self.mark_dirty();
        }
    }

    /// Closes every window, for the switch that turns the whole mode off.
    pub(super) fn close_all_windows(&mut self) {
        if self.windows.is_empty() {
            return;
        }
        self.windows.clear();
        self.active_view = None;
        // Their pages are nobody's now, and the plan has to let them go.
        self.needs_sync = true;
        self.mark_dirty();
    }

    /// Runs `command` on the window the remote is talking to.
    ///
    /// False when no window has the remote: the caller then answers on the wall
    /// itself. A command that pressed with the pointer or the keyboard never
    /// comes here - those reach the window the system has in front directly -
    /// which is why this is only about the events that carry no window of their
    /// own.
    fn on_active_window(&mut self, command: impl FnOnce(&mut Self)) -> bool {
        let Some(id) = self.active_view else {
            return false;
        };
        let Some(index) = self.windows.iter().position(|window| window.id == id) else {
            // The window closed while it was the last one in front: the wall
            // answers from here on.
            self.active_view = None;
            return false;
        };
        let mut window = self.windows.remove(index);
        let borrowed = self.borrow_view(&mut window);
        command(self);
        self.return_view(&mut window, borrowed);
        self.windows.insert(index, window);
        true
    }

    /// Turns a page: the active window's, or the wall's.
    pub(super) fn page_command(&mut self, forward: bool, keyboard: bool) {
        if !self.on_active_window(|app| {
            app.advance(forward, keyboard);
        }) {
            self.advance(forward, keyboard);
        }
    }

    /// Walks the cells: the active window's, or the wall's.
    pub(super) fn navigate_command(&mut self, dir: Direction) -> NavigateOutcome {
        let mut outcome = NavigateOutcome::Blocked;
        if !self.on_active_window(|app| {
            outcome = app.navigate(dir);
        }) {
            outcome = self.navigate(dir);
        }
        outcome
    }

    /// Magnifies on the wall.
    ///
    /// A window shows a page and nothing else: the magnified picture and the
    /// recording on it belong to the screen that took them, so a press with a
    /// window in front says where to do it rather than doing it there.
    pub(super) fn magnify_command(&mut self) {
        if self.active_view.is_some() {
            self.flash(monitor_i18n::tr("window-zoom-hint"), ToastKind::Info);
            return;
        }
        self.zoom_in();
    }

    /// Opens the windows the last run left behind.
    ///
    /// The count, each window's page, and where it stood. Where it stood is
    /// worked out against the displays that are here now - the same display
    /// under another name, a display of the same size in the same place, the
    /// relative place inside it - so a change of resolution or of the desk's
    /// arrangement still lands somewhere the viewer can see. A wall that has
    /// never had a window opens none.
    pub(super) fn restore_windows(&mut self) {
        if !self.config.workspace {
            return;
        }
        self.refresh_screens();
        let path = self.windows_path();
        let Some(file) = WindowsFile::load(&path) else {
            self.windows_persisted = Some(WindowsFile::default());
            return;
        };
        self.group_pages = file.group_pages.clone();
        let pages = file.pages(self.config.active_index()).to_vec();
        let total = self.scheduler.page_count();
        let beside = self.wall_scaling();
        for (index, state) in file.windows.iter().enumerate() {
            let page = pages.get(index).copied().unwrap_or(0).min(total.saturating_sub(1));
            let id = self.next_window_id;
            self.next_window_id += 1;
            let mut window = WallWindow::restore(id, page, state, self.caps.remembers_place());
            if let Some(placement) = file.place(index, &self.screens) {
                // A start has no wall rectangle yet, so a window of another
                // scaling is made wherever the platform puts it and carried
                // from there - hidden, so a start still looks settled.
                window.place_on_arrival(self.main_rect, placement, beside);
            }
            self.windows.push(window);
        }
        if !self.windows.is_empty() {
            // Their pages are part of the plan from the first frame.
            self.needs_sync = true;
            // A display can still be answering when the wall starts; the
            // windows are watched for a few seconds in case it turns up.
            self.restore_phase = RestorePhase::Settling {
                until: Instant::now() + RESTORE_SETTLE,
                checked: Instant::now(),
            };
        }
        self.windows_persisted = Some(file);
    }

    /// Asks the platform which displays are here, when it can answer.
    pub(super) fn refresh_screens(&mut self) {
        if !self.caps.can_enumerate {
            return;
        }
        let screens = crate::displays::screens();
        if screens != self.screens {
            self.screens = screens;
        }
    }

    /// Keeps an eye on the displays for a few seconds after a start.
    ///
    /// A window that could not find the display it belongs on is put there the
    /// moment that display answers - once. A window the viewer has touched is
    /// left alone, and the whole watch ends after `RESTORE_SETTLE`: a wall in
    /// use must not rearrange itself under the person watching it.
    pub(super) fn settle_windows(&mut self) {
        let RestorePhase::Settling { until, checked } = self.restore_phase else {
            return;
        };
        if Instant::now() >= until {
            self.restore_phase = RestorePhase::Done;
            return;
        }
        if checked.elapsed() < SETTLE_INTERVAL {
            return;
        }
        self.restore_phase = RestorePhase::Settling { until, checked: Instant::now() };
        if !self.caps.can_enumerate {
            self.restore_phase = RestorePhase::Done;
            return;
        }
        let fresh = crate::displays::screens();
        if fresh == self.screens {
            return;
        }
        self.screens = fresh;
        for window in &mut self.windows {
            if window.moved {
                continue;
            }
            let Some(saved) = window.saved.clone() else {
                continue;
            };
            let Some(placement) = workspace::place_window(&saved, &self.screens) else {
                continue;
            };
            // Only worth moving when it now belongs somewhere it is not.
            if placement.degraded || window.screen == Some(placement.screen) {
                continue;
            }
            let same_place = window
                .geometry
                .map(|rect| {
                    (rect.min.x - placement.rect.x).abs() < 0.5
                        && (rect.min.y - placement.rect.y).abs() < 0.5
                })
                .unwrap_or(false);
            if same_place {
                window.screen = Some(placement.screen);
                window.degraded = false;
                continue;
            }
            tracing::info!(
                target: "xgview::workspace",
                window = window.id,
                screen = placement.screen,
                "the display it belongs on answered; moving it there"
            );
            // The page it shows does not change, so the plan does not either:
            // only the screen it is drawn on.
            window.move_to(placement);
        }
    }

    /// Where the window memory lives: beside the configuration.
    fn windows_path(&self) -> std::path::PathBuf {
        WindowsFile::beside(&self.config_path)
    }

    /// Forgets where the windows stood, on the viewer's word.
    ///
    /// The windows themselves stay where they are: what is cleared is the
    /// memory, so the next start lays them out afresh instead of putting them
    /// back somewhere the desk no longer has. The file and both of its copies
    /// go, because a `.prev` left behind would be read as the memory.
    pub(super) fn clear_window_memory(&mut self) {
        let path = self.windows_path();
        for extension in ["json", "json.prev", "json.tmp"] {
            match std::fs::remove_file(path.with_extension(extension)) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => tracing::warn!(
                    target: "xgview::workspace",
                    path = %path.display(),
                    %err,
                    "cannot forget the window memory"
                ),
            }
        }
        // Whatever is on screen now is the new truth, and it will be written
        // again as soon as it changes.
        self.windows_persisted = None;
        self.windows_dirty_at = None;
        self.flash(monitor_i18n::tr("settings-workspace-forgotten"), ToastKind::Info);
    }

    /// What the wall would write right now.
    fn window_snapshot(&self) -> WindowsFile {
        let mut file = WindowsFile::default();
        let remembers_place = self.caps.remembers_place();
        file.set_windows(
            self.windows
                .iter()
                .map(|window| window.state(&self.screens, remembers_place))
                .collect(),
        );
        file.group_pages = self.group_pages.clone();
        for (index, window) in self.windows.iter().enumerate() {
            file.set_page(self.config.active_index(), index, window.wanted_page);
        }
        file.normalize();
        file
    }

    /// Writes the window memory when it has changed and has been quiet for a
    /// moment.
    ///
    /// The clock is the point: a window being dragged reports a new rectangle
    /// every frame, and a write per frame would be a file churned in the
    /// thousands while the viewer slides a window across the desk.
    pub(super) fn persist_windows(&mut self) {
        if !self.config.workspace {
            return;
        }
        let snapshot = self.window_snapshot();
        if Some(&snapshot) == self.windows_persisted.as_ref() {
            self.windows_dirty_at = None;
            return;
        }
        let since = *self.windows_dirty_at.get_or_insert_with(Instant::now);
        if since.elapsed() < WINDOW_WRITE_COALESCE {
            return;
        }
        self.write_windows(snapshot);
    }

    /// Writes the window memory now, for the moments a wait cannot be taken:
    /// the wall is being closed, the group is changing, the mode is going off.
    pub(super) fn flush_windows(&mut self) {
        if !self.config.workspace {
            return;
        }
        let snapshot = self.window_snapshot();
        if Some(&snapshot) == self.windows_persisted.as_ref() {
            self.windows_dirty_at = None;
            return;
        }
        self.write_windows(snapshot);
    }

    fn write_windows(&mut self, snapshot: WindowsFile) {
        let path = self.windows_path();
        self.windows_dirty_at = None;
        match snapshot.save(&path) {
            Ok(()) => self.windows_persisted = Some(snapshot),
            Err(err) => {
                // Tried again on the next change or the next flush: the file is
                // the only record of where the windows stood, and a failed
                // write is not a save.
                tracing::warn!(
                    target: "xgview::workspace",
                    path = %path.display(),
                    %err,
                    "cannot write the window memory"
                );
            }
        }
    }

    /// Remembers the page each window is on, for the group being left.
    pub(super) fn store_window_pages(&mut self) {
        let group = self.config.active_index();
        if self.group_pages.len() <= group {
            self.group_pages.resize(group + 1, Vec::new());
        }
        self.group_pages[group] = self.windows.iter().map(|window| window.wanted_page).collect();
    }

    /// Puts every window back on the page it was left on in the active group.
    ///
    /// A page the group no longer has is clamped rather than written: switching
    /// back must find the page the viewer chose.
    pub(super) fn restore_window_pages(&mut self) {
        let group = self.config.active_index();
        let pages = self
            .group_pages
            .get(group)
            .cloned()
            .unwrap_or_default();
        let total = self.scheduler.page_count();
        for (index, window) in self.windows.iter_mut().enumerate() {
            let page = pages.get(index).copied().unwrap_or(0);
            window.wanted_page = page.min(monitor_core::config::MAX_PAGES - 1);
            window.page = page.min(total.saturating_sub(1));
        }
        if !self.windows.is_empty() {
            self.needs_sync = true;
        }
    }

    /// Draws every open window, one viewport each.
    pub(super) fn draw_windows(&mut self, ctx: &egui::Context) {
        if self.windows.is_empty() {
            return;
        }
        // The switch can be turned off while windows are up; the windows go
        // with it, and none of them is drawn again.
        if !self.config.workspace {
            self.close_all_windows();
            return;
        }
        for id in self.windows.iter().map(|window| window.id).collect::<Vec<_>>() {
            let Some(index) = self.windows.iter().position(|window| window.id == id) else {
                continue;
            };
            // Taken out for the frame: the paint needs `&mut self`, and the
            // window's own state has to travel beside it.
            let mut window = self.windows.remove(index);
            let viewport = egui::ViewportId::from_hash_of(("xgview-wall", window.id));
            let builder = self.window_builder(&window, index);
            let mut closed = false;
            ctx.show_viewport_immediate(viewport, builder, |child, _class| {
                if child.input(|input| input.viewport().close_requested()) {
                    closed = true;
                    return;
                }
                // Anything the wall decided from outside: a window cannot be
                // moved from another window's frame, so it is asked here, in
                // the order the decisions were made.
                if let Some(mut moving) = window.pending_move.take() {
                    let now = child.pixels_per_point().max(0.1);
                    if !moving.positioned {
                        // Still on the screen it is leaving, which is the
                        // scaling this frame speaks: the place is given in
                        // physical pixels, divided by that scaling.
                        child.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                            moving.rect.x * moving.scale / now,
                            moving.rect.y * moving.scale / now,
                        )));
                        moving.positioned = true;
                        window.pending_move = Some(moving);
                    } else if (now - moving.scale).abs() > 0.01
                        && moving.waited < SCALE_WAIT_FRAMES
                    {
                        // It has arrived, but the platform has not said yet
                        // what a point is worth on the screen it arrived on:
                        // this frame still speaks the scaling of the screen it
                        // left, and a size given in those would come out twice
                        // too large or too small. One frame more.
                        moving.waited += 1;
                        window.pending_move = Some(moving);
                    } else {
                        // The window is on the new screen now, and this frame's
                        // scaling is that screen's: the size it should have is
                        // the one the placement asked for, in those points.
                        child.send_viewport_cmd(egui::ViewportCommand::InnerSize(
                            egui::vec2(moving.rect.width, moving.rect.height).max(MIN_SIZE),
                        ));
                        // It is where it belongs and the size it belongs at: it
                        // can be looked at. A window that was already on screen
                        // is not hidden, and this says nothing to it.
                        window.born = None;
                        if window.hidden {
                            window.hidden = false;
                            child.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                        }
                    }
                }
                for command in window.pending.drain(..) {
                    child.send_viewport_cmd(command);
                }
                if window.fullscreen && !window.fullscreen_sent {
                    // After the rectangle is in place: a full screen window
                    // fills the screen it is on, so the order decides which
                    // screen that is.
                    child.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                    window.fullscreen_sent = true;
                }
                if child.input(|input| input.viewport().focused.unwrap_or(false)) {
                    self.active_view = Some(window.id);
                }
                if child.input(|input| {
                    input.pointer.any_down() || input.pointer.is_moving() || !input.keys_down.is_empty()
                }) {
                    window.idle_since = Instant::now();
                }
                // Where the platform says the window is. Full screen answers
                // with the screen, which is not the window's own size and place.
                if !window.fullscreen && self.caps.remembers_place() {
                    let (outer, inner) = child.input(|input| {
                        (input.viewport().outer_rect, input.viewport().inner_rect)
                    });
                    if let (Some(outer), Some(inner)) = (outer, inner) {
                        // The place comes from the window's outside, the size
                        // from its inside: the builder hands both back, and
                        // feeding an outer size into an inner one makes every
                        // frame's window bigger than the last by its decorations.
                        let rect = egui::Rect::from_min_size(outer.min, inner.size());
                        if rect.width() >= MIN_SIZE.x && rect.height() >= MIN_SIZE.y {
                            let known = window.geometry;
                            let moved_away = known.is_some_and(|known| {
                                (known.min.x - rect.min.x).abs() > MOVED_TOLERANCE
                                    || (known.min.y - rect.min.y).abs() > MOVED_TOLERANCE
                                    || (known.width() - rect.width()).abs() > MOVED_TOLERANCE
                                    || (known.height() - rect.height()).abs() > MOVED_TOLERANCE
                            });
                            if !moved_away {
                                // Where the wall expects it. Nothing to decide.
                                window.drift_since = None;
                                window.geometry = Some(rect);
                            } else if window.placed_at.elapsed() > SETTLE_QUIET {
                                // A rectangle that disagrees with the wall's
                                // belief is either the viewer's hands or the
                                // platform's bookkeeping, and the two are told
                                // apart by staying power: a drag keeps reporting
                                // a *different* rectangle every frame, while the
                                // two views a viewport is drawn from alternate
                                // between the same pair and never settle on
                                // anything. So a disagreement is believed only
                                // once it has held for a while.
                                let since = *window.drift_since.get_or_insert_with(Instant::now);
                                if since.elapsed() > MOVED_TOLERANCE_TIME {
                                    if !window.moved {
                                        tracing::info!(
                                            target: "xgview::workspace",
                                            window = window.id,
                                            "moved by hand; it will stay where it is put"
                                        );
                                    }
                                    // The viewer's hands: the wall keeps out of
                                    // the way, and what they chose is what is
                                    // remembered - including the screen it is
                                    // now on.
                                    window.moved = true;
                                    window.degraded = false;
                                    window.drift_since = None;
                                    window.geometry = Some(rect);
                                }
                            }
                        }
                    }
                }
                let title = self.window_title(&window);
                if title != window.title {
                    child.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
                    window.title = title;
                }
                // A window that is showing a modal answers the modal: the
                // arrows and the page keys belong to it until it is gone.
                if self.layout_picker_target != Some(window.id) {
                    self.window_keys(child, &mut window);
                }
                egui::CentralPanel::default()
                    .frame(egui::Frame::default().fill(theme::BACKGROUND))
                    .show(child, |ui| {
                        let borrowed = self.borrow_view(&mut window);
                        self.draw_grid(ui);
                        self.window_bar(ui, &mut window);
                        // The layout picker belongs to the screen it was
                        // opened from: a viewer choosing a grid in a window
                        // should see the grid they are choosing.
                        if self.layout_picker_target == Some(window.id) {
                            self.draw_layout_picker(ui.ctx());
                        }
                        self.return_view(&mut window, borrowed);
                    });
            });
            if closed {
                if self.active_view == Some(window.id) {
                    self.active_view = None;
                }
                // Its picker has no screen left to be drawn on.
                if self.layout_picker_target == Some(window.id) {
                    self.layout_picker.close();
                    self.layout_picker_target = None;
                }
                // The pages are remembered by position, so every group's row
                // loses this seat: leaving it behind would move every window
                // after this one onto its neighbour's page.
                for row in &mut self.group_pages {
                    if index < row.len() {
                        row.remove(index);
                    }
                }
                // The page it was the only one showing is decoded for nobody.
                self.needs_sync = true;
                self.mark_dirty();
            } else {
                self.windows.insert(index, window);
            }
        }
    }

    /// The title bar's text: which page this window is showing.
    ///
    /// The page, not a window number: a viewer looking at the task bar wants to
    /// know what is on that screen. Two windows on the same page are told apart
    /// by their order among the ones showing it.
    fn window_title(&self, window: &WallWindow) -> String {
        let page = window.page.min(self.scheduler.page_count().saturating_sub(1)) + 1;
        let title = monitor_i18n::tr_args("window-title", &[("page", page.into())]);
        let same = self
            .windows
            .iter()
            .filter(|other| other.id != window.id && other.page == window.page)
            .count();
        if same == 0 {
            return title;
        }
        let seat = self
            .windows
            .iter()
            .filter(|other| {
                other.id != window.id && other.id < window.id && other.page == window.page
            })
            .count();
        format!("{title} ({})", seat + 2)
    }

    fn window_builder(&self, window: &WallWindow, index: usize) -> egui::ViewportBuilder {
        let mut builder = egui::ViewportBuilder::default()
            .with_title(monitor_i18n::tr_args(
                "window-title",
                &[("page", (window.page + 1).into())],
            ))
            .with_min_inner_size(MIN_SIZE)
            .with_inner_size(DEFAULT_SIZE);
        // A window on its way to a display of another scaling stays out of
        // sight until it is there: it is the wrong size in the wrong place on
        // the way, and nobody wants to watch that.
        if window.hidden {
            builder = builder.with_visible(false);
        }
        // Made beside the wall, on the display whose scaling it can honour.
        if let Some(born) = window.born {
            return builder
                .with_position(born.min)
                .with_inner_size(born.size().max(MIN_SIZE));
        }
        // A start has no wall rectangle to be made beside: the platform decides
        // where it appears, and the move carries it from there.
        if window.hidden {
            return builder;
        }
        // Where it stood last time, if it has stood anywhere yet: a window the
        // viewer put on the second screen belongs there again. The platform is
        // left to pull it back into view if that screen is gone - it knows the
        // screens, and this step does not ask it yet.
        if let Some(geometry) = window.geometry {
            builder = builder
                .with_position(geometry.min)
                .with_inner_size(geometry.size().max(MIN_SIZE));
            return builder;
        }
        // Centred on the wall and stepped, so a window never opens exactly on
        // top of it - that is a window the viewer cannot find.
        if let Some(main) = self.main_rect {
            let step = 32.0 * (index as f32 + 1.0);
            builder = builder.with_position(main.min + egui::vec2(step, step));
        }
        builder
    }

    /// Moves a window's page and cursor into the wall's own state.
    fn borrow_view(&mut self, window: &mut WallWindow) -> Borrowed {
        let borrowed = Borrowed {
            page: self.scheduler.page(),
            wanted_page: self.scheduler.wanted_page(),
            focus: self.scheduler.focus(),
            zoom: self.scheduler.zoom(),
        };
        self.scheduler.set_page(window.page);
        self.scheduler.set_wanted_page(window.wanted_page);
        self.scheduler.set_focus(window.focus);
        // Magnification belongs to the wall, not to a window: a window shows the
        // page, and the picture being magnified stays on the screen that took it.
        self.scheduler.set_zoom(None);
        std::mem::swap(&mut self.slide, &mut window.slide);
        std::mem::swap(&mut self.nav, &mut window.nav);
        self.window_view = Some(window.id);
        borrowed
    }

    /// Puts the wall's state back, keeping whatever the window changed.
    fn return_view(&mut self, window: &mut WallWindow, borrowed: Borrowed) {
        window.page = self.scheduler.page();
        window.wanted_page = self.scheduler.wanted_page();
        window.focus = self.scheduler.focus();
        self.scheduler.set_zoom(borrowed.zoom);
        self.scheduler.set_page(borrowed.page);
        self.scheduler.set_wanted_page(borrowed.wanted_page);
        self.scheduler.set_focus(borrowed.focus);
        std::mem::swap(&mut self.slide, &mut window.slide);
        std::mem::swap(&mut self.nav, &mut window.nav);
        self.window_view = None;
    }

    /// The keys a window answers to itself.
    ///
    /// Arrows walk the page's cells, the page keys turn it, Back drops the
    /// cursor - the same answers the wall gives. Magnifying is the one thing a
    /// window does not do: the picture and the recording belong to the wall.
    fn window_keys(&mut self, ctx: &egui::Context, window: &mut WallWindow) {
        let pressed = |key: Key| ctx.input(|input| input.key_pressed(key));
        if pressed(Key::F11) {
            window.fullscreen = !window.fullscreen;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(window.fullscreen));
        }
        if !(pressed(Key::PageDown)
            || pressed(Key::PageUp)
            || pressed(Key::ArrowLeft)
            || pressed(Key::ArrowRight)
            || pressed(Key::ArrowUp)
            || pressed(Key::ArrowDown)
            || pressed(Key::Escape))
        {
            return;
        }
        let borrowed = self.borrow_view(window);
        if pressed(Key::PageDown) {
            self.turn_page(true, true);
        }
        if pressed(Key::PageUp) {
            self.turn_page(false, true);
        }
        let direction = if pressed(Key::ArrowLeft) {
            Some(Direction::Left)
        } else if pressed(Key::ArrowRight) {
            Some(Direction::Right)
        } else if pressed(Key::ArrowUp) {
            Some(Direction::Up)
        } else if pressed(Key::ArrowDown) {
            Some(Direction::Down)
        } else {
            None
        };
        if let Some(direction) = direction {
            match self.scheduler.navigate(direction) {
                NavigateOutcome::Moved { focus } => {
                    self.scheduler.set_focus(Some(focus));
                }
                NavigateOutcome::PageTurned { page, focus } => {
                    self.scheduler.set_page(page);
                    self.scheduler.set_focus(Some(focus));
                    self.needs_sync = true;
                }
                NavigateOutcome::Blocked => {}
            }
        }
        if pressed(Key::Escape) {
            self.scheduler.set_focus(None);
        }
        self.return_view(window, borrowed);
    }

    /// The window's own bar: the same layout buttons and page stepper the
    /// wall's bar draws, plus the one control that belongs to this screen.
    fn window_bar(&mut self, ui: &mut egui::Ui, window: &mut WallWindow) {
        // A bar over a picture is a tool, not part of the wall: it is drawn
        // while the window is being used and taken away when it is not, the way
        // the wall's own bars behave.
        if window.idle_since.elapsed().as_secs_f32() > self.config.chrome_idle_secs {
            return;
        }
        let area = ui.max_rect();
        egui::Area::new(egui::Id::new(("xgview-window-bar", window.id)))
            .fixed_pos(area.min)
            .order(egui::Order::Foreground)
            .show(ui.ctx(), |ui| {
                egui::Frame::default()
                    .fill(theme::PANEL)
                    .show(ui, |ui| {
                        ui.set_min_width(area.width());
                        ui.horizontal_centered(|ui| {
                            Self::scale_bar(ui);
                            self.nav.open("toolbar");
                            let current = self.scheduler.layout();
                            let layouts =
                                Self::layout_buttons(ui, current, !self.scheduler.is_zoomed());
                            // The grids without a button of their own, behind
                            // the same control the wall's bar puts them behind.
                            let more = ui.selectable_label(
                                (!current.is_standard() && !self.scheduler.is_zoomed())
                                    || (self.layout_picker.is_open()
                                        && self.layout_picker_target == Some(window.id)),
                                current.toolbar_label(),
                            );
                            ui.separator();
                            let info = self.scheduler.page_info();
                            let can_prev = self.can_advance(false);
                            let can_next = self.can_advance(true);
                            let (previous, next) =
                                Self::page_buttons(ui, info.page, info.page_count, can_prev, can_next);
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let fullscreen = icons::button(
                                    ui,
                                    if window.fullscreen { Icon::Collapse } else { Icon::Expand },
                                    window.fullscreen,
                                    &monitor_i18n::tr(if window.fullscreen {
                                        "toolbar-fullscreen-leave-tip"
                                    } else {
                                        "toolbar-fullscreen-enter-tip"
                                    }),
                                );
                                if fullscreen.clicked() {
                                    window.fullscreen = !window.fullscreen;
                                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Fullscreen(
                                        window.fullscreen,
                                    ));
                                }
                                self.nav.item_id(fullscreen.id);
                            });
                            self.nav.item_id(more.id);
                            self.name(&more, "toolbar-layout-more");
                            if more.clicked() {
                                if self.layout_picker.is_open()
                                    && self.layout_picker_target == Some(window.id)
                                {
                                    self.layout_picker.close();
                                    self.layout_picker_target = None;
                                } else {
                                    self.layout_picker.open(());
                                    self.layout_picker_tab = None;
                                    self.layout_picker_target = Some(window.id);
                                    self.layout_picker.from = (!more
                                        .clicked_by(egui::PointerButton::Primary))
                                    .then_some(more.id);
                                }
                            }
                            for (response, layout) in layouts {
                                self.nav.item_id(response.id);
                                self.name(&response, layout_hint(layout));
                                if response.clicked() {
                                    self.set_layout(layout);
                                }
                            }
                            if can_prev {
                                self.nav.item_id(previous.id);
                                self.name(&previous, "toolbar-prev-page");
                            }
                            if previous.clicked() {
                                self.advance(false, !previous.clicked_by(egui::PointerButton::Primary));
                            }
                            if can_next {
                                self.nav.item_id(next.id);
                                self.name(&next, "toolbar-next-page");
                            }
                            if next.clicked() {
                                self.advance(true, !next.clicked_by(egui::PointerButton::Primary));
                            }
                            self.nav.close();
                        });
                    });
            });
    }
}
