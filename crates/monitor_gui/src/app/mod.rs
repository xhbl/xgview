//! Application state and the egui render loop.
//!
//! The UI thread never touches a socket or a decoder: it drains the channel
//! event queues (oneshot per frame), recomputes the decoding schedule and paints
//! the grid. Everything else happens on the tokio runtime.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::path::Path;
use std::time::{Duration, Instant};

use crossbeam_channel::{unbounded, Receiver, Sender};
use egui::{Align, Align2, CornerRadius, FontId, Id, Key, Layout, Modifiers, Rect, RichText, Sense, StrokeKind, vec2};
use tokio::runtime::Handle;

use monitor_core::autostart::{self, AutostartStatus};
use monitor_core::power::{self, PowerStatus};
use monitor_core::reboot;
use monitor_core::config::{AppConfig, LayoutScope, Orientation, UI_ZOOM_MAX, UI_ZOOM_MIN};
use monitor_core::discovery::onvif::{OnvifClient, OnvifCredentials};
use monitor_core::layout::{GridLayout, NavigateOutcome};
use monitor_core::model::{
    infer_sub_stream, CameraOrigin, ConnectionState, OsdItem, StreamKind, TileAspect,
};
use monitor_core::pipeline::{CallFailure, ChannelManager, Diagnostic, StreamEvent, StreamStats};
use monitor_core::scheduler::{Scheduler, ViewDemand};
use monitor_core::workspace::{self, Caps, Screen};
use monitor_core::talk::{TalkRoute, ToneFailure};
use monitor_core::{CameraSource, Direction};

use crate::dialogs::{self, BackgroundEvent, CameraDraft, DiscoveryUi, Tab, modal_width};
use self::file_picker::FilePicker;
use crate::fonts;
use crate::grid::{self, PictureZoom, Tile, TileActions};
use crate::icons::{self, Icon};
use crate::controls;
use crate::nav::{Axis, Dir, Exit, Kind, Nav, ScopeDef};
use crate::theme;
use crate::tilebar;
use crate::video::{VideoRenderer, VideoSurface};
use self::input::{BarPress, FocusOp, Surface, SurfaceKind, SwapDrag};
use crate::window::{self, OnTop};
use crate::RunOptions;

/// Debounce applied before writing the config file.
const SAVE_DEBOUNCE: Duration = Duration::from_millis(300);

/// How long the wall stays off the top after a link is opened, so that the
/// window the browser or the mail client opens comes up in front of it.
///
/// A clock rather than an event: nothing tells us when another program's window
/// appears, and while the viewer is reading that page they are not looking at
/// the wall anyway.
const LINK_TAKEOVER: Duration = Duration::from_secs(5);

/// Repaint interval while at least one channel is showing video.
///
/// 25 Hz, which is what the sub-streams of a wall are coded at: repainting
/// faster only drew the same picture again. It is the cheapest of the costs
/// `priv/docs/grid-cpu-cost.md` counts - a sixth of the whole frame's
/// tessellation and composition, for a number.
const LIVE_REPAINT: Duration = Duration::from_millis(40);

/// How often the wall asks Frigate whether each camera is recording.
///
/// A recording segment is written about every ten seconds and is only visible
/// once written, so the square beside the live dot is a short-lag answer.
/// Thirty seconds keeps a dozen cameras at well under one request a second
/// between them and buys an answer that is never more than a segment old.
const RECORDING_POLL: Duration = Duration::from_secs(30);

/// How long to wait before trying an ONVIF camera whose wall clock has never
/// been read. Start-up is the case that matters: the device may still be coming
/// up on the first poll, and ten seconds is soon enough to catch it without
/// turning the wall into a stream of SOAP requests. Once every camera has
/// answered, `camera_clock::REFRESH` takes over.
const CAMERA_CLOCK_RETRY: Duration = Duration::from_secs(10);

/// The most pictures a view may show and still be painted on the stream's
/// clock rather than on [`LIVE_REPAINT`].
///
/// A repaint costs the same whatever the grid holds - the work is the
/// composition of the tiles and the present, not the pictures, which the store
/// hands over once each however often it is asked. So past a few tiles most of
/// the repaints a waker asks for draw exactly what the last one drew, and the
/// timer is both cheaper and sufficient: twenty-five a second covers the fifteen
/// to twenty-five these cameras send.
///
/// Measured on the N5095 box with ten cameras, four cores: 78% of the process
/// with the waker off, 113% with it on, and the pictures arriving twenty times a
/// second the whole time. Four is where a tile is still large enough for the
/// twenty-five hertz timer to be the thing the eye sees missing.
///
/// Ten was tried, on the arithmetic that a fifteen a second sub-stream is
/// sixty-seven milliseconds a picture and forty is not a divisor of sixty-seven,
/// so each picture stayed up fifty milliseconds and then seventy-five. Painted on
/// the stream's clock every picture did stay up sixty-six - and on the wall it
/// looked like what it replaced. A small tile with large steps between pictures
/// hides an unevenness that a magnified one shows; the magnified view keeps the
/// waker, and the wall went back to its timer, a third of a core the lighter for
/// it.
const FRAME_PACED_TILES: usize = 4;

/// Width the toolbar is laid out for at its full size.
///
/// A television and the desktop window are at least this wide; a phone in
/// landscape is narrower, and the row has to stay one row - a second one would
/// push the grid down, and the grid is what the viewer is for. Below this the
/// bar's text is scaled down until it fits.
const TOOLBAR_REFERENCE_WIDTH: f32 = 960.0;

/// Smallest the toolbar is allowed to shrink to, as a fraction of its text size.
const TOOLBAR_MIN_SCALE: f32 = 0.6;

/// How long the question the wall asks on the first Back stands.
///
/// Back sits beside the arrows a remote is steered with, and a program that
/// left on one unmeant press cannot be brought back by the press that made the
/// mistake. The first press therefore asks, and only a second one inside this
/// window leaves. It also bounds how long the question is drawn for.
const EXIT_WINDOW: Duration = Duration::from_secs(2);

/// How long the focus ring stands after the last input.
///
/// Its own clock, and deliberately not the bars': those fade after
/// `chrome_idle_secs`, which is a setting the viewer chooses, and the ring is a
/// cursor rather than a part of them - it stands on the wall while the viewer is
/// using it and no longer. The two meet at the two ends of the bars' life and
/// nowhere else: they arm the ring as they appear and take it with them as they
/// go, and a wall driven with the bars away keeps the ring it is aimed with. See
/// [`XgViewApp::ring_follows_bars`].
const RING_IDLE: Duration = Duration::from_secs(8);

/// Whether a focus the navigation layer does not own is still the magnified
/// viewport's own, and must be left where the viewer put it.
///
/// The seat and a recording's strip both draw a widget and both keep their
/// arrows, but neither is a member of that layer. Surrendering the seat at the
/// end of every frame rebuilt it with a default event filter, so the lock
/// `tilebar::draw` puts on it never survived to the next frame's `begin_pass`;
/// egui then walked the focus off in whichever direction the arrow pointed.
/// egui reads the *raw* events at the start of a frame, so consuming a key
/// later cannot stop that walk - only the filter can.
fn viewport_keeps_focus(
    focused: Id,
    open: bool,
    timeline_shown: bool,
    timeline_id: Option<Id>,
) -> bool {
    // Only while the bar is up. Once it is hidden the seat's widget is not
    // drawn, and keeping a focus on an id that no widget owns leaves the wall
    // without its keys for the frames it takes egui to notice.
    open
        && (focused == tilebar::seat()
            || (timeline_shown && timeline_id.is_some() && Some(focused) == timeline_id))
}

/// How long a pointer press may last and still be a tap, in seconds.
///
/// A finger rests on the glass while the viewer reads the picture, and a press
/// that lingers is not a press on anything: the magnified viewport's bar is put
/// away by a tap, not by every press that happens to end over the picture.
const TAP_SECS: f64 = 0.3;

/// How far a pointer press may slide and still be a tap, in points.
///
/// Tighter than egui's own click distance (6 points): a grip that slid while it
/// pressed is a gesture in the making - the viewer reaching for a pan - and the
/// picture treats it as one, so it must not also press the bar away.
const TAP_POINTS: f32 = 4.0;

/// Width of the settings side panel, and the narrowest it may be dragged to.
///
/// A phone in landscape is barely wider than the panel at its default, which is
/// why it is a side panel and not a window: it can be dragged narrow, and on a
/// narrow screen the viewer mostly has it closed.
const SETTINGS_WIDTH: f32 = 360.0;
const SETTINGS_MIN_WIDTH: f32 = 300.0;

/// The project's page on GitHub, shown in the About tab.
const REPOSITORY_URL: &str = "https://github.com/xhbl/xgview";

/// How far a direction press scrolls the settings body when it has nowhere left
/// to move the focus, as a fraction of the window's height.
///
/// The body is scrolled by moving the focus onto a control (see [`crate::nav`]),
/// which leaves whatever follows the last control out of a remote's reach: the
/// adb line, the table of keys. The press that walks off the end of the body
/// moves the body instead, by a little less than a screenful so the viewer keeps
/// the context of what has just left. See `body_scroll`.
const REMOTE_SCROLL_FRACTION: f32 = 0.6;

/// Side of the edit / remove buttons of a camera row, in points.
///
/// Smaller than a toolbar button: a row is read as a line of text, and a
/// control the size of the bar's would dwarf the name it sits beside.
const ROW_ICON: f32 = 24.0;

/// Auto-hide state of the top and bottom bars.
///
/// A wall left running is nothing but pictures, so in full screen the bars get
/// out of the way on their own. They come back on the first sign of a viewer,
/// and the settings panel and the device window hold them on screen: hiding
/// the bar of a panel that was just opened would strand the panel.
#[derive(Debug, Clone, Copy)]
struct Chrome {
    visible: bool,
    /// When input was last seen, which is what the fade is timed from.
    last_input: Instant,
    /// Set by a request for the picture and nothing else (entering full screen),
    /// and consumed by the next `chrome_visible` call, which takes the bars away
    /// at once. The click that asks for full screen is itself input, so without
    /// this it would be read as a request to see the bars.
    hide_now: bool,
    /// Whether the viewer asked for the bars this frame. Read before the keys
    /// are handed out, because the application takes the ones it acts on out of
    /// the queue. See [`XgViewApp::viewer_active`] for what counts as asking.
    input_seen: bool,
    /// Where the two bars were the last time they were drawn.
    ///
    /// Kept while they are hidden, because that is when it is needed: a press
    /// in the band a bar sits in is the pointer's way of asking for it back,
    /// and while the bars are gone the wall covers that band - so the last
    /// rectangle they were drawn in is the only description of where it is.
    /// `None` until they have been drawn once.
    bars: Option<(Rect, Rect)>,
}

/// The bar an arrow walked off the wall for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bar {
    Toolbar,
    Status,
}

/// The panels and prompts that take the screen away from the wall.
///
/// Every guard that asks "is something up" used to carry its own copy of this
/// list, and each copy answered a slightly different question. The list lives
/// here once; a guard names the ones it cares about and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelKind {
    Discovery,
    FilePicker,
    FileJob,
    LayoutPicker,
    LayoutEditor,
    PortraitPicker,
    CombinedInfo,
    Passphrase,
    CameraEdit,
    RemoveConfirm,
    SystemConfirm,
    DownloadPanel,
    /// The PIN prompt, painted on the surface that asked for a protected
    /// action. A secondary window can ask for one too, so this is not wall-only.
    AccessPin,
}

/// The picture of one channel currently on the GPU, with the frame it came from.
pub struct ChannelTexture {
    /// Sequence number of the frame currently uploaded.
    sequence: u64,
    /// The moment that frame is of, when it came from a recording.
    at: Option<f64>,
    surface: VideoSurface,
}

/// Runtime information of one channel, fed by the pipeline events.
#[derive(Debug, Clone)]
pub struct ChannelUi {
    pub state: ConnectionState,
    pub detail: Option<Diagnostic>,
    /// Stream currently decoded.
    pub stream: Option<StreamKind>,
    pub codec: Option<String>,
    /// True while this channel's picture is decoded on the GPU.
    pub hardware: bool,
    /// True once the stream has proved to carry an audio track this build can
    /// decode. The magnified bar's sound switch is offered on it.
    pub audio: bool,
    /// Whether the stream has said anything about its audio yet.
    ///
    /// `audio` above is the answer, and before it arrives it is false - but
    /// false means "not proved", not "there is none". The two are told apart
    /// here, because the bar's sound switch is a place in the row and a place
    /// that is taken and given back moves every control after it: a switch that
    /// appeared once the stream had spoken and vanished while it had not would
    /// have the whole row jumping under the remote's ring.
    pub audio_known: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// The size the **Main** stream last reported, kept after the channel goes
    /// back to Sub. A session names its size in its first sample, before any
    /// picture, so while Main is opening the wall can already put the Sub
    /// frame it is holding into Main's box. `width`/`height` above describe
    /// whichever stream is arriving now and revert to 640x480 in the grid;
    /// this one does not.
    pub main_size: Option<(u32, u32)>,
    pub fps: f32,
    pub bitrate_kbps: f32,
    pub total_frames: u64,
    /// Whether this camera is being recorded, from the periodic Frigate read.
    ///
    /// `None` means the camera has no Frigate origin and no square is drawn;
    /// `Some(true)` is a red square, `Some(false)` a grey one. Carried on the
    /// channel so the OSD, which is drawn from `ChannelUi`, needs no separate
    /// map lookup in the grid.
    pub recording: Option<bool>,
    /// Stream decoded before the current switch. While it is set the viewport
    /// keeps the last frame of that stream instead of showing a black frame.
    pub switching_from: Option<StreamKind>,
    /// Which sample of the pipeline's statistics was applied last. The numbers
    /// are read from a store rather than delivered, so this is what keeps a
    /// repaint from applying the same one again.
    stats_sequence: u64,
}

impl Default for ChannelUi {
    fn default() -> Self {
        Self {
            state: ConnectionState::Idle,
            detail: None,
            stream: None,
            codec: None,
            hardware: false,
            audio: false,
            audio_known: false,
            width: None,
            height: None,
            main_size: None,
            fps: 0.0,
            bitrate_kbps: 0.0,
            total_frames: 0,
            recording: None,
            switching_from: None,
            stats_sequence: 0,
        }
    }
}

impl ChannelUi {
    /// Forgets the session that was just let go of, so that the tile does not
    /// call an old picture live or show the old codec and resolution while it
    /// says "Connecting" again. What the camera is known to carry stays: its
    /// audio capability and its recording mark belong to the camera, not to
    /// the session that ended.
    fn park(&mut self) {
        if self.state != ConnectionState::Idle {
            self.state = ConnectionState::Suspended;
        }
        self.detail = None;
        self.switching_from = None;
        self.codec = None;
        self.hardware = false;
        self.width = None;
        self.height = None;
        self.main_size = None;
        self.fps = 0.0;
        self.bitrate_kbps = 0.0;
        self.total_frames = 0;
    }

    fn apply(&mut self, event: StreamEvent) {
        match event {
            StreamEvent::State { state, detail, .. } => {
                self.state = state;
                self.detail = detail;
                if matches!(
                    state,
                    ConnectionState::Reconnecting | ConnectionState::Connecting | ConnectionState::Failed
                ) {
                    self.fps = 0.0;
                    self.bitrate_kbps = 0.0;
                    self.total_frames = 0;
                }
                // A channel that has given up will never deliver the picture the
                // switch is waiting for, and the band that says "switching to X,
                // holding the last frame" would then sit over the failure panel
                // for as long as the failure lasts - the one thing on the tile
                // that still claims something is coming. Only the sample of a
                // session that produced a picture clears it otherwise, and a
                // session that was refused never produces one. See
                // `ChannelUi::apply_stats`.
                if state == ConnectionState::Failed {
                    self.switching_from = None;
                }
            }
            StreamEvent::Transition { from, to, .. } => {
                self.switching_from = from.filter(|from| *from != to);
                self.stream = Some(to);
                self.fps = 0.0;
                self.bitrate_kbps = 0.0;
                self.total_frames = 0;
            }
            // How this camera would be talked to, which is not this channel's
            // state: the interface takes it before an event reaches a channel,
            // and caches it by address. See `App::talk_route`.
            StreamEvent::Talk { .. } => {}
            // Likewise a failed call, which ends the call rather than saying
            // anything about the channel: see `App::poll_events`.
            StreamEvent::CallFailed { .. } => {}
        }
    }

    /// Takes one sample of the pipeline's statistics, if it is a new one.
    ///
    /// The numbers describe the stream as it is now, so the newest sample is
    /// the whole of what there is to know: applying it twice says nothing the
    /// first application did not.
    fn apply_stats(&mut self, sequence: u64, stats: &StreamStats) {
        if sequence == self.stats_sequence {
            return;
        }
        self.stats_sequence = sequence;
        self.stream = Some(stats.stream);
        if stats.codec.is_some() {
            self.codec = stats.codec.clone();
        }
        self.hardware = stats.hardware;
        self.audio = stats.audio;
        // The stream has now said what its audio is, which is not the same as
        // saying there is any: the switch is offered on a stream that has
        // spoken and greyed on one that has not. See `audio_known`.
        self.audio_known = true;
        if stats.width.is_some() {
            self.width = stats.width;
        }
        if stats.height.is_some() {
            self.height = stats.height;
        }
        // A Main session's first sample carries the size from the stream's
        // description, before its first picture. Keep it for the Sub frame
        // held while that picture is on its way; see `main_size`.
        if stats.stream == StreamKind::Main {
            if let (Some(width), Some(height)) = (stats.width, stats.height) {
                self.main_size = Some((width, height));
            }
        }
        self.fps = stats.fps;
        self.bitrate_kbps = stats.bitrate_kbps;
        self.total_frames = stats.total_frames;
        // The new stream delivered data: the held frame can be dropped.
        if stats.total_frames > 0 {
            self.switching_from = None;
        }
    }
}

/// One page of the grid, either the visible one or the one sliding out.
#[derive(Debug, Clone)]
struct PageView {
    layout: GridLayout,
    /// Global index of this page's first slot. An empty cell is numbered from
    /// here, so the numbers keep counting across pages instead of starting
    /// over at 01 on every page.
    first: usize,
    cells: Vec<Option<usize>>,
}

/// The four numbers a surface lends to the shared scheduler.
///
/// A window keeps its own copy between frames and lends it while it paints;
/// a PIN-checked action is replayed on the wall's frame, long after the window
/// returned that copy, so the replay lends it again. One type and one pair of
/// helpers serve both paths - adding a field here can no longer be forgotten
/// in one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ViewState {
    pub(super) wanted_page: usize,
    pub(super) page: usize,
    pub(super) focus: Option<usize>,
    pub(super) zoom: Option<usize>,
}

/// Pagination / swipe animation state.
#[derive(Debug, Clone, Default)]
struct Slide {
    /// Displacement of the visible page, in page widths (0 = settled).
    offset: f32,
    /// `+1` when the page entered from the right, `-1` from the left.
    dir: f32,
    /// Page sliding out.
    outgoing: Option<PageView>,
    /// Live finger / mouse displacement, in points.
    drag: f32,
    dragging: bool,
}

impl Slide {
    fn start(&mut self, dir: f32, outgoing: Option<PageView>) {
        self.offset = dir;
        self.dir = dir;
        self.outgoing = outgoing;
        self.drag = 0.0;
    }

    fn is_animating(&self) -> bool {
        self.offset != 0.0 || self.drag != 0.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToastKind {
    Info,
    Error,
}

#[derive(Debug, Clone)]
struct Toast {
    text: String,
    kind: ToastKind,
    at: Instant,
    /// Middle of the screen rather than the usual place above the status bar.
    ///
    /// The magnified bar's fit switch has no word left to read the new value
    /// on, so it says it in the one place a viewer looking at the picture
    /// already is; the news a channel reports stays where it has always been.
    center: bool,
    /// The surface whose action produced this news. Drawn only there.
    target: SurfaceKind,
}

/// Which page of the layout picker the viewer is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum PickerTab {
    #[default]
    Presets,
    Custom,
}

/// Page of the settings side panel.
///
/// The panel used to be one long column. Six sections of it are read by
/// different people - the wall's layout, the camera list, the stream policy,
/// the machine it runs on, the hours it blanks itself, and the version - and
/// scrolling past five of them to reach the sixth is what the tabs remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SettingsTab {
    #[default]
    Display,
    Cameras,
    Streams,
    Blackout,
    System,
    About,
}

impl SettingsTab {
    /// How many there are.
    ///
    /// Named so that anything holding one entry per tab - the strip's ids, for
    /// one - is sized from the list itself and cannot fall behind it. It did:
    /// a sixth tab read past the end of a five-entry array and took the whole
    /// panel down on the frame it was opened.
    const COUNT: usize = 6;

    const ALL: [Self; Self::COUNT] =
        [Self::Display, Self::Cameras, Self::Streams, Self::Blackout, Self::System, Self::About];

    fn label(self) -> &'static str {
        match self {
            Self::Display => "settings-tab-display",
            Self::Cameras => "settings-tab-cameras",
            Self::Streams => "settings-tab-streams",
            Self::System => "settings-tab-system",
            Self::Blackout => "settings-tab-blackout",
            Self::About => "settings-tab-about",
        }
    }
}

/// Who answers a direction press.
///
/// egui walks the focusable widgets of the bars, the settings panel and the
/// windows with the same four directions a remote control sends, and it does so
/// before the application runs; the wall is not made of widgets and answers
/// them here. Exactly one of the two is in charge of a given press, and which
/// one is decided by where the remote's focus was when the frame began - since
/// that is what the viewer can see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    /// The wall: the arrows move the channel focus, Enter magnifies.
    Grid,
    /// One of the widgets in the bars, the settings panel or a window.
    Controls,
}

/// What one of the magnified bar's controls does.
///
/// The bar is a list of controls in walk order, and a press - by the remote's
/// confirm key or by a finger - answers the one it landed on. Naming the act
/// rather than the place keeps the two apart: the quarter turn is only on the
/// bar upright, so an index would mean one thing in one orientation and another
/// in the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TileBarAction {
    /// Turn the picture a quarter turn, or back.
    Rotate,
    /// Move the picture fit on to the next one.
    Fit,
    /// Turn the sound on or off.
    Sound,
    /// Start or end the talk-back.
    Mic,
    /// End the call the bar has taken over for.
    Hangup,
    /// Play this camera's recordings in the viewport.
    Playback,
    /// Back over the recording by ten seconds.
    StepBack,
    /// The same, forwards.
    StepForward,
    /// Hold the picture, or let it go.
    PlayPause,
    /// Step to the event before this moment.
    PrevEvent,
    /// Step to the event after it.
    NextEvent,
    /// More detail on the timeline.
    ZoomIn,
    /// The whole of it.
    ZoomOut,
    /// Play faster, or back to normal.
    Speed,
    /// Show the days, or go back to the stretch of one.
    Date,
    /// Save the recording being watched to a file.
    Download,
    /// Leave the recording and go back to the camera.
    Live,
    /// The place a sound switch would stand in, on a stream with no audio
    /// track.
    ///
    /// The switch is the one control that comes and goes with the picture, and
    /// a control that comes and goes takes every control after it with it. The
    /// place is kept, and drawn as a grey speaker rather than left empty, so
    /// the row does not shift under the remote's ring and the viewer can see
    /// what is missing. It answers nothing and takes no press. See
    /// `tilebar::Control::Silent`.
    NoSound,
    /// The mark a strip carries while the box answers a question about a
    /// recording. It is a place in the row, not a control: nothing presses it,
    /// nothing focuses it, and nothing on the strip can be pressed beside it.
    Waiting,
}

/// The control the ring is anchored to, the picture it belongs to, and when the
/// anchor was set.
///
/// The anchor is what holds the ring on a strip whose row is being replaced:
/// it names the control - the one that undoes the switch - rather than the
/// place the control stood in, because the place is not the same twice. It is
/// given a time as well, because a press that asked for something the box
/// never answered would otherwise leave an anchor behind for good, and an
/// anchor that outlives its question puts the ring on a control the viewer
/// was never shown.
#[derive(Debug, Clone, Copy)]
struct RingAnchor {
    /// The control the ring belongs on.
    action: TileBarAction,
    /// The picture the anchor was asked for: another picture is another ring.
    channel: usize,
    /// When the anchor was set.
    since: Instant,
}

/// How long the ring's anchor waits for the row it names.
///
/// As long as a box may take to answer a question about a recording, and then
/// a little: an anchor that gave up early would put the ring nowhere on a slow
/// answer, and one that never gave up would be an anchor with no question
/// behind it.
const ANCHOR_WAIT: Duration = Duration::from_secs(30);

/// Detects the frame a panel appears on.
///
/// The remote's focus starts on the wall, and a panel that opens without taking
/// it is unreachable: the arrows would go on walking channels behind it. This
/// is what hands it over, once, as the panel appears.
#[derive(Debug, Default)]
struct Handoff {
    open: bool,
}

impl Handoff {
    /// True on the single frame `open` goes from false to true.
    fn entering(&mut self, open: bool) -> bool {
        let entering = open && !self.open;
        self.open = open;
        entering
    }

    /// Hands the focus to the control a window has just put up, on the one frame
    /// it opens, and says whether it opened.
    ///
    /// `fresh_caret` is for a form whose fields carry the same id on every
    /// visit. egui keeps the caret in the *persisted* state that id carries, so
    /// a field that has never been focused starts the caret wherever the
    /// previous visit left it - in the middle of the next camera's name.
    /// Dropping the state hands the choice back to egui, which puts it at the
    /// end.
    ///
    /// The order is the reason this is one function: the state has to be dropped
    /// before the focus arrives, and a window that has a payload has no other
    /// place to say so.
    fn takes_focus(
        &mut self,
        ctx: &egui::Context,
        open: bool,
        anchor: Option<Id>,
        fresh_caret: bool,
    ) -> bool {
        if !self.entering(open) {
            return false;
        }
        if let Some(id) = anchor {
            if fresh_caret {
                egui::TextEdit::store_state(ctx, id, Default::default());
            }
            ctx.memory_mut(|memory| memory.request_focus(id));
        }
        true
    }
}

/// What every modal window in this program carries.
///
/// The four things a window needs and nothing else: the payload it is showing -
/// or `None`, which is a window that is not up - the frame it appeared on, the
/// control it opens on, and the one it gives the focus back to when it closes.
/// They were four fields per window, written out seven times and told apart by a
/// suffix; five of the seven windows are on this type now.
///
/// The payload is what makes one type serve both kinds of window: a picker has
/// nothing to carry and holds `()`, while the camera form holds the draft being
/// edited. Whether a window is up is not a field of its own, so it cannot say
/// one thing while the payload says another.
#[derive(Debug)]
struct Modal<T> {
    /// What the window is showing, or `None` while it is closed.
    payload: Option<T>,
    /// Watched for the frame it appears on, so the remote's focus lands on its
    /// first control instead of walking the wall behind it.
    handoff: Handoff,
    /// First control of the window, to be handed the focus as it opens.
    anchor: Option<Id>,
    /// The button that opened it, to give it back its focus when it closes.
    /// `None` when it was opened with a pointer: a press moves no focus anywhere
    /// else in this program, so the window closes and the ring stays where it
    /// was.
    ///
    /// A window that may still be put back copies it, because it has to hand it
    /// on to the next frame; whoever gives the focus back takes it, so the modal
    /// stops pointing at a button. One closed by the thing it was asking about -
    /// a camera row that is no longer there - has nothing to give the focus back
    /// to, and keeps it until the next `open` replaces it.
    from: Option<Id>,
    /// The surface whose context painted this window. `None` is the wall; a
    /// window that asked for a camera form keeps its id here, so the form is
    /// painted in that viewport and gives its focus back there. One field on
    /// the shared type replaces a separate target beside each modal, which is
    /// how the layout picker used to be special and every other window was not.
    target: Option<u64>,
}

impl<T> Default for Modal<T> {
    fn default() -> Self {
        Self {
            payload: None,
            handoff: Handoff::default(),
            anchor: None,
            from: None,
            target: None,
        }
    }
}

/// What a window's body decided about itself.
///
/// The two questions are separate: whether the window stays up, and whether what
/// it did changed the configuration. A third decides what happens to the focus,
/// because one of them - the question about a camera that has just been removed -
/// closes with nothing left to give it back to.
#[derive(Debug, Clone, Copy)]
struct Answer {
    /// Whether the window stays up for another frame.
    keep: bool,
    /// Whether what it did changed the configuration, which the caller is told.
    changed: bool,
    /// Whether the focus goes back to the button the window was opened from.
    restore: bool,
}

impl Answer {
    /// Stay up, having changed nothing.
    const STAY: Answer = Answer { keep: true, changed: false, restore: false };
    /// Stay up, having changed the configuration.
    const STAY_CHANGED: Answer = Answer { keep: true, changed: true, restore: false };
    /// Close, and give the focus back.
    const CLOSE: Answer = Answer { keep: false, changed: false, restore: true };
    /// Close, give the focus back, and say the configuration changed.
    const CLOSE_CHANGED: Answer = Answer { keep: false, changed: true, restore: true };
    /// Close without giving the focus back: either what it asked about is gone -
    /// the camera row that was just removed - or something else is about to take
    /// the screen, as the reboot this window asks for does.
    const CLOSE_LEAVING_THE_FOCUS: Answer = Answer { keep: false, changed: true, restore: false };
}

impl<T> Modal<T> {
    /// Whether the window is up.
    fn is_open(&self) -> bool {
        self.payload.is_some()
    }

    /// Opens the window on the wall, replacing whatever it was showing.
    /// An owner has to be asked for explicitly; taking over a window that a
    /// secondary surface still holds must not inherit that surface by accident.
    fn open(&mut self, payload: T) {
        self.open_on(payload, None);
    }

    /// Opens the window on `owner`, replacing whatever it was showing.
    fn open_on(&mut self, payload: T, owner: Option<u64>) {
        self.payload = Some(payload);
        self.target = owner;
    }

    /// Puts a payload back after it was taken for drawing, keeping the owner
    /// the window was opened on. `modal_lifecycle` uses this; an `open` there
    /// would move a window that a secondary surface still owns to the wall.
    fn reopen(&mut self, payload: T) {
        self.payload = Some(payload);
    }

    /// The surface this window belongs to.
    fn owner(&self) -> SurfaceKind {
        self.target.map(SurfaceKind::Window).unwrap_or(SurfaceKind::Wall)
    }

    /// Whether this window is up on `kind`.
    fn is_open_on(&self, kind: SurfaceKind) -> bool {
        self.is_open() && self.owner() == kind
    }

    /// Whether this window is up somewhere the caller is not painting.
    fn is_open_elsewhere(&self, kind: SurfaceKind) -> bool {
        self.is_open() && self.owner() != kind
    }

    /// The topmost panel's anchor, when that panel is up on `kind`.
    ///
    /// The outer `Option` is "this panel is the one showing here", the inner
    /// one is "it has a control to return to". Collapsing them into a single
    /// `Option` would make a panel with no anchor fall through to the one
    /// behind it, which puts the ring where the viewer is not looking.
    fn anchor_on(&self, kind: SurfaceKind) -> Option<Option<Id>> {
        self.is_open_on(kind).then_some(self.anchor)
    }

    /// Closes the window, and drops the control it had put the focus on.
    fn close(&mut self) {
        self.payload = None;
        self.anchor = None;
        self.target = None;
    }

    /// Closes the window and hands back the control the focus came from.
    ///
    /// One call rather than two, because the two have an order: the focus has to
    /// be taken before the window is closed, or the modal has already stopped
    /// remembering where it came from. See [`Modal::from`].
    fn close_restoring(&mut self) -> Option<Id> {
        self.payload = None;
        self.anchor = None;
        self.target = None;
        self.from.take()
    }

    /// Takes the payload out for the frame it is being drawn on.
    ///
    /// The window is drawn with the payload in hand and the rest of the
    /// application borrowed mutably beside it, which only works if the two are
    /// separate - so the window takes it, and puts it back with `open` unless it
    /// closed.
    fn take(&mut self) -> Option<T> {
        self.payload.take()
    }

    /// Hands the focus to the window on the frame it opens, and says whether it
    /// opened. `fresh_caret` drops the caret state of a form whose fields carry
    /// the same ids on every visit - see [`Handoff::takes_focus`].
    fn hand_off(&mut self, ctx: &egui::Context, fresh_caret: bool) -> bool {
        self.hand_off_when(ctx, self.payload.is_some(), fresh_caret)
    }

    /// The opening hand-off, answered only on the surface that painted the
    /// window. Another surface must not call `entering` for it at all: a false
    /// there would reset the watch and the owner's frame would hand the focus
    /// over a second time.
    fn hand_off_on(&mut self, ctx: &egui::Context, kind: SurfaceKind, fresh_caret: bool) -> bool {
        // Feed the watch from the surface that owns this window, on every
        // frame. `Handoff` only notices an opening on the frame `open` goes
        // false to true, so skipping the closed frames left it stuck at true
        // after the first use and every later opening handed the focus to
        // nothing. The wall is the default owner, so it resets the watch for
        // a window that has since closed and forgotten its owner.
        let open = self.payload.is_some();
        let owner = self.owner();
        if kind != owner && !(kind == SurfaceKind::Wall && !open) {
            return false;
        }
        let entering = self.handoff.entering(open);
        if !entering || kind != owner {
            return false;
        }
        if let Some(id) = self.anchor {
            if fresh_caret {
                egui::TextEdit::store_state(ctx, id, Default::default());
            }
            ctx.memory_mut(|memory| memory.request_focus(id));
        }
        true
    }

    /// [`hand_off`](Self::hand_off) for a window whose rows are drawn a frame
    /// after it opens, so the anchor does not exist on the opening frame.
    ///
    /// The hand-off happens once, on the frame `open` rises. A window opened by
    /// a control in the panel - the file picker is - puts up its first row only
    /// on the following frame, and spending that one chance on the frame it
    /// opened would leave the keyboard on the wall behind it.
    fn hand_off_when(&mut self, ctx: &egui::Context, open: bool, fresh_caret: bool) -> bool {
        self.handoff.takes_focus(ctx, open, self.anchor, fresh_caret)
    }
}

/// A camera the settings panel is editing, and the form bound to it.
#[derive(Debug)]
struct CameraEdit {
    /// Position of the entry in `AppConfig::cameras`.
    ///
    /// The slot, rather than the identifier: a camera may sit in more than one
    /// group, as an entry of its own, and entries created by an import can share
    /// an identifier. An identifier-only lookup would then find the entry in
    /// whichever group comes first in the file rather than the one the list the
    /// edit came from shows.
    slot: usize,
    draft: CameraDraft,
}

/// A camera the settings panel is asking about removing.
#[derive(Debug)]
struct RemoveConfirm {
    slot: usize,
    name: String,
}

/// What a passphrase prompt is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SealJob {
    /// Sealing the configuration for the trip: the passphrase is asked for
    /// twice, so a mistyped one cannot put the configuration out of reach.
    Export,
    /// Opening a sealed configuration: asked once, and a wrong one is tried
    /// again in place rather than closing the prompt.
    Import,
}

/// The passphrase prompt, while it is up.
///
/// One window for both directions: what an export and an import need is the
/// same entry, and the differences - a second field, a different action - are
/// small enough to read off `job` here rather than to keep two windows in step.
#[derive(Debug)]
struct Passphrase {
    job: SealJob,
    /// The passphrase, and - on an export - its confirmation.
    first: String,
    again: String,
    /// Whether the entry is shown rather than dotted, for checking a long one.
    reveal: bool,
    /// Why the last attempt did not go through, drawn in place.
    error: Option<String>,
    /// Whether the passphrase is being stretched right now, on a thread of its
    /// own. The window stays up and its buttons go away until the answer is in.
    working: bool,
    /// The sealed document an import is opening, and where it came from.
    sealed: Option<String>,
    /// The file the document came from, where the platform names one - the
    /// desktop's dialogs do, Android's picker hands over the text alone.
    origin: Option<PathBuf>,
}

impl Passphrase {
    /// The prompt an export opens on.
    fn for_export() -> Self {
        Self {
            job: SealJob::Export,
            first: String::new(),
            again: String::new(),
            reveal: false,
            error: None,
            working: false,
            sealed: None,
            origin: None,
        }
    }

    /// The prompt a sealed document opens on.
    fn for_import(sealed: String, origin: Option<PathBuf>) -> Self {
        Self {
            job: SealJob::Import,
            first: String::new(),
            again: String::new(),
            reveal: false,
            error: None,
            working: false,
            sealed: Some(sealed),
            origin,
        }
    }

    fn title(&self) -> String {
        monitor_i18n::tr(match self.job {
            SealJob::Export => "prompt-seal-title",
            SealJob::Import => "prompt-open-title",
        })
    }

    fn hint(&self) -> String {
        monitor_i18n::tr(match self.job {
            SealJob::Export => "prompt-seal-hint",
            SealJob::Import => "prompt-open-hint",
        })
    }

    fn action(&self) -> String {
        monitor_i18n::tr(match self.job {
            SealJob::Export => "prompt-seal-action",
            SealJob::Import => "prompt-open-action",
        })
    }
}

/// Where a sealed export is written once its text is in.
#[derive(Debug)]
enum ExportTarget {
    /// The file the picker chose, which every desktop writes the same way, and
    /// Android too when the viewer walks to a folder it may write.
    File(PathBuf),
    /// Android: the name to write into the public `Download/xgview` folder,
    /// through the activity. See [`XgViewApp::export_to_download`].
    #[cfg(target_os = "android")]
    Download(&'static str),
}

/// A passphrase being stretched, or a sealed document being opened, on a thread
/// of its own.
///
/// Stretching one is hundreds of thousands of rounds of arithmetic: nothing on
/// this side of a second on the desktop, and the better part of one on a
/// television - and the wall has to keep drawing while it runs, because a frame
/// that does not is an application the system is entitled to call dead. So it
/// happens away from the render loop and the answer is taken by
/// [`XgViewApp::poll_sealing`], one job at a time: the prompt that starts one
/// stays up until it has been answered.
#[derive(Debug)]
enum Sealing {
    /// A sealed document being opened for the prompt that is up for it, and the
    /// file it came from.
    Open {
        result: Receiver<Result<AppConfig, ()>>,
        origin: PathBuf,
    },
    /// The configuration being sealed for an export, which is written out as
    /// soon as the text is in.
    Export {
        result: Receiver<Result<String, String>>,
        target: ExportTarget,
    },
}

/// What the file dialog is open for, while it is.
///
/// One dialog object serves both directions, so this is how the answer it gives
/// is known to be an export - with the passphrase it is to be sealed under - or
/// an import. See [`XgViewApp::ask_for_file`].
#[derive(Debug)]
enum FileJob {
    /// Writing the configuration for another machine, sealed under this
    /// passphrase, or in clear when there is none.
    Export(Option<String>),
    /// Reading a configuration in - sealed, or in clear from an older export.
    Import,
}

/// Android: the press that is waiting on the storage the public volume needs.
///
/// Two different things are asked for, with the same shape of wait: the runtime
/// storage permission on Android 9, which is a dialog answered over the app, and
/// "all files access" from Android 11 on, which is a switch in the system
/// settings the viewer has to leave the app to flip. Neither answer is visible
/// on this side - one arrives in Java, the other in a screen that reports
/// nothing - so the press is remembered here and the question is asked again
/// every frame until it comes. See [`XgViewApp::poll_storage_pending`]. Only
/// compiled on Android, where alone the questions exist.
#[cfg(target_os = "android")]
struct PendingStorage {
    /// The press that asked, and what it does once the answer is `yes`.
    job: StorageJob,
    /// When it was asked, so one never answered can be given up on.
    asked: Instant,
    /// How many times the activity had come back when it was asked. One more
    /// than this means the viewer has been away and returned - the only signal
    /// the system-settings switch gives.
    resumes: u64,
}

/// The press, as a wait: which half of the configuration pair it was, and which
/// question it is waiting on.
#[cfg(target_os = "android")]
#[derive(Debug)]
enum StorageJob {
    /// Open the import window, on the export folder the Android 9 storage
    /// permission makes readable.
    Import,
    /// The same window, waiting instead on "all files access" - the grant that
    /// lets it list the configurations other applications put on the volume.
    ImportAllFiles,
    /// Write the configuration into `Download/xgview`, sealed under this
    /// passphrase when there is one.
    Export(Option<String>),
}

/// Translation key of what the status line calls a grid layout.
///
/// [`GridLayout::label`] is the button's own text: right on the bar, where the
/// neighbouring buttons are the context, and too terse on its own in a line of
/// status.
fn layout_hint(layout: GridLayout) -> &'static str {
    match layout {
        GridLayout::G1x1 => "toolbar-layout-1x1",
        GridLayout::G2x2 => "toolbar-layout-2x2",
        GridLayout::G3x3 => "toolbar-layout-3x3",
        GridLayout::G4x4 => "toolbar-layout-4x4",
        GridLayout::N2 => "toolbar-layout-2",
        GridLayout::N3 => "toolbar-layout-3",
        GridLayout::N5 => "toolbar-layout-5",
        GridLayout::N6 => "toolbar-layout-6",
        GridLayout::N7 => "toolbar-layout-7",
        GridLayout::N8 => "toolbar-layout-8",
        GridLayout::N10 => "toolbar-layout-10",
        GridLayout::N12 => "toolbar-layout-12",
        GridLayout::N13 => "toolbar-layout-13",
        GridLayout::P1 => "toolbar-layout-p1",
        GridLayout::P2 => "toolbar-layout-p2",
        GridLayout::P3 => "toolbar-layout-p3",
        GridLayout::P4 => "toolbar-layout-p4",
        GridLayout::Custom(_) => "toolbar-layout-custom",
    }
}

/// The navigation scopes shared by the wall and each of its windows.
///
/// The picture is not a scope: the wall walks its tiles through the scheduler,
/// and a window keeps its page through the same one. The two rows around it are
/// scopes, so the arrow keys walk their controls in draw order the same way on
/// every screen. Both surfaces build their navigation table from
/// [`surface_scopes`], which starts with these; a panel's scope is declared
/// once there rather than assembled separately on each surface.
/// The scopes of the dialogs either surface can open: the camera form and the
/// removal question. They are declared beside the wall's other scopes but
/// named apart, because a secondary window paints the same two dialogs and
/// must walk them with the same declarations - a control registered in a scope
/// the navigation layer has no definition for cannot be reached by an arrow.
pub(super) fn dialog_scopes() -> Vec<(&'static str, ScopeDef)> {
    vec![
        ("edit-body", ScopeDef::new(Axis::Column)),
        ("confirm-body", ScopeDef::new(Axis::Column)),
    ]
}

/// The custom-grid editor is one page: baseline rows, baseline columns, a
/// preview grid with one scope per baseline row, then the confirm row.
/// Left/Right walk the cells of a row; Up/Down cross to the same seat in the
/// row above or below. The entry is an invisible focus target on the hint:
/// opening the page shows no ring until a key moves it.
///
/// Declared beside the editor and shared with a secondary window, the way the
/// picker's own scopes are: a window can open this editor too, and its
/// navigation layer needs the same definitions to walk the page.
pub(super) fn layout_editor_scopes() -> Vec<(&'static str, ScopeDef)> {
    vec![
        ("layout-editor-entry", ScopeDef::new(Axis::Row).exit(Dir::Down, Exit::Scope("layout-editor-rows")).exit(Dir::Right, Exit::Scope("layout-editor-rows"))),
        ("layout-editor-rows", ScopeDef::new(Axis::Row).exit(Dir::Down, Exit::Scope("layout-editor-columns"))),
        ("layout-editor-columns", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::Scope("layout-editor-rows")).exit(Dir::Down, Exit::Scope("layout-editor-grid-row-0"))),
        ("layout-editor-grid-row-0", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::Scope("layout-editor-columns")).exit(Dir::Down, Exit::ScopeAt("layout-editor-grid-row-1"))),
        ("layout-editor-grid-row-1", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::ScopeAt("layout-editor-grid-row-0")).exit(Dir::Down, Exit::ScopeAt("layout-editor-grid-row-2"))),
        ("layout-editor-grid-row-2", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::ScopeAt("layout-editor-grid-row-1")).exit(Dir::Down, Exit::ScopeAt("layout-editor-grid-row-3"))),
        ("layout-editor-grid-row-3", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::ScopeAt("layout-editor-grid-row-2")).exit(Dir::Down, Exit::ScopeAt("layout-editor-grid-row-4"))),
        ("layout-editor-grid-row-4", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::ScopeAt("layout-editor-grid-row-3")).exit(Dir::Down, Exit::ScopeAt("layout-editor-grid-row-5"))),
        ("layout-editor-grid-row-5", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::ScopeAt("layout-editor-grid-row-4")).exit(Dir::Down, Exit::ScopeAt("layout-editor-grid-row-6"))),
        ("layout-editor-grid-row-6", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::ScopeAt("layout-editor-grid-row-5")).exit(Dir::Down, Exit::Scope("layout-editor-actions"))),
        ("layout-editor-actions", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::ScopeAt("layout-editor-grid-row-6"))),
    ]
}

/// Every scope either surface can walk, declared in one place.
///
/// The wall and a secondary window each own a `Nav`, and a control registered
/// in a scope its table does not define cannot be reached by an arrow: `owns`
/// only asks whether the focus sits in the previous frame, while `step` also
/// needs the scope's definition to find the next control. The custom-grid
/// editor used to be declared on the wall alone, so a window could focus its
/// first control and still answer no arrow key at all. Building both tables
/// from this one list makes that omission impossible rather than merely
/// unlikely. Definitions for a panel a surface never paints cost nothing:
/// the table is only consulted when a control actually registers in a scope.
pub(super) fn surface_scopes() -> Vec<(&'static str, ScopeDef)> {
    let mut scopes = wall_scopes();
    scopes.extend([
        ("dialog-tabs", ScopeDef::new(Axis::Row).exit(Dir::Down, Exit::Scope("dialog-body"))),
        ("dialog-body", ScopeDef::new(Axis::Column).scrolling().exit(Dir::Up, Exit::Scope("dialog-tabs"))),
        ("settings-tabs", ScopeDef::new(Axis::Row).exit(Dir::Down, Exit::Scope("settings-body"))),
        ("settings-body", ScopeDef::new(Axis::Column).scrolling().exit(Dir::Up, Exit::Scope("settings-tabs"))),
        ("passphrase-body", ScopeDef::new(Axis::Column)),
        ("juanz-row", ScopeDef::new(Axis::Row)),
        ("aspect-picker", ScopeDef::new(Axis::Column)),
        // The combined-info dialog walks a grid of toggles inside its own
        // column. It was opening with no definition at all - the arrow keys
        // died there too, unnoticed until the frame-end check named it.
        ("combined-info-picker", ScopeDef::new(Axis::Column)),
    ]);
    scopes.extend(pickers::layout_picker_scopes());
    scopes.extend(dialog_scopes());
    scopes.extend(layout_editor_scopes());
    scopes.extend(file_picker::scopes());
    scopes.extend(download::scopes());
    scopes.extend(access_pin_scopes());
    scopes
}

/// Navigation scopes of the PIN pad. Declared once here and used by both the
/// wall's and a secondary window's `Nav` through [`surface_scopes`]: an
/// undeclared scope makes the remote's arrows die in the prompt with no error,
/// the way the layout editor's did in 2.4.53. The frame-end
/// `assert_scopes_defined()` is the backstop.
pub(super) fn access_pin_scopes() -> Vec<(&'static str, ScopeDef)> {
    vec![
        // The ring starts on an invisible target over the read-out, so no key
        // is lit until an arrow is pressed; the first Down/Right steps onto
        // the pad. The title bar's X is a pointer target only, not a ring
        // member, the way the layout editor's close button is left out.
        ("pin-pad-entry", ScopeDef::new(Axis::Row)
            .exit(Dir::Down, Exit::Scope("pin-pad-row-0"))
            .exit(Dir::Right, Exit::Scope("pin-pad-row-0"))
            .exit(Dir::Up, Exit::Scope("pin-pad-row-0"))
            .exit(Dir::Left, Exit::Scope("pin-pad-row-0"))),
        // Four rows of three keys. Left/Right wrap inside a row; Up/Down use
        // `ScopeAt` to land on the same seat in the next row rather than
        // snapping to its first key, matching the layout editor's grid.
        ("pin-pad-row-0", ScopeDef::new(Axis::Row).wrap()
            .exit(Dir::Up, Exit::Scope("pin-pad-entry"))
            .exit(Dir::Down, Exit::ScopeAt("pin-pad-row-1"))),
        ("pin-pad-row-1", ScopeDef::new(Axis::Row).wrap()
            .exit(Dir::Up, Exit::ScopeAt("pin-pad-row-0"))
            .exit(Dir::Down, Exit::ScopeAt("pin-pad-row-2"))),
        ("pin-pad-row-2", ScopeDef::new(Axis::Row).wrap()
            .exit(Dir::Up, Exit::ScopeAt("pin-pad-row-1"))
            .exit(Dir::Down, Exit::ScopeAt("pin-pad-row-3"))),
        ("pin-pad-row-3", ScopeDef::new(Axis::Row).wrap()
            .exit(Dir::Up, Exit::ScopeAt("pin-pad-row-2"))),
        ("pin-set-body", ScopeDef::new(Axis::Column)),
    ]
}

pub(super) fn wall_scopes() -> Vec<(&'static str, ScopeDef)> {
    vec![
        ("wall", ScopeDef::new(Axis::Row)),
        ("toolbar", ScopeDef::new(Axis::Row)),
        ("status", ScopeDef::new(Axis::Row)),
        // The magnified viewport's bar: one row whichever way the picture is
        // drawn. A turned strip runs down the screen but is still walked
        // left-to-right, with nothing beyond either end and Back as the way
        // out. A window can magnify too, so the scope belongs to both walls.
        // Nothing lies past either end of this row, so its arrows turn: the
        // one past the right control is the leftmost again, whichever state
        // drew the bar - live, call or recording, upright or turned.
        ("tile-bar-row", ScopeDef::new(Axis::Row).wrap()),
    ]
}

/// The navigation scopes of the layout picker's three rows, top to bottom.
///
/// The picker lays its nine thumbnails out three to a row; each row is a scope
/// of its own, and the vertical arrows cross between them at the same column.
/// See the `Nav::new` call in [`XgViewApp::new`].
const LAYOUT_PICKER_ROWS: [&str; 3] =
    ["layout-picker-row-0", "layout-picker-row-1", "layout-picker-row-2"];

/// The editor's preview grid is one navigation scope per baseline row, so
/// Up/Down walk straight to the cell above or below instead of leaving the
/// grid. Cells that span rows belong to their top row; empty rows are passed
/// through by `Nav::enter`.
const LAYOUT_EDITOR_GRID_ROWS: [&str; 7] = [
    "layout-editor-grid-row-0",
    "layout-editor-grid-row-1",
    "layout-editor-grid-row-2",
    "layout-editor-grid-row-3",
    "layout-editor-grid-row-4",
    "layout-editor-grid-row-5",
    "layout-editor-grid-row-6",
];

/// Keyboard / DPAD keys consumed during one frame.
#[derive(Debug, Clone, Copy, Default)]
struct Keys {
    left: bool,
    right: bool,
    up: bool,
    down: bool,
    enter: bool,
    /// Whether this frame's Enter / Space was a press of its own.
    ///
    /// [`egui::InputState::consume_key`] matches key-repeat events as well, which
    /// is what a held key sends: fine for walking a selection, wrong for opening
    /// a bar or pressing its control, which a held OK would otherwise do again
    /// and again. Read before the event is consumed.
    enter_fresh: bool,
    back: bool,
    page_next: bool,
    page_prev: bool,
    settings: bool,
    devices: bool,
    fullscreen: bool,
    layout: [bool; 10],
}

/// Incoming video traffic sampled for the About page.
#[derive(Debug, Default)]
struct NetworkTraffic {
    /// (instant, running byte total) snapshots, oldest first. The byte total
    /// comes from `StatsStore`, which only climbs; a rate is the difference
    /// between two snapshots over the time between them, so no rate has to be
    /// published or sampled at the sessions' own cadence.
    samples: std::collections::VecDeque<(Instant, u64)>,
}
impl NetworkTraffic {
    const WINDOW: Duration = Duration::from_secs(60);
    /// A window long enough to span a whole statistics period (two seconds)
    /// even with a single channel, whose bytes arrive in one step per period.
    const CURRENT_WINDOW: Duration = Duration::from_secs(3);
    const INTERVAL: Duration = Duration::from_secs(1);

    /// Takes a snapshot of the global byte counter, about once a second.
    fn sample(&mut self, now: Instant, total_bytes: u64) {
        if let Some((last_at, _)) = self.samples.back() {
            if now.saturating_duration_since(*last_at) < Self::INTERVAL {
                return;
            }
        }
        self.samples.push_back((now, total_bytes));
        let cutoff = now.checked_sub(Self::WINDOW).unwrap_or(now);
        while self.samples.len() > 1 && self.samples[1].0 <= cutoff {
            self.samples.pop_front();
        }
    }

    /// Megabits per second over `window`, as bytes added divided by the time
    /// they took to arrive. When the counter stops climbing the rate is zero,
    /// which is what a stream that has gone quiet should read; no gap
    /// detection or history clearing is needed.
    fn rate_mbps(&self, window: Duration) -> f32 {
        let Some(&(newest_at, newest_bytes)) = self.samples.back() else {
            return 0.0;
        };
        let cutoff = newest_at.checked_sub(window).unwrap_or(newest_at);
        let base = self.samples.iter()
            .find(|(at, _)| *at >= cutoff)
            .copied()
            .or_else(|| self.samples.front().copied());
        let Some((base_at, base_bytes)) = base else {
            return 0.0;
        };
        if newest_at <= base_at || newest_bytes < base_bytes {
            return 0.0;
        }
        let seconds = newest_at.duration_since(base_at).as_secs_f32();
        ((newest_bytes - base_bytes) as f32 * 8.0 / 1_000_000.0) / seconds
    }

    fn current_mbps(&self) -> f32 {
        self.rate_mbps(Self::CURRENT_WINDOW)
    }

    fn average_mbps(&self) -> f32 {
        self.rate_mbps(Self::WINDOW)
    }
}

/// The viewer application.
pub struct XgViewApp {
    config: AppConfig,
    /// Last configuration written to disk, used to avoid useless writes.
    persisted: AppConfig,
    config_path: PathBuf,
    scheduler: Scheduler,
    manager: ChannelManager,
    handle: Handle,
    channels: HashMap<usize, ChannelUi>,
    /// Whether each Frigate camera is recording, keyed by camera id, from the
    /// periodic segment read. Only cameras with a Frigate origin get an entry;
    /// a missing key means no answer yet, which the tile draws as a grey square.
    recording: HashMap<String, bool>,
    /// When the next recording-state read is due. Answers are a few seconds
    /// stale by nature, so a half-minute tick costs nothing and keeps the
    /// red square honest without a poll per frame.
    recording_poll_at: Instant,
    /// When the next ONVIF camera wall-clock read is due. The devices print
    /// their own local time on the picture; reading it once at start and then
    /// every half hour lets the corner agree even on a client in another zone,
    /// without a SOAP request per frame.
    camera_clock_poll_at: Instant,
    /// The audio devices this machine offered when the viewer started.
    ///
    /// Read once, before the sink opens, and never again: opening a device makes
    /// it exclusive, which takes it out of the platform's own list - so a list
    /// read while the sound is playing is missing exactly the device in use, and
    /// one read after every change would move the choice under the remote. A
    /// device plugged in later is picked up by the next start.
    audio_outputs: Vec<crate::audio::AudioDevice>,
    audio_inputs: Vec<crate::audio::AudioDevice>,
    /// Whether a camera can be talked to, keyed by the address a call would be
    /// placed to.
    ///
    /// A camera's capability rather than a channel's: the picture's session
    /// carries no back channel, so the answer comes from a probe of its own and
    /// belongs to the address, not to the slot the camera is shown in.
    talk_route: HashMap<String, TalkRoute>,
    /// Decoded pictures currently on the GPU, keyed by channel index.
    textures: HashMap<usize, ChannelTexture>,
    /// The moment last reported as an arrival for a channel whose picture comes
    /// from a surface, keyed the same way. Such a session publishes its moment
    /// on every repaint without handing back a frame, and only a *change* in it
    /// is an arrival. See [`Self::upload_frames`].
    surface_moments: HashMap<usize, Option<f64>>,
    /// The camera whose picture the activity's surface is answering, and
    /// whether this camera's first frame has reached it yet.
    ///
    /// The surface keeps its last frame, so a step to another camera must not
    /// leave the wall standing aside for a frame of the camera being left.
    /// See [`Self::track_surface_picture`] and [`Self::picture_on_layer`].
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    surface_picture_owner: Option<String>,
    surface_awaiting_first: bool,
    /// Whether the wall must go on painting the picture this frame even though
    /// the surface has been asked to show it. The activity moves its view on
    /// the UI thread, a frame after the request; standing aside in that same
    /// frame leaves one frame where neither the wall nor the view has a
    /// picture. See [`Self::picture_on_layer`].
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    picture_layer_held: bool,
    /// Uploads the decoded planes and turns them into those pictures.
    video: VideoRenderer,
    /// The machine's memory, processor load and operating system, read while the
    /// About page is open; see `monitor_core::vitals`.
    vitals: monitor_core::vitals::Vitals,
    /// Incoming bitrate sampled for the About page.
    network_traffic: NetworkTraffic,
    /// When this viewer started, for the About page's uptime.
    started: Instant,
    /// Measures the frame, when `XGVIEW_FRAME_MS` asks it to.
    ///
    /// `None` is the usual state: a frame that stutters is a question, and this
    /// is the answer to it, not something the viewer pays for by default. See
    /// [`crate::frame`].
    frame_clock: Option<crate::frame::FrameClock>,
    events_tx: Sender<BackgroundEvent>,
    events_rx: Receiver<BackgroundEvent>,
    /// Media keys from every platform backend, drained once per frame.
    ///
    /// The senders are cloned out to the readers in `new`; the receiver and the
    /// held-key table stay on the UI thread, so no backend ever touches the
    /// application's state.
    media_rx: crate::media::MediaRx,
    /// Kept so a later hotplug (a receiver plugged in after start) can be
    /// handed its own sender; the initial readers get clones in `new`.
    #[allow(dead_code)]
    media_tx: crate::media::MediaTx,
    /// The system media session on Windows/macOS, opened on the first frame
    /// once the window handle exists.
    #[cfg(any(windows, target_os = "macos"))]
    media_souvlaki: Option<crate::media_souvlaki::Souvlaki>,
    /// Last playback state published to the media session, so a frame does
    /// not re-send it every time.
    #[cfg(any(windows, target_os = "macos"))]
    media_souvlaki_playing: Option<bool>,
    /// Keys held down, with the moment they were pressed and the moment the
    /// next repeat is due. Only `pump_media` reads or writes this; see that
    /// method for the cadence.
    held_media: HashMap<
        (crate::media::DeviceGroup, crate::media::MediaCommand),
        (Instant, Instant),
    >,
    /// What the file window was opened for, and `None` while it is closed.
    /// Both directions use the viewer's own picker, which is the only file
    /// window a remote can walk. See [`Self::ask_for_file`].
    file_job: Option<FileJob>,
    /// The import picker: a listing a remote control can walk. It is what an
    /// import opens everywhere, and what an export opens on a desktop - the
    /// typed name a save needs is a field the window grows at its foot. See
    /// [`file_picker::FilePicker`].
    file_picker: Modal<FilePicker>,
    /// What the picker answered, carried out of it: the window's payload is
    /// dropped as it closes, so the answer cannot travel in it.
    file_picker_picked: Option<PathBuf>,
    /// Whether the picker was backed out of rather than answered.
    file_picker_cancelled: bool,
    /// Android: the half of the pair that asked for the storage a public folder
    /// needs, and is waiting for it before it goes ahead - the import window is
    /// not put up, the export is not written. `None` when nothing is waiting.
    #[cfg(target_os = "android")]
    storage_pending: Option<PendingStorage>,
    /// Android: whether this run has already sent the viewer to the system
    /// screen that grants "all files access", which is where an import of a
    /// configuration copied on from another machine begins.
    ///
    /// Once, so that a viewer who does not want that grant can still browse -
    /// and import - what this app itself wrote, instead of being pushed into
    /// the system settings on every press. The screen is offered again after a
    /// restart.
    #[cfg(target_os = "android")]
    all_files_asked: bool,
    /// Whether the file dialog had the keyboard when this frame's keys were
    /// handed out.
    ///
    /// Not the same question as [`Self::file_dialog_open`]: the dialog closes
    /// itself inside [`Self::poll_file_dialog`], which runs before the keys are
    /// routed, so a Back that has just closed it is still in the queue when the
    /// wall reads it - and would take the settings panel down behind it as
    /// well.
    file_dialog_keys: bool,
    /// Whether this frame's poll took an answer from the file dialog.
    ///
    /// The panel is still drawn under the dialog, and a touch screen sends the
    /// press and the release in different frames: the press lands on the
    /// dialog's button, and the release arrives after [`Self::poll_file_dialog`]
    /// has closed the dialog and put the panel back under the finger. Read
    /// twice, that one press answers the dialog and presses the control behind
    /// it - which is the control the dialog was opened from. A request that
    /// arrives in the frame the answer did is the same press, and is dropped.
    file_dialog_answered: bool,
    /// The control the file dialog was opened from, to be given the focus back
    /// when it closes - the way a window's `from` does for the others.
    file_dialog_anchor: Option<Id>,
    /// Start-on-boot state as the desktop start-up section reports it; the
    /// Android section shows the system's own state instead and never reads it.
    #[cfg_attr(target_os = "android", allow(dead_code))]
    autostart: AutostartStatus,
    /// What the platform is holding awake, and why it might be holding nothing.
    /// Kept so the panel can say whether the switches took.
    power: PowerStatus,
    /// The blank the schedule asks for, and the mark that wanders over it.
    blackout: crate::blackout::BlackoutState,
    /// Whether the wall was blank on the last frame, so that going into and out
    /// of it is acted on once rather than on every frame of it.
    blackout_on: bool,
    /// The pause while every window is minimized.
    minimized: crate::minimized::MinimizePause,
    /// Whether this run is still behind the start-up PIN. The wall, the bars
    /// and the secondary windows are not drawn until the PIN checks out; only
    /// the verification keypad is. It is set once in `new` from the settings
    /// and never written back to the configuration.
    startup_locked: bool,
    /// Whether the main window was remembered as maximized and still has to be
    /// told so after the platform has made the window: `Some(deadline)` while
    /// waiting for the platform to confirm the maximized state. Sampling and
    /// `persist` keep the remembered value until then.
    startup_maximize: Option<Instant>,
    /// Whether the startup maximized command has been sent this run.
    startup_maximize_sent: bool,
    /// Whether the secondary windows were held back by the start-up lock and
    /// must be restored once it clears.
    startup_windows_pending: bool,
    /// Whether the persisted interface zoom has been handed to egui yet.
    ///
    /// egui starts every process at 1.0 and knows nothing of our configuration.
    /// The first frame carries the document's value into the context; after
    /// that the direction reverses - egui is the authority, since Ctrl/+/-/0
    /// change it without asking us, and a difference means a shortcut was used
    /// and has to be written back.
    zoom_restored: bool,
    /// Set by an import so the next frame pushes the imported zoom into egui
    /// rather than reading the pre-import live value back into the document.
    accept_zoom: bool,
    decoder: &'static str,
    hardware_decoder: bool,
    /// Whether hardware and software decoding can be chosen between here. Left
    /// false, the setting is shown for what it is - a setting that does not
    /// apply - rather than offered and ignored.
    decoder_selectable: bool,
    show_settings: bool,
    /// Whether the layout picker is open: the panel that offers the layouts
    /// that have no button of their own.
    layout_picker: Modal<()>,
    /// Which tab the layout picker shows. `None` until it is first drawn in
    /// this opening; the first frame picks the tab holding the current layout
    /// so reopening after choosing a custom grid lands on that page.
    layout_picker_tab: Option<PickerTab>,
    /// The editor for a viewer-drawn grid, opened from the picker's "+" and
    /// pencil buttons. Its payload is the preview under construction.
    layout_editor: Modal<EditorState>,
    /// Tab the settings panel is on.
    settings_tab: SettingsTab,
    /// First control of the settings panel, so the panel can be handed the
    /// remote's focus the moment it opens.
    settings_anchor: Option<Id>,
    /// The panel and the device window, watched for the frame they appear on.
    settings_handoff: Handoff,
    /// Whether the portrait aspect picker is open: the modal that lists the
    /// cameras on the current page and lets the remote cycle each one's fit.
    portrait_aspect_picker: Modal<()>,
    /// The combined-info editor: the modal that edits one of the four slots.
    combined_info_picker: Modal<()>,
    /// Which slot (0-3) the editor is on.
    combined_info_picker_slot: usize,
    /// A scroll asked for by a direction press that had nowhere left to move the
    /// focus inside the settings body, in points.
    ///
    /// Set from `handle_keys` and spent as the body is drawn, which is the only
    /// place egui reads a scroll request from. See [`REMOTE_SCROLL_FRACTION`].
    body_scroll: Option<f32>,
    dialog_handoff: Handoff,
    discovery: DiscoveryUi,
    slide: Slide,
    needs_sync: bool,
    dirty: bool,
    dirty_since: Option<Instant>,
    /// A write that failed leaves the change in memory and holds the next
    /// automatic attempt until this moment. The state file is written on every
    /// edit, so a directory that has gone read-only would otherwise be asked
    /// once a frame; and the change has to stay dirty, because a wall is
    /// usually switched off at the plug. See [`XgViewApp::save_now`].
    save_blocked_until: Option<Instant>,
    toast: Option<Toast>,
    /// When Back was last pressed on the wall with nothing left to close. The
    /// next Back inside [`EXIT_WINDOW`] leaves the program.
    exit_armed: Option<Instant>,
    fullscreen: bool,
    /// Whether the start-up full screen still has to be applied, on the first
    /// frame where the window knows its monitor.
    ///
    /// Doing it on the viewport builder instead leaves a window-sized full
    /// screen on Windows; see `native_options` in `lib.rs`.
    fullscreen_pending: bool,
    /// Whether the window still has to be given a windowed size, having been
    /// created full screen with none asked for; see `set_fullscreen`.
    windowed_size_pending: bool,
    /// What the window's place among the others is doing, apart from the
    /// setting; see [`crate::window`].
    on_top: OnTop,
    /// A second launch asked this window to come forward, and the focus still
    /// has to be sent: it goes a frame after the restore that precedes it. See
    /// [`crate::instance`].
    come_forward: bool,
    /// A panel key pressed in a secondary window opened a panel on the wall,
    /// which the viewer now has to see: ask this window to come forward on the
    /// next frame. The key arrives in the other viewport's context, which can
    /// only bring itself forward, so the request crosses here as a flag and is
    /// spent from the wall's own context. See `panel_keys`.
    activate_wall_pending: bool,
    /// A window restored at startup was told to go full screen a couple of
    /// frames in, and that resize took the foreground off the wall: winit's
    /// `SetWindowPos` for a full screen change carries no `NOACTIVATE`, so
    /// `with_active(false)` at creation cannot hold it. The time is when that
    /// request went out; the wall asks for the focus back once, a few frames
    /// later, when the resize and its focus events have all landed. Asking on
    /// the same frame is a no-op, and asking when the wall still has the focus
    /// is one too - so a short fixed wait covers both without a second rule.
    wall_to_front: Option<Instant>,
    /// A start-up lock kept the secondary windows from being created until
    /// the PIN passed. They are made on a later frame than the wall, and a
    /// window created later sits above one created earlier in Windows, so the
    /// wall ends up covered even though it still holds the keyboard focus.
    /// `Focus` cannot fix that: egui ignores it for a window that already has
    /// focus. The time is when the windows were restored; once they have been
    /// made and settled, a level pulse lifts the wall back above them.
    #[cfg(windows)]
    wall_raise_after: Option<Instant>,
    /// F11 arrived in a secondary window. The window is taken out of
    /// `self.windows` while it paints, so its own key handler applies the toggle
    /// to the window it still holds once the shared key pipeline returns.
    fullscreen_toggle_window: Option<u64>,
    /// Focus answers waiting for the surface that drew their widget. The
    /// recording's answer, for instance, arrives on the wall's frame while its
    /// strip is painted in a window; applying it there would leave an invisible
    /// focus in a context that never saw the control. `None` is the wall.
    focus_ops: HashMap<Option<u64>, Vec<FocusOp>>,
    /// Which surface the next restored focus belongs to. A panel opened from a
    /// window hands its focus back to a control drawn in that window.
    restore_focus_view: Option<u64>,
    /// Whether the top and bottom bars are on screen right now.
    chrome: Chrome,
    /// The controls of the top bar with the rectangle each was drawn in, left to
    /// right, as of the last frame the bar was on screen.
    toolbar_items: Vec<(Id, Rect)>,
    /// The page-turn buttons as of the last frame the bar was on screen, so the
    /// focus can bounce from one to the other when a turn reaches the edge and
    /// the button under the focus disappears.
    page_prev_id: Option<Id>,
    page_next_id: Option<Id>,
    /// The direction of the last page turn this frame, so the frame-end focus
    /// check can bounce to the other button when the turn reaches the edge.
    last_turn: Option<bool>,
    /// The author control of the status bar, as of the last frame that bar was
    /// on screen - the one control below the wall, which the arrow off the
    /// bottom of the wall lands on.
    status_author: Option<Id>,
    /// Horizontal centre of the focused tile, which is where the arrow that
    /// walks off the top of the wall comes back down from.
    grid_focus_x: Option<f32>,
    /// When the focus ring was last armed by an input of the viewer's, and
    /// `None` until it ever was.
    ///
    /// `None` is what keeps the ring off a wall nobody has touched yet: a fresh
    /// run shows the picture, not a cursor standing on it. See
    /// [`XgViewApp::ring_shown`].
    ring_seen: Option<Instant>,
    /// Which surface armed that clock: `None` the wall, `Some(id)` a window.
    ///
    /// The clock is one for the viewer, but the arm is a press made on one
    /// surface. The wall draws before the windows, so its frame reads the
    /// `active_view` of the frame before: a press in a window could arm the
    /// clock and then light a ring on the wall for one frame, until the new
    /// `active_view` arrived. Carrying the owner with the clock keeps the
    /// arm where the press was, the same way `focus_ops` and `reveal_next`
    /// carry a focus answer to the surface that drew its widget.
    ring_seen_on: Option<u64>,
    /// Whether this frame aimed at the wall's cursor - a key that walks it, or a
    /// click on a tile.
    ///
    /// A change of the wall's cursor - the page or the focused channel - without
    /// the viewer aiming takes that ring down, because the wall moved it under
    /// them and the ring would be standing on the wrong tile. The one case that
    /// is not that is an arrow walking off the edge of the wall, which is aiming
    /// and turns the page itself - so the cursor is compared against this. See
    /// [`XgViewApp::ring_follows_cursor`].
    ring_aimed: bool,
    /// Where the pointer went down, and when, while a press is in flight.
    ///
    /// egui forgets a press's start time on the frame it ends, so the release is
    /// read against this instead: see [`XgViewApp::tap_release`].
    tap_press: Option<(egui::Pos2, f64)>,
    /// Whether a second finger was down during the press in flight.
    ///
    /// A pinch is not a tap: the touches are gone by the frame the release is
    /// read on, so the fact has to be remembered while it is happening.
    tap_multi: bool,
    /// Which surface the press above was made in. A release read in another
    /// viewport used to be paired with this origin, so a click on one screen
    /// could answer a press made on the other.
    tap_view: Option<u64>,
    /// A press that may become a tile swap. Only a desktop pointer gets one;
    /// the state belongs to the surface the press went down in.
    swap_drag: Option<SwapDrag>,
    /// The wall's page while a secondary window borrows the scheduler. A drag
    /// that starts in a window and lands on the wall has to aim at the wall's
    /// grid, not at the page the window borrowed for its own frame.
    swap_wall_page: Option<usize>,
    /// The desktop pointer sampled once for the whole frame. Each viewport
    /// paints at a different time, so sampling inside `draw_grid` made the one
    /// painted before the drag's own surface use last frame's position: the
    /// thumbnail trailed the cursor and slid around as the pointer moved.
    swap_pointer: Option<crate::displays::Pointer>,
    /// When the strip the last tap asked for may be put up.
    ///
    /// A tap opens the strip, and two taps in quick succession are the way back
    /// to the grid. The first of those two must not put the strip on screen on
    /// its way to the second, so the asking is held here for egui's own
    /// double-click window and dropped if the second tap arrives.
    tap_open_at: Option<Instant>,
    /// What the magnified viewport shows of its picture: the whole of it, or the
    /// window a pinch and a drag have left it at.
    ///
    /// It belongs to the viewport rather than to the channel, and it is reset
    /// wherever the viewport becomes another one - a magnify, a step to the next
    /// channel, or the way back to the grid - because a window is a part of one
    /// picture and means nothing on the next. See [`PictureZoom`].
    picture_zoom: PictureZoom,
    /// Where the magnified picture is drawn, in wall points, while a surface of
    /// its own is showing it - the rectangle the wall leaves to the picture's
    /// view.
    ///
    /// `None` whenever the wall draws the picture itself, which is every frame
    /// on a platform without that surface: there is no other view to place.
    /// Recomputed in `draw_grid` from the same answers the tile is drawn with,
    /// so that the two cannot disagree about where the picture is - it is what
    /// the fit switch changes. The corners and the bar are laid out against the
    /// tile, not against this: they belong to the wall's frame, and the wall is
    /// what reads the presses on them.
    picture_rect: Option<egui::Rect>,
    /// How far the page is from settled, in wall points - the distance the
    /// picture's view is translated by while a page slides.
    ///
    /// A `SurfaceView` is placed by a layout pass, and a page's travel changes
    /// every frame of an animation; re-laying it out per frame is both slow and
    /// a frame behind, which leaves the live picture sitting where its page used
    /// to be - beside a copy of itself. A translation is applied by the
    /// compositor with no layout at all, so the view follows the page exactly.
    /// See `picture_slide` and `android::set_video_shift`.
    picture_slide: f32,
    /// The rectangle the magnified tile is painted in, in wall points - which is
    /// the rectangle its ring goes on.
    ///
    /// Kept for the overlay, on the same terms as [`Self::picture_rect`]: the
    /// ring is drawn by the wall, and the wall is *under* the picture, so its
    /// top and bottom edges are covered by the picture's view wherever that view
    /// is narrower than the tile - which is every picture the fit switch has
    /// letterboxed, and the ring then reads as three sides and two stubs instead
    /// of a rectangle. The copy that can be seen is the overlay's. Recomputed in
    /// `draw_grid` from the same rectangle the tile is painted in, so the two
    /// cannot disagree - including while a channel step slides the tile.
    magnified_rect: Option<egui::Rect>,
    /// The band the pinned strip stands in, in wall points, as the frame drew
    /// it - or `None` where the strip has no band and floats over the picture.
    ///
    /// Kept for the overlay, which paints the band's floor and the seam above it
    /// over a picture the surface is showing. It is handed the tile the page has
    /// slid to rather than the wall, and a band measured on that tile travels
    /// with the page: the band is the wall's frame and stands still. See
    /// `split_panel` and [`Self::strip_band`].
    strip_band: Option<egui::Rect>,
    /// When the magnification that is up lets the rest of the page go, or
    /// `None` when nothing is magnified.
    ///
    /// A magnification parks the other channels, which is right for watching
    /// one camera and wrong for looking at it: the sessions of a whole page are
    /// torn down and opened again on the way in and out, and on a box that
    /// cannot afford nine of them at once that is seconds of blank tiles. So
    /// the page is held for [`paging::ZOOM_PARK_GRACE`] first, and a look and a
    /// step back costs one stream switch. See [`XgViewApp::settle_zoom_park`].
    zoom_park_at: Option<Instant>,
    /// Which surface holds the one magnification: `None` is the wall, an id is
    /// that window. One channel is magnified at a time across every viewport,
    /// and the last viewer to magnify owns it - a new claim takes it from the
    /// old one. The channel value itself lives in the scheduler while that
    /// surface is being drawn and in the window between its frames; this field
    /// is the tie-break when a secondary window lends its claim back and the
    /// wall's own claim must stay cleared. See `borrow_view` / `return_view`.
    zoom_owner: Option<u64>,
    /// The floating bar inside the magnified viewport.
    ///
    /// A press in the picture's top or bottom band brings it up, and it is
    /// answered by the wall rather than by egui's focus: it must not wake the
    /// top and bottom bars, which take their height from the wall. See
    /// [`crate::tilebar`].
    tile_bar: tilebar::Bar,
    /// The state the bar's sound control draws, and the switch the sink follows.
    sound_on: bool,
    /// The recording playing in the magnified viewport, when one is. See
    /// [`crate::app::playback`].
    playback: Option<playback::Playback>,
    /// A clip being saved, and the short memory of the last one.
    ///
    /// Deliberately *beside* `playback`, not inside it: leaving playback takes
    /// that whole value apart, while a download keeps running on its own task.
    /// Coming back - even on another camera - has to find the same state. See
    /// [`download::DownloadState`].
    download: DownloadState,
    /// The panel that asks how much of the recording to save. It belongs to the
    /// playback context and is closed on the way out of it; a download already
    /// confirmed does not, and keeps running on the state above.
    download_panel: Modal<DownloadChoice>,
    /// Whether the save panel was up at the end of the last frame.
    ///
    /// The recording's bar comes back on the frame that panel goes away, and on
    /// that frame only: a bar put up whenever the panel is closed would stand
    /// again the moment Back put it down, leaving the viewer unable to dismiss
    /// it at all. See [`XgViewApp::download_panel_window`].
    download_panel_was_open: bool,
    /// Whether the microphone is switched on, the bar's talk control driving it.
    ///
    /// The bar is a toggle rather than a push-to-talk button: a remote control
    /// has no way to hold one down, and one rule serves the pointer, the keys
    /// and the remote alike - see `tile_bar_activate`.
    talking: bool,
    /// The channel the microphone was switched on for. Moving the magnification
    /// somewhere else stops it, so a viewer never talks to the camera they left.
    talk_index: Option<usize>,
    /// The microphone, opened on the first talk and kept for the window's life.
    /// `None` when this machine has no input device, or the platform refused it.
    mic: Option<Arc<crate::mic::Mic>>,
    /// The audio sink, opened only while something can be heard through it.
    /// The core only ever sees it through the audio hub, as an `AudioOutput`.
    /// A machine with no working output leaves it `None` without failing the
    /// picture.
    audio: Option<Arc<crate::audio::Sink>>,
    /// Whether the last attempt to open the chosen device failed. Kept so a
    /// device that will not open is tried once per change, not on every frame
    /// the viewer spends magnified.
    audio_open_failed: bool,
    /// Who answered the last frame's direction presses.
    owner: Owner,
    /// The focus the viewer was looking at as the last frame ended.
    ///
    /// `owner` is read from this same focus, and both belong to the frame that
    /// has just been drawn: egui gives a Back/Escape press its own answer at the
    /// start of the *next* frame and drops the focus before the application sees
    /// the key. Asking the focus on the press's own frame therefore says "none"
    /// even when a ring was on the strip, and a rule that used it let the first
    /// Back out of a magnified picture that still had a ring. What the press has
    /// to answer is the state it was aimed at - the one this field kept. See
    /// [`XgViewApp::keys_off_the_grid`].
    focus_at_end: Option<Id>,
    /// Whether the recording's strip was drawn this frame.
    ///
    /// It is the one focus that the navigation layer does not own: the strip is a
    /// row rather than a control and reads its own keys, so the end of the frame
    /// has to know it has a widget before it can leave that focus alone. See the
    /// surrender in [`Self::end_frame`].
    timeline_shown: bool,
    /// Explicit directional navigation for the windows that opted into it.
    ///
    /// Keeps egui's geometric walk off the arrows of the registered controls;
    /// see [`crate::nav`]. Empty until a window registers its controls, and the
    /// wall and the bars keep egui's own walk.
    nav: Nav,
    /// The wall's other windows, each a viewport of its own on one page.
    ///
    /// Empty is every wall that has not asked for one, and the mode being off
    /// keeps it empty.
    windows: Vec<WallWindow>,
    /// The identifier the next window gets. Monotonic and never reused: egui
    /// keeps a viewport's geometry by its id.
    next_window_id: u64,
    /// Which window the remote is talking to: `None` is the wall's own.
    ///
    /// A pointer and the keyboard each land on the window the system has in
    /// front. Media keys carry no window of their own - a Linux remote is read
    /// from `/dev/input` - so the window that was last in front answers for
    /// them.
    active_view: Option<u64>,
    /// The window being painted this frame, while one is.
    ///
    /// Magnifying and recording are the wall's own: a window paints the page,
    /// not a picture of its own, and this is what tells the two apart.
    window_view: Option<u64>,
    /// The wall's own rectangle on the desktop, in points, when the platform
    /// reports one. A new window is placed relative to it.
    main_rect: Option<Rect>,
    /// The ppp `main_rect` is measured in; see [`Self::swap_pointer`].
    main_ppp: f32,
    /// The interface scale egui is drawing this frame with. Geometry sampled
    /// from a viewport is in egui points; dividing by the display scale and
    /// then multiplying by this gives the desktop points the window memory
    /// and the placement rules work in.
    zoom_live: f32,
    /// The displays the windows may stand on, as the platform last described
    /// them. Empty on a platform that places windows itself.
    screens: Vec<Screen>,
    /// What this build can do on the session it is running in.
    ///
    /// Read once, at start up: a session does not become Wayland while the wall
    /// runs, and asking the environment every frame would be asking the same
    /// question.
    caps: Caps,
    /// Where the wall is in putting its windows back.
    restore_phase: RestorePhase,
    /// The page each window was left on, per group.
    ///
    /// A group is a configuration, not a window: switching to another one and
    /// back has to find the pages where they were left, because the windows
    /// themselves do not close on a group switch.
    group_pages: Vec<Vec<usize>>,
    /// The window memory as last written, so an unchanged snapshot is not
    /// written again.
    windows_persisted: Option<monitor_core::workspace::WindowsFile>,
    /// When the window memory first differed from what is on disk.
    windows_dirty_at: Option<Instant>,
    /// Where the main window was last seen in its normal windowed state, when
    /// the configuration asks to remember it. `None` when nothing is
    /// remembered, or on Android where the window is the activity's.
    main_memory: Option<monitor_core::workspace::WindowState>,
    /// A rectangle the main window must move away from before sampling starts
    /// again: the startup fallback for a display that is gone. Keeps the old
    /// memory from being overwritten on the very next frame.
    main_memory_pause: Option<monitor_core::workspace::WindowRect>,
    /// `--size WxH` for this run: it wins for the startup size and when full
    /// screen is first left, but is not written back directly. With the
    /// remember switch on, the actual window geometry is sampled as usual, so
    /// this size lands in the memory and a later manual resize still wins.
    window_size_override: Option<[f32; 2]>,
    /// When the display list was last refreshed for the main window's memory.
    screens_refresh_at: Instant,
    /// The control a form handed the focus to at the end of the last frame, to
    /// be scrolled into view on this one: it had already been drawn when the
    /// focus reached it. See [`Nav::next_in_scope`].
    /// A control to scroll into view, addressed to the surface that drew it.
    reveal_next: HashMap<Option<u64>, Id>,
    /// Frames left in which a confirm key is discarded.
    ///
    /// The Enter or Space that opened a window is still in flight for a frame
    /// or two - the soft keyboard the window raises may carry one of its own -
    /// and it would confirm or activate the control the window has just put
    /// under the focus, before the viewer has read the form. Both keys have to
    /// be taken: egui turns either into a click on a focused widget.
    swallow_confirm: u8,
    /// A control to hand the focus back to as the next frame begins.
    ///
    /// A window gives the focus back to the button it was opened from, and
    /// that button is behind the window: asking for it on the frame the window
    /// closes would be a frame too late, once the panel has had its say. The
    /// request is kept and applied at the start of the next frame instead.
    restore_focus: Option<Id>,
    /// The focus as this frame began, before any drawing moved it. A PIN gate
    /// opened from a key or a button needs this to put the ring back if the
    /// prompt is cancelled: by the time the keypad is up, `focused()` names a
    /// key of the pad, not the control the viewer came from.
    gate_focus_before: Option<Id>,
    /// The same answer for a secondary window. `gate_focus_before` is read
    /// from the wall's context; a window has its own egui context and is
    /// borrowed out of `self.windows` while its frame is drawn, so its ring
    /// can only be read at the start of that window's own frame.
    window_focus_before: HashMap<u64, Option<Id>>,
    /// The control the ring is anchored to, and the channel it belongs to.
    ///
    /// A switch of the row under the ring replaces the controls the ring was
    /// on, and the id it holds names nothing once they are gone: egui drops
    /// the focus with the widget, and the keyboard falls back to the picture.
    /// The anchor is the answer - the control that undoes the switch - asked
    /// of the row as it is drawn, not of the row that was there before: a row
    /// that is a different length puts it somewhere else, and a row that is
    /// still being drawn puts it nowhere for a frame. So the ring is put on it
    /// again every frame while the anchor holds, and it cannot be lost by a
    /// row that changed under it. See
    /// [`XgViewApp::ring_follows_the_switch`] and
    /// [`XgViewApp::place_the_anchored_ring`].
    ring_anchor: Option<RingAnchor>,
    /// The channel whose recording the box has been asked for, and when.
    ///
    /// The answer is a request away, and the wait is a state of the picture:
    /// until it lands the strip carries nothing but a waiting mark, because a
    /// live row would still offer the microphone, a second way into the
    /// recording and a turn of a picture that is about to be replaced. It is
    /// also the record that decides which answers are still about what is on
    /// the screen - a second press, a viewer who has left, and a box that took
    /// too long all leave answers that name a question no longer asked. The
    /// wait has an end, so a box that never answers does not hold the strip
    /// for good. See [`XgViewApp::playback_is_asking`].
    playback_asking: Option<(usize, Instant)>,
    /// Whether a direction press asked for the ring on the pinned strip, to be
    /// put there as the next frame begins.
    ///
    /// A press that lands on nothing focused is answered by putting the ring on
    /// the strip's first control - but not on the frame the press arrives in.
    /// egui reads the arrows before any of this runs and spends them at the end
    /// of that same frame, walking the focus out of whatever holds it by
    /// geometry; a widget given the focus this frame has no lock yet - the lock
    /// takes hold only on a widget that had it last frame - and the ring was
    /// walked straight off the control it landed on. Upright, the strip's second
    /// and third lines sit under its first, so on a recording the ring left the
    /// first control for the fit button below it: a press that meant "give me
    /// the ring" left it on the fifth control, which is what a viewer saw. No
    /// direction is latched on the frame after a press, so the request waits for
    /// that one. See [`XgViewApp::claim_the_strip`].
    /// Surfaces whose next frame puts the ring on the pinned strip.
    strip_claims: HashSet<Option<u64>>,
    /// Whether an import takes only the camera list, leaving the viewer's own
    /// settings - layout, discovery, reconnect - as they are. Ticked by
    /// default: taking the cameras alone is the import that cannot surprise a
    /// machine that is already installed.
    import_cameras_only: bool,
    /// Whether an export is sealed with a passphrase before it is written.
    /// Ticked by default: a configuration carries the cameras' credentials, so
    /// a copy that travels is sealed unless the viewer says otherwise.
    /// Unticking it writes the JSON in clear, for a file that is going no
    /// further than a machine the viewer trusts. Like the import box beside it,
    /// this is a preference for the session and is not saved.
    encrypt_export: bool,
    /// The passphrase prompt, while it is up: what seals an export, and what
    /// opens a sealed one. See [`Passphrase`].
    passphrase: Modal<Passphrase>,
    /// The seal or open running on a thread of its own, if any. See [`Sealing`].
    sealing: Option<Sealing>,
    /// The test tone a camera's form asked for, while it is being played.
    ///
    /// It runs on the runtime rather than in the frame: a tone is a second and a
    /// half of socket work, and the window it was asked from stays open and
    /// responsive underneath it.
    talk_test: Option<Receiver<Result<(), ToneFailure>>>,
    /// The Android start-on-boot state - whether the app may draw over other
    /// apps, and whether it is the home app - and when it was last read. Read
    /// through `crate::android`, throttled: it only changes while the viewer is
    /// away in the system settings.
    #[cfg(target_os = "android")]
    android_boot: (bool, bool),
    #[cfg(target_os = "android")]
    android_boot_at: f64,
    /// Android: the text field the viewer has confirmed for editing, which is
    /// what raises the soft keyboard.
    ///
    /// The focus alone does not raise it: on a remote, walking a form full of
    /// fields would put the keyboard up at every stop and cut the walk short.
    /// It comes up when a field is confirmed with Enter or a touch, and goes
    /// away on Back or when the focus leaves. `None` while nothing is being
    /// edited. See `handle_keys`.
    #[cfg(target_os = "android")]
    editing: Option<Id>,
    /// The camera the settings panel is editing, while its window is up.
    camera_edit: Modal<CameraEdit>,
    /// Camera waiting for the remove button to be confirmed.
    ///
    /// Asked for in a window, so that a press on a bin icon - a shape, one
    /// press away from its neighbour - cannot drop a camera on its own, and so
    /// that the question cannot be walked past and left open.
    remove_confirm: Modal<RemoveConfirm>,
    /// A system action (exit or reboot) the settings panel is asking about.
    ///
    /// Asked for in a window, so that a press on a button beside its neighbour
    /// cannot leave the program or restart the machine on its own.
    system_confirm: Modal<()>,
    /// The PIN prompt, owned by the surface that asked for a protected action.
    /// A window can ask for one just as the wall can, so it carries an owner.
    access_pin: Modal<PinPrompt>,
    /// The window that sets a new PIN, or changes one after a verification.
    pin_setup: Modal<PinSetup>,
    /// This run's authorization state. Not persisted: a restart asks again in
    /// every mode but `Remembered`, whose answer lives in the configuration.
    access: AccessState,
    /// An intent whose PIN just checked out, waiting for the frame's replay:
    /// the action is carried out after the prompt has closed and the focus has
    /// been settled, never from inside the window's draw.
    access_granted: Option<PendingIntent>,
    /// The context menu a locked right press asked for: which surface and tile
    /// it was on, the point to anchor it at, and whether the PIN has since
    /// passed. Kept outside `PendingIntent` because egui's position is not
    /// `Eq`; the intent itself only says why the PIN was asked for.
    ///
    /// The ready flag matters: painting consumes this field every frame, but
    /// the menu must not appear while the prompt is still up. Without it the
    /// menu opened on the frame after the refusal and the first digit pressed
    /// closed it, leaving nothing to open once the PIN passed.
    context_menu_replay: Option<(Option<u64>, usize, egui::Pos2, bool)>,
    /// The surface an intent being replayed belongs to. `None` means no replay
    /// is in progress; `Some(None)` is a replay that belongs to the wall,
    /// `Some(Some(id))` one that belongs to a secondary window.
    ///
    /// The replay runs on the wall's frame after every window has given the
    /// scheduler back, so `window_view` is `None` then even for an action that
    /// started in a window. Helpers that pick an owner from `window_view` read
    /// this first; without it a magnify or a grid change from a window lands
    /// on the wall once the PIN passes.
    replay_owner: Option<Option<u64>>,
    /// The ring's place before the PIN prompt took it, carried through the
    /// replay. A gate is only a pause: if the action it releases does not put
    /// the ring somewhere of its own - a grid change, a zoom, an unlock - the
    /// ring has to come back to the control the viewer was standing on. An
    /// action that opens a panel or a menu takes over instead: that branch
    /// drops this answer so the newly opened window owns the keyboard.
    replay_focus: Option<(Option<Id>, SurfaceKind)>,
    /// Whether the group-name field is to be given the focus as it is drawn:
    /// set when a group has just been added, so its name is typed over at once.
    focus_group_name: bool,
    /// The group whose removal is being confirmed, by index.
    group_remove: Option<usize>,
    /// The camera order being arranged while the Cameras tab is in its reorder
    /// mode.
    ///
    /// `None` is the ordinary list, drawn from the configuration. `Some` holds
    /// the identifiers in the order the viewer has put them in; the
    /// configuration is not written until the order is confirmed, so the wall
    /// and the channels are undisturbed while the list is rearranged.
    reorder: Option<Vec<String>>,
    /// The button the reorder list opens on - the down arrow of its first row,
    /// the only one of the pair with somewhere to go - to hand it the focus once
    /// the list has been drawn. The press that opens the mode happens a frame
    /// before there is anything to focus.
    reorder_anchor: Option<Id>,
    /// The button that opens the reorder mode, to hand the focus back to as it
    /// closes. Given a fixed [`Id`], because the control it belongs to only
    /// exists on the frames the ordinary list is drawn.
    reorder_trigger_anchor: Option<Id>,
    /// Set as the mode opens, cleared once its first move button has the focus.
    reorder_focus: bool,
    /// What each control is called, for the status line.
    ///
    /// The bar is made of shapes, and a remote control has no pointer to hover
    /// for a tooltip, so the status line is where a viewer reads what the shape
    /// under the focus does. Rebuilt every frame: a name is only worth showing
    /// while the control it belongs to is on screen.
    focus_names: HashMap<Id, &'static str>,
    /// Name of the focused control, resolved one frame behind.
    ///
    /// The status bar is drawn before the panels that fill the names in, so this
    /// is read at the end of a frame and shown at the start of the next.
    focused_name: Option<&'static str>,
    from_autostart: bool,
    /// Which way the wall stands. A device that cannot stand upright is kept
    /// landscape whatever the configuration asks for.
    orientation: Orientation,
    /// Whether this device can stand upright at all: a touch screen that is not
    /// a television. When false the orientation button is never drawn and the
    /// wall stays landscape.
    supports_portrait: bool,
    /// A supervisor is watching this process, so Back must not end the program:
    /// the wall is meant to stay up, and the only way out is the exit button.
    supervised: bool,
    time: f64,
}

mod access;
use access::{AccessState, PendingIntent, PinPrompt, PinSetup};
mod bars;
mod cameras;
mod chrome;
mod download;
mod file_picker;
mod input;
mod layout_editor;
use layout_editor::EditorState;
mod paging;
mod persist;
#[cfg(target_os = "android")]
pub use persist::public_download_dir;
pub use persist::EXPORT_SUBFOLDER;
mod playback;
use playback::Source;
mod recording;
use download::{DownloadChoice, DownloadState};
mod pickers;
mod screens;
use screens::{RestorePhase, WallWindow};
mod settings;
mod streams;
mod wall;
mod windows;

/// Whether a channel event ends a recording, and if so whether the stop was a
/// hole in it. A clean finish carries no detail; the hole is named explicitly
/// by its diagnostic. Kept apart from the event loop so the two can be told
/// apart in a test: confusing them undoes a seek that landed in a hole, and a
/// recording that ran to its end would hop on to the next stretch.
fn finished_recording_stop(event: &StreamEvent) -> Option<bool> {
    match event {
        StreamEvent::State { state: ConnectionState::Finished, detail, .. } => {
            Some(matches!(detail, Some(Diagnostic::NothingThere)))
        }
        _ => None,
    }
}

impl XgViewApp {
    /// Draws one window: takes its payload, hands it to `body`, and puts it back
    /// or closes it on the answer.
    ///
    /// A modal rather than a panel, for all seven of them: centred, and its
    /// backdrop swallows the presses that would otherwise reach the wall behind
    /// it. A window is left only by its own buttons, or by Back.
    ///
    /// `body` is handed the application too, because most of these windows do
    /// more than draw - one saves a camera, one starts a reboot, one leaves a
    /// passphrase stretching on a thread. What they all do *around* that is the
    /// same, and it is here: take the payload, draw it in a modal of the given
    /// width, then put it back or close it and give the focus back.
    /// The life every window shares: take its payload, draw it once, then put it
    /// back, close it, or close it and hand the focus back.
    ///
    /// How a window is *drawn* is not one of those things. Nearly all of them
    /// are an `egui::Modal`; the save panel over a picture turned a quarter turn
    /// is painted by hand, because egui has no rotated layer. What both need
    /// around the drawing is exactly this, and a window that took its payload
    /// twice would flicker. See [`Self::modal_frame`] and `download`'s turned
    /// panel.
    fn modal_lifecycle<T>(
        &mut self,
        slot: impl Fn(&mut Self) -> &mut Modal<T>,
        draw: impl FnOnce(&mut Self, &mut T) -> Answer,
    ) -> Answer {
        let Some(mut payload) = slot(self).take() else {
            return Answer::STAY;
        };
        let answer = draw(self, &mut payload);
        if answer.keep {
            slot(self).reopen(payload);
        } else if answer.restore {
            // Read the owner before closing: a closed window has forgotten
            // where it was painted, and the focus has to go back to that same
            // surface's context.
            let owner = slot(self).owner();
            let restore_focus = slot(self).close_restoring();
            self.set_restore_focus(restore_focus, owner);
        } else {
            slot(self).close();
        }
        answer
    }

    fn modal_frame<T>(
        &mut self,
        ctx: &egui::Context,
        id: &str,
        width: f32,
        slot: impl Fn(&mut Self) -> &mut Modal<T>,
        body: impl FnOnce(&mut Self, &mut egui::Ui, &mut T) -> Answer,
    ) -> Answer {
        let width = modal_width(width, ctx.screen_rect().width());
        self.modal_lifecycle(slot, |app, payload| {
            let mut answer = Answer::STAY;
            egui::Modal::new(Id::new(id)).show(ctx, |ui| {
                ui.set_width(width);
                answer = body(app, ui, payload);
            });
            answer
        })
    }

    /// Builds the wall.
    ///
    /// It takes the two things it needs from a renderer rather than eframe's
    /// `CreationContext`: the egui context the interface is drawn in, and the
    /// wgpu state the pictures are uploaded through. eframe hands both over on
    /// the desktop; on Android the surface comes from a `SurfaceView` and this
    /// is the whole of what that path has to reproduce. `eframe::Frame` is not
    /// used at all.
    pub fn new(
        egui_ctx: &egui::Context,
        render_state: &egui_wgpu::RenderState,
        options: RunOptions,
        config_path: PathBuf,
        handle: Handle,
    ) -> Self {
        let RunOptions { config, fullscreen, extra_lang_dir, window_size, .. } = options;
        let window_size_override = window_size;
        let mut config = config;

        // Where this flag comes from is per platform, and reading it is what
        // decides between the two start-up toasts. On the desktop it is the
        // command line, and the value in `RunOptions` is the one the start-on-
        // boot registration put there. On Android there is no command line: the
        // launch intent says whether the boot receiver started us, so the
        // activity is asked once it is up, and the value in `RunOptions` is a
        // placeholder that is not read at all.
        #[cfg(target_os = "android")]
        let from_autostart = crate::android::from_autostart();
        #[cfg(not(target_os = "android"))]
        let from_autostart = options.from_autostart;

        // A supervisor's child reads its mark from the environment, which the
        // entry point has already turned into this flag. Android supervises
        // itself and passes `false`.
        let supervised = options.supervised;

        // The interface language is chosen before the first frame is drawn:
        // English is embedded, and a pack beside the executable or under the
        // configuration directory is what the setting can switch to.
        let mut language_dirs = vec![monitor_core::config::config_dir().join("langs")];
        if let Some(dir) = extra_lang_dir.as_ref() {
            language_dirs.push(dir.clone());
        }
        monitor_i18n::init(&config.language, &language_dirs);

        theme::install(egui_ctx);
        fonts::install_for(egui_ctx, &monitor_i18n::current_language());

        // Restore the saved interface zoom before the first frame draws a
        // viewport. `sync_zoom` in `frame` sets this too, but egui applies a
        // `set_zoom_factor` only at the start of the next pass - too late for a
        // secondary window created on the first one. egui-winit scales a
        // viewport's position and size by the live zoom when it creates the
        // native window, while a remembered geometry was sampled with that
        // same zoom already divided out. Creating the window at the default
        // zoom instead leaves every start one zoom step smaller and further
        // up-left than the last. Setting it here makes the two ends agree.
        egui_ctx.set_zoom_factor(config.ui_zoom);

        let autostart = autostart::status();
        if autostart.supported {
            // The registry is the source of truth for the start-on-boot state.
            config.autostart = autostart.enabled;
        }
        // Android's two halves are Java's, and the bridge to the activity lives
        // in this crate rather than in `monitor_core`: hand it over before
        // anything asks whether the platform can hold anything at all.
        #[cfg(target_os = "android")]
        power::install_android(crate::android::set_keep_awake);
        // Before the first frame, and from this thread: a Windows execution
        // state is per-thread, and this is the thread that stays alive. A
        // platform with no mechanism is not an error to report here - the
        // panel greys the switches out and says so.
        if power::is_supported() {
            if let Err(err) = power::apply(config.prevent_sleep, config.keep_screen_on) {
                tracing::warn!(target: "xgview::power", %err, "the machine cannot be kept awake");
            }
        }
        let power = power::status();
        // Said out loud once, because a machine that no longer sleeps has
        // nothing else pointing at the program that asked it not to.
        tracing::info!(
            target: "xgview::power",
            supported = power.supported,
            prevent_sleep = config.prevent_sleep,
            keep_screen_on = config.keep_screen_on,
            mechanism = power.mechanism,
            applied = ?power.applied,
            "power management at start-up"
        );
        let discovery = DiscoveryUi::new(&config.discovery);
        #[cfg(target_os = "android")]
        let supports_portrait = crate::android::supports_portrait();
        #[cfg(not(target_os = "android"))]
        let supports_portrait = false;
        // A remembered portrait is honoured only where the device can stand
        // upright; anywhere else the wall starts landscape and stays there.
        let orientation = if supports_portrait {
            config.android_orientation
        } else {
            Orientation::Landscape
        };
        let (start_layout, start_page, start_focus) = config.group().view(orientation.is_portrait());
        let mut scheduler =
            Scheduler::new(start_layout, start_page, start_focus, config.enabled_count());
        // The advanced layout mode is a setting the planner has to know about
        // from the first frame: it decides whether a page reads its own grid or
        // the group's. It belongs to the landscape side, which is the only side
        // a desktop wall ever stands on.
        scheduler.set_page_layouts_enabled(config.per_page_layouts(orientation.is_portrait()));
        scheduler.restore_layouts(if orientation.is_portrait() {
            Vec::new()
        } else {
            config.group().page_layouts.clone()
        });
        scheduler.restore_order(config.active_order());
        let manager = ChannelManager::spawn(
            &handle,
            config.reconnect.clone(),
            Duration::from_millis(config.handshake_timeout_ms),
            config.prefer_hardware_decode,
        );
        // The devices are listed before anything opens one: a device that is
        // open is exclusive, and the platform stops listing it - which would
        // leave the settings panel offering everything except the one it is
        // playing through.
        let audio_outputs = crate::audio::output_devices();
        let audio_inputs = crate::mic::input_devices();
        // No output device is opened here. The wall starts in the grid, where
        // no audio source is routed to a sink, and an idle ALSA stream can burn
        // half a core on a machine nobody is listening to. `apply_audio` opens
        // it the first time the magnified picture can actually be heard.
        let sound_on = config.sound_on;
        // A process killed mid-download cannot clean up after itself. Nothing
        // but this start can tell an orphan `.part` from one still being
        // written, and nothing ever reads a `.part` as a video, so old ones go.
        download::cleanup_on_start();
        let (events_tx, events_rx) = unbounded();
        let (media_tx, media_rx) = unbounded();
        // A Frigate box can say which zone its UI - and therefore its
        // recordings - belong to. Read it before the first clock is drawn, so
        // a client that has travelled to another zone still shows the time the
        // camera's own picture shows. `config_json` adopts the zone when it
        // succeeds and clears it when the box stops naming one; no answer here
        // simply leaves the client's own clock in force.
        if !config.frigate.host.is_empty() {
            let frigate = config.frigate.clone();
            handle.spawn(async move {
                if let Ok(mut client) = monitor_core::discovery::frigate::FrigateClient::new(frigate)
                {
                    if let Err(err) = client.config_json().await {
                        tracing::debug!(
                            target: "xgview::frigate",
                            %err,
                            "the recording timezone could not be read"
                        );
                    }
                }
            });
        }
        #[cfg(target_os = "linux")]
        crate::media_evdev::spawn(egui_ctx.clone(), media_tx.clone());
        #[cfg(target_os = "android")]
        crate::android_surface::set_media_tx(media_tx.clone());
        let capabilities = monitor_codec::capabilities();

        // The state the plane uploads go through: eframe's on the desktop, the
        // one built beside the `SurfaceView`'s surface on Android.
        // The Windows selector falls back to WARP rather than leaving the
        // machine unable to draw (see `select_adapter`), and the wall says so:
        // a frame rate that low would otherwise be taken for the cameras'.
        #[cfg(windows)]
        let software_renderer = render_state.adapter.get_info().device_type == wgpu::DeviceType::Cpu;
        let video = VideoRenderer::new(render_state);

        // One declaration serves both surfaces. A scope added here is present
        // in the wall's and every window's navigation table, so a panel cannot
        // come up on a surface that is unable to walk it. See `surface_scopes`.
        let scopes = surface_scopes();

        // The window memory is read once at start, whichever modes are on: the
        // secondary windows' rows belong to `multi_window`, the `main` row to
        // `remember_window_geometry`, and each writer preserves the other's
        // fields. On Android the window is the activity's and neither applies.
        #[cfg(not(target_os = "android"))]
        let (startup_windows, startup_main_memory, startup_main_pause) = {
            let path = monitor_core::workspace::WindowsFile::beside(&config_path);
            let mut loaded = monitor_core::workspace::WindowsFile::load(&path);
            if let Some(file) = loaded.as_mut() {
                file.migrate_legacy_units(config.ui_zoom);
            }
            // With the switch off nothing is restored from or tracked into
            // `main`; the file's stale row stays unused until it is turned on.
            let main_memory = config
                .remember_window_geometry
                .then(|| loaded.as_ref().and_then(|file| file.main.clone()))
                .flatten();
            let mut pause = None;
            if config.remember_window_geometry {
                if let Some(state) = &main_memory {
                    let caps = workspace::caps();
                    if caps.remembers_place() && caps.can_enumerate {
                        let screens = crate::displays::screens();
                        if let Some(placement) = workspace::place_main_window(state, &screens) {
                            if placement.degraded {
                                // The display this window belonged to is gone.
                                // It lands on a fallback screen but must not be
                                // written back over the memory it could not
                                // honour until the viewer moves it.
                                pause = Some(monitor_core::workspace::WindowRect {
                                    x: placement.rect.x.round(),
                                    y: placement.rect.y.round(),
                                    width: placement.rect.width.round(),
                                    height: placement.rect.height.round(),
                                });
                            }
                        }
                    }
                }
            }
            let file = loaded.unwrap_or_else(|| monitor_core::workspace::WindowsFile {
                version: monitor_core::workspace::WINDOWS_VERSION,
                ..Default::default()
            });
            (Some(file), main_memory, pause)
        };
        #[cfg(target_os = "android")]
        let (startup_windows, startup_main_memory, startup_main_pause): (
            Option<monitor_core::workspace::WindowsFile>,
            Option<monitor_core::workspace::WindowState>,
            Option<monitor_core::workspace::WindowRect>,
        ) = (None, None, None);

        let startup_zoom = crate::zoom_or_one(config.ui_zoom);
        // The builder asks for a maximized window, but eframe applies the
        // builder's inner size after the window is made and that resize
        // unmaximizes it on X11 (and some other window managers): the first
        // frame asks again, and sampling waits for the answer.
        let startup_maximize = if !fullscreen
            && config.remember_window_geometry
            && window_size_override.is_none()
            && startup_main_memory.as_ref().is_some_and(|state| state.maximized)
        {
            Some(Instant::now() + Duration::from_secs(3))
        } else {
            None
        };
        let mut app = Self {
            persisted: config.clone(),
            config,
            config_path,
            scheduler,
            manager,
            handle,
            channels: HashMap::new(),
            recording: HashMap::new(),
            recording_poll_at: Instant::now(),
            camera_clock_poll_at: Instant::now(),
            audio_outputs,
            audio_inputs,
            talk_route: HashMap::new(),
            textures: HashMap::new(),
            surface_moments: HashMap::new(),
            surface_picture_owner: None,
            surface_awaiting_first: false,
            picture_layer_held: false,
            video,
            vitals: monitor_core::vitals::Vitals::new(),
            network_traffic: NetworkTraffic::default(),
            started: Instant::now(),
            frame_clock: crate::frame::FrameClock::from_env(),
            events_tx,
            events_rx,
            media_tx,
            media_rx,
            #[cfg(any(windows, target_os = "macos"))]
            media_souvlaki: None,
            #[cfg(any(windows, target_os = "macos"))]
            media_souvlaki_playing: None,
            held_media: HashMap::new(),
            file_job: None,
            file_picker: Modal::default(),
            file_picker_picked: None,
            file_picker_cancelled: false,
            #[cfg(target_os = "android")]
            storage_pending: None,
            #[cfg(target_os = "android")]
            all_files_asked: false,
            file_dialog_keys: false,
            file_dialog_answered: false,
            file_dialog_anchor: None,
            autostart,
            power,
            decoder: capabilities.backend,
            hardware_decoder: capabilities.hardware,
            decoder_selectable: capabilities.selectable,
            show_settings: false,
            layout_picker: Modal::default(),
            layout_picker_tab: None,
            layout_editor: Modal::default(),
            settings_tab: SettingsTab::default(),
            settings_anchor: None,
            settings_handoff: Handoff::default(),
            portrait_aspect_picker: Modal::default(),
            combined_info_picker: Modal::default(),
            combined_info_picker_slot: 0,
            body_scroll: None,
            dialog_handoff: Handoff::default(),
            discovery,
            blackout: crate::blackout::BlackoutState::new(),
            blackout_on: false,
            minimized: crate::minimized::MinimizePause::default(),
            startup_locked: false,
            startup_maximize,
            startup_maximize_sent: false,
            startup_windows_pending: false,
            zoom_restored: false,
            accept_zoom: false,
            slide: Slide::default(),
            needs_sync: true,
            dirty: false,
            dirty_since: None,
            save_blocked_until: None,
            toast: None,
            exit_armed: None,
            fullscreen,
            fullscreen_pending: fullscreen,
            windowed_size_pending: fullscreen && crate::FULLSCREEN_ON_THE_BUILDER,
            on_top: OnTop::default(),
            come_forward: false,
            activate_wall_pending: false,
            wall_to_front: None,
            #[cfg(windows)]
            wall_raise_after: None,
            fullscreen_toggle_window: None,
            focus_ops: HashMap::new(),
            restore_focus_view: None,
            chrome: Chrome {
                visible: true,
                last_input: Instant::now(),
                hide_now: false,
                input_seen: false,
                bars: None,
            },
            toolbar_items: Vec::new(),
            page_prev_id: None,
            page_next_id: None,
            last_turn: None,
            status_author: None,
            grid_focus_x: None,
            ring_seen: None,
            ring_seen_on: None,
            ring_aimed: false,
            tap_press: None,
            tap_multi: false,
            tap_view: None,
            swap_drag: None,
            swap_wall_page: None,
            swap_pointer: None,
            tap_open_at: None,
            picture_zoom: PictureZoom::FULL,
            picture_rect: None,
            picture_slide: 0.0,
            magnified_rect: None,
            strip_band: None,
            zoom_park_at: None,
            zoom_owner: None,
            tile_bar: tilebar::Bar::new(),
            sound_on,
            playback: None,
            download: DownloadState::default(),
            download_panel: Modal::default(),
            download_panel_was_open: false,
            talking: false,
            talk_index: None,
            mic: None,
            audio: None,
            audio_open_failed: false,
            // The "Add devices" window, the settings panel and the top bar are
            // on this layer: each is a row (of tabs, or of controls) over a
            // column, which is the shape egui's walk handles worst. The wall
            // keeps its own navigation. The two bodies are the scopes that
            // scroll - a tab strip is always in view, and a scope that asked to
            // be revealed from outside a scroll area would leave the request
            // for the next one in the pass to consume.
            nav: Nav::new(&scopes),
            windows: Vec::new(),
            next_window_id: 0,
            active_view: None,
            window_view: None,
            main_rect: None,
            main_ppp: 1.0,
            zoom_live: startup_zoom,
            screens: Vec::new(),
            caps: workspace::caps(),
            restore_phase: RestorePhase::Initial,
            group_pages: Vec::new(),
            windows_persisted: startup_windows,
            windows_dirty_at: None,
            main_memory: startup_main_memory,
            main_memory_pause: startup_main_pause,
            window_size_override,
            screens_refresh_at: Instant::now(),
            reveal_next: HashMap::new(),
            swallow_confirm: 0,
            restore_focus: None,
            gate_focus_before: None,
            window_focus_before: HashMap::new(),
            ring_anchor: None,
            playback_asking: None,
            strip_claims: HashSet::new(),
            import_cameras_only: true,
            encrypt_export: true,
            passphrase: Modal::default(),
            sealing: None,
            talk_test: None,
            #[cfg(target_os = "android")]
            android_boot: (false, false),
            #[cfg(target_os = "android")]
            android_boot_at: f64::NEG_INFINITY,
            #[cfg(target_os = "android")]
            editing: None,
            camera_edit: Modal::default(),
            remove_confirm: Modal::default(),
            system_confirm: Modal::default(),
            access_pin: Modal::default(),
            pin_setup: Modal::default(),
            access: AccessState::default(),
            access_granted: None,
            context_menu_replay: None,
            replay_owner: None,
            replay_focus: None,
            focus_group_name: false,
            group_remove: None,
            reorder: None,
            reorder_anchor: None,
            reorder_trigger_anchor: None,
            reorder_focus: false,
            owner: Owner::Grid,
            focus_at_end: None,
            timeline_shown: false,
            focus_names: HashMap::new(),
            focused_name: None,
            from_autostart,
            orientation,
            supports_portrait,
            supervised,
            time: 0.0,
        };
        app.sync();
        // A start-up lock is decided here, after the configuration, the theme
        // and the language are all in place but before anything is drawn. The
        // scheduler is suspended so no stream is pulled while the viewer is
        // still behind the keypad, and the windows are held back so none of
        // them flashes onto the blank wall. Everything is undone by the
        // `StartupUnlock` replay once the PIN checks out.
        if app.config.access.lock_at_startup && app.config.access.pin.is_some() {
            app.startup_locked = true;
            app.startup_windows_pending = app.config.multi_window;
            app.scheduler.set_suspended(true);
            app.needs_sync = true;
            app.access.pending = Some(PendingIntent::StartupUnlock);
            app.access_pin.open_on(PinPrompt::default(), SurfaceKind::Wall.window_id());
        } else {
            // The windows the last run left behind, if the mode is on. Read
            // after the scheduler exists: a window's page is clamped against
            // the pages this group has.
            app.restore_windows();
        }
        let message = match (app.from_autostart, app.supervised) {
            (true, true) => monitor_i18n::tr_args(
                "toast-started-autostart-supervised",
                &[("version", env!("CARGO_PKG_VERSION").into()), ("decoder", app.decoder.into())],
            ),
            (true, false) => monitor_i18n::tr_args(
                "toast-started-autostart",
                &[("version", env!("CARGO_PKG_VERSION").into()), ("decoder", app.decoder.into())],
            ),
            (false, true) => monitor_i18n::tr_args(
                "toast-started-supervised",
                &[("version", env!("CARGO_PKG_VERSION").into()), ("decoder", app.decoder.into())],
            ),
            (false, false) => monitor_i18n::tr_args(
                "toast-started",
                &[("version", env!("CARGO_PKG_VERSION").into()), ("decoder", app.decoder.into())],
            ),
        };
        app.flash(message, ToastKind::Info);
        #[cfg(windows)]
        if software_renderer {
            app.flash(monitor_i18n::tr("toast-software-renderer"), ToastKind::Error);
        }
        app
    }

    // ---------------------------------------------------------------- helpers

    /// The control an open panel falls back to when nothing has the focus.
    ///
    /// The windows come first - only one of them is ever up - then the reorder
    /// list, then the settings panel; `None` when nothing is open, where the
    /// wall answers for itself. Read at the end of a frame to keep a panel from
    /// being left without a focus, and at the start of one to give the focus
    /// back the moment a key says the viewer is on the keyboard again.
    fn panel_anchor(&self) -> Option<Id> {
        self.panel_anchor_on(SurfaceKind::Wall)
    }

    /// What every window on the wall is asking the planner for.
    ///
    /// The wall's own page first, then one page for each window open beside it.
    /// The planner keeps every page in the list decoded, so a magnification on
    /// one surface parks its own page and not a page another screen is showing.
    /// Whichever surface holds the one magnification asks for its channel on
    /// the main stream; the others ask only for their pages. The scheduler's
    /// zoom is the wall's claim between frames - a window's claim lives in its
    /// own window and is read here, before any of them is borrowed to paint.
    pub(super) fn view_demands(&self) -> Vec<ViewDemand> {
        let mut demands = vec![ViewDemand {
            page: self.scheduler.page(),
            single: self.scheduler.zoom(),
        }];
        let pages = self.scheduler.page_count();
        for window in &self.windows {
            demands.push(ViewDemand {
                page: window.page().min(pages.saturating_sub(1)),
                single: window.zoom(),
            });
        }
        demands
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
        self.dirty_since = Some(Instant::now());
    }

    /// Says what a control is called, for the status line. See [`Self::focus_names`].
    fn name(&mut self, response: &egui::Response, name: &'static str) {
        self.focus_names.insert(response.id, name);
    }

    /// Whether something is floating over the picture rather than beside it.
    ///
    /// The surface path cares about the difference. A panel takes layout space,
    /// so the wall shrinks and the picture shrinks with it, and the panel is on
    /// screen whatever the picture is doing. A window or a modal takes none: it
    /// is drawn over the picture's rectangle, and the picture is on a surface
    /// above the wall, so it is covered whole - not drawn where nobody can see
    /// it, but unpressable, because the presses go to the picture's view.
    /// While one of those is up the surface path is suspended, the codec hands
    /// its frames back, and the wall draws everything.
    ///
    /// The settings panel is *not* in this list, on purpose. It is a
    /// `SidePanel` and already moves the picture out of its way, and suspending
    /// costs a codec reopen at each end - a price worth paying for a dialog
    /// that covers the picture, not for one that sits beside it.
    pub fn floating_layer_open(&self, ctx: &egui::Context) -> bool {
        if self.discovery.open
            || self.layout_editor.is_open()
            || self.layout_picker.is_open()
            || self.portrait_aspect_picker.is_open()
            || self.combined_info_picker.is_open()
            || self.passphrase.is_open()
            || self.camera_edit.is_open()
            || self.remove_confirm.is_open()
            || self.system_confirm.is_open()
        {
            return true;
        }
        // The donation dialog on the About page is a Modal too, but its state
        // lives in egui's store rather than on the application, so it is not
        // one of the fields above. Without this the picture keeps its surface
        // while the dialog is up and covers it whole - the same fate the file
        // picker had before windows were taught to suspend the view.
        #[cfg(juanz)]
        if crate::juanz::is_open(ctx) {
            return true;
        }
        // The soft keyboard's box is pinned to the top of the screen rather
        // than following its field, so a field in a panel can still have its
        // box over the picture. Only while it is actually up: `editing` is the
        // field the viewer confirmed for editing, and the mirror is what the
        // box is drawn from. See `input_overlay`.
        #[cfg(target_os = "android")]
        {
            if self.editing.is_some()
                && ctx
                    .data(|data| data.get_temp::<dialogs::Mirror>(Id::new(dialogs::MIRROR)))
                    .is_some_and(|mirror| self.editing == Some(mirror.id))
            {
                return true;
            }
        }
        #[cfg(not(target_os = "android"))]
        let _ = ctx;
        false
    }

    /// Uploads the pictures decoded since the last repaint.
    ///
    /// Only the newest frame of a channel is uploaded: the [`FrameStore`]
    /// already dropped the ones the repaint missed, so a slow frame costs
    /// sharpness, never latency. The upload happens on the UI thread because
    /// that is the only thread owning the graphics context, but it is one write
    /// per plane per channel, and the conversion passes of the whole grid are
    /// submitted together.
    ///
    /// [`FrameStore`]: monitor_core::pipeline::FrameStore
    fn upload_frames(&mut self) {
        // A channel that is no longer in the wall - the group was switched out
        // from under it - can be left behind in `self.channels` by a late event
        // from the session that just stopped. Its picture in the frame store is
        // stale too. Drawing it would rebuild a full set of textures for a slot
        // that is not on screen, which is how paging a wall away grew memory on
        // every switch. Only indices the scheduler still owns are worth a look.
        // The recording sits one past the last camera, at `channel_count`
        // itself: it is still ours, and software-decoded recordings publish
        // their pictures here for this very loop to upload, so it must pass.
        let channel_count = self.scheduler.channel_count();
        for index in self.channels.keys().copied().collect::<Vec<_>>() {
            if index > channel_count {
                continue;
            }
            // A slot whose picture is coming from somewhere else - a recording
            // playing over the camera - is decoded but never drawn, and a
            // texture of it would be three megabytes a frame uploaded for
            // nobody. Its last one stays where it is, which is what the
            // viewport falls back to when the recording has nothing yet.
            if self.view_index(index) != index {
                self.surface_moments.remove(&index);
                continue;
            }
            let Some(frame) = self.manager.frames().latest(index) else {
                // No picture to upload, and a moment all the same: a session
                // that renders into a surface publishes what its picture is of
                // and hands nothing back. A seek waiting for it still ends on
                // it - see `Playback::pending`.
                let arrived = self.manager.frames().moment(index);
                // That moment is published again on *every* repaint, whether
                // the picture moved or not. Reporting each one re-runs the
                // arrival test against the frame the seek left: while steps
                // come faster than pictures, every new `pending` is answered
                // by that same old frame, the cursor goes back to where the
                // step began, and the strip jitters between the two. One
                // report per moment is enough - the next moment is the picture
                // that actually arrived.
                if self.surface_moments.get(&index) != Some(&arrived) {
                    self.surface_moments.insert(index, arrived);
                    self.picture_arrived(index, arrived);
                }
                continue;
            };
            let current = self.textures.get(&index).map(|entry| entry.sequence);
            if current == Some(frame.sequence) {
                continue;
            }
            self.video.upload(index, &frame);
            let Some(surface) = self.video.surface(index) else {
                continue;
            };
            self.textures.insert(
                index,
                ChannelTexture { sequence: frame.sequence, at: frame.at, surface },
            );
            // The moment the picture is of is what says where it has got to,
            // and it is what ends a seek's wait for the cursor to be let go of.
            // Read from the store rather than from the frame, because a picture
            // that goes to a surface has a moment and no frame at all. See
            // `Playback::pending`.
            let arrived = self.manager.frames().moment(index);
            self.surface_moments.insert(index, arrived);
            self.picture_arrived(index, arrived);
        }
        // A recording plays on a channel of its own, past the wall's slots, so
        // the loop above never reaches it: it is not one of `self.channels` and
        // its slot is not its index. It hands nothing back either - the codec
        // draws into its own surface - so the moment it publishes is the only
        // word on where the picture has got to. Without this the seek that
        // opened the recording never cleared, and the cursor and the clock
        // stayed on the moment it opened for as long as it played.
        let recording = self.playback.as_ref().map(|playback| playback.index);
        if let Some(index) = recording {
            let arrived = self.manager.frames().moment(index);
            if self.surface_moments.get(&index) != Some(&arrived) {
                self.surface_moments.insert(index, arrived);
                self.picture_arrived(index, arrived);
            }
        }
        self.video.flush();
    }

    /// Opens the file dialog for what the viewer pressed.
    ///
    /// The dialog is [`crate::app`]'s own: egui draws it inside this window, so
    /// there is no window of the desktop's to come up in front of the wall, no
    /// session for it to be started in, and nothing it can be left waiting on.
    /// What it answers is picked up by [`Self::poll_file_dialog`], which draws
    /// it while it is up.
    #[cfg(not(target_os = "android"))]
    fn ask_for_file(&mut self, job: FileJob) {
        // The press that answered the dialog, read again by the control it was
        // opened from. See [`Self::file_dialog_answered`].
        if self.file_dialog_answered {
            return;
        }
        match job {
            // Both directions use the viewer's own window. The native dialogs
            // it replaces are the two screens a remote could not reach at all,
            // and one window means one set of keys to learn. The name it starts
            // with says which of the two files it is: a sealed export carries a
            // `.seal` and one written in clear a `.json`, and the listing takes
            // both.
            FileJob::Export(passphrase) => self.export_with_picker(passphrase),
            FileJob::Import => self.import_with_picker(),
        }
    }

    /// Snapshot the global received-byte counter for the About page. Unlike
    /// summing each channel's published rate, one counter cannot be sampled
    /// out of phase with a session's two-second window, and a channel that
    /// closes between samples cannot leave a stale rate behind.
    fn update_network_traffic(&mut self) {
        let now = Instant::now();
        if self.network_traffic.samples.back()
            .is_some_and(|(at, _)| now.duration_since(*at) < NetworkTraffic::INTERVAL)
        {
            return;
        }
        let total_bytes = self.manager.stats().total_bytes();
        self.network_traffic.sample(now, total_bytes);
    }

    fn poll_events(&mut self, ctx: &egui::Context) {
        for event in self.manager.poll() {
            // A camera's answer, not a channel's: it is kept by address so that
            // a camera shown in two slots, or magnified twice, is asked once.
            if let StreamEvent::Talk { uri, route, .. } = &event {
                self.talk_route.insert(uri.clone(), *route);
                continue;
            }
            // A call that did not come up ends the call the interface thought it
            // had started: the bar goes back and the reason is said once.
            if let StreamEvent::CallFailed { reason, .. } = &event {
                let key = match reason {
                    CallFailure::NoBackChannel => "toast-talk-unavailable",
                    CallFailure::Unreachable => "toast-talk-failed",
                };
                self.flash(monitor_i18n::tr(key), ToastKind::Error);
                self.set_talking(false);
                continue;
            }
            let index = event.index();
            // A recording that reached a hole ends its session, and the picture
            // carries on at the next stretch: the box stops the playlist there
            // rather than serving what is past it. See
            // [`XgViewApp::recording_stopped`].
            //
            // A session that ends *with a reason* is the other kind of stop: the
            // box answered "nothing recorded at that moment", and no picture was
            // ever shown. The pipeline reports it as a finish so that a hole is
            // not drawn as a broken camera (see `pipeline::channel`), and the
            // reason is the only thing that tells the two apart - a clean finish
            // carries none.
            let stopped = finished_recording_stop(&event);
            self.channels.entry(index).or_default().apply(event);
            if let Some(nothing_there) = stopped {
                self.recording_stopped(index, nothing_there);
            }
        }

        while let Ok(event) = self.events_rx.try_recv() {
            let mut touched_config = false;
            let mut toast: Option<(String, ToastKind)> = None;
            match &event {
                BackgroundEvent::Imported(camera) => {
                    self.config.upsert_camera((**camera).clone());
                    touched_config = true;
                    toast = Some((
                        monitor_i18n::tr_args("toast-camera-added", &[("name", camera.name.clone().into())]),
                        ToastKind::Info,
                    ));
                }
                BackgroundEvent::ImportFailed { name, error } => {
                    toast = Some((
                        monitor_i18n::tr_args(
                            "toast-camera-import-failed",
                            &[("name", name.clone().into()), ("error", error.to_string().into())],
                        ),
                        ToastKind::Error,
                    ));
                }
                BackgroundEvent::SynologyDone(cameras) => {
                    // The cameras are listed in the dialog for the viewer to
                    // pick from, not imported on arrival - see `synology_tab`.
                    toast = Some((
                        monitor_i18n::tr_args(
                            "toast-synology-found",
                            &[("count", cameras.len().into())],
                        ),
                        ToastKind::Info,
                    ));
                }
                BackgroundEvent::SynologyFailed(error) => {
                    toast = Some((
                        monitor_i18n::tr_args("toast-synology-failed", &[("error", error.to_string().into())]),
                        ToastKind::Error,
                    ));
                }
                BackgroundEvent::FrigateDone(import) => {
                    // Listed in the dialog for the viewer to pick from, not
                    // imported on arrival - see `frigate_tab`.
                    toast = Some((
                        monitor_i18n::tr_args(
                            "toast-frigate-found",
                            &[("count", (import.cameras.len() + import.leftovers.len()).into())],
                        ),
                        ToastKind::Info,
                    ));
                }
                BackgroundEvent::FrigateFailed(error) => {
                    toast = Some((
                        monitor_i18n::tr_args("toast-frigate-failed", &[("error", error.to_string().into())]),
                        ToastKind::Error,
                    ));
                }
                BackgroundEvent::Go2rtcDone(import) => {
                    toast = Some((
                        monitor_i18n::tr_args("toast-go2rtc-found", &[("count", import.cameras.len().into())]),
                        ToastKind::Info,
                    ));
                }
                BackgroundEvent::PlaybackReady { channel, camera_id, origin, credentials, window, begin, playlist, segments, read } => {
                    // Only the answer to the question this picture is still
                    // waiting for belongs to it. A second press, an answer that
                    // arrived after the viewer left the picture, and one that
                    // came after the wait was given up are answers to a
                    // question that is no longer on the screen; the strip has
                    // gone back to its controls and an answer landing now would
                    // take the picture away from whoever is watching it.
                    // `playback_is_asking` owns the wait's clock and the
                    // picture it belongs to; the channel is the last half of
                    // "this answer is for that question".
                    let waiting = self.playback_is_asking()
                        && self.playback_asking.is_some_and(|(asked, _)| asked == *channel);
                    if waiting {
                        self.playback_asking = None;
                        match window {
                            Some(window) => self.start_playback(
                                ctx,
                                *channel,
                                Source {
                                    camera: camera_id.clone(),
                                    origin: origin.clone(),
                                    credentials: credentials.clone(),
                                },
                                *window,
                                *begin,
                                playlist.clone(),
                                segments.clone(),
                                *read,
                            ),
                            // The camera is there and its server answered; there is
                            // simply nothing recorded to play. Said once, and the
                            // viewport stays where it was. The bar's clock is in
                            // charge again - the question has been answered, and the
                            // answer was that there is nothing to see. The anchor
                            // goes with it: the row it named is the row that is
                            // being drawn, and it carries no way back into a
                            // recording that is not there.
                            None => {
                                self.tile_bar.release(Instant::now());
                                self.ring_anchor = None;
                                // No recording to open, so no ring to carry
                                // into one: the seat the wait held is the
                                // picture's to have back, the same as when an
                                // answer opens a recording without a ring.
                                self.release_the_waiting_seat();
                                self.flash(
                                    monitor_i18n::tr("toast-no-recording"),
                                    ToastKind::Error,
                                )
                            }
                        }
                    } else {
                        // The answer came, so that question is over even when
                        // the viewer has left the picture it was asked of:
                        // otherwise stepping back to the same channel would
                        // find a strip still waiting for an answer it has
                        // already had. An answer for another channel is not
                        // this question's, and leaves the newer one alone.
                        if self.playback_asking.is_some_and(|(asked, _)| asked == *channel) {
                            self.playback_asking = None;
                        }
                        tracing::debug!(
                            target: "xgview::app",
                            channel,
                            "a recording answered a question no longer asked"
                        );
                    }
                }
                BackgroundEvent::PlaylistReady { index, camera_id, window, served_window, at, playlist, gen } => {
                    match *gen {
                        // Read ahead of the finger: kept until a seek wants it.
                        None => {
                            self.range_arrived(
                                *index,
                                camera_id.clone(),
                                *window,
                                *served_window,
                                playlist.clone(),
                            );
                        }
                        // A seek's own answer, and only the newest seek's is
                        // played: an older one is a moment already left behind.
                        // Playback opens on the range actually served, which can
                        // be narrower than the one asked for when a wide request
                        // was refused.
                        Some(gen) if self.seek_is_current(gen) => {
                            self.start_seek(*index, camera_id.clone(), *served_window, *at, playlist.clone());
                        }
                        Some(_) => {}
                    }
                }
                BackgroundEvent::EventsReady { index, camera_id, from, to, events } => {
                    self.events_arrived(*index, camera_id.clone(), *from, *to, events.clone());
                }
                BackgroundEvent::DaysReady { index, camera_id, days } => {
                    self.days_arrived(*index, camera_id.clone(), days.clone());
                }
                BackgroundEvent::SegmentsReady { index, camera_id, from, to, segments } => {
                    self.segments_arrived(
                        *index,
                        camera_id.clone(),
                        *from,
                        *to,
                        segments.clone(),
                    );
                }
                // A failed read says nothing new: keep the last answer so a
                // network blink does not turn a recording camera grey.
                BackgroundEvent::RecordingStatus {
                    camera_id,
                    active: Some(active),
                } => {
                    self.recording.insert(camera_id.clone(), *active);
                }
                // A failed read leaves the last answer untouched.
                BackgroundEvent::RecordingStatus { active: None, .. } => {}
                BackgroundEvent::Go2rtcFailed(error) => {
                    toast = Some((
                        monitor_i18n::tr_args("toast-go2rtc-failed", &[("error", error.to_string().into())]),
                        ToastKind::Error,
                    ));
                }
                BackgroundEvent::DiscoveryDone(report) => {
                    // The devices are listed in the dialog for the viewer to
                    // pick from, not imported on arrival - see `onvif_tab`.
                    toast = Some((
                        monitor_i18n::tr_args(
                            "toast-discovery-found",
                            &[
                                ("devices", report.devices.len().into()),
                                ("ports", report.port_hits.len().into()),
                            ],
                        ),
                        ToastKind::Info,
                    ));
                }
                BackgroundEvent::DiscoveryFailed(error) => {
                    toast = Some((
                        monitor_i18n::tr_args("toast-discovery-failed", &[("error", error.to_string().into())]),
                        ToastKind::Error,
                    ));
                }
                BackgroundEvent::DownloadProgress { id, progress } => {
                    // Drained on every frame, not only while playback is open:
                    // the clip keeps arriving after the viewer leaves it.
                    self.download.note_progress(*id, *progress);
                }
                BackgroundEvent::DownloadDone { id, path } => {
                    if self.download.finish_done(*id, path.clone()) {
                        tracing::info!(target: "xgview::app", path = %path, "the clip was saved");
                        toast = Some((
                            monitor_i18n::tr_args("toast-download-done", &[("path", path.clone().into())]),
                            ToastKind::Info,
                        ));
                    }
                }
                BackgroundEvent::DownloadFailed { id, reason }
                    if self.download.finish_failed(*id, reason.clone()) => {
                        tracing::warn!(target: "xgview::app", reason = %reason, "the clip could not be saved");
                        toast = Some((
                            monitor_i18n::tr_args(
                                "toast-download-failed",
                                &[("error", reason.clone().into())],
                            ),
                            ToastKind::Error,
                        ));
                    }
                _ => {}
            }
            self.discovery.apply(event);
            if touched_config {
                self.needs_sync = true;
                self.mark_dirty();
            }
            if let Some((text, kind)) = toast {
                self.flash(text, kind);
            }
        }

        // The periodic numbers are kept rather than delivered, so they are read
        // here rather than drained: a repaint that never happened - the app in
        // the background, the window covered - leaves one sample per channel
        // waiting, not a queue of them. Read after the events, so that a sample
        // taken by the session that has just ended cannot be applied over the
        // state its ending set.
        let stats = self.manager.stats().clone();
        for (index, channel) in self.channels.iter_mut() {
            if let Some(entry) = stats.latest(*index) {
                channel.apply_stats(entry.sequence, &entry.stats);
            }
        }
    }

    // ---------------------------------------------------------------- update

    fn advance_animations(&mut self, ctx: &egui::Context) {
        let dt = ctx.input(|input| input.stable_dt).clamp(0.0, 0.05);
        Self::settle_slide(&mut self.slide, dt);
        // A window turns its own pages, and a turn is the same slide the wall
        // makes - so every window's slide has to be settled too. Left to the
        // wall's alone, a window's page turn stopped one page short of arriving:
        // the incoming page was drawn a whole page away for ever, and what the
        // window showed was the page it had just left.
        for window in &mut self.windows {
            window.settle_animations(dt);
        }
        self.blackout.advance(dt);
    }

    /// Brings one slide to rest: the finger's own displacement first, then the
    /// page's.
    fn settle_slide(slide: &mut Slide, dt: f32) {
        if !slide.dragging && slide.drag != 0.0 {
            slide.drag *= 1.0 - (dt * 16.0).min(1.0);
            if slide.drag.abs() < 0.5 {
                slide.drag = 0.0;
            }
        }
        if slide.offset != 0.0 {
            slide.offset -= slide.offset * (dt * 11.0).min(1.0);
            if slide.offset.abs() < 0.002 {
                slide.offset = 0.0;
                slide.outgoing = None;
            }
        }
    }

    /// Settles whether the wall is blank on this frame, and keeps the rest of
    /// the program out of the way while it is.
    fn update_blackout(&mut self, ctx: &egui::Context) {
        // The start-up keypad owns the streams and the input for as long as it
        // is up. Letting the blank run here would undo the parking done in
        // `new`, and its `events.clear` would swallow the PIN's digits.
        if self.startup_locked {
            return;
        }
        // Asked on every frame, blank or not: a wall minimized under a blank has
        // to stay parked when the blank ends.
        let paused = self.update_minimized_pause(ctx);
        let mut on = self.blackout.evaluate(&self.config.blackout, self.time);
        if on && self.blackout.notice_input(ctx, self.time) {
            // Input asks for the wall back, and how long it stays back is the
            // schedule's own setting: the wall is not simply left visible, and
            // it is not taken away again a second later either.
            on = false;
        }
        // The streams follow the blank exactly. It is asked of the scheduler
        // rather than done to the channels, so they are parked the way a page
        // turn parks them, and the same diff brings back what the grid is
        // showing once the blank ends.
        if self.scheduler.set_suspended(on || paused) {
            self.needs_sync = true;
        }
        if self.blackout_on != on {
            self.blackout_on = on;
            tracing::info!(
                target: "xgview::blackout",
                blank = on,
                channels_parked = self.scheduler.is_suspended(),
                "the wall's blank changed"
            );
            self.apply_power_for_blackout();
        }
        if on {
            // The magnified viewport's bar is part of the picture the blank
            // covers, and a control that cannot be seen must not be the one the
            // next press lands on.
            self.tile_bar.hide();
            // Nothing behind the blank may act on this frame's input: a click
            // aimed at a black screen must not press a button that cannot be
            // seen, and the pointer should not be there to aim with either.
            ctx.input_mut(|input| input.events.clear());
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }
    }

    /// Whether the streams are paused because nobody can see the wall.
    ///
    /// Every window has to be minimized: they show the same channels, and one
    /// that is still up would freeze with the wall. A viewer who is listening or
    /// talking has not left, so neither is cut off.
    fn update_minimized_pause(&mut self, ctx: &egui::Context) -> bool {
        use crate::minimized::{all_minimized, is_minimized, supported, Change, GRACE_SECS};
        let wanted = supported()
            && all_minimized(
                ctx.input(|input| is_minimized(input.viewport())),
                self.windows.iter().map(|window| window.minimized),
            )
            && !self.someone_is_listening();
        let change = self.minimized.update(wanted, self.time, GRACE_SECS);
        let paused = self.minimized.is_paused();
        if change != Change::None {
            tracing::info!(target: "xgview::gui", paused, "the pause while minimized changed");
        }
        // On every paused frame and on the one that ends it, not only on the
        // first: suspending is asynchronous, and a frame or a state still on its
        // way from the old session would put the picture back.
        if paused || change == Change::Resumed {
            self.drop_camera_pictures();
        }
        paused
    }

    /// Lets go of every camera's last picture and of what its tile says about
    /// it. The recording's channel lies past the cameras and is left alone.
    fn drop_camera_pictures(&mut self) {
        let cameras = self.scheduler.channel_count();
        for (index, channel) in &mut self.channels {
            if *index < cameras {
                channel.park();
            }
        }
        for index in 0..cameras {
            self.manager.frames().clear_picture(index);
            if self.textures.remove(&index).is_some() {
                self.video.release(index);
            }
        }
    }

    /// Keeps the start-up keypad the only thing the input can reach.
    ///
    /// A pointer press behind the keypad would land on a control that is not
    /// drawn, so pointer events are dropped. The digits stay: they are how the
    /// keypad is answered. Back and Esc are the one way out before the PIN has
    /// been given, and they go through `arm_exit` - the same two-press question
    /// the wall asks on Android, so a stray press cannot close the program.
    fn startup_lock_input(&mut self, ctx: &egui::Context) {
        let back = ctx.input_mut(|input| {
            let mut pressed = false;
            input.events.retain(|event| match event {
                egui::Event::PointerButton { .. }
                | egui::Event::PointerMoved(_)
                | egui::Event::MouseWheel { .. } => false,
                egui::Event::Key { key: Key::Escape | Key::BrowserBack, pressed: true, .. } => {
                    pressed = true;
                    false
                }
                _ => true,
            });
            pressed
        });
        // The cursor stays visible: the keypad is a pointer target, and the
        // viewer needs to see where a click will land. Only the keys that can
        // act behind the keypad are taken; Back/Esc go to the exit timer and
        // everything else - digits, arrows, Backspace, Enter - is left for
        // `handle_keys_on` to spend on the prompt.
        if back {
            self.arm_exit(ctx);
        }
    }

    /// Asks for what the settings imply, and for what the blank needs on top.
    ///
    /// A blank wall is normally a reason to keep the display awake that the
    /// viewer did not choose: a screen that goes black and is then powered
    /// down is the state this feature exists to avoid. The one exception is
    /// the viewer asking for the display to be switched off as part of the
    /// blank. That reverses the order of operations, because a "keep the
    /// screen on" assertion and an explicit power-off cannot both be held:
    ///
    ///   - going dark: drop the display assertion first (the system one stays),
    ///     then ask the display to switch off;
    ///   - coming back: light the display first, then restore the assertions.
    ///
    /// The whole thing is idempotent: it is called on every blank transition,
    /// on a settings change and on an import, and only acts on a real change.
    fn apply_power_for_blackout(&mut self) {
        let blackout = self.blackout_on;
        let want_off = blackout
            && self.config.blackout.power_off_display
            && monitor_core::display_off::supported();
        let was_off = monitor_core::display_off::status().off;

        if want_off && !was_off {
            // Leave the screen alone long enough to switch it off: on Windows
            // and macOS the display assertion would otherwise keep the explicit
            // power-off from taking effect. The system assertion stays.
            self.apply_power_plain(true, false);
            if let Err(err) = monitor_core::display_off::set(true) {
                tracing::warn!(target: "xgview::blackout", %err, "cannot switch the display off");
                // The screen is still on, so the assertions must go back to
                // what a visible wall needs.
                self.apply_power_plain(self.config.prevent_sleep || blackout, true);
            } else {
                tracing::info!(target: "xgview::blackout", "display switched off for the blank");
            }
        } else if !want_off && was_off {
            // The reverse order: a screen that is still dark must be lit before
            // anything claims to keep it on.
            if let Err(err) = monitor_core::display_off::set(false) {
                tracing::warn!(target: "xgview::blackout", %err, "cannot switch the display back on");
            }
            let prevent_sleep = self.config.prevent_sleep || blackout;
            let keep_screen_on = self.config.keep_screen_on || blackout;
            self.apply_power_plain(prevent_sleep, keep_screen_on);
        } else {
            let prevent_sleep = self.config.prevent_sleep || blackout;
            let keep_screen_on = self.config.keep_screen_on || blackout;
            self.apply_power_plain(prevent_sleep, keep_screen_on);
        }
        self.power = power::status();
    }

    /// The power half on its own, without the display switch.
    fn apply_power_plain(&self, prevent_sleep: bool, keep_screen_on: bool) {
        if !power::is_supported() {
            return;
        }
        if let Err(err) = power::apply(prevent_sleep, keep_screen_on) {
            tracing::warn!(target: "xgview::power", %err, "cannot hold the machine awake");
        }
    }

    /// Keeps the persisted interface zoom and egui's live zoom in step.
    ///
    /// egui owns the live value: its own Ctrl/+/-/0 shortcuts change it at the
    /// end of a pass without telling us. The first frame goes the other way -
    /// the document's saved size is handed to egui - and from then on a
    /// difference means a shortcut was used, so the new size is written back.
    /// The direction is latched rather than guessed from which side changed:
    /// `set_zoom_factor` only takes effect at the start of the next pass, so a
    /// frame or two can pass with the two values still apart.
    ///
    /// Android used to carry its *display density* in this channel via
    /// `set_pixels_per_point`, so a saved scale overwrote the density and
    /// desynced the wall. The surface path now feeds density as
    /// `native_pixels_per_point` instead, leaving `zoom_factor` free - the
    /// same arrangement eframe has on the desktop - so one rule serves every
    /// platform. See `priv/docs/android-ui-zoom-plan.md`.
    fn sync_zoom(&mut self, ctx: &egui::Context) {
        const EPS: f32 = 0.001;
        let live = ctx.zoom_factor();
        let saved = self.config.ui_zoom;
        if (live - saved).abs() <= EPS {
            self.zoom_restored = true;
            return;
        }
        // An import replaces the whole document, including its zoom. The
        // imported size has to be pushed into egui the way the start-up size
        // is, not mistaken for a shortcut and overwritten with the old live
        // value. `accept_zoom` is set by the import path for exactly this.
        if self.accept_zoom {
            self.accept_zoom = false;
            self.zoom_restored = false;
            ctx.set_zoom_factor(saved);
            return;
        }
        if self.zoom_restored {
            // A shortcut moved the live zoom. egui allows 20-500%, wider than
            // the slider: bring both sides back inside our span, so the thumb,
            // the actual scale and the saved value never disagree. When the
            // clamped value is already stored there is nothing to save - only
            // the live zoom has to be pulled back to the edge.
            let accepted = live.clamp(UI_ZOOM_MIN, UI_ZOOM_MAX);
            if (accepted - saved).abs() > EPS {
                self.config.ui_zoom = accepted;
                self.mark_dirty();
            }
            if (accepted - live).abs() > EPS {
                ctx.set_zoom_factor(accepted);
            }
        } else {
            ctx.set_zoom_factor(saved);
        }
    }

    fn needs_animation(&self) -> bool {
        // The mark breathes, so a blank wall is never still.
        if self.blackout_on {
            return true;
        }
        if self.slide.is_animating() || self.discovery.running || self.discovery.synology_busy {
            return true;
        }
        // A window's page turn settles on its own clock, and the wall is what
        // repaints it: without this the slide would be drawn once and then wait
        // for the next picture to move it.
        if self.windows.iter().any(|window| window.is_animating()) {
            return true;
        }
        // A channel that is live keeps repainting: the pictures arrive on the
        // pipeline threads and only the repaint loop turns them into textures.
        if self.channels.values().any(|channel| channel.state.is_live()) {
            return true;
        }
        let live = self.scheduler.current().map(|schedule| schedule.live().count()).unwrap_or(0);
        self.channels.values().filter(|channel| channel.state.is_live()).count() < live
    }

    // --------------------------------------------------------------- drawing

    /// Applies the two power switches and records what the platform did with
    /// them.
    ///
    /// Returns whether the configuration changed - which is to say whether the
    /// panel has something to save. A request the machine refused still changed
    /// the setting the viewer asked for; what went wrong is reported through
    /// `power.error`, under the switches.
    fn apply_power(&mut self, prevent_sleep: bool, keep_screen_on: bool) -> bool {
        self.config.prevent_sleep = prevent_sleep;
        self.config.keep_screen_on = keep_screen_on;
        if let Err(err) = power::apply(prevent_sleep, keep_screen_on) {
            self.flash(
                monitor_i18n::tr_args("settings-power-failed", &[("error", err.to_string().into())]),
                ToastKind::Error,
            );
        }
        // Read back rather than assumed: the request may have been refused, and
        // what the panel says is held should be what is held.
        self.power = power::status();
        true
    }

    /// What the export / import pair does. The desktop picks files with its own
    /// window; Android writes its export into a fixed public folder and walks
    /// that same folder for an import, and says so. See [`Self::ask_for_file`].
    #[cfg(not(target_os = "android"))]
    fn import_hint(&self) -> String {
        monitor_i18n::tr("about-import-hint")
    }

    /// Says what an import of `count` cameras did, naming the file it came
    /// from: the dialog this platform opens hands over a path, so there is
    /// always one to name.
    #[cfg(not(target_os = "android"))]
    fn say_imported(&mut self, count: usize, origin: &Path) {
        self.flash(
            monitor_i18n::tr_args(
                "toast-imported",
                &[("count", count.into()), ("path", origin.display().to_string().into())],
            ),
            ToastKind::Info,
        );
    }

}

/// A clock field for a blackout time, reporting whether it was changed.
///
/// A `DragValue` in the shape [`controls::drag_value`] gives the other tabs -
/// the same navigation entry, the same Left/Right stepping, the same trick of
/// applying the step before the widget runs - with the clock's own formatting on
/// top: the value is a minute of the day, it reads as `HH:MM`, and typing
/// `07:00` into it is what anyone would try.
fn clock_field(nav: &mut crate::nav::Nav, ui: &mut egui::Ui, minutes: &mut u16) -> bool {
    let id = ui.next_auto_id();
    let steps = f64::from(nav.value_step());
    let mut value = f64::from(*minutes);
    if steps != 0.0 && ui.memory(|memory| memory.has_focus(id)) {
        value = (value + steps * 5.0).clamp(0.0, 1439.0);
        // The focused field is showing a text buffer of its own rather than the
        // value behind it, so the step would otherwise be invisible until the
        // focus left - the tab had to be left and come back to see it. Clearing
        // the buffer makes it regenerate the text from the new value in this
        // frame. This is the second half of the trick, not an extra: see the
        // note on `controls::drag_value`, which does the same.
        ui.data_mut(|data| data.remove_temp::<String>(id));
    }
    let response = ui.add(
        egui::DragValue::new(&mut value)
            .range(0.0..=1439.0)
            .speed(5.0)
            .custom_formatter(|value, _| {
                monitor_core::blackout::format_clock(value.round().clamp(0.0, 1439.0) as u16)
            })
            .custom_parser(|text| monitor_core::blackout::parse_clock(text).map(f64::from)),
    );
    nav.item_kind(crate::nav::Kind::DragValue, &response);
    let changed = response.changed() || value != f64::from(*minutes);
    if changed {
        *minutes = value.round().clamp(0.0, 1439.0) as u16;
    }
    changed
}

impl XgViewApp {
    /// Draws one frame.
    ///
    /// This is the whole of what a frame is, and it is an inherent method rather
    /// than the `eframe::App` one because two things drive it: eframe on the
    /// desktop, and - on Android - the loop in `crate::android_surface`, which
    /// owns a `SurfaceView`'s surface instead of an activity window.
    ///
    /// Teaches the frame store to wake this wall when a picture lands, on the
    /// views where that is worth a repaint per picture. The two front ends are
    /// woken differently: the Android loop waits on a condition variable of its
    /// own and only a call to `wake` cuts that wait short, while an egui context
    /// in either front end repaints when asked directly. See
    /// [`FrameStore::set_wake`].
    fn paint_on_the_stream(&self, ctx: &egui::Context) {
        if !self.wants_frame_paced_repaint() {
            // A grid keeps the timer it always had. Leaning on it again is not
            // an optimisation to be measured later: it is the difference
            // between 78% and 113% of a four core box on a ten camera wall,
            // measured on this project's own N5095 (`priv/docs/grid-cpu-cost.md`
            // §10), for a screen that can only show sixty of the two hundred
            // pictures a second that arrive.
            self.manager.frames().clear_wake();
            return;
        }
        #[cfg(target_os = "android")]
        let waker: Arc<dyn Fn() + Send + Sync> = {
            // The Android loop waits on a condition variable of its own and an
            // egui context cannot cut that wait short, so the context is not
            // the way to reach it here.
            let _ = ctx;
            Arc::new(crate::android_surface::wake)
        };
        #[cfg(not(target_os = "android"))]
        let waker: Arc<dyn Fn() + Send + Sync> = {
            let ctx = ctx.clone();
            Arc::new(move || ctx.request_repaint())
        };
        self.manager.frames().set_wake(waker);
    }

    /// Whether the view shows one picture large - a magnified camera or a
    /// replay - rather than a wall of them.
    ///
    /// The distinction matters twice: these are the views painted on every
    /// refresh, and they are the ones the waker is installed for whatever the
    /// wall's size.
    fn paints_one_picture(&self) -> bool {
        self.any_zoomed() || self.playback.is_some()
    }

    /// Whether a view is painted on the stream's clock rather than on
    /// [`LIVE_REPAINT`].
    ///
    /// A magnified picture and a replay are one large picture each, painted for
    /// as many cameras as there are - one. The wall shows up to
    /// [`FRAME_PACED_TILES`] of them the same way; past that the timer is the
    /// cheaper answer, because its twenty-five repaints a second already cover
    /// the pictures these cameras send and the extra ones a waker asks for draw
    /// what the last one drew.
    fn wants_frame_paced_repaint(&self) -> bool {
        if self.paints_one_picture() {
            return true;
        }
        let live = self.scheduler.current().map_or(0, |schedule| schedule.live().count());
        live <= FRAME_PACED_TILES
    }

    /// The cursor belongs to the gesture, not to one viewport. egui keeps
    /// `cursor_icon` in each viewport's `PlatformOutput` across frames, and on
    /// macOS the system cursor is global: one viewport left holding `Grabbing`
    /// writes the hand back every time it repaints, long after the swap ended.
    /// Both the wall's `frame` and every secondary viewport callback therefore
    /// answer from this one shared state, so whichever viewport paints last -
    /// and whichever one outlives the drag - restores the arrow.
    /// Widgets and the hidden-bar path may override it later in the frame.
    pub(super) fn swap_cursor(&self, ctx: &egui::Context) {
        ctx.set_cursor_icon(if self.swap_drag.as_ref().is_some_and(|drag| drag.active) {
            egui::CursorIcon::Grabbing
        } else {
            egui::CursorIcon::Default
        });
    }

    pub fn frame(&mut self, ctx: &egui::Context) {
        self.zoom_live = crate::zoom_or_one(ctx.zoom_factor());
        self.swap_cursor(ctx);
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(session) = self.media_souvlaki.as_mut() {
            let playing = self.playback.is_some();
            if self.media_souvlaki_playing != Some(playing) {
                session.set_playing(playing);
                self.media_souvlaki_playing = Some(playing);
            }
        }
        self.sync_zoom(ctx);
        // The wall paints when a picture lands rather than on a timer. A twelve
        // frame stream is eighty-three milliseconds a frame, and the
        // forty-millisecond timer the wall runs on otherwise shows each picture
        // for two of those waits or for three by turns - a rhythm the eye reads
        // as stutter even when the pictures themselves were placed perfectly.
        // Reinstalled every frame because it is one lock and one clone, and
        // because a context that was rebuilt would otherwise leave the store
        // waking a dead one.
        self.paint_on_the_stream(ctx);
        let start = self.begin_frame(ctx);
        // Before anything asks whether the picture is on its own layer: a step
        // to another camera has to be noticed in the same frame it happens.
        self.track_surface_picture();
        self.pump_background(ctx);
        self.pump_media(ctx);
        self.collect_events(ctx);
        // One pointer for the whole frame. The wall and each secondary window
        // paint in turn; sampling in each viewport's draw pass left the ones
        // painted earlier with an older position, which is read as the dragged
        // thumbnail sliding away from the cursor. Only pay for a native query
        // while a drag is actually in flight.
        self.swap_pointer = self
            .swap_drag
            .is_some()
            .then(crate::displays::pointer)
            .flatten();
        // The strip a recording draws is kept as wide as it is drawn here,
        // rather than only where the viewer moves it: a read that ended in
        // nothing or in a failure left it short until the next drag. See
        // `XgViewApp::read_strip`.
        self.read_strip(ctx);
        let focus_before = self.route_keys(ctx);
        // The ring the last switch anchored: put on the control it names, if the
        // row being drawn carries it. See [`XgViewApp::place_the_anchored_ring`].
        // This is the wall's context: the strip lives in the window's viewport
        // while a window holds the zoom, and a focus requested here would land
        // on a widget this context never drew. The window places its own ring
        // while it paints - see `draw_windows`.
        if self.wall_draws_tile_bar() {
            self.place_the_anchored_ring(ctx);
        }
        // The picker is drawn here rather than with the file dialog at the top
        // of the frame: `route_keys` starts the navigation layer, and its rows
        // have to be registered after that or the arrows would have no listing
        // to walk. Both jobs walk the same window - an export names the file it
        // writes in the field at its foot, an import takes one off the listing -
        // so it is up whenever a job is, not only for an import. What it
        // answers is still in hand before the wall is drawn. See
        // `poll_file_dialog`.
        if self.file_job.is_some() {
            self.draw_file_picker(ctx);
        }
        if !self.startup_locked {
            self.draw_chrome(ctx);
        }
        self.draw_wall(ctx);
        // A display that was still answering when the wall started has a few
        // seconds to turn up, and a window that had to be placed without it is
        // moved once it does.
        self.settle_windows();
        // The wall's other windows paint into viewports of their own. Drawn
        // after the wall so the wall has laid itself out - a new window is
        // placed relative to it - and so a press on the wall is answered before
        // another window can take the pointer.
        self.draw_windows(ctx);
        // Where the windows stand, written on its own clock: a drag reports a
        // new rectangle every frame, and only the last one matters.
        self.persist_windows();
        self.end_frame(ctx, start, focus_before);
    }
}

impl eframe::App for XgViewApp {
    /// The colour the frame is cleared to, on the paths that go through eframe.
    ///
    /// Transparent while a magnified picture is being scanned out of a surface
    /// under this window: wherever the wall paints nothing, the picture is what
    /// shows. Every other frame clears to the wall's own background - the colour
    /// its panels paint, rather than eframe's own default of `12, 12, 12` at
    /// alpha 180, which is a near-black that belonged to no wall.
    ///
    /// The Android loop in `crate::android_surface` does not ask this - it owns
    /// its render pass and clears to its own colour - so on a television this is
    /// the desktop's answer only, and `picture_on_layer` is false off Android, so
    /// the transparent branch cannot be reached there.
    ///
    /// **Opaque on purpose.** `native_options` builds an opaque window, so alpha
    /// is unused; a window that ever asks for `with_transparent` needs this
    /// method back at eframe's default, or the desktop becomes opaque again with
    /// nothing gained.
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        if self.picture_on_layer() {
            return [0.0, 0.0, 0.0, 0.0];
        }
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.zoom_live = crate::zoom_or_one(ctx.zoom_factor());
        // The window's X is an exit `quit()` never sees. It is read here rather
        // than in `on_exit` because that method's signature is the renderer's,
        // not this view's: with eframe's `glow` feature it takes a glow context
        // and without it takes nothing, and this crate enables glow on the
        // desktop only. `close_requested()` arrives before either goes away, so
        // one line covers both. A `.part` left behind is swept on the next
        // start; what this buys is the task being stopped while the process is
        // still whole.
        if ctx.input(|input| input.viewport().close_requested()) {
            self.download.cancel();
            // The window memory is written while the process is still whole:
            // the platform's own exit runs no destructor here.
            self.flush_windows();
        }
        // Where the wall stands on the desktop, for the windows opened from it:
        // a new window is placed beside it rather than on top of it.
        self.main_rect = ctx.input(|input| input.viewport().inner_rect);
        self.main_ppp = ctx.pixels_per_point();
        // Sample the main window's remembered geometry at the start of the
        // frame, before the settings panel draws its live size and place: the
        // line under the checkbox shows this frame's reading, not last
        // frame's. Displays are refreshed here too so a window moved to
        // another screen is recorded against the right one.
        self.refresh_screens_periodically();
        self.apply_startup_maximize(ctx);
        self.sample_main_memory(ctx);
        // Which window the remote is talking to. A pointer and the keyboard land
        // on the window the system has in front by themselves; this is for the
        // events that carry no window of their own. Focus on the wall answers
        // for the wall, and focus on nothing at all - the viewer switched to
        // another program - keeps the last answer, so a remote does not fall
        // back to the wall the moment the pointer leaves.
        if ctx.input(|input| input.viewport().focused.unwrap_or(false)) {
            self.active_view = None;
        }
        #[cfg(any(windows, target_os = "macos"))]
        if self.media_souvlaki.is_none() {
            // The window handle only exists once a frame has been laid out;
            // try again on the next frame if this one has none yet.
            #[cfg(target_os = "windows")]
            let hwnd = {
                use raw_window_handle::HasWindowHandle;
                _frame
                .window_handle()
                .ok()
                .and_then(|handle| match handle.as_raw() {
                    raw_window_handle::RawWindowHandle::Win32(win) => {
                        Some(win.hwnd.get() as *mut std::ffi::c_void)
                    }
                    _ => None,
                })
            };
            #[cfg(not(target_os = "windows"))]
            let hwnd = None;
            // souvlaki's Windows backend `expect`s an HWND; passing None would
            // panic instead of degrading. Try again on a later frame. macOS
            // needs no handle, so it opens unconditionally.
            #[cfg(target_os = "windows")]
            let has_handle = hwnd.is_some();
            #[cfg(not(target_os = "windows"))]
            let has_handle = true;
            if has_handle {
                match crate::media_souvlaki::Souvlaki::new(hwnd, self.media_tx.clone()) {
                    Ok(session) => {
                        self.media_souvlaki = Some(session);
                        self.media_souvlaki_playing = None;
                    }
                    Err(err) => {
                        tracing::warn!(target: "xgview::media", %err, "cannot open the system media controls");
                    }
                }
            }
        }
        self.frame(ctx);
    }
}
/// What the frame's beginning read and its end will need.
///
/// The three values `update` used to carry from its first line to its last: the
/// clock the frame is measured by, whether the bars were up as it began, and
/// where the wall's cursor stood. The ring is drawn against the last two, which
/// is why they cannot simply be read at the end - by then the frame has moved
/// both.
struct FrameStart {
    /// `None` unless `XGVIEW_FRAME_MS` asks for the frame to be measured.
    clock: Option<Instant>,
    /// Whether the top and bottom bars were on screen as the frame began.
    bars_was_up: bool,
    /// The wall's cursor as the frame began: the page, and the focused channel.
    cursor_was: (usize, Option<usize>),
}

impl XgViewApp {
    /// The keys, and the focus they leave behind.
    ///
    /// The navigation layer starts its frame here - the layout it collects while
    /// the widgets are drawn below is the one the next frame's arrows read - and
    /// the keys are handed out against that layer. Where they leave the focus is
    /// read once they are done, because a value control confirms with Enter and
    /// gives the focus up as it is drawn, and the form passes it on.
    fn route_keys(&mut self, ctx: &egui::Context) -> Option<Id> {
        // The navigation layer starts its frame here: the layout it collects
        // while the widgets are drawn below becomes the one the next frame's
        // arrows read. The keys handed out just above used the previous one.
        self.nav.begin();
        // The next control of a form was chosen after it had been drawn, so the
        // scroll it asked for is armed now: the frame it is drawn in.
        if let Some(next) = self.reveal_next.remove(&None) {
            self.nav.arm_reveal(next);
        }
        // Every focus answer - the hand-back to the button that opened a
        // panel and the answers queued from another surface - lands here,
        // before anything this frame has a chance to move it.
        self.apply_focus(Surface::wall(ctx));
        // The confirm key that opened a window is still in flight for a frame
        // or two: taken out before any control is drawn, so it cannot land on
        // the one the window has just put under the focus. Both spellings -
        // egui turns either into a click on a focused widget.
        if self.swallow_confirm > 0 {
            self.swallow_confirm -= 1;
            ctx.input_mut(|i| input::consume_any(i, &input::CONFIRM_KEYS));
        }
        // While the wall is blank the keys belong to it: `update_blackout` has
        // already emptied the queue, and skipping this stops a held modifier
        // from being read as a shortcut.
        //
        // The start-up keypad is different: it is still an open PIN prompt,
        // and `handle_keys_on` begins by owning every key while one is up -
        // digits, arrows, Backspace, Enter. `startup_lock_input` has already
        // taken the pointer events and the Back/Esc pair, so letting this run
        // hands the rest to the keypad and nothing reaches the wall behind it.
        if !self.blackout_on {
            self.handle_keys_on(Surface::wall(ctx));
        }
        // The reorder mode belongs to the Cameras tab: leaving the tab, or the
        // panel, drops the arrangement that was being previewed. The focus is
        // not sent back - the control it would return to is leaving too.
        if self.reorder.is_some()
            && (!self.show_settings || self.settings_tab != SettingsTab::Cameras)
        {
            self.reorder = None;
            self.reorder_focus = false;
        }
        // Who holds the focus as the frame is drawn. A value control confirms
        // with Enter and gives the focus up while it is drawn, and the form
        // hands it on - see the anchor at the end of the frame.
        let focus_before = ctx.memory(|memory| memory.focused());
        self.gate_focus_before = focus_before;
        self.advance_animations(ctx);
        self.settle_zoom_park();
        self.sync();
        self.upload_frames();

        // Rebuilt as the frame is drawn: a control that is gone has no name to
        // offer the status line. See `focus_names`.
        self.focus_names.clear();
        focus_before
    }

    /// Reads the state the frame is drawn against, before anything is.
    ///
    /// The blank is settled here too, and before any widget can read the input
    /// queue: what is behind the black must not answer the press that takes the
    /// wall out of it.
    fn begin_frame(&mut self, ctx: &egui::Context) -> FrameStart {
        // The strip under the magnified bar is drawn by the wall, and the end of
        // the frame needs to know whether it was: it is the one focus kept that
        // the navigation layer does not own.
        self.timeline_shown = false;
        // The frame is timed from here to the end of it, and only when
        // `XGVIEW_FRAME_MS` asks: `start` reads a clock, which is cheap, but the
        // `Option` in front of it is cheaper and the default is that nobody is
        // asking. See `crate::frame`.
        let frame_start = self.frame_clock.as_ref().map(crate::frame::FrameClock::start);
        // Portrait is for watching: the settings panel and the layout picker are
        // built for landscape and do not fit, so they are never up while the
        // wall stands upright. Close them if the wall was turned with them open.
        if self.is_portrait() {
            self.show_settings = false;
            self.layout_picker.close();
        }
        // Tell the activity which way to stand, once per change. A no-op on the
        // other platforms, which have no orientation to ask for.
        #[cfg(target_os = "android")]
        crate::android::set_orientation(self.is_portrait());
        // The activity came back to the foreground: retry every channel that is
        // waiting out a backoff, rather than let it spend the delay the
        // background grew. Android only - it is the only platform whose process
        // is suspended and resumed this way.
        #[cfg(target_os = "android")]
        if crate::android::take_resume() {
            self.manager.wake();
        }
        // Whether the bars were up as the last frame left them, read before
        // anything this frame can move them. The focus ring compares it with
        // what the frame leaves behind, at the end of the frame: full screen is
        // entered from a key, from the toolbar's own button and from the Display
        // tab's checkbox alike, and the last two do it while the frame is being
        // drawn. See `ring_follows_bars`.
        let bars_was_up = self.chrome.visible;
        // The wall's cursor as the last frame left it, read with it: the ring is
        // taken down when it moves without the viewer aiming - a page turned this
        // frame, a layout that shrinks under the focus, or an arrow that walked
        // off the edge of the wall (which is aiming, so that one keeps it). See
        // `ring_follows_cursor`.
        let cursor_was = (self.scheduler.page(), self.scheduler.focus());
        self.ring_aimed = false;
        self.time = ctx.input(|input| input.time);

        // Settled before anything else is drawn: whether the wall is blank
        // decides what the rest of the frame does, and the input that asks for
        // it back has to be out of the queue before a widget can read it - one
        // click must not both wake the wall and press whatever is behind the
        // black.
        self.update_blackout(ctx);

        // Behind the start-up keypad nothing else may act: a pointer press
        // must not reach a control that is not drawn, and the only keys that
        // get out are a pair of Back/Esc presses to leave the program. The
        // digits themselves stay in the queue for the keypad to read.
        if self.startup_locked {
            self.startup_lock_input(ctx);
        }

        // The magnified viewport's bar belongs to one picture, and to a wall on
        // which nothing else is open: anything that takes that away - the way
        // back to the grid, a step to the next channel, the blank, a panel over
        // the wall - takes the bar with it. The step and the two zooms also
        // close it where they happen; this is the net under all of them.
        //
        // A call is the exception, and the reason it is written here: the
        // microphone being open has to stay on screen, so a panel opening over
        // the wall leaves the bar where it is. It is drawn beside the panel, not
        // over it, and the focus goes with the panel - see the focus hand-off
        // below.
        //
        // What the focus is doing is not part of it. The bar takes the focus
        // itself, and an arrow, a press on the picture or a frame in which egui
        // has just dropped it would otherwise read as "something else has the
        // wall" and take the strip away mid-gesture. See `tap_release` for what
        // does take it down, and `panel_anchor` for the panels that do.
        // This net is the wall's, so it only speaks for the wall's own frame.
        // When a secondary window holds the one magnification the strip belongs
        // to that window: its zoom is lent out of the scheduler here, so
        // `is_zoomed` is false on this side even though a picture is magnified
        // and its strip is up. Running the net anyway shut the strip the window
        // had just opened, six milliseconds later - a bar that flashed and
        // vanished, and a press on it that did nothing. Leave the strip to its
        // owner until the magnification comes back to this frame.
        if self.zoom_owner.is_none()
            && (!self.scheduler.is_zoomed()
                || self.blackout_on
                || (self.panel_anchor().is_some() && !self.talking))
        {
            self.tile_bar.hide();
        } else if self.zoom_owner.is_none() && self.tile_bar_pinned() && !self.tile_bar.is_open() {
            // And the net holds it up as well as down. Upright, the strip is
            // part of the picture - pinned - rather than a layer the viewer
            // asks for, and nothing outside this frame's own reasons may leave
            // it down: a press that opened it is not what it waits for, and a
            // step at the end of the channel list that went nowhere must not
            // be able to strand it. See `tile_bar_pinned`.
            self.tile_bar.show(crate::tilebar::Dock::Bottom, Instant::now());
        }
        FrameStart { clock: frame_start, bars_was_up, cursor_was }
    }

    /// Ends the frame: the focus handover, the ring, the repaint and the report.
    ///
    /// It is the half that reads what the beginning wrote, which is why the two
    /// are methods taking a `FrameStart` rather than one long body.
    /// Whether the wall itself is the surface drawing the magnified picture and
    /// its strip. The strip is one application-wide object, so it is open even
    /// when a secondary window holds the magnification; this frame's wall then
    /// draws no strip widget at all. Handing the focus to the strip's seat from
    /// here in that case would leave the focus on an id no widget owns in this
    /// viewport, and accesskit panics building its tree with "Focused ID is not
    /// in the node list". Every strip focus net in `end_frame` is gated on this.
    fn wall_draws_tile_bar(&self) -> bool {
        self.zoom_owner.is_none() && self.scheduler.is_zoomed()
    }

    /// What a frame's ending focus means, independent of whose frame it was.
    /// The wall writes the answer to its own fields; a window writes the same
    /// three values to the window it carries beside it.
    fn focus_outcome(
        focused: Option<Id>,
        names: &HashMap<Id, &'static str>,
    ) -> (Owner, Option<&'static str>, Option<Id>) {
        (
            if focused.is_some() { Owner::Controls } else { Owner::Grid },
            focused.and_then(|id| names.get(&id).copied()),
            focused,
        )
    }

    /// The focus rules a surface applies after its widgets have been drawn.
    ///
    /// They used to live in the wall's `end_frame` only. A strip painted in a
    /// secondary window then kept a seat that no wall widget owned, and a
    /// focus dropped there never found its way back to the picture.
    fn finish_bar_focus(&mut self, surface: Surface, nav_owns_now: bool, focus_before: Option<Id>) {
        let ctx = surface.ctx;
        let bar_here = surface.draws_bar(self);
        if !self.file_dialog_open() {
            // The greyed-control hand-off walks the surface's navigation
            // layer, which the wall still owns while a window is being drawn.
            if self.tile_bar.is_open() && bar_here {
                self.step_off_a_greyed_control(ctx, focus_before);
            }
            if let Some(focused) = surface.focused() {
                if !nav_owns_now
                    && !viewport_keeps_focus(
                        focused,
                        self.tile_bar.is_open() && bar_here,
                        self.timeline_shown,
                        self.timeline_id(),
                    )
                {
                    surface.surrender_focus(focused);
                }
            }
        }
        if self.tile_bar.is_open()
            && bar_here
            && self.panel_anchor().is_none()
            && !self.tile_bar_pinned()
        {
            let focused = surface.focused();
            let strip = self.timeline_shown && focused.is_some() && focused == self.timeline_id();
            if !focused.is_some_and(tilebar::owns) && !strip {
                surface.request_focus(tilebar::seat());
            }
        }
    }

    /// The magnified strip's clock, answered by the surface that draws it.
    ///
    /// One application-wide bar means one timer. It must be read and spent by
    /// the owner: the wall used to run this with its own scheduler holding no
    /// zoom while a window played a recording, touch the clock behind the
    /// window's back, and take the strip down at the window's feet.
    fn finish_bar_clock(&mut self, surface: Surface) {
        let ctx = surface.ctx;
        let owner = surface.draws_bar(self);
        if let Some(left) = self.tile_bar.remaining(Instant::now()) {
            if owner && (self.talking || self.tile_bar_pinned() || self.playback.is_some()) {
                self.tile_bar.touch(Instant::now());
            } else if owner && left.is_zero() {
                self.tile_bar.hide();
                // The seat is no longer a widget; release the focus here rather
                // than leaving this context holding an id it never drew.
                self.leave_controls(ctx);
            } else {
                ctx.request_repaint_after(left);
            }
        }
    }

    /// The channel that is magnified right now, seen from anywhere in the
    /// application - including the wall's own frame, where the scheduler holds
    /// the wall's zoom and a window's claim is lent out of it.
    ///
    /// `scheduler.zoom()` is only the answer while the wall owns the zoom or
    /// while that window is borrowed for drawing. Global questions - is a
    /// recording still being awaited, which channel is audible, do we probe
    /// talk on this one - are asked on the wall's frame too, and there the
    /// plain scheduler read says "nothing magnified" while a window is showing
    /// a full picture. Resolving through `zoom_owner` keeps those answers about
    /// the picture the viewer is actually watching.
    /// The surface whose pointer events a context is reporting. While a window
    /// is borrowed its widgets are drawn by the wall's code but its pointer
    /// belongs to the window.
    fn tap_surface<'a>(&self, ctx: &'a egui::Context) -> Surface<'a> {
        match self.window_view {
            Some(id) => Surface::window(ctx, id),
            None => Surface::wall(ctx),
        }
    }

    /// The surface that is drawing the magnified picture's strip right now.
    /// The focus a surface ended its last frame on, seen from anywhere.
    /// While a window is borrowed it is taken out of `self.windows`, so callers
    /// inside its own frame should use that surface's context instead.
    fn focus_at_end_on(&self, kind: SurfaceKind) -> Option<Id> {
        match kind {
            SurfaceKind::Wall => self.focus_at_end,
            SurfaceKind::Window(id) => self
                .windows
                .iter()
                .find(|window| window.id == id)
                .and_then(|window| window.focus_at_end()),
        }
    }

    fn bar_surface(&self) -> SurfaceKind {
        self.zoom_owner.map(SurfaceKind::Window).unwrap_or(SurfaceKind::Wall)
    }

    /// Draws the gate's toolbar button, or `None` when no PIN is set.
    ///
    /// An open gate shows the open padlock and locks on a press; a shut one
    /// shows the closed padlock and asks for the PIN. Every bar - both wall
    /// layouts and a secondary window's - draws and answers it through this
    /// pair, so the face, the tip and the press cannot drift apart. Only the
    /// surface the button belongs to is left to the caller.
    fn paint_lock_button(&self, ui: &mut egui::Ui) -> Option<egui::Response> {
        // No PIN, no button: the wall is open to everyone and a padlock there
        // would promise a gate that is not there.
        self.config.access.pin.as_ref()?;
        let unlocked = self.still_authorized();
        Some(icons::button(
            ui,
            if unlocked { Icon::Unlock } else { Icon::Lock },
            unlocked,
            &monitor_i18n::tr(if unlocked {
                "toolbar-unlock-tip"
            } else {
                "toolbar-lock-tip"
            }),
        ))
    }

    /// Names and answers the lock button drawn by [`Self::paint_lock_button`].
    fn apply_lock_button(&mut self, lock: egui::Response, surface: SurfaceKind) {
        self.name(&lock, "toolbar-lock");
        if lock.clicked() {
            if self.still_authorized() {
                self.lock_access();
            } else {
                self.require_access(PendingIntent::Unlock, surface);
            }
        }
    }

    /// The focus the strip's surface ended its last frame on. While that
    /// surface is borrowed its focus is the app's own; otherwise it is kept
    /// with the window between frames.
    fn bar_focus(&self) -> Option<Id> {
        if self.window_view.is_some() {
            self.focus_at_end
        } else {
            self.focus_at_end_on(self.bar_surface())
        }
    }

    /// Leaves a focus answer for the surface that owns the widget.
    fn queue_focus(&mut self, kind: SurfaceKind, op: FocusOp) {
        self.focus_ops.entry(kind.window_id()).or_default().push(op);
    }

    /// Applies every focus answer addressed to this surface, in that surface's
    /// context. Called at every surface's frame start, so an answer that
    /// arrived on another surface's frame still lands where its widget was
    /// drawn. The hand-back to the control that opened a panel goes first:
    /// it was decided before any queued answer that followed it.
    fn apply_focus(&mut self, surface: Surface) {
        self.apply_restore_focus(surface);
        self.apply_focus_ops(surface);
    }

    fn apply_focus_ops(&mut self, surface: Surface) {
        if let Some(ops) = self.focus_ops.remove(&surface.kind.window_id()) {
            for op in ops {
                match op {
                    FocusOp::Focus(id) => surface.request_focus(id),
                    FocusOp::SurrenderBarSeat => {
                        if let Some(id) = surface.focused().filter(|id| tilebar::owns(*id)) {
                            surface.surrender_focus(id);
                        }
                    }
                }
            }
        }
    }

    /// Hands the focus back to the control that opened a panel, on the surface
    /// that control was drawn in.
    fn apply_restore_focus(&mut self, surface: Surface) {
        if self.restore_focus_view != surface.kind.window_id() {
            return;
        }
        if let Some(id) = self.restore_focus.take() {
            surface.request_focus(id);
            self.restore_focus_view = None;
        }
    }

    /// Applies what the layout editor decided, on the surface that opened it.
    ///
    /// The editor sits above the picker on either surface: Confirm writes the
    /// preview into its slot, Delete clears the slot, and a layout only
    /// changes the wall when that slot was the layout on screen. Back drops
    /// the preview. Either way the Custom page comes back underneath on the
    /// same surface, so the ring always has a control to land on.
    fn finish_layout_editor(&mut self, finished: Option<EditorState>, kind: SurfaceKind) {
        if let Some(state) = finished {
            let slot = state.slot.min(3);
            if state.delete {
                // Delete clears the slot and leaves the picker on its empty
                // card. The ring goes to that card only when the editor was
                // opened with one.
                self.config.group_mut().custom_layouts[slot] = None;
                self.mark_dirty();
                if let Some(id) = state.slot_focus {
                    self.set_restore_focus(Some(id), kind);
                }
            } else {
                let grid = state.grid;
                let active = matches!(
                    self.scheduler.layout(),
                    GridLayout::Custom(current) if Some(current) == self.config.group().custom_layouts[slot]
                );
                self.config.group_mut().custom_layouts[slot] = Some(grid);
                if active {
                    self.set_layout(GridLayout::Custom(grid));
                }
                self.mark_dirty();
                // Confirm puts the ring on the slot just written.
                if let Some(id) = state.slot_focus {
                    self.set_restore_focus(Some(id), kind);
                }
            }
        }
        if !self.layout_editor.is_open() {
            self.layout_picker.open_on((), kind.window_id());
            self.layout_picker_tab = Some(PickerTab::Custom);
            // The editor's origin and the picker's are different things: the
            // first takes the ring now, the second must survive for the Back
            // that later closes the picker.
        }
    }

    /// A focus hand-back remembers which surface the button belongs to.
    fn set_restore_focus(&mut self, id: Option<Id>, kind: SurfaceKind) {
        self.restore_focus = id;
        // A cleared restore has no surface to be restored to; leaving the old
        // one behind would send a later restore to a window that never asked.
        self.restore_focus_view = if id.is_some() { kind.window_id() } else { None };
    }

    /// Every panel that hides the picture. The wall's own frame asks this.
    const SCREEN_PANELS: &'static [PanelKind] = &[
        PanelKind::Discovery,
        PanelKind::FilePicker,
        PanelKind::LayoutPicker,
        PanelKind::LayoutEditor,
        PanelKind::PortraitPicker,
        PanelKind::CombinedInfo,
        PanelKind::Passphrase,
        PanelKind::CameraEdit,
        PanelKind::RemoveConfirm,
        PanelKind::SystemConfirm,
        PanelKind::DownloadPanel,
        PanelKind::AccessPin,
    ];

    /// Panels drawn on the wall: a secondary window must not answer keys into
    /// a surface it cannot see. F1 and F2 are the exception - they are
    /// application keys whose own guards decide when one may close.
    const WALL_ONLY_PANELS: &'static [PanelKind] = &[
        PanelKind::FilePicker,
        // The editor carries an owner like the picker does: opening it from a
        // window paints it in that window's context, and the key pipeline there
        // has to reach its controls. A foreign editor is still turned away by
        // `foreign_modal_is_up`, so the wall's keys cannot reach it either.
        PanelKind::PortraitPicker,
        PanelKind::CombinedInfo,
        PanelKind::Passphrase,
        PanelKind::SystemConfirm,
        PanelKind::DownloadPanel,
    ];

    /// A dialog that owns the keyboard, so a panel key is spent rather than
    /// stacking a second window over one the viewer cannot see past.
    const DIALOG_PANELS: &'static [PanelKind] = &[
        PanelKind::Discovery,
        PanelKind::LayoutEditor,
        PanelKind::CameraEdit,
        PanelKind::RemoveConfirm,
        PanelKind::SystemConfirm,
        PanelKind::Passphrase,
        PanelKind::AccessPin,
    ];

    /// A dialog that consumes the layout digits and page keys: while one is
    /// up, a press must not turn a page or change a grid behind it. The camera
    /// form and the removal question join this list because a window showing
    /// one now runs the same key pipeline as the wall - before that, skipping
    /// the pipeline was what kept the wall from answering those keys.
    const LAYOUT_PANELS: &'static [PanelKind] = &[
        PanelKind::FileJob,
        PanelKind::LayoutEditor,
        PanelKind::LayoutPicker,
        PanelKind::PortraitPicker,
        PanelKind::CombinedInfo,
        PanelKind::CameraEdit,
        PanelKind::RemoveConfirm,
        // While the PIN prompt is up, digits are the PIN, not a layout.
        PanelKind::AccessPin,
    ];

    /// Whether a panel is up, answered against one list.
    fn panel_is(&self, panel: PanelKind) -> bool {
        match panel {
            PanelKind::Discovery => self.discovery.open,
            PanelKind::FilePicker => self.file_picker.is_open(),
            PanelKind::FileJob => self.file_job.is_some(),
            PanelKind::LayoutPicker => self.layout_picker.is_open(),
            PanelKind::LayoutEditor => self.layout_editor.is_open(),
            PanelKind::PortraitPicker => self.portrait_aspect_picker.is_open(),
            PanelKind::CombinedInfo => self.combined_info_picker.is_open(),
            PanelKind::Passphrase => self.passphrase.is_open(),
            PanelKind::CameraEdit => self.camera_edit.is_open(),
            PanelKind::RemoveConfirm => self.remove_confirm.is_open(),
            PanelKind::SystemConfirm => self.system_confirm.is_open(),
            PanelKind::DownloadPanel => self.download_panel.is_open(),
            // The setup window is the verification prompt's sibling: it also
            // takes digits and Enter from the same keys, so it owns the screen
            // the same way. Counting both under one kind keeps the key door
            // and the panel tables from having to learn a second entry.
            PanelKind::AccessPin => self.access_pin.is_open() || self.pin_setup.is_open(),
        }
    }

    fn any_panel_is(&self, panels: &[PanelKind]) -> bool {
        panels.iter().copied().any(|panel| self.panel_is(panel))
    }

    /// Opens the PIN prompt for `intent` on `surface`, if one is not already up.
    ///
    /// This is the one place a prompt is hung on the app: the pending intent is
    /// what the replay carries out after a correct PIN, and the owner is where
    /// the keypad is drawn. Both the entrance gate and the fresh verification
    /// for a confirmation come through here, so neither can forget the focus to
    /// return, re-entry protection, or a previous run's cooldown.
    /// No answer: this is a one-way "open the question" command. It used to
    /// return whether a prompt had opened, and that bool was briefly mistaken
    /// for a gate's "may the action go ahead" - the two mean opposite things.
    /// Returning nothing makes that mix-up impossible at the type level.
    fn begin_pin_prompt(
        &mut self,
        intent: PendingIntent,
        surface: SurfaceKind,
        from: Option<Id>,
    ) {
        // A press landing behind an open prompt must not replace what the
        // first one asked for: the viewer is answering that question now.
        if self.access_pin.is_open() {
            return;
        }
        self.access.pending = Some(intent);
        self.access_pin.open_on(PinPrompt::default(), surface.window_id());
        // A confirmation names the button it came from; a gate opens from a
        // key or a control already under the ring, so remember that control
        // as the frame began. The wall sampled its own context in
        // `begin_frame`; a window has a different one, and is taken out of
        // `self.windows` for its whole frame, so its ring was recorded there.
        // Cancelling puts the ring straight back; passing carries it into the
        // replay, which gives it to the action when that action opens
        // something of its own, or back here when it does not.
        let remembered = match surface {
            SurfaceKind::Wall => self.gate_focus_before,
            SurfaceKind::Window(id) => self.window_focus_before.get(&id).copied().flatten(),
        };
        self.access_pin.from = from.or(remembered);
    }

    /// The single decision behind every protected entrance.
    ///
    /// No PIN - or an already authorized session - passes straight through, so
    /// a viewer who never enabled the gate pays nothing and sees no change.
    /// Otherwise the intent is remembered, the prompt is opened on the surface
    /// that asked, and `false` is returned: the caller must stop and leave the
    /// action for the replay after the PIN checks out.
    fn require_access(&mut self, intent: PendingIntent, surface: SurfaceKind) -> bool {
        if self.config.access.pin.is_none() {
            return true;
        }
        let timeout = Duration::from_secs(u64::from(self.config.access.timeout_minutes) * 60);
        let now = Instant::now();
        if self.access.authorized(timeout, now) {
            self.access.touched(now);
            return true;
        }
        // Opening the prompt STOPS the action until the PIN checks out and
        // the intent is replayed, so a gated press always answers false.
        // Re-entry is false too: the first intent still owns the prompt.
        // `begin_pin_prompt` returns nothing; its former bool was once
        // mistaken for this gate's answer and let actions through.
        self.begin_pin_prompt(intent, surface, None);
        false
    }

    /// Locks the session without touching the PIN: every surface has to ask
    /// again for the next protected action. Closing the panels keeps a viewer
    /// who was mid-edit from carrying that edit past the lock.
    fn lock_access(&mut self) {
        self.access.lock();
        self.context_menu_replay = None;
        self.show_settings = false;
        self.discovery.open = false;
        self.layout_picker.close();
        self.layout_editor.close();
        self.portrait_aspect_picker.close();
        self.combined_info_picker.close();
        self.download_panel.close();
        self.file_picker.close();
        self.passphrase.close();
        self.access_pin.close();
        self.pin_setup.close();
        self.flash(monitor_i18n::tr("toast-access-locked"), ToastKind::Info);
    }

    /// Asks for the current PIN even when the session is already authorized.
    ///
    /// Turning the gate off and changing its PIN are confirmations, not
    /// entrances: the viewer being authorized is exactly why they must spell
    /// out the current PIN before it is removed or replaced. `require_access`
    /// would let both straight through, so these go via a fresh prompt.
    fn require_pin_confirm(&mut self, intent: PendingIntent, from: Option<Id>) {
        self.begin_pin_prompt(intent, SurfaceKind::Wall, from);
    }

    /// The surface an action should be attributed to, while painting or while
    /// replaying a PIN-checked intent.
    ///
    /// During a frame a window lends the app its state and sets `window_view`;
    /// the wall paints with it empty. Replay happens on the wall's frame, so
    /// an intent that began in a window would otherwise be credited to the
    /// wall. `replay_owner` carries the original surface through that gap;
    /// `Some(None)` means the wall deliberately.
    fn action_owner(&self) -> Option<u64> {
        match self.replay_owner {
            Some(owner) => owner,
            None => self.window_view,
        }
    }

    /// The surface an action belongs to, in the one form the gates, prompts
    /// and helpers all speak. Every entrance uses this rather than translating
    /// `window_view` by hand, so a window is never mistaken for the wall.
    fn action_surface(&self) -> SurfaceKind {
        self.action_owner().map(SurfaceKind::Window).unwrap_or(SurfaceKind::Wall)
    }

    /// Lends `view` to the scheduler and returns the wall's own state to give
    /// back afterwards. Both a window's frame and a PIN replay start here.
    fn lend_view(&mut self, view: ViewState) -> ViewState {
        let wall = ViewState {
            wanted_page: self.scheduler.wanted_page(),
            page: self.scheduler.page(),
            focus: self.scheduler.focus(),
            zoom: self.scheduler.zoom(),
        };
        self.scheduler.set_page(view.page);
        self.scheduler.set_wanted_page(view.wanted_page);
        self.scheduler.set_focus(view.focus);
        self.scheduler.set_zoom(view.zoom);
        wall
    }

    /// Reads the scheduler's answer into `ViewState` and parks `wall` back.
    /// While `owner` holds the one magnification the wall's zoom stays given
    /// up: only one surface may show a full picture at a time.
    fn park_view(&mut self, wall: ViewState, owner: Option<u64>) -> ViewState {
        let view = ViewState {
            wanted_page: self.scheduler.wanted_page(),
            page: self.scheduler.page(),
            focus: self.scheduler.focus(),
            zoom: self.scheduler.zoom(),
        };
        let wall_zoom = if self.zoom_owner == owner { None } else { wall.zoom };
        self.scheduler.set_page(wall.page);
        self.scheduler.set_wanted_page(wall.wanted_page);
        self.scheduler.set_focus(wall.focus);
        self.scheduler.set_zoom(wall_zoom);
        view
    }

    /// Whether a protected action may still land, without opening a prompt.
    ///
    /// For work that was authorized when it started but finishes later - a
    /// file import whose PBKDF2 runs in the background - a prompt now would be
    /// too late: the viewer already gave the intent. A result arriving after
    /// the session has ended is dropped instead, with one toast, never applied.
    fn still_authorized(&self) -> bool {
        if self.config.access.pin.is_none() {
            return true;
        }
        let timeout = Duration::from_secs(u64::from(self.config.access.timeout_minutes) * 60);
        self.access.authorized(timeout, Instant::now())
    }

    /// Opens the settings panel on a tab, through the gate.
    ///
    /// Every route here - F1, the gear, the author link, a tab click - lands on
    /// this one helper, so there is exactly one place to check the PIN. About
    /// is no exception: it carries export and import buttons, and an import
    /// replaces the whole configuration.
    fn open_settings(&mut self, tab: SettingsTab, surface: SurfaceKind) -> bool {
        if !self.require_access(PendingIntent::Settings(tab), surface) {
            return false;
        }
        // The panel always lives on the wall, even when a secondary window
        // asked for it; the caller raises the wall so the answer is visible.
        self.settings_tab = tab;
        self.show_settings = true;
        true
    }

    /// Opens the device window, through the gate. F2, the toolbar plus, and
    /// the Cameras tab's add buttons all come through here.
    fn open_discovery(&mut self, surface: SurfaceKind, from: Option<Id>) -> bool {
        if !self.require_access(PendingIntent::Devices, surface) {
            return false;
        }
        self.discovery.open = true;
        self.discovery.from = from;
        true
    }

    /// Opens the layout or portrait-aspect picker, through the gate.
    ///
    /// Both write configuration - a grid or a camera's fit - so a toolbar
    /// button is no more free than a trip through settings. `owner` is the
    /// window id when the button was on a secondary bar, `None` for the wall.
    fn open_picker(&mut self, surface: SurfaceKind, portrait: bool) -> bool {
        let owner = surface.window_id();
        let intent = PendingIntent::LayoutPicker(owner);
        if !self.require_access(intent, surface) {
            return false;
        }
        if portrait {
            self.portrait_aspect_picker.open_on((), owner);
        } else {
            self.layout_picker.open_on((), owner);
            self.layout_picker_tab = None;
        }
        true
    }

    /// Carries out an intent whose PIN just checked out.
    ///
    /// The prompt closes before this runs, so the action is never taken while
    /// a window still owns the keyboard, and the focus can go back to the
    /// control that asked. Each arm calls the same helper the entrance does;
    /// there is no second copy of what opening a panel means.
    fn replay_granted(&mut self, ctx: &egui::Context) {
        let Some(intent) = self.access_granted.take() else {
            // No granted action means nobody is going to spend this answer.
            self.replay_focus = None;
            return;
        };
        // The keypad took the ring to answer the PIN. Carry where it came
        // from through the replay: an action that places the ring itself
        // wins, and one that only changes the picture gives it straight back.
        let mut hand_back = self.replay_focus.take();
        let focus_set = self.restore_focus.is_some();
        // Pin the surface the action began on for the length of the replay.
        // The intent answers for its own owner, the same value it was built
        // with, so the two cannot drift apart as variants are added.
        let owner = intent.owner();
        self.replay_owner = Some(owner);
        // The replay runs on the wall's frame, after the window returned its
        // view. Lend that view again through the same pair a window's own frame
        // uses, or the action would land on the wall's page and camera.
        let mut loan = None;
        if let Some(id) = owner {
            if let Some(view) = self.windows.iter().find(|w| w.id == id).map(WallWindow::view_state) {
                loan = Some((id, self.lend_view(view)));
            }
        }
        match intent {
            PendingIntent::Settings(tab) => {
                // The panel hands the ring to its own first control below.
                hand_back = None;
                self.open_settings(tab, SurfaceKind::Wall);
            }
            PendingIntent::Devices => {
                hand_back = None;
                self.open_discovery(SurfaceKind::Wall, None);
            }
            PendingIntent::LayoutPicker(owner) => {
                hand_back = None;
                self.open_picker(owner.map(SurfaceKind::Window).unwrap_or(SurfaceKind::Wall), false);
            }
            PendingIntent::SetLayout(layout, _) => {
                // `set_layout` re-checks the gate; the session is authorized
                // now, so it passes straight through.
                self.set_layout(layout);
            }
            PendingIntent::ZoomChannel(index, _) => { self.zoom_to(index); }
            PendingIntent::ZoomHere(_) => { self.magnify_command(); }
            PendingIntent::TileBar(action, _) => { self.tile_bar_activate(action, ctx); }
            PendingIntent::StartupUnlock => {
                // The PIN has passed and `authorize` has opened the gate; the
                // rest of this arm only takes the wall out of the lock screen.
                // Streams were parked at start-up and resume through the same
                // scheduler state a blank uses, so the grid comes back with the
                // pages and cameras it would have had without the lock.
                // No control was under the ring before the lock keypad.
                hand_back = None;
                self.startup_locked = false;
                if self.scheduler.set_suspended(false) {
                    self.needs_sync = true;
                }
                if self.startup_windows_pending {
                    self.startup_windows_pending = false;
                    self.restore_windows();
                    // The windows are only given a viewport on the next
                    // `draw_windows`. Once they are up, lift the wall above
                    // them: a later-created window covers an earlier one on
                    // Windows even without taking the focus, and `Focus` is a
                    // no-op for the wall while it still owns the keyboard.
                    #[cfg(windows)]
                    {
                        self.wall_raise_after = Some(Instant::now());
                    }
                }
            }
            PendingIntent::Unlock => {
                // The passing PIN itself authorized the run - that is what
                // unlocking means here - so there is no follow-up action. The
                // toolbar repaints with the open padlock on the next frame.
            }
            PendingIntent::ContextMenu => {
                // The menu takes the ring itself once it opens.
                hand_back = None;
                // Only now, with the PIN checked out, may the remembered press
                // open its menu. Marking it ready here - rather than when the
                // press was refused - keeps the menu shut while the prompt is
                // up: a menu opened under the keypad would be dismissed by the
                // first digit and be gone by the time this replay runs.
                if let Some((owner, camera, at, _)) = self.context_menu_replay.take() {
                    self.context_menu_replay = Some((owner, camera, at, true));
                }
            }
            PendingIntent::DisableAccess => {
                // The current PIN checked out, so the switch may turn off.
                self.config.access.pin = None;
                self.mark_dirty();
            }
            PendingIntent::ChangePin => {
                // Carry the ring's original place on to the setup window so
                // closing the latter leaves it where the viewer started, as
                // the other dialogs do. The setup owns the keyboard meanwhile.
                let from = hand_back.and_then(|(id, _)| id);
                hand_back = None;
                self.pin_setup.open(PinSetup::default());
                self.pin_setup.from = from;
            }
            // A refused swap never started a drag, so there is nothing to
            // replay for it.
            PendingIntent::Swap => {}
        }
        // The same `park_view` a window's frame ends with: the answer goes
        // back into the window, the wall resumes its own view, and the single
        // magnification stays with whichever surface now owns it.
        if let Some((id, wall)) = loan {
            let view = self.park_view(wall, Some(id));
            if let Some(window) = self.windows.iter_mut().find(|w| w.id == id) {
                window.set_view_state(view);
            }
        }
        // An action that changed only the picture has nothing to put the ring
        // on: the grid press, the zoom, the unlock all leave the control the
        // viewer started from in place. Put the ring back on it now, unless a
        // panel's hand-off or the action itself already chose a place.
        if !focus_set && self.restore_focus.is_none() {
            if let Some((id, kind)) = hand_back {
                self.set_restore_focus(id, kind);
            }
        }
        // The replay is over: the rest of this frame - and every later one -
        // goes back to reading `window_view` from whoever is actually painting.
        self.replay_owner = None;
    }

    /// Whether a window a surface can paint is owned by another surface.
    /// The modals that can be opened from either place carry their owner
    /// themselves; asking them here keeps the keyboard guard and the frame's
    /// paint decision on the same question. A window whose modal is up elsewhere
    /// must not answer keys into a form its context never drew.
    fn foreign_modal_is_up(&self, kind: SurfaceKind) -> bool {
        self.layout_picker.is_open_elsewhere(kind)
            || self.layout_editor.is_open_elsewhere(kind)
            || self.camera_edit.is_open_elsewhere(kind)
            || self.remove_confirm.is_open_elsewhere(kind)
            || self.access_pin.is_open_elsewhere(kind)
            || self.pin_setup.is_open_elsewhere(kind)
    }

    /// The anchor of a panel painted on `kind`, for the frame that has to put
    /// a lost ring back. A panel owned by another surface has no control in
    /// this context, so its anchor must not be borrowed here.
    fn panel_anchor_on(&self, kind: SurfaceKind) -> Option<Id> {
        // Every modal asks the same owner-aware question. The save panel is
        // among them on purpose: it is opened from the recording's bar, which
        // stays up behind it, and the end-of-frame rule that returns a stray
        // focus to the bar's seat only does so while this answers `None`.
        // Leaving the panel out took the focus out of it on every frame: the
        // arrows walked nothing and Enter pressed the control behind the
        // window, reopening it and throwing the anchor away. See `Handoff`.
        // The first panel up on this surface owns the answer even when it has
        // no anchor: falling through to one behind it would put the ring on a
        // control the viewer cannot see. The outer `Option` says "this panel
        // is showing here"; the inner one is the anchor it came from.
        if let Some(anchor) = self.passphrase.anchor_on(kind)
            .or_else(|| self.remove_confirm.anchor_on(kind))
            .or_else(|| self.system_confirm.anchor_on(kind))
            .or_else(|| self.camera_edit.anchor_on(kind))
            .or_else(|| {
                (self.discovery.open && kind == SurfaceKind::Wall)
                    .then_some(self.discovery.focus_anchor)
            })
            .or_else(|| self.layout_editor.anchor_on(kind))
            .or_else(|| self.layout_picker.anchor_on(kind))
            .or_else(|| self.portrait_aspect_picker.anchor_on(kind))
            .or_else(|| self.combined_info_picker.anchor_on(kind))
            .or_else(|| self.download_panel.anchor_on(kind))
            .or_else(|| self.access_pin.anchor_on(kind))
            .or_else(|| self.pin_setup.anchor_on(kind))
        {
            return anchor;
        }
        if kind == SurfaceKind::Wall && self.reorder.is_some() {
            self.reorder_anchor
        } else if kind == SurfaceKind::Wall && self.show_settings {
            self.settings_anchor
        } else {
            None
        }
    }

    fn effective_zoom(&self) -> Option<usize> {
        // While a window is borrowed for drawing it is taken out of `windows`
        // (see `draw_windows`), and its zoom has been lent into the scheduler.
        // The scheduler's value is then the answer; looking the owner up in
        // `windows` would come back empty for the very window being drawn.
        if self.window_view.is_some() {
            return self.scheduler.zoom();
        }
        match self.zoom_owner {
            Some(id) => self.windows.iter().find(|w| w.id == id).and_then(|w| w.zoom()),
            None => self.scheduler.zoom(),
        }
    }

    /// Whether any surface - the wall or one of its windows - is magnified.
    fn any_zoomed(&self) -> bool {
        self.effective_zoom().is_some()
    }

    /// Hands the ring to the first control of a modal that has just opened,
    /// on whichever surface owns it. The wall and each window call this with
    /// their own context; the owner carried by the modal decides which frame
    /// gets to spend the hand-off, so a form opened from a window is reachable
    /// there without a second copy of this block.
    fn hand_off_modals(&mut self, ctx: &egui::Context, kind: SurfaceKind) -> bool {
        let mut opened = false;
        opened |= self.layout_picker.hand_off_on(ctx, kind, false);
        opened |= self.layout_editor.hand_off_on(ctx, kind, false);
        opened |= self.camera_edit.hand_off_on(ctx, kind, true);
        opened |= self.remove_confirm.hand_off_on(ctx, kind, false);
        // The PIN prompt needs the same first-frame focus as every other
        // dialog: an anchor alone does not put the remote's ring on a control
        // the frame has not drawn yet. It follows the surface that asked.
        opened |= self.access_pin.hand_off_on(ctx, kind, false);
        // The setup window's first field is only known once it is drawn. A
        // Change comes from the replay at the top of `end_frame`, so on the
        // opening frame its anchor is still empty: a plain `hand_off_on` here
        // spent that one chance on nothing and the window opened with the
        // ring stuck behind it. Wait for the anchor the way the picker does.
        opened
    }

    fn end_frame(&mut self, ctx: &egui::Context, start: FrameStart, focus_before: Option<Id>) {
        // A PIN that checked out during this frame carries its intent here:
        // the prompt is already closed, so the action is taken with no window
        // owning the keyboard and the focus can settle first.
        self.replay_granted(ctx);
        // A panel that appears takes the remote's focus, once: without it the
        // arrows would go on walking the wall behind it, which is the one thing
        // a viewer cannot see happening. See `Handoff`.
        self.settings_handoff
            .takes_focus(ctx, self.show_settings, self.settings_anchor, false);
        self.portrait_aspect_picker.hand_off(ctx, false);
        self.combined_info_picker.hand_off(ctx, false);
        self.dialog_handoff
            .takes_focus(ctx, self.discovery.open, self.discovery.focus_anchor, false);
        // The four a press on a control opens. The confirm key that opened one
        // is still in flight for a frame or two, and would confirm the control
        // the window has just been given. See `swallow_confirm`.
        let mut opened = self.hand_off_modals(ctx, SurfaceKind::Wall);
        // The editor is in that set now, with its owner. A second, owner-blind
        // hand-off here used to spend the opening on the wall even when a
        // window had drawn the editor: the ring went to an id this context
        // never saw, and the window's keys had nothing to act on.
        opened |= self.system_confirm.hand_off(ctx, false);
        opened |= self.passphrase.hand_off(ctx, true);
        // The save panel is asked for by a control on the bar and drawn on the
        // frame after, so its first control does not exist yet when it opens.
        // Waiting for the anchor is what puts the focus inside it at all - a
        // panel whose focus stayed on the wall took no key at all, and its
        // buttons could not be reached by a remote.
        let download_ready =
            self.download_panel.is_open() && self.download_panel.anchor.is_some();
        opened |= self.download_panel.hand_off_when(ctx, download_ready, false);
        // The picker is opened from a control in the settings panel, so its
        // rows do not exist until the following frame. Wait for the first row
        // before spending the hand-off, or the focus stays on the wall and its
        // arrows go to the grid.
        let picker_ready = self.file_picker.is_open() && self.file_picker.anchor.is_some();
        opened |= self.file_picker.hand_off_when(ctx, picker_ready, false);
        // The setup window's first field is drawn a frame after it opens, and
        // a Change opens it from the replay above. Waiting for the anchor is
        // what puts the ring on that field on the frame it first exists.
        let setup_ready = self.pin_setup.is_open() && self.pin_setup.anchor.is_some();
        opened |= self.pin_setup.hand_off_when(ctx, setup_ready, false);
        if opened {
            self.swallow_confirm = 10;
        }
        // The reorder mode is opened by a press on one frame, and its list is
        // drawn on the next; the first move button is only known once it has
        // been drawn, so the hand-off waits for it here.
        if self.reorder_focus {
            if let Some(id) = self.reorder_anchor {
                ctx.memory_mut(|memory| memory.request_focus(id));
                self.reorder_focus = false;
            }
        }

        // An open panel is never left without something focused. The arrows
        // have nowhere to walk from otherwise, and a panel the remote can reach
        // when it opens but not one press later is worse than no panel at all.
        //
        // A press on a blank part of the panel drops the focus, and the frame
        // would end with nothing to walk from. The control that held it at the
        // start of the frame is put back instead - it is still on screen, so the
        // keyboard stays in the panel and the ring does not jump to the top of
        // it. The panel's anchor answers only when there was nothing to put
        // back.
        if let Some(next) = self.nav.recover_focus(
            ctx,
            focus_before,
            self.file_dialog_open(),
            self.panel_anchor(),
        ) {
            ctx.memory_mut(|memory| memory.request_focus(next));
            self.reveal_next.insert(None, next);
        }

        // Where the next frame's direction presses go, and what the status line
        // will call them. Both are read after everything has been drawn,
        // including the hand-offs above, because that is the focus the viewer is
        // looking at - and the names only exist once their controls have been.
        let focused = ctx.memory(|memory| memory.focused());

        // A focused text field keeps the arrow keys for its caret and tells
        // `Memory` so, which is what stops the focus walk from taking them. On a
        // remote control that is backwards: the arrows are the only way across a
        // form, and a field in the middle of one would hold the focus for good.
        //
        // The field re-installs its lock every frame as it is drawn, so this has
        // to be undone *after* that - here, at the end of the frame, where the
        // value it leaves behind is what the next frame's `begin_pass` reads to
        // decide whether a press is offered to the walk at all. The keys
        // themselves are already taken away from the field in `handle_keys`, so
        // its caret stays where it is either way.
        if let Some(focused) = focused {
            if self.typing(ctx) {
                ctx.memory_mut(|memory| memory.set_focus_lock_filter(focused, egui::EventFilter::default()));
            }
        }

        // A control can be asked for the focus and then not be drawn - the
        // anchor restored on a frame a key changed the panel under it, a row
        // removed while it was held. egui does not clear a focus it has just
        // been given, so the frame ends with a focus that has no widget, and the
        // accessibility tree is built from the widgets that *were* drawn: it
        // panics on a focus that is not among them. Let such a focus go here,
        // where this frame's controls are all known.
        //
        // The file dialog is left out of it: it is drawn inside an egui window
        // of its own, and nothing in it was ever drawn under a scope here. The
        // file name field it opens on, and the search field a letter falls into
        // when no field holds the focus, would each read as a focus with no
        // widget and be dropped on the frame it was taken in - and neither
        // could be typed into. While it is up it answers for the focus it
        // holds, the way `panel_anchor` and the hand-offs above are held back
        // from it.
        // A greyed control is handed on, a focus the strip does not own is
        // surrendered, and a strip that changed row is put back on its seat.
        // The same rules are applied by a secondary window after its own
        // widgets were drawn; only the surface differs.
        self.finish_bar_focus(
            Surface::wall(ctx),
            focused.is_some_and(|id| self.nav.owns_now(id)),
            focus_before,
        );
        if !self.file_dialog_open() {
            // Bounce the focus to the other page-turn button when a turn
            // reaches the edge. egui surrenders the focus from a widget the
            // moment it is drawn disabled, so by the time this runs the focus
            // may already be gone - and the turn frame is the one that knows
            // the direction. Request the other button directly.
            if let Some(forward) = self.last_turn.take() {
                let info = self.scheduler.page_info();
                let target = if forward && !info.has_next() {
                    self.page_prev_id.filter(|_| info.has_previous())
                } else if !forward && !info.has_previous() {
                    self.page_next_id.filter(|_| info.has_next())
                } else {
                    None
                };
                if let Some(target) = target {
                    ctx.memory_mut(|memory| memory.request_focus(target));
                }
            }
        }

        // The bar is a layer of the interface, and its focus lives with its
        // controls: one that changes under the focus - the microphone a call
        // turns into the handset - leaves the remote with nothing, and the wall
        // behind the bar must not take the arrows back. A focus that is no
        // longer one of the bar's own controls goes to the bar's seat, where it
        // draws nothing until an arrow walks it. See `tilebar`.
        //
        // Not while a panel is up, though: a panel owns the keys while it is
        // open, and a call keeps the bar on screen behind it - taking the focus
        // back every frame would leave the panel's form impossible to walk.
        //
        // And not while the strip is pinned. A pinned strip is not a layer the
        // viewer opens: it is up for as long as the picture is magnified, so
        // this net ran every frame of a magnified portrait picture and put the
        // focus on the seat each time. The wall therefore never held the keys -
        // `owner` is `Controls` whenever anything is focused - and Back was
        // answered by the path that hands the keys back to the wall instead of
        // by `back`, which is the magnification's way out. A press that should
        // have left the viewport only surrendered the focus, and the next frame
        // took it back. See `tile_bar_pinned`.
        // The navigation layer ends its frame: it keeps the walk off the arrows
        // of whatever it has focused, and makes this frame's layout the one the
        // next frame's arrows read. After the field's own lock above, so that a
        // form field of a window on this layer is walked, not held.
        self.nav.assert_scopes_defined();
        self.nav.finish(ctx);

        // The keyboard follows the focus: raised while a text field has it, and
        // dropped as soon as it does not, so that it never sits over the wall
        // taking keys the viewer meant for it.
        #[cfg(target_os = "android")]
        {
            let focused = ctx.memory(|memory| memory.focused());
            // The keyboard went away on its own - Back, or its hide button -
            // and the field is no longer being edited. Before the click below,
            // so that a touch on the field in the same frame confirms it again.
            if crate::keyboard::take_hidden() {
                self.editing = None;
            }
            // A touch click on a text field confirms it for editing, as Enter
            // does: the field has the focus and the caret, and the keyboard
            // follows. On a remote the pointer does not click, so this does not
            // fire for a DPAD walk - only an actual touch on the screen.
            if ctx.input(|i| i.pointer.primary_clicked())
                && focused.is_some_and(|f| Self::soft_keyboard(self.nav.kind(f)))
            {
                self.editing = focused;
            }
            // The keyboard tracks `editing`, not the focus: a field only raises
            // it once confirmed with Enter or a touch, and keeps it until Back
            // or a focus change clears that confirmation. Walking a form with
            // the arrows never puts the keyboard up.
            // The floating input box goes up with the keyboard, over the top of
            // the screen where the keyboard cannot reach. Its buttons may hand
            // the focus back to the field, so the focus is read again after it.
            self.input_overlay(ctx);
            let focused = ctx.memory(|memory| memory.focused());
            let wanted = focused.is_some_and(|f| self.editing == Some(f));
            // The shape of the field being edited decides the soft keyboard's
            // action key: a multi-line field must keep Enter as a newline. Read
            // from the mirror the field left for the floating box, and only for
            // the field actually being edited.
            let multiline = ctx
                .data(|data| data.get_temp::<dialogs::Mirror>(Id::new(dialogs::MIRROR)))
                .is_some_and(|mirror| self.editing == Some(mirror.id) && mirror.multiline);
            crate::keyboard::set_wanted(wanted, focused, multiline);
            if self.editing.is_none() {
                ctx.data_mut(|data| data.remove::<dialogs::Mirror>(Id::new(dialogs::MIRROR)));
            }
        }

        // The focus ring's connection with the bars, read at the end of the
        // frame and against the state the frame began in. Both halves matter:
        // full screen is entered from a key (in `handle_keys`, before anything is
        // drawn) as well as from the toolbar's own button and the Display tab's
        // checkbox (while the frame is being drawn, after the bars have been
        // asked for), so only reading it here sees every way they can come and
        // go. A toggle made during the drawing would otherwise be missed twice
        // over - the drawing already saw the old state, and the state read at
        // the start of the next frame has it gone already. One frame of delay,
        // and only for the frame the ring is drawn in. See `ring_follows_bars`.
        let ring_was = self.ring_seen;
        self.ring_seen = Self::ring_follows_bars(self.ring_seen, self.chrome.visible, start.bars_was_up, Instant::now());
        // The wall's bars coming back re-arm the clock on the wall, not on
        // whichever surface happened to own the last press.
        if ring_was.is_none() && self.ring_seen.is_some() {
            self.ring_seen_on = None;
        }
        // And the wall moving its own cursor takes down a ring that is showing:
        // a page turned by a key, a button pressed by a remote or a pointer, or a
        // swipe, and a layout that re-places the focus under the viewer, all land
        // here.
        self.ring_seen = Self::ring_follows_cursor(
            self.ring_seen,
            (self.scheduler.page(), self.scheduler.focus()),
            start.cursor_was,
            self.ring_aimed,
        );

        // The call lives in the bar, and the handset is the way out of it, so a
        // call in progress makes the bar modal: a press that would put it away
        // leaves it where it is. A panel is the exception - it needs the keys,
        // and a strip lying over a form is in the way - so it takes the bar down
        // while it is up and the bar comes back when it goes.
        //
        // What ends a call is the handset, or leaving this camera: `set_target`
        // turns the microphone off for every way of leaving - the grid, another
        // group, another layout, a double press on the picture - so that half of
        // the rule is stated once, there, rather than here.
        if self.talking && !self.tile_bar.is_open() && self.panel_anchor().is_none() {
            let dock = self.tile_bar.dock();
            self.tile_bar.show(dock, Instant::now());
        }

        // The magnified viewport's bar keeps a clock of its own, and the repaint
        // is asked for against it: a wall showing no live picture is not
        // repainting on its own, and the bar still has to go when its time is up.
        //
        // A call in progress is the exception: its bar carries the one control
        // that ends it, so it stays up for as long as the microphone is open
        // rather than going down on the idle the viewer last touched it at.
        self.finish_bar_clock(Surface::wall(ctx));
        // Written after every net that can move the focus: the next frame's
        // Back and the recording's ring answer read the focus the viewer ended
        // on, not the one a hand-off passed through.
        let focused = ctx.memory(|memory| memory.focused());
        let (owner, name, at_end) = Self::focus_outcome(focused, &self.focus_names);
        self.owner = owner;
        self.focused_name = name;
        self.focus_at_end = at_end;

        // A magnified picture and a replay ask for the next repaint as soon as
        // this one is done, rather than on a timer.
        //
        // A picture handed over once every fifty milliseconds and presented the
        // moment it is handed over lands wherever in the refresh it happened to
        // arrive: on a hundred and twenty hertz that is six refreshes one time
        // and eight the next. Measured on a screen recording of the doorbell, the
        // timer-driven view showed 155 pictures in ten seconds where twenty a
        // second is 200, with twenty-three of the gaps a full hundred
        // milliseconds; asking for a repaint every refresh showed 193, with the
        // ninetieth percentile gap down from a hundred milliseconds to sixty
        // seven. What the eye reads as a stutter is the count, not the mean the
        // counters print - which said fifty either way.
        //
        // The wall keeps its timer. The same change measured nothing the eye
        // could see on ten small tiles, and cost a third of a core: a tile hides
        // an uneven step that a magnified picture shows.
        if self.minimized.is_paused() && self.playback.is_none() {
            // Nothing is streaming and nobody can see the wall, so nothing is
            // worth animating. A window restored a moment ago was read after the
            // pause was settled for this frame: the next one has to come now.
            if self.windows.iter().any(|window| !window.minimized) {
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(Duration::from_millis(500));
            }
        } else if self.paints_one_picture() {
            ctx.request_repaint();
        } else {
            let animation = self.needs_animation();
            ctx.request_repaint_after(if animation { LIVE_REPAINT } else { Duration::from_millis(500) });
        }

        // The soft keyboard is moved by `keyboard::set_wanted` alone. egui would
        // otherwise answer its own focused `TextEdit` by asking eframe to enable
        // the window's input method, and winit toggles that through
        // `android-activity` - which hides and re-shows the keyboard around a
        // touch on the window, flickering over the field. Dropping the request
        // each frame keeps that from ever firing; the Android keyboard is not
        // egui's to move.
        #[cfg(target_os = "android")]
        ctx.output_mut(|output| output.ime = None);

        // Last, so that what the line says is what this frame actually drew:
        // the description is built only for a frame that is going to be
        // reported, and the clock is taken by name first so that reading the
        // scene does not hold a borrow of it.
        if let Some(start) = start.clock {
            let took = start.elapsed();
            if self.frame_clock.as_ref().is_some_and(|clock| clock.wants(took)) {
                let scene = self.describe_scene();
                if let Some(clock) = self.frame_clock.as_mut() {
                    clock.report(took, &scene);
                }
            }
        }
    }
}

impl XgViewApp {
    /// Drains media keys and runs the actions they ask for.
    ///
    /// Called once near the start of a frame, before the keys the window itself
    /// received are routed: a media key is its own event, not an egui one, and
    /// nothing downstream can consume or double-handle it.
    ///
    /// A one-shot `Command` acts at once. A `Hold` is different: the reader
    /// sends only the down and up of the key, with no timers of its own, and
    /// the repeat cadence lives here so every platform gets the same feel.
    /// Pressing performs the first step immediately; the next is due 400ms
    /// later and then every 150ms. Each frame wakes the context for the
    /// nearest deadline. egui has no way to cancel a wake already asked for,
    /// so a release simply stops renewing it - the pending wake costs one
    /// idle frame. A key lost with its device, or held while a modal opens or
    /// the picture stops being magnified, is dropped here as well, otherwise
    /// a release that never arrives would keep the action running forever.
    pub(super) fn pump_media(&mut self, ctx: &egui::Context) {
        use crate::media::MediaEvent;

        const FIRST_REPEAT: Duration = Duration::from_millis(400);
        const REPEAT: Duration = Duration::from_millis(150);
        const MAX_HOLD: Duration = Duration::from_secs(5);

        let modal = self.modal_is_up() || self.show_settings;

        // One pass over the queue, keeping its order. A fast tap can put both
        // the down and the up in the same batch; processing them in order makes
        // the up cancel the hold the down just started. Collecting the two
        // separately and applying releases first would let the down re-register
        // after its own release and repeat for the full five seconds.
        // A modal cancels repeats, not the whole channel. What a modal must
        // not do is leave a key held: a release swallowed while the panel is
        // open would keep the action running after it closed. So holds still
        // take their single first step - volume and zoom arrive as holds and
        // are exactly what one adjusts from the settings panel - but are not
        // registered for repetition while it is up. One-shot commands run as
        // usual too. Closing the panel can then not resume a repeat that
        // began before it opened.
        let modal_hold = modal;
        while let Ok(event) = self.media_rx.try_recv() {
            match event {
                MediaEvent::Command(command) => self.run_media_command(command, ctx),
                MediaEvent::Hold { group, command, pressed, at } => {
                    let key = (group, command);
                    if pressed {
                        // Only continuous actions may hold; a stray Hold of a
                        // one-shot action (Mute, PlayPause, a seek) must not be
                        // repeated into a flip or a walk through the timeline.
                        if !command.repeats_while_held() || !self.media_hold_allowed(command) {
                            continue;
                        }
                        if modal_hold {
                            // Volume and zoom arrive as Holds, so dropping them
                            // here would leave exactly the keys one reaches for
                            // while changing settings dead. Take the one step
                            // the press asked for, but do not register a hold:
                            // a release swallowed by the panel must not leave
                            // a repeat running after it closes.
                            self.run_media_command(command, ctx);
                            continue;
                        }
                        // A second down for a key already held is one the
                        // reader could not de-duplicate; keep the earlier
                        // deadline rather than restarting the cadence or
                        // acting on it again.
                        if !self.held_media.contains_key(&key) {
                            self.run_media_command(command, ctx);
                            self.held_media.insert(key, (at, at + FIRST_REPEAT));
                        }
                    } else {
                        self.held_media.remove(&key);
                    }
                }
                MediaEvent::DeviceLost(group) => {
                    // A key held on a device that vanished will never send its
                    // release; stop its repeats now rather than waiting for
                    // the five-second cap.
                    self.held_media.retain(|(held, _), _| held != &group);
                }
            }
        }
        if modal_hold {
            self.held_media.clear();
        }

        // A magnified view can be left while a zoom key is still held. Drop
        // such holds before looking at their deadlines, not only when a
        // deadline comes due - otherwise the old hold quietly resumes if the
        // view is magnified again within the next 400/150ms window.
        let stale: Vec<_> = self
            .held_media
            .keys()
            .filter(|(_, command)| !self.media_hold_allowed(*command))
            .cloned()
            .collect();
        for key in stale {
            self.held_media.remove(&key);
        }

        let now = Instant::now();

        // Repeat everything that came due, at most one repeat per key this
        // frame even if the UI was stalled past several deadlines. The first
        // step of a press is applied when its Hold is drained above; if that
        // press was already old enough to be due (a stalled frame), it can
        // take its first repeat here in the same frame - the cadence still
        // runs from the press, as the reader's timestamp intends.
        let mut next_wake: Option<Instant> = None;
        let due: Vec<_> = self
            .held_media
            .iter()
            .filter(|(_, (_, deadline))| *deadline <= now)
            .map(|(key, (pressed, deadline))| (key.clone(), *pressed, *deadline))
            .collect();
        for (key, pressed, _deadline) in due {
            if !self.media_hold_allowed(key.1) {
                self.held_media.remove(&key);
                continue;
            }
            // The five-second cap runs from the press, not from the last
            // repeat: a slow frame must not extend a hold indefinitely. Check
            // it before acting, so the last frame at the cap does not add one
            // more step than the hold was promised.
            if now.duration_since(pressed) >= MAX_HOLD {
                self.held_media.remove(&key);
                continue;
            }
            self.run_media_command(key.1, ctx);
            // Schedule from now, not from the old deadline: a frame that was
            // late must not catch up by firing several steps in as many frames.
            self.held_media.insert(key, (pressed, now + REPEAT));
        }
        for (_, deadline) in self.held_media.values() {
            next_wake = Some(next_wake.map_or(*deadline, |soon: Instant| soon.min(*deadline)));
        }
        if let Some(deadline) = next_wake {
            ctx.request_repaint_after(deadline.saturating_duration_since(Instant::now()));
        }
    }

    /// Whether a held action still has something to act on.
    ///
    /// Picture zoom is only meaningful on a magnified viewport; once the wall
    /// goes back to the grid a held zoom key must stop rather than wait for a
    /// viewport that is not there.
    fn media_hold_allowed(&self, command: crate::media::MediaCommand) -> bool {
        use crate::media::MediaCommand;
        if matches!(command, MediaCommand::PictureZoomIn | MediaCommand::PictureZoomOut) {
            return self.any_zoomed();
        }
        true
    }

    /// Runs one media command. All routing lives here so a key, a system media
    /// control and a future source all end up at the same actions.
    fn run_media_command(&mut self, command: crate::media::MediaCommand, ctx: &egui::Context) {
        use crate::media::MediaCommand;

        // The command arrives on the wall's frame, but its strip may belong
        // to a window. One press describes one surface; build it once.
        let surface = self.bar_surface();
        let press = BarPress::for_kind(ctx, surface, self.focus_at_end_on(surface));

        match command {
            MediaCommand::StepBack => { self.activate_bar_action(press, TileBarAction::StepBack); },
            MediaCommand::StepForward => { self.activate_bar_action(press, TileBarAction::StepForward); },
            MediaCommand::PrevEvent => { self.activate_bar_action(press, TileBarAction::PrevEvent); },
            MediaCommand::NextEvent => { self.activate_bar_action(press, TileBarAction::NextEvent); },
            MediaCommand::PlayPause => { self.activate_bar_action(press, TileBarAction::PlayPause); },
            MediaCommand::Mute => self.toggle_mute(),
            MediaCommand::VolUp => self.adjust_volume(0.05),
            MediaCommand::VolDown => self.adjust_volume(-0.05),
            MediaCommand::PictureZoomIn => self.step_picture_zoom(1.25),
            MediaCommand::PictureZoomOut => self.step_picture_zoom(1.0 / 1.25),
        }
    }

    /// Sets internal volume from a media key, the same 0.05 step the settings
    /// slider uses and the same sink the bar writes through. The toast is the
    /// only feedback a remote gets - there is no bar on the wall - so it is
    /// shown even at the 0%/100% stops, where the step changes nothing.
    fn adjust_volume(&mut self, delta: f32) {
        let value = (self.config.volume + delta).clamp(0.0, 1.0);
        if (value - self.config.volume).abs() >= f32::EPSILON {
            self.config.volume = value;
            if let Some(sink) = &self.audio {
                sink.set_volume(value);
            }
            self.mark_dirty();
        }
        let pct = (value * 100.0).round() as i64;
        self.flash(
            monitor_i18n::tr_args("toast-volume", &[("pct", pct.into())]),
            ToastKind::Info,
        );
    }

    /// The speaker switch, shared with the magnified bar and the settings row
    /// so a media key and either button flip the same state.
    fn toggle_mute(&mut self) {
        self.sound_on = !self.sound_on;
        self.config.sound_on = self.sound_on;
        self.apply_audio();
        self.mark_dirty();
        self.flash(
            monitor_i18n::tr(if self.sound_on { "toast-sound-on" } else { "toast-sound-off" }),
            ToastKind::Info,
        );
    }

    /// Steps the magnified picture's zoom about its own centre. Keys have no
    /// pointer position to aim from, so this uses [`PictureZoom::stepped`].
    fn step_picture_zoom(&mut self, delta: f32) {
        if !self.any_zoomed() {
            return;
        }
        self.picture_zoom = self.picture_zoom.stepped(delta);
    }

    /// The frame's background work: where the window sits among the others, the file
    /// dialog, the keyboard, and a close that was asked for.
    pub(super) fn pump_background(&mut self, ctx: &egui::Context) {
        // The start-up full screen is asked for here, on the first frame the
        // window is on its monitor, rather than on the viewport builder: asked
        // for there it is answered before the window has a monitor to be made
        // full screen on, and Windows then leaves it covering a window-sized
        // area - the same wrong geometry that toggling F11 twice repairs. See
        // `native_options` in `lib.rs`.
        if std::mem::take(&mut self.fullscreen_pending) {
            self.set_fullscreen(ctx, true);
        }

        // Another launch asked this window to come forward. The restore is a
        // command of its own, a frame before the focus: winit only raises a
        // window it does not consider minimised, and it looks at the state it
        // had before this frame, so sending the two together would drop the
        // focus. See `crate::instance`.
        if crate::instance::asked_to_come_forward() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            self.come_forward = true;
        } else if std::mem::take(&mut self.come_forward) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        // F1 or F2 pressed in a secondary window opened one of this window's
        // panels: bring the wall forward so the panel is actually on screen.
        // `Focus` goes through this context, so it raises the wall, not the
        // window the key came from. Spent here, a frame after the key, because
        // a viewport can only be raised from its own update.
        if std::mem::take(&mut self.activate_wall_pending) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }
        // The full screen a restored window asked for took the foreground in
        // its resize, after `with_active(false)` had done its work at creation.
        // Ask once, a few frames later, when every resize has landed: if the
        // wall still has the focus the platform ignores the request, and if it
        // lost it the wall comes back. A short, fixed wait covers both - asking
        // on the same frame is a no-op, because the platform only raises a
        // window it no longer considers frontmost.
        if let Some(since) = self.wall_to_front {
            if since.elapsed() >= Duration::from_millis(250) {
                self.wall_to_front = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
        // Windows kept the secondary windows back until the PIN passed, so
        // they were created after the wall and sit on top of it. Focus cannot
        // lift the wall - egui skips it for a window that already has focus -
        // so change the level instead: TOPMOST raises the wall above them,
        // then the configured level drops it back into the normal band, which
        // still leaves it above the windows created earlier in this frame.
        // Other platforms order windows by focus or by the compositor, where
        // the later-created window does not cover the wall this way.
        #[cfg(windows)]
        if let Some(since) = self.wall_raise_after {
            if since.elapsed() >= Duration::from_millis(250) {
                self.wall_raise_after = None;
                ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                    egui::WindowLevel::AlwaysOnTop,
                ));
                self.apply_window_level(ctx);
            }
        }

        // A suspension with a clock on it ends by itself, on the first frame
        // after the moment it named. The other kind is ended by the code that
        // began it, which knows when the thing it opened is over.
        if let OnTop::SuspendedUntil(until) = self.on_top {
            if Instant::now() >= until {
                self.set_on_top(ctx, OnTop::Configured);
            }
        }

        // The file dialog, while it is up: drawn and answered here, at the top
        // of the frame, so that a configuration it picked is the one the wall
        // behind is drawn from. See `ask_for_file`.
        self.poll_file_dialog(ctx);

        // Anything the soft keyboard typed has to be in the input queue before
        // a widget is drawn: a text field reads the events of the frame it is
        // drawn in, so a keystroke handed over later would be a frame behind.
        #[cfg(target_os = "android")]
        crate::keyboard::drain(ctx);

        if ctx.input(|input| input.viewport().close_requested()) {
            self.save_now();
            self.manager.shutdown();
            // The audio devices go here, on the thread that opened them and
            // while the channel workers above have just been stopped. eframe
            // does not return from `run_native` on the desktop - it calls
            // `std::process::exit(0)` - so the shutdowns after it in
            // `lib.rs::run` are dead code on this path, and the cpal streams
            // would otherwise be dropped by the loader's TLS callbacks during
            // teardown. Their `QuietDrop` guard makes that safe, but letting
            // them go here keeps the join on a healthy stack. See `audio::shutdown`.
            // Android has no cpal stream parked in a thread local, so this is
            // the desktop's close path only.
            #[cfg(not(target_os = "android"))]
            {
                crate::audio::shutdown();
                crate::mic::shutdown();
            }
            // A screen we switched off for a blank must not be left dark when
            // the viewer goes away - the supervisor may start us again, but
            // the display is a hardware state nobody else will restore.
            if let Err(err) = monitor_core::display_off::restore() {
                tracing::warn!(target: "xgview::display_off", %err, "cannot restore the display on exit");
            }
            // The request outlives the viewport otherwise: on the desktop this
            // is the last moment anything of ours runs.
            if let Err(err) = power::release() {
                tracing::warn!(target: "xgview::power", %err, "cannot take the wake request back");
            }
        }
    }

    /// Copy the recording answer onto every channel showing that camera.
    ///
    /// Run each frame: a camera change, a group change or a late answer all
    /// settle here without each having to remember to update the OSD. A camera
    /// with no Frigate origin gets `None`, which draws no square at all.
    fn apply_recording(&mut self) {
        let slots = self.config.active_slots();
        for (index, channel) in self.channels.iter_mut() {
            let camera = slots.get(*index).and_then(|slot| self.config.cameras.get(*slot));
            channel.recording = camera.and_then(|camera| {
                camera.frigate.as_ref()?;
                Some(self.recording.get(&camera.id).copied().unwrap_or(false))
            });
        }
    }

    /// Ask each Frigate camera whether it is recording, one task per camera.
    ///
    /// The answers come back through [`BackgroundEvent::RecordingStatus`] and
    /// land in `self.recording` on a later frame. One read per tick, never one
    /// per frame: the recorder itself only decides every ten seconds. A camera
    /// that is not from Frigate is never asked and draws no square at all.
    fn poll_recording_status(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if now < self.recording_poll_at {
            return;
        }
        self.recording_poll_at = now + RECORDING_POLL;

        let epoch = recording::epoch_now();
        // Ask by origin, not by slot: a camera shown twice is the same camera
        // and its answer is keyed by id, so one task is enough for both slots.
        let mut asked: HashSet<String> = HashSet::new();
        for camera in &self.config.cameras {
            if !camera.enabled {
                continue;
            }
            let Some(origin) = camera.frigate.clone() else {
                continue;
            };
            if !asked.insert(camera.id.clone()) {
                continue;
            }
            let credentials = camera
                .mse_username
                .clone()
                .map(|user| (user, camera.mse_password.clone().unwrap_or_default()));
            recording::poll_one(
                &self.handle,
                &self.events_tx,
                camera.id.clone(),
                origin,
                credentials,
                epoch,
            );
        }
        // The next tick needs a frame to run in even on a still wall: a paused
        // recording or a frozen camera asks for no repaints of its own.
        ctx.request_repaint_after(RECORDING_POLL);
    }

    /// Ask each ONVIF camera for the wall clock it prints on the picture, one
    /// task per camera. The answer is kept by id in the core's camera clock and
    /// read by the tile's corner; no event is posted back, because nothing in
    /// the application needs to change when a number arrives - the next frame
    /// simply draws a different time.
    ///
    /// A read at start and every half hour afterwards keeps the corner in step
    /// with a device that is set forward, without a request per frame. Cameras
    /// of another origin are left alone: their clock is not the one on the wall.
    ///
    /// A camera that has never answered is tried again in a few seconds rather
    /// than left on the client's clock for the whole half hour: at start the
    /// device may still be coming up, and a wall with no clock yet is the case
    /// where an answer matters most. Once every ONVIF camera has answered,
    /// the slow cadence takes over.
    fn poll_camera_clocks(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if now < self.camera_clock_poll_at {
            return;
        }

        let mut asked: HashSet<String> = HashSet::new();
        let mut awaiting = false;
        for camera in &self.config.cameras {
            if !camera.enabled || camera.origin != CameraOrigin::Onvif {
                continue;
            }
            if !asked.insert(camera.id.clone()) {
                continue;
            }
            if monitor_core::camera_clock::difference_of(&camera.id).is_none() {
                awaiting = true;
            }
            let host = camera.host.clone();
            if host.is_empty() {
                continue;
            }
            let port = camera.onvif_port;
            let credentials = camera
                .username
                .clone()
                .map(|user| OnvifCredentials::new(user, camera.password.clone().unwrap_or_default()));
            let id = camera.id.clone();
            let handle = self.handle.clone();
            handle.spawn(async move {
                let endpoint = format!("http://{host}:{port}/onvif/device_service");
                let Ok(client) = OnvifClient::new(endpoint, credentials) else {
                    return;
                };
                monitor_core::camera_clock::refresh(&id, &client).await;
            });
        }
        let next = if awaiting {
            CAMERA_CLOCK_RETRY
        } else {
            monitor_core::camera_clock::REFRESH
        };
        self.camera_clock_poll_at = now + next;
        ctx.request_repaint_after(next);
    }

    /// What the background jobs answered since the last frame, and the press in
    /// flight - both read before anything is drawn.
    ///
    /// `poll_events` is the manager's queue; this is everything that has to be
    /// in hand before a widget is drawn, which includes it.
    pub(super) fn collect_events(&mut self, ctx: &egui::Context) {
        // Read before the keys are handed out: `handle_keys` takes the ones the
        // application acts on out of the queue, and the bars still have to know
        // a viewer was there. What counts as asking for them is the whole of
        // `viewer_active`.
        self.chrome.input_seen = self.viewer_active(ctx);
        // And the press in flight is tracked before anything is drawn: the
        // release that closes the magnified viewport's bar is read against it.
        self.track_tap(Surface::wall(ctx));
        // A tap asks for the strip, but only once egui's double-click window has
        // passed: the second tap of a double press is the way back to the grid,
        // and the first must not put the strip on screen on its way there. See
        // `tile_bar_overlay`.
        if let Some(at) = self.tap_open_at {
            let now = Instant::now();
            if now >= at {
                self.tap_open_at = None;
                if self.any_zoomed() && !self.tile_bar.is_open() {
                    self.tile_bar.show(tilebar::Dock::Bottom, now);
                }
            } else {
                ctx.request_repaint_after(at - now);
            }
        }

        self.poll_recording_status(ctx);
        self.poll_camera_clocks(ctx);
        self.poll_events(ctx);
        self.update_network_traffic();
        self.apply_recording();
        self.poll_sealing();
        self.poll_talk_test();
        // An answer comes back with the wall drawn a frame or two after it was
        // asked for, so the frame it lands in has to come on its own.
        if self.sealing.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    /// The strips the platform reserves and the two bars, then the bands they leave
    /// behind for the pointer to find them by.
    pub(super) fn draw_chrome(&mut self, ctx: &egui::Context) {
        // Android: the navigation bar keeps a strip along one edge, and which
        // edge that is belongs to the device - a landscape phone carries it
        // along a short edge, a tablet whose natural orientation is landscape
        // along the bottom one. The wall leaves exactly that strip free, so no
        // control sits under the bar. A television and an external display have
        // no navigation bar, so those insets are zero and everything stays edge
        // to edge. The notch is separate: it is reserved even with the bars
        // hidden, as a top strip upright, a bottom strip when the device is held
        // the other way up, and a side strip on its side, because a toolbar or
        // tile drawn under it cannot be used. The activity reports only the
        // notch when the bars are hidden, and the notch and the bar together
        // when they are reserved; see `MainActivity.applySystemBars`.
        #[cfg(target_os = "android")]
        let (inset_left, inset_top, inset_right, inset_bottom) = {
            crate::android::set_reserve_navigation_bar(self.config.reserve_navigation_bar);
            crate::android::insets_px()
        };
        #[cfg(not(target_os = "android"))]
        let (inset_left, inset_top, inset_right, inset_bottom) = (0_i32, 0_i32, 0_i32, 0_i32);
        let pixels_per_point = ctx.pixels_per_point();
        let inset_left = inset_left as f32 / pixels_per_point;
        let inset_top = inset_top as f32 / pixels_per_point;
        let inset_right = inset_right as f32 / pixels_per_point;
        let inset_bottom = inset_bottom as f32 / pixels_per_point;
        if inset_left >= 1.0 {
            egui::SidePanel::left("xgview-gutter-left")
                .resizable(false)
                .exact_width(inset_left)
                .frame(egui::Frame::default().fill(theme::BACKGROUND))
                .show(ctx, |_| {});
        }
        if inset_right >= 1.0 {
            egui::SidePanel::right("xgview-gutter-right")
                .resizable(false)
                .exact_width(inset_right)
                .frame(egui::Frame::default().fill(theme::BACKGROUND))
                .show(ctx, |_| {});
        }
        if inset_top >= 1.0 {
            egui::TopBottomPanel::top("xgview-gutter-top")
                .resizable(false)
                .exact_height(inset_top)
                .frame(egui::Frame::default().fill(theme::BACKGROUND))
                .show(ctx, |_| {});
        }
        if inset_bottom >= 1.0 {
            egui::TopBottomPanel::bottom("xgview-gutter-bottom")
                .resizable(false)
                .exact_height(inset_bottom)
                .frame(egui::Frame::default().fill(theme::BACKGROUND))
                .show(ctx, |_| {});
        }

        // In full screen the bars fade out when the wall is left alone; see
        // `chrome_visible`. The row is not inset on the right: the version
        // label that ends it is what keeps the touch screen's back-gesture band
        // clear of the controls; see `toolbar`.
        //
        // Whether the band of each bar has to be claimed this frame is read
        // *before* the bars are asked for, because the frame a press in a band
        // brings them back in is one of the frames that has to claim it.
        let bands_hidden = !self.chrome.visible;
        let bars = self.chrome_visible();
        if bars {
            let toolbar = egui::TopBottomPanel::top("xgview-toolbar").show(ctx, |ui| self.toolbar(ui));
            let status = egui::TopBottomPanel::bottom("xgview-status").show(ctx, |ui| self.status_bar(ui));
            // Kept past this frame, when the bars are gone: the band a bar
            // occupies is the pointer's way of asking for it back. See
            // `Chrome::bars`.
            self.chrome.bars = Some((toolbar.response.rect, status.response.rect));
        } else {
            // The bar is gone, and with it anything it could hand the remote's
            // focus to: keeping the list would point the focus at a control
            // that is not on screen.
            self.toolbar_items.clear();
            self.status_author = None;
            // A pointer the viewer cannot see is a pointer they cannot aim. The
            // bars stay away - moving the mouse is not a request for them - but
            // the cursor comes back with the first movement, so that a viewer
            // can find the band they are meant to press.
            if ctx.input(|input| input.pointer.is_moving()) {
                ctx.set_cursor_icon(egui::CursorIcon::Default);
            } else {
                ctx.set_cursor_icon(egui::CursorIcon::None);
            }
        }
        // The same pointer door a secondary window gets: the band a bar sat
        // in is the way to ask for it back, and it has to be the pointer's
        // alone so a press there does not also move a tile. See
        // `XgViewApp::paint_bar_bands`.
        // The same answer the gate above used: a window's magnification is
        // still a magnified picture while it is borrowed, even though the
        // scheduler then holds the wall's own (empty) claim. Asking the
        // scheduler alone drew a band the gate refused to open, swallowing a
        // press in it. See `XgViewApp::viewer_active`.
        XgViewApp::paint_bar_bands(ctx, self.chrome.bars, bands_hidden, self.any_zoomed());
    }

    /// The wall, the panel over it, the windows and the pickers, and the save that
    /// ends the drawing.
    /// The camera form and the removal question belong to the surface that
    /// asked for them. Both frames call this with their own context; a modal
    /// owned elsewhere is left for that surface, never painted here. Keeping
    /// the paint and its dirty marking in one place is what lets a window open
    /// the same dialog a tile on the wall opens.
    fn draw_camera_modals_for(&mut self, ctx: &egui::Context, kind: SurfaceKind) {
        if self.camera_edit.is_open_on(kind) && self.camera_edit_window(ctx) {
            self.mark_dirty();
        }
        if self.remove_confirm.is_open_on(kind) && self.remove_confirm_window(ctx) {
            self.mark_dirty();
        }
    }

    pub(super) fn draw_wall(&mut self, ctx: &egui::Context) {
        if self.show_settings {
            egui::SidePanel::right("xgview-settings")
                .default_width(SETTINGS_WIDTH)
                .min_width(SETTINGS_MIN_WIDTH)
                .show(ctx, |ui| self.settings_panel(ui));
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::default().fill(if self.picture_on_layer() {
                // See-through, so the picture scanned out under this window
                // shows where the wall paints nothing. A one-cell grid has no
                // such picture and gets the wall's own background instead.
                egui::Color32::TRANSPARENT
            } else {
                theme::BACKGROUND
            }))
            .show(ctx, |ui| {
                let area = ui.available_rect_before_wrap();
                if self.startup_locked {
                    // Nothing of the wall is drawn behind the start-up keypad:
                    // no grid, no pictures, no bars. A plain fill rather than
                    // the blank's clock, because there is nothing to say here
                    // except the question the keypad is asking.
                    ui.painter().rect_filled(
                        area,
                        egui::CornerRadius::ZERO,
                        egui::Color32::BLACK,
                    );
                } else {
                    self.draw_grid(ui);
                }
                // The floating page arrows sit at the very edges the magnified
                // viewport's bar is docked to, and are drawn after the wall - so
                // they would lie on top of it. The bar is the surface in use
                // while it is up, and the bars' own page buttons are still
                // there; the arrows come back with the picture once it goes.
                //
                // Which is also why, with a picture scanning out of its own
                // surface, the overlay draws a second copy of them: this one is
                // under that picture. Both ask `page_arrows_shown`, and both put
                // them where `portrait_page_arrow_sides` says; only this copy
                // takes the presses.
                if self.page_arrows_shown() {
                    self.portrait_page_buttons(ui, area);
                }
            });

        if self.discovery.open {
            let handle = self.handle.clone();
            let events = self.events_tx.clone();
            if dialogs::add_devices_window(
                ctx,
                &mut self.discovery,
                &mut self.config,
                &handle,
                &events,
                &mut self.nav,
                &mut self.body_scroll,
            ) {
                self.needs_sync = true;
                self.mark_dirty();
            }
            // A form press has no background event to answer it, so its error
            // is handed here for the same toast the discovery jobs get.
            if let Some(error) = self.discovery.toast_error.take() {
                self.flash(error, ToastKind::Error);
            }
            // The manual tab's test button: the dialog has no runtime, so the
            // press comes back here and is played like the edit window's.
            if std::mem::take(&mut self.discovery.talk_test) {
                let result = self.discovery.manual.build();
                match result {
                    Ok(source) => self.spawn_test_tone(source),
                    Err(error) => self.flash(error, ToastKind::Error),
                }
            }
            // The window closed itself - its cross, or Back - so the button it
            // was opened from takes the focus again.
            if !self.discovery.open {
                let restore_focus = self.discovery.from.take();
                self.set_restore_focus(restore_focus, SurfaceKind::Wall);
            }
        }

        self.draw_camera_modals_for(ctx, SurfaceKind::Wall);
        if self.access_pin.is_open_on(SurfaceKind::Wall) {
            self.access_pin_window(ctx);
        }
        if self.pin_setup.is_open_on(SurfaceKind::Wall) {
            self.pin_setup_window(ctx);
        }
        self.system_confirm_window(ctx);
        if self.passphrase_window(ctx) {
            self.mark_dirty();
        }
        self.download_panel_window(ctx);

        // The picker is drawn by the window it belongs to while it belongs to
        // one; here it is the wall's own. A picker whose window has gone is
        // closed rather than left invisible.
        if self.layout_picker.owner() == SurfaceKind::Wall {
            self.draw_layout_picker(ctx);
        } else if !self.layout_picker.is_open() {
            self.layout_picker.close();
        }
        // An editor opened in a window is painted there; only the wall's own
        // is drawn on this frame, and its answer is applied to the wall.
        if self.layout_editor.is_open_on(SurfaceKind::Wall) {
            let (_, finished) = self.draw_layout_editor(ctx);
            self.finish_layout_editor(finished, SurfaceKind::Wall);
        }
        self.draw_portrait_aspect_picker(ctx);
        self.draw_combined_info_picker(ctx);
        self.draw_toast(ctx, SurfaceKind::Wall);
        self.draw_exit_hint(ctx);
        // After everything else, and on its own layer: the blank covers the
        // toolbar, the status bar and the tiles, not only the wall.
        if self.blackout_on {
            self.blackout.draw(ctx, self.time);
        }
        self.autosave();
    }
}

impl XgViewApp {
    /// What this frame was drawing, for a frame that ran long.
    ///
    /// One line, read beside the milliseconds: a stutter on the wall, a stutter
    /// with a panel over it and a stutter on a magnified picture are three
    /// different problems, and the number alone does not say which one was seen.
    fn describe_scene(&self) -> String {
        let mut what = String::from(if self.scheduler.is_zoomed() { "magnified" } else { "wall" });
        if self.show_settings {
            what.push_str(&format!(" settings={:?}", self.settings_tab));
        }
        if self.layout_editor.is_open() {
            what.push_str(" layout-editor");
        }
        if self.layout_picker.is_open() {
            what.push_str(" layouts");
        }
        if self.blackout_on {
            what.push_str(" blank");
        }
        if self.talking {
            what.push_str(" call");
        }
        what.push_str(&format!(
            " channels={} textures={} decoder={}",
            self.channels.len(),
            self.textures.len(),
            self.decoder
        ));
        what
    }
}

/// Whether a camera's sub stream address was guessed from its main URL.
///
/// The badge this feeds is about where the address came from, not about what it
/// looks like. An ONVIF profile that produced `…/videoSub` (Foscam's `prof1`) is
/// a real address even though it reads exactly like what the `/videoMain` ->
/// `/videoSub` rule would have derived. `sub_profile` records that a profile
/// produced it, so a camera that has one is never shown as inferred.
fn sub_is_derived(camera: &CameraSource, sub: &str) -> bool {
    camera.sub_profile.is_none()
        && sub == monitor_core::model::infer_sub_stream(&camera.rtsp_main).unwrap_or_default()
}

/// How long the viewer has been running, in the units its language names.
///
/// The seconds are always there, so the line moves while the page is open even
/// when the viewer has been up for days; every unit above them that has a value
/// is named too, and one that is left at zero between two that are not is
/// still named, so the parts always read in order.
fn uptime_text(elapsed: Duration) -> String {
    let unit = |value: u64, key: &str| monitor_i18n::tr_args(key, &[("n", (value as usize).into())]);
    let total = elapsed.as_secs();
    let (days, hours, minutes, seconds) =
        (total / 86_400, total % 86_400 / 3_600, total % 3_600 / 60, total % 60);
    let mut parts = Vec::new();
    if days > 0 {
        parts.push(unit(days, "about-duration-days"));
    }
    if days > 0 || hours > 0 {
        parts.push(unit(hours, "about-duration-hours"));
    }
    if days > 0 || hours > 0 || minutes > 0 {
        parts.push(unit(minutes, "about-duration-minutes"));
    }
    parts.push(unit(seconds, "about-duration-seconds"));
    parts.join(" ")
}

/// This frame's pinch, as the devices reported it: how far the fingers spread
/// since the frame before - a ratio, `1.0` for unchanged - and where they are, in
/// screen points.
///
/// A touch screen counts its own fingers and says where their middle is; a
/// trackpad has no fingers to count and sends zoom events instead (a mouse's
/// zoom-modified wheel arrives as the same factor), aimed where the pointer is.
/// Both are read here, so that a gesture has one answer rather than two, and
/// neither is taken out of the queue - what the frame holds is what the devices
/// sent.
///
/// `area` is the wall: a gesture made over a panel or a bar belongs to whatever
/// is there, and the picture behind it is not what is being pushed in.
fn pinch_frame(input: &egui::InputState, area: Rect) -> Option<(f32, egui::Pos2)> {
    if let Some(touch) = input.multi_touch() {
        return area.contains(touch.center_pos).then_some((touch.zoom_delta, touch.center_pos));
    }
    let delta = input.zoom_delta();
    if delta == 1.0 {
        return None;
    }
    let at = input.pointer.hover_pos()?;
    area.contains(at).then_some((delta, at))
}

/// How much the plain wheel asked to push the picture in by this frame, if it was
/// turned - and where, in screen points.
///
/// A wheel turned with the zoom modifier - Cmd on macOS, Ctrl elsewhere - is the
/// *other* kind of wheel zoom, and [`pinch_frame`] reads it along with a
/// trackpad's pinch. This one is the plain wheel, which egui reads as a scroll,
/// because everywhere else in the interface there is something to scroll: in the
/// magnified viewport there is not, and the picture is what the wheel is over.
///
/// The factor is egui's own - `speed` is its `scroll_zoom_speed` and the delta is
/// the one it has already smoothed - so a plain wheel and a zoom-modified one
/// push the picture in by the same amount per notch, and the smoothing adds up to
/// the same total because the factors multiply. A wheel turned anywhere the
/// interface scrolls is not ours to read, which is what `area` says.
fn wheel_frame(input: &egui::InputState, speed: f32, area: Rect) -> Option<(f32, egui::Pos2)> {
    // `Modifiers::COMMAND`, which egui's own `zoom_modifier` is set to.
    if input.modifiers.command {
        return None;
    }
    let scrolled = input.smooth_scroll_delta.x + input.smooth_scroll_delta.y;
    if scrolled == 0.0 {
        return None;
    }
    let at = input.pointer.hover_pos()?;
    area.contains(at).then(|| ((speed * scrolled).exp(), at))
}

/// How far the magnified picture was dragged this frame, in points, if it was.
///
/// The pointer's own movement, rather than a tile's drag: a magnified viewport is
/// one picture over the whole wall, and there is nothing beside it to catch a
/// drag as one. A gesture made with two fingers is not a drag of its own - the
/// pointer follows the first of them - and a press that began on a bar belongs to
/// the bar, which is why where it began is what decides.
///
/// The frame the finger lands on is not a movement. `egui` measures a frame's
/// movement from wherever the pointer was *last seen*, and a touch screen has no
/// pointer between touches: the position it remembers is the last place a finger
/// was lifted from. So the first frame of every drag reports the distance between
/// two unrelated touches - the picture jumped by it, once, the moment a finger
/// touched down anywhere but where the last one left.
fn drag_frame(input: &egui::InputState, area: Rect) -> Option<egui::Vec2> {
    if input.pointer.any_pressed() {
        return None;
    }
    let delta = input.pointer.delta();
    if delta == egui::Vec2::ZERO || input.multi_touch().is_some() {
        return None;
    }
    let origin = input.pointer.press_origin()?;
    area.contains(origin).then_some(delta)
}

/// Whether a point is in the strip the magnified bar occupies along its edge.
///
/// The bar reaches [`tilebar::DEPTH`] points in from the picture edge, and its
/// activation band is shallower, so this covers both. A gesture that starts here
/// belongs to the bar, not the picture behind it: a finger's tap carries a little
/// movement, and reading that as a pan puts the bar away before it can be used.
/// Upright, the picture's top edge is the screen's right one and its bottom the
/// left, the same mapping the bar itself uses.
fn in_tile_bar_strip(pos: egui::Pos2, area: Rect, rotated: bool, dock: tilebar::Dock) -> bool {
    let depth = tilebar::DEPTH;
    match (rotated, dock) {
        (false, tilebar::Dock::Top) => pos.y <= area.top() + depth,
        (false, tilebar::Dock::Bottom) => pos.y >= area.bottom() - depth,
        (true, tilebar::Dock::Top) => pos.x >= area.right() - depth,
        (true, tilebar::Dock::Bottom) => pos.x <= area.left() + depth,
    }
}

/// The bands between `outer` and `inner`, skipping the ones with no area.
///
/// Where a picture on a surface of its own does not fill the screen, these are
/// the rectangles beside it: the wall paints nothing there (the picture's view
/// is placed at `inner` and the wall's frame is behind it), so something above
/// the picture has to. The same rectangles cover the picture's view when it is
/// scaled past that box, which is what a pinch does to it.
fn bands_around(outer: Rect, inner: Rect) -> Vec<Rect> {
    let inner = inner.intersect(outer);
    [
        Rect::from_min_max(outer.min, egui::pos2(outer.max.x, inner.min.y)),
        Rect::from_min_max(egui::pos2(outer.min.x, inner.max.y), outer.max),
        Rect::from_min_max(
            egui::pos2(outer.min.x, inner.min.y),
            egui::pos2(inner.min.x, inner.max.y),
        ),
        Rect::from_min_max(
            egui::pos2(inner.max.x, inner.min.y),
            egui::pos2(outer.max.x, inner.max.y),
        ),
    ]
    .into_iter()
    .filter(|band| band.width() > 0.5 && band.height() > 0.5)
    .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn parking_forgets_the_session_but_keeps_the_camera() {
        let mut channel = ChannelUi {
            state: ConnectionState::Streaming,
            detail: Some(Diagnostic::NothingThere),
            stream: Some(StreamKind::Main),
            codec: Some("h264".into()),
            hardware: true,
            audio: true,
            audio_known: true,
            width: Some(1280),
            height: Some(720),
            main_size: Some((1920, 1080)),
            fps: 25.0,
            bitrate_kbps: 2000.0,
            total_frames: 1234,
            recording: Some(true),
            switching_from: Some(StreamKind::Sub),
            ..Default::default()
        };
        channel.park();
        assert_eq!(channel.state, ConnectionState::Suspended);
        assert!(channel.detail.is_none());
        assert!(channel.switching_from.is_none());
        assert!(channel.codec.is_none());
        assert!(!channel.hardware);
        assert!(channel.width.is_none());
        assert!(channel.height.is_none());
        assert!(channel.main_size.is_none());
        assert_eq!(channel.fps, 0.0);
        assert_eq!(channel.bitrate_kbps, 0.0);
        assert_eq!(channel.total_frames, 0);
        // Camera facts outlive the session.
        assert!(channel.audio && channel.audio_known);
        assert_eq!(channel.recording, Some(true));
    }

    #[test]
    fn network_traffic_rates_come_from_byte_differences() {
        let start = Instant::now();
        let mut traffic = NetworkTraffic::default();

        assert_eq!(traffic.current_mbps(), 0.0);
        assert_eq!(traffic.average_mbps(), 0.0);

        // A megabit is 125_000 bytes. Ten seconds at one megabit a second
        // puts 1_250_000 bytes on the wire.
        for second in 0..=10 {
            traffic.sample(start + Duration::from_secs(second), second * 125_000);
        }
        assert!((traffic.current_mbps() - 1.0).abs() < 0.001);
        assert!((traffic.average_mbps() - 1.0).abs() < 0.001);
    }

    #[test]
    fn network_traffic_average_is_the_bytes_over_the_whole_window() {
        let start = Instant::now();
        let mut traffic = NetworkTraffic::default();

        // 1 Mbps for the first forty seconds, 2 Mbps for the next thirty:
        // the sixty-second window is ten through seventy, so it holds
        // thirty seconds of each and averages 1.5 Mbps. A snapshot at t is
        // the bytes received before t, hence sample before adding this
        // second's bytes.
        let mut total = 0u64;
        for second in 0..=70 {
            traffic.sample(start + Duration::from_secs(second), total);
            total += if second < 40 { 125_000 } else { 250_000 };
        }
        assert!((traffic.average_mbps() - 1.5).abs() < 0.001);
    }

    #[test]
    fn network_traffic_reads_zero_when_the_counter_stops() {
        let start = Instant::now();
        let mut traffic = NetworkTraffic::default();

        for second in 0..=5 {
            traffic.sample(start + Duration::from_secs(second), second * 250_000);
        }
        assert!((traffic.current_mbps() - 2.0).abs() < 0.001);

        // The wire goes quiet: the counter stops climbing while snapshots go
        // on, so the current rate falls at once and the minute average does
        // so once the busy seconds leave its window - no gap bookkeeping.
        for second in 6..=12 {
            traffic.sample(start + Duration::from_secs(second), 1_250_000);
        }
        assert_eq!(traffic.current_mbps(), 0.0);
        for second in 13..=80 {
            traffic.sample(start + Duration::from_secs(second), 1_250_000);
        }
        assert_eq!(traffic.average_mbps(), 0.0);
    }

    #[test]
    fn network_traffic_keeps_one_snapshot_a_second_and_a_minute_of_them() {
        let start = Instant::now();
        let mut traffic = NetworkTraffic::default();

        traffic.sample(start, 0);
        traffic.sample(start + Duration::from_millis(500), 500_000);
        assert_eq!(traffic.samples.len(), 1, "a snapshot less than a second later is ignored");

        for second in 1..=120 {
            traffic.sample(start + Duration::from_secs(second), second * 125_000);
        }
        // One at the start plus at most sixty-one inside the window: the
        // oldest snapshots past the minute must have been dropped.
        assert!(traffic.samples.len() <= 62, "snapshots older than the window are dropped");
    }

    use super::*;
    use egui::{Pos2, pos2};

    /// The band the two bars were drawn in, as `chrome.bars` holds it.
    fn bars() -> Option<(Rect, Rect)> {
        Some((
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 36.0)),
            Rect::from_min_max(pos2(0.0, 690.0), pos2(1280.0, 720.0)),
        ))
    }

    /// A window opened by a control in the panel is drawn at the top of the
    /// *next* frame. If the one-shot hand-off is spent on the opening frame,
    /// before its first row exists, the focus stays on the wall behind it and
    /// the arrows never reach the window - the file picker's failure. Waiting
    /// for the anchor keeps the hand-off for the frame it can do something.
    #[test]
    fn a_window_drawn_a_frame_late_is_not_handed_the_focus_too_soon() {
        let ctx = egui::Context::default();
        let mut modal: Modal<()> = Modal::default();
        let row = Id::new("first-row");

        modal.open(());
        assert!(!modal.hand_off_when(&ctx, false, false), "no row has been drawn yet");
        assert!(ctx.memory(|memory| memory.focused()).is_none());

        modal.anchor = Some(row);
        assert!(modal.hand_off_when(&ctx, true, false), "the frame its rows were drawn on");
        assert_eq!(ctx.memory(|memory| memory.focused()), Some(row));
        assert!(!modal.hand_off_when(&ctx, true, false), "and only that frame");
    }

    /// The sub badge is about provenance, not shape: a Foscam's ONVIF sub stream
    /// is byte-identical to what the URL rule would derive, and must not be
    /// reported as inferred.
    #[test]
    fn a_sub_stream_a_profile_produced_is_not_reported_as_derived() {
        let mut camera = CameraSource::new("front door", "rtsp://10.0.0.1:88/videoMain");
        camera.rtsp_sub = Some("rtsp://10.0.0.1:88/videoSub".to_string());
        // The rule's own answer, with no profile behind it: derived.
        assert!(sub_is_derived(&camera, camera.rtsp_sub.as_deref().unwrap()));
        // The same address, produced by profile `prof1`: not derived.
        camera.sub_profile = Some("prof1".to_string());
        assert!(!sub_is_derived(&camera, camera.rtsp_sub.as_deref().unwrap()));
        // An address the rule would never produce is never reported as derived.
        camera.sub_profile = None;
        camera.rtsp_sub = Some("rtsp://10.0.0.1:88/low".to_string());
        assert!(!sub_is_derived(&camera, camera.rtsp_sub.as_deref().unwrap()));
    }

    /// What a viewer does while watching a wall must not bring the bars back:
    /// they take their height from the wall, so every tile would move under the
    /// press, and slide back a moment later.
    #[test]
    fn wall_keys_and_wall_presses_do_not_ask_for_the_bars() {
        for key in [
            Key::ArrowLeft,
            Key::ArrowRight,
            Key::ArrowUp,
            Key::ArrowDown,
            Key::Enter,
            Key::Space,
            Key::PageUp,
            Key::PageDown,
            Key::Num1,
            Key::Num2,
            Key::Num3,
            Key::Num4,
            Key::Num5,
            Key::Num6,
            Key::Num7,
            Key::Num8,
            Key::Num9,
            Key::Num0,
        ] {
            assert!(XgViewApp::wall_key(key), "{key:?} acts on the wall");
            assert!(!XgViewApp::wall_event(bars(), true, true, &press(key)), "{key:?} acts on the wall");
        }
        // A press on the picture, magnifying or not, is a press on the picture.
        assert!(!XgViewApp::in_a_bar_band(bars(), Pos2::new(640.0, 360.0)));
        assert!(!XgViewApp::wall_event(bars(), true, true, &egui::Event::PointerButton {
            pos: Pos2::new(640.0, 360.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        }));
        // The release that ends that press is not a request of its own, wherever
        // it lands: a tap arrives as a press and a release, and reading the
        // release as the viewer would put the bars back under every touch on the
        // wall.
        for pos in [Pos2::new(640.0, 360.0), Pos2::new(640.0, 12.0)] {
            assert!(
                !XgViewApp::wall_event(bars(), true, true, &egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::NONE,
                }),
                "a release at {pos:?} ends a press, it does not ask for anything"
            );
        }
        // A press in the band a bar sat in is the pointer asking for it back.
        assert!(XgViewApp::in_a_bar_band(bars(), Pos2::new(640.0, 12.0)));
        assert!(XgViewApp::in_a_bar_band(bars(), Pos2::new(640.0, 705.0)));
        // The band is read by height, so a rectangle measured before the window
        // reached the size it ends up on still answers for a press near its edge.
        assert!(XgViewApp::in_a_bar_band(bars(), Pos2::new(9000.0, 12.0)));
        // Before the bars have been drawn once there is no band to press, and a
        // press anywhere is a press on the wall.
        assert!(!XgViewApp::in_a_bar_band(None, Pos2::new(640.0, 12.0)));
    }

    /// Magnified with the bars away, the band along the top and bottom of the
    /// picture is that viewport's own bar being asked for, and not the menus:
    /// the two bands are the same part of the screen there, and one press cannot
    /// be both. On the grid, and magnified with the bars on screen, the band is
    /// the bars' as it always was.
    #[test]
    fn the_magnified_band_asks_for_the_viewport_bar_and_not_the_menus() {
        let band = egui::Event::PointerButton {
            pos: Pos2::new(640.0, 12.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        };
        // `band_is_a_door` is false in the one state where the bands coincide.
        assert!(XgViewApp::wall_event(bars(), true, true, &band), "the band is the bars'");
        assert!(
            !XgViewApp::wall_event(bars(), true, false, &band),
            "magnified with the bars away, the band belongs to the viewport's bar"
        );

        // A press on the picture is the picture in either state.
        let picture = egui::Event::PointerButton {
            pos: Pos2::new(640.0, 360.0),
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        };
        assert!(!XgViewApp::wall_event(bars(), true, true, &picture));
        assert!(!XgViewApp::wall_event(bars(), true, false, &picture));
    }

    /// The ring is a cursor for a wall that is being operated. It is off until
    /// the viewer makes an input the first time - a fresh run shows the picture,
    /// not a cursor standing on it - and it stands for [`RING_IDLE`] after one,
    /// on its own clock rather than the bars'.
    #[test]
    fn the_ring_stands_after_an_input_and_no_longer() {
        let now = Instant::now();
        assert!(!XgViewApp::ring_standing(None, now), "nothing has been touched yet");
        // An input a moment ago: the ring stands.
        assert!(XgViewApp::ring_standing(Some(now - Duration::from_secs(1)), now));
        assert!(
            XgViewApp::ring_standing(Some(now - RING_IDLE + Duration::from_millis(100)), now),
            "a moment inside the idle"
        );
        // The idle itself - its own clock, whatever the bars' is set to - and
        // after it: gone.
        assert!(!XgViewApp::ring_standing(Some(now - RING_IDLE), now), "the idle itself");
        assert!(
            !XgViewApp::ring_standing(Some(now - RING_IDLE - Duration::from_secs(1)), now),
            "and after it"
        );
    }

    /// A window of this program owns the ring's two ends as well: its arrows
    /// are not an aim at the picture behind it, and the ring is not drawn while
    /// it is up. Both halves are needed - the first keeps a ring from being
    /// armed inside a form, the second keeps one that was already standing when
    /// the form opened from showing outside it, since a magnified picture's ring
    /// is drawn around its edge and the window does not cover that.
    #[test]
    fn a_window_of_this_program_keeps_the_ring_off_the_picture() {
        let now = Instant::now();
        let arrow_in_a_form = Keys { down: true, ..Default::default() };
        assert!(
            XgViewApp::ring_keys(&arrow_in_a_form, true),
            "on the wall the same key is an aim"
        );
        assert!(!XgViewApp::ring_armed_by(&arrow_in_a_form, true, true), "a form has it");
        assert!(XgViewApp::ring_armed_by(&arrow_in_a_form, true, false));

        let armed = Some(now - Duration::from_secs(1));
        assert!(XgViewApp::ring_visible(armed, false, now));
        assert!(!XgViewApp::ring_visible(armed, true, now), "a window covers it");
        assert!(!XgViewApp::ring_visible(None, false, now));
    }

    /// The bars are the ring's only connection, and it is at the two ends of
    /// their life: they arm it as they appear and take it with them as they go.
    /// Neither of them is a gate the ring is drawn behind - a wall driven with
    /// the bars away must keep its ring, or the one case the ring exists for is
    /// the one it cannot be drawn in.
    #[test]
    fn the_bars_arm_the_ring_as_they_appear_and_take_it_as_they_go() {
        let now = Instant::now();
        let used = Some(now - Duration::from_secs(1));
        let follows = XgViewApp::ring_follows_bars;

        // Coming up: armed, whatever the ring was doing before.
        assert_eq!(follows(used, true, false, now), Some(now), "the bars appeared");
        assert_eq!(follows(None, true, false, now), Some(now), "the bars appeared");
        // Going: taken away with them, however recently it was armed.
        assert_eq!(follows(used, false, true, now), None, "the bars went");
        assert_eq!(follows(None, false, true, now), None, "the bars went");
        // Either of them on its own: the ring keeps its own clock. In full
        // screen the bars are away most of the time and the wall is still being
        // driven, which is exactly this case.
        assert_eq!(follows(used, false, false, now), used, "the bars were away and stay away");
        assert_eq!(follows(used, true, true, now), used, "the bars were up and stay up");
        assert_eq!(follows(None, false, false, now), None, "the bars were away and stay away");
    }

    /// The picture's own surfaces are not the menus: the recording's strip and
    /// the save panel it opens. Asking for the bars from either is visible
    /// damage - they take their height from the wall, so the picture shrinks
    /// under the form the viewer is filling in.
    #[test]
    fn a_press_on_the_pictures_own_surfaces_does_not_ask_for_the_bars() {
        let control = crate::tilebar::control(0);
        let elsewhere = Id::new("a tile");
        let surface = XgViewApp::on_picture_surface;

        // The save panel: any focus at all inside it is the panel's, and a
        // frame in which it has not asked for a control yet counts too.
        assert!(surface(false, true, Some(control), false, false), "the save panel is up");
        assert!(surface(false, true, None, false, false), "the save panel, before its first focus");
        // The strip: only its own controls, or the strip itself.
        assert!(surface(true, false, Some(control), false, false), "a control of the strip");
        assert!(surface(true, false, None, true, false), "the strip has the focus");
        // A strip that is merely up leaves the remote on the wall.
        assert!(!surface(true, false, Some(elsewhere), false, false), "a strip that is only drawn");
        assert!(!surface(true, false, None, false, false), "nothing focused at all");
        // The PIN keypad owns every key while it is up: an arrow on its buttons
        // is not a request for the bars behind a full-screen wall.
        assert!(surface(false, false, Some(elsewhere), false, true), "the PIN keypad");
        // Nothing of the picture's is open: the bars are the viewer's to ask
        // for, by the keys `menus_input` and `wall_event` name.
        assert!(!surface(false, false, Some(elsewhere), false, false), "the menus themselves");
    }

    /// What arms the ring is a key that walks it, and never a key that changes
    /// what the wall shows: a page turn and a layout choice are the same class as
    /// a swipe and the toolbar's page arrows - they move the picture, not the
    /// ring - so all three ways of turning a page behave alike. The pointer arms
    /// it with the one action that places it, a click on a tile, which is tested
    /// where that click is handled (`paint_view`).
    #[test]
    fn the_cursor_keys_arm_the_ring_and_the_view_keys_do_not() {
        let keys = |set: fn(&mut Keys), wall_owns: bool| {
            let mut keys = Keys::default();
            set(&mut keys);
            XgViewApp::ring_keys(&keys, wall_owns)
        };
        let armed = |set: fn(&mut Keys)| keys(set, true);
        let on_a_control = |set: fn(&mut Keys)| keys(set, false);

        assert!(armed(|k| k.left = true), "the arrows walk it");
        assert!(armed(|k| k.right = true));
        assert!(armed(|k| k.up = true));
        assert!(armed(|k| k.down = true));
        assert!(armed(|k| k.enter = true), "on the wall, Enter acts on what it is on");
        assert!(armed(|k| k.back = true), "Back unwinds to where it was");
        assert!(armed(|k| k.settings = true), "F1 opens the bars and carries it in");
        assert!(armed(|k| k.devices = true), "F2 likewise");

        // Enter on a control activates the control instead - which is how a
        // remote presses a page button, and that is a page turn rather than an
        // aim. The arrows walk the ring there as much as anywhere.
        assert!(!on_a_control(|k| k.enter = true), "Enter on a control activates the control");
        assert!(on_a_control(|k| k.left = true), "the arrows walk it there too");

        assert!(!armed(|k| k.page_prev = true), "a page turn moves the picture, not the ring");
        assert!(!armed(|k| k.page_next = true), "a page turn moves the picture, not the ring");
        assert!(!armed(|k| k.layout[2] = true), "so does a layout choice");
        assert!(!armed(|k| k.fullscreen = true), "and full screen takes it away with the bars");
        assert!(!armed(|_| {}), "nothing pressed arms nothing");
    }

    /// A page key turns the page from wherever the focus is, but only a focus
    /// that was standing on a page button follows the turn at the edge into the
    /// other one - the turn is what took the button it stood on away. A tile's
    /// focus, or a focus on anything else in the bars, turns the page and stays
    /// where it was put, so a page key never hands the ring to the toolbar.
    #[test]
    fn only_a_focus_on_a_page_button_follows_a_page_key_past_the_edge() {
        let on = XgViewApp::focus_on_page_button;
        let prev = Id::new("toolbar-prev-page");
        let next = Id::new("toolbar-next-page");

        assert!(on(Some(prev), Some(prev), Some(next)), "the previous button");
        assert!(on(Some(next), Some(prev), Some(next)), "the next button");
        assert!(!on(Some(Id::new("toolbar-settings")), Some(prev), Some(next)), "another control");
        assert!(!on(Some(Id::new("tile-3")), Some(prev), Some(next)), "a tile");
        assert!(!on(None, Some(prev), Some(next)), "nothing has the focus");

        // Upright, the bar's own pair of ids answers the same way - and the
        // landscape pair, which is not what those buttons were drawn with, does
        // not.
        let upright_prev = Id::new("portrait-prev-page");
        let upright_next = Id::new("portrait-next-page");
        assert!(on(Some(upright_next), Some(upright_prev), Some(upright_next)));
        assert!(!on(Some(prev), Some(upright_prev), Some(upright_next)), "not this bar's");
    }

    /// A change of the wall's cursor takes down a ring that is showing, whichever
    /// way it was moved and whether or not the frame aimed: a page turned, a
    /// layout that re-places the focus under the viewer, or a camera switched off
    /// that clamps it. The one frame it leaves alone is the one that aimed, since
    /// an arrow walking off the edge of the wall turns the page itself and the
    /// ring follows it in.
    #[test]
    fn a_cursor_moved_for_the_viewer_takes_the_ring_down() {
        let now = Instant::now();
        let showing = Some(now - Duration::from_secs(1));
        let follows = XgViewApp::ring_follows_cursor;
        let cursor = (0, Some(3));

        assert_eq!(follows(showing, (1, Some(0)), cursor, false), None, "the page turned");
        assert_eq!(follows(showing, (0, Some(2)), cursor, false), None, "the layout re-placed the focus");
        assert_eq!(follows(showing, (0, None), cursor, false), None, "the focus was clamped away");
        assert_eq!(follows(None, (1, Some(0)), cursor, false), None, "nothing showing to take down");
        assert_eq!(follows(showing, (1, Some(0)), cursor, true), showing, "an arrow walked off the edge");
        assert_eq!(follows(showing, cursor, cursor, false), showing, "no move, no change");
        assert_eq!(follows(showing, (0, Some(2)), cursor, true), showing, "an aim keeps it wherever it went");
    }

    /// Every baseline row of a custom grid needs its own navigation scope,
    /// or the last row of a 7x7 edit cannot be reached from the one above.
    #[test]
    fn every_baseline_row_has_a_preview_scope() {
        assert_eq!(
            LAYOUT_EDITOR_GRID_ROWS.len(),
            usize::from(monitor_core::layout::MAX_CUSTOM_DIMENSION)
        );
    }

    /// The layout picker's nine thumbnails are three rows of three, and the
    /// arrows have to reach all of them: Left / Right walk a row, Up / Down
    /// cross between the rows at the same column. This is the wiring the picker
    /// draws against.
    #[test]
    fn the_layout_picker_walks_its_three_rows() {
        let ids: Vec<Id> = (0..9).map(|slot| Id::new(("layout-picker", slot))).collect();
        let mut nav = Nav::new(&[
            ("layout-picker-row-0", ScopeDef::new(Axis::Row).exit(Dir::Down, Exit::ScopeAt("layout-picker-row-1"))),
            ("layout-picker-row-1", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::ScopeAt("layout-picker-row-0")).exit(Dir::Down, Exit::ScopeAt("layout-picker-row-2"))),
            ("layout-picker-row-2", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::ScopeAt("layout-picker-row-1"))),
        ]);
        let ctx = egui::Context::default();
        nav.begin();
        for (row, scope) in LAYOUT_PICKER_ROWS.iter().enumerate() {
            nav.open(scope);
            for id in &ids[row * 3..row * 3 + 3] {
                nav.item_id(*id);
            }
            nav.close();
        }
        nav.finish(&ctx);

        // Sideways walks the row and stops at its ends.
        assert_eq!(nav.step(ids[0], Dir::Right), Some(ids[1]));
        assert_eq!(nav.step(ids[1], Dir::Right), Some(ids[2]));
        assert_eq!(nav.step(ids[2], Dir::Right), None, "the end of the row");
        assert_eq!(nav.step(ids[0], Dir::Left), None);
        // Down and Up cross between the rows, landing on the same column.
        assert_eq!(nav.step(ids[1], Dir::Down), Some(ids[4]));
        assert_eq!(nav.step(ids[4], Dir::Down), Some(ids[7]));
        assert_eq!(nav.step(ids[7], Dir::Down), None, "the last row");
        assert_eq!(nav.step(ids[4], Dir::Up), Some(ids[1]));
        assert_eq!(nav.step(ids[1], Dir::Up), None, "the first row has no exit");
        // The left and right columns keep their column too.
        assert_eq!(nav.step(ids[2], Dir::Down), Some(ids[5]));
        assert_eq!(nav.step(ids[0], Dir::Down), Some(ids[3]));
    }

    /// The layout picker opens on its tab strip, the same way Settings does:
    /// a click keeps the ring there, an arrow selects the tab it lands on, and
    /// the active tab is the anchor the hand-off asks for.
    #[test]
    fn the_layout_picker_opens_on_its_active_tab() {
        let source = include_str!("pickers.rs");
        assert!(
            source.contains("app.layout_picker.anchor = Some(ids[slot]);"),
            "the modal hand-off must ask for the active tab"
        );
        assert!(
            source.contains("response.request_focus();")
                && source.contains("if let Some(page) = focused {"),
            "a click keeps the ring on the tab, and an arrow follows it"
        );
        assert!(
            source.contains("app.nav.set_entry(\"layout-picker-tabs\", ids[slot]);"),
            "Up out of the body returns to the tab in use"
        );
    }

    /// The picker's thumbnails are drawn inside an `egui::Modal`. The window
    /// opens on the tab row now, but Down hands the focus to a thumbnail; this
    /// reproduces that shape headlessly. The focus has to stay on a thumbnail
    /// once it is there, or the arrows have nothing to walk.
    #[test]
    fn a_modal_thumbnail_keeps_the_focus_the_handoff_gave_it() {
        let ctx = egui::Context::default();
        let mut nav = Nav::new(&[
            ("layout-picker-row-0", ScopeDef::new(Axis::Row).exit(Dir::Down, Exit::Scope("layout-picker-row-1"))),
            ("layout-picker-row-1", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::Scope("layout-picker-row-0")).exit(Dir::Down, Exit::Scope("layout-picker-row-2"))),
            ("layout-picker-row-2", ScopeDef::new(Axis::Row).exit(Dir::Up, Exit::Scope("layout-picker-row-1"))),
        ]);
        let mut anchor: Option<Id> = None;
        let mut focused_after: Option<Id> = None;

        for frame in 0..3 {
            nav.begin();
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0))),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::Modal::new(Id::new("xgview-layout-picker")).show(ctx, |ui| {
                    ui.set_width(360.0);
                    for (row, scope) in LAYOUT_PICKER_ROWS.iter().enumerate() {
                        ui.horizontal(|ui| {
                            nav.open(scope);
                            for _ in row * 3..row * 3 + 3 {
                                let (_, response) =
                                    ui.allocate_exact_size(vec2(108.0, 84.0), Sense::click());
                                if anchor.is_none() {
                                    anchor = Some(response.id);
                                }
                                nav.tracked(response);
                            }
                            nav.close();
                        });
                    }
                });
                // The hand-off, as `update` does it: once, on the frame the
                // picker appears.
                if frame == 0 {
                    if let Some(id) = anchor {
                        ctx.memory_mut(|memory| memory.request_focus(id));
                    }
                }
                focused_after = ctx.memory(|memory| memory.focused());
            });
            nav.finish(&ctx);
        }

        let focused = focused_after.expect("a thumbnail has the focus");
        assert_eq!(Some(focused), anchor, "the focus stayed on the first thumbnail");
        assert!(nav.owns(focused), "the focused thumbnail is on the navigation layer");
    }

    /// A printable key arrives as its own event *as well as* a key event, and
    /// the grid digits are printable: read as text, choosing a grid would put
    /// the bars back - which is what the digits are not supposed to do.
    #[test]
    fn the_text_half_of_a_printable_key_does_not_ask_for_the_bars() {
        assert!(!XgViewApp::wall_event(bars(), true, true, &egui::Event::Text("3".to_owned())));
    }

    /// A press on the wall is the wall's, even when a control holds the focus.
    ///
    /// Waking the bars for it moves the wall under the very click that placed it
    /// (the bars take their height from the wall), so the press lands on another
    /// tile or on none, and the second press of a double click never reaches the
    /// first. A press in the band a bar occupies is still the pointer asking for
    /// it, and so is a key.
    #[test]
    fn a_press_on_the_wall_does_not_ask_for_the_bars() {
        let read = |events: Vec<egui::Event>| {
            let ctx = egui::Context::default();
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0))),
                    events,
                    ..Default::default()
                },
                |_| {},
            );
            ctx.input(|input| XgViewApp::menus_input_on(input, bars(), true))
        };
        let press = |at: egui::Pos2| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Modifiers::NONE,
        };
        assert!(!read(vec![press(pos2(600.0, 360.0))]), "a tile in the middle is the wall's");
        assert!(read(vec![press(pos2(600.0, 18.0))]), "the band above is the bar's");
        assert!(read(vec![press(pos2(600.0, 705.0))]), "and so is the band below");
        assert!(
            !read(vec![egui::Event::PointerMoved(pos2(600.0, 360.0))]),
            "a movement asks for nothing"
        );
        let key = egui::Event::Key {
            key: egui::Key::F1,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        assert!(read(vec![key]), "a key is the menus'");
    }

    /// A band drawn on one screen is a band at the top and bottom of the next
    /// one, not a rectangle where it used to be.
    ///
    /// The rectangles are kept from the frame the bars were last drawn in, and a
    /// window made full screen since holds bands from the window it was: the
    /// bottom one lands in the middle of the screen, where it eats every press
    /// meant for a tile and wakes the bars for it.
    #[test]
    fn a_band_from_another_screen_is_not_a_band_in_this_one() {
        // Drawn when the window was 1280 x 720, asked about a 1920 x 1080 screen.
        let drawn = Some((
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 36.0)),
            Rect::from_min_max(pos2(0.0, 690.0), pos2(1280.0, 720.0)),
        ));
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 1080.0));
        let (top, bottom) = XgViewApp::bands(drawn, screen).expect("two bands");
        assert_eq!(top, Rect::from_min_max(pos2(0.0, 0.0), pos2(1920.0, 36.0)));
        assert_eq!(bottom, Rect::from_min_max(pos2(0.0, 1050.0), pos2(1920.0, 1080.0)));
        assert!(
            !XgViewApp::in_a_bar_band(Some((top, bottom)), pos2(960.0, 700.0)),
            "a press in the middle of the taller screen is the wall's"
        );
        assert!(XgViewApp::in_a_bar_band(Some((top, bottom)), pos2(960.0, 20.0)), "and the band above");
    }

    /// A tile is clicked and dragged but *not* focusable, and a double press on
    /// one is the way into the picture. That has to hold for a widget egui does
    /// not put in its focus walk - it is the whole of the wall's gesture.
    #[test]
    fn a_double_press_on_a_tile_is_a_double_press() {
        let ctx = egui::Context::default();
        let id = Id::new("a-tile");
        let at = pos2(200.0, 200.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let mut doubles = 0;
        for frame in 0..6 {
            let events = match frame {
                1 => vec![egui::Event::PointerMoved(at), button(true)],
                2 => vec![button(false)],
                3 => vec![button(true)],
                4 => vec![button(false)],
                _ => Vec::new(),
            };
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(800.0, 600.0))),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(400.0, 400.0));
                    // The tile's own sense: clickable, draggable, not focusable.
                    let response = ui.interact(rect, id, Sense::CLICK | Sense::DRAG);
                    if response.double_clicked() {
                        doubles += 1;
                    }
                });
            });
        }
        assert_eq!(doubles, 1, "one double press, on a widget that cannot be focused");
    }

    /// A tap on a touch screen reaches egui as a `Start` and an `End` at the
    /// same place. Reading the end as a request for the bars - which is what the
    /// events an integration does not name fall through to - brought them back
    /// under every touch on the wall, however carefully the start was placed.
    #[test]
    fn both_halves_of_a_touch_are_placed_by_where_they_are() {
        for phase in [egui::TouchPhase::Start, egui::TouchPhase::End] {
            let at = |y: f32| egui::Event::Touch {
                device_id: egui::TouchDeviceId(0),
                id: egui::TouchId(0),
                phase,
                pos: Pos2::new(640.0, y),
                force: None,
            };
            assert!(!XgViewApp::wall_event(bars(), true, true, &at(360.0)), "{phase:?} on the wall");
            assert!(XgViewApp::wall_event(bars(), true, true, &at(12.0)), "{phase:?} in the toolbar band");
        }
    }

    /// The magnified picture's pinch arrives from two kinds of device: fingers
    /// that are counted and spread, and a trackpad's zoom events, which have no
    /// fingers in them at all. Both are read here, and the ratio is what the rest
    /// of the wall pushes the picture in by.
    #[test]
    fn a_pinch_is_read_from_the_fingers_and_from_a_trackpad() {
        let touch = |phase, id, x| egui::Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: egui::TouchId(id),
            phase,
            pos: pos2(x, 300.0),
            force: None,
        };
        let frame = |ctx: &egui::Context, events: Vec<egui::Event>| {
            let _ = ctx.run(egui::RawInput { events, ..Default::default() }, |_| {});
        };
        let wall = Rect::from_min_size(pos2(0.0, 40.0), vec2(1280.0, 640.0));
        let read = |ctx: &egui::Context| ctx.input(|input| pinch_frame(input, wall));

        // Two fingers land. The frame that places the pointer is the one before
        // the gesture can be measured, because the touch state reads where the
        // pointer was as the frame opened.
        let ctx = egui::Context::default();
        frame(
            &ctx,
            vec![
                touch(egui::TouchPhase::Start, 0, 400.0),
                touch(egui::TouchPhase::Start, 1, 600.0),
                egui::Event::PointerMoved(pos2(400.0, 300.0)),
            ],
        );
        assert!(read(&ctx).is_none(), "one frame is not a gesture");
        // The first frame of it measures nothing - it is the distance the rest
        // are measured against - and the two fingers' middle is where it is
        // aimed, which is the point the picture is pushed in about.
        frame(
            &ctx,
            vec![touch(egui::TouchPhase::Move, 0, 300.0), touch(egui::TouchPhase::Move, 1, 700.0)],
        );
        let (delta, at) = read(&ctx).expect("two fingers are a pinch");
        assert!((delta - 1.0).abs() < 0.01, "nothing to compare with yet: {delta}");
        assert_eq!(at, pos2(500.0, 300.0), "aimed between the fingers");
        // 200 points apart and then 250: half of the fingers' travel is the mean
        // distance from their middle.
        frame(
            &ctx,
            vec![touch(egui::TouchPhase::Move, 0, 250.0), touch(egui::TouchPhase::Move, 1, 750.0)],
        );
        let (delta, at) = read(&ctx).expect("still spreading is still a pinch");
        assert!((delta - 1.25).abs() < 0.01, "the frames' ratio: {delta}");
        assert_eq!(at, pos2(500.0, 300.0), "and it is still aimed there");
        // With the fingers gone there is no gesture to read.
        frame(
            &ctx,
            vec![touch(egui::TouchPhase::End, 0, 250.0), touch(egui::TouchPhase::End, 1, 750.0)],
        );
        frame(&ctx, vec![egui::Event::PointerMoved(pos2(500.0, 300.0))]);
        assert!(read(&ctx).is_none(), "a frame with no fingers is not a gesture");

        // A trackpad sends no fingers: the zoom event is the gesture, aimed
        // where the pointer is.
        let ctx = egui::Context::default();
        frame(&ctx, vec![egui::Event::PointerMoved(pos2(120.0, 400.0)), egui::Event::Zoom(1.2)]);
        let (delta, at) = read(&ctx).expect("a zoom event is a pinch");
        assert!((delta - 1.2).abs() < 0.01, "the event's own factor: {delta}");
        assert_eq!(at, pos2(120.0, 400.0), "aimed at the pointer");
        // The same event with the pointer over a bar belongs to the bar: the
        // picture behind it is not what is being pushed in.
        let band = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 40.0));
        assert!(
            ctx.input(|input| pinch_frame(input, band)).is_none(),
            "a gesture over a bar is the bar's"
        );
    }

    /// The plain wheel pushes the picture in where the pointer is, and it is read
    /// only over the wall: a wheel turned where the interface scrolls, and the one
    /// turned with the zoom modifier - which egui folds into the frame's zoom
    /// factor and [`pinch_frame`] reads - are not the picture's to answer.
    #[test]
    fn the_plain_wheel_pushes_the_picture_in_where_the_pointer_is() {
        let wall = Rect::from_min_size(pos2(0.0, 40.0), vec2(1280.0, 640.0));
        let band = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 40.0));
        let wheel = |delta, modifiers| egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta,
            modifiers,
        };
        let frame = |ctx: &egui::Context, events: Vec<egui::Event>, modifiers: Modifiers| {
            let _ = ctx.run(egui::RawInput { events, modifiers, ..Default::default() }, |_| {});
        };
        let read = |ctx: &egui::Context, area: Rect| {
            let speed = ctx.options(|options| options.input_options.scroll_zoom_speed);
            ctx.input(|input| wheel_frame(input, speed, area))
        };

        // A notch forward, with the pointer over the wall: the picture is pushed
        // in, about where the pointer is.
        let ctx = egui::Context::default();
        frame(
            &ctx,
            vec![egui::Event::PointerMoved(pos2(900.0, 500.0)), wheel(vec2(0.0, 1.0), Modifiers::NONE)],
            Modifiers::NONE,
        );
        let (delta, at) = read(&ctx, wall).expect("a wheel over the wall is a zoom");
        assert!(delta > 1.0, "a wheel forward pushes the picture in: {delta}");
        assert_eq!(at, pos2(900.0, 500.0), "aimed at the pointer");
        // The same wheel with the pointer over a bar is the bar's.
        assert!(read(&ctx, band).is_none(), "a wheel over a bar scrolls the bar");

        // A notch back pulls the picture out again, which is how it is unwound.
        let ctx = egui::Context::default();
        frame(
            &ctx,
            vec![egui::Event::PointerMoved(pos2(900.0, 500.0)), wheel(vec2(0.0, -1.0), Modifiers::NONE)],
            Modifiers::NONE,
        );
        let (delta, _) = read(&ctx, wall).expect("a wheel back is a zoom too");
        assert!(delta < 1.0, "a wheel back pulls the picture out: {delta}");

        // Turned with the zoom modifier it is the other kind of wheel, and this
        // reader leaves it alone: `pinch_frame` has it.
        let ctx = egui::Context::default();
        frame(
            &ctx,
            vec![
                egui::Event::PointerMoved(pos2(900.0, 500.0)),
                wheel(vec2(0.0, 1.0), Modifiers::COMMAND),
            ],
            Modifiers::COMMAND,
        );
        assert!(read(&ctx, wall).is_none(), "the zoom-modified wheel is not this one");
    }

    /// A wheel and a trackpad's pinch are the viewer at the picture rather than a
    /// request for the bars: in full screen a zoom is done on the magnified
    /// viewport, and bringing the bars back over it would be the one thing the
    /// viewer did not ask for. The wall's own keys and a swipe are read the same
    /// way.
    #[test]
    fn a_wheel_does_not_ask_for_the_bars_however_it_is_turned() {
        let wheel = |modifiers| egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: vec2(0.0, 1.0),
            modifiers,
        };
        assert!(!XgViewApp::wall_event(bars(), true, true, &wheel(Modifiers::NONE)), "the plain wheel");
        assert!(!XgViewApp::wall_event(bars(), true, true, &wheel(Modifiers::COMMAND)), "the zooming one");
        assert!(!XgViewApp::wall_event(bars(), true, true, &egui::Event::Zoom(1.2)), "a trackpad's pinch");
    }

    /// Moving the magnified picture is the pointer's own movement, and only from
    /// a press that began on the wall: a press that began on a bar belongs to the
    /// bar, and two fingers are a pinch - the pointer follows the first of them,
    /// so what it reports is not a drag with which to move the picture.
    #[test]
    fn only_a_press_that_began_on_the_wall_drags_the_picture() {
        let area = Rect::from_min_size(pos2(0.0, 40.0), vec2(1280.0, 640.0));
        let frame = |ctx: &egui::Context, events: Vec<egui::Event>| {
            let _ = ctx.run(egui::RawInput { events, ..Default::default() }, |_| {});
        };
        let read = |ctx: &egui::Context| ctx.input(|input| drag_frame(input, area));
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };

        let ctx = egui::Context::default();
        frame(&ctx, vec![egui::Event::PointerMoved(pos2(640.0, 360.0))]);
        frame(&ctx, vec![button(pos2(640.0, 360.0), true)]);
        frame(&ctx, vec![egui::Event::PointerMoved(pos2(650.0, 360.0))]);
        assert_eq!(read(&ctx), Some(vec2(10.0, 0.0)), "the press is on the wall");
        frame(&ctx, vec![egui::Event::PointerMoved(pos2(640.0, 380.0))]);
        assert_eq!(read(&ctx), Some(vec2(-10.0, 20.0)), "and it keeps dragging");
        frame(&ctx, vec![button(pos2(640.0, 380.0), false)]);
        frame(&ctx, vec![egui::Event::PointerMoved(pos2(700.0, 380.0))]);
        assert_eq!(read(&ctx), None, "a released pointer drags nothing");

        // A finger landing somewhere else is not travel: egui measures a frame
        // from the position the pointer was last *seen* at, and between two
        // touches that is where the last finger left the glass - so the frame a
        // finger lands on would report the distance between the two, and the
        // picture jumped by it.
        frame(&ctx, vec![button(pos2(120.0, 200.0), true)]);
        assert_eq!(read(&ctx), None, "landing is not dragging, however far away it landed");
        frame(&ctx, vec![egui::Event::PointerMoved(pos2(130.0, 200.0))]);
        assert_eq!(read(&ctx), Some(vec2(10.0, 0.0)), "and the drag starts from where it landed");
        frame(&ctx, vec![button(pos2(130.0, 200.0), false)]);

        // A press that began on a bar, and moved over the wall, is the bar's.
        frame(&ctx, vec![button(pos2(640.0, 10.0), true)]);
        frame(&ctx, vec![egui::Event::PointerMoved(pos2(700.0, 360.0))]);
        assert_eq!(read(&ctx), None, "the press began in the toolbar band");
        frame(&ctx, vec![button(pos2(700.0, 360.0), false)]);

        // And a picture with two fingers on it is being pushed in, not moved:
        // the pointer follows the first finger, and the first finger is one of
        // them.
        let ctx = egui::Context::default();
        let touch = |phase, id, x| egui::Event::Touch {
            device_id: egui::TouchDeviceId(0),
            id: egui::TouchId(id),
            phase,
            pos: pos2(x, 300.0),
            force: None,
        };
        frame(
            &ctx,
            vec![
                touch(egui::TouchPhase::Start, 0, 400.0),
                touch(egui::TouchPhase::Start, 1, 600.0),
                egui::Event::PointerMoved(pos2(400.0, 300.0)),
            ],
        );
        frame(
            &ctx,
            vec![touch(egui::TouchPhase::Move, 0, 410.0), touch(egui::TouchPhase::Move, 1, 590.0)],
        );
        frame(&ctx, vec![button(pos2(400.0, 300.0), true), egui::Event::PointerMoved(pos2(500.0, 350.0))]);
        assert_eq!(read(&ctx), None, "a pinch is not a drag");
    }

    /// The keys that reach the menus are exactly the ones that are not the
    /// wall's - the bars are the only way to the settings, the device window and
    /// full screen, and a remote control has neither of the others, so Back
    /// belongs with them.
    #[test]
    fn menu_keys_still_ask_for_the_bars() {
        for key in [Key::F1, Key::F2, Key::F11] {
            assert!(!XgViewApp::wall_key(key), "{key:?} opens the menus");
            assert!(XgViewApp::wall_event(bars(), true, true, &press(key)), "{key:?} opens the menus");
        }
    }

    /// Back is two things, and which one it is decides whether it asks for the
    /// bars: the wall's own key while there is something on the wall for it to
    /// unwind, and the remote's door to the menus when there is not. It is the
    /// only key a remote has for that - a remote has no function keys.
    #[test]
    fn back_asks_for_the_bars_only_when_there_is_nothing_to_unwind() {
        for key in [Key::Escape, Key::BrowserBack] {
            assert!(
                XgViewApp::wall_event(bars(), true, true, &press(key)),
                "{key:?} with nothing to unwind is the door to the menus"
            );
            assert!(
                !XgViewApp::wall_event(bars(), false, true, &press(key)),
                "{key:?} with something to unwind is the wall's, and leaves the bars alone"
            );
        }
    }

    /// The focused branch has to answer Back the same way the wall does. A
    /// strip that was open when Esc arrived left the focus on one of its
    /// controls in one viewport and on nothing in the other; the first read
    /// "a key in the menus" and woke the bars that the strip had just closed
    /// over, which is the inconsistency this locks down.
    #[test]
    fn back_in_the_menus_asks_for_the_bars_only_when_there_is_nothing_to_unwind() {
        let read = |events: Vec<egui::Event>, door: bool| {
            let ctx = egui::Context::default();
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0))),
                    events,
                    ..Default::default()
                },
                |_| {},
            );
            ctx.input(|input| XgViewApp::menus_input_on(input, bars(), door))
        };
        for key in [Key::Escape, Key::Backspace, Key::BrowserBack] {
            assert!(read(vec![press(key)], true), "{key:?} is the door with nothing to unwind");
            assert!(
                !read(vec![press(key)], false),
                "{key:?} unwinds the strip and leaves the bars alone"
            );
        }
        // A function key remains a request for the menus in either state.
        assert!(read(vec![press(Key::F1)], false), "F1 still opens the menus");
    }

    /// The frame an Esc closes a magnified strip over: no bars come back,
    /// whichever viewport answered the press and whether or not egui had left
    /// a control focused. This is the shape the wall and a window both ask
    /// through `bars_requested`; the window supplies its own zoom because it
    /// is out of `self.windows` while it paints.
    #[test]
    fn a_back_off_a_magnified_picture_never_wakes_the_bars() {
        let ctx = egui::Context::default();
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 720.0))),
                events: vec![press(Key::Escape)],
                ..Default::default()
            },
            |ctx| {
                for focused in [None, Some(egui::Id::new("a-control"))] {
                    assert!(
                        !XgViewApp::bars_requested(ctx, bars(), focused, false, false, false),
                        "a strip being closed is not a door to the bars"
                    );
                }
                assert!(
                    XgViewApp::bars_requested(ctx, bars(), None, false, true, false),
                    "with nothing to unwind the same key is the remote's door"
                );
            },
        );
    }

    /// Moving the mouse is not a request for anything - the pointer's way in is
    /// a press in the band a bar occupies.
    #[test]
    fn moving_the_mouse_does_not_ask_for_the_bars() {
        assert!(!XgViewApp::wall_event(bars(), true, true, &egui::Event::MouseMoved(egui::vec2(4.0, 0.0))));
    }

    #[test]
    fn band_overlay_area_is_the_band() {
        // A phone in landscape is only a few hundred points tall, which is
        // where an area left to its own default size grew over the whole wall.
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(851.0, 393.0));
        let top = Rect::from_min_max(pos2(0.0, 0.0), pos2(851.0, 36.0));
        let bottom = Rect::from_min_max(pos2(0.0, 363.0), pos2(851.0, 393.0));
        let ctx = egui::Context::default();
        let run = |with_bands: bool| -> Vec<(String, Rect)> {
            let mut last = Vec::new();
            let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            let _ = ctx.run(input, |ctx| {
                last.clear();
                if with_bands {
                    for (id, band) in [("xgview-toolbar-band", top), ("xgview-status-band", bottom)] {
                        let r = egui::Area::new(Id::new(id))
                            .order(egui::Order::Middle)
                            .fixed_pos(band.min)
                            .default_size(band.size())
                            .show(ctx, |ui| {
                                ui.allocate_rect(band, egui::Sense::click());
                            });
                        last.push((id.to_owned(), r.response.rect));
                    }
                }
            });
            last
        };
        for _ in 0..3 {
            run(false);
        }
        for _ in 0..3 {
            run(true);
        }
        for (id, rect) in run(true) {
            let band = if id.contains("toolbar") { top } else { bottom };
            assert_eq!(rect, band, "{id} overlay must be exactly its band");
        }
    }

    /// A key going down, as egui reports it.
    fn press(key: Key) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }
    }

    /// The bar's strip is the picture edge in its own frame: the screen's top
    /// and bottom in landscape, its right and left once the picture is turned.
    #[test]
    fn a_gesture_starting_in_the_bars_strip_is_the_bars() {
        let area = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 720.0));
        assert!(in_tile_bar_strip(pos2(640.0, 40.0), area, false, tilebar::Dock::Top));
        assert!(!in_tile_bar_strip(pos2(640.0, 200.0), area, false, tilebar::Dock::Top));
        assert!(in_tile_bar_strip(pos2(640.0, 680.0), area, false, tilebar::Dock::Bottom));
        assert!(!in_tile_bar_strip(pos2(640.0, 520.0), area, false, tilebar::Dock::Bottom));
        assert!(in_tile_bar_strip(pos2(1240.0, 360.0), area, true, tilebar::Dock::Top));
        assert!(!in_tile_bar_strip(pos2(1000.0, 360.0), area, true, tilebar::Dock::Top));
        assert!(in_tile_bar_strip(pos2(40.0, 360.0), area, true, tilebar::Dock::Bottom));
        assert!(!in_tile_bar_strip(pos2(280.0, 360.0), area, true, tilebar::Dock::Bottom));
    }

    /// The numbers are read from a store rather than delivered, so the same
    /// sample can be read again after a later event: applying it twice must not
    /// undo what the event set. A switch keeps the last frame of the stream it
    /// is leaving - which the numbers of that stream, applied again, would let
    /// go of.
    #[test]
    fn a_sample_read_twice_does_not_undo_a_switch() {
        let sub = StreamStats {
            index: 0,
            camera_id: "cam".to_string(),
            stream: StreamKind::Sub,
            codec: Some("H264".to_string()),
            width: Some(640),
            height: Some(360),
            hardware: false,
            audio: false,
            fps: 25.0,
            bitrate_kbps: 512.0,
            total_frames: 900,
        };
        let mut channel = ChannelUi::default();
        channel.apply_stats(7, &sub);
        assert_eq!(channel.fps, 25.0);

        channel.apply(StreamEvent::Transition {
            index: 0,
            camera_id: "cam".to_string(),
            from: Some(StreamKind::Sub),
            to: StreamKind::Main,
        });
        assert_eq!(channel.switching_from, Some(StreamKind::Sub), "the sub stream's frame is held");
        assert_eq!(channel.fps, 0.0, "a stream that has not delivered yet has no rate");

        channel.apply_stats(7, &sub);
        assert_eq!(channel.switching_from, Some(StreamKind::Sub), "the held frame is still held");
        assert_eq!(channel.fps, 0.0);
        assert_eq!(channel.stream, Some(StreamKind::Main), "and the channel is still on the new stream");
    }

    /// A Main session names its size before its first picture, and the Sub
    /// frame held while it opens needs that shape. The channel's own width and
    /// height go back to describing Sub in the grid, but the Main shape is not
    /// forgotten.
    #[test]
    fn a_main_streams_size_survives_the_return_to_sub() {
        let main = StreamStats {
            index: 0,
            camera_id: "cam".to_string(),
            stream: StreamKind::Main,
            codec: Some("H264".to_string()),
            width: Some(1920),
            height: Some(1080),
            hardware: true,
            audio: false,
            fps: 0.0,
            bitrate_kbps: 0.0,
            total_frames: 0,
        };
        let mut sub = main.clone();
        sub.stream = StreamKind::Sub;
        sub.width = Some(640);
        sub.height = Some(480);

        let mut channel = ChannelUi::default();
        channel.apply_stats(1, &sub);
        assert_eq!(channel.main_size, None, "a sub stream names no main shape");

        channel.apply_stats(2, &main);
        assert_eq!(channel.main_size, Some((1920, 1080)));

        channel.apply_stats(3, &sub);
        assert_eq!(channel.width, Some(640), "the current numbers are sub's again");
        assert_eq!(channel.main_size, Some((1920, 1080)), "but the main shape is kept");
    }

    /// A hole in a recording is the only finish that carries a diagnostic; a
    /// recording that simply ran to its end carries none. The playback code
    /// reads the difference to decide whether to carry on at the next stretch,
    /// so the two must never collapse into the same stop.
    #[test]
    fn only_a_hole_is_a_finish_that_moves_playback_on() {
        let finished = |detail| StreamEvent::State {
            index: 0,
            camera_id: "cam".to_string(),
            state: ConnectionState::Finished,
            detail,
        };

        assert_eq!(finished_recording_stop(&finished(Some(Diagnostic::NothingThere))), Some(true));
        assert_eq!(finished_recording_stop(&finished(None)), Some(false));
        assert_eq!(
            finished_recording_stop(&finished(Some(Diagnostic::Failed {
                failure: monitor_core::pipeline::Failure::unclassified("stream closed by peer"),
            }))),
            Some(false),
            "a finish with some other reason is not a hole"
        );
        assert_eq!(
            finished_recording_stop(&StreamEvent::State {
                index: 0,
                camera_id: "cam".to_string(),
                state: ConnectionState::Failed,
                detail: Some(Diagnostic::NothingThere),
            }),
            None,
            "only a finished channel ends the recording"
        );
    }

    /// A modal built for a television keeps its width on a landscape screen
    /// and is pulled in on an upright phone, never past the screen's edges.
    #[test]
    fn a_modal_fits_the_screen_without_changing_on_wide_ones() {
        // Landscape: wider than every request plus its margins, so unchanged.
        assert_eq!(modal_width(480.0, 760.0), 480.0);
        assert_eq!(modal_width(420.0, 760.0), 420.0);
        assert_eq!(modal_width(480.0, 520.0), 480.0, "520 - 24 clears 480");

        // Upright phone (S23 FE measures about 360pt wide): pulled in to the
        // screen less two 12pt margins, whichever request it was given. The
        // margins are kept small so the narrow screen gives the form room.
        assert_eq!(modal_width(480.0, 360.0), 336.0);
        assert_eq!(modal_width(380.0, 360.0), 336.0);
        assert_eq!(modal_width(300.0, 360.0), 300.0, "a request that fits is kept");

        // Taller-than-wide request on a very narrow screen still fits inside it.
        assert_eq!(modal_width(480.0, 280.0), 256.0);
        // The floor is never wider than the room the screen gives.
        assert_eq!(modal_width(480.0, 200.0), 176.0);
        // The devices dialog is the widest form and draws itself, not through
        // `modal_frame`: it has to ask for the same clamp itself.
        assert!(
            include_str!("../dialogs.rs")
                .contains("ui.set_width(modal_width(620.0, ctx.screen_rect().width()))"),
            "the add-devices window must use the same screen clamp"
        );
    }

    /// The held frame is a promise that a new one is coming. A channel that has
    /// given up cannot keep it, and the band that says so would otherwise stay
    /// over the failure panel - the one thing on the tile still claiming that
    /// something is on its way.
    #[test]
    fn a_channel_that_gives_up_stops_holding_the_last_frame() {
        let mut channel = ChannelUi::default();
        channel.apply(StreamEvent::Transition {
            index: 0,
            camera_id: "cam".to_string(),
            from: Some(StreamKind::Sub),
            to: StreamKind::Main,
        });
        assert_eq!(channel.switching_from, Some(StreamKind::Sub));

        // A retry is still a wait for the picture, so the frame is held.
        channel.apply(StreamEvent::State {
            index: 0,
            camera_id: "cam".to_string(),
            state: ConnectionState::Reconnecting,
            detail: Some(Diagnostic::Reconnecting {
                failure: monitor_core::pipeline::Failure::unclassified("connection refused"),
                milliseconds: 1000,
            }),
        });
        assert_eq!(channel.switching_from, Some(StreamKind::Sub), "a retry still expects a picture");

        // A channel that has stopped asking is not waiting for anything.
        channel.apply(StreamEvent::State {
            index: 0,
            camera_id: "cam".to_string(),
            state: ConnectionState::Failed,
            detail: Some(Diagnostic::Failed {
                failure: monitor_core::pipeline::Failure::unclassified("SETUP failed: 401 Unauthorized"),
            }),
        });
        assert_eq!(channel.switching_from, None, "nothing is coming to replace it");
    }

    /// A picture that fills the screen leaves no bands; a letterboxed one leaves
    /// the two beside it, which are what the overlay has to paint.
    #[test]
    fn bands_beside_a_letterboxed_picture() {
        let screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(800.0, 400.0));
        assert!(bands_around(screen, screen).is_empty(), "stretched: nothing beside it");

        let fitted = Rect::from_min_max(pos2(100.0, 0.0), pos2(700.0, 400.0));
        let bands = bands_around(screen, fitted);
        assert_eq!(bands.len(), 2, "one band each side, none above or below");
        assert_eq!(bands[0], Rect::from_min_max(pos2(0.0, 0.0), pos2(100.0, 400.0)));
        assert_eq!(bands[1], Rect::from_min_max(pos2(700.0, 0.0), pos2(800.0, 400.0)));

        // A picture taller than the screen is the other pair of bands, and one
        // pushed in past the screen edge gives the corner rectangles back too.
        let tall = Rect::from_min_max(pos2(0.0, 50.0), pos2(800.0, 350.0));
        assert_eq!(bands_around(screen, tall).len(), 2);
        let pushed = Rect::from_min_max(pos2(-200.0, -100.0), pos2(1000.0, 500.0));
        assert!(bands_around(screen, pushed).is_empty(), "the picture covers the screen");
    }

    /// The two focuses that are not the navigation layer's, but are still the
    /// viewport's: the seat the bar opens on, and the strip under a recording.
    #[test]
    fn the_viewport_keeps_its_seat_and_its_strip() {
        let strip = Id::new("strip");
        assert!(viewport_keeps_focus(tilebar::seat(), true, true, Some(strip)));
        assert!(viewport_keeps_focus(strip, true, true, Some(strip)));
        assert!(
            !viewport_keeps_focus(tilebar::seat(), false, true, Some(strip)),
            "a closed bar must not keep a focus on its seat"
        );
        assert!(!viewport_keeps_focus(strip, true, false, Some(strip)), "no strip on screen");
        assert!(
            !viewport_keeps_focus(strip, false, true, Some(strip)),
            "a closed bar keeps neither its seat nor its strip"
        );
        assert!(!viewport_keeps_focus(Id::new("toolbar"), true, true, Some(strip)));
        assert!(!viewport_keeps_focus(Id::new("other"), true, true, None));
    }

    /// Both jobs walk the same window, so it has to be drawn for whichever one
    /// is up. The call once read `Some(FileJob::Import)`, and that is what an
    /// export ran into: the job was set, the keyboard was handed to the picker
    /// by `file_dialog_keys`, and the window it belonged to was never drawn - so
    /// the settings page answered an export press with nothing at all.
    #[test]
    fn the_picker_is_drawn_for_an_export_too() {
        let source = include_str!("mod.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let call = source.find("self.draw_file_picker(ctx);").unwrap();
        let gate = &source[call - 700..call];
        assert!(
            gate.contains("if self.file_job.is_some()"),
            "the picker is up for whatever job was asked for"
        );
        assert!(
            !gate.contains("FileJob::Import)"),
            "an import-only gate leaves an export with no window and a swallowed keyboard"
        );
    }

    /// The seat's first arrow is answered in `handle_keys`, before either the
    /// controls branch or the grid branch can return. Moved back into
    /// `keys_off_the_grid` it would run only on frames the wall does not own
    /// the keys - exactly the frames the old code missed.
    #[test]
    fn the_seats_first_arrow_is_answered_before_either_branch() {
        let source = include_str!("input.rs");
        let handle = source.find("fn handle_keys_on(").unwrap();
        let parsed = source.find("let keys = Self::parse_keys(").unwrap();
        let seat = source.find("tilebar::first_arrow_target(").unwrap();
        assert!(handle < parsed && parsed < seat, "the rule belongs in handle_keys, after parse_keys");
        assert_eq!(source.matches("tilebar::first_arrow_target(").count(), 1);
        let off_start = source.find("fn keys_off_the_grid(").unwrap();
        let off_end = off_start + source[off_start..].find("fn handle_keys_on(").unwrap();
        assert!(
            !source[off_start..off_end].contains("first_arrow_target"),
            "the rule grew a second copy behind the old branch"
        );
    }

    /// The bar answers the confirm key by hand, and egui *also* turns both
    /// Enter and Space into a fake click on the focused control as it is drawn.
    /// One press therefore has to leave the queue here in both spellings, or a
    /// toggle fires twice. Reads the source rather than driving a frame because
    /// the rule is about which branch owns the press and when the keys are
    /// taken out of the queue.
    #[test]
    fn the_confirm_key_presses_the_bar_control_the_ring_is_on() {
        let source = include_str!("input.rs");
        let handle = source.find("fn handle_keys_on(").unwrap();
        let rest = &source[handle..];
        let index = rest.find("focused.and_then(tilebar::index_of)").unwrap();
        assert!(
            rest[..index].contains("self.tile_bar.is_open()"),
            "the press belongs to the bar only while the bar is up"
        );
        assert!(
            rest[..index].contains("keys.enter && !self.modal_is_up()"),
            "the press belongs to the bar only while no window is over it"
        );
        let tail = &rest[index..index + 900];
        assert!(
            tail.contains("consume_any(input, &CONFIRM_KEYS)"),
            "both Enter and Space must leave the queue before the widget is drawn"
        );
        let fresh = tail.find("keys.enter_fresh").unwrap();
        let activate = tail.find("self.activate_bar_action(BarPress::on(surface), action)").unwrap();
        assert!(fresh < activate, "a held confirm key must not fire the control every frame");
        assert!(
            source.contains("pub(super) const CONFIRM_KEYS: [Key; 2] = [Key::Enter, Key::Space]"),
            "Space is a confirm key too"
        );
        assert!(
            include_str!("wall.rs").contains("if !self.modal_is_up() && !self.tile_bar.ignoring(now)"),
            "the drawn bar's press path needs the same modal guard"
        );
    }

    /// The net that keeps the focus on the bar is for a bar the viewer opened.
    /// A pinned strip is up for as long as the picture is magnified, so the net
    /// ran every frame of a magnified portrait picture and put the focus on the
    /// seat each time - the wall never held the keys, and Back was answered by
    /// the layer that hands them back instead of by `back`, which is the
    /// magnification's own way out.
    #[test]
    fn the_pinned_strip_leaves_the_focus_with_the_wall() {
        // The net that keeps the focus on the bar is for a bar the viewer
        // opened. A pinned strip lasts as long as the magnified picture, so
        // putting the focus back on its seat every frame meant the wall never
        // held the keys and Back was answered by the hand-off instead of by
        // `back`, the magnification's own way out.
        let source = include_str!("mod.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let from = source.find("fn finish_bar_focus(").unwrap();
        let to = source[from..].find("fn finish_bar_clock(").unwrap() + from;
        let body = &source[from..to];
        assert!(
            body.contains("bar_here") && body.contains("surface.draws_bar(self)"),
            "the strip focus rules are answered by whichever surface draws it"
        );
        assert!(
            body.contains("!self.tile_bar_pinned()")
                && body.contains("surface.request_focus(tilebar::seat())"),
            "a pinned strip is not a layer and must not take the keys every frame"
        );
        let screens = include_str!("screens.rs");
        assert!(
            screens.contains("self.finish_bar_focus("),
            "a secondary window applies the same rules to its own strip"
        );
    }
    #[test]
    fn back_takes_the_ring_and_leaves_the_picture_magnified() {
        let source = include_str!("input.rs");
        let start = source.find("fn keys_off_the_grid(").unwrap();
        let end = source[start..].find("fn handle_keys_on(").unwrap() + start;
        let rest = &source[start..end];
        assert!(
            !rest.contains("self.zoom_out()"),
            "the strip's Back is the ring's answer; the magnification is the second Back's"
        );
        let leave = rest.find("// Nothing else is a layer").expect("the ring is the last answer");
        let head = &rest[..leave];
        for panel in ["layout_editor.is_open_on(surface.kind)", "portrait_aspect_picker.is_open()", "show_settings"] {
            assert!(head.contains(panel), "{panel} is a layer and Back must close it first");
        }
        assert!(
            !head.contains("layout_picker.is_open()"),
            "the picker is answered earlier, by the owner-aware modal Back"
        );
    }

    /// The layout editor is a page over the Custom picker, not a replacement
    /// for it. Back leaves the ring on the control that opened it, Confirm on
    /// the slot it just wrote, and Enter on a preview cell is the remote's
    /// second merge press.
    #[test]
    fn the_layout_editor_hands_the_ring_back_to_the_right_control() {
        let picker = include_str!("pickers.rs");
        assert!(
            picker.contains("Answer::CLOSE_LEAVING_THE_FOCUS"),
            "opening the editor must not send the ring back to the toolbar"
        );
        assert!(picker.contains("layout_editor.from = from"), "Cancel needs the control it came from");
        assert!(picker.contains("slot_focus"), "Confirm needs the slot the pencil edits");
        assert!(
            picker.contains("app.layout_editor.open_on(state, app.window_view)"),
            "the pencil opens the editor on the surface it was pressed on"
        );
        assert!(
            !picker.contains("edit_slot.filter(|_| app.window_view.is_none())"),
            "a window's pencil must not be swallowed"
        );
        let screens = include_str!("screens.rs");
        assert!(
            screens.contains("if self.layout_editor.is_open_on(SurfaceKind::Window(window.id))")
                && screens.contains("self.finish_layout_editor(finished, SurfaceKind::Window(window.id))"),
            "the editor is painted and answered in the window that opened it"
        );
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        assert!(app.contains("state.slot_focus"), "Confirm puts the ring on that slot");
        assert!(
            app.contains("if self.layout_editor.is_open_on(SurfaceKind::Wall)"),
            "the wall paints only its own editor"
        );
        assert!(app.contains("PickerTab::Custom"), "both ways out return to the Custom page");
        let input = include_str!("input.rs");
        let cleared_origin = format!("{}layout_picker.from = None;", "self.");
        assert!(
            !app.contains(&cleared_origin) && !input.contains(&cleared_origin),
            "visiting the editor must not lose the control that opened the picker"
        );
        let editor = include_str!("layout_editor.rs");
        assert!(
            app.contains("if state.delete {") && app.contains("custom_layouts[slot] = None"),
            "Delete clears the edited slot and leaves the picker on its card"
        );
        assert!(
            editor.contains("layout-editor-delete") && editor.contains("let can_delete = !matches!"),
            "Delete is greyed out while the slot is on the wall"
        );
        assert!(
            editor.contains("payload.split_target_for(focused_cell")
                && editor.contains("let restore_focus = Some(ok.id)"),
            "Split follows the ring only on a cell; a greyed Split hands it to OK"
        );
        assert!(
            app.contains("if active {") && app.contains("set_layout(GridLayout::Custom(grid))"),
            "Confirm switches the wall only when the edited slot is already on it"
        );
        assert!(
            editor.contains("input::CONFIRM_KEYS") && editor.contains("focused == Some(response.id)"),
            "Enter on a focused preview cell is a merge press"
        );
        assert!(
            app.contains("layout-editor-grid-row-0")
                && app.contains("Exit::ScopeAt(\"layout-editor-grid-row-1\")"),
            "Up/Down cross the preview rows instead of leaving the grid"
        );
        assert!(
            app.contains("(\"layout-editor-entry\", ScopeDef::new(Axis::Row)")
                && app.contains("layout-editor-entry\", ScopeDef::new(Axis::Row).exit(Dir::Down")
                && app.contains(".exit(Dir::Right, Exit::Scope(\"layout-editor-rows\"))")
                && editor.contains("app.layout_editor.anchor = Some(hint_focus.id)")
                && editor.contains("egui::Sense::focusable_noninteractive()"),
            "the editor opens on a focus target with no visible ring"
        );
        assert!(
            editor.contains("focus_before == Some(split.id)"),
            "greying Split hands the ring to the preview, not the dimension row"
        );
        assert!(
            editor.contains("ring_was_on_split || ring_was_on_target"),
            "a pointer press leaves a ring that was elsewhere alone"
        );
        let at = editor.find("for (index, cell)").expect("the preview cell loop");
        let rest = &editor[at..];
        let end = rest.find("app.nav.close()").expect("the end of the preview loop");
        assert_eq!(
            rest[..end].matches("payload.enter()").count(),
            1,
            "one press must take one step, not set the anchor and clear it again"
        );
    }

    /// Up on a pinned strip answers what Back answers: the ring goes and the
    /// picture keeps the keyboard. It must not leave the magnification as well -
    /// a press that both dropped the ring and left the picture would be two
    /// layers at once, and the viewer would have no way to step off the strip
    /// without losing the picture.
    #[test]
    fn up_on_a_pinned_strip_hands_the_keys_back_without_leaving() {
        let source = include_str!("input.rs");
        let start = source.find("} else if keys.up && self.tile_bar_pinned()").unwrap();
        let rest = &source[start..];
        let end = rest.find("} else if keys.up
            && (self.bar_has_focus_on(surface, Bar::Status))").unwrap();
        assert!(rest[..end].contains("self.leave_controls(ctx)"), "the ring goes with Up");
        assert!(
            !rest[..end].contains("self.zoom_out()"),
            "Up leaves the picture magnified"
        );
    }

    /// The confirm key on a pinned strip is the viewer asking for the ring.
    ///
    /// The seat draws nothing, so a press that lands there looks like a press
    /// the program never heard - which is exactly what a viewer of an upright
    /// picture saw: Enter, no ring, and the first arrow was needed to light one.
    /// A floating strip keeps the seat: it is a layer the key opens, and a
    /// viewer who opened it has not aimed at anything yet.
    #[test]
    fn the_confirm_key_lights_a_pinned_strips_first_control() {
        let source = include_str!("input.rs");
        let start = source.find("if keys.enter && keys.enter_fresh {").unwrap();
        let tail = &source[start..(start + 900).min(source.len())];
        assert!(
            tail.contains("if self.tile_bar_pinned()"),
            "a pinned strip is not a layer the key opens"
        );
        assert!(
            tail.contains("self.claim_the_strip(surface)"),
            "the ring has to land on a control, not on the invisible seat"
        );
        assert!(
            tail.contains("surface.request_focus(tilebar::seat())"),
            "a floating strip keeps the seat, as it always has"
        );
        let helper = source.find("fn claim_the_strip(").unwrap();
        let body = &source[helper..(helper + 600).min(source.len())];
        assert!(body.contains("self.first_live_control()"), "a greyed control takes no ring");
        assert!(
            body.contains("unwrap_or_else(tilebar::seat)"),
            "an all-grey strip still needs somewhere to put the ring"
        );
    }

    /// Down on a pinned strip is the same request as the confirm key: the strip
    /// stands under the picture, so the arrow that points at it asks for the
    /// ring. It used to hand the keys to the status row, which is under the
    /// strip - a press that walked past the controls the viewer was aiming at.
    ///
    /// The arrow asks rather than does, and the ring is put down a frame later.
    /// egui latches a direction press before the frame's keys are handed out and
    /// spends it as the frame ends, walking the focus by geometry - and a widget
    /// given the focus on that frame has no lock to stop it, because a lock only
    /// takes hold on a widget that had the focus last frame. The ring therefore
    /// left the first control for whatever the layout had under it: on a
    /// recording, three lines deep, the fit button - the fifth control of
    /// thirteen. Nothing is latched on the frame after a press.
    #[test]
    fn down_asks_for_a_pinned_strips_ring_a_frame_ahead() {
        let source = include_str!("input.rs");
        let start = source.find("fn keys_of_the_magnified(").unwrap();
        let rest = &source[start..];
        let arm = rest.find("if keys.down {").unwrap();
        let tail = &rest[arm..(arm + 1500).min(rest.len())];
        assert!(tail.contains("if self.tile_bar_pinned()"), "Down points at the pinned strip");
        assert!(
            tail.contains("self.strip_claims.insert(surface.kind.window_id())"),
            "the arrow asks for the ring; egui would walk off one asked for now"
        );
        assert!(
            !tail.contains("self.claim_the_strip(surface)"),
            "and it must not be put down on the frame egui is walking"
        );
        let held = tail.find("self.hand_off_on(surface, Bar::Status)").unwrap();
        let claim = tail.find("self.strip_claims.insert(surface.kind.window_id())").unwrap();
        assert!(claim < held, "the status row is only reached when there is no pinned strip");
        // And the request is answered as the next frame begins, before any of
        // that frame's keys can be read against it.
        let asked = source.find("if self.strip_claims.remove(&surface.kind.window_id())").unwrap();
        let body = &source[asked..(asked + 300).min(source.len())];
        assert!(body.contains("self.claim_the_strip(surface)"), "the ring is put down there");
        assert!(body.contains("self.tile_bar.is_open()"), "and only while the strip is up");
        assert!(body.contains("self.tile_bar_pinned()"), "and only where it is pinned");
    }

    /// A grid edge hands the keys to the bar of the surface that owns them.
    /// The gate used to be `active_view.is_none()`, which kept the wall's
    /// arrows working but left a window's arrows stuck at the top and bottom
    /// of its grid even after the window got its own toolbar and status row.
    #[test]
    fn a_grid_edge_reaches_the_bars_of_either_surface() {
        let source = include_str!("input.rs");
        let start = source.find("fn keys_of_the_grid(").unwrap();
        let body = &source[start..(start + 1200).min(source.len())];
        assert!(
            !body.contains("on_the_wall"),
            "no wall-only gate may hold a window's arrows back"
        );
        assert!(
            body.contains("self.hand_off_on(surface, Bar::Toolbar)")
                && body.contains("self.hand_off_on(surface, Bar::Status)"),
            "both edges ask the surface-aware hand-off"
        );
        let hand = source.find("fn hand_off_on(").unwrap();
        let hand = &source[hand..(hand + 1200).min(source.len())];
        assert!(
            hand.contains("surface.is_wall()") && hand.contains("self.nav.first_in_scope"),
            "and that hand-off serves the wall and the window from one place"
        );
    }

    /// Starting a call from the microphone replaces the whole row with the
    /// handset, so the index the ring stood on no longer names the control the
    /// viewer pressed. The ring has to go with the press rather than be dropped
    /// with the widget that used to hold it - on every wall, because the row
    /// changes the same way whether the strip lies across a landscape picture,
    /// under an upright one, or down the side of a turned one.
    #[test]
    fn the_ring_follows_the_microphone_into_the_handset() {
        let source = include_str!("input.rs");
        let at = source.find("self.activate_bar_action(BarPress::on(surface), action);").unwrap();
        let tail = &source[at..(at + 700).min(source.len())];
        assert!(
            tail.contains("activate_bar_action(BarPress::on(surface), action)"),
            "the confirm key has to move the ring the row change took away"
        );
        let wall = include_str!("wall.rs");
        let start = wall.find("fn ring_follows_the_call(").unwrap();
        let body = &wall[start..(start + 1900).min(wall.len())];
        assert!(
            body.contains("TileBarAction::Mic | TileBarAction::Hangup"),
            "only the two ends of the call replace the row"
        );
        assert!(
            body.contains("press.focused.and_then(tilebar::index_of).is_none()"),
            "a press that never took the keyboard is given no ring"
        );
        assert!(
            body.contains("let turned_into = if self.talking")
                && body.contains("TileBarAction::Hangup")
                && body.contains("TileBarAction::Mic"),
            "the ring lands on the control the press turned into"
        );
        assert!(
            body.contains("FocusOp::Focus(target)"),
            "the ring goes to a control of the new row, not to the seat"
        );
    }

    /// The picture and its recording keep the ring, and the ring walks them.
    ///
    /// The strip carries the live controls and the recording's, and the two
    /// share nothing: the row under the ring is replaced whole. Left alone, the
    /// focus names a widget that is no longer drawn, egui drops it, and the
    /// arrows change channel instead of walking the controls: the keyboard left
    /// the strip on the press that asked for the recording. The ring therefore
    /// goes to the control that undoes the switch, and only a ring that was
    /// already on the strip is moved - a viewer watching the picture asked for
    /// no cursor.
    ///
    /// Upright the strip is pinned under the picture; landscape and a turned
    /// picture float it over one. The row is replaced the same way in all
    /// three, so all three keep the ring - what a floating strip adds is a clock,
    /// not another answer. It can be put away while the box answers, and a strip
    /// that is no longer drawn has no ring to keep.
    ///
    /// The ring is held by an **anchor** rather than by the place it was put:
    /// the row is drawn again for every picture, and it is not the same length
    /// twice - a row that carries a sound switch is one longer, and the switch
    /// comes and goes with the picture. A ring put on a place is a ring on a
    /// control that the next row has drawn over, and egui drops such a focus
    /// with the widget it named. So the anchor names the control - the way back
    /// to the picture - and the ring is put on it again for as long as the
    /// anchor holds.
    #[test]
    fn the_ring_keeps_the_strip_across_the_recording() {
        let source = include_str!("input.rs");
        let at = source.find("self.activate_bar_action(BarPress::on(surface), action);").unwrap();
        let tail = &source[at..(at + 1600).min(source.len())];
        assert!(
            tail.contains("activate_bar_action(BarPress::on(surface), action)"),
            "a switch of the row has to keep the ring the viewer asked for"
        );
        let wall = include_str!("wall.rs");
        let start = wall.find("fn ring_follows_the_switch(").unwrap();
        let body = &wall[start..(start + 2200).min(wall.len())];
        assert!(
            body.contains("press.focused.and_then(tilebar::index_of).is_none()"),
            "any strip that is up, and only a ring that was on one of its controls"
        );
        assert!(
            !body.contains("tile_bar_pinned"),
            "a floating strip carries the same row and keeps the ring too"
        );
        assert!(
            body.contains("action: TileBarAction::Live,"),
            "opening a recording anchors the ring on the way back"
        );
        assert!(
            body.contains("action: TileBarAction::Playback,"),
            "and leaving one anchors it on the way in"
        );
        assert!(
            body.contains("self.ring_anchor = None;"),
            "any other control is the viewer's own choice, and the anchor ends"
        );
        // The anchor is put on the row as it is drawn, every frame: a row that
        // is a frame shorter moves it, and a ring that was put on a place is a
        // ring on a control that is not there.
        let at = wall.find("fn place_the_anchored_ring(").unwrap();
        let body = &wall[at..(at + 2600).min(wall.len())];
        assert!(
            body.contains("self.the_control_for(action)"),
            "the anchor is found in the row being drawn"
        );
        assert!(
            body.contains("since.elapsed() > ANCHOR_WAIT"),
            "an anchor with no question behind it gives up"
        );
        assert!(
            body.contains("!tilebar::owns(id)"),
            "a ring that has left the strip is not the one the anchor holds"
        );
        assert!(
            body.contains("memory.request_focus(id)"),
            "and the ring is put on it"
        );
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        let at = app.find("self.place_the_anchored_ring(ctx);").unwrap();
        assert!(
            at > 0,
            "the ring is put on its anchor every frame, not once"
        );
        // The remote walking the strip is the viewer taking the ring back, and
        // a ring handed back to the wall is not one to keep.
        let at = source.find("if bar_owns && (keys.left || keys.right)").unwrap();
        let tail = &source[at..(at + 200).min(source.len())];
        assert!(
            tail.contains("self.ring_anchor = None"),
            "the remote walking the strip lets the anchor go"
        );
        let chrome = include_str!("chrome.rs");
        let at = chrome.find("fn leave_controls(").unwrap();
        assert!(
            chrome[at..(at + 600).min(chrome.len())].contains("self.ring_anchor = None"),
            "a ring handed back to the wall is not one to keep"
        );
    }

    /// The bar waits for the answer that is on its way to it.
    ///
    /// A floating strip has a clock of its own: eight seconds of no answer to
    /// it and it goes down. A question the box has not answered yet - a
    /// recording being opened - is an answer on its way, and the row it is
    /// about to replace is the row the viewer's ring is on. A bar that went
    /// down in the middle of the wait took the ring with it, and the keyboard
    /// went back to the picture: the arrows changed channel where the viewer
    /// was walking the controls. So the bar is held up until the answer lands,
    /// and the hold is for a while rather than for ever.
    ///
    /// The hold is the bar's clock, not a rule beside it: the time the bar has
    /// left is the time the hold has left, and the wall is asked to come back
    /// when it runs out - otherwise the bar would wait for an answer that never
    /// comes and stay up for good. The answer hands the clock back, starting it
    /// again, because a bar that has been waiting half a minute is not a bar the
    /// viewer has stopped using.
    #[test]
    fn the_bar_waits_for_the_answer_it_is_about_to_get() {
        let tilebar = include_str!("../tilebar.rs");
        assert!(
            tilebar.contains("pub fn hold(&mut self, now: Instant)"),
            "the bar can be held up"
        );
        assert!(
            tilebar.contains("pub fn held(&self, now: Instant) -> bool"),
            "and asked whether it is"
        );
        assert!(
            tilebar.contains("pub fn release(&mut self, now: Instant)"),
            "and let go when the answer lands, with its clock started again"
        );
        // The time the bar has left is the time the hold has left: that is what
        // the wall is asked to come back for.
        let at = tilebar.find("pub fn remaining(&self, now: Instant)").unwrap();
        let body = &tilebar[at..(at + 700).min(tilebar.len())];
        assert!(
            body.contains("Some(until) if now < until => Some((until - now).max(idle))"),
            "a held bar's clock is the hold's"
        );
        // The idle rule itself is unchanged: the hold is carried by the clock,
        // not by a second condition beside it.
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        let at = app.find("if let Some(left) = self.tile_bar.remaining(Instant::now())").unwrap();
        let tail = &app[at..(at + 2000).min(app.len())];
        assert!(
            !tail.contains("self.tile_bar.held(Instant::now())"),
            "the hold is the bar's clock, not a rule of its own"
        );
        assert!(
            tail.contains("ctx.request_repaint_after(left)"),
            "and the wall comes back when it runs out"
        );
        // The question holds it, and the answer - a recording, or the box saying
        // there is none to play - lets it go.
        let playback = include_str!("playback.rs");
        let at = playback.find("fn enter_playback(").unwrap();
        let tail = &playback[at..(at + 3500).min(playback.len())];
        assert!(
            tail.contains("self.tile_bar.hold(now)"),
            "the question holds the bar up"
        );
        let at = playback.find("fn start_playback(").unwrap();
        let tail = &playback[at..(at + 2500).min(playback.len())];
        assert!(
            tail.contains("self.tile_bar.release(Instant::now())"),
            "the answer lets it go"
        );
        let at = app.find("BackgroundEvent::PlaybackReady").unwrap();
        let tail = &app[at..(at + 3500).min(app.len())];
        assert!(
            tail.contains("self.tile_bar.release(Instant::now())"),
            "and so does the box saying there is nothing to play"
        );
        // A finger takes the same strip action a key does, but the ring is
        // only kept when the press came with one: the shared entrance asks
        // `index_of`, so a strip opened by hand keeps no ring.
        let wall = include_str!("wall.rs");
        let at = wall.find("let press = BarPress::on(bar_surface);").unwrap();
        let tail = &wall[at..(at + 240).min(wall.len())];
        assert!(
            tail.contains("ring_moved = self.activate_bar_action(press, *action)"),
            "a finger runs the same entrance, with its own ring answer"
        );
    }

    /// The strip is one waiting mark while the box answers, and nothing on it
    /// can be pressed twice.
    ///
    /// A press that asked for a recording used to leave a live row on the
    /// screen until the box answered, and that row still offered a microphone,
    /// another way into the recording, a turn of the picture and a whole walk
    /// of controls - all of them about a picture that was about to be replaced.
    /// A call opened in that wait took the whole strip for its handset and was
    /// still there when the recording came up.
    #[test]
    fn the_strip_waits_for_the_recording_with_nothing_to_press() {
        let wall = include_str!("wall.rs");
        let at = wall.find("fn tile_bar_entries(").unwrap();
        let body = &wall[at..(at + 2000).min(wall.len())];
        assert!(
            body.contains("if self.playback_is_asking()")
                && body.contains("tilebar::Control::Waiting"),
            "the waiting strip carries one mark and no controls"
        );
        let at = wall.find("fn tile_bar_available(").unwrap();
        let body = &wall[at..wall[at..].find("\n    /// ").map(|e| at + e).unwrap_or(wall.len())];
        assert!(
            body.contains("TileBarAction::NoSound")
                && body.contains("TileBarAction::Waiting"),
            "the mark is not a control"
        );
        // One question, and only the answer to that question is about what is
        // on the screen.
        let playback = include_str!("playback.rs");
        let at = playback.find("fn enter_playback(").unwrap();
        let body = &playback[at..(at + 3000).min(playback.len())];
        assert!(
            body.contains("if self.playback_is_asking()") && body.contains("return;"),
            "a second press is not another question"
        );
        assert!(
            body.contains("self.playback_asking = Some((channel, now))"),
            "the question is recorded with the picture it belongs to"
        );
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        let at = app.find("BackgroundEvent::PlaybackReady").unwrap();
        let body = &app[at..(at + 2000).min(app.len())];
        assert!(
            body.contains("self.playback_is_asking()") && body.contains("asked == *channel"),
            "only a question still on the screen has an answer"
        );
        // The keys cannot fall through to the picture while the strip waits.
        let input = include_str!("input.rs");
        let at = input.find("if self.playback_is_asking()").unwrap();
        let body = &input[at..(at + 900).min(input.len())];
        assert!(
            body.contains("if self.playback_is_asking()")
                && body.contains("consume_any(input, &CONFIRM_KEYS)")
                && body.contains("memory.request_focus(tilebar::seat())"),
            "the arrows and the confirm key are taken, and the seat keeps the focus"
        );
        // The mark turns, and it is drawn outside the walk.
        let tilebar = include_str!("../tilebar.rs");
        let at = tilebar.find("Control::Waiting =>").unwrap();
        let body = &tilebar[at..(at + 400).min(tilebar.len())];
        assert!(
            body.contains("icons::waiting_in") && body.contains("continue;"),
            "the mark takes no press and no stop on the walk"
        );
        let icons = include_str!("../icons.rs");
        assert!(
            icons.contains("input.time") && icons.contains("circle_arc"),
            "and it turns with the clock"
        );
        // The wait is about the picture on the screen, not only a clock: the
        // paths that change the magnification do not all settle the bar, so a
        // question left behind must not put a recording on another picture.
        let at = playback.find("fn playback_is_asking(").unwrap();
        let body = &playback[at..(at + 900).min(playback.len())];
        assert!(
            body.contains("self.effective_zoom() == Some(channel)"),
            "a viewer who left the picture is not waiting for it"
        );
        assert_eq!(
            ANCHOR_WAIT,
            crate::tilebar::HOLD,
            "the strip and the question are held for the same wait"
        );
        // And an answer ends the question it was asked about, even when the
        // viewer has left: stepping back must not find a strip still waiting.
        let at = app.find("a recording answered a question no longer asked").unwrap();
        let head = &app[at.saturating_sub(1000)..at];
        assert!(
            head.contains("asked == *channel") && head.contains("self.playback_asking = None"),
            "an answer ends the question it was asked about"
        );
        // A call that outlived the wait is ended when the recording opens, but
        // only one that is actually up: letting go clears the ring's anchor.
        let at = playback.find("fn start_playback(").unwrap();
        let body = &playback[at..(at + 2000).min(playback.len())];
        assert!(
            body.contains("if self.talking {") && body.contains("self.set_talking(false)"),
            "the recording cannot inherit a call"
        );
    }

    /// A Back with no ring on the strip is the way out, not a press spent on
    /// a focus nothing drew.
    ///
    /// A finger on the switch between a picture and its recording used to
    /// leave the strip's seat focused on the next frame. The seat owns the
    /// keyboard without drawing a ring, so `end_frame` called the controls the
    /// owner and the first Back was spent surrendering a cursor the viewer
    /// could not see; only the second left the magnified picture.
    ///
    /// The wait for the box's answer puts the keyboard on that same seat for
    /// as long as the strip is one turning mark. A box that answers within the
    /// frame leaves none behind, and a box that takes a frame longer leaves
    /// the seat focused in the recording that opens - so a fix that only stops
    /// the seat being queued for the next frame works on the fast box and not
    /// on the slow one. Both are answered by the state the press was aimed at:
    /// the focus the last frame ended on.
    #[test]
    fn a_back_with_no_visible_ring_leaves_the_picture_at_once() {
        // A ring that is drawn is still let go by the first Back: the rule is
        // owned by `owner`, read at the end of the last frame, and not by a
        // focus egui may already have dropped on this one.
        let input = include_str!("input.rs");
        let at = input.find("fn keys_off_the_grid(").unwrap();
        let body = &input[at..(at + 9000).min(input.len())];
        let back = body.find("if keys.back {").unwrap();
        let branch = &body[back..(back + 6000).min(body.len())];
        assert!(
            branch.contains("self.leave_controls(ctx);")
                && !branch.contains("focused.is_some_and(|id| id != tilebar::seat())"),
            "a visible ring is still the first Back's business"
        );
        assert!(
            branch.contains("self.focus_at_end == Some(tilebar::seat())")
                && branch.contains("self.back(surface);"),
            "a seat with no ring is the way out in one press"
        );
        assert!(
            input.contains("if keys.back {") && input.contains("self.back(surface);"),
            "with no focus at all the press goes straight to back"
        );
        // The two are read together, from the frame the viewer was looking at,
        // and not from the press's own frame - egui has dropped its focus by
        // then and a ring that was on the strip would read as none.
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        let at = app.find("fn focus_outcome(").unwrap();
        let helper = &app[at..(at + 800).min(app.len())];
        assert!(
            helper.contains("focused") && app.contains("self.focus_at_end = at_end;"),
            "the rule reads the focus the last frame ended on"
        );
        assert!(
            app.contains("focus_at_end: None,"),
            "the remembered focus starts with the app"
        );
        let playback = include_str!("playback.rs");
        assert!(
            playback.contains("let keep_ring = self.ring_anchor.is_some();")
                && playback.contains("self.set_restore_focus(keep_ring.then(tilebar::seat), self.bar_surface())"),
            "a switch without a ring does not put the keyboard on the seat"
        );
        assert!(
            playback.contains("if !keep_ring {")
                && playback.contains("self.release_the_waiting_seat();")
                && include_str!("mod.rs").contains("FocusOp::SurrenderBarSeat"),
            "the seat the wait left behind is given up when the answer lands"
        );
        let at = app.find("toast-no-recording").unwrap();
        assert!(
            app[at.saturating_sub(600)..at].contains("self.release_the_waiting_seat()"),
            "an answer with no recording gives the keys back too"
        );
        let wall = include_str!("wall.rs");
        assert!(
            wall.contains("if self.restore_focus == Some(tilebar::seat())")
                && wall.contains("self.set_restore_focus(restore_focus, bar_surface)"),
            "a finger's press does not leave a seat queued for the next frame"
        );
    }

    /// Stepping off a recording with the arrows leaves the arrows with the
    /// picture.
    ///
    /// A finger on the way into a recording draws no ring. Left then steps to
    /// the camera before it, and the recording goes with the picture - but
    /// `leave_playback` used to put the strip's seat on the next frame however
    /// the recording was left. The seat draws nothing, yet the first Right on
    /// the new camera was its first arrow: it lit the first control of the bar
    /// instead of stepping the picture back. A live picture stepped the same
    /// way was never affected, because there was no recording to put away.
    #[test]
    fn stepping_past_a_recording_leaves_the_arrows_with_the_picture() {
        let playback = include_str!("playback.rs");
        let at = playback.find("fn leave_playback(").unwrap();
        let body = &playback[at..(at + 2200).min(playback.len())];
        assert!(
            body.contains("let keep_ring = self.bar_focus()")
                && body.contains("tilebar::index_of"),
            "only a ring drawn on a control is worth a seat"
        );
        assert!(
            body.contains("self.set_restore_focus(keep_ring.then(tilebar::seat), self.bar_surface());")
                && !body.contains("self.restore_focus = Some(tilebar::seat());"),
            "leaving a recording with no ring queues no seat"
        );
        let paging = include_str!("paging.rs");
        let at = paging.find("fn step_zoom_with").unwrap();
        assert!(
            paging[at..(at + 1800).min(paging.len())].contains("self.leave_playback();"),
            "a step to another camera puts its recording away"
        );
    }

    /// The strip is walked by Left and Right whichever way it lies.
    ///
    /// A turned strip runs down the screen and was given Up and Down to walk it -
    /// which took the vertical pair away from the picture underneath, and left a
    /// viewer pressing the sideways arrows with nothing moving. The quarter turn
    /// is how the picture is drawn, not a second axis for the hand: one scope,
    /// one pair of arrows.
    #[test]
    fn a_turned_strip_is_walked_by_the_sideways_arrows() {
        let source = include_str!("input.rs");
        let start = source.find("fn parse_keys(").unwrap();
        let rest = &source[start..];
        let arm = rest.find("_ if bar_owns =>").unwrap();
        let tail = &rest[arm..(arm + 1000).min(rest.len())];
        assert!(
            tail.contains("keys.left = input.consume_key(none, Key::ArrowLeft)"),
            "Left walks the strip"
        );
        assert!(
            tail.contains("keys.right = input.consume_key(none, Key::ArrowRight)"),
            "Right walks the strip"
        );
        assert!(
            !rest[..rest.find("fn handle_keys_on(").unwrap_or(rest.len())].contains("bar_owns &&"),
            "there is no second arm for a turned strip"
        );
        assert!(!rest.contains("bar_vertical"), "the walk has one axis, not two");
    }

    /// One scope for the strip, so that no second pair of arrows is left
    /// answering the same row of controls.
    #[test]
    fn the_strip_registers_one_scope() {
        let source = include_str!("mod.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        assert!(
            !source.contains("\"tile-bar-column\""),
            "a turned strip has no scope of its own"
        );
        assert!(
            source.contains("(\"tile-bar-row\", ScopeDef::new(Axis::Row).wrap())"),
            "the shared strip is the one turning row"
        );
    }

    /// A finger on the strip must not take the keyboard with it.
    ///
    /// egui puts the focus on a widget it is clicked on, so a press on a button
    /// left the ring standing on it - and the next arrow walked the strip
    /// instead of the picture. The press is still answered; it just does not
    /// decide who reads the keyboard.
    #[test]
    fn a_finger_on_the_strip_does_not_take_the_keys() {
        let wall = include_str!("wall.rs");
        let start = wall.find("fn tile_bar_overlay(").unwrap();
        let rest = &wall[start..];
        let arm = rest.find("A finger on the strip is not the remote taking it").unwrap();
        let tail = &rest[arm..(arm + 1400).min(rest.len())];
        assert!(
            tail.contains("panel.bar.contains(pos)"),
            "the band a pinned strip stands in is the strip"
        );
        assert!(
            tail.contains("self.tile_bar_pinned() && ui.input(|input| input.pointer.any_pressed())"),
            "a floating strip is a layer and keeps the keys; and the press is the pointer's, \
             because a press on the strip never reaches the tile"
        );
        assert!(
            tail.contains("self.leave_controls(ui.ctx())"),
            "the ring goes with the finger, so the arrows go back to the picture"
        );
    }

    /// egui 0.32: a focused widget with `Sense::click()` is clicked by either
    /// Enter or Space. This is the second activation the manual bar branch has
    /// to prevent - and the reason consuming only Enter left Space looking
    /// broken. The test drives a real frame both ways.
    fn confirm_key_clicks_the_focus(key: Key, consume: bool) -> bool {
        let ctx = egui::Context::default();
        let id = Id::new("confirm-probe");
        let mut clicked = false;
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 100.0))),
            events: vec![press(key)],
            ..Default::default()
        };
        let _ = ctx.run(raw, |ctx| {
            ctx.memory_mut(|memory| memory.request_focus(id));
            if consume {
                ctx.input_mut(|input| input::consume_any(input, &input::CONFIRM_KEYS));
            }
            egui::CentralPanel::default().show(ctx, |ui| {
                let response = ui.interact(
                    Rect::from_min_size(pos2(0.0, 0.0), vec2(40.0, 40.0)),
                    id,
                    Sense::click(),
                );
                clicked = response.clicked();
            });
        });
        clicked
    }

    #[test]
    fn only_a_confirm_key_left_in_flight_fake_clicks_a_widget() {
        for key in input::CONFIRM_KEYS {
            assert!(confirm_key_clicks_the_focus(key, false), "{key:?} is a fake click");
            assert!(
                !confirm_key_clicks_the_focus(key, true),
                "{key:?} must be taken out before the widget is drawn"
            );
        }
    }

    /// `||` short-circuits; `consume_any` must not. A frame carrying two
    /// synonyms has to lose both, or the leftover reaches the next layer.
    #[test]
    fn consume_any_takes_every_synonym_out_of_one_frame() {
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 100.0))),
            events: vec![
                press(Key::Enter),
                press(Key::Space),
                press(Key::Escape),
                press(Key::BrowserBack),
            ],
            ..Default::default()
        };
        let _ = ctx.run(raw, |ctx| {
            ctx.input_mut(|input| {
                assert!(input::consume_any(input, &input::CONFIRM_KEYS));
                assert!(input::consume_any(input, &input::BACK_KEYS));
                for key in [Key::Enter, Key::Space, Key::Escape, Key::BrowserBack] {
                    assert!(!input.key_pressed(key), "{key:?} was left in the queue");
                }
                assert!(!input::consume_any(input, &input::CONFIRM_KEYS), "nothing left to take");
            });
        });
    }

    /// The upright page arrows are hand-drawn `Sense::click()` widgets and the
    /// application turns the page for them too. Without taking the confirm key
    /// here, egui's fake click on the focused arrow turns a second page.
    #[test]
    fn the_upright_page_arrows_own_their_confirm_key() {
        let source = include_str!("input.rs");
        let branch = source.find("if let Some(forward) = forward").unwrap();
        let tail = &source[branch..branch + 600];
        assert!(tail.contains("consume_any(input, &CONFIRM_KEYS)"));
        // The turn itself goes to whichever window the remote is talking to;
        // the mock-up's button is the wall's, so the wall answers here.
        assert!(tail.contains("self.page_command(forward, true)"));
    }

    /// A window opened by a confirm key swallows the key for a few frames, so
    /// it cannot activate the control the window has just focused. That has to
    /// cover Space as well as Enter.
    #[test]
    fn an_opening_window_swallows_both_confirm_keys() {
        let source = include_str!("mod.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let swallow = source.find("if self.swallow_confirm > 0").unwrap();
        assert!(
            source[swallow..swallow + 400]
                .contains("input::consume_any(i, &input::CONFIRM_KEYS)"),
            "the opening press must be taken in both spellings"
        );
    }

    /// eframe does not return from `run_native` on the desktop, so the only
    /// chance to let the audio devices go on a healthy stack is the frame that
    /// sees the close request. Reads the source because removing these two
    /// lines still leaves a process that exits - it just exits through the
    /// loader's TLS callbacks, where a cpal join panic aborts it.
    #[test]
    fn the_close_frame_lets_the_audio_devices_go() {
        let source = include_str!("mod.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let pump = source.find("fn pump_background(").unwrap();
        let close = pump + source[pump..]
            .find("if ctx.input(|input| input.viewport().close_requested())")
            .unwrap();
        let tail = &source[close..close + 1400];
        assert!(tail.contains("crate::audio::shutdown();"), "the output device is let go on close");
        assert!(tail.contains("crate::mic::shutdown();"), "the microphone is let go on close");
    }

    /// A bar that goes down on its idle clock does so after the frame's focus
    /// rules have run, so it must take the focus with it. Without this the
    /// seat is an id with no widget behind it until egui notices a frame or
    /// two later - the wall has no keys in the meantime.
    #[test]
    fn the_idle_bar_takes_its_focus_with_it() {
        let source = include_str!("mod.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let zero = source.find("left.is_zero()").unwrap();
        let hide = zero + source[zero..].find("self.tile_bar.hide();").unwrap();
        let tail = &source[hide..hide + 400];
        assert!(tail.contains("self.leave_controls(ctx)"), "an idle hide must surrender the focus");
    }

    /// The net under the bar holds it up as well as down. Upright and magnified
    /// the strip is pinned, and the frame's own reasons - the grid, the blank, a
    /// panel over the wall - are the only ones that take it away; a press that
    /// opened it is not what it waits for, so nothing that leaves it down by
    /// accident may survive to the next frame.
    #[test]
    fn the_frame_puts_a_pinned_bar_back_up() {
        let source = include_str!("mod.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let net = source.find("|| (self.panel_anchor().is_some() && !self.talking)").unwrap();
        let tail = &source[net..net + 900];
        assert!(
            tail.contains("self.tile_bar_pinned() && !self.tile_bar.is_open()"),
            "a pinned strip is put back rather than waited for"
        );
        assert!(tail.contains("self.tile_bar.show("), "and it is put back up");
    }

    /// The lock `tilebar::draw`, `Nav::finish` and `timeline_input` each put
    /// on whatever they have focused. egui's `begin_pass` reads the filter
    /// left at the end of the *previous* frame, and only a widget that claims
    /// both axes stops the geometric focus walk.
    fn lock_arrows(ctx: &egui::Context, id: Id) {
        ctx.memory_mut(|memory| {
            memory.set_focus_lock_filter(
                id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    ..Default::default()
                },
            );
        });
    }

    /// One frame of the magnified viewport with the seat's real geometry: two
    /// pixels in the bar's top-left corner, the first button down and to its
    /// right, the recording's strip below, and the wall's two bars at the
    /// screen's edges. `keep_seat` is the end-of-frame rule under test - the
    /// old one surrendered the seat every frame and asked for it again, so
    /// the lock drawn on it never reached the next `begin_pass`.
    fn focus_frame(
        ctx: &egui::Context,
        frame: usize,
        key: Option<Key>,
        keep_seat: bool,
        start: Id,
        timeline: bool,
    ) -> Option<Id> {
        let (toolbar, status, strip) =
            (Id::new("toolbar"), Id::new("status"), Id::new("xgview-timeline"));
        let (seat, first) = (tilebar::seat(), tilebar::control(0));
        let events: Vec<egui::Event> = key.map(press).into_iter().collect();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0))),
            events,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            // `handle_keys`, before anything is drawn.
            if frame == 0 {
                ctx.memory_mut(|memory| memory.request_focus(start));
            }
            // The old code answered the seat only in the branch reached when
            // the wall did *not* own the keys; a frame that owned them left
            // the focus on the seat for egui to walk by geometry. The fix
            // answers it here, before either branch can be taken.
            if keep_seat {
                if let Some(target) = tilebar::first_arrow_target(
                    true,
                    ctx.memory(|memory| memory.focused()),
                    key.is_some(),
                ) {
                    ctx.memory_mut(|memory| memory.request_focus(target));
                    // The strip reads its Down from this same queue; the press
                    // is already spent on the seat. `begin_pass` reads the raw
                    // events, so this does not stop egui's walk - the lock does.
                    ctx.input_mut(|input| {
                        for k in [Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown] {
                            input.consume_key(Modifiers::NONE, k);
                        }
                    });
                }
            }
            egui::CentralPanel::default().show(ctx, |ui| {
                let _ = ui.interact(
                    Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 30.0)),
                    toolbar,
                    Sense::click(),
                );
                let _ = ui.interact(
                    Rect::from_min_size(pos2(0.0, 570.0), vec2(800.0, 30.0)),
                    status,
                    Sense::click(),
                );
                let seat_widget = ui.interact(
                    Rect::from_min_size(pos2(203.0, 403.0), vec2(2.0, 2.0)),
                    seat,
                    Sense::focusable_noninteractive(),
                );
                let first_widget = ui.interact(
                    Rect::from_min_size(pos2(209.0, 409.0), vec2(40.0, 40.0)),
                    first,
                    Sense::click(),
                );
                // Only a recording has a strip under the bar. A live picture
                // has nothing down there for egui to walk onto.
                let strip_widget = timeline.then(|| {
                    ui.interact(
                        Rect::from_min_size(pos2(200.0, 470.0), vec2(400.0, 50.0)),
                        strip,
                        Sense::click_and_drag(),
                    )
                });
                if seat_widget.has_focus() {
                    lock_arrows(ctx, seat);
                }
                if first_widget.has_focus() {
                    lock_arrows(ctx, first);
                }
                if strip_widget.as_ref().is_some_and(|widget| widget.has_focus()) {
                    lock_arrows(ctx, strip);
                    // Up hands the keys back to the control they came from.
                    if key == Some(Key::ArrowUp) {
                        ctx.memory_mut(|memory| memory.request_focus(first));
                    }
                }
            });
            // `end_frame`: a focus the navigation layer does not own is given
            // up, and one that is not the bar's goes back to the seat.
            if let Some(focused) = ctx.memory(|memory| memory.focused()) {
                let keeps = if keep_seat {
                    viewport_keeps_focus(focused, true, timeline, timeline.then_some(strip))
                } else {
                    timeline && focused == strip
                };
                if focused != first && !keeps {
                    ctx.memory_mut(|memory| memory.surrender_focus(focused));
                }
            }
            let focused = ctx.memory(|memory| memory.focused());
            let strip_focus = timeline && focused == Some(strip);
            if !focused.is_some_and(tilebar::owns) && !strip_focus {
                ctx.memory_mut(|memory| memory.request_focus(seat));
            }
        });
        ctx.memory(|memory| memory.focused())
    }

    fn walk_seat(key: Key, keep_seat: bool, timeline: bool) -> Vec<Option<Id>> {
        let ctx = egui::Context::default();
        (0..4)
            .map(|frame| {
                focus_frame(
                    &ctx,
                    frame,
                    (frame == 2).then_some(key),
                    keep_seat,
                    tilebar::seat(),
                    timeline,
                )
            })
            .collect()
    }

    /// The old rule, written down so the reason for the fix is not lost: a
    /// seat rebuilt every frame has a default event filter, so egui walks the
    /// focus geometrically and only Down and Right find the first button.
    #[test]
    fn a_seat_rebuilt_every_frame_is_walked_in_only_two_directions() {
        for key in [Key::ArrowDown, Key::ArrowRight] {
            assert_eq!(
                walk_seat(key, false, false)[2],
                Some(tilebar::control(0)),
                "{key:?} found the button by geometry"
            );
        }
        for key in [Key::ArrowUp, Key::ArrowLeft] {
            assert_ne!(
                walk_seat(key, false, false)[2],
                Some(tilebar::control(0)),
                "{key:?} walked off the bar entirely"
            );
        }
    }

    /// Every arrow is the same request: light the first button. One idle
    /// frame is needed for the seat's lock to reach `begin_pass`, which is
    /// also what a viewer's two separate key presses always have.
    #[test]
    fn every_arrow_from_the_seat_lights_the_first_button() {
        for timeline in [false, true] {
            for key in [Key::ArrowUp, Key::ArrowDown, Key::ArrowLeft, Key::ArrowRight] {
                let seen = walk_seat(key, true, timeline);
                let state = if timeline { "recording" } else { "live" };
                assert_eq!(seen[0], Some(tilebar::seat()), "{state}: opens on its seat");
                assert_eq!(
                    seen[2],
                    Some(tilebar::control(0)),
                    "{state}, {key:?}: must light the first button"
                );
                assert_eq!(
                    seen[3],
                    Some(tilebar::control(0)),
                    "{state}, {key:?}: and the ring stays put"
                );
            }
        }
    }

    /// A focused strip keeps its arrows: Up hands them back to a control,
    /// Down stays with the strip, and neither puts a ring on the wall's bars.
    #[test]
    fn a_focused_strip_keeps_its_arrows_out_of_the_walls_bars() {
        let strip = Id::new("xgview-timeline");
        for key in [Key::ArrowUp, Key::ArrowDown] {
            let ctx = egui::Context::default();
            let seen: Vec<Option<Id>> = (0..4)
                .map(|frame| {
                    focus_frame(&ctx, frame, (frame == 2).then_some(key), true, strip, true)
                })
                .collect();
            assert_ne!(seen[2], Some(Id::new("toolbar")), "{key:?} reached the toolbar");
            assert_ne!(seen[2], Some(Id::new("status")), "{key:?} reached the status row");
            let expected = if key == Key::ArrowUp {
                Some(tilebar::control(0))
            } else {
                Some(strip)
            };
            assert_eq!(seen[2], expected, "{key:?} goes where the recording says");
        }
    }

    /// What egui does on the frame a control is drawn grey: the ring the frame
    /// began with is gone by the time it ends, so the hand-off cannot read the
    /// focus that is left.
    #[test]
    fn a_control_drawn_grey_has_no_focus_left_at_the_end_of_the_frame() {
        let ctx = egui::Context::default();
        let id = tilebar::control(2);
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(200.0, 100.0))),
                ..Default::default()
            },
            |ctx| {
                ctx.memory_mut(|memory| memory.request_focus(id));
                assert_eq!(ctx.memory(|memory| memory.focused()), Some(id));
                egui::CentralPanel::default().show(ctx, |ui| {
                    let _ = icons::button_in(
                        ui,
                        Rect::from_min_size(pos2(0.0, 0.0), vec2(40.0, 40.0)),
                        id,
                        Icon::TimelineZoomIn,
                        false,
                        true,
                        "",
                        false,
                    );
                });
                assert!(
                    ctx.memory(|memory| memory.focused()).is_none(),
                    "egui surrenders the focus when it draws a control as grey"
                );
            },
        );
    }

    /// The frame a confirm key greys the very control the ring is on. The key is
    /// answered at the start of the frame, so the control is drawn grey and
    /// egui has given the focus up before the frame ends - but the ring was on a
    /// control when the frame began, and it has to be handed to the next live
    /// one rather than disappear onto the seat.
    #[test]
    fn a_confirm_key_that_greys_its_control_still_passes_the_ring_on() {
        let ctx = egui::Context::default();
        let from = tilebar::control(2);
        let live = [true, true, false, true, true];
        let mut seen = Vec::new();
        for frame in 0..2 {
            let pressed = frame == 0;
            let events: Vec<egui::Event> = pressed.then(|| press(Key::Enter)).into_iter().collect();
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 200.0))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    if frame == 0 {
                        ctx.memory_mut(|memory| memory.request_focus(from));
                    }
                    let focus_before = ctx.memory(|memory| memory.focused());
                    if pressed {
                        // `handle_keys` answers the confirm key before the bar
                        // is drawn, and takes both spellings out of the queue.
                        // The press takes the last step of the zoom ladder.
                        ctx.input_mut(|i| assert!(input::consume_any(i, &input::CONFIRM_KEYS)));
                    }
                    egui::CentralPanel::default().show(ctx, |ui| {
                        for (index, _) in live.iter().enumerate() {
                            let rect = Rect::from_min_size(
                                pos2(20.0 + index as f32 * 45.0, 20.0),
                                vec2(40.0, 40.0),
                            );
                            let sense = if index == 2 { Sense::hover() } else { Sense::click() };
                            let _ = ui.interact(rect, tilebar::control(index), sense);
                        }
                    });
                    // `end_frame`: hand off from a greyed control, then put a
                    // stray focus back on the bar's seat.
                    let focused = ctx.memory(|memory| memory.focused());
                    if frame == 0 {
                        assert!(focused.is_none(), "the grey draw gave egui's focus up");
                        assert_eq!(
                            XgViewApp::grey_handoff(focused, None, &live),
                            None,
                            "the old rule, which read only the focus left, handed on nothing"
                        );
                    }
                    if let Some(target) = XgViewApp::grey_handoff(focused, focus_before, &live) {
                        ctx.memory_mut(|memory| memory.request_focus(target));
                    }
                    let focused = ctx.memory(|memory| memory.focused());
                    if !focused.is_some_and(tilebar::owns) {
                        ctx.memory_mut(|memory| memory.request_focus(tilebar::seat()));
                    }
                    seen.push(ctx.memory(|memory| memory.focused()));
                },
            );
        }
        assert_eq!(seen[0], Some(tilebar::control(3)), "the ring went to the next live control");
        assert_eq!(seen[1], Some(tilebar::control(3)), "and stayed there on the next frame");
    }

    /// The hand-off cannot read only the focus that is left: a window over the
    /// wall owns that, and the frame a control greys has none at all.
    #[test]
    fn the_grey_handoff_knows_where_the_frame_began() {
        assert!(
            include_str!("mod.rs").contains("self.step_off_a_greyed_control(ctx, focus_before)"),
            "the frame's starting focus has to reach the hand-off"
        );
        let wall = include_str!("wall.rs");
        let guard = wall.find("fn step_off_a_greyed_control(").unwrap();
        let tail = &wall[guard..guard + 900];
        assert!(tail.contains("focus_before"), "the fallback must be there");
        assert!(tail.contains("!self.modal_is_up()"), "a window owns its own focus");
        assert!(tail.contains("self.panel_anchor().is_none()"), "and so does a panel");
    }

    /// A grey control inside a window or panel is not a stop either. The
    /// navigation layer drops it from the ring, and the frame that greys it
    /// hands the ring to the next live control rather than leaving the remote
    /// on a button that answers nothing.
    #[test]
    fn a_grey_control_in_a_window_is_not_the_end_of_the_walk() {
        let nav = include_str!("../nav.rs");
        assert!(
            nav.contains("if !response.enabled()"),
            "a disabled widget must not be registered as a stop"
        );
        // The recovery is one query on the navigation layer, shared by both
        // surfaces; the wall no longer owns a second copy of these rules.
        let nav = include_str!("../nav.rs");
        let at = nav.find("pub fn recover_focus(").unwrap();
        let body = &nav[at..(at + 1200).min(nav.len())];
        assert!(body.contains("self.went_grey(*before)"));
        assert!(body.contains("self.grey_handoff(before)"));
        assert!(body.contains("self.live(id)"));
    }

    #[test]
    fn a_window_holding_the_zoom_never_hands_the_wall_the_strip_focus() {
        // The strip is one application-wide object: it is open while a window
        // is magnified, yet the wall draws no strip widget in those frames.
        // Giving the wall's focus the strip's seat made accesskit panic -
        // "Focused ID is not in the node list". Every strip focus net is now
        // behind the surface that owns the bar, and both surfaces call the
        // same net.
        let body = include_str!("mod.rs");
        let body = &body[..body.find("#[cfg(test)]").unwrap_or(body.len())];
        let from = body.find("fn finish_bar_focus(").unwrap();
        let to = body[from..].find("fn finish_bar_clock(").unwrap() + from;
        let frame = &body[from..to];
        let nets = frame.matches("if self.tile_bar.is_open()").count();
        assert!(nets >= 2, "the shared net covers the greyed control and the seat");
        assert!(
            frame.matches("bar_here").count() >= nets,
            "each strip focus net must be guarded by the surface that draws it"
        );
        let input = include_str!("input.rs");
        let draws = input.find("fn draws_bar(").unwrap();
        let rule = &input[draws..draws + 300];
        assert!(rule.contains("SurfaceKind::Wall => app.wall_draws_tile_bar()"));
        assert!(rule.contains("SurfaceKind::Window(id) => app.zoom_owner == Some(id)"));
        let screens = include_str!("screens.rs");
        assert!(
            screens.contains("self.finish_bar_focus(") && screens.contains("self.finish_bar_clock("),
            "the window finishes its own frame with the strip's rules"
        );
        let helper = body.find("fn wall_draws_tile_bar").unwrap();
        let rule = &body[helper..helper + 200];
        assert!(rule.contains("zoom_owner.is_none()"));
        assert!(rule.contains("scheduler.is_zoomed()"));
    }
    #[test]
    fn a_window_holding_the_zoom_keeps_its_strip_open() {
        // The strip is one application-wide object. `start_frame` on the wall
        // shuts it whenever the wall itself shows no magnified picture - which
        // is every frame while a window holds the one zoom. That net had to be
        // gated on the wall owning the zoom: otherwise it shut the strip the
        // window had just opened, a few milliseconds later, so the bar flashed
        // and a press on it did nothing.
        let body = include_str!("mod.rs");
        let body = &body[..body.find("#[cfg(test)]").unwrap_or(body.len())];
        let from = body.find("fn begin_frame(").unwrap();
        let to = body[from..]
            .find("FrameStart { clock:")
            .map(|at| from + at)
            .unwrap_or(body.len());
        let frame = &body[from..to];
        let hide = frame.find("self.tile_bar.hide()").unwrap();
        let gate = frame[..hide].rfind("if self.zoom_owner.is_none()").unwrap();
        let net = &frame[gate..hide];
        assert!(
            net.contains("!self.scheduler.is_zoomed()"),
            "the wall's strip net must still shut the bar when the wall is not magnified"
        );
        assert!(
            net.contains("self.zoom_owner.is_none()"),
            "but only when the wall - not a window - owns the zoom"
        );
    }

    /// The recording strip is not a second input system in a window.
    ///
    /// Keeping the waiting mark, the confirm key and the strip's focus on one
    /// pipeline is what makes a recording opened in a secondary window behave
    /// like one opened on the wall. The checks pin the seams: one key handler
    /// for both surfaces, focus answers addressed to the drawing surface, and
    /// the strip's clock and focus closed by that surface as well.
    #[test]
    fn a_window_plays_a_recording_on_the_same_pipeline() {
        let screens = include_str!("screens.rs");
        let keys = screens.find("fn window_keys(").unwrap();
        let keys = &screens[keys..screens[keys..].find("fn window_toolbar(").unwrap() + keys];
        assert!(
            keys.contains("handle_keys_on(Surface::window("),
            "a window must run the same key pipeline as the wall"
        );
        assert!(
            screens.contains("self.finish_bar_focus(") && screens.contains("self.finish_bar_clock("),
            "and close the frame with the same strip rules"
        );
        let input = include_str!("input.rs");
        let handler = input.find("fn handle_keys_on(").unwrap();
        let handler = &input[handler..];
        for rule in [
            "playback_is_asking()",
            "tilebar::first_arrow_target(",
            "activate_bar_action(BarPress::on(surface), action)",
            "keys_off_the_grid(surface, &keys)",
            "self.back(surface)",
        ] {
            assert!(handler.contains(rule), "{rule} belongs to the shared pipeline");
        }
        let playback = include_str!("playback.rs");
        assert!(
            playback.contains("self.queue_focus(self.bar_surface(), FocusOp::SurrenderBarSeat)"),
            "the wait's seat is released in the surface that drew it"
        );
        assert!(
            playback.contains("self.set_restore_focus(keep_ring.then(tilebar::seat), self.bar_surface())"),
            "a strip's ring is restored where the strip was painted"
        );
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        assert!(
            app.contains("fn apply_focus_ops(") && app.contains("fn finish_bar_clock("),
            "focus answers and the strip's clock are surface-aware"
        );
    }
    /// A secondary window owns one page, not the channel list. Layout digits
    /// still change its grid, and a magnified page key steps only the cameras
    /// that page shows. A key that is spent doing nothing no longer takes the
    /// strip down with it.
    #[test]
    fn a_windows_page_and_layout_keys_mean_what_the_viewer_asked() {
        let paging = include_str!("paging.rs");
        let at = paging.find("fn step_zoom_kind(").unwrap();
        let body = &paging[at..at + paging[at..].find("\n    }\n").unwrap()];
        assert!(
            body.contains("info.end") && body.contains("info.start"),
            "a window's magnified step stops at the edges of its own page"
        );
        assert!(
            !body.contains("zoom_step"),
            "and must not move the page with the channel"
        );
        let at = paging.find("pub(super) fn advance(").unwrap();
        let body = &paging[at..at + paging[at..].find("\n    }\n").unwrap()];
        assert!(
            body.contains("self.window_view.map(SurfaceKind::Window)"),
            "a magnified drag on a window is answered on that window's surface"
        );
        assert!(
            body.contains("self.step_zoom_kind(kind, forward)"),
            "so the pointer steps channels under the same bound as the keys"
        );
        let input = include_str!("input.rs");
        assert!(input.contains("fn keys_of_the_layout("));
        assert!(
            input.contains("self.keys_of_the_layout(&keys)"),
            "the layout digits are one command on both surfaces"
        );
        let at = input.find("fn keys_of_the_page(").unwrap();
        let body = &input[at..(at + 1200).min(input.len())];
        assert!(
            body.contains("step_zoom_on(surface"),
            "a magnified window's page keys step its channels"
        );
        let at = input.find("fn keys_of_the_application(").unwrap();
        let body = &input[at..(at + 3800).min(input.len())];
        assert!(
            body.contains("surface.is_wall() || self.scheduler.is_zoomed()"),
            "the strip goes down only when a page key was answered"
        );
        assert!(
            body.contains("self.fullscreen_toggle_window = surface.window_id();"),
            "F11 on a window leaves the request for the window's own key handler"
        );
        let wall = include_str!("wall.rs");
        let wall = &wall[..wall.find("#[cfg(test)]").unwrap_or(wall.len())];
        let gate = wall.find("if self.window_view.is_some() && !self.scheduler.is_zoomed()").unwrap();
        let gate = &wall[gate..gate + wall[gate..].find("\n        }\n").unwrap()];
        assert!(
            gate.contains("actions.drag_delta = 0.0")
                && gate.contains("actions.drag_started = false")
                && gate.contains("actions.drag_stopped = false")
                && gate.contains("self.slide.drag = 0.0"),
            "a window's grid drag is cleared whole, so no half-gesture reaches the slide"
        );
        let at = wall.find("if actions.drag_delta != 0.0").unwrap();
        let body = &wall[at..at + wall[at..].find("\n        }\n").unwrap()];
        assert!(
            body.contains("let next = (self.slide.drag + actions.drag_delta)"),
            "the limit is judged by where the accumulated drag ends up"
        );
        assert!(
            body.contains("if self.can_advance_on(kind, true) { next } else { 0.0 }")
                && body.contains("if self.can_advance_on(kind, false) { next } else { 0.0 }"),
            "each direction is held at rest when there is no page to reveal"
        );
    }

    /// News and a switch of the strip belong to the surface that caused them.
    #[test]
    fn news_and_media_switches_follow_the_surface() {
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        assert!(
            app.contains("target: SurfaceKind") && app.contains("BarPress::for_kind"),
            "a toast has an owner and a media key has one strip entrance"
        );
        let chrome = include_str!("chrome.rs");
        assert!(chrome.contains("fn toast_surface"));
        let wall = include_str!("wall.rs");
        assert!(
            wall.contains("fn activate_bar_action(")
                && wall.contains("fn ring_follows_the_switch("),
            "a pointer, a key and a media command keep the ring the same way"
        );
        let screens = include_str!("screens.rs");
        assert!(
            screens.contains("draw_toast(child, SurfaceKind::Window(window.id))"),
            "a window paints the news made in that window"
        );
    }

    /// The ring is placed by the surface drawing the strip and read from the
    /// focus that surface ended on. Both frames run the same focus recovery.
    #[test]
    fn the_ring_and_the_focus_recovery_belong_to_one_surface() {
        let screens = include_str!("screens.rs");
        assert!(
            screens.contains("if self.zoom_owner == Some(window.id) {")
                && screens.contains("place_the_anchored_ring(child)"),
            "another window must not clear the owner's anchor"
        );
        assert!(
            screens.contains("window.focus_names.clear()")
                && screens.contains("self.nav.recover_focus(")
                && screens.contains("self.focus_at_end = at_end"),
            "a window clears, recovers and snapshots its own focus"
        );
        // The greyed-control hand-off inside `finish_bar_focus` asks which row
        // the strip is showing, and `tile_bar_entries` answers from the
        // scheduler's zoom. It has to be asked while the window's zoom is lent
        // to the app, or a recording's row is read as the live row and a ring
        // walking it is put back on a control that is not on screen.
        let close = screens.find("self.finish_bar_focus(").unwrap();
        let give_back = screens.rfind("self.return_view(&mut window, borrowed);").unwrap();
        assert!(
            close < give_back,
            "a window closes its frame before giving its zoom back"
        );
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        assert!(
            app.contains("fn bar_focus(") && app.contains("focus_at_end_on("),
            "a switch reads the focus of the surface owning the strip"
        );
        let nav = include_str!("../nav.rs");
        assert!(
            nav.contains("pub fn recover_focus("),
            "focus recovery is one query, not a wall-only block"
        );
    }

    /// The next-frame answers a surface leaves for itself are keyed by that
    /// surface. A global slot would let the wall's frame spend a window's
    /// request, and request focus in a context that never drew the widget.
    #[test]
    fn next_frame_answers_are_addressed_to_their_surface() {
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        assert!(app.contains("reveal_next: HashMap<Option<u64>, Id>"));
        assert!(app.contains("strip_claims: HashSet<Option<u64>>"));
        assert!(app.contains("focus_ops: HashMap<Option<u64>, Vec<FocusOp>>"));
        let screens = include_str!("screens.rs");
        let screens = &screens[..screens.find("#[cfg(test)]").unwrap_or(screens.len())];
        assert!(
            screens.contains("self.reveal_next.remove(&Some(window.id))"),
            "a window arms its own reveal on its own navigation layer"
        );
        let input = include_str!("input.rs");
        let input = &input[..input.find("#[cfg(test)]").unwrap_or(input.len())];
        assert!(
            input.contains("self.strip_claims.remove(&surface.kind.window_id())"),
            "a strip claim is answered on the surface that asked for it"
        );
    }

    /// The one press entrance is used by a key, a pointer and a media command.
    /// The media path only differs in where it reads the focus, not in how the
    /// ring is kept.
    #[test]
    fn every_bar_press_goes_through_one_entrance() {
        let wall = include_str!("wall.rs");
        let wall = &wall[..wall.find("#[cfg(test)]").unwrap_or(wall.len())];
        assert_eq!(wall.matches("fn activate_bar_action(").count(), 1);
        assert!(
            !wall.contains("activate_bar_action_from_media"),
            "the media key has no second entrance"
        );
        assert!(wall.contains("fn ring_follows_the_call(") && wall.contains("fn ring_follows_the_switch("));
        assert!(
            !wall.contains("ring_follows_the_call_on")
                && !wall.contains("ring_follows_the_switch_on"),
            "no duplicated ring helper remains"
        );
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        assert!(app.contains("let press = BarPress::for_kind(ctx, surface,"));
        let input = include_str!("input.rs");
        let input = &input[..input.find("#[cfg(test)]").unwrap_or(input.len())];
        assert!(input.contains("BarPress::on(surface)"));
    }

    /// One list of panels, one table of keys, one bar row registration.
    #[test]
    fn the_guards_and_scopes_have_one_source_each() {
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        assert!(app.contains("enum PanelKind"));
        for set in ["SCREEN_PANELS", "WALL_ONLY_PANELS", "DIALOG_PANELS", "LAYOUT_PANELS"] {
            assert!(app.contains(set), "{set} derives from the one list");
        }
        let wall = include_str!("wall.rs");
        let wall = &wall[..wall.find("#[cfg(test)]").unwrap_or(wall.len())];
        assert!(wall.contains("self.any_panel_is(Self::SCREEN_PANELS)"));
        let input = include_str!("input.rs");
        let input = &input[..input.find("#[cfg(test)]").unwrap_or(input.len())];
        assert!(input.contains("pub(super) const ANSWERED_KEYS"));
        assert!(!input.contains("ANSWERED_KEYS.contains(key)")); // parser reads individual keys
        let screens = include_str!("screens.rs");
        let screens = &screens[..screens.find("#[cfg(test)]").unwrap_or(screens.len())];
        assert!(screens.contains("ANSWERED_KEYS.contains(key)"));
        let nav = include_str!("../nav.rs");
        let nav = &nav[..nav.find("#[cfg(test)]").unwrap_or(nav.len())];
        assert!(nav.contains("pub fn register_row("));
        assert_eq!(nav.matches("items.sort_by(").count(), 1, "the shared row registration is the only sort");
    }

    /// Giving up the magnification must clear a window's claim too, or a
    /// wall-side Back leaves a decoder running on a picture nobody sees.
    #[test]
    fn zoom_out_gives_up_a_window_owned_picture() {
        let paging = include_str!("paging.rs");
        let paging = &paging[..paging.find("#[cfg(test)]").unwrap_or(paging.len())];
        let at = paging.find("pub(super) fn zoom_out(").unwrap();
        let body = &paging[at..paging[at..].find("\n    ///").map(|end| at + end).unwrap_or(paging.len())];
        assert!(body.contains("let was_zoomed = self.any_zoomed()"));
        assert!(body.contains("self.take_zoom_from(None)"));
        assert!(
            !body.contains("if self.scheduler.zoom_out()"),
            "the scheduler alone cannot see a window's magnification"
        );
        let dropped = body.find("self.scheduler.zoom_out()").unwrap();
        let audio = body.find("self.apply_audio()").unwrap();
        assert!(
            dropped < audio,
            "the scheduler must give up the zoom before audio is reconciled, \
             or the speaker and microphone stay open on the grid"
        );
        // A camera removal goes through sync instead of zoom_out: normalize
        // drops a now-out-of-range zoom, and that path must reconcile audio too.
        let persist = include_str!("persist.rs");
        let at = persist.find("pub(super) fn sync(").unwrap();
        let body = &persist[at..persist[at..].find("\n    ///").map(|e| at + e).unwrap_or(persist.len())];
        assert!(
            body.contains("zoom_was.is_some() && self.effective_zoom().is_none()")
                && body.contains("self.apply_audio()"),
            "a zoom dropped by normalize must reconcile audio as zoom_out does"
        );
        let at = paging.find("pub(super) fn zoom_to(").unwrap();
        // The gate was added at the head of this function and pushed the
        // playback hand-off past the old 1200-byte window. Bound the assertion
        // by the next function instead, so adding a comment can never move the
        // line it is checking out of view.
        let body = &paging[at..paging[at..].find("\n    pub(super) fn set_fullscreen")
            .map(|e| at + e).unwrap_or(paging.len())];
        assert!(
            body.contains("self.leave_playback()"),
            "switching channels on one surface still ends its recording"
        );
        let editor = include_str!("layout_editor.rs");
        let editor = &editor[..editor.find("#[cfg(test)]").unwrap_or(editor.len())];
        assert!(
            !editor.contains("app.restore_focus ="),
            "every focus promise names the surface that drew it"
        );
    }

    /// The owner of a modal lives on the modal. There is no second target
    /// beside it, so a window-opened camera form and the wall-opened one take
    /// the same paint, hand-off and focus-return paths.
    /// The three modals that can be opened from either surface are no longer
    /// wall-only keys, but they still hide the picture wherever they are.
    /// Losing that second list once made the wall answer keys behind an open
    /// picker and left Android's picture layer covering half of it.
    #[test]
    fn the_owned_modals_are_hidden_but_not_wall_only() {
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        let at = app.find("const SCREEN_PANELS:").unwrap();
        let screen = &app[at..(at + 500).min(app.len())];
        for name in ["LayoutPicker", "LayoutEditor", "CameraEdit", "RemoveConfirm"] {
            assert!(screen.contains(&format!("PanelKind::{name}")), "{name} hides the picture");
        }
        let at = app.find("const WALL_ONLY_PANELS:").unwrap();
        let end = at + app[at..].find("];").unwrap();
        let wall_only = &app[at..end];
        for name in ["LayoutPicker", "LayoutEditor", "CameraEdit", "RemoveConfirm"] {
            let owned = format!("PanelKind::{name}");
            assert!(
                !wall_only.split("//").any(|line| line.contains(&owned)),
                "{name} is no longer wall-only"
            );
        }
        // A focus hand-back inside the editor names the surface that drew the
        // control. Hard-coding the wall used to send a window's ring to an id
        // its context never saw, which read as the keys doing nothing.
        let editor = include_str!("layout_editor.rs");
        let editor = &editor[..editor.find("#[cfg(test)]").unwrap_or(editor.len())];
        assert!(
            editor.contains("let owner = self.layout_editor.owner();"),
            "the editor's focus answers come from its owner"
        );
        assert!(
            !editor.contains("set_restore_focus(restore_focus, SurfaceKind::Wall)"),
            "no focus hand-back is pinned to the wall"
        );
        assert_eq!(
            app.matches("layout_editor.hand_off(").count(),
            0,
            "only the owner-aware entrance may take the editor's opening"
        );
    }

    /// A dialog's Back is answered by the one pipeline on both surfaces. The
    /// window reaches it inside its borrow, where `typing` sees the field this
    /// viewport just drew - a Backspace in a name stays a Backspace.
    #[test]
    fn a_dialogs_back_is_answered_by_the_one_pipeline() {
        let screens = include_str!("screens.rs");
        let screens = &screens[..screens.find("#[cfg(test)]").unwrap_or(screens.len())];
        assert!(
            screens.contains("self.window_keys(child, &mut window);"),
            "a window's keys, Back included, go through the shared pipeline"
        );
        assert!(
            !screens.contains("self.back_out_of_modal(surface);"),
            "Back is not answered a second time as the dialog is drawn"
        );
        let input = include_str!("input.rs");
        let input = &input[..input.find("#[cfg(test)]").unwrap_or(input.len())];
        assert!(
            input.contains("pub(super) fn back_out_of_modal("),
            "one Back answer serves both surfaces"
        );
        assert!(input.contains("self.typing(ctx)"), "the answer still checks for a field");
        // The dialog's Back is asked before the field gets to spend Backspace
        // as a caret key, so a name cannot swallow the way out.
        let pipeline = input.find("pub(super) fn handle_keys_on(").unwrap();
        let back = input[pipeline..].find("if self.back_out_of_modal(surface)").unwrap() + pipeline;
        let field = input[pipeline..].find("if typing && self.keys_of_the_field(").unwrap() + pipeline;
        assert!(back < field, "the dialog answers Back before the field sees it");
    }

    /// A ring is a keyboard thing. A strip opened by a pointer or a touch
    /// leaves egui's focus on its seat, which is a landing place, not a ring.
    /// Both row changes must ask `index_of`, the same question the single-window
    /// viewer's `bar_has_focus` asked; counting the seat made a recording
    /// opened by hand come back with a ring nobody aimed.
    #[test]
    fn a_strips_seat_is_not_a_keyboard_ring() {
        let wall = include_str!("wall.rs");
        let wall = &wall[..wall.find("#[cfg(test)]").unwrap_or(wall.len())];
        for name in ["ring_follows_the_call", "ring_follows_the_switch"] {
            let at = wall.find(&format!("fn {name}(")).unwrap();
            let body = &wall[at..(at + 1300).min(wall.len())];
            assert!(
                body.contains("press.focused.and_then(tilebar::index_of)"),
                "{name} counts only a ring on a control"
            );
            assert!(
                !body.contains("is_some_and(tilebar::owns)"),
                "{name} must not count the seat"
            );
        }
        // The pointer branch's call hand-off asks the same question: a focus
        // on the timeline or a panel is not a ring, and a call that already
        // moved the ring is not overwritten with the first control.
        let at = wall.find("let driven = ui").unwrap();
        let driven = &wall[at..(at + 900).min(wall.len())];
        assert!(
            driven.contains("and_then(tilebar::index_of)"),
            "a pointer press only counts a ring on a control"
        );
        assert!(
            driven.contains("if self.talking != talking && !ring_moved"),
            "a ring already moved onto the new control is left there"
        );
        // The hand-off's answer has to travel all the way out: a moved ring
        // suppresses the pointer branch's fallback. A `return true` that
        // silently became false would put the ring back on the first control.
        let at = wall.find("pub(super) fn ring_follows_the_call(").unwrap();
        let call = &wall[at..(at + 1900).min(wall.len())];
        assert!(
            call.contains("self.deliver_focus(press, tilebar::control(index));")
                && call.contains("return true;"),
            "a call that moved the ring reports it"
        );
        let at = wall.find("pub(super) fn activate_bar_action(").unwrap();
        let act = &wall[at..(at + 400).min(wall.len())];
        assert!(
            act.contains("let ring_moved = self.ring_follows_the_call(press, action);")
                && act.contains("ring_moved"),
            "the shared entrance passes that answer back"
        );

        // The seat still has its own jobs: keeping the strip's arrows and
        // putting the ring back on an anchor. Those keep `owns`.
        let input = include_str!("input.rs");
        let input = &input[..input.find("#[cfg(test)]").unwrap_or(input.len())];
        assert!(input.contains("is_some_and(tilebar::owns)"));
        let playback = include_str!("playback.rs");
        assert!(playback.contains("self.bar_focus().and_then(tilebar::index_of).is_some()"));
    }

    #[test]
    fn a_modal_carries_the_surface_that_owns_it() {
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        assert!(app.contains("target: Option<u64>,"));
        assert!(!app.contains("layout_picker_target"), "no second owner field");
        assert!(app.contains("fn open_on(&mut self, payload: T, owner: Option<u64>)"));
        assert!(app.contains("fn reopen(&mut self, payload: T)"));
        assert!(app.contains("fn anchor_on(&self, kind: SurfaceKind) -> Option<Option<Id>>"));
        let anchor = app.find("fn panel_anchor_on(").unwrap();
        let anchor = &app[anchor..anchor + app[anchor..].find("\n    }\n").unwrap()];
        assert!(
            !anchor.contains(".owner() == SurfaceKind::Wall"),
            "no modal's anchor re-decides its owner at the call site"
        );
        assert!(
            anchor.contains("self.layout_editor.anchor_on(kind)"),
            "the editor's anchor belongs to whichever surface opened it"
        );
        let at = app.find("fn modal_lifecycle<T>(").unwrap();
        let body = &app[at..(at + 1600).min(app.len())];
        assert!(body.contains("let owner = slot(self).owner();"));
        assert!(
            body.find("let owner = slot(self).owner();")
                < body.find("slot(self).close_restoring()"),
            "the owner is read before closing forgets it"
        );
        assert!(body.contains("slot(self).reopen(payload)"));
        let input = include_str!("input.rs");
        let input = &input[..input.find("#[cfg(test)]").unwrap_or(input.len())];
        // All three dialogs that either surface can open share the one
        // owner-aware Back answer. Each must read the owner before closing
        // forgets it.
        let back = input.find("pub(super) fn back_out_of_modal(").unwrap();
        let back = &input[back..(back + 4500).min(input.len())];
        for name in ["remove_confirm", "camera_edit"] {
            let at = back.find(&format!("}} else if self.{name}.is_open_on(kind) {{")).unwrap();
            let owner = back[at..].find("let owner = self.").unwrap() + at;
            let close = back[owner..].find("close_restoring()").unwrap() + owner;
            let body = &back[close..(close + 160).min(back.len())];
            assert!(
                body.contains("self.set_restore_focus(restore_focus, owner)"),
                "{name} gives its focus back in its own surface"
            );
        }
        // The picker's Back used to live in the wall's own `back()` chain,
        // which a window showing a modal never reached. It is one of the
        // owner-aware answers in `back_out_of_modal` now.
        let at = back.find("} else if self.layout_picker.is_open_on(kind) {").unwrap();
        let body = &back[at..(at + 700).min(back.len())];
        assert!(
            body.contains("let owner = self.layout_picker.owner();")
                && body.contains("self.set_restore_focus(restore_focus, owner)"),
            "the picker gives its focus back in its own surface"
        );
    }

    /// One painter and one hand-off for the camera windows, filtered by the
    /// owner each carries. Both surfaces call the same two entrances.
    /// A dialog on either surface runs the one key pipeline: its controls are
    /// in that surface's navigation layer, and standing the pipeline down left
    /// a remote with a ring it could not move. A dialog owned by the other
    /// surface is still turned away at the pipeline's own entrance.
    #[test]
    fn a_dialog_runs_the_same_key_pipeline_on_both_surfaces() {
        let screens = include_str!("screens.rs");
        let screens = &screens[..screens.find("#[cfg(test)]").unwrap_or(screens.len())];
        assert!(
            screens.contains("self.window_keys(child, &mut window);"),
            "a window always hands its keys to the shared pipeline"
        );
        assert!(
            !screens.contains("modal_owns_keys"),
            "there is no second gate for a window's own dialog"
        );
        assert!(
            !screens.contains("self.back_out_of_modal(surface);"),
            "Back is answered once, inside the pipeline, not again as it draws"
        );
        let input = include_str!("input.rs");
        let input = &input[..input.find("#[cfg(test)]").unwrap_or(input.len())];
        assert!(
            input.contains("self.foreign_modal_is_up(surface.kind)"),
            "a modal owned elsewhere still early-returns inside the pipeline"
        );
        // The picker's Back is one owner-aware answer for both surfaces now.
        let back = input.find("fn back_out_of_modal(").unwrap();
        let back = &input[back..(back + 3600).min(input.len())];
        assert!(
            back.contains("self.layout_picker.is_open() && mine(self.layout_picker.owner())"),
            "the picker closes from either surface through the same gate"
        );
        assert!(
            back.contains("self.layout_picker.close_restoring()"),
            "and puts the ring back on the surface that opened it"
        );
    }

    #[test]
    fn the_camera_windows_are_painted_and_handed_off_by_the_same_entrance() {
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        assert_eq!(app.matches("fn draw_camera_modals_for(").count(), 1);
        assert_eq!(app.matches("fn hand_off_modals(").count(), 1);
        assert!(app.contains("if self.camera_edit.is_open_on(kind)"));
        assert!(app.contains("if self.remove_confirm.is_open_on(kind)"));
        assert!(
            app.contains("self.draw_camera_modals_for(ctx, SurfaceKind::Wall)"),
            "the wall paints through the same entrance"
        );
        assert!(
            app.contains("self.hand_off_modals(ctx, SurfaceKind::Wall)"),
            "the wall hands off through the same entrance"
        );
        let screens = include_str!("screens.rs");
        let screens = &screens[..screens.find("#[cfg(test)]").unwrap_or(screens.len())];
        assert!(
            screens.contains("self.draw_camera_modals_for(ui.ctx(), SurfaceKind::Window(window.id))"),
            "a window paints through the same entrance"
        );
        assert!(
            screens.contains("self.hand_off_modals(child, SurfaceKind::Window(window.id))"),
            "a window hands off through the same entrance"
        );
        assert!(
            screens.contains("self.camera_edit.close()") && screens.contains("self.remove_confirm.close()"),
            "a closed window forgets the forms it owned"
        );
    }

    /// The camera menu is offered on either surface; only a recording takes it
    /// away. Opening a form records the drawing surface as its owner.
    #[test]
    fn a_window_can_open_the_camera_menu_and_own_its_form() {
        let wall = include_str!("wall.rs");
        let wall = &wall[..wall.find("#[cfg(test)]").unwrap_or(wall.len())];
        assert!(wall.contains("if interactive && !playing_back {"));
        assert!(
            !wall.contains("!playing_back && self.window_view.is_none()"),
            "the menu is no longer wall-only"
        );
        assert_eq!(wall.matches("let owner = self.window_view;").count(), 2);
        assert!(
            wall.contains("self.camera_edit.open_on(CameraEdit { slot, draft }, owner)")
                && wall.contains("self.remove_confirm.open_on("),
            "a form opened from a tile belongs to that tile's surface"
        );
        let input = include_str!("input.rs");
        let input = &input[..input.find("#[cfg(test)]").unwrap_or(input.len())];
        let at = input.find("pub(super) fn handle_keys_on(").unwrap();
        // The PIN prompt's key door was added at the head of this function.
        // Bound by the next function rather than a byte count, so the remote
        // guard stays checked however long the door above it grows.
        let body = &input[at..input[at..].find("\n    pub(super) fn ")
            .map(|e| at + e).unwrap_or(input.len())];
        assert!(
            body.contains("self.foreign_modal_is_up(surface.kind)"),
            "a window with its own form still answers its own keys"
        );
    }

    #[test]
    fn global_questions_resolve_the_borrowed_zoom_not_the_walls() {
        // Global state - a recording being awaited, which channel is audible,
        // talk probes, decoder parking, media zoom keys - is asked on the wall's
        // frame. While a window holds the zoom the scheduler there holds the
        // wall's (none), so each of these must ask `effective_zoom`, which
        // resolves through the owner. And inside a borrow the window is taken
        // out of `windows`, so the borrowed scheduler value is the answer.
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        let from = app.find("fn effective_zoom(").unwrap();
        let helper = &app[from..from + 700];
        assert!(
            helper.contains("self.window_view.is_some()")
                && helper.contains("return self.scheduler.zoom()"),
            "a borrowed window's zoom is already in the scheduler"
        );
        assert!(
            helper.contains("find(|w| w.id == id)"),
            "on the wall's frame the owner's window holds it"
        );
        // Every global question named here goes through the resolver.
        let playback = include_str!("playback.rs");
        let streams = include_str!("streams.rs");
        let persist = include_str!("persist.rs");
        let paging = include_str!("paging.rs");
        for (name, src) in [
            ("playback.rs", playback),
            ("streams.rs", streams),
            ("persist.rs", persist),
            ("paging.rs", paging),
        ] {
            assert!(
                src.contains("effective_zoom()") || src.contains("any_zoomed()"),
                "{name} must resolve the zoom across surfaces"
            );
        }
        // The strip's ring focus is placed by whichever viewport draws it.
        let body = include_str!("mod.rs");
        let body = &body[..body.find("#[cfg(test)]").unwrap_or(body.len())];
        assert!(body.contains("if self.wall_draws_tile_bar() {\n            self.place_the_anchored_ring(ctx);"));
        let windows = include_str!("screens.rs");
        assert!(windows.contains("self.place_the_anchored_ring(child);"));
    }

    #[test]
    fn every_viewport_restores_the_cursor_after_a_cross_window_swap() {
        // The system cursor is global, while egui caches `cursor_icon` in each
        // viewport and egui-winit early-outs when a new value equals the one
        // it last applied. A window that sat through a swap elsewhere must still
        // be told "default", or the hand left by the source viewport stays on
        // the desktop. Both frame entry points have to answer from the shared
        // drag state, not just the one that started the gesture.
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        let at = app.find("pub(super) fn swap_cursor").unwrap();
        let body = &app[at..(at + 500).min(app.len())];
        assert!(body.contains("swap_drag.as_ref().is_some_and(|drag| drag.active)"));
        assert!(body.contains("CursorIcon::Grabbing") && body.contains("CursorIcon::Default"));
        assert!(app.contains("    pub fn frame(&mut self, ctx: &egui::Context) {\n        self.zoom_live = crate::zoom_or_one(ctx.zoom_factor());\n        self.swap_cursor(ctx);"));
        let windows = include_str!("screens.rs");
        assert!(windows.contains("ctx.show_viewport_immediate(viewport, builder, |child, _class| {"));
        let at = windows.find("ctx.show_viewport_immediate").unwrap();
        let body = &windows[at..(at + 700).min(windows.len())];
        assert!(body.contains("self.swap_cursor(child);"));
    }

    #[test]
    fn every_way_out_of_a_swap_restores_the_cursor_and_clears_the_drag() {
        // Escape, the pointer leaving the desktop, zoom taking over and a
        // window closing are all ways a swap ends without a release over its
        // target. They must all go through the same teardown: clearing the
        // state alone leaves the hand on a viewport that may never repaint,
        // and leaves a stale drag that blocks the next gesture.
        let input = include_str!("input.rs");
        let input = &input[..input.find("#[cfg(test)]").unwrap_or(input.len())];
        let at = input.find("pub(super) fn cancel_swap_drag").unwrap();
        let body = &input[at..(at + input[at..].find("/// Reads the pointer during a press").unwrap())];
        assert!(body.contains("swap_drag.take()"));
        assert!(body.contains("CursorIcon::Default") && body.contains("request_repaint"));
        assert!(
            body.contains("if !self.blackout_on"),
            "a blanked screen keeps its pointer hidden when a drag is cancelled"
        );
        // The Escape branch and the two early-outs in the drag tracker call
        // the shared teardown, not a bare assignment.
        assert!(input.matches("self.cancel_swap_drag(ctx);").count() >= 3);
        assert!(!input.contains("            self.swap_drag = None;\n            return;"));
        // A release ends the gesture on whichever viewport receives it, active
        // or not; otherwise a press released over another window is stranded.
        let at = input.find("let take = released").unwrap();
        let body = &input[at..(at + 120).min(input.len())];
        assert!(body.contains("released && self.swap_drag.is_some()"));
        // Only the primary button ends it.
        assert!(input.contains("input.pointer.button_released(egui::PointerButton::Primary)"));
        // Touch lift emits Released and PointerGone in one frame. The vanishing
        // check has to come after the take, or a touch swap is cancelled before
        // it can land; a pinch or a system-cancelled touch must bail out first.
        let take = input.find("let take = released").unwrap();
        let gone = input.find("if gone && native.is_none()").unwrap();
        assert!(gone > take, "PointerGone must be read after the release takes the drag");
        let multi = input.find("if (multi || cancelled)").unwrap();
        assert!(multi < take, "a pinch must be discarded before a release lands");
        // A panel over the wall owns the press. The tap is recorded before
        // anything is drawn, so the tracker itself has to refuse to start a
        // drag while settings, a picker, the strip or a dialog is up.
        let tracker = input.find("pub(super) fn track_swap_drag").unwrap();
        let covered_end = tracker + input[tracker..].find("/// Which viewport a desktop point").unwrap();
        let head = &input[tracker..covered_end];
        assert!(head.contains("self.show_settings"), "settings must block a swap");
        assert!(head.contains("self.layout_picker.is_open()"));
        assert!(head.contains("self.modal_is_up()"));
        assert!(head.contains("if self.blackout_on || self.any_zoomed() || wall_covered"));
        // No desktop-only gate on the gesture itself; Android swaps inside one
        // window through the same local hit path as a Wayland mouse.
        let tracker = input.find("pub(super) fn track_swap_drag").unwrap();
        let tracker_end = input.find("/// Which viewport a desktop point").unwrap();
        assert!(
            !input[tracker..tracker_end].contains("cfg!(target_os = \"android\")"),
            "the gesture entry must not be gated off on a phone"
        );
        // Only the stillness tolerance is platform-specific, and it lives in
        // the activation gate - not in the entry that takes the press.
        let settle = input.find("pub(super) fn settle_swap_drag").unwrap();
        assert!(
            input[settle..].contains("const STILL_POINTS: f32 = 16.0"),
            "a finger's contact drift needs a wider tolerance than a mouse"
        );
        // The hint travels with the thumbnail, not with the status bar: a bar
        // hint made a full-screen swap hold the whole chrome up, which lifted
        // the focus ring with it. Both the phone and the desktop wording must
        // still be painted, and the bars must not paint either any more.
        let wall = include_str!("wall.rs");
        let wall = &wall[..wall.find("#[cfg(test)]").unwrap_or(wall.len())];
        let at = wall.find("fn paint_swap_thumbnail").unwrap();
        let body = &wall[at..(at + 4200).min(wall.len())];
        assert!(
            body.contains("swap-drag-hint") && body.contains("swap-drag-hint-touch"),
            "the thumbnail carries both wordings"
        );
        let bars = include_str!("bars.rs");
        let bars = &bars[..bars.find("#[cfg(test)]").unwrap_or(bars.len())];
        assert!(!bars.contains("paint_swap_hint"), "no hint left in the bars");
    }

    #[test]
    fn a_phone_can_give_each_page_its_own_landscape_grid() {
        // Per-page grids need pages, not windows, so the phone keeps the
        // switch and the setting. Only the window checkbox is desktop-only,
        // and the upright wall keeps reading its one portrait grid.
        let settings = include_str!("settings.rs");
        let settings = &settings[..settings.find("#[cfg(test)]").unwrap_or(settings.len())];
        let per_page = settings.find("let mut per_page = self.config.per_page_layouts").unwrap();
        let multi = settings.find("let mut multi_window = self.config.multi_window").unwrap();
        let gate = settings[..multi].rfind("#[cfg(not(target_os = \"android\"))]").unwrap();
        assert!(per_page < gate, "the per-page switch must be drawn on Android too");
        let config = include_str!("../../../monitor_core/src/config.rs");
        let config = &config[..config.rfind("#[cfg(test)]").unwrap_or(config.len())];
        let at = config.find("pub fn per_page_layouts(&self, portrait: bool)").unwrap();
        assert!(config[at..(at + 160).min(config.len())].contains("&& !portrait"));
        let at = config.find("no switch to ask for one, so a").unwrap();
        let body = &config[at..(at + 700).min(config.len())];
        assert!(body.contains("self.multi_window = false"));
        assert!(!body.contains("self.per_page_layouts = false"));
    }

    #[test]
    fn a_restored_full_screen_window_gives_the_wall_back_its_foreground() {
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        let at = app.find("if let Some(since) = self.wall_to_front").unwrap();
        let body = &app[at..(at + 700).min(app.len())];
        assert!(
            body.contains("Duration::from_millis(250)")
                && body.contains("ViewportCommand::Focus"),
            "the wall asks once, after the resize has landed"
        );
        let windows = include_str!("screens.rs");
        let windows = &windows[..windows.find("#[cfg(test)]").unwrap_or(windows.len())];
        let at = windows.find("child.send_viewport_cmd(egui::ViewportCommand::Fullscreen(true))").unwrap();
        let body = &windows[at..(at + 900).min(windows.len())];
        assert!(
            body.contains("if window.arrives_inactive")
                && body.contains("self.wall_to_front = Some(Instant::now())"),
            "only a startup window's own full screen request starts the wait"
        );
    }

    #[test]
    fn a_remembered_geometry_is_restored_with_the_live_zoom() {
        // A secondary window's geometry is kept in desktop points, but a
        // viewport builder is read in egui points: egui-winit multiplies its
        // position and size by the live interface scale when it creates the
        // window. That conversion is only right if the saved zoom is already
        // the live one when the first viewport is created. Setting it inside
        // `sync_zoom` on the first frame is too late - egui applies a zoom
        // change at the start of the *next* pass - so the window would be born
        // at the wrong scale, and every start would drift again.
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        let ctor = app.find("pub fn new(").unwrap();
        let frame = app.find("fn frame(").unwrap();
        assert!(ctor < frame, "the constructor runs before the first frame");
        let head = &app[ctor..frame];
        assert!(
            head.contains("egui_ctx.set_zoom_factor(config.ui_zoom)"),
            "the saved zoom must reach egui before any viewport is drawn"
        );
        // The restore side hands the point straight back. Adding a zoom
        // factor here would apply the saved zoom a second time and undo the
        // symmetry that the constructor now guarantees.
        let screens = include_str!("screens.rs");
        let screens = &screens[..screens.find("#[cfg(test)]").unwrap_or(screens.len())];
        let at = screens.find("fn window_builder(").unwrap();
        let builder = &screens[at..(at + 3200).min(screens.len())];
        assert!(
            builder.contains("with_position(geometry.min)")
                && builder.contains("with_inner_size(geometry.size().max(MIN_SIZE / zoom))"),
            "a remembered geometry is in egui points; fixed sizes convert from desktop points"
        );
        assert!(
            builder.contains("with_min_inner_size(MIN_SIZE / zoom)")
                && builder.contains("with_inner_size(DEFAULT_SIZE / zoom)"),
            "the fixed desktop sizes are handed to egui-winit in egui points"
        );
    }

    #[test]
    fn a_group_switch_keeps_windows_on_pages_the_new_group_has() {
        // Switching to a group with fewer pages clamps the page a window is
        // drawn on, but it must clamp the page it *wants* as well: pruning
        // reads the wanted one, and would otherwise close the window and cut
        // every group's saved row down to the short group's page count.
        let screens = include_str!("screens.rs");
        let body = &screens[..screens.find("#[cfg(test)]").unwrap_or(screens.len())];
        let at = body.find("pub(super) fn restore_window_pages").unwrap();
        let restore = &body[at..(at + 1200).min(body.len())];
        assert!(
            restore.contains("wanted_page = page.min(total.saturating_sub(1))"),
            "a window entering a short group wants a page that group has"
        );
        let at = body.find("pub(super) fn prune_windows").unwrap();
        let prune = &body[at..(at + 700).min(body.len())];
        assert!(
            prune.contains("wanted_page < pages"),
            "pruning still closes windows whose page really is gone"
        );
    }

    #[test]
    fn a_context_menu_waits_for_the_pin_before_it_can_open() {
        let source = include_str!("mod.rs");
        let at = source.find("fn replay_granted(").unwrap();
        let rest = &source[at..];
        let end = rest.find("\n    fn ").unwrap_or(rest.len());
        let body = &rest[..end];
        assert!(
            body.contains("PendingIntent::ContextMenu =>"),
            "the passing PIN must reach the remembered menu"
        );
        assert!(
            body.contains("Some((owner, camera, at, true))"),
            "only the replay marks the menu ready; the refused press stores it false"
        );
        let wall = include_str!("wall.rs");
        let view = wall.find("fn paint_view(").unwrap();
        let popup = wall[view..].find("egui::Popup::context_menu(&response)").unwrap() + view;
        let head = &wall[view..popup];
        assert!(
            head.contains("ready && owner == self.window_view"),
            "painting must ignore a press that has not passed the gate yet"
        );
    }

    #[test]
    fn a_replay_puts_a_window_action_back_on_its_window() {
        let source = include_str!("mod.rs");
        let at = source.find("fn replay_granted(").unwrap();
        let rest = &source[at..];
        let end = rest.find("\n    fn ").unwrap_or(rest.len());
        let body = &rest[..end];
        assert!(
            body.contains("self.replay_owner = Some(owner)"),
            "the intent's owner must be pinned before the replay calls a helper"
        );
        assert!(
            body.contains("self.replay_owner = None"),
            "and released after, so the next frame reads the real surface"
        );
        assert!(
            body.contains("intent.owner()"),
            "the replay reads the surface from the intent, not a second match"
        );
        assert!(
            body.contains("self.lend_view(view)") && body.contains("self.park_view(wall, Some(id))"),
            "the replay uses the same lend/park pair a window's own frame uses"
        );
        assert!(
            body.contains("window.set_view_state(view)"),
            "the action's result goes back into that window before the next borrow"
        );
        for variant in ["SetLayout", "ZoomChannel", "ZoomHere", "TileBar"] {
            assert!(
                body.contains(&format!("PendingIntent::{variant}")),
                "{variant} must carry the surface it started on"
            );
        }
        // One pair of helpers, one representation: the paint path and the
        // replay path must not grow their own copies of the four numbers.
        let screens = include_str!("screens.rs");
        assert!(
            screens.contains("self.lend_view(window.view_state())")
                && screens.contains("self.park_view(borrowed, Some(window.id))"),
            "a window's frame borrows and returns through the same pair as replay"
        );
        assert!(
            !screens.contains("struct Borrowed"),
            "the duplicate view representation must stay gone"
        );
        let paging = include_str!("paging.rs");
        assert!(
            paging.contains("let claimed = self.action_owner();"),
            "a magnify replay must claim the picture for the window that asked"
        );
        let screens = include_str!("screens.rs");
        assert!(
            screens.contains("PendingIntent::ZoomHere(surface.window_id())"),
            "a window's magnify key must send its id with the intent"
        );
        let bars = include_str!("bars.rs");
        assert!(
            bars.contains("self.apply_lock_button(lock, SurfaceKind::Wall)"),
            "the wall's lock button still belongs to the wall"
        );
        assert_eq!(
            bars.matches("self.apply_lock_button(lock, SurfaceKind::Wall)").count(),
            1,
            "only the landscape bar carries the padlock on the wall"
        );
        assert!(
            screens.contains("self.paint_lock_button(ui)")
                && screens.contains("SurfaceKind::Window(window.id)"),
            "the window's lock button uses the shared pair with its own surface"
        );
    }

    /// Every entrance that can change the wall must pass the gate.
    ///
    /// The check is on source, not on a running app: a future entrance that
    /// forgets `require_access` would otherwise pass every test and quietly
    /// stay free. Each function is bounded by the next one so an edit at its
    /// head cannot push the call out of a fixed byte window.
    #[test]
    fn every_protected_entrance_passes_the_pin_gate() {
        let gates = [
            ("mod.rs", "fn open_settings("),
            ("mod.rs", "fn open_discovery("),
            ("mod.rs", "fn open_picker("),
            ("paging.rs", "fn set_layout("),
            ("paging.rs", "fn zoom_to("),
            ("screens.rs", "fn magnify_command("),
            ("wall.rs", "fn tile_bar_activate("),
            // The camera menu is gated as a whole: refusing the right press
            // leaves no menu to act on.
            ("wall.rs", "fn paint_view("),
            // A swap asks when the press becomes a drag, not when it lands:
            // `track_swap_drag` also handles a plain click that only moves the
            // focus, and must stay ungated. The drop re-checks in the same
            // function, so both gates are in `settle_swap_drag` and here.
            ("input.rs", "fn settle_swap_drag("),
            ("input.rs", "fn track_swap_drag("),
            ("persist.rs", "fn poll_sealing("),
        ];
        let files: [(&str, &str); 5] = [
            ("mod.rs", include_str!("mod.rs")),
            ("paging.rs", include_str!("paging.rs")),
            ("screens.rs", include_str!("screens.rs")),
            ("wall.rs", include_str!("wall.rs")),
            ("input.rs", include_str!("input.rs")),
        ];
        let persist = include_str!("persist.rs");
        for (file, marker) in gates {
            let source = if file == "persist.rs" { persist } else {
                files.iter().find(|(name, _)| *name == file).map(|(_, text)| *text).unwrap()
            };
            let at = source.find(marker).unwrap_or_else(|| panic!("{marker} is missing"));
            let rest = &source[at..];
            let end = rest.find("\n    pub(super) fn ").or_else(|| rest.find("\n    fn "))
                .unwrap_or(rest.len());
            let body = &rest[..end];
            // poll_sealing uses the non-prompting `still_authorized` for its
            // late result; every other entrance uses `require_access`.
            let expected = if file == "persist.rs" { "still_authorized" } else { "require_access" };
            assert!(
                body.contains(expected),
                "{marker} in {file} must pass the gate"
            );
        }
    }

    #[test]
    fn both_pin_prompts_open_through_one_place() {
        let source = include_str!("mod.rs");
        let at = source.find("fn begin_pin_prompt(").unwrap();
        let rest = &source[at..];
        let end = rest.find("\n    fn ").unwrap_or(rest.len());
        let begin = &rest[..end];
        assert!(
            begin.contains("fn begin_pin_prompt(")
                && !begin.split('{').next().unwrap().contains("-> bool"),
            "the opener returns nothing, so its answer can never be mistaken for a gate"
        );
        assert!(
            begin.contains("if self.access_pin.is_open()") && begin.contains("return;"),
            "a press behind an open prompt must not replace its intent"
        );
        assert!(
            begin.contains("access.pending = Some(intent)")
                && begin.contains("access_pin.open_on")
                && begin.contains("self.access_pin.from = from.or(remembered)")
                && begin.contains("SurfaceKind::Window(id) => self.window_focus_before.get(&id)"),
            "the one opener hangs the intent, owner and focus together"
        );
        let rest = &source[source.find("fn require_access(").unwrap()..];
        let gate = &rest[..rest.find("\n    fn ").unwrap_or(rest.len())];
        assert!(
            gate.contains("self.begin_pin_prompt(intent, surface, None)"),
            "the entrance gate opens through the one place"
        );
        assert!(
            gate.contains("self.begin_pin_prompt(intent, surface, None);\n        false"),
            "a gated press always stops the action: opening the question is not \
             permission to go ahead"
        );
        assert!(
            !gate.contains("return self.begin_pin_prompt"),
            "never pass the opener's answer through: it used to invert the gate \
             and let every protected action run behind its own PIN prompt"
        );
        let rest = &source[source.find("fn require_pin_confirm(").unwrap()..];
        let confirm = &rest[..rest.find("\n    fn ").unwrap_or(rest.len())];
        assert!(
            confirm.contains("self.begin_pin_prompt(intent, SurfaceKind::Wall, from)"),
            "a confirmation opens through the same place, on the wall, with its focus"
        );
    }

    #[test]
    fn the_startup_lock_hides_the_wall_and_lets_the_pin_through() {
        let source = include_str!("mod.rs");
        // The lock must park the streams and keep the keypad the only thing
        // reachable; the blank's own input clearing must not eat the digits.
        assert!(
            source.contains("if self.startup_locked {\n            return;\n        }"),
            "the blank must leave the keypad's input alone while the lock is up"
        );
        assert!(
            source.contains("if self.startup_locked {\n            self.startup_lock_input(ctx);\n        }"),
            "the lock filters input before any widget can read it"
        );
        assert!(
            source.contains("if !self.blackout_on {\n            self.handle_keys_on(Surface::wall(ctx));\n        }"),
            "the keypad's own keys still reach its prompt, which owns them"
        );
        assert!(
            source.contains("if !self.startup_locked {\n            self.draw_chrome(ctx);\n        }"),
            "no toolbar may be drawn behind the lock"
        );
        let body = &source[source.find("fn startup_lock_input(").unwrap()..];
        let body = &body[..body.find("\n    fn ").unwrap_or(body.len())];
        assert!(
            body.contains("Event::PointerButton { .. }") && body.contains("Event::PointerMoved(_)"),
            "a pointer press must not reach a control that is not drawn"
        );
        assert!(
            !body.contains("set_cursor_icon"),
            "the cursor stays visible so the keypad can be clicked"
        );
        assert!(
            body.contains("key: Key::Escape | Key::BrowserBack")
                && body.contains("self.arm_exit(ctx)"),
            "two Back/Esc presses still quit before the PIN is given"
        );
        let windows = include_str!("windows.rs");
        assert!(
            windows.contains("!app.startup_locked"),
            "the keypad's cross is hidden while the lock is up"
        );
        let screens = include_str!("screens.rs");
        // The windows are held back while the keypad is up, so `self.windows`
        // is empty. Both writers must stand down for those frames: an empty
        // snapshot written over the remembered windows would leave nothing for
        // `restore_windows` to bring back after the PIN, and the viewer would
        // come into an app with no second window and no way to get it back.
        assert_eq!(
            screens.matches("if !self.tracks_windows() || self.startup_locked {").count(),
            2,
            "both persist_windows and flush_windows must hold their pens"
        );
        assert!(
            screens.contains("if !self.tracks_windows() || self.startup_locked {"),
            "neither the coalesced nor the forced window write may run during the lock"
        );
    }

    #[test]
    fn restored_windows_are_lifted_below_the_wall_again() {
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        // The replay arms the rise when windows come back from the lock.
        let replay = app.find("PendingIntent::StartupUnlock =>").unwrap();
        let next = app.find("PendingIntent::Unlock =>").unwrap();
        let replay = &app[replay..next];
        assert!(
            replay.contains("self.restore_windows()")
                && replay.contains("wall_raise_after = Some(Instant::now())"),
            "restoring the windows after the PIN arms the wall's rise"
        );
        // The rise is a level pulse: TOPMOST lifts, then the configured level
        // drops back into the normal band above the windows. `Focus` alone is
        // a no-op while the wall still owns the keyboard.
        let pulse = app.find("#[cfg(windows)]\n        if let Some(since) = self.wall_raise_after").unwrap();
        let pulse = &app[pulse..(pulse + 600).min(app.len())];
        assert!(
            pulse.contains("egui::WindowLevel::AlwaysOnTop")
                && pulse.contains("self.apply_window_level(ctx)"),
            "a level pulse, not Focus, lifts the focused wall above later windows"
        );
    }

    #[test]
    fn a_gate_keeps_the_ring_unless_the_action_takes_it() {
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        let at = app.find("fn begin_pin_prompt(").unwrap();
        let opener = &app[at..(at + 1400).min(app.len())];
        assert!(
            opener.contains("self.access_pin.from = from.or(remembered)")
                && opener.contains("SurfaceKind::Window(id) => self.window_focus_before.get(&id)"),
            "a gate remembers the focus on its own surface, so a window's ring \
             comes back to the window and the wall's to the wall"
        );
        let screens = include_str!("screens.rs");
        assert!(
            screens.contains("self.window_focus_before.insert(window.id, surface.focused())"),
            "a secondary window reads its own ring at its frame start"
        );
        assert!(
            !opener.contains("restore_on_success"),
            "the two prompts no longer disagree about who owns the ring"
        );
        let at = app.find("fn replay_granted(").unwrap();
        let replay = &app[at..app.find("fn foreign_modal_is_up(").unwrap()];
        assert!(
            replay.contains("let mut hand_back = self.replay_focus.take()")
                && replay.contains("if !focus_set && self.restore_focus.is_none()")
                && replay.contains("self.set_restore_focus(id, kind)"),
            "a picture-only action puts the ring back, but never overrides a \
             panel's hand-off or the action's own choice"
        );
        assert!(
            replay.matches("hand_back = None;").count() >= 5,
            "every arm that opens a panel or a menu drops the hand-back"
        );
        let input = include_str!("input.rs");
        let at = input.find("let submitted = digit.is_some()").unwrap();
        let keys = &input[at..(at + 900).min(input.len())];
        assert!(
            keys.contains("let from = self.access_pin.close_restoring()")
                && keys.contains("self.replay_focus = Some((from, surface.kind))"),
            "a passing gate carries the ring into the replay just as the \
             keypad's buttons do"
        );
        let windows = include_str!("windows.rs");
        let at = windows.find("if verify {").unwrap();
        let mouse = &windows[at..(at + 900).min(windows.len())];
        assert!(
            mouse.contains("app.replay_focus = Some((from, app.access_pin.owner()))")
                && mouse.contains("Answer::CLOSE_LEAVING_THE_FOCUS"),
            "the keypad's own buttons answer the same way as the number keys"
        );
    }

    #[test]
    fn a_wrong_pin_is_charged_once_not_twice() {
        let windows = include_str!("windows.rs");
        let at = windows.find("fn auto_check_pin(").unwrap();
        let rest = &windows[at..];
        let body = &rest[..rest.find("\n    fn ").unwrap_or(rest.len())];
        assert!(
            body.contains("self.try_verify_pin(entered)"),
            "the auto submit delegates the check"
        );
        assert!(
            !body.contains("access.failed("),
            "only try_verify_pin counts a miss: charging it here as well \
             locked the viewer out after three guesses instead of five"
        );
        let verify = windows.find("fn try_verify_pin(").unwrap();
        let rest = &windows[verify..];
        let verify_body = &rest[..rest.find("\n    fn ").unwrap_or(rest.len())];
        assert!(
            verify_body.contains("self.access.failed(Instant::now())"),
            "the one verification keeps the failure count"
        );
    }

    /// A focus answer must name the context it was taken in.
    ///
    /// The wall and each secondary window have separate egui contexts: an id
    /// drawn in one means nothing in the other. A global field that remembers
    /// "the focus" is therefore only ever the wall's, and using it for an
    /// action raised in a window silently restores nothing - the PIN gate did
    /// exactly that until its focus was keyed by surface. This test names the
    /// three ways the code is allowed to read a focus, so a fourth, global
    /// reading cannot creep in behind a new panel:
    ///
    /// * `surface.focused()` / a `Surface` helper - the context travels with it;
    /// * `focus_at_end_on(kind)` - looks the surface up before answering;
    /// * a field whose name says whose focus it is (`gate_focus_before`,
    ///   `focus_at_end`) and only read on the matching branch.
    #[test]
    fn every_focus_a_gate_can_restore_names_its_surface() {
        let app = include_str!("mod.rs");
        let app = &app[..app.find("#[cfg(test)]").unwrap_or(app.len())];
        let at = app.find("fn begin_pin_prompt(").unwrap();
        let opener = &app[at..(at + 1500).min(app.len())];
        assert!(
            opener.contains("SurfaceKind::Wall => self.gate_focus_before")
                && opener.contains("SurfaceKind::Window(id) => self.window_focus_before"),
            "the gate reads the wall's focus on the wall and a window's on a window"
        );
        assert!(
            opener.contains("let remembered = match surface {")
                && opener.contains("self.access_pin.from = from.or(remembered)"),
            "one answer, chosen by the surface, feeds both cancel and replay"
        );
        let screens = include_str!("screens.rs");
        assert!(
            screens.contains("self.window_focus_before.insert(window.id, surface.focused())"),
            "a window's focus is sampled in that window's own context"
        );
        // `focus_at_end` is deliberately a single field: the app swaps it with
        // a window's own on entry, so reading it while a window is borrowed is
        // always the wall's. Anything that needs a window's answer must go
        // through `focus_at_end_on`, which looks the window up first.
        let lookup = app.find("fn focus_at_end_on(").unwrap();
        let lookup = &app[lookup..(lookup + 500).min(app.len())];
        assert!(
            lookup.contains("SurfaceKind::Wall => self.focus_at_end")
                && lookup.contains("SurfaceKind::Window(id) =>")
                && lookup.contains(".find(|window| window.id == id)"),
            "the cross-surface focus lookup resolves the owner before answering"
        );
    }

    /// The PIN prompt owns the screen it is drawn on, on both surfaces.
    ///
    /// A prompt raised by a gated magnify sits over a full-screen wall whose
    /// bars have faded. Its keypad takes arrows, so those arrows used to be
    /// read as menu input and bring the bars back behind the prompt. The one
    /// shared judge now counts an open prompt as picture-owned, and the same
    /// call is made from the wall and from every secondary window. The two
    /// portrait-only pieces follow the same rule: no page arrows behind the
    /// start-up keypad, and no padlock on the narrow bar.
    #[test]
    fn the_pin_prompt_never_wakes_the_bars_or_draws_its_neighbours() {
        let chrome = include_str!("chrome.rs");
        let judge = chrome.find("fn on_picture_surface(").unwrap();
        let judge = &chrome[judge..(judge + 900).min(chrome.len())];
        assert!(
            judge.contains("pin_open") && judge.contains("pin_open\n            || save_panel_open"),
            "an open prompt is one more surface that owns the keys"
        );
        let wall = &chrome[..chrome.find("fn on_picture_surface(").unwrap()];
        assert!(
            wall.contains("self.access_pin.is_open() || self.pin_setup.is_open()"),
            "the wall passes its prompt state into the shared judge"
        );
        let screens = include_str!("screens.rs");
        assert!(
            screens.contains("self.access_pin.is_open() || self.pin_setup.is_open()"),
            "a window passes the same state into that same judge"
        );
        let bars = include_str!("bars.rs");
        let arrows = bars.find("fn page_arrows_shown(").unwrap();
        let arrows = &bars[arrows..(arrows + 500).min(bars.len())];
        assert!(
            arrows.contains("!self.startup_locked"),
            "the start-up keypad's black wall has no pages to turn"
        );
        let portrait = bars.find("fn paint_portrait_toolbar_c(").unwrap();
        let portrait_end = bars.find("fn apply_portrait_toolbar_c(").unwrap();
        let next_fn = bars[portrait_end..]
            .find("\n    fn ")
            .map(|at| portrait_end + at)
            .unwrap_or(bars.len());
        assert!(
            !bars[portrait..portrait_end].contains("paint_lock_button")
                && !bars[portrait_end..next_fn].contains("apply_lock_button"),
            "the narrow bar has no padlock; the landscape bar and windows keep theirs"
        );
    }

    /// The remember switch sits below the three existing switches, on the
    /// desktop only; there is no window section title, size box or buttons.
    /// Android draws only Full screen, on its own.
    #[test]
    fn the_remember_switch_sits_under_keep_top_and_shows_live_geometry() {
        let settings = include_str!("settings.rs");
        let start = settings.find("pub(super) fn settings_display(").unwrap();
        let end = settings.find("pub(super) fn settings_language(").unwrap();
        let body = &settings[start..end];
        let full = body.find("\"settings-fullscreen\"").unwrap();
        let start_full = body.find("\"settings-start-fullscreen\"").unwrap();
        let on_top = body.find("\"settings-on-top\"").unwrap();
        let remember = body.find("\"settings-window-remember\"").unwrap();
        assert!(full < start_full && start_full < on_top && on_top < remember);

        // Everything after Full screen is desktop-only, remember included.
        assert!(body[full..start_full].contains("#[cfg(not(target_os = \"android\"))]"));
        assert!(!body[on_top..remember].contains("#[cfg("));
        assert!(body[full..remember].contains("#[cfg(not(target_os = \"android\"))]"));

        // The simplified controls: no title, no size fields, no reset or
        // forget button, no separate remembered row with a button.
        assert!(!body.contains("\"settings-window\""));
        assert!(!body.contains("settings-window-size"));
        assert!(!body.contains("settings-window-width"));
        assert!(!body.contains("settings-window-height"));
        assert!(!body.contains("settings-window-reset"));
        assert!(!body.contains("settings-window-forget"));
        assert!(!body.contains("drag_value("));
        assert!(!body.contains("clear_main_memory"));
        assert!(!body.contains("reset_window_settings"));

        // Checking samples at once so the line below shows the live size and
        // place in the same frame.
        assert!(body.contains("self.sample_main_memory(ui.ctx())"));
        assert!(body.contains("settings-window-remember-hint"));
        assert!(body.contains("settings-window-remember-hint-wayland"));
        assert!(body.contains("settings-window-remembered"));
        assert!(body.contains("settings-window-remembered-size"));
        assert!(body.contains("self.main_memory.as_ref().and_then(|state| state.geometry)"));
    }

    /// The main window's geometry comes from the command-line size, the
    /// remembered value or the fixed 1280x720, in that order; the switch
    /// controls sampling, and each memory writer keeps the other kind's rows.
    #[test]
    fn the_main_window_geometry_is_started_and_remembered_from_one_source() {
        let lib = include_str!("../lib.rs");
        assert!(lib.contains(
            "fn native_options(\n    starts_fullscreen: bool,\n    start: Option<StartGeometry>,\n) -> eframe::NativeOptions"
        ));
        assert!(lib.contains("with_inner_size([size[0], size[1]])"));
        assert!(lib.contains("with_position([x, y])"));
        assert!(lib.contains("with_maximized(true)"));
        assert!(lib.contains("native_options(false, None)"));
        assert!(!lib.contains("with_inner_size([size[0] * zoom"), "desktop points never scale with the interface");
        assert!(lib.contains("start_geometry(&options)"));
        let start = lib.find("fn start_geometry(").unwrap();
        let start_body = &lib[start..(start + 2600).min(lib.len())];
        assert!(start_body.contains(
            "let fixed = StartGeometry { size: WINDOWED_SIZE, position: None, maximized: false };"
        ));
        assert!(start_body.contains("if let Some(size) = options.window_size"));
        assert!(start_body.contains("place_main_window(&state, &screens)"));
        assert!(start_body.contains("clamp_window_size([geometry.width, geometry.height])"));
        assert!(start_body.contains("let maximized = state.maximized;"));

        let screens = include_str!("screens.rs");
        let screens_src = &screens[..screens.find("#[cfg(test)]").unwrap_or(screens.len())];
        let tracked = screens_src.find("pub(super) fn main_geometry_tracked(").unwrap();
        let tracked_body = &screens_src[tracked..(tracked + 400).min(screens_src.len())];
        assert!(tracked_body.contains("self.config.remember_window_geometry"));
        assert!(
            !tracked_body.contains("window_size_override"),
            "--size must not stop sampling: its size is recorded like any other"
        );
        let normal = screens_src.find("fn normal_main_rect(").unwrap();
        let normal_body = &screens_src[normal..(normal + 1600).min(screens_src.len())];
        assert!(normal_body.contains("viewport.inner_rect"));
        assert!(normal_body.contains("viewport.outer_rect"));
        assert!(normal_body.contains("fullscreen == Some(true)"));
        assert!(normal_body.contains("inner.unwrap_or(screen)"));
        let sample = screens_src.find("pub(super) fn sample_main_memory(").unwrap();
        let sample_body = &screens_src[sample..(sample + 3000).min(screens_src.len())];
        assert!(sample_body.contains("self.main_memory_pause"));
        assert!(sample_body.contains("workspace::screen_at(rect, &self.screens)"));
        assert!(sample_body.contains("workspace::fraction_of(rect, screen)"));
        assert!(sample_body.contains("window_is_maximized(viewport, &self.screens, zoom)"));
        assert!(sample_body.contains("state.maximized = true"));
        assert!(screens_src.contains("fn window_is_maximized("));
        assert!(screens_src.contains("fn fills_work_area("));
        assert!(!screens_src.contains("WINDOWED_SIZE[0]"), "the old literal size path is gone");

        let snap = screens_src.find("fn window_snapshot(").unwrap();
        let snap_body = &screens_src[snap..(snap + 3200).min(screens_src.len())];
        assert!(snap_body.contains("if self.main_geometry_tracked()"));
        assert!(snap_body.contains("file.main = persisted.main.clone()"));
        assert!(snap_body.contains("file.page_windows = persisted.page_windows.clone()"));
        let clearing = screens_src.find("pub(super) fn clear_window_memory(").unwrap();
        let clearing_body = &screens_src[clearing..(clearing + 900).min(screens_src.len())];
        assert!(clearing_body.contains("file.windows.clear()"));
        assert!(clearing_body.contains("file.page_windows.clear()"));
        assert!(!clearing_body.contains("file.main = None"));
        assert!(!screens_src.contains("fn clear_main_memory("));
        assert!(!screens_src.contains("fn reset_window_settings("));
        assert!(!screens_src.contains("fn set_window_size("));
        assert!(!screens_src.contains("fn effective_window_size("));
        assert!(!screens_src.contains("self.config.window_size"));
        let exit = screens_src.find("pub(super) fn windowed_start_geometry(").unwrap();
        let exit_body = &screens_src[exit..(exit + 2200).min(screens_src.len())];
        assert!(exit_body.contains(
            "crate::StartGeometry { size: crate::WINDOWED_SIZE, position: None, maximized: false }"
        ));
        assert!(exit_body.contains("maximized: state.maximized"));
    }

    /// The XWayland choice is offered only on a Linux Wayland desktop, sits
    /// with the window memory it completes, and is applied before the backend
    /// is chosen - the diagnostic reports the same answer a start would.
    #[test]
    fn the_xwayland_switch_is_offered_on_wayland_and_applied_before_start_up() {
        let settings = include_str!("settings.rs");
        let start = settings.find("pub(super) fn settings_display(").unwrap();
        let end = settings.find("pub(super) fn settings_language(").unwrap();
        let body = &settings[start..end];
        assert!(body.contains("#[cfg(target_os = \"linux\")]"));
        assert!(body.contains("crate::xwayland::wayland_desktop()"));
        assert!(body.contains("\"settings-xwayland\""));
        assert!(body.contains("\"settings-xwayland-hint-detail\""));
        assert!(body.contains("\"settings-xwayland-restart\""));
        assert!(body.contains("self.config.use_xwayland"));

        let lib = include_str!("../lib.rs");
        let run = lib.find("pub fn run(options: RunOptions)").unwrap();
        let run_body = &lib[run..(run + 900).min(lib.len())];
        let apply = run_body.find("xwayland::apply_choice(options.config.use_xwayland)").unwrap();
        let runtime = run_body.find("build_runtime()").unwrap();
        assert!(apply < runtime, "the backend choice comes before any window or runtime work");
        assert!(!lib.contains("XDG_SESSION_TYPE"));

        let main = include_str!("../../../../src/main.rs");
        assert!(main.contains("monitor_gui::xwayland::apply_choice(config.use_xwayland)"));
    }
}
