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
use super::input::ANSWERED_KEYS;

use monitor_core::workspace::{
    self, Placement, Screen, WindowRect, WindowState, WindowsFile,
};

/// How many windows the wall may have open at once.
///
/// Each one costs the decoders of the page it shows, and the box driving two
/// screens already runs the plan of one. Four is the ceiling the plan commits
/// to; a group without enough pages cannot reach it anyway.
pub(super) const MAX_WINDOWS: usize = 4;

/// The smallest a window may be, in desktop points.
///
/// The bar is one row of controls and needs this much before it would have to
/// wrap; a wrapped bar costs a row of the wall to say nothing more. The number
/// lives with the placement rules, which have to squeeze a saved rectangle into
/// a screen and may not squeeze it below this.
const MIN_SIZE: egui::Vec2 = egui::vec2(
    monitor_core::workspace::MIN_WINDOW.0,
    monitor_core::workspace::MIN_WINDOW.1,
);

/// The size a window opens at, in desktop points.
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
    pub(super) page: usize,
    focus: Option<usize>,
    /// The channel this window has magnified, if any. Only one channel on the
    /// wall is magnified at a time, and this is where a window keeps its claim:
    /// it is lent to the shared scheduler while that window is painted, then
    /// taken back. A press in another window replaces its claim, which is the
    /// hand-off - the last viewer to magnify owns the picture.
    zoom: Option<usize>,
    fullscreen: bool,
    /// Whether the window manager has this window maximized. Kept from the
    /// remembered state until the platform says otherwise; while it is true the
    /// normal geometry is left alone, so unmaximizing returns to it.
    maximized: bool,
    /// A remembered maximized window whose maximize request is still being
    /// confirmed after creation (eframe's inner-size request unmaximizes a
    /// freshly created X11 window).
    maximize_pending: bool,
    /// Whether the follow-up maximize command has been sent for this window.
    maximize_sent: bool,
    /// When to stop waiting for that command to be confirmed.
    maximize_deadline: Instant,
    slide: Slide,
    nav: Nav,
    /// A window's focus ring is its own, just as its navigation layer is.
    /// These travel with `nav` through `borrow_view`: the wall's frame must not
    /// answer a Back, a status line or a greyed control on the strength of a
    /// focus that belongs to a viewport it did not draw.
    owner: Owner,
    focus_at_end: Option<Id>,
    focused_name: Option<&'static str>,
    focus_names: HashMap<Id, &'static str>,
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
    /// The viewport's inside, in desktop points. A global pointer is hit-tested
    /// against `geometry` (the frame) and turned into a local point with this
    /// one, so a cross-window drop lands on the right cell.
    pub(super) inner: Option<egui::Rect>,
    /// Whether this window was minimized when it was last drawn. The streams are
    /// paused only while every window is; see `crate::minimized`. Immediate
    /// viewports are driven by the wall's frame, so this is refreshed even when
    /// the minimized window itself no longer asks for a repaint.
    pub(super) minimized: bool,
    /// The ppp `inner` was measured in. A global pointer is in the scale of
    /// the display it is over, which can differ from a window's own ppp on a
    /// mixed-DPI wall; converting by the wrong one slides a dragged thumbnail
    /// further off the cursor the further it gets from the desktop origin.
    pub(super) ppp: f32,
    /// A cross-window swap has just hovered this window. Raising a viewport is
    /// a command its own context has to send, so the drag only marks this and
    /// the window's frame spends it.
    pub(super) focus_pending: bool,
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
    /// Frames the window has been visible since a move across scalings. Full
    /// screen waits for this so the platform knows which display it is on.
    /// A window made on its display starts at [`FULLSCREEN_SETTLE_FRAMES`],
    /// having no display to be introduced to.
    settle_frames: u32,
    /// Entering full screen is a request for the picture alone: hide the bar
    /// on the next frame rather than waiting for the idle clock, which the
    /// very click that asked for full screen has just reset.
    bars_hidden_now: bool,
    /// Where the two bars were last drawn, in this viewport's own points. Kept
    /// across the frames they are hidden so a press in the band they occupied
    /// asks them back - the same pointer door the wall keeps in `chrome.bars`.
    /// Without it a window can only come back by a key or a blind click, and
    /// the click that reaches for the bar lands on the tile underneath instead.
    bars: Option<(egui::Rect, egui::Rect)>,
    /// Where the window is made, while it is being carried to the display it
    /// belongs on. `None` once it has arrived, and for a window that is made
    /// where it belongs.
    ///
    /// See [`XgViewApp::place_on_arrival`] for why a window of another scaling
    /// is not made where it is going.
    born: Option<egui::Rect>,
    /// Whether it is being kept out of sight while it is carried.
    hidden: bool,
    /// A window brought back with the startup batch arrives without taking
    /// the foreground. Every viewport is created active by default, so a start
    /// with several restored windows left the last one in front and named it
    /// `active_view` - the viewer came back to a window they did not choose,
    /// and a remote key without a window of its own went there. A window
    /// opened during the session still arrives active, as the viewer asked,
    /// even when its geometry came from the file.
    arrives_inactive: bool,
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

/// Whether a frame has a key this window answers at all - the gate before
/// `borrow_view`, which must not swap the wall's state on a frame that only
/// moved the mouse. The set has to name every key `window_keys` goes on to
/// read, or that key is silently dropped before `parse_keys` can consume it.
/// F1 and F2 are the ones that were missed: the panels they open are the
/// wall's, but the press arrives in this viewport's own input queue.
fn window_has_a_key_to_answer(input: &egui::InputState) -> bool {
    // The gate and the parser read one table. A key the shared pipeline reads
    // but the gate omits is dropped before `handle_keys_on` can consume it;
    // F1 and F2 were the ones that were missed.
    input.events.iter().any(|event| {
        matches!(
            event,
            egui::Event::Key { key, pressed: true, .. } if ANSWERED_KEYS.contains(key)
        )
    })
}

impl WallWindow {
    /// The page this window is showing, as last clamped to the group's pages.
    pub(super) fn page(&self) -> usize {
        self.page
    }

    /// The channel this window has magnified, lent to the scheduler while it
    /// is painted. `view_demands` reads it directly, before any window is
    /// borrowed, so the planner decodes the picture the viewer will see.
    pub(super) fn focus_at_end(&self) -> Option<egui::Id> {
        self.focus_at_end
    }

    pub(super) fn zoom(&self) -> Option<usize> {
        self.zoom
    }

    /// The four numbers lent to the scheduler for this window's frame, or
    /// taken back from it when the frame is done.
    pub(super) fn view_state(&self) -> ViewState {
        ViewState {
            wanted_page: self.wanted_page,
            page: self.page,
            focus: self.focus,
            zoom: self.zoom,
        }
    }

    pub(super) fn set_view_state(&mut self, state: ViewState) {
        self.wanted_page = state.wanted_page;
        self.page = state.page;
        self.focus = state.focus;
        self.zoom = state.zoom;
    }

    /// Give up this window's magnification, as happens when another surface
    /// takes the one picture.
    pub(super) fn clear_zoom(&mut self) {
        self.zoom = None;
    }

    /// What has to survive a restart: where it stood, whether it was full
    /// screen, and the page the viewer chose - the wish, not the clamp, so a
    /// page hidden by a layout change is still the page it goes back to.
    ///
    /// A window standing on a fallback screen reports what the file already
    /// said about it: a display switched off at the plug is not a wall
    /// rearranged, and writing the fallback down would lose the arrangement for
    /// good (6.4.1 ⑥). Once the viewer has moved it, their hands win.
    fn state(&self, screens: &[Screen], remembers_place: bool, zoom: f32) -> WindowState {
        if !remembers_place {
            // Nothing was positioned by this program, so there is nothing to
            // remember about where it stands - and recording a rectangle that
            // was never applied would be a promise nothing keeps.
            return WindowState {
                fullscreen: self.fullscreen,
                maximized: self.maximized,
                ..Default::default()
            };
        }
        if self.degraded && !self.moved {
            let mut state = self.saved.clone().unwrap_or_default();
            state.fullscreen = self.fullscreen;
            state.maximized = self.maximized;
            return state;
        }
        // To whole points. The platform reports half-point positions and sizes,
        // so a window that has not moved comes back a little different every
        // start - which would be a write for nothing, and a file that never
        // settles. A point is finer than anyone can see.
        let geometry = self.geometry.map(|rect| {
            let desktop = to_desktop(rect, zoom);
            WindowRect {
                x: desktop.x.round(),
                y: desktop.y.round(),
                width: desktop.width.round(),
                height: desktop.height.round(),
            }
        });
        let mut state = WindowState {
            geometry,
            fullscreen: self.fullscreen,
            maximized: self.maximized,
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
                let work = screen.work_in_points();
                state.monitor_rect = Some([work.x, work.y, work.width, work.height]);
                state.fraction = Some(workspace::fraction_of(rect, screen));
            }
        }
        state
    }

    fn restore(
        id: u64,
        page: usize,
        state: &WindowState,
        remembers_place: bool,
        zoom: f32,
    ) -> Self {
        let mut window = Self::new(id, page);
        // A compositor that places windows itself would ignore the request, so
        // the window is not given one: only the count, the page and the full
        // screen flag are honoured there, and those it can honour.
        if remembers_place {
            window.geometry = state.geometry.map(|rect| to_egui(rect, zoom));
        }
        window.fullscreen = state.fullscreen;
        window.maximized = state.maximized;
        window.maximize_pending = state.maximized;
        window.maximize_sent = false;
        window.maximize_deadline = Instant::now();
        window.saved = Some(state.clone());
        window
    }

    /// Records where the window belongs, for one that does not exist yet.
    ///
    /// The builder is given this rectangle when the viewport is created, and
    /// the platform creates the window on the screen that rectangle names - so
    /// nothing has to be moved afterwards, and a start does not show a window
    /// jumping into place.
    fn place(&mut self, placement: Placement, zoom: f32) {
        self.geometry = Some(to_egui(placement.rect, zoom));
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
        // The frames a carried window waits are for the platform to accept
        // the display it was moved to. This one was made there, so a full
        // screen request can go out on its first visible frame - otherwise a
        // restored full screen window shows as a windowed one for as long as
        // the start takes to settle.
        self.settle_frames = FULLSCREEN_SETTLE_FRAMES;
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
        zoom: f32,
    ) {
        if beside.map_or(true, |beside| (placement.scale - beside).abs() < 0.01) {
            self.place(placement, zoom);
            return;
        }
        self.geometry = Some(to_egui(placement.rect, zoom));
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
    fn move_to(&mut self, placement: Placement, zoom: f32) {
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
        self.geometry = Some(to_egui(placement.rect, zoom));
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
            zoom: None,
            fullscreen: false,
            maximized: false,
            maximize_pending: false,
            maximize_sent: false,
            maximize_deadline: Instant::now(),
            slide: Slide::default(),
            // The whole scope declaration is shared with the wall, not just
            // the panels this window happens to open today. The custom-grid
            // editor used to be assembled here piecemeal and was left out: its
            // focus landed on the hint but every arrow died in `nav.step`,
            // which had no definition for the scope. One table for both
            // surfaces means there is no second list to forget to update.
            nav: Nav::new(&super::surface_scopes()),
            owner: Owner::Grid,
            focus_at_end: None,
            focused_name: None,
            focus_names: HashMap::new(),
            title: String::new(),
            idle_since: Instant::now(),
            geometry: None,
            inner: None,
            minimized: false,
            ppp: 1.0,
            focus_pending: false,
            saved: None,
            screen: None,
            degraded: false,
            moved: false,
            fullscreen_sent: false,
            settle_frames: 0,
            bars_hidden_now: false,
            bars: None,
            born: None,
            hidden: false,
            arrives_inactive: false,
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

/// How long a window carried across scalings waits, after it is shown, before
/// it is told to go full screen. The platform needs the frames to place the
/// window on its new display first; a window made on that display starts at
/// the count already reached, so it can go full screen on its first frame.
const FULLSCREEN_SETTLE_FRAMES: u32 = 2;

/// An egui rectangle in desktop points: egui points are physical pixels
/// divided by `display scale * interface scale`, so multiplying by the live
/// interface scale brings the geometry back to the unit it is stored and
/// placed in.
fn to_desktop(rect: egui::Rect, zoom: f32) -> WindowRect {
    let zoom = crate::zoom_or_one(zoom);
    WindowRect {
        x: rect.min.x * zoom,
        y: rect.min.y * zoom,
        width: rect.width() * zoom,
        height: rect.height() * zoom,
    }
}

/// A desktop rectangle in egui points, for a builder or viewport command:
/// egui-winit multiplies those by the live interface scale when it applies
/// them, so dividing here keeps the window the size and place it has on the
/// desk whatever the interface scale is.
fn to_egui(rect: WindowRect, zoom: f32) -> egui::Rect {
    let zoom = crate::zoom_or_one(zoom);
    egui::Rect::from_min_size(
        egui::pos2(rect.x / zoom, rect.y / zoom),
        egui::vec2(rect.width / zoom, rect.height / zoom),
    )
}

/// Whether the outer rectangle fills one of the displays' work areas.
///
/// A zoomed macOS window - the native green-button maximize - is exactly the
/// screen's visible frame. This is what tells the window memory that macOS
/// window is maximized. egui-winit only asks the platform for the maximized
/// flag when a window is created (asking again mid-run can deadlock there),
/// so that flag stays at whatever the window was born with and cannot say
/// whether the viewer has zoomed or unzoomed it since.
#[cfg(any(target_os = "macos", test))]
fn fills_work_area(outer: Option<egui::Rect>, screens: &[Screen], zoom: f32) -> bool {
    let Some(outer) = outer else {
        return false;
    };
    let rect = to_desktop(outer, zoom);
    screens.iter().any(|screen| {
        let work = screen.work_in_points();
        (rect.x - work.x).abs() <= 2.0
            && (rect.y - work.y).abs() <= 2.0
            && (rect.width - work.width).abs() <= 2.0
            && (rect.height - work.height).abs() <= 2.0
    })
}

/// Whether this viewport is maximized on the platform it runs on.
///
/// Windows, X11 and Wayland report it live through egui. On macOS that flag is
/// frozen at window creation, so the window's own frame answers instead; see
/// [`fills_work_area`].
fn window_is_maximized(viewport: &egui::ViewportInfo, screens: &[Screen], zoom: f32) -> bool {
    #[cfg(target_os = "macos")]
    {
        let _ = viewport.maximized;
        fills_work_area(viewport.outer_rect, screens, zoom)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (screens, zoom);
        viewport.maximized == Some(true)
    }
}

impl XgViewApp {
    /// The interface scale egui is drawing this frame with.
    fn live_zoom(&self) -> f32 {
        crate::zoom_or_one(self.zoom_live)
    }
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
        let zoom = self.live_zoom();
        let id = self.next_window_id;
        self.next_window_id += 1;
        let group = self.config.active_index();
        // A page that has had a window before comes back whole: its place, its
        // size and the display it stood on. The memory is per group, so the
        // same page in another configuration starts fresh. A page nobody has
        // opened yet gets a window beside the wall.
        let remembered = self
            .windows_persisted
            .as_ref()
            .and_then(|file| file.page_window(group, page))
            .cloned();
        let mut window = match remembered.as_ref() {
            Some(state) => {
                let mut window =
                    WallWindow::restore(id, page, state, self.caps.remembers_place(), zoom);
                if window.fullscreen && self.window_hides_on_fullscreen() {
                    window.bars_hidden_now = true;
                }
                window
            }
            None => WallWindow::new(id, page),
        };
        // Where to put it: the screens answer when the platform can be asked.
        // When it cannot - a compositor places windows itself - the platform
        // chooses, and the only thing worth saying is "not exactly on top of
        // the wall".
        let open: Vec<WindowRect> = self
            .windows
            .iter()
            .filter_map(|other| other.geometry)
            .map(|rect| to_desktop(rect, zoom))
            .collect();
        let main = self.main_rect.map(|rect| to_desktop(rect, zoom));
        let placement = remembered
            .as_ref()
            .and_then(|state| workspace::place_window(state, &self.screens))
            .or_else(|| workspace::place_new_window(&self.screens, main, &open));
        match placement {
            Some(placement) => {
                let beside = self.wall_scaling();
                window.place_on_arrival(self.main_rect, placement, beside, zoom);
            }
            None => {
                if let (Some(main), true) = (self.main_rect, self.caps.remembers_place()) {
                    let step = 32.0 * (self.windows.len() as f32 + 1.0) / zoom;
                    let rect = egui::Rect::from_min_size(
                        main.min + egui::vec2(step, step),
                        DEFAULT_SIZE / zoom,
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
        let zoom = self.live_zoom();
        let index = self
            .main_rect
            .and_then(|rect| workspace::screen_at(to_desktop(rect, zoom), &self.screens))
            .or_else(|| self.screens.iter().position(|screen| screen.primary));
        self.screens.get(index?).map(|screen| screen.scale)
    }

    /// Gives up the one magnification when the surface holding it goes away.
    ///
    /// The claim and the recording live in the application, not in the window
    /// widget. A window closed while its strip was up left both behind: a
    /// decoder and a server request playing for a screen nobody was watching,
    /// and an owner pointing at a window that no longer existed, which kept the
    /// wall's own strip from ever coming back.
    fn relinquish_window_zoom(&mut self, id: u64) {
        if self.zoom_owner != Some(id) {
            return;
        }
        // The recording is still the closing surface's when it is stopped:
        // that is where its focus and its strip were drawn. Clearing the owner
        // first would answer with the wall's focus and queue a seat for a
        // viewport that is about to disappear.
        let wall_focus = self.focus_at_end;
        self.focus_at_end = None;
        self.leave_playback();
        self.focus_at_end = wall_focus;
        self.focus_ops.remove(&Some(id));
        self.zoom_owner = None;
        self.tile_bar.hide();
        self.zoom_park_at = None;
        self.needs_sync = true;
        self.mark_dirty();
        self.apply_audio();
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
            let gone = self.windows.remove(index).id;
            self.relinquish_window_zoom(gone);
            let kind = SurfaceKind::Window(gone);
            if self.layout_picker.is_open_on(kind) {
                self.layout_picker.close();
            }
            if self.layout_editor.is_open_on(kind) {
                self.layout_editor.close();
            }
            if self.camera_edit.is_open_on(kind) {
                self.camera_edit.close();
            }
            if self.remove_confirm.is_open_on(kind) {
                self.remove_confirm.close();
            }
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
        let gone = self.windows.iter().map(|window| window.id).collect::<Vec<_>>();
        self.windows.clear();
        // A drag may have started in a window that no longer exists. Dropping
        // it here stops a later release from completing a swap against a cell
        // that belonged to a page now gone.
        self.swap_drag = None;
        for id in gone {
            self.relinquish_window_zoom(id);
            let kind = SurfaceKind::Window(id);
            if self.layout_picker.is_open_on(kind) {
                self.layout_picker.close();
            }
            if self.layout_editor.is_open_on(kind) {
                self.layout_editor.close();
            }
            if self.camera_edit.is_open_on(kind) {
                self.camera_edit.close();
            }
            if self.remove_confirm.is_open_on(kind) {
                self.remove_confirm.close();
            }
        }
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
        // Entering magnification is protected. The owner follows whichever
        // surface pressed Enter, so a window's prompt stays in that window and
        // a replay after the PIN still magnifies there.
        let surface = self.action_surface();
        if !self.require_access(PendingIntent::ZoomHere(surface.window_id()), surface) {
            return;
        }
        // On the desktop a window can hold the one magnification itself: the
        // picture is drawn in this viewport by the same grid the wall uses.
        // Android has no per-window surface, so there the key still points the
        // viewer at the main window.
        #[cfg(target_os = "android")]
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
        if !self.config.multi_window {
            return;
        }
        self.refresh_screens();
        let path = self.windows_path();
        let Some(mut file) = WindowsFile::load(&path) else {
            self.windows_persisted = Some(WindowsFile::default());
            return;
        };
        file.migrate_legacy_units(self.config.ui_zoom);
        self.group_pages = file.group_pages.clone();
        let pages = file.pages(self.config.active_index()).to_vec();
        let total = self.scheduler.page_count();
        let beside = self.wall_scaling();
        let zoom = self.live_zoom();
        for (index, state) in file.windows.iter().enumerate() {
            let page = pages.get(index).copied().unwrap_or(0).min(total.saturating_sub(1));
            let id = self.next_window_id;
            self.next_window_id += 1;
            let mut window =
                WallWindow::restore(id, page, state, self.caps.remembers_place(), zoom);
            // Only the windows restored as a batch at startup stand down from
            // the foreground. `open_window` also uses `restore` when a page has
            // a remembered geometry, but that is a window the viewer just
            // asked for: it has to arrive active like any other new one.
            window.arrives_inactive = true;
            // Coming back full screen is the same request as pressing the key:
            // the picture and nothing else, no bar that fades after a moment.
            if window.fullscreen && self.window_hides_on_fullscreen() {
                window.bars_hidden_now = true;
            }
            if let Some(placement) = file.place(index, &self.screens) {
                // A start has no wall rectangle yet, so a window of another
                // scaling is made wherever the platform puts it and carried
                // from there - hidden, so a start still looks settled.
                window.place_on_arrival(self.main_rect, placement, beside, zoom);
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
        let zoom = self.live_zoom();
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
            let target = to_egui(placement.rect, zoom);
            let same_place = window
                .geometry
                .map(|rect| {
                    (rect.min.x - target.min.x).abs() < 0.5
                        && (rect.min.y - target.min.y).abs() < 0.5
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
            window.move_to(placement, zoom);
        }
    }

    /// Whether the main window's geometry is being tracked for this run: on
    /// the desktop with the remember switch on. `--size` does not stop this:
    /// it only picks the opening size, which the regular sampling then
    /// records like any other size.
    pub(super) fn main_geometry_tracked(&self) -> bool {
        !cfg!(target_os = "android") && self.config.remember_window_geometry
    }

    /// The main window's rectangle in its normal windowed state, in points, or
    /// `None` while it is full screen, maximized, minimized or the platform
    /// gives no size. `inner` gives the size and `outer.min` the place; a
    /// platform without a position (Wayland) still reports the size through
    /// the screen rectangle, and the place becomes zero - unused there.
    fn normal_main_rect(&self, ctx: &egui::Context) -> Option<WindowRect> {
        if self.fullscreen {
            return None;
        }
        let zoom = crate::zoom_or_one(ctx.zoom_factor());
        let (inner, outer, minimized, maximized, fullscreen, screen) = ctx.input(|input| {
            let viewport = input.viewport();
            (
                viewport.inner_rect,
                viewport.outer_rect,
                viewport.minimized,
                window_is_maximized(viewport, &self.screens, zoom),
                viewport.fullscreen,
                input.screen_rect(),
            )
        });
        // A minimized macOS window is not positioned at all (both rectangles
        // are absent) and its minimized flag is frozen like the maximized one.
        #[cfg(target_os = "macos")]
        if inner.is_none() && outer.is_none() {
            return None;
        }
        if fullscreen == Some(true) || minimized == Some(true) || maximized {
            return None;
        }
        let inner = inner.unwrap_or(screen);
        let width = (inner.width() * zoom).round();
        let height = (inner.height() * zoom).round();
        let min = monitor_core::workspace::MAIN_MIN_WINDOW;
        if !width.is_finite() || !height.is_finite() || width < min.0 || height < min.1 {
            return None;
        }
        let origin = outer.map(|rect| rect.min).unwrap_or(egui::Pos2::ZERO);
        Some(WindowRect {
            x: (origin.x * zoom).round(),
            y: (origin.y * zoom).round(),
            width,
            height,
        })
    }

    /// Sends the maximize request for a main window remembered as maximized
    /// again after the platform has created it, and stops waiting once the
    /// platform reports the state (or the deadline passes).
    ///
    /// The builder asks for it as well, which is what keeps a Wayland start
    /// from showing a windowed frame first; on X11 eframe's later inner-size
    /// request unmaximizes the freshly made window, so one command from the
    /// first frame puts it back.
    pub(super) fn apply_startup_maximize(&mut self, ctx: &egui::Context) {
        let Some(deadline) = self.startup_maximize else {
            return;
        };
        if self.fullscreen {
            self.startup_maximize = None;
            return;
        }
        let zoom = crate::zoom_or_one(ctx.zoom_factor());
        let (maximized, platform_fullscreen) = ctx.input(|input| {
            let viewport = input.viewport();
            (
                window_is_maximized(viewport, &self.screens, zoom),
                viewport.fullscreen == Some(true),
            )
        });
        if maximized && !platform_fullscreen {
            self.startup_maximize = None;
            return;
        }
        if !self.startup_maximize_sent {
            self.startup_maximize_sent = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        }
        if Instant::now() >= deadline {
            self.startup_maximize = None;
        }
    }

    /// Samples the main window's normal-state geometry once a frame while the
    /// configuration asks to remember it. Full screen, maximized and minimized
    /// are not normal states: their rectangle is the screen's, and keeping the
    /// last normal value lets leaving them restore what was there. A maximized
    /// window is still recorded as maximized, beside the normal rectangle it
    /// will return to when unmaximized.
    pub(super) fn sample_main_memory(&mut self, ctx: &egui::Context) {
        if !self.main_geometry_tracked() || self.startup_locked {
            return;
        }
        if self.startup_maximize.is_some() {
            return;
        }
        let zoom = crate::zoom_or_one(ctx.zoom_factor());
        let (minimized, maximized, platform_fullscreen) = ctx.input(|input| {
            let viewport = input.viewport();
            (
                viewport.minimized == Some(true),
                window_is_maximized(viewport, &self.screens, zoom),
                viewport.fullscreen == Some(true),
            )
        });
        if self.fullscreen || platform_fullscreen || minimized {
            return;
        }
        if maximized {
            let known = self.main_memory.as_ref();
            if known.map_or(true, |state| !state.maximized) {
                let mut state = known.cloned().unwrap_or_default();
                state.maximized = true;
                self.main_memory = Some(state);
            }
            return;
        }
        let Some(rect) = self.normal_main_rect(ctx) else {
            return;
        };
        if let Some(pause) = self.main_memory_pause {
            let same = (rect.x - pause.x).abs() <= 2.0
                && (rect.y - pause.y).abs() <= 2.0
                && (rect.width - pause.width).abs() <= 2.0
                && (rect.height - pause.height).abs() <= 2.0;
            if same {
                if let Some(state) = self.main_memory.as_mut() {
                    state.maximized = false;
                }
                return;
            }
            self.main_memory_pause = None;
        }
        let mut state = WindowState { geometry: Some(rect), ..Default::default() };
        if let Some(index) = workspace::screen_at(rect, &self.screens) {
            let screen = &self.screens[index];
            state.monitor = screen.name.clone();
            state.monitor_edid = screen.id.clone();
            let work = screen.work_in_points();
            state.monitor_rect = Some([work.x, work.y, work.width, work.height]);
            state.fraction = Some(workspace::fraction_of(rect, screen));
        }
        if self.main_memory.as_ref() != Some(&state) {
            self.main_memory = Some(state);
        }
    }

    /// Asks the platform which displays are here now and then while the main
    /// window's geometry is being remembered, so the memory records the display
    /// the window is on even when no secondary window asks for a refresh.
    pub(super) fn refresh_screens_periodically(&mut self) {
        if !self.main_geometry_tracked() || !self.caps.can_enumerate {
            return;
        }
        if Instant::now() < self.screens_refresh_at {
            return;
        }
        self.screens_refresh_at = Instant::now() + Duration::from_secs(2);
        let fresh = crate::displays::screens();
        if fresh != self.screens {
            self.screens = fresh;
        }
    }

    /// The geometry the main window should take when full screen is left:
    /// the command-line size, else the remembered geometry (placed on the
    /// displays when the platform can do so), else the fixed 1280x720.
    pub(super) fn windowed_start_geometry(&self) -> crate::StartGeometry {
        if let Some(size) = self.window_size_override {
            return crate::StartGeometry { size, position: None, maximized: false };
        }
        if self.config.remember_window_geometry {
            if let Some(state) = &self.main_memory {
                if self.caps.remembers_place() && !self.screens.is_empty() {
                    if let Some(placement) = workspace::place_main_window(state, &self.screens) {
                        return crate::StartGeometry {
                            size: [placement.rect.width, placement.rect.height],
                            position: Some([placement.rect.x, placement.rect.y]),
                            maximized: state.maximized,
                        };
                    }
                }
                if let Some(geometry) = state.geometry {
                    return crate::StartGeometry {
                        size: crate::clamp_window_size([geometry.width, geometry.height]),
                        position: None,
                        maximized: state.maximized,
                    };
                }
            }
        }
        crate::StartGeometry { size: crate::WINDOWED_SIZE, position: None, maximized: false }
    }

    /// Where the window memory lives: beside the configuration.
    fn windows_path(&self) -> std::path::PathBuf {
        WindowsFile::beside(&self.config_path)
    }

    /// Writes or removes the window memory file from a complete snapshot.
    /// An empty file is removed rather than left behind: a wall with nothing
    /// remembered has no memory on disk.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    fn store_memory_file(&mut self, mut file: WindowsFile) {
        let path = self.windows_path();
        file.normalize();
        self.windows_dirty_at = None;
        if file.is_empty() {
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
            self.windows_persisted = Some(WindowsFile {
                version: monitor_core::workspace::WINDOWS_VERSION,
                ..Default::default()
            });
            return;
        }
        file.version = monitor_core::workspace::WINDOWS_VERSION;
        match file.save(&path) {
            Ok(()) => {
                self.windows_persisted = Some(file);
            }
            Err(err) => tracing::warn!(
                target: "xgview::workspace",
                path = %path.display(),
                %err,
                "cannot write the window memory"
            ),
        }
    }

    /// Forgets where the secondary windows stood, on the viewer's word, while
    /// keeping the main window's memory. The windows themselves stay where they
    /// are: what is cleared is the memory, so the next start lays the secondary
    /// windows out afresh instead of putting them back somewhere the desk no
    /// longer has.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    pub(super) fn clear_window_memory(&mut self) {
        let mut file = self.windows_persisted.clone().unwrap_or_else(|| WindowsFile {
            version: monitor_core::workspace::WINDOWS_VERSION,
            ..Default::default()
        });
        file.windows.clear();
        file.group_pages.clear();
        file.page_windows.clear();
        if self.main_geometry_tracked() {
            file.main = self.main_memory.clone();
        }
        file.normalize();
        self.store_memory_file(file);
        self.flash(monitor_i18n::tr("settings-clear-window-positions-forgotten"), ToastKind::Info);
    }

    /// What the wall would write right now.
    fn window_snapshot(&self) -> WindowsFile {
        let mut file = WindowsFile {
            version: monitor_core::workspace::WINDOWS_VERSION,
            ..Default::default()
        };
        let remembers_place = self.caps.remembers_place();
        let zoom = self.live_zoom();
        if self.config.multi_window {
            let group = self.config.active_index();
            file.set_windows(
                self.windows
                    .iter()
                    .map(|window| window.state(&self.screens, remembers_place, zoom))
                    .collect(),
            );
            file.group_pages = self.group_pages.clone();
            // A page keeps its window even after that window closes, so start
            // from the remembered rows and let the windows standing now
            // replace their own page. A window on a fallback display reports
            // what the file said, so it cannot overwrite a memory it could not
            // honour.
            if let Some(persisted) = &self.windows_persisted {
                file.page_windows = persisted.page_windows.clone();
            }
            for (index, window) in self.windows.iter().enumerate() {
                file.set_page(group, index, window.wanted_page);
                file.set_page_window(
                    group,
                    window.wanted_page,
                    window.state(&self.screens, remembers_place, zoom),
                );
            }
        } else if let Some(persisted) = &self.windows_persisted {
            // The secondary windows are not tracked now, but what was
            // remembered for them stays in the file for when the mode is
            // turned on again.
            file.windows = persisted.windows.clone();
            file.group_pages = persisted.group_pages.clone();
            file.page_windows = persisted.page_windows.clone();
        }
        // The main window's record: sampled while the remember switch is on,
        // and otherwise whatever the file already held - switching the switch
        // off must not erase what is there, even though nothing reads it.
        if self.main_geometry_tracked() {
            if self.main_memory.is_some() {
                file.main = self.main_memory.clone();
            } else if let Some(persisted) = &self.windows_persisted {
                file.main = persisted.main.clone();
            }
        } else if let Some(persisted) = &self.windows_persisted {
            file.main = persisted.main.clone();
        }
        file.normalize();
        file
    }

    /// Whether either kind of window memory is being tracked this run.
    fn tracks_windows(&self) -> bool {
        self.config.multi_window || self.main_geometry_tracked()
    }

    /// Writes the window memory when it has changed and has been quiet for a
    /// moment.
    ///
    /// The clock is the point: a window being dragged reports a new rectangle
    /// every frame, and a write per frame would be a file churned in the
    /// thousands while the viewer slides a window across the desk.
    pub(super) fn persist_windows(&mut self) {
        if !self.tracks_windows() || self.startup_locked {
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
        if !self.tracks_windows() || self.startup_locked {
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
            // Both have to fit the group being entered. `prune_windows()` reads
            // `wanted_page` to decide whether a window still has a page, and
            // would close it - and truncate every group's saved row - if it
            // still named a page this group does not have. The unclamped page
            // stays in `group_pages` for the group just left, so switching back
            // still finds where the viewer put this window.
            window.wanted_page = page.min(total.saturating_sub(1));
            window.page = window.wanted_page;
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
        if !self.config.multi_window {
            self.close_all_windows();
            return;
        }
        // The scheduler is lent to each window below. Keep the wall's page for
        // a swap that starts in one of them and drops on the wall itself.
        self.swap_wall_page = Some(self.scheduler.page());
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
                let zoom = self.live_zoom();
                // The system cursor is global, but each viewport holds its own
                // `cursor_icon` across frames. Without this, a window that
                // painted during a swap keeps re-applying the hand on every
                // later repaint, including after the drop landed elsewhere.
                self.swap_cursor(child);
                if child.input(|input| input.viewport().close_requested()) {
                    closed = true;
                    return;
                }
                // A swap dragged in from another window is hovering this one.
                // Only this context can raise this viewport, so the request is
                // carried on the window and spent here, a frame later.
                if std::mem::take(&mut window.focus_pending) {
                    child.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                // Where this viewport actually is, for a swap dragged in from
                // another surface. Unlike the placement memory below, a hit
                // test wants the rectangle even when the window is full screen.
                window.inner = child.input(|input| input.viewport().inner_rect);
                // Sampled on the wall's frame rather than on a repaint of this
                // window, so a minimized secondary does not keep reporting its
                // last visible state to the pause clock.
                window.minimized = child.input(|input| crate::minimized::is_minimized(input.viewport()));
                window.ppp = child.pixels_per_point();
                // The blank is one state shared by every viewport, but
                // `begin_frame` reads only the wall's context. A tap or a key
                // aimed at this window has to reach the same state machine or
                // it would never wake the wall. `notice_input` stamps the
                // shared `interrupted_at`; the next `begin_frame` then lifts
                // the blank on every window together. Read this window's input
                // before consuming it, so the very press that wakes the wall
                // is thrown away rather than also pressing a control hidden
                // behind the black - the same rule the wall keeps.
                if self.blackout_on {
                    self.blackout.notice_input(child, self.time);
                    child.input_mut(|input| input.events.clear());
                    child.set_cursor_icon(egui::CursorIcon::None);
                }
                // A window's ring is a navigation layer of its own, every bit
                // as much as the wall's: it starts its frame empty and closes
                // it by publishing what was drawn as the layout the next
                // frame's arrows will walk. Without the close, `prev` stays
                // empty for ever - `owns`, `step` and `first_in_scope` all
                // read it - so a focus that reached the bar was read back as
                // "the page has it" and the arrows went to the grid instead.
                // The close also locks the arrows away from egui's own focus
                // walk, which otherwise takes them before `window_keys`.
                window.nav.begin();
                // A reveal asked for at this window's frame end is armed on
                // this window's own layer. The wall's `route_keys` only ever
                // took a global reveal, so a control given the focus here was
                // never scrolled into view.
                if let Some(next) = self.reveal_next.remove(&Some(window.id)) {
                    window.nav.arm_reveal(next);
                }
                // The wall clears its names as its keys begin; a window must
                // do the same or the status line keeps naming controls that
                // left the strip several recordings ago.
                window.focus_names.clear();
                // Focus answers that arrived on the wall's frame are applied
                // here, in the context that actually drew their widgets.
                let surface = Surface::window(child, window.id);
                self.apply_focus(surface);
                // A PIN prompt opened from this window needs the ring's place
                // in *this* context. The wall's `gate_focus_before` names a
                // control in another context, and the window is borrowed out
                // of `self.windows` for the frame, so neither can answer for
                // it later. Take the reading here, at the frame's start.
                self.window_focus_before.insert(window.id, surface.focused());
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
                    } else if (now - moving.scale * zoom).abs() > 0.01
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
                            egui::vec2(moving.rect.width, moving.rect.height).max(MIN_SIZE)
                                / zoom,
                        ));
                        // It is where it belongs and the size it belongs at: it
                        // can be looked at. A window that was already on screen
                        // is not hidden, and this says nothing to it.
                        window.born = None;
                        if window.hidden {
                            window.hidden = false;
                            window.settle_frames = 0;
                            child.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                        }
                    }
                }
                for command in window.pending.drain(..) {
                    child.send_viewport_cmd(command);
                }
                if window.fullscreen && !window.fullscreen_sent && !window.hidden {
                    // After the rectangle is in place: a full screen window
                    // fills the screen it is on, so the order decides which
                    // screen that is. A window carried to another scaling is
                    // still hidden on the frames of that move; asking it to
                    // go full screen then would be lost on an unseen window,
                    // and the flag would say it was done. Wait until it is
                    // shown, and then until the platform has accepted the new
                    // screen: asked on the first visible frame, the full screen
                    // is still measured against the display it left and hangs
                    // off the edge of the one it came to.
                    if window.settle_frames < FULLSCREEN_SETTLE_FRAMES {
                        window.settle_frames += 1;
                    } else {
                        child.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true));
                        window.fullscreen_sent = true;
                        // A restored window starts inactive, but this resize
                        // is a later activation of its own: winit's full
                        // screen `SetWindowPos` carries no `NOACTIVATE`. Ask
                        // for the wall a few frames later, after the resize
                        // and its focus events have landed. Only startup
                        // windows do this - an F11 the viewer pressed means
                        // to keep that window.
                        if window.arrives_inactive {
                            self.wall_to_front = Some(Instant::now());
                        }
                    }
                }
                if child.input(|input| input.viewport().focused.unwrap_or(false)) {
                    self.active_view = Some(window.id);
                }
                // The same door the wall uses. A press in the band the bars
                // last occupied, Back, a function key, and a key spent in the
                // menus ask for them; an ordinary key on the picture does not.
                // Reading this before `window_keys` matters: it consumes the
                // function keys it acts on. `window.bars` is last frame's
                // rectangle, which is exactly the band the viewer is reaching
                // for. See `XgViewApp::bars_requested`.
                let focused = child.memory(|memory| memory.focused());
                let on_picture = XgViewApp::on_picture_surface(
                    self.tile_bar.is_open(),
                    self.download_panel.is_open(),
                    focused,
                    self.strip_has_focus(child),
                    self.access_pin.is_open() || self.pin_setup.is_open(),
                );
                // The window is out of `self.windows` for the length of its
                // viewport, so `any_zoomed()` cannot see the zoom it owns: its
                // answer here would be "nothing magnified" and an Esc that
                // closed the strip would wake the bars as a Back. Its own
                // claim is the surface's answer, the one the wall reads from
                // the scheduler while it paints. Kept for the key gate too.
                let bars_up = self.window_bars_are_up(&window);
                let zoomed = window.zoom.is_some();
                let band_is_a_door = !zoomed || bars_up;
                if XgViewApp::bars_requested(
                    child,
                    window.bars,
                    focused,
                    on_picture,
                    self.back_is_a_door_on(zoomed),
                    band_is_a_door,
                ) {
                    window.idle_since = Instant::now();
                }
                // Where the platform says the window is. Full screen answers
                // with the screen, which is not the window's own size and place;
                // a maximized window answers with the screen's too, so its
                // normal rectangle is kept while it is maximized.
                if !window.fullscreen {
                    let platform_maximized = child.input(|input| {
                        window_is_maximized(input.viewport(), &self.screens, zoom)
                    });
                    if window.maximize_pending {
                        if platform_maximized {
                            window.maximize_pending = false;
                            window.maximize_sent = false;
                            window.maximized = true;
                        } else if !window.hidden {
                            if !window.maximize_sent {
                                window.maximize_sent = true;
                                window.maximize_deadline =
                                    Instant::now() + Duration::from_secs(3);
                                child.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
                            } else if Instant::now() >= window.maximize_deadline {
                                // The window manager would not maximize it;
                                // stop asking and save what the window really
                                // is.
                                window.maximize_pending = false;
                                window.maximize_sent = false;
                                window.maximized = false;
                            }
                        }
                    } else {
                        window.maximized = platform_maximized;
                    }
                }
                if !window.fullscreen && !window.maximized && self.caps.remembers_place() {
                    let (outer, inner) = child.input(|input| {
                        (input.viewport().outer_rect, input.viewport().inner_rect)
                    });
                    if let (Some(outer), Some(inner)) = (outer, inner) {
                        // The place comes from the window's outside, the size
                        // from its inside: the builder hands both back, and
                        // feeding an outer size into an inner one makes every
                        // frame's window bigger than the last by its decorations.
                        let rect = egui::Rect::from_min_size(outer.min, inner.size());
                        let desktop = to_desktop(rect, zoom);
                        if desktop.width >= MIN_SIZE.x && desktop.height >= MIN_SIZE.y {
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
                // A press in this viewport is a press in the application: the
                // tap that opens or takes down the magnified strip is read from
                // this context, not the wall's. `collect_events` tracks the
                // wall's own presses with its context; each viewport sees only
                // its own input, so tracking here fills in the one the wall
                // cannot see. Without it a mouse click on the picture or the
                // strip did nothing in a window even though the same click on
                // the wall worked.
                self.track_tap(Surface::window(child, window.id));
                // A modal owned here runs the same key pipeline as the wall:
                // its controls are in this viewport's navigation layer, so the
                // arrows have to reach `keys_of_the_layer` through `window_keys`
                // just as they do on the wall. Standing the whole pipeline down
                // used to leave every dialog with a ring that could not move.
                // A modal owned by another surface is turned away inside
                // `handle_keys_on`, and the wall-only panels too.
                // Except under the blank: the wall skips its own key pipeline
                // while blank, and this window must too. Otherwise a viewer
                // pressing keys to wake the wall would also turn the pages of
                // a window they cannot see behind the black.
                if !self.blackout_on {
                    self.window_keys(child, &mut window);
                }
                // Read where the wall reads it: after keys and restored focus
                // have had their say, before the widgets are drawn.
                let focus_before = child.memory(|memory| memory.focused());
                // The window's bar takes a strip above the picture, the way
                // the wall's does. Its visibility follows the wall's rule:
                // always there in a window, fading only where Clean View is
                // allowed to hide it (a full-screen window by default).
                let bars = self.window_bars_visible(&mut window);
                let bands_hidden = !bars;
                if bars {
                    let toolbar = egui::TopBottomPanel::top(egui::Id::new((
                        "xgview-window-toolbar",
                        window.id,
                    )))
                    .show(child, |ui| {
                        let borrowed = self.borrow_view(&mut window);
                        self.window_toolbar(ui, &mut window);
                        self.return_view(&mut window, borrowed);
                    });
                    // The same status row the wall draws, painted from the
                    // page this window is showing. Only the paint: the author
                    // link is a control of the wall alone, so it is neither
                    // registered with this window's ring nor given a click.
                    let status = egui::TopBottomPanel::bottom(egui::Id::new((
                        "xgview-window-status",
                        window.id,
                    )))
                    .show(child, |ui| {
                        let borrowed = self.borrow_view(&mut window);
                        self.paint_status_bar(ui);
                        self.return_view(&mut window, borrowed);
                    });
                    // Kept past the frames the bars are gone: the band they
                    // occupied is the pointer's way of asking them back, the
                    // same door the wall keeps in `chrome.bars`.
                    window.bars = Some((toolbar.response.rect, status.response.rect));
                }
                egui::CentralPanel::default()
                    .frame(egui::Frame::default().fill(theme::BACKGROUND))
                    .show(child, |ui| {
                        let borrowed = self.borrow_view(&mut window);
                        self.draw_grid(ui);
                        // A ring anchored by a switch of the recording strip
                        // goes on the control it names with *this* viewport's
                        // context: the control was drawn here. The wall's frame
                        // skips that placement while a window holds the zoom.
                        // A ring belongs to the surface drawing the strip.
                        // Another window painting its page must not clear the
                        // owner's anchor while it checks its own channel.
                        if self.zoom_owner == Some(window.id) {
                            self.place_the_anchored_ring(child);
                        }
                        // The layout picker belongs to the screen it was
                        // opened from: a viewer choosing a grid in a window
                        // should see the grid they are choosing. The camera
                        // form and the removal question follow the same rule,
                        // through the same owner check and the same painter
                        // the wall uses.
                        if self.layout_picker.is_open_on(SurfaceKind::Window(window.id)) {
                            self.draw_layout_picker(ui.ctx());
                        }
                        // The custom-grid pencil works here too. The editor
                        // carries this window as its owner, so it is painted
                        // on this screen and its answer is applied while the
                        // window's page is still lent to the scheduler.
                        if self.layout_editor.is_open_on(SurfaceKind::Window(window.id)) {
                            let (_, finished) = self.draw_layout_editor(ui.ctx());
                            self.finish_layout_editor(finished, SurfaceKind::Window(window.id));
                        }
                        self.draw_camera_modals_for(ui.ctx(), SurfaceKind::Window(window.id));
                        // The PIN prompt follows the surface that asked for a
                        // protected action. Painted here when it belongs here,
                        // left for the wall's frame when it does not.
                        if self.access_pin.is_open_on(SurfaceKind::Window(window.id)) {
                            self.access_pin_window(ui.ctx());
                        }
                        if self.pin_setup.is_open_on(SurfaceKind::Window(window.id)) {
                            self.pin_setup_window(ui.ctx());
                        }
                        // A form opened from here takes the ring on its first
                        // control in this viewport, the same way the wall's
                        // `end_frame` does for a form opened there.
                        self.hand_off_modals(child, SurfaceKind::Window(window.id));
                        // Close the frame while this window's page is still
                        // lent to the app. The greyed-control hand-off asks
                        // which row the strip shows, and that answer comes
                        // from the scheduler's zoom: outside the borrow it is
                        // the wall's - none while a window holds the picture -
                        // so a recording's row was read as the live row and a
                        // ring walking it was put back on a control of a row
                        // that was not on screen. Every other end-of-frame
                        // answer stays on this viewport's own context and
                        // navigation layer, as the wall's `end_frame` does.
                        if let Some(next) = self.nav.recover_focus(
                            child,
                            focus_before,
                            self.file_dialog_open(),
                            self.panel_anchor_on(SurfaceKind::Window(window.id)),
                        ) {
                            child.memory_mut(|memory| memory.request_focus(next));
                            self.reveal_next.insert(Some(window.id), next);
                        }
                        // Read after recovery, as the wall's `end_frame` does:
                        // the layer that owns the focus now is the one the
                        // bar's rules have to be answered against.
                        let focused = child.memory(|memory| memory.focused());
                        self.finish_bar_focus(
                            surface,
                            focused.is_some_and(|id| self.nav.owns_now(id)),
                            focus_before,
                        );
                        // The layer ends this frame against the controls just
                        // drawn on this viewport, before the bar's clock can
                        // let go of the seat - the same order the wall's
                        // `end_frame` keeps, so a focus being released still
                        // has the arrow filter it was drawn with.
                        self.nav.assert_scopes_defined();
                        self.nav.finish(child);
                        self.finish_bar_clock(surface);
                        // News from a press made here belongs here. The wall
                        // paints the toasts that came from its own frame or
                        // from background work addressed to it.
                        self.draw_toast(child, SurfaceKind::Window(window.id));
                        // Snapshot after every focus net, as the wall does.
                        // These four fields belong to the window while it is
                        // borrowed; `return_view` swaps them back with it.
                        let (owner, name, at_end) = XgViewApp::focus_outcome(
                            child.memory(|memory| memory.focused()),
                            &self.focus_names,
                        );
                        self.owner = owner;
                        self.focused_name = name;
                        self.focus_at_end = at_end;
                        self.return_view(&mut window, borrowed);
                    });
                // The pointer's door back to the bars, the same one the wall
                // puts up: the band they last occupied stays the pointer's
                // alone while they are gone, so a press there asks for them
                // instead of landing on the tile underneath. Beyond the
                // borrow, so the window's own bars and zoom are what is read.
                XgViewApp::paint_bar_bands(
                    child,
                    window.bars,
                    bands_hidden,
                    window.zoom.is_some(),
                );
                // The blank, last of all and over everything this window drew:
                // its toolbar, status row, grid, toasts and pointer bands. A
                // secondary viewport has its own context, so it needs its own
                // painter - the wall's layer belongs to the wall's window only.
                // Drawn rather than suspending the view, as on the wall: the
                // blank is the screen going away, and the scheduler has already
                // parked every channel that would have fed it.
                if self.blackout_on {
                    self.blackout.draw(child, self.time);
                }
            });
            if closed {
                self.relinquish_window_zoom(window.id);
                // The surface a drag started or targeted may be this window.
                // Letting it survive means the next release swaps against a
                // cell that no longer has a viewport.
                self.swap_drag = None;
                if self.active_view == Some(window.id) {
                    self.active_view = None;
                }
                // Its picker and camera forms have no screen left to be
                // drawn on. Asking `close` rather than just clearing a target
                // keeps the same rule for all three: a closed window forgets
                // its owner along with its payload.
                if self.layout_picker.is_open_on(SurfaceKind::Window(window.id)) {
                    self.layout_picker.close();
                }
                if self.layout_editor.is_open_on(SurfaceKind::Window(window.id)) {
                    self.layout_editor.close();
                }
                if self.camera_edit.is_open_on(SurfaceKind::Window(window.id)) {
                    self.camera_edit.close();
                }
                if self.remove_confirm.is_open_on(SurfaceKind::Window(window.id)) {
                    self.remove_confirm.close();
                }
                // The page keeps the window that was on it, even as the window
                // goes away, so opening that page again brings it back whole.
                // The coalesced write may not have landed yet, so remember it
                // here and flush before the seat is removed.
                if self.config.multi_window {
                    let group = self.config.active_index();
                    let state =
                        window.state(&self.screens, self.caps.remembers_place(), self.live_zoom());
                    if let Some(persisted) = self.windows_persisted.as_mut() {
                        persisted.set_page_window(group, window.wanted_page, state);
                    } else {
                        let mut file = WindowsFile::default();
                        file.set_page_window(group, window.wanted_page, state);
                        self.windows_persisted = Some(file);
                    }
                    self.flush_windows();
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
        // The window's geometry is kept in desktop points; a viewport builder
        // is read in egui points, which egui-winit multiplies by the live
        // interface scale. Converting the fixed sizes here keeps them the same
        // size on the desk whatever that scale is; positions and sizes that
        // came from a remembered geometry were already converted to egui
        // points by `to_egui`.
        let zoom = self.live_zoom();
        let mut builder = egui::ViewportBuilder::default()
            .with_title(monitor_i18n::tr_args(
                "window-title",
                &[("page", (window.page + 1).into())],
            ))
            .with_min_inner_size(MIN_SIZE / zoom)
            .with_inner_size(DEFAULT_SIZE / zoom)
            .with_maximized(window.maximized && !window.hidden);
        // A window on its way to a display of another scaling stays out of
        // sight until it is there: it is the wrong size in the wrong place on
        // the way, and nobody wants to watch that.
        if window.hidden {
            builder = builder.with_visible(false);
        }
        // A restored window does not pull the foreground off the wall: the
        // viewer comes back to the wall they left, and `active_view` stays
        // with it until they choose a window. Windows opened in this session
        // keep the platform's default and arrive active.
        if window.arrives_inactive {
            builder = builder.with_active(false);
        }
        // Made beside the wall, on the display whose scaling it can honour.
        if let Some(born) = window.born {
            return builder
                .with_position(born.min)
                .with_inner_size(born.size().max(MIN_SIZE / zoom));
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
                .with_inner_size(geometry.size().max(MIN_SIZE / zoom));
            return builder;
        }
        // Centred on the wall and stepped, so a window never opens exactly on
        // top of it - that is a window the viewer cannot find.
        if let Some(main) = self.main_rect {
            let step = 32.0 * (index as f32 + 1.0) / zoom;
            builder = builder.with_position(main.min + egui::vec2(step, step));
        }
        builder
    }

    /// Moves a window's page and cursor into the wall's own state.
    fn borrow_view(&mut self, window: &mut WallWindow) -> ViewState {
        // The four numbers travel through the same lend/park pair a PIN replay
        // uses, so a field added to one path cannot be forgotten in the other.
        let borrowed = self.lend_view(window.view_state());
        std::mem::swap(&mut self.slide, &mut window.slide);
        std::mem::swap(&mut self.nav, &mut window.nav);
        // The ring and the status line are answers to a focus as well. They
        // belong to the surface whose widgets were drawn, so they travel with
        // the navigation layer rather than staying with the wall's frame.
        std::mem::swap(&mut self.owner, &mut window.owner);
        std::mem::swap(&mut self.focus_at_end, &mut window.focus_at_end);
        std::mem::swap(&mut self.focused_name, &mut window.focused_name);
        std::mem::swap(&mut self.focus_names, &mut window.focus_names);
        self.window_view = Some(window.id);
        borrowed
    }

    /// Puts the wall's state back, keeping whatever the window changed.
    fn return_view(&mut self, window: &mut WallWindow, borrowed: ViewState) {
        window.set_view_state(self.park_view(borrowed, Some(window.id)));
        std::mem::swap(&mut self.slide, &mut window.slide);
        std::mem::swap(&mut self.nav, &mut window.nav);
        std::mem::swap(&mut self.owner, &mut window.owner);
        std::mem::swap(&mut self.focus_at_end, &mut window.focus_at_end);
        std::mem::swap(&mut self.focused_name, &mut window.focused_name);
        std::mem::swap(&mut self.focus_names, &mut window.focus_names);
        self.window_view = None;
    }

    /// The keys a window answers to itself.
    ///
    /// The window borrows the wall's scheduler, navigation layer and focus
    /// state for the length of its frame. Everything a key can mean - the
    /// recording strip, its waiting mark, the timeline, the confirm key, the
    /// layered Back - is then answered by the same pipeline the wall runs, on
    /// this window's own context. What used to live here was a shortened copy
    /// of that pipeline: each rule added to the wall had to be rediscovered
    /// here, which is why a strip that worked magnified stopped working the
    /// moment a recording opened.
    fn window_keys(&mut self, ctx: &egui::Context, window: &mut WallWindow) {
        // Borrowing swaps the wall's live state with this window's, so do it
        // only on a frame that actually has a key to answer. Most frames have
        // none, and swapping on those would clear the wall's zoom every frame.
        if !ctx.input(window_has_a_key_to_answer) {
            return;
        }
        let borrowed = self.borrow_view(window);
        self.handle_keys_on(Surface::window(ctx, window.id));
        // F11 in a window toggles that window rather than the wall. The shared
        // pipeline cannot reach it while it is out of `self.windows`, so it
        // leaves the request here.
        if self.fullscreen_toggle_window.take() == Some(window.id) {
            self.toggle_window_fullscreen(ctx, window);
        }
        self.return_view(window, borrowed);
    }

    /// The window's own bar: the same layout buttons and page stepper the
    /// wall's bar draws, plus the one control that belongs to this screen.
    ///
    /// A panel, not an overlay: like the wall's bar it claims its own strip,
    /// and the picture lives below it rather than under it.
    fn window_toolbar(&mut self, ui: &mut egui::Ui, window: &mut WallWindow) {
        egui::Frame::default()
            .fill(theme::PANEL)
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                                Self::scale_bar(ui);
                                self.nav.open("toolbar");
                                // Record each control with the rectangle it was
                                // drawn in and register afterwards in visual
                                // order. The right-hand group is laid out right
                                // to left, so registering as drawn would walk
                                // it backwards - the wall's bar sorts the same
                                // way. See `bars::toolbar`.
                                let mut items: Vec<(Id, Rect)> = Vec::new();
                                let current = self.scheduler.layout();
                                let layouts =
                                    Self::layout_buttons(ui, current, !self.scheduler.is_zoomed());
                                // The grids without a button of their own, behind
                                // the same control the wall's bar puts them behind.
                                let more = ui.selectable_label(
                                    (!current.is_standard() && !self.scheduler.is_zoomed())
                                        || self.layout_picker.is_open_on(SurfaceKind::Window(window.id)),
                                    current.toolbar_label(),
                                );
                                ui.separator();
                                // The touch screen has no Back key and no tile
                                // arrow to leave a magnified picture by, so the
                                // same way out the wall offers is drawn here.
                                let zoomed = self.scheduler.is_zoomed();
                                let back = if zoomed {
                                    let response = icons::button(
                                        ui,
                                        Icon::Grid,
                                        false,
                                        &monitor_i18n::tr("toolbar-back-grid-tip"),
                                    );
                                    items.push((response.id, response.rect));
                                    Some(response)
                                } else {
                                    None
                                };
                                let info = self.scheduler.page_info();
                                let bar_kind = SurfaceKind::Window(window.id);
                                let can_prev = zoomed && self.can_advance_on(bar_kind, false);
                                let can_next = zoomed && self.can_advance_on(bar_kind, true);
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
                                        self.toggle_window_fullscreen(ui.ctx(), window);
                                    }
                                    items.push((fullscreen.id, fullscreen.rect));
                                    // The same two-state lock as the wall's
                                    // bar, next to full screen.
                                    if let Some(lock) = self.paint_lock_button(ui) {
                                        items.push((lock.id, lock.rect));
                                        self.apply_lock_button(
                                            lock,
                                            SurfaceKind::Window(window.id),
                                        );
                                    }
                                });
                                self.name(&more, "toolbar-layout-more");
                                items.push((more.id, more.rect));
                                self.layout_picker_button(&more, Some(window.id));
                                if let Some(back) = back {
                                    self.name(&back, "toolbar-back-grid");
                                    if back.clicked() {
                                        self.zoom_out();
                                    }
                                }
                                for (response, layout) in layouts {
                                    self.name(&response, layout_hint(layout));
                                    items.push((response.id, response.rect));
                                    if response.clicked() {
                                        self.set_layout(layout);
                                    }
                                }
                                if can_prev {
                                    self.name(&previous, "toolbar-prev-page");
                                    items.push((previous.id, previous.rect));
                                }
                                if previous.clicked() {
                                    self.step_zoom_on(Surface::window(ui.ctx(), window.id), false);
                                }
                                if can_next {
                                    self.name(&next, "toolbar-next-page");
                                    items.push((next.id, next.rect));
                                }
                                if next.clicked() {
                                    self.step_zoom_on(Surface::window(ui.ctx(), window.id), true);
                                }
                                self.nav.register_row(&mut items);
                                self.nav.close();
                });
            });
    }

    /// Whether this window's bar is up this frame.
    ///
    /// The wall's rule, not a separate clock: a window is not full screen in
    /// the TV sense, so its bar stays while it has a frame around it, and only
    /// fades once it is full screen and Clean View is allowed to hide it. An
    /// open picker keeps its own trigger on screen.
    fn window_bars_visible(&mut self, window: &mut WallWindow) -> bool {
        let up = self.window_bars_are_up(window);
        if window.bars_hidden_now {
            // The press that asked for full screen is itself input, so the idle
            // clock starts fresh here. Spend the flag by pushing that clock
            // past its limit: the bar goes on this frame, not after the delay,
            // and comes back only when the viewer does something new.
            window.bars_hidden_now = false;
            window.idle_since = Instant::now()
                .checked_sub(self.chrome_idle())
                .unwrap_or_else(Instant::now);
        }
        up
    }

    /// The visibility answer without spending `bars_hidden_now`. The input
    /// gate needs to know whether the bars are up *as this frame began* before
    /// the panels are laid out; consuming the flag there would hide the bars a
    /// second time when they are actually drawn. Separating the question from
    /// the taking keeps the two frames in step, the way the wall's
    /// `chrome.visible` is read where it changes.
    pub(super) fn window_bars_are_up(&self, window: &WallWindow) -> bool {
        if self.layout_picker.is_open_on(SurfaceKind::Window(window.id))
            || self.layout_editor.is_open_on(SurfaceKind::Window(window.id))
        {
            return true;
        }
        let may_hide = Self::mode_may_hide(
            window.fullscreen,
            self.config.clean_view_fullscreen,
            self.config.clean_view_windowed,
        );
        if !may_hide {
            return true;
        }
        if window.bars_hidden_now {
            // The wall draws its bars once before taking them away when it
            // enters full screen: the band they leave behind is where a
            // pointer asks for them back, and without a measurement there is
            // no band at all. A window restored full screen, or one that just
            // took F11, used to spend the flag here without ever laying the
            // bars out - `window.bars` stayed `None` for the whole session and
            // a press along the top or bottom edge landed on the tile. Draw
            // them this frame, then hide them on the next one.
            return window.bars.is_none();
        }
        window.idle_since.elapsed() < self.chrome_idle()
    }

    /// Whether entering full screen should take the window's bar away at once.
    /// The wall asks the same question of its own bars; a configured idle of
    /// zero means they never hide.
    pub(super) fn window_hides_on_fullscreen(&self) -> bool {
        self.config.clean_view_fullscreen
            && self.config.chrome_idle_secs.is_finite()
            && self.config.chrome_idle_secs > 0.0
    }

    /// Flip a window's full screen, from F11 or from the bar's button.
    ///
    /// The two routes used to carry the same six lines, which is how they
    /// drifted - one would hide the bar and the other forget to. There is one
    /// answer: the flag the platform is told, the bar's first frame, and the
    /// sidecar the state is kept in all change together here.
    fn toggle_window_fullscreen(&mut self, ctx: &egui::Context, window: &mut WallWindow) {
        window.fullscreen = !window.fullscreen;
        window.fullscreen_sent = true;
        // Only entering full screen is a request for the picture alone.
        // Leaving it is an explicit call for the controls - the wall's
        // `set_fullscreen` brings its bars straight back on that press - so
        // setting this on the way out kept the window's bars away until a
        // fresh input, where the wall answered at once.
        window.bars_hidden_now = window.fullscreen && self.window_hides_on_fullscreen();
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(window.fullscreen));
        // Full screen is a state of this window, kept in its sidecar row:
        // leaving it on should come back full screen next time.
        self.mark_dirty();
    }
}

#[cfg(test)]
mod window_bar_tests {
    use super::*;

    /// Window geometry is stored in desktop points and converted to egui
    /// points only at the boundaries that hand it to egui-winit, which applies
    /// the live interface scale itself.
    #[test]
    fn geometry_converts_between_desktop_and_egui_points_by_the_interface_scale() {
        let desktop = WindowRect { x: 100.0, y: 80.0, width: 1600.0, height: 900.0 };
        let ui = to_egui(desktop, 1.25);
        assert_eq!((ui.min.x, ui.min.y), (80.0, 64.0));
        assert_eq!((ui.width(), ui.height()), (1280.0, 720.0));
        assert_eq!(to_desktop(ui, 1.25), desktop);
        // A bad zoom falls back to 1.0 instead of producing non-finite geometry.
        assert_eq!(
            to_desktop(ui, 0.0),
            WindowRect { x: 80.0, y: 64.0, width: 1280.0, height: 720.0 }
        );
        assert_eq!(to_egui(desktop, f32::NAN), to_egui(desktop, 1.0));
    }

    /// macOS reports the maximized flag only once at window creation, so the
    /// window memory reads the frame instead: a zoomed window fills its
    /// display's work area exactly, and an ordinary one does not.
    #[test]
    fn a_maximized_macos_window_fills_the_work_area() {
        use monitor_core::workspace::WindowRect;
        let screen = Screen {
            work: WindowRect { x: 0.0, y: 50.0, width: 2560.0, height: 1416.0 },
            name: Some("Display 1".into()),
            id: Some("cguuid:test".into()),
            primary: true,
            scale: 2.0,
        };
        // In desktop points the work area is 0,25 1280x708.
        let filled = egui::Rect::from_min_size(egui::pos2(0.0, 25.0), egui::vec2(1280.0, 708.0));
        assert!(fills_work_area(Some(filled), std::slice::from_ref(&screen), 1.0));
        // The same frame at 125% interface zoom is in smaller egui points.
        let zoomed = egui::Rect::from_min_size(
            egui::pos2(0.0, 20.0),
            egui::vec2(1024.0, 566.4),
        );
        assert!(fills_work_area(Some(zoomed), std::slice::from_ref(&screen), 1.25));
        let normal = egui::Rect::from_min_size(egui::pos2(100.0, 100.0), egui::vec2(800.0, 500.0));
        assert!(!fills_work_area(Some(normal), std::slice::from_ref(&screen), 1.0));
        assert!(!fills_work_area(None, &[screen], 1.0));
    }

    fn key_event(key: egui::Key, pressed: bool, repeat: bool) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat,
            modifiers: egui::Modifiers::NONE,
        }
    }

    /// The window used to wake its bars on *any* key press or click, while the
    /// wall asked precisely - a band press, Back, a function key. Both now go
    /// through `bars_requested`, and both put up the same pointer door.
    /// Locked on source so a second, local rule cannot creep back in.
    #[test]
    fn a_window_asks_for_its_bars_the_way_the_wall_does() {
        let source = include_str!("screens.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        assert!(
            !source.contains("window_input_wakes_bars"),
            "no local 'any click wakes it' rule may come back"
        );
        let requested = source
            .find("XgViewApp::bars_requested(")
            .expect("the window asks through the shared judge");
        let before = &source[requested.saturating_sub(1000)..requested];
        assert!(before.contains("window.zoom.is_some()"), "the window's own claim, not a wall lookup");
        assert!(
            before.contains("self.access_pin.is_open() || self.pin_setup.is_open()"),
            "a PIN prompt owns the keys here too, and must not wake the bars"
        );
        let call = &source[requested..(requested + 400).min(source.len())];
        assert!(call.contains("window.bars"), "with its own band, not a bare click");
        assert!(call.contains("back_is_a_door_on(zoomed)"), "Back is judged on this surface");
        assert!(!call.contains("self.back_is_a_door()"), "no wall-shaped Back question");
        assert!(call.contains("band_is_a_door"), "a press in the band is the door");
        // The invisible strip the pointer presses is shared, not drawn again.
        let bands = source
            .find("XgViewApp::paint_bar_bands(")
            .expect("the window puts up the same pointer door as the wall");
        assert!(requested < bands, "the judge runs before the frame is drawn");
        let input = include_str!("input.rs");
        let hand_off = input.find("fn hand_off_on").expect("the shared hand-off");
        let branch = &input[hand_off..(hand_off + 1200).min(input.len())];
        // The navigation layer is the gate: its scope is empty whenever its
        // bar was not drawn, so no idle snapshot is needed - and an idle
        // snapshot taken before the keys would block a bar the viewer just
        // asked back. Only the pending F11 needs a say here.
        assert!(
            branch.contains("self.fullscreen_toggle_window == Some(id)"),
            "only an F11 in this very press withholds the hand-off"
        );
        assert!(
            branch.contains("self.nav.first_in_scope(Self::bar_scope(bar))"),
            "every other frame asks the navigation layer"
        );
        assert!(
            !branch.contains("self.windows.iter()"),
            "the window is out of the list while its keys are answered"
        );
        // A window restored full screen has never drawn its bars, so a band
        // pressed along the edge would have no rectangle to hit. The wall
        // measures once before hiding; the window must do the same.
        let up = source.find("pub(super) fn window_bars_are_up").unwrap();
        let up = &source[up..(up + 1600).min(source.len())];
        assert!(
            up.contains("return window.bars.is_none();"),
            "the first hidden frame still draws the bars once to measure them"
        );
        assert!(
            !up.contains("swap_drag"),
            "a swap must not hold the bars up: its hint travels with the thumbnail"
        );
        let toggle = source.find("fn toggle_window_fullscreen").unwrap();
        let toggle = &source[toggle..(toggle + 800).min(source.len())];
        assert!(
            toggle.contains("window.fullscreen && self.window_hides_on_fullscreen()"),
            "leaving full screen brings the bars back as it does on the wall"
        );
    }

    #[test]
    fn every_key_the_window_answers_passes_the_gate() {
        // A key left out of the gate never reaches `parse_keys`, so the panel
        // it should open never opens. F1 and F2 open panels on the wall even
        // when the press came from this window; forgetting them here made the
        // keys work on the wall alone.
        for key in [
            egui::Key::ArrowLeft,
            egui::Key::ArrowRight,
            egui::Key::ArrowUp,
            egui::Key::ArrowDown,
            egui::Key::Enter,
            egui::Key::Space,
            egui::Key::Escape,
            egui::Key::Backspace,
            egui::Key::BrowserBack,
            egui::Key::F1,
            egui::Key::F2,
            egui::Key::F11,
        ] {
            let mut input = egui::InputState::default();
            input.events.push(key_event(key, true, false));
            assert!(
                window_has_a_key_to_answer(&input),
                "{key:?} must pass the window's key gate"
            );
        }

        // A key nobody answers does not borrow the wall's state either.
        let mut input = egui::InputState::default();
        input.events.push(key_event(egui::Key::A, true, false));
        assert!(!window_has_a_key_to_answer(&input));
    }

    #[test]
    fn confirm_on_the_grid_magnifies_the_window() {
        // Magnifying used to be a wall-only key, then a second copy was added
        // to the window's grid branch. The two routes are now one: the window
        // borrows its view and runs the shared pipeline, whose grid branch owns
        // Confirm for every surface.
        let source = include_str!("screens.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let from = source.find("fn window_keys(").unwrap();
        let to = source[from..].find("fn window_toolbar(").map(|at| from + at).unwrap();
        let body = &source[from..to];
        assert!(
            body.contains("self.handle_keys_on(Surface::window("),
            "a window must run the same key pipeline as the wall"
        );
        assert!(
            body.contains("self.borrow_view(window)") && body.contains("self.return_view(window, borrowed)"),
            "and its own page must be borrowed for the whole pipeline"
        );
        let input = include_str!("input.rs");
        let grid = input.find("fn keys_of_the_grid(").unwrap();
        let grid = &input[grid..(grid + 1400).min(input.len())];
        assert!(
            grid.contains("if keys.enter") && grid.contains("self.magnify_command()"),
            "Confirm on the grid belongs to the shared pipeline"
        );
    }

    /// A dialog painted in a window registers its controls in that window's
    /// navigation layer. A scope the layer has no definition for cannot be
    /// walked, so every form a window paints needs the same declaration the
    /// wall gives it - from one shared source. The custom-grid editor was
    /// drawn in a window without its scopes being declared there: its focus
    /// landed on the hint, but each arrow died in `nav.step` because it could
    /// find no definition for `layout-editor-entry`.
    #[test]
    fn a_window_walks_the_dialogs_it_paints() {
        let source = include_str!("screens.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        assert!(
            source.contains("nav: Nav::new(&super::surface_scopes())"),
            "a window builds its navigation table from the one shared list"
        );
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        let body = app.find("pub(super) fn surface_scopes()").unwrap();
        let body = &app[body..(body + 2400).min(app.len())];
        // Every scope a surface can open must be in the shared list, not just
        // the ones a window is likely to reach. The combined-info dialog was
        // registered by its picker and declared nowhere at all; the frame-end
        // check now names such a miss the moment the dialog opens.
        for (name, entry) in [
            ("dialog_scopes", "\"edit-body\""),
            ("layout_editor_scopes", "\"layout-editor-entry\""),
            ("surface_scopes", "\"combined-info-picker\""),
        ] {
            if name == "surface_scopes" {
                assert!(
                    body.contains(entry),
                    "the list declares every scope a dialog registers"
                );
                continue;
            }
            assert!(
                body.contains(&format!("scopes.extend({name}())")),
                "the shared list carries the {name} scopes a surface can open"
            );
            let defs = app.find(&format!("fn {name}(")).unwrap();
            let defs = &app[defs..(defs + 1800).min(app.len())];
            assert!(
                defs.contains(entry),
                "{name} declares the scope its first control registers in"
            );
        }
        let wall = app.find("nav: Nav::new(&scopes)").unwrap();
        assert!(
            app[..wall].rfind("let scopes = surface_scopes();").is_some(),
            "the wall builds from the same single declaration"
        );
    }

    #[test]
    fn a_window_bars_seat_keeps_the_arrows_from_the_grid() {
        // The strip's seat is not a navigation member. Its first arrow has to
        // be spent walking onto the bar before either the grid or the magnified
        // branch can read it. With both surfaces on one pipeline the rule is
        // written once, and the bar's controls share one scope.
        let input = include_str!("input.rs");
        assert!(
            input.contains("is_some_and(tilebar::owns)"),
            "the shared pipeline must know when the bar owns the focus"
        );
        assert_eq!(
            input.matches("tilebar::first_arrow_target(").count(),
            1,
            "the first arrow has one answer, not a copy for each surface"
        );
        let app = include_str!("mod.rs");
        let scopes = app.find("fn wall_scopes(").unwrap();
        let scopes = &app[scopes..(scopes + 1100).min(app.len())];
        assert!(
            scopes.contains("(\"tile-bar-row\", ScopeDef::new(Axis::Row).wrap())"),
            "the shared scopes include the bar's turning row"
        );
    }

    #[test]
    fn a_restored_window_arrives_without_taking_the_foreground() {
        let source = include_str!("screens.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        // The flag is off for a window opened in this session and on only for
        // one read back from the file - one owner, not a per-call-site choice.
        let fresh = source.find("fn new(id: u64, page: usize)").unwrap();
        let fresh = &source[fresh..(fresh + 2000).min(source.len())];
        assert!(
            fresh.contains("arrives_inactive: false"),
            "a window the viewer opens still arrives active"
        );
        let restored = source.find("fn restore(").unwrap();
        let restored = &source[restored..(restored + 700).min(source.len())];
        assert!(
            !restored.contains("arrives_inactive"),
            "a remembered geometry alone does not decide the foreground"
        );
        // `open_window` reaches `restore` too, so the flag is set by the one
        // caller that means "the startup batch", never by the constructor.
        assert_eq!(
            source.matches("arrives_inactive = true").count(),
            1,
            "one place asks a batch of restored windows to stand down"
        );
        let batch = source.find("arrives_inactive = true").unwrap();
        let batch = &source[batch.saturating_sub(520)..(batch + 120).min(source.len())];
        assert!(
            batch.contains("WallWindow::restore(id, page, state")
                && batch.contains("Only the windows restored as a batch at startup"),
            "that place is the startup restore loop, not a remembered geometry"
        );
        // And the builder is the only place that turns the flag into a
        // platform request: the wall stays in front because no viewport is
        // created active behind its back.
        let builder = source.find("fn window_builder(").unwrap();
        let builder = &source[builder..(builder + 2400).min(source.len())];
        assert!(
            builder.contains("if window.arrives_inactive")
                && builder.contains("builder.with_active(false)"),
            "the no-activate request is made at creation, not by a later focus"
        );
    }

    #[test]
    fn a_blank_covers_every_window_and_any_window_can_lift_it() {
        let source = include_str!("screens.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let at = source.find("ctx.show_viewport_immediate").unwrap();
        let callback = &source[at..];

        // The blank is one shared state, but `begin_frame` reads only the
        // wall's context. Each viewport must feed its own input to the same
        // state machine, then consume it so the waking tap is not also a
        // press on a control hidden behind the black.
        let wake = callback.find("self.blackout.notice_input(child, self.time)").unwrap();
        let consume = callback.find("child.input_mut(|input| input.events.clear())").unwrap();
        assert!(wake < consume, "read the waking input before consuming it");

        // And keys behind the black stay silent, as they do on the wall.
        assert!(
            callback.contains("if !self.blackout_on") && callback.contains("self.window_keys(child"),
            "a blank window does not run the key pipeline"
        );

        // The painter is last, over this window's own toolbar, grid, toasts
        // and pointer bands - its own context, not the wall's layer.
        let paint = callback.rfind("self.blackout.draw(child, self.time)").unwrap();
        let bands = callback.find("XgViewApp::paint_bar_bands(").unwrap();
        assert!(paint > bands, "the blank is painted over the pointer bands");
        assert_eq!(
            callback.matches("self.blackout.draw(child, self.time)").count(),
            1,
            "one painter, on this viewport's own layer"
        );

        // Clearing the event queue is not enough: egui derives a click from
        // its own pointer events, so a tile behind the black would still answer
        // the very tap that woke the wall. The drawing side drops `interactive`
        // on the blanks, and the gesture tracker refuses to start a swap.
        let wall = include_str!("wall.rs");
        let wall = &wall[..wall.find("#[cfg(test)]").unwrap_or(wall.len())];
        let active = wall.find("let mut actions = self.paint_view(").unwrap();
        let active = &wall[active..(active + 320).min(wall.len())];
        assert!(
            active.contains("!self.blackout_on"),
            "a blanked wall paints its tiles without click or drag sense"
        );
        let input = include_str!("input.rs");
        let input = &input[..input.find("#[cfg(test)]").unwrap_or(input.len())];
        let tracker = input.find("pub(super) fn track_swap_drag").unwrap();
        let guard = &input[tracker..(tracker + 1600).min(input.len())];
        assert!(
            guard.contains("if self.blackout_on || self.any_zoomed() || wall_covered"),
            "a blanked screen cannot start a swap under the black"
        );
    }
}
