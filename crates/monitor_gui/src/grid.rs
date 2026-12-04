//! Grid geometry and tile painting.
//!
//! The grid is drawn directly with an [`egui::Painter`]: every cell is a tile
//! showing the camera name, the stream currently decoded, the connection state
//! and the newest decoded picture, letterboxed into the tile. The same code
//! paints the outgoing page during a swipe, which is why painting and
//! interaction are decoupled: [`paint`] never mutates the application state, it
//! only reports what the user did.

use std::sync::Arc;

use egui::epaint::{Mesh, Shape, TextShape, Vertex};
use egui::{Align2, Color32, CornerRadius, FontId, Id, Rect, Response, Sense, Stroke, StrokeKind, Ui, Vec2, vec2};

use monitor_core::model::{
    CameraOrigin, CameraSource, ConnectionState, FrigateOrigin, Osd, OsdItem, StreamKind, TileAspect,
};
use monitor_core::error::FailureKind;
use monitor_core::pipeline::{Diagnostic, Failure};
use monitor_core::GridLayout;

use crate::app::ChannelUi;
use crate::theme;
use crate::video::VideoSurface;

/// Width of a grid line, in points: the room the tiles leave between each other
/// and around the wall.
///
/// The wall is painted in [`crate::theme::GRID_LINE`] and the tiles leave this
/// much of it showing, rather than each tile drawing a border of its own: two
/// neighbours' borders would double up in the middle and leave the outer ring
/// half as wide as the crosses.
pub const LINE: f32 = 1.0;

/// The corner OSD to draw in Clean View. When the bars are hidden and the
/// "hide OSD" switch is on, every configured corner label is dropped - faults,
/// reconnects and recording marks included. The centre status panel is not
/// part of `Osd` and is drawn regardless, so a failed camera still says why.
/// Nothing here changes the saved configuration or the video pixels.
pub(crate) fn clean_view_osd(osd: Osd, hidden: bool, hide_osd: bool) -> Osd {
    if hidden && hide_osd {
        Osd::default()
    } else {
        osd
    }
}

/// How much of a tile's furniture fits.
///
/// A 4x4 grid on a television leaves each tile a couple of hundred points; the
/// same tile on a phone in landscape leaves it about a hundred. What is drawn
/// over a picture - a stream that failed and why, the decoder's numbers - is
/// dropped rather than shrunk when it would be too small to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tier {
    /// The picture and its state only.
    Minimal,
    /// Room for the reason a stream failed.
    Compact,
    /// Everything the overlay is asked for.
    Full,
}

impl Tier {
    fn of(size: Vec2) -> Self {
        if size.y < 150.0 || size.x < 220.0 {
            Self::Minimal
        } else if size.y < 260.0 || size.x < 380.0 {
            Self::Compact
        } else {
            Self::Full
        }
    }
}

/// Channels visible on a page: one entry per grid cell (the vector length is
/// always the layout capacity, `None` marks a cell past the last channel).
pub fn page_cells(layout: GridLayout, start: usize, total: usize) -> Vec<Option<usize>> {
    page_cells_with(layout, start, total, |slot| slot)
}

/// The same page, with each slot's camera chosen by the caller. The scheduler
/// uses this to draw the wall in the viewer's swapped order; with the identity
/// mapping it is exactly [`Self::page_cells`].
pub fn page_cells_with(
    layout: GridLayout,
    start: usize,
    total: usize,
    channel_at: impl Fn(usize) -> usize,
) -> Vec<Option<usize>> {
    let capacity = layout.capacity();
    (0..capacity)
        .map(|slot| {
            let slot = start + slot;
            // Whether a cell exists is a question about the slot, not about
            // the camera the caller draws there. A mapping that clamps an
            // out-of-range slot to the last camera would otherwise answer
            // `Some(last)` for every empty cell on the last page and fill the
            // wall with one picture.
            (slot < total).then(|| channel_at(slot))
        })
        .collect()
}

/// Cell under a point, for the pointer's own hit test during a drag.
pub fn cell_at(area: Rect, layout: GridLayout, point: egui::Pos2, gap: f32) -> Option<usize> {
    (0..layout.capacity()).find(|cell| tile_rect(area, layout, *cell, gap).contains(point))
}

/// Rectangle of one grid cell inside `area`.
///
/// The layout divides `area` into `grid_cols() x grid_rows()` equal units with
/// `gap` between neighbours; a cell covers its span of them, so a large cell of
/// a mixed layout is drawn across every unit it merged. For the square layouts
/// every span is one and this is the plain uniform grid it always was.
pub fn tile_rect(area: Rect, layout: GridLayout, cell: usize, gap: f32) -> Rect {
    let cell = layout.cells()[cell];
    let cols = layout.grid_cols() as f32;
    let rows = layout.grid_rows() as f32;
    let unit_w = ((area.width() - gap * (cols - 1.0)) / cols).max(1.0);
    let unit_h = ((area.height() - gap * (rows - 1.0)) / rows).max(1.0);
    let col = cell.col as f32;
    let row = cell.row as f32;
    let span_x = cell.col_span as f32;
    let span_y = cell.row_span as f32;
    Rect::from_min_size(
        egui::pos2(area.left() + col * (unit_w + gap), area.top() + row * (unit_h + gap)),
        vec2(unit_w * span_x + gap * (span_x - 1.0), unit_h * span_y + gap * (span_y - 1.0)),
    )
}

/// Paints a small picture of a layout: the wall's own grid geometry, shrunk
/// into `rect`, one rectangle per viewport. Used by the layout picker.
pub fn layout_thumbnail(painter: &egui::Painter, rect: Rect, layout: GridLayout) {
    painter.rect_filled(rect, CornerRadius::ZERO, theme::CANVAS);
    for cell in 0..layout.capacity() {
        let cell_rect = tile_rect(rect.shrink(1.0), layout, cell, 1.0);
        painter.rect_stroke(
            cell_rect,
            CornerRadius::ZERO,
            Stroke::new(1.0_f32, theme::GRID_LINE),
            StrokeKind::Inside,
        );
    }
}

/// Everything needed to paint one tile.
pub struct Tile<'a> {
    pub id: Id,
    /// Global channel index.
    pub index: Option<usize>,
    /// The cell's place in the whole camera list, zero based and continuous
    /// across pages. A cell past the last camera has no `index`, but it still
    /// has a number - the place a camera would take if one were added. The
    /// wall passes this in, so the grid stays unaware of pagination.
    pub number: usize,
    pub camera: Option<&'a CameraSource>,
    pub channel: Option<&'a ChannelUi>,
    /// Newest decoded picture of the channel, `None` until the first frame.
    pub video: Option<VideoSurface>,
    /// The picture of this tile is already on the screen, scanned out of the
    /// activity's own surface underneath this window - so this tile must leave
    /// its area unpainted and let the compositor show it.
    ///
    /// Only ever true for the magnified viewport or a recording, and only
    /// while the decoder really is presenting it. A one-cell grid is not one:
    /// it has one cell but draws its own picture. See
    /// `XgViewApp::picture_on_layer`.
    pub on_video_layer: bool,
    /// Draw the focus ring.
    pub focused: bool,
    /// Accept clicks and drags.
    pub interactive: bool,
    /// Dim the tile (used for the page that slides out).
    pub dim: bool,
    /// What each corner of the tile shows.
    pub osd: Osd,
    /// The four combined-info slots, each an ordered list of atomic items.
    pub combined: [&'a [OsdItem]; 4],
    pub time: f64,
    /// The moment the picture is of, in seconds since the epoch, when it comes
    /// from a recording. `None` for a live stream, whose picture is of now.
    pub clock: Option<f64>,
    /// How the picture is fitted into the tile.
    pub aspect: TileAspect,
    /// Draw the picture rotated 90° clockwise. Used in portrait single-view
    /// so a landscape feed fills the upright screen sideways.
    pub rotated: bool,
    /// What the tile shows of its picture, where it is the magnified one.
    ///
    /// Every other tile shows all of it. See [`PictureZoom`].
    pub picture_zoom: Option<PictureZoom>,
    /// The box the picture itself occupies, when it is not the whole tile.
    ///
    /// A magnified picture is letterboxed: its box sits in the middle of a
    /// taller tile, while the tile's own centre is higher because of the bars.
    /// A panel laid out on the tile then says "connecting" above the picture it
    /// is about. `state_layer` uses this box instead when the magnified tile
    /// has one; every other tile keeps using its whole body.
    pub state_frame: Option<Rect>,
    /// What this tile is showing of a recording, where it is showing one.
    ///
    /// `Some` is also the answer to "is this a recording": a recording that is
    /// being seeked reports a state a live stream reports when it has nothing
    /// to show, and it has something - the window being left is still on
    /// screen. See [`holds_last_picture`].
    pub recording: Option<Recording<'a>>,
}

/// What a tile's corners say about the recording it is showing.
///
/// Three facts, one of them a place and two of them what the picture is doing,
/// and they are one value because they are one answer: a tile is showing a
/// recording, and this is what there is to say about it. Held apart, `paused`
/// could be set on a tile that is not a recording, which is a state that means
/// nothing.
#[derive(Clone, Copy)]
pub struct Recording<'a> {
    /// Where the segments are being read from.
    ///
    /// The camera's stream address is not it: a recording comes off the server
    /// that holds it, and the two are different answers to the same corner.
    pub origin: &'a FrigateOrigin,
    /// The picture is not moving - held by the viewer, or out of range.
    pub paused: bool,
    /// The rate it is playing at, where it is not the normal one.
    ///
    /// `None` at `1x`: a corner that always says `1x` spends its width on the
    /// default, and the corner next to it - the frame rate - only needs
    /// explaining when it is multiplied.
    pub speed: Option<&'static str>,
}

/// What the tile shows of its picture, where it is the magnified one.
///
/// The magnified view is one camera drawn into one tile, and inspecting a detail
/// of it means showing *less* of the picture over the same area rather than
/// growing the tile: the tile shows a window onto the source, and it shows that
/// window whole. `1.0` is the picture the tile has always shown - the same
/// texture, the same rectangle, the same letterboxing - and pushing in only
/// moves the window and shrinks it. So the scale is a measure of what is *not*
/// shown: there is no second texture, no re-layout, and nothing to do on the
/// streams behind it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PictureZoom {
    /// How much of the source is shown: `1.0` is all of it, `2.0` is half its
    /// width and half its height.
    pub scale: f32,
    /// Centre of the window, in the picture's own coordinates, both axes `0..1`:
    /// `0.5` is the middle of the picture.
    pub center: Vec2,
}

/// The most the picture may be pushed in.
///
/// A sub stream magnified eight times is a handful of source pixels stretched
/// over the screen, and a trackpad's own wheel travels a long way in one
/// gesture: past this the picture is only blur, and the limit is what keeps a
/// gesture from reaching it by accident.
pub const PICTURE_ZOOM_MAX: f32 = 8.0;

impl PictureZoom {
    /// The whole picture, which is how a magnified view starts and what a
    /// magnified viewport goes back to.
    pub const FULL: Self = Self { scale: 1.0, center: Vec2::new(0.5, 0.5) };

    /// Whether the picture has been pushed in at all.
    pub fn magnified(self) -> bool {
        self.scale > 1.0
    }

    /// The source window this shows, in the picture's own coordinates.
    pub fn window(self) -> Rect {
        Rect::from_center_size(self.center.to_pos2(), Vec2::splat(1.0 / self.scale))
    }

    /// The window a pinch asked for: the picture spread by `delta` about `at`.
    ///
    /// `at` is where the fingers are, and `dest` where the picture is drawn, so
    /// that the point of the picture under them stays under them: the gesture
    /// zooms towards what it is aimed at rather than towards the middle of the
    /// tile. A `delta` of exactly `1.0` leaves the window where it is - a frame
    /// in which the fingers only moved - and the window is kept inside the
    /// picture, because there is nothing outside it to show.
    pub fn zoomed(self, delta: f32, at: egui::Pos2, dest: Rect) -> Self {
        let scale = (self.scale * delta).clamp(1.0, PICTURE_ZOOM_MAX);
        let window = self.window();
        // Where the aim falls in the picture as it is now, through where it
        // falls in the tile: a gesture made past the edge of the picture is
        // aimed at the edge of it.
        let aim = ((at - dest.min) / dest.size()).clamp(Vec2::ZERO, Vec2::splat(1.0));
        let under = window.min.to_vec2() + aim * window.size();
        let half = Vec2::splat(0.5 / scale);
        let center = (under + (Vec2::splat(0.5) - aim) / scale).clamp(half, Vec2::splat(1.0) - half);
        Self { scale, center }
    }

    /// The window a zoom key asked for: the picture grows about its own
    /// centre, with no pointer or rectangle to aim from.
    ///
    /// A key has no position on the picture. Keeping the centre and changing
    /// only the scale is what a viewer expects from one - the middle of what
    /// they are looking at stays put. The same clamp as [`Self::zoomed`] keeps
    /// the window inside the picture at either end, and returning to `1.0`
    /// pulls the centre back to the middle, which is [`Self::FULL`].
    pub fn stepped(self, delta: f32) -> Self {
        let scale = (self.scale * delta).clamp(1.0, PICTURE_ZOOM_MAX);
        let half = Vec2::splat(0.5 / scale);
        let center = self.center.clamp(half, Vec2::splat(1.0) - half);
        Self { scale, center }
    }

    /// The window a drag asked for: the picture follows the hands.
    ///
    /// `delta` is how far the pointer moved this frame and `dest` where the
    /// picture is drawn, so the window moves by the same distance *of the
    /// picture* rather than of the tile - at a magnification, a short drag
    /// crosses a lot of picture. Both ends of it are a stop, like the ends of a
    /// magnified viewport's channel step.
    pub fn panned(self, delta: Vec2, dest: Rect) -> Self {
        let scale = self.scale;
        let half = Vec2::splat(0.5 / scale);
        let center = (self.center - delta / (dest.size() * scale)).clamp(half, Vec2::splat(1.0) - half);
        Self { scale, center }
    }
}

/// Interaction reported by [`paint`].
#[derive(Debug, Clone, Copy, Default)]
pub struct TileActions {
    pub focus: Option<usize>,
    pub edit_camera: Option<usize>,
    pub delete_camera: Option<usize>,
    pub picture_fit: Option<usize>,
    /// Picture fit pressed while the wall is magnified.
    ///
    /// The magnified viewport has a fit of its own (`zoom_aspect`), separate
    /// from the tile fit `picture_fit` advances. Kept apart so a press on the
    /// context menu changes the picture the viewer is looking at, not the tile
    /// they will see after leaving the magnification.
    pub picture_fit_zoom: Option<usize>,
    pub stream_change: Option<usize>,
    pub zoom: Option<usize>,
    pub drag_started: bool,
    pub drag_delta: f32,
    pub drag_stopped: bool,
    /// Where the pointer was when the tile was clicked, if it was.
    ///
    /// The magnified viewport's one tile covers the whole wall, and the bar it
    /// carries is drawn by the application rather than as a widget of its own:
    /// this is the position that tells a press on a control from one on the
    /// picture. See [`crate::tilebar`].
    pub click_pos: Option<egui::Pos2>,
    /// Where the pointer was on a double click.
    ///
    /// Read to keep a double click in the bar's activation band from unwinding
    /// the magnification: a press there is the bar being asked for.
    pub double_click_pos: Option<egui::Pos2>,
    /// Where the pointer is over the tile, if it is over it at all.
    pub hover_pos: Option<egui::Pos2>,
}

/// A point of a turned panel - its `x` down the screen, its `y` left from the
/// tile's right edge - on the screen. The mapping [`crate::tilebar::to_screen`]
/// gives the strip and [`osd_corner_rotated`] gives the corners.
fn turned_at(body: Rect, p: egui::Pos2) -> egui::Pos2 {
    egui::pos2(body.right() - p.y, body.top() + p.x)
}

/// The rectangle a cell's state is laid out in, and the way it is drawn.
///
/// Level, that is the tile itself. Over a picture drawn a quarter turn it is the
/// same rectangle with its sides traded - the picture's own frame, whose `x` runs
/// down the screen and whose `y` runs left, the mapping [`crate::tilebar::to_screen`]
/// gives the strip and [`osd_corner_rotated`] gives the corners - and every line
/// is drawn turned with it, so a viewer who has turned the device reads it
/// upright instead of sideways.
///
/// Local coordinates start at the panel's own top-left whatever way it is drawn,
/// which is what lets the wording below be written once: the offsets in it are
/// the ones a reader sees, not the ones the screen has.
struct Panel<'a> {
    painter: &'a egui::Painter,
    /// The tile, on the screen.
    body: Rect,
    /// The panel's own size: the tile's, or the tile's sides traded when turned.
    size: Vec2,
    turned: bool,
}

impl<'a> Panel<'a> {
    fn new(painter: &'a egui::Painter, body: Rect, turned: bool) -> Self {
        let size = if turned { vec2(body.height(), body.width()) } else { body.size() };
        Self { painter, body, size, turned }
    }

    fn rect(&self) -> Rect {
        Rect::from_min_size(egui::Pos2::ZERO, self.size)
    }

    fn centre(&self) -> egui::Pos2 {
        self.rect().center()
    }

    /// A point of the panel, on the screen.
    fn at(&self, p: egui::Pos2) -> egui::Pos2 {
        if self.turned {
            turned_at(self.body, p)
        } else {
            self.body.min + p.to_vec2()
        }
    }

    fn area(&self, r: Rect) -> Rect {
        Rect::from_two_pos(self.at(r.min), self.at(r.max))
    }

    fn fill(&self, r: Rect, color: Color32) {
        self.painter.rect_filled(self.area(r), CornerRadius::ZERO, color);
    }

    /// A line of text, anchored where [`egui::Painter::text`] would anchor it.
    fn text(&self, pos: egui::Pos2, align: Align2, text: impl ToString, font: FontId, color: Color32) {
        let galley = self.painter.layout_no_wrap(text.to_string(), font, color);
        let block = align.anchor_size(pos, galley.size());
        if !self.turned {
            // `pos` is a point of the panel, whose origin is the tile's own
            // top-left - not the screen's. `fill` and `spinner` go through
            // `at()`; a line of text must too, or it sits above the panel it
            // belongs to by exactly the tile's `min`. On a portrait wall that
            // is the top band kept clear of the notch, which is why the
            // "connecting" words appeared above the picture while its spinner
            // stayed in the middle of it.
            self.painter.galley(self.at(block.min), galley, color);
            return;
        }
        // A turned line starts at its own top-left and reads down the screen, so
        // the anchor is the block's top-right corner on the screen: it occupies
        // `(x - h, y)` to `(x, y + w)`. See `osd_corner_rotated`.
        let at = turned_at(self.body, block.min);
        self.painter.add(TextShape::new(at, galley, color).with_angle(std::f32::consts::FRAC_PI_2));
    }

    /// A spinner, which is a circle and needs only its centre placed.
    fn spinner(&self, at: egui::Pos2, radius: f32, time: f64, color: Color32) {
        spinner(self.painter, self.at(at), radius, time, color);
    }
}

/// Paints what a cell says when its picture is not simply playing: the failure
/// panel, the suspended panel, the wait before a first frame, and the band a
/// stream switch leaves over the picture it is holding.
///
/// It never draws the picture. A cell that has one - a live stream, a recording
/// being seeked, a channel that was parked and is being opened again - has been
/// drawn by the caller, and this goes over it.
///
/// Split out of [`paint`] for the magnified picture: that one is scanned out of
/// a surface that sits above the wall, so the wall's copy of this is covered
/// whole, and `XgViewApp::draw_overlay_only` has to draw it again on the layer
/// that is seen. Two copies of the wording would drift, so there is one.
///
/// The one line a tile shows for a connection diagnostic, in the active
/// language. A failure is named by its classification, not by its original
/// text: that text can be long and would be truncated to uselessness in the
/// space available. It stays in the event for logs and for a future view that
/// has room for it.
fn diagnostic_text(diagnostic: &Diagnostic) -> String {
    fn failure_phrase(failure: &Failure) -> String {
        let key = match failure.kind {
            Some(FailureKind::Auth) => "grid-failure-auth",
            Some(FailureKind::Empty) => "grid-failure-empty",
            Some(FailureKind::Refused) => "grid-failure-refused",
            Some(FailureKind::Timeout) => "grid-failure-timeout",
            Some(FailureKind::Unreachable) => "grid-failure-unreachable",
            Some(FailureKind::Protocol) => "grid-failure-protocol",
            Some(FailureKind::Local) => "grid-failure-local",
            None => "grid-failure-unknown",
        };
        monitor_i18n::tr(key)
    }

    match diagnostic {
        Diagnostic::Failed { failure } => failure_phrase(failure),
        Diagnostic::RtspFallback { .. } => monitor_i18n::tr("grid-detail-rtsp-fallback"),
        Diagnostic::Reconnecting { failure, milliseconds } => {
            let retry = monitor_i18n::tr_args("grid-detail-retry", &[("ms", (*milliseconds).into())]);
            format!("{} | {}", failure_phrase(failure), retry)
        }
        Diagnostic::GaveUp { failure, attempts } => {
            let gave_up = monitor_i18n::tr_args("grid-detail-gave-up", &[("attempts", (*attempts).into())]);
            format!("{} | {}", failure_phrase(failure), gave_up)
        }
        // A recording with nothing there is drawn as a finished tile, which
        // shows no detail; this variant exists for the playback decision.
        Diagnostic::NothingThere => String::new(),
    }
}

/// Over a turned picture the panel is laid out and drawn turned; see [`Panel`].
pub fn state_layer(painter: &egui::Painter, body: Rect, tile: &Tile<'_>, state: ConnectionState) {
    let panel = Panel::new(painter, body, tile.rotated);
    let tier = Tier::of(body.size());
    let dim = |color: Color32| if tile.dim { color.gamma_multiply(0.5) } else { color };
    let detail = tile.channel.and_then(|channel| channel.detail.as_ref());
    // Whether the picture on screen is being held while a stream is on its way:
    // a switch, a seek, or a channel that was parked and is being opened again.
    // A held picture is not covered: it is the thing the viewer is being left
    // looking at, and a panel over it would say the same thing worse.
    let holding = holds_last_picture(state, tile.recording.is_some(), tile.video.is_some());
    let centre = panel.centre();
    match state {
        // A recording that has played to its end keeps the last picture it
        // drew, exactly as a stalled live stream does: there is nothing to
        // report and nothing to cover it with. The picture is the caller's.
        ConnectionState::Streaming | ConnectionState::Stalled | ConnectionState::Finished => {}
        ConnectionState::Failed => {
            panel.fill(panel.rect(), dim(theme::CANVAS_FAILED));
            panel.text(centre - vec2(0.0, 16.0), Align2::CENTER_CENTER, "!", FontId::proportional(26.0), theme::ERROR);
            panel.text(centre + vec2(0.0, 12.0), Align2::CENTER_CENTER, monitor_i18n::tr("grid-stream-failed"), FontId::proportional(14.0), theme::ERROR);
            if tier != Tier::Minimal {
                if let Some(text) = detail.map(diagnostic_text).filter(|text| !text.is_empty()) {
                    panel.text(
                        centre + vec2(0.0, 32.0),
                        Align2::CENTER_CENTER,
                        theme::truncate(&text, 46),
                        FontId::proportional(11.0),
                        theme::TEXT_DIM,
                    );
                }
            }
        }
        ConnectionState::Suspended => {
            panel.fill(panel.rect(), dim(theme::CANVAS));
            panel.text(centre, Align2::CENTER_CENTER, monitor_i18n::tr("grid-suspended"), FontId::proportional(13.0), dim(theme::TEXT_DIM));
        }
        ConnectionState::Idle | ConnectionState::Connecting | ConnectionState::Reconnecting => {
            if !holding {
                panel.fill(panel.rect(), dim(theme::CANVAS_PENDING));
                panel.spinner(centre - vec2(0.0, 16.0), 12.0, tile.time, theme::ACCENT);
                panel.text(centre + vec2(0.0, 14.0), Align2::CENTER_CENTER, monitor_i18n::tr(state.label()), FontId::proportional(14.0), theme::TEXT);
                if tier != Tier::Minimal {
                    if let Some(text) = detail.map(diagnostic_text).filter(|text| !text.is_empty()) {
                        panel.text(
                            centre + vec2(0.0, 34.0),
                            Align2::CENTER_CENTER,
                            theme::truncate(&text, 52),
                            FontId::proportional(11.0),
                            theme::TEXT_DIM,
                        );
                    }
                }
            }
        }
    }

    // Stream switch overlay: the last frame of the previous stream is held until
    // the new stream delivers its first frames, so the viewport never shows a
    // black or green frame. It is drawn whether or not the picture is live -
    // a switch is what the band is about - so it is not part of the match above.
    if let Some(channel) = tile.channel {
        if let Some(from) = channel.switching_from {
            let width = (panel.size.x - theme::space::L).clamp(120.0, 430.0);
            let band = Rect::from_center_size(centre, vec2(width, 54.0));
            panel.fill(band, Color32::from_black_alpha(205));
            panel.spinner(band.left_center() + vec2(22.0, 0.0), 10.0, tile.time, theme::FOCUS);
            let target = channel.stream.unwrap_or(StreamKind::Main);
            panel.text(
                band.left_center() + vec2(42.0, -10.0),
                Align2::LEFT_CENTER,
                monitor_i18n::tr_args("grid-switching-to", &[("stream", monitor_i18n::tr(target.label()).into())]),
                FontId::proportional(13.0),
                theme::FOCUS,
            );
            panel.text(
                band.left_center() + vec2(42.0, 10.0),
                Align2::LEFT_CENTER,
                monitor_i18n::tr_args("grid-holding-last", &[("tag", monitor_i18n::tr(from.tag()).into())]),
                FontId::proportional(11.0),
                theme::TEXT_DIM,
            );
        } else if holding && matches!(state, ConnectionState::Connecting | ConnectionState::Reconnecting) {
            // The same wait without a stream to name: a channel that was parked
            // and is being opened again holds the last picture it had, and says
            // nothing about it - a still picture with no reason given, which
            // reads as a camera that has stopped rather than one being fetched.
            let width = (panel.size.x - theme::space::L).clamp(120.0, 430.0);
            let band = Rect::from_center_size(centre, vec2(width, 34.0));
            panel.fill(band, Color32::from_black_alpha(205));
            panel.spinner(band.left_center() + vec2(22.0, 0.0), 10.0, tile.time, theme::FOCUS);
            panel.text(
                band.left_center() + vec2(42.0, 0.0),
                Align2::LEFT_CENTER,
                monitor_i18n::tr(state.label()),
                FontId::proportional(13.0),
                theme::FOCUS,
            );
        }
    }
}

/// Paints one cell and reports the user interaction.
pub fn paint(ui: &mut Ui, rect: Rect, tile: &Tile<'_>) -> Response {
    // Clickable and draggable, but deliberately *not* focusable. egui walks the
    // focusable widgets with the four directions on its own, and a tile is not
    // one of them: on the wall it is a channel that moves, not a widget, and
    // leaving the focusable bit on would put every tile in egui's walk and set
    // the two navigations against each other.
    let sense = if tile.interactive { Sense::CLICK | Sense::DRAG } else { Sense::hover() };
    let response = ui.interact(rect, tile.id, sense);
    let painter = ui.painter_at(rect);
    let dim = |color: Color32| if tile.dim { color.gamma_multiply(0.5) } else { color };

    // What a tile is, is its picture, drawn edge to edge: the line between two
    // tiles is the wall showing through the room the grid leaves around them,
    // so a tile paints no border of its own and keeps no inset. The only thing
    // over the picture is the on-screen display the settings panel asked for.
    // An empty cell is not a channel that failed: it says which place in the
    // camera list has no camera in it, quietly enough that a wall of them
    // still lets the pictures lead. See `empty_tile`.
    if tile.camera.is_none() {
        painter.rect_filled(rect, CornerRadius::ZERO, dim(theme::TILE_EMPTY));
        empty_tile(&painter, rect, tile.number, tile.dim);
        if tile.focused {
            ring(&painter, rect);
        }
        return response;
    }

    let body = rect;
    let tier = Tier::of(body.size());
    painter.rect_filled(body, CornerRadius::ZERO, dim(theme::TILE_CANVAS));

    // Body: the picture where there is one, and whatever the state has to say
    // where there is not. Both halves ask the same question about the picture,
    // because the answer decides whether a panel is drawn over it or instead of
    // it. See `state_layer`, which is also the copy the magnified picture's own
    // layer draws.
    let state = tile.channel.map(|channel| channel.state).unwrap_or(ConnectionState::Idle);
    if matches!(
        state,
        ConnectionState::Streaming | ConnectionState::Stalled | ConnectionState::Finished
    ) || holds_last_picture(state, tile.recording.is_some(), tile.video.is_some())
    {
        live_canvas(&painter, body, tile, tier);
    }
    // A magnified picture is letterboxed inside its tile: the wait for a first
    // frame belongs over the picture's box, not over the whole tile with its
    // bars. See `Tile::state_frame`.
    state_layer(&painter, tile.state_frame.unwrap_or(body), tile, state);

    // The on-screen display, in the corners the settings panel chose. It goes
    // over whatever the state left on the tile, so that a stream that failed
    // still says which camera it is. When the picture is turned sideways the
    // OSD corners trade places, but the text still lives on the whole tile.
    //
    // Not while the picture is scanned out of a surface of its own: those
    // corners are this wall's, drawn where the *tile* is, and the picture is
    // narrower than the tile as soon as it is not stretched. The wall is under
    // the picture, so the copy used to be covered by it and never seen - with
    // the picture fitted it shows in the bands, twice over, beside the copy the
    // overlay draws in the picture's own corners. See `draw_overlay_only`,
    // which is that copy.
    if !tile.on_video_layer {
        osd(&painter, body, tile);
    }

    // And the ring, which is on the whole tile rather than on the picture - a
    // cursor for the remote, not part of the picture's own frame.
    //
    // Not on the same path the corners just came off: a letterboxed picture
    // covers the middle of this tile's top and bottom edges, so the ring drawn
    // here arrives on screen as two sides and two stubs. The overlay is above
    // the picture and draws the whole rectangle; see `draw_overlay_only`. Only
    // the copy that can be seen is worth painting, and leaving this one out is
    // also what lets the compositor drop the wall's frame entirely.
    if tile.focused && !tile.on_video_layer {
        ring(&painter, rect);
    }

    response
}

/// Draws the four corners of a tile's on-screen display.
///
/// Public because the magnified viewport is painted twice: by the wall, which is
/// under the picture, and by the strip over it. The corners are the same answer
/// either way, and this is the one place that knows what they say.
pub(crate) fn osd(painter: &egui::Painter, body: Rect, tile: &Tile<'_>) {
    let ctx = painter.ctx();
    let ppp = ctx.pixels_per_point();
    let screen_min = ctx.screen_rect().size().min_elem() * ppp;
    let metrics = OsdMetrics::of(body, ppp, screen_min);
    // A sideways picture turns its corners with it: a 90° clockwise turn
    // maps left-top to right-top, right-top to right-bottom, and so on.
    let corners = if tile.rotated {
        [
            (tile.osd.top_left, Align2::RIGHT_TOP),
            (tile.osd.top_right, Align2::RIGHT_BOTTOM),
            (tile.osd.bottom_left, Align2::LEFT_TOP),
            (tile.osd.bottom_right, Align2::LEFT_BOTTOM),
        ]
    } else {
        [
            (tile.osd.top_left, Align2::LEFT_TOP),
            (tile.osd.top_right, Align2::RIGHT_TOP),
            (tile.osd.bottom_left, Align2::LEFT_BOTTOM),
            (tile.osd.bottom_right, Align2::RIGHT_BOTTOM),
        ]
    };
    for (item, align) in corners {
        let lines = osd_lines(item, tile);
        if !lines.is_empty() {
            let scale = match item {
                OsdItem::Name | OsdItem::NumberName => NAME_SCALE,
                _ => MEASURE_SCALE,
            };
            if tile.rotated {
                osd_corner_rotated(painter, body, align, tile.dim, &lines, &metrics, scale);
            } else {
                osd_corner(painter, body, align, tile.dim, &lines, &metrics, scale);
            }
        }
    }
}

/// Text scale of a name, against the size the tile itself asks for.
const NAME_SCALE: f32 = 1.2;
/// Text scale of everything that is a measurement rather than a name.
const MEASURE_SCALE: f32 = 0.8;

/// Sizes of a tile's on-screen display, taken from the tile itself.
///
/// A wall is watched at every scale, from a single channel filling a television
/// to sixteen cells on a phone: one size of text cannot serve both, and the
/// display is the first thing to overrun a small cell. Everything scales with
/// the tile's shorter side, capped at the size it has on a full tile so that a
/// large screen does not end up with text across half the picture.
struct OsdMetrics {
    font: f32,
    /// Distance kept from the tile's edge.
    inset: f32,
}

impl OsdMetrics {
    fn of(body: Rect, ppp: f32, screen_min: f32) -> Self {
        let min = body.width().min(body.height()) * ppp;
        let f = (screen_min / 1080.0).max(1.0);
        Self {
            font: (min * 0.045).clamp(7.0 * f, 28.0 * f) / ppp,
            inset: (min * 0.0125).clamp(1.0 * f, 10.0 * f) / ppp,
        }
    }
}

/// One line of a tile's on-screen display.
struct OsdLine {
    /// The mark drawn before the text, in a colour of its own.
    mark: Option<OsdMark>,
    text: String,
}

/// The mark that leads a line of a tile's on-screen display.
///
/// One place, two questions. A dot is the channel's state - whether the picture
/// is moving is the one thing a wall of still images cannot say about itself -
/// and a triangle is a recording being played, which is not a state of the
/// stream at all but a different kind of picture. The bars are that recording
/// held still: the same picture, doing the other thing.
#[derive(Clone, Copy)]
enum OsdMark {
    Dot(Color32),
    Play(Color32),
    Pause(Color32),
    /// A live dot followed by a recording square: the state of the stream and
    /// whether the camera is being recorded, in one leading mark.
    ///
    /// `record` is `None` for a camera with no Frigate origin, which draws only
    /// the dot. Some red means recording; some grey means no segment was found
    /// or the box could not be asked. Keeping them in one mark means the two
    /// glyphs share the leading space that `dot_lead` reserves.
    LiveRecord {
        live: Color32,
        record: Option<Color32>,
    },
}

/// What one corner of a tile shows, in the order its lines are drawn.
fn osd_lines(item: OsdItem, tile: &Tile<'_>) -> Vec<OsdLine> {
    let Some(camera) = tile.camera else {
        return Vec::new();
    };
    let channel = tile.channel;
    let hardware = if channel.is_some_and(|channel| channel.hardware) {
        monitor_i18n::tr("decode-hw")
    } else {
        monitor_i18n::tr("decode-sw")
    };
    let codec = || OsdLine { mark: None, text: format!("{} {}", codec_name(channel), kbps_text(channel)) };
    let fps = || OsdLine { mark: None, text: format!("{} {}", hardware, fps_text(channel)) };
    let format = || OsdLine {
        mark: None,
        text: match channel.and_then(|channel| channel.width.zip(channel.height)) {
            Some((width, height)) => format!("{}x{} {}", width, height, monitor_i18n::tr(tile.aspect.label())),
            None => format!("?x? {}", monitor_i18n::tr(tile.aspect.label())),
        },
    };
    // The connection the channel pulls over, then the address it is pulling -
    // the mode the switch is on, and the url that follows it. The address is
    // masked the way the settings row masks it, so a password or a stream key
    // never reaches the picture, and shortened to the room a corner has.
    //
    // A recording is pulled from somewhere else, and this is the corner that
    // says so: the transport is the web the server answers on - `https` reads
    // `HTTPS`, because the port a viewer logged in against is not the same one
    // as the open one - and the address is that server's api for this camera,
    // without its scheme, since the word before it is already the scheme.
    let transport = || OsdLine {
        mark: None,
        text: match tile.recording {
            Some(recording) => recording_address(recording.origin),
            None => format!(
                "{} {}",
                camera.connection_label(),
                theme::truncate(
                    &camera.masked_uri(channel.and_then(|channel| channel.stream).unwrap_or(StreamKind::Main)),
                    34
                )
            ),
        },
    };
    match item {
        OsdItem::Off => Vec::new(),
        OsdItem::Name => vec![OsdLine { mark: None, text: camera.short_label(24) }],
        OsdItem::NumberName => vec![OsdLine {
            mark: None,
            text: match tile.index {
                Some(index) => format!("{} {}", index + 1, camera.short_label(22)),
                None => camera.short_label(24),
            },
        }],
        OsdItem::Stream => vec![stream_line(tile.recording.as_ref(), channel)],
        OsdItem::Codec => vec![codec()],
        OsdItem::Fps => vec![fps()],
        OsdItem::Format => vec![format()],
        OsdItem::Transport => vec![transport()],
        OsdItem::DateTime => {
            // A recording is drawn in the hours it happened in, not in these:
            // the corner says which moment the picture is, and for a live
            // stream that is now. For a recording it is the moment its frame
            // is of - or the moment being fetched, until a frame arrives, so
            // that a seek does not read as "now" for the second it takes.
            // The zone belongs to a Frigate box, so only a camera that came
            // from one reads its clock that way: the corner then agrees with
            // the camera's own printed time even from another timezone. A
            // camera reached over ONVIF carries its own wall clock instead,
            // read once from the device and advanced with the client's UTC;
            // other direct cameras keep the client's own clock. A frame being
            // played is a Frigate recording whatever the tile says.
            let moment = match tile.clock {
                Some(at) => monitor_core::blackout::recording_at(at as i64),
                None if camera.frigate.is_some() => monitor_core::blackout::recording_now(),
                None if camera.origin == CameraOrigin::Onvif => {
                    // Until the device has answered once there is no wall
                    // clock to show. A corner with the client's own time is
                    // better than one with no time at all while the first
                    // request is in flight; after that the camera's clock is
                    // kept even when a later refresh fails.
                    monitor_core::camera_clock::wall_now(&camera.id)
                        .or_else(monitor_core::blackout::local_now)
                }
                None => monitor_core::blackout::local_now(),
            };
            let Some(now) = moment else {
                return Vec::new();
            };
            vec![OsdLine {
                mark: None,
                text: format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                    now.year, now.month, now.day, now.hour, now.minute, now.second
                ),
            }]
        }
        OsdItem::Combined1 | OsdItem::Combined2 | OsdItem::Combined3 | OsdItem::Combined4 => {
            let slot = item.combined_slot().unwrap();
            let mut lines = Vec::new();
            for &atom in tile.combined[slot] {
                if atom.combined_slot().is_some() || atom == OsdItem::Off {
                    continue;
                }
                lines.extend(osd_lines(atom, tile));
            }
            lines
        }
    }
}

/// Whether a channel has measured a rate yet.
///
/// The first sample a session publishes names the codec and the size - they are
/// in the init segment, before any picture - and its rate is zero, because there
/// has been nothing to measure over. Printing that zero says the stream is not
/// moving, which is a different thing from not knowing yet, and a fresh
/// recording takes a while to get there: the login, the playlist and the first
/// fragment are all read before a picture exists, and the window that measures
/// the rate only closes two seconds after that.
///
/// So a rate is a dash until the channel has counted a frame, the way the codec
/// is a dash until the stream has described itself.
fn rate_measured(channel: Option<&ChannelUi>) -> bool {
    channel.is_some_and(|channel| channel.total_frames > 0)
}

/// The rate the stream arrives at, or a dash while there is none to report.
fn kbps_text(channel: Option<&ChannelUi>) -> String {
    match rate_measured(channel) {
        true => format!("{:.0}kbps", channel.map_or(0.0, |channel| channel.bitrate_kbps)),
        false => "—kbps".to_string(),
    }
}

/// The rate the pictures arrive at, or a dash while there is none to report.
fn fps_text(channel: Option<&ChannelUi>) -> String {
    match rate_measured(channel) {
        true => format!("{:.2}fps", channel.map_or(0.0, |channel| channel.fps)),
        false => "—fps".to_string(),
    }
}

/// The codec a tile names, uppercased.
///
/// The name is the camera's - it arrives in the stream's own description - and
/// so is its case, which is why it is normalised here: `h264` in one corner and
/// `H265` in the next would read as two conventions rather than one. Until the
/// stream has described itself there is nothing to name, and a dash says so,
/// the way the stream item does.
fn codec_name(channel: Option<&ChannelUi>) -> String {
    channel
        .and_then(|channel| channel.codec.as_deref())
        .map(str::to_ascii_uppercase)
        .unwrap_or_else(|| "—".to_string())
}

/// The line the stream item draws.
///
/// A dot is the picture moving - the one question a wall of still images cannot
/// answer from the images themselves - and it is coloured by the channel's
/// state. A recording is the other kind of picture and is drawn as one: a
/// triangle, the mark every player uses for "this is playing", and the word
/// that says what is playing. Which stream it was pulled as is not a question a
/// recording has an answer to - a recording is one stream, and it is the one
/// that was written down.
fn stream_line(recording: Option<&Recording<'_>>, channel: Option<&ChannelUi>) -> OsdLine {
    if let Some(recording) = recording {
        // The word does not change when the picture stops: it is still a
        // recording, and the mark is what says which of the two things it is
        // doing. The rate goes beside it, and only when it is not the normal
        // one - a corner that always says `1x` spends its width on the default.
        let mark = if recording.paused {
            OsdMark::Pause(theme::ACCENT)
        } else {
            OsdMark::Play(theme::ACCENT)
        };
        let word = monitor_i18n::tr("osd-playback");
        let text = match recording.speed {
            Some(speed) => format!("{word} {speed}"),
            None => word,
        };
        return OsdLine { mark: Some(mark), text };
    }
    let Some(channel) = channel else {
        return OsdLine {
            mark: Some(OsdMark::Dot(theme::TEXT_DIM)),
            text: "—".to_string(),
        };
    };
    let live = match channel.state {
        ConnectionState::Streaming => theme::LIVE,
        ConnectionState::Stalled => theme::WARN,
        _ => theme::TEXT_DIM,
    };
    let text = channel
        .stream
        .map(|stream| monitor_i18n::tr(stream.tag()).to_string())
        .unwrap_or_else(|| "—".to_string());
    // A camera from Frigate carries a recording answer: red while it is being
    // recorded, grey when nothing was found or the box could not be asked.
    // One with no Frigate origin carries none and draws no square at all.
    let record = channel
        .recording
        .map(|active| if active { theme::ERROR } else { theme::TEXT_DIM });
    OsdLine {
        mark: Some(OsdMark::LiveRecord { live, record }),
        text,
    }
}

/// The transport item's words for a recording: the web the server answers on,
/// and the api this camera's segments are read from.
///
/// The scheme is left off the address because the first word already is it, and
/// the room a corner has goes to the part that names the server instead.
fn recording_address(origin: &FrigateOrigin) -> String {
    format!(
        "{} {}",
        origin.transport_label(),
        theme::truncate(strip_scheme(&origin.masked_api_base()), 34)
    )
}

/// An address without the `scheme://` in front of it.
///
/// The transport word is drawn beside it and already names the scheme, so the
/// room a corner has is better spent on the part that says *which* server.
fn strip_scheme(url: &str) -> &str {
    url.split_once("://").map_or(url, |(_, rest)| rest)
}

/// Draws the mark that leads a line, turned by `angle` with the text it leads.
///
/// A dot is a circle and does not care which way it is turned; a triangle and a
/// pair of bars do, and on a picture drawn sideways they point along the line
/// they begin rather than across it.
///
/// The three are the same size: the play triangle is as tall as the dot is wide
/// and the pause bars are as tall as that too, so the mark does not change
/// weight when a recording is paused. What differs is how much of that box they
/// fill, which is the nature of the shapes - a circle fills all of it, a triangle
/// and two bars rather less.
fn draw_mark(painter: &egui::Painter, at: egui::Pos2, radius: f32, mark: OsdMark, angle: f32, toward_text: f32) {
    let (sin, cos) = angle.sin_cos();
    let turn = |offset: Vec2| vec2(offset.x * cos - offset.y * sin, offset.x * sin + offset.y * cos);
    match mark {
        OsdMark::Dot(colour) => {
            painter.circle_filled(at, radius, colour);
        }
        OsdMark::Play(colour) => {
            let r = radius;
            let corners = [vec2(-r * 0.85, -r), vec2(r * 0.85, 0.0), vec2(-r * 0.85, r)];
            painter.add(egui::Shape::convex_polygon(
                corners.map(|offset| at + turn(offset)).to_vec(),
                colour,
                Stroke::NONE,
            ));
        }
        OsdMark::Pause(colour) => {
            // Two bars as tall as the dot is wide, a bar and a gap apart, with
            // the pair centred on the same point the dot would be.
            let r = radius;
            let (bar, gap) = (r * 0.55, r * 0.4);
            for side in [-1.0, 1.0] {
                let centre = at + turn(vec2(side * (bar + gap) * 0.5, 0.0));
                let rect = Rect::from_center_size(centre, vec2(bar, r * 2.0));
                painter.rect_filled(rect, CornerRadius::same((bar * 0.25) as u8), colour);
            }
        }
        OsdMark::LiveRecord { live, record } => {
            let r = radius;
            painter.circle_filled(at, r, live);
            if let Some(colour) = record {
                // A rounded square the same height as the dot, set just past
                // it on the way to the text. `toward_text` is +1 for a left or
                // top corner and -1 for a right or bottom one, so the square
                // always sits between the dot and the words - mirroring the
                // corner instead of hanging off its outer edge. `turn` carries
                // the whole pair through a rotated corner.
                let centre = at + turn(vec2(r * 2.4 * toward_text, 0.0));
                let side = r * 1.8;
                let rect = Rect::from_center_size(centre, vec2(side, side));
                painter.rect_filled(rect, CornerRadius::same((r * 0.4) as u8), colour);
            }
        }
    }
}

/// The room a corner's leading marks need, in points.
///
/// The dot sits at a fixed spot near the corner; `dot_lead` only moves the
/// text. One dot needs `size * 1.15`, which leaves a gap of `0.39size` between
/// its edge and the words. A second glyph (the recording square) occupies
/// `2.4r` from the dot's centre plus its own half width, so the text needs
/// `size * 1.84` to keep that very same `0.39size` gap - no more. Making this
/// wider pushed the dot away from the corner and left an uneven gap.
fn mark_lead(lines: &[OsdLine], size: f32) -> f32 {
    let wide = lines.iter().any(|line| matches!(line.mark, Some(OsdMark::LiveRecord { record: Some(_), .. })));
    let any = lines.iter().any(|line| line.mark.is_some());
    if wide { size * 1.84 } else if any { size * 1.15 } else { 0.0 }
}

/// Where the leading dot is anchored, measured from its corner.
///
/// Fixed, unlike [`mark_lead`]: adding the recording square must not shove the
/// dot away from the edge. A turned corner anchors half a `1.15` lead in, a
/// straight one two fifths of it - the same spots the plain dot has always
/// used, so a single dot looks exactly as it did before.
const fn dot_anchor(size: f32, turned: bool) -> f32 {
    if turned { size * 1.15 * 0.5 } else { size * 1.15 * 0.4 }
}

/// Where the ink of a line sits, measured from the top of its galley.
///
/// Not the middle of the box. A line box is the font's ascent and descent, and
/// the ink inside it is not centred in it: a hanzi fills the box, while
/// `Playback` hangs from its capitals down to a descender. A mark placed at the
/// box's middle therefore sits low beside Chinese and looks right beside
/// English - a difference only one of the two languages ever sees, which is why
/// it went unnoticed for so long.
///
/// Every glyph carries the rectangle its ink is drawn in (`uv_rect`), so this is
/// the union of them. A space has no ink and is skipped; a line with nothing
/// drawn at all has none, and the caller falls back to the middle of the box.
fn ink_centre(galley: &egui::Galley) -> Option<f32> {
    let mut ink: Option<Rect> = None;
    for row in &galley.rows {
        for glyph in &row.row.glyphs {
            if glyph.uv_rect.is_nothing() {
                continue;
            }
            let top_left = row.pos + glyph.pos.to_vec2() + glyph.uv_rect.offset;
            let rect = Rect::from_min_size(top_left, glyph.uv_rect.size);
            ink = Some(ink.map_or(rect, |ink| ink.union(rect)));
        }
    }
    ink.map(|ink| ink.center().y)
}

/// Draws one corner's lines, growing away from the corner they belong to.
fn osd_corner(painter: &egui::Painter, body: Rect, align: Align2, dim: bool, lines: &[OsdLine], m: &OsdMetrics, scale: f32) {
    let size = m.font * scale;
    let font = FontId::monospace(size);
    // Leading and padding follow the text they belong to, so a scaled line
    // keeps the proportions of an unscaled one.
    let line = size * 1.25;
    let pad = vec2(size * 0.35, size * 0.22);
    let color = if dim { theme::TEXT.gamma_multiply(0.5) } else { theme::TEXT };
    let left = matches!(align, Align2::LEFT_TOP | Align2::LEFT_BOTTOM);
    let top = matches!(align, Align2::LEFT_TOP | Align2::RIGHT_TOP);
    let anchor = if left { Align2::LEFT_TOP } else { Align2::RIGHT_TOP };
    let corner = egui::pos2(
        if left { body.left() + m.inset } else { body.right() - m.inset },
        if top { body.top() + m.inset } else { body.bottom() - m.inset },
    );

    // The backdrop has to be the size of the text it sits behind, and how wide
    // a line is only the font knows: every line is laid out once to measure it,
    // and the room a leading dot takes is added to whichever corner has one.
    // The same layout says where the ink of the line sits, which is where the
    // mark goes - see [`ink_centre`].
    let dot_lead = mark_lead(lines, size);
    let galleys: Vec<_> = lines
        .iter()
        .map(|line| painter.layout_no_wrap(line.text.clone(), font.clone(), color))
        .collect();
    let text_width = galleys.iter().map(|galley| galley.size().x).fold(0.0_f32, f32::max);
    let width = text_width + dot_lead;
    let height = lines.len() as f32 * line;

    // Anchored at its corner: the block hangs below the top edge or above the
    // bottom one, so the corner keeps its place whatever the tile measures.
    let (x0, y0) = if left {
        (corner.x, if top { corner.y } else { corner.y - height })
    } else {
        (corner.x - width, if top { corner.y } else { corner.y - height })
    };
    let block = Rect::from_min_size(egui::pos2(x0, y0), vec2(width, height));
    let backdrop = if dim { theme::OSD_BACKDROP.gamma_multiply(0.5) } else { theme::OSD_BACKDROP };
    painter.rect_filled(block.expand2(pad).intersect(body), CornerRadius::same(theme::radius::S), backdrop);

    for (row, entry) in lines.iter().enumerate() {
        // The lines of a bottom corner stack upwards from the edge, so the
        // first one keeps the corner and the rest grow into the picture.
        let y = if top { corner.y + row as f32 * line } else { corner.y - (row as f32 + 1.0) * line };
        let mut x = corner.x;
        if let Some(mark) = entry.mark {
            let lead = if left { dot_lead } else { -dot_lead };
            let centre = ink_centre(&galleys[row]).unwrap_or(line * 0.5);
            let anchor = dot_anchor(size, false);
            let at = egui::pos2(x + if left { anchor } else { -anchor }, y + centre);
            draw_mark(painter, at, (size * 0.3).max(2.0), mark, 0.0, if left { 1.0 } else { -1.0 });
            x += lead;
        }
        outlined_text(painter, egui::pos2(x, y), anchor, &entry.text, font.clone(), color);
    }
}

/// Text over a picture, with a dark edge so it stays readable on anything.
fn outlined_text(
    painter: &egui::Painter,
    pos: egui::Pos2,
    align: Align2,
    text: &str,
    font: FontId,
    color: Color32,
) {
    let edge = Color32::from_black_alpha(190);
    for offset in [vec2(-1.0, 0.0), vec2(1.0, 0.0), vec2(0.0, -1.0), vec2(0.0, 1.0)] {
        painter.text(pos + offset, align, text, font.clone(), edge);
    }
    painter.text(pos, align, text, font, color);
}

/// [`outlined_text`] for a picture turned sideways: the text is rotated `angle`
/// radians clockwise, drawn via [`TextShape`] because [`Painter::text`] does not
/// expose the `angle` field.
fn outlined_rotated_text(
    painter: &egui::Painter,
    pos: egui::Pos2,
    angle: f32,
    text: &str,
    font: FontId,
    color: Color32,
) {
    let edge = Color32::from_black_alpha(190);
    for offset in [vec2(-1.0, 0.0), vec2(1.0, 0.0), vec2(0.0, -1.0), vec2(0.0, 1.0)] {
        let galley = painter.layout_no_wrap(text.to_string(), font.clone(), edge);
        painter.add(TextShape::new(pos + offset, galley, edge).with_angle(angle));
    }
    let galley = painter.layout_no_wrap(text.to_string(), font, color);
    painter.add(TextShape::new(pos, galley, color).with_angle(angle));
}

/// [`osd_corner`] for a picture turned sideways. The text is rotated 90°
/// clockwise and the lines stack horizontally instead of vertically. A
/// rotated line at `pos` occupies `(pos.x - text_h, pos.y)` to
/// `(pos.x, pos.y + text_w)` on screen — it reads top-to-bottom, extending
/// left from `pos.x` and down from `pos.y`.
fn osd_corner_rotated(
    painter: &egui::Painter,
    body: Rect,
    align: Align2,
    dim: bool,
    lines: &[OsdLine],
    m: &OsdMetrics,
    scale: f32,
) {
    let size = m.font * scale;
    let font = FontId::monospace(size);
    let line = size * 1.25;
    let pad = vec2(size * 0.35, size * 0.22);
    let color = if dim { theme::TEXT.gamma_multiply(0.5) } else { theme::TEXT };
    let left = matches!(align, Align2::LEFT_TOP | Align2::LEFT_BOTTOM);
    let top = matches!(align, Align2::LEFT_TOP | Align2::RIGHT_TOP);
    let corner = egui::pos2(
        if left { body.left() + m.inset } else { body.right() - m.inset },
        if top { body.top() + m.inset } else { body.bottom() - m.inset },
    );

    let dot_lead = mark_lead(lines, size);
    let galleys: Vec<_> = lines
        .iter()
        .map(|entry| painter.layout_no_wrap(entry.text.clone(), font.clone(), color))
        .collect();
    let max_text_width = galleys.iter().map(|g| g.size().x).fold(0.0_f32, f32::max);

    // Rotated 90° CW: the original block's width and height trade places.
    let block_w = lines.len() as f32 * line;
    let block_h = max_text_width + dot_lead;
    let (x0, y0) = if left {
        (corner.x, if top { corner.y } else { corner.y - block_h })
    } else {
        (corner.x - block_w, if top { corner.y } else { corner.y - block_h })
    };
    let block = Rect::from_min_size(egui::pos2(x0, y0), vec2(block_w, block_h));
    let backdrop = if dim { theme::OSD_BACKDROP.gamma_multiply(0.5) } else { theme::OSD_BACKDROP };
    painter.rect_filled(block.expand2(pad).intersect(body), CornerRadius::same(theme::radius::S), backdrop);

    let angle = std::f32::consts::FRAC_PI_2;
    for (row, entry) in lines.iter().enumerate() {
        let text_w = galleys[row].size().x;
        let text_h = galleys[row].size().y;

        // Lines stack horizontally away from the corner.  A rotated line at
        // `pos` extends left to `pos.x - text_h` and down to `pos.y + text_w`,
        // so left corners offset by `text_h` to put the left edge at the corner.
        let pos = if left {
            egui::pos2(corner.x + row as f32 * line + text_h, if top { corner.y } else { corner.y - text_w })
        } else {
            egui::pos2(corner.x - row as f32 * line, if top { corner.y } else { corner.y - text_w })
        };

        // A leading dot sits between the corner and the text; the text shifts
        // away from the corner to make room for it.
        let pos = if entry.mark.is_some() {
            egui::pos2(pos.x, pos.y + if top { dot_lead } else { -dot_lead })
        } else {
            pos
        };
        if let Some(mark) = entry.mark {
            // The line's own height runs across the screen here, so the mark is
            // centred on the ink along x: `pos` is the text's top-left in its
            // turned frame, and the ink sits that far left of it.
            let centre = ink_centre(&galleys[row]).unwrap_or(text_h * 0.5);
            let dot_x = pos.x - centre;
            let anchor = dot_anchor(size, true);
            let dot_y = if top { corner.y + anchor } else { corner.y - anchor };
            let at = egui::pos2(dot_x, dot_y);
            draw_mark(painter, at, (size * 0.3).max(2.0), mark, std::f32::consts::FRAC_PI_2, if top { 1.0 } else { -1.0 });
        }

        outlined_rotated_text(painter, pos, angle, &entry.text, font.clone(), color);
    }
}

/// Whether a channel that is not streaming keeps the picture it already has.
///
/// The one case this is for is a recording being seeked. A seek replaces the
/// channel, so the new one reports what a live stream reports when it has
/// nothing to show - and it has something: the window being left is still on
/// screen, and the next one is a request away. Covering it with the pending
/// canvas turns every drag into a black frame with a spinner on it.
///
/// Only the first attempt holds it. `Reconnecting` is an attempt that failed,
/// and a seek that fails has to say so rather than leave the viewer looking at
/// a picture that is not moving for a reason nobody named. A channel that has
/// never drawn anything has nothing to keep either, and a live stream that
/// dropped is saying something the viewer should see.
fn holds_last_picture(state: ConnectionState, recording: bool, has_picture: bool) -> bool {
    if !has_picture {
        return false;
    }
    match state {
        // A picture that is on screen and a request behind it: a recording
        // being seeked, or a channel switching streams.
        ConnectionState::Connecting => true,
        // A live stream that was cut keeps its last picture while it comes
        // back. The corner already says it is reconnecting, and a panel over
        // the picture says the same thing worse - the viewer loses the picture
        // they had in exchange for nothing. A recording is the exception: a
        // seek that fails has to say so rather than leave a still picture
        // sitting there with no explanation.
        ConnectionState::Reconnecting => !recording,
        _ => false,
    }
}

/// Paints the newest decoded pictures of a live channel, or a placeholder while
/// the first one is on its way.
fn live_canvas(painter: &egui::Painter, rect: Rect, tile: &Tile<'_>, tier: Tier) {
    // The picture is already on the screen, scanned out of the activity's own
    // surface under this window: painting the canvas colour here would cover it,
    // and painting the texture would be the very copy the layer exists to avoid.
    // What is drawn on top of this tile - its corners, its ring - still goes on
    // above the picture, which is the point of putting the layer underneath.
    if tile.on_video_layer {
        return;
    }
    painter.rect_filled(rect, CornerRadius::ZERO, theme::CANVAS);

    let Some(surface) = tile.video else {
        waiting_for_video(painter, rect, tier);
        return;
    };

    // Where the picture lands depends on the tile's display mode: see
    // [`fitted`] for the shapes, and why the default distorts nothing. What of
    // the picture is shown depends on whether this is the magnified view and how
    // far it has been pushed in: every other tile shows it whole.
    let size = surface.size;
    if size.x > 0.0 && size.y > 0.0 {
        let whole = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        let window = tile.picture_zoom.map_or(whole, PictureZoom::window);
        // While a Main stream is opening, the only picture the wall has is
        // the last Sub frame, held over from whichever stream was showing
        // before: the magnified viewport stepping to the next camera, the
        // first step into magnification, or a grid tile promoted to Main.
        // On most cameras that 640x480 texture holds a 16:9 picture squeezed
        // into 4:3, so it has to be pulled back out to the shape the main
        // frame will have; on a camera whose main stream is itself 4:3 it is
        // already right and must be left alone.
        //
        // The *whole* texture is sampled into that box. Cropping it to the new
        // shape would instead throw away a quarter of the picture and enlarge
        // what is still deformed.
        //
        // Where it goes is the fit's answer. `Stretch` and the fixed ratios
        // never read the source size, so a waiting Sub frame is stretched
        // whole into the fit's box from its very first frame: no main-stream
        // size, and no waiting state, is needed there. `Original` is the one
        // fit that takes its shape from the stream, and the only one with a
        // gap - until the Main session reports its size, the wall cannot know
        // the box its first frame will land in. What it does know is the size
        // the Main session last reported, kept on the channel after it goes
        // back to Sub; the channel's current `width`/`height` describe the
        // Sub frame still on screen and would say 640x480.
        //
        // A live grid tile, a turned picture and a device whose frames come
        // back as bytes keep their own rules.
        let shape = if tile.aspect == TileAspect::Original && !tile.rotated {
            let waiting = !tile.on_video_layer
                && (tile.picture_zoom.is_some()
                    || tile.channel.is_some_and(holds_sub_while_main_opens));
            if waiting {
                tile.channel
                    .and_then(|channel| channel.main_size)
                    .and_then(|(width, height)| {
                        waiting_main_shape(size, vec2(width as f32, height as f32))
                    })
                    .unwrap_or(size)
            } else {
                size
            }
        } else {
            size
        };
        let dest = picture_area(shape, rect, tile.aspect, tile.rotated);
        if tile.rotated {
            turned_canvas(painter, dest, window, surface);
        } else {
            painter.image(surface.id, dest, window, Color32::WHITE);
        }
    }
}

/// Whether this channel is showing the last Sub frame while a Main stream
/// opens, whichever tile asked for it. The magnified viewport always is - it
/// is the wall's one Main consumer - but a grid tile can be promoted to Main
/// too, and that switch has to be treated the same way: `switching_from`
/// names the stream being left, and a Main session that has not counted a
/// frame yet is still waiting for its first picture.
fn holds_sub_while_main_opens(channel: &ChannelUi) -> bool {
    channel.switching_from == Some(StreamKind::Sub)
        || (channel.stream == Some(StreamKind::Main) && channel.total_frames == 0)
}

/// The shape a tile should be laid out for while its main stream is
/// opening: the main stream's shape, when the held Sub texture has another
/// one, so the whole texture is stretched back into the box the main frame
/// will use. `None` means the two already agree - a 4:3 camera, or a
/// byte-buffer device whose texture is a main frame - and the texture keeps
/// its own box.
fn waiting_main_shape(texture: Vec2, main: Vec2) -> Option<Vec2> {
    if texture.x <= 0.0 || texture.y <= 0.0 || main.x <= 0.0 || main.y <= 0.0 {
        return None;
    }
    ((texture.x / texture.y - main.x / main.y).abs() > 0.01).then_some(main)
}

/// Draws the video rotated 90° clockwise. The source dimensions swap, a fixed
/// aspect ratio inverts, and the four corners are mapped to a [`Mesh`] so the
/// texture is sampled sideways without distorting it. `dest` is where the
/// picture was placed by [`picture_area`], and `window` the part of the source
/// the tile shows - all of it, unless the magnified view has been pushed in.
fn turned_canvas(painter: &egui::Painter, dest: Rect, window: Rect, surface: VideoSurface) {
    let uv = turned_corners(window);
    let mut mesh = Mesh::with_texture(surface.id);
    mesh.vertices = vec![
        Vertex { pos: dest.left_top(), uv: uv[0], color: Color32::WHITE },
        Vertex { pos: dest.right_top(), uv: uv[1], color: Color32::WHITE },
        Vertex { pos: dest.right_bottom(), uv: uv[2], color: Color32::WHITE },
        Vertex { pos: dest.left_bottom(), uv: uv[3], color: Color32::WHITE },
    ];
    mesh.indices = vec![0, 1, 2, 0, 2, 3];
    painter.add(Shape::Mesh(Arc::new(mesh)));
}

/// The texture coordinates the turned canvas puts on the four corners of a
/// source window, in its order: left-top, right-top, right-bottom, left-bottom.
///
/// A picture drawn sideways is sampled sideways - what the tile shows of the
/// source runs along the texture the other way - so its window turns with it:
/// the part of the picture that is further down lies further along the texture,
/// and the part further left lies further down it. The whole window is what that
/// canvas was written with, so a picture nobody has pushed in is drawn exactly
/// as it was before there was a window at all.
fn turned_corners(window: Rect) -> [egui::Pos2; 4] {
    let min = window.min;
    let max = window.max;
    [
        egui::pos2(min.y, 1.0 - min.x),
        egui::pos2(min.y, 1.0 - max.x),
        egui::pos2(max.y, 1.0 - max.x),
        egui::pos2(max.y, 1.0 - min.x),
    ]
}

/// Where a picture lands inside a tile: [`fitted`] or [`rotated_fitted`], by
/// whether the picture is drawn sideways.
///
/// The tile's own rectangle, the picture's size and the display mode it is fitted
/// by are all it needs, and it is what the painting and a gesture that pushes the
/// picture in both measure against - the gesture because it is aimed where the
/// fingers are, and the fingers are over this rectangle.
pub fn picture_area(size: Vec2, tile: Rect, aspect: TileAspect, rotated: bool) -> Rect {
    if rotated {
        rotated_fitted(size, tile, aspect)
    } else {
        fitted(size, tile, aspect)
    }
}

/// [`fitted`] for a picture turned sideways: the source width and height
/// trade places, and a fixed ratio is inverted.
fn rotated_fitted(source: Vec2, tile: Rect, aspect: TileAspect) -> Rect {
    let rotated_source = vec2(source.y, source.x);
    match aspect.ratio() {
        Some(ratio) => {
            let ratio = 1.0 / ratio;
            let (width, height) = if tile.width() / tile.height() > ratio {
                (tile.height() * ratio, tile.height())
            } else {
                (tile.width(), tile.width() / ratio)
            };
            Rect::from_center_size(tile.center(), vec2(width, height))
        }
        None if aspect == TileAspect::Stretch => tile,
        None => {
            let scale = (tile.width() / rotated_source.x).min(tile.height() / rotated_source.y);
            Rect::from_center_size(tile.center(), rotated_source * scale)
        }
    }
}

/// Where a picture lands inside its tile, for the tile's display mode.
///
/// `Original` keeps the shape the stream sends - nothing is distorted, and the
/// bands left over are the price of a wall whose cameras do not all agree on a
/// shape. `Stretch` fills the tile whole. A fixed ratio gives the picture that
/// shape, stretched into it wherever the two disagree.
///
/// `source` is the decoded picture's size; the caller checks it is not empty.
fn fitted(source: Vec2, tile: Rect, aspect: TileAspect) -> Rect {
    match aspect.ratio() {
        Some(ratio) => {
            let (width, height) = if tile.width() / tile.height() > ratio {
                (tile.height() * ratio, tile.height())
            } else {
                (tile.width(), tile.width() / ratio)
            };
            Rect::from_center_size(tile.center(), vec2(width, height))
        }
        None if aspect == TileAspect::Stretch => tile,
        None => {
            let scale = (tile.width() / source.x).min(tile.height() / source.y);
            Rect::from_center_size(tile.center(), source * scale)
        }
    }
}

/// Placeholder shown between `PLAY` and the first decoded picture.
///
/// Cameras answer `PLAY` first and only then send an IDR preceded by its
/// parameter sets, which on a low bandwidth link can take a moment; a static
/// icon is a truthful state, unlike an empty black tile.
fn waiting_for_video(painter: &egui::Painter, rect: Rect, tier: Tier) {
    let scale = (rect.width().min(rect.height()) * 0.22).clamp(16.0, 64.0);
    let icon = Rect::from_center_size(rect.center() - vec2(0.0, scale * 0.18), vec2(scale, scale * 0.72));
    painter.rect_stroke(icon, CornerRadius::ZERO, Stroke::new(2.0_f32, theme::TEXT_DIM.gamma_multiply(0.4)), StrokeKind::Inside);
    painter.circle_filled(icon.center(), scale * 0.18, theme::TEXT_DIM.gamma_multiply(0.3));

    if tier == Tier::Minimal {
        return;
    }
    painter.text(
        rect.center() + vec2(0.0, scale * 0.72),
        Align2::CENTER_CENTER,
        monitor_i18n::tr("grid-waiting-video"),
        FontId::monospace(12.0),
        theme::TEXT_DIM,
    );
}

/// The number a cell with no camera shows: its place in the whole camera list,
/// two digits so a 4x4 wall counts from 01 to 16 without the digits jumping
/// about. The count does not start over on a new page.
fn empty_cell_label(number: usize) -> String {
    format!("{:02}", number + 1)
}

/// The number is the one part of an empty cell meant to be read from a couch,
/// so it is larger than an OSD name by this fixed factor. Everything about how
/// it scales - the shorter side of the tile, the cap, the screen factor and
/// pixels-per-point - is the OSD's own measure; see `OsdMetrics::of`.
const EMPTY_NUMBER_SCALE: f32 = 3.0;

/// The wording is larger than an OSD name (`NAME_SCALE`): a name is read in
/// the corner of a moving picture, while this is all the cell has to say, and
/// it has to carry from across a room. It still rides the OSD's measure of the
/// tile rather than having a point size of its own.
const EMPTY_WORDING_SCALE: f32 = 1.6;

/// `osd_corner` spaces its lines by `1.25` of their size. Measured on the
/// number, that spread left too much air between the two lines of an empty
/// cell; three quarters of it reads as one label without crowding the digits.
const EMPTY_LEAD_SCALE: f32 = 1.25 * 0.75;

/// Both sizes of an empty cell's text, taken from the same measure the corner
/// display uses, so the two grow and shrink together with the tile instead of
/// each having a hard-coded point size.
fn empty_cell_font(metrics: &OsdMetrics) -> (f32, f32) {
    (metrics.font * EMPTY_NUMBER_SCALE, metrics.font * EMPTY_WORDING_SCALE)
}

/// Half the distance between the two lines, so the pair stays centred on the
/// cell. It follows the number - the larger of the two sizes - and therefore
/// keeps the same proportions however small the tile gets.
fn empty_cell_lead(number_size: f32) -> f32 {
    number_size * EMPTY_LEAD_SCALE * 0.5
}

/// Paints a cell with no camera configured: a reserved place in the camera
/// list, not a stream that went dark.
///
/// A black tile is what a broken channel looks like, and the wall already has
/// four louder states that say exactly what is wrong with a channel. This one
/// says nothing is wrong - there is simply no camera here - using the dimmest
/// text the theme has, a dashed outline rather than the camera icon of a stream
/// waiting for its first frame, and no motion at all. It stays out of
/// `state_layer`: an empty cell has no channel, no picture frame and no rotated
/// equivalent, and it never draws the on-screen display, which has no name to
/// show. Every colour goes through the page's dim so a page sliding out fades
/// as a whole.
///
/// Unlike a state panel it never drops a line as the cell shrinks: every empty
/// cell says the same two things, its global number and `grid-empty-slot`.
/// Both are sized by the OSD's own measure of the tile, so they shrink with the
/// corner text instead of holding a fixed point size that would overrun a
/// small cell. Their leading is a tightened fraction of the OSD's, so they
/// read as one label rather than two separate captions.
fn empty_tile(painter: &egui::Painter, rect: Rect, number: usize, dim: bool) {
    let tint = |color: Color32| if dim { color.gamma_multiply(0.5) } else { color };
    let frame = rect.shrink(rect.width().min(rect.height()) * 0.10);
    let corners = [
        frame.left_top(),
        frame.right_top(),
        frame.right_bottom(),
        frame.left_bottom(),
        frame.left_top(),
    ];
    for dash in Shape::dashed_line(&corners, Stroke::new(1.0_f32, tint(theme::TILE_BORDER)), 8.0, 6.0) {
        painter.add(dash);
    }

    let ctx = painter.ctx();
    let ppp = ctx.pixels_per_point();
    let screen_min = ctx.screen_rect().size().min_elem() * ppp;
    let metrics = OsdMetrics::of(rect, ppp, screen_min);
    let (number_size, wording_size) = empty_cell_font(&metrics);
    let lead = empty_cell_lead(number_size);
    let centre = frame.center();
    painter.text(
        centre - vec2(0.0, lead),
        Align2::CENTER_CENTER,
        empty_cell_label(number),
        FontId::monospace(number_size),
        tint(theme::TEXT_HINT),
    );
    painter.text(
        centre + vec2(0.0, lead),
        Align2::CENTER_CENTER,
        monitor_i18n::tr("grid-empty-slot"),
        FontId::monospace(wording_size),
        tint(theme::TEXT_HINT),
    );
}

pub(crate) fn ring(painter: &egui::Painter, rect: Rect) {
    painter.rect_stroke(rect, CornerRadius::ZERO, Stroke::new(theme::FOCUS_WIDTH, theme::FOCUS), StrokeKind::Inside);
}

/// Paints a rotating arc, the loading indicator used while (re)connecting.
pub fn spinner(painter: &egui::Painter, center: egui::Pos2, radius: f32, time: f64, color: Color32) {
    const STEPS: usize = 26;
    let start = (time * 2.6) as f32;
    let points: Vec<egui::Pos2> = (0..=STEPS)
        .map(|step| {
            let t = step as f32 / STEPS as f32;
            let angle = start + t * std::f32::consts::TAU * 0.8;
            center + vec2(angle.cos(), angle.sin()) * radius
        })
        .collect();
    painter.add(egui::Shape::line(points, Stroke::new(2.5_f32, color)));
}

/// Centered hint drawn when there is nothing to display.
pub fn empty_state(ui: &mut Ui, area: Rect, message: &str, hint: &str) {
    let painter = ui.painter_at(area);
    painter.text(area.center() - vec2(0.0, 12.0), Align2::CENTER_CENTER, message, FontId::proportional(19.0), theme::TEXT_DIM);
    painter.text(
        area.center() + vec2(0.0, 16.0),
        Align2::CENTER_CENTER,
        hint,
        FontId::proportional(13.0),
        theme::TEXT_DIM.gamma_multiply(0.75),
    );
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clamped_channel_mapping_leaves_the_last_pages_cells_empty() {
        // Five cameras in a 2x3 grid: the last page has one picture and five
        // empty cells. A swapped order maps a slot past the end to the last
        // camera, which must not turn those five holes into copies of it.
        let cells = page_cells_with(GridLayout::N6, 4, 5, |slot| slot.min(4));
        assert_eq!(cells, vec![Some(4), None, None, None, None, None]);

        // The identity mapping still fills every page up to the channel count.
        let full = page_cells_with(GridLayout::G2x2, 0, 5, |slot| slot);
        assert_eq!(full, vec![Some(0), Some(1), Some(2), Some(3)]);
    }

    #[test]
    fn diagnostic_text_names_every_failure_kind() {
        monitor_i18n::init("en", &[]);
        let cases = [
            (FailureKind::Auth, "rejected credentials"),
            (FailureKind::Empty, "nothing at this moment"),
            (FailureKind::Refused, "request refused"),
            (FailureKind::Timeout, "timed out"),
            (FailureKind::Unreachable, "unreachable"),
            (FailureKind::Protocol, "protocol error"),
            (FailureKind::Local, "not supported here"),
        ];
        for (kind, expected) in cases {
            let d = Diagnostic::Failed {
                failure: Failure { kind: Some(kind), text: "raw error text".to_string() },
            };
            assert_eq!(diagnostic_text(&d), expected, "a {kind:?} failure has a phrase of its own");
        }
    }

    #[test]
    fn diagnostic_text_names_the_kind_not_the_raw_error() {
        monitor_i18n::init("en", &[]);
        let raw = "network error: connect to 192.168.1.7:554 timed out";
        let d = Diagnostic::Failed {
            failure: Failure {
                kind: Some(FailureKind::Timeout),
                text: raw.to_string(),
            },
        };
        let text = diagnostic_text(&d);
        assert_eq!(text, "timed out");
        assert!(!text.contains("192.168.1.7"), "the tile names the kind, not the address");
    }

    #[test]
    fn diagnostic_text_joins_a_failure_with_its_modifier() {
        monitor_i18n::init("en", &[]);
        let failure = Failure {
            kind: Some(FailureKind::Unreachable),
            text: "connection refused".to_string(),
        };
        let retry = diagnostic_text(&Diagnostic::Reconnecting {
            failure: failure.clone(),
            milliseconds: 1000,
        });
        assert_eq!(retry, "unreachable | retry in 1000 ms");

        let gave_up = diagnostic_text(&Diagnostic::GaveUp {
            failure,
            attempts: 5,
        });
        assert_eq!(gave_up, "unreachable | gave up after 5 attempts");
    }

    #[test]
    fn diagnostic_text_covers_unclassified_and_fallback() {
        monitor_i18n::init("en", &[]);
        let unknown = Diagnostic::Failed {
            failure: Failure::unclassified("stream closed by peer"),
        };
        assert_eq!(diagnostic_text(&unknown), "connection failed");
        assert_eq!(
            diagnostic_text(&Diagnostic::RtspFallback { attempt: 2 }),
            "RTSP unreachable, trying MSE"
        );
        assert_eq!(diagnostic_text(&Diagnostic::NothingThere), "");
    }

    #[test]
    fn diagnostic_text_follows_the_active_language() {
        let langs = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../langs");
        monitor_i18n::init("zh-CN", &[langs]);
        let d = Diagnostic::Failed {
            failure: Failure {
                kind: Some(FailureKind::Auth),
                text: "401 Unauthorized".to_string(),
            },
        };
        assert_eq!(diagnostic_text(&d), "密码被拒绝");
        assert!(monitor_i18n::set_language("en"));
        assert_eq!(diagnostic_text(&d), "rejected credentials");
    }

    #[test]
    fn clean_view_drops_every_corner_label_and_nothing_else() {
        let osd = Osd {
            top_left: OsdItem::Name,
            top_right: OsdItem::Stream,
            bottom_left: OsdItem::Combined1,
            ..Osd::default()
        };
        // Both conditions are needed: bars hidden and the switch on.
        assert_eq!(clean_view_osd(osd, true, true), Osd::default());
        assert_eq!(clean_view_osd(osd, true, false), osd);
        assert_eq!(clean_view_osd(osd, false, true), osd);
        assert_eq!(clean_view_osd(osd, false, false), osd);
        // The source configuration is a Copy value and is left untouched: the
        // centre status panel is not in `Osd`, so it is unaffected by design.
        assert_eq!(osd.top_left, OsdItem::Name);
    }

    #[test]
    fn the_recording_square_keeps_the_same_gap_to_the_text_as_a_lone_dot() {
        let size = 10.0;
        let one = [OsdLine { mark: Some(OsdMark::Dot(theme::LIVE)), text: String::new() }];
        let two = [OsdLine {
            mark: Some(OsdMark::LiveRecord { live: theme::LIVE, record: Some(theme::ERROR) }),
            text: String::new(),
        }];
        let dot_r = size * 0.3;
        let square_half = dot_r * 1.8 * 0.5;
        // Text begins at the lead; the last glyph ends at the fixed dot anchor
        // plus, for the square, its offset and half width.
        let gap_one = mark_lead(&one, size) - (dot_anchor(size, false) + dot_r);
        let gap_two = mark_lead(&two, size)
            - (dot_anchor(size, false) + dot_r * 2.4 + square_half);
        assert!((gap_one - gap_two).abs() < 0.01, "both gaps must match: {gap_one} vs {gap_two}");
    }

    #[test]
    fn a_lone_dot_sits_at_the_same_anchor_with_or_without_a_square() {
        let size = 10.0;
        // The dot's anchor never moves when a square joins it, straight or turned.
        assert_eq!(dot_anchor(size, false), size * 1.15 * 0.4);
        assert_eq!(dot_anchor(size, true), size * 1.15 * 0.5);
    }

    /// The number keeps counting across pages: the second page of a 3x3 wall
    /// starts at 10, and a list past 99 keeps every digit.
    #[test]
    fn an_empty_cell_is_numbered_by_its_place_in_the_list() {
        assert_eq!(empty_cell_label(0), "01");
        assert_eq!(empty_cell_label(8), "09");
        assert_eq!(empty_cell_label(9), "10");
        assert_eq!(empty_cell_label(15), "16");
        assert_eq!(empty_cell_label(99), "100");
    }

    /// Both lines of an empty cell are sized by the OSD's own measure of the
    /// tile, not by point sizes of their own. Grow the tile and both grow with
    /// it; the wording is larger than an OSD name but still follows its scale.
    #[test]
    fn an_empty_cell_scales_its_text_like_the_osd() {
        let small = OsdMetrics::of(Rect::from_min_size(egui::Pos2::ZERO, vec2(320.0, 155.0)), 1.0, 1080.0);
        let large = OsdMetrics::of(Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 311.0)), 1.0, 1080.0);
        let (small_number, small_wording) = empty_cell_font(&small);
        let (large_number, large_wording) = empty_cell_font(&large);
        assert_eq!(small_wording, small.font * EMPTY_WORDING_SCALE);
        assert_eq!(large_wording, large.font * EMPTY_WORDING_SCALE);
        assert_eq!(small_number, small.font * EMPTY_NUMBER_SCALE);
        assert_eq!(large_number, large.font * EMPTY_NUMBER_SCALE);
        assert!(small_wording > small.font * NAME_SCALE && large_wording > large.font * NAME_SCALE);
        assert!(large_wording > small_wording && large_number > small_number);
        assert!(small_number > small_wording && large_number > large_wording);
    }

    /// The two lines sit a quarter closer than the OSD's leading, and the gap
    /// is a fraction of the number's size: it shrinks with the tile instead of
    /// holding a fixed pixel distance that would collide in a small cell.
    #[test]
    fn an_empty_cell_keeps_its_two_lines_close() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
        assert!(near(EMPTY_LEAD_SCALE / 1.25, 0.75));
        let small = OsdMetrics::of(Rect::from_min_size(egui::Pos2::ZERO, vec2(320.0, 155.0)), 1.0, 1080.0);
        let large = OsdMetrics::of(Rect::from_min_size(egui::Pos2::ZERO, vec2(640.0, 311.0)), 1.0, 1080.0);
        let (small_number, _) = empty_cell_font(&small);
        let (large_number, _) = empty_cell_font(&large);
        let pair = |n: f32| empty_cell_lead(n) * 2.0;
        assert!(near(pair(small_number), small_number * EMPTY_LEAD_SCALE));
        assert!(near(pair(large_number), large_number * EMPTY_LEAD_SCALE));
        assert!(pair(small_number) < small_number * 1.25);
        assert!(near(pair(large_number) / pair(small_number), large_number / small_number));
        assert!(pair(large_number) > pair(small_number));
    }

    /// A state panel over a turned picture is the picture's frame: a block the
    /// reader sees centred stays centred, and its sides trade on the screen -
    /// which is what makes the wording read down the screen rather than across
    /// a sideways picture.
    #[test]
    fn a_turned_state_panel_is_laid_out_in_the_picture_frame() {
        // A portrait tile with a landscape picture turned to fill it.
        let body = Rect::from_min_size(egui::pos2(0.0, 97.0), vec2(360.0, 700.0));
        // The panel's own size, as `Panel::new` takes it: the tile's sides traded.
        let panel = Rect::from_min_size(egui::Pos2::ZERO, vec2(body.height(), body.width()));

        // A line as the reader sees it - 120 points across, 26 deep - in the
        // middle of the picture, where the connecting panel puts it.
        let block = Rect::from_center_size(panel.center(), vec2(120.0, 26.0));
        let on_screen = Rect::from_two_pos(turned_at(body, block.min), turned_at(body, block.max));

        assert!((on_screen.center() - body.center()).length() < 0.01, "{on_screen:?}");
        // Turned with the picture: the line is 26 wide and 120 tall on screen.
        assert!((on_screen.width() - 26.0).abs() < 0.01, "{on_screen:?}");
        assert!((on_screen.height() - 120.0).abs() < 0.01, "{on_screen:?}");
        // And it is still inside the tile it belongs to.
        assert!(body.contains_rect(on_screen), "{on_screen:?}");
    }

    #[test]
    fn cells_of_every_layout_paint_inside_the_wall_without_overlap() {
        let area = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(1920.0, 1080.0));
        for layout in GridLayout::ALL {
            let rects: Vec<Rect> = (0..layout.capacity())
                .map(|cell| tile_rect(area, layout, cell, LINE))
                .collect();
            for (index, a) in rects.iter().enumerate() {
                for b in &rects[index + 1..] {
                    assert!(
                        a.intersect(*b).area() < 0.01,
                        "{layout:?}: cells {index} and a later one overlap"
                    );
                }
            }
        }
    }

    #[test]
    fn a_square_layout_is_still_the_uniform_grid() {
        let area = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(1600.0, 900.0));
        let rect = tile_rect(area, GridLayout::G2x2, 3, 0.0);
        assert!((rect.width() - 800.0).abs() < 0.01);
        assert!((rect.height() - 450.0).abs() < 0.01);
        assert!((rect.left() - 800.0).abs() < 0.01);
        assert!((rect.top() - 450.0).abs() < 0.01);
    }

    /// Pushing the picture in is aimed: what the fingers are over stays under
    /// them, so the detail they went for is the detail they get.
    #[test]
    fn a_pinch_keeps_what_it_is_aimed_at_under_the_fingers() {
        let dest = Rect::from_min_size(egui::pos2(100.0, 50.0), vec2(800.0, 450.0));
        let at = egui::pos2(dest.left() + dest.width() * 0.75, dest.center().y);
        let zoomed = PictureZoom::FULL.zoomed(2.0, at, dest);
        assert!((zoomed.scale - 2.0).abs() < 0.001, "{}", zoomed.scale);
        // The window is half the picture each way, and its left edge is `0.625
        // - 0.25`, which leaves the picture's own three quarters under the hands.
        let window = zoomed.window();
        assert!((window.left() - 0.375).abs() < 0.001, "{}", window.left());
        assert!((window.width() - 0.5).abs() < 0.001);
        // The one property that matters: read through the window, the hands are
        // over the same part of the picture as they were before the pinch.
        let under = |zoom: PictureZoom| {
            let window = zoom.window();
            window.min + ((at - dest.min) / dest.size()) * window.size()
        };
        assert!(
            (under(zoomed) - under(PictureZoom::FULL)).length() < 0.001,
            "the aim moved: {:?} to {:?}",
            under(PictureZoom::FULL),
            under(zoomed)
        );
        assert!((zoomed.center.y - 0.5).abs() < 0.001, "the aim was level with the middle");
    }

    /// The window's edges are the picture's edges, and there is nowhere past
    /// them to go: a drag asks for more of the picture and is given the edge.
    #[test]
    fn the_window_never_leaves_the_picture() {
        let dest = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(800.0, 400.0));
        let middle = PictureZoom::FULL.zoomed(4.0, dest.center(), dest);
        assert!((middle.window().left() - 0.375).abs() < 0.001, "a quarter either side of the middle");
        // At four times the window is a quarter of the picture, and a drag
        // crosses that much picture per `800 * 4` points: a tile and a half of
        // dragging puts the left edge of the window on the left edge of the
        // picture, and stops there.
        let dragged = middle.panned(vec2(1200.0, 0.0), dest);
        let window = dragged.window();
        assert!(window.left().abs() < 0.001, "{}", window.left());
        assert!((window.right() - 0.25).abs() < 0.001, "{}", window.right());
        // And a drag the other way is the right and bottom edges just the same.
        let back = dragged.panned(vec2(-9999.0, -9999.0), dest);
        let window = back.window();
        assert!((window.right() - 1.0).abs() < 0.001, "{}", window.right());
        assert!((window.bottom() - 1.0).abs() < 0.001, "{}", window.bottom());
    }

    /// Closing the fingers gives the whole picture back and centres it, and
    /// opening them stops at the limit rather than keeping on.
    #[test]
    fn a_pinch_stops_at_the_whole_picture_and_at_the_limit() {
        let dest = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(800.0, 450.0));
        let at = egui::pos2(dest.left() + 20.0, dest.top() + 30.0);
        assert_eq!(
            PictureZoom::FULL.zoomed(0.25, at, dest),
            PictureZoom::FULL,
            "a pinch closed past whole is whole, and centred"
        );
        let pushed = PictureZoom::FULL.zoomed(100.0, dest.center(), dest);
        assert!((pushed.scale - PICTURE_ZOOM_MAX).abs() < 0.001, "{}", pushed.scale);
        assert!((pushed.center - Vec2::splat(0.5)).length() < 0.001, "aimed at the middle");
    }

    /// The turned canvas's own four corners: the whole window is the set of
    /// coordinates that canvas was written with, so a picture nobody has pushed
    /// in is drawn exactly as it was.
    #[test]
    fn a_turned_window_is_sampled_where_the_picture_puts_it() {
        let whole = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        assert_eq!(
            turned_corners(whole),
            [
                egui::pos2(0.0, 1.0),
                egui::pos2(0.0, 0.0),
                egui::pos2(1.0, 0.0),
                egui::pos2(1.0, 1.0),
            ],
            "the whole picture"
        );
        // The left half of the picture: what is left of it lies further down
        // the texture, and what is above it lies further to its left.
        let left = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(0.5, 1.0));
        assert_eq!(
            turned_corners(left),
            [
                egui::pos2(0.0, 1.0),
                egui::pos2(0.0, 0.5),
                egui::pos2(1.0, 0.5),
                egui::pos2(1.0, 1.0),
            ]
        );
    }

    /// A picture that is on screen stays there while the request behind it is
    /// answered - a recording being seeked, a channel switching streams, a live
    /// stream that was cut and is coming back.
    #[test]
    fn a_picture_stays_up_while_it_is_being_asked_for_again() {
        // Opening, with something already on screen.
        assert!(holds_last_picture(ConnectionState::Connecting, true, true));
        assert!(holds_last_picture(ConnectionState::Connecting, false, true));
        // Reconnecting: a live stream keeps its picture, a recording does not -
        // a seek that does not come back must say so rather than leave a still
        // picture sitting there unexplained.
        assert!(holds_last_picture(ConnectionState::Reconnecting, false, true));
        assert!(!holds_last_picture(ConnectionState::Reconnecting, true, true));
        // Nothing on screen is nothing to hold.
        assert!(!holds_last_picture(ConnectionState::Connecting, false, false));
        assert!(!holds_last_picture(ConnectionState::Reconnecting, false, false));

        // A channel that is streaming draws its picture anyway, and one that is
        // idle has been stopped rather than asked for.
        for state in [ConnectionState::Streaming, ConnectionState::Idle, ConnectionState::Failed] {
            assert!(!holds_last_picture(state, true, true), "{state:?}");
        }
    }

    /// A recording is the other kind of picture, and the corner that says
    /// whether the picture is moving says so: a triangle and a word, not a dot
    /// and a stream. Which stream a recording was written as is not a question
    /// it can answer - there is one of them, and it is the one on the disk.
    ///
    /// Held still, it is the bars - and the word stays: the picture is still a
    /// recording, and only what it is doing has changed.
    #[test]
    fn a_recording_is_drawn_as_playing_and_a_live_stream_as_moving() {
        monitor_i18n::init("en", &[]);
        let origin = FrigateOrigin {
            base_url: "http://frigate.lan:5000".to_string(),
            camera: "front_door".to_string(),
        };
        let at = |paused, speed| Recording { origin: &origin, paused, speed };

        let playing = stream_line(Some(&at(false, None)), None);
        assert!(matches!(playing.mark, Some(OsdMark::Play(_))), "a triangle, not a dot");
        assert_eq!(playing.text, "Playback");

        // Held still - by the viewer, or because the range ran out - the bars
        // go up, and the word stays: it is still a recording.
        let held = stream_line(Some(&at(true, None)), None);
        assert!(matches!(held.mark, Some(OsdMark::Pause(_))), "bars where the triangle was");
        assert_eq!(held.text, playing.text, "and the same word beside them");

        // A rate that is not the normal one is written beside the word, because
        // it is what explains the frame rate in the corner next door.
        let fast = stream_line(Some(&at(false, Some("8×"))), None);
        assert_eq!(fast.text, "Playback 8×");
        assert!(matches!(fast.mark, Some(OsdMark::Play(_))), "still playing");

        // A live channel keeps its dot, and its colour is its state. With no
        // Frigate origin there is no recording square beside it.
        let mut channel = ChannelUi::default();
        channel.state = ConnectionState::Streaming;
        channel.stream = Some(StreamKind::Sub);
        let live = stream_line(None, Some(&channel));
        assert!(matches!(live.mark, Some(OsdMark::LiveRecord { live: c, record: None }) if c == theme::LIVE));
        assert_eq!(live.text, monitor_i18n::tr("stream-tag-sub"));

        // A Frigate camera being recorded adds a red square; one that is not,
        // or that could not be asked, adds a grey one.
        channel.recording = Some(true);
        let recording = stream_line(None, Some(&channel));
        assert!(matches!(recording.mark, Some(OsdMark::LiveRecord { record: Some(c), .. }) if c == theme::ERROR));
        channel.recording = Some(false);
        let not_recording = stream_line(None, Some(&channel));
        assert!(matches!(not_recording.mark, Some(OsdMark::LiveRecord { record: Some(c), .. }) if c == theme::TEXT_DIM));

        // A channel with nothing to say is a grey dot and a dash, as before.
        let idle = stream_line(None, None);
        assert!(matches!(idle.mark, Some(OsdMark::Dot(colour)) if colour == theme::TEXT_DIM));
        assert_eq!(idle.text, "—");
    }

    /// A rate nobody has measured is a dash, not a zero.
    ///
    /// The sample that names the codec is published before the first picture and
    /// carries a rate of zero, because nothing has been counted yet. On screen
    /// that zero is indistinguishable from a stream that has stopped - and a
    /// recording that has just been opened spends its first seconds reading a
    /// login, a playlist and a fragment before there is anything to count.
    #[test]
    fn a_rate_nobody_has_measured_is_a_dash() {
        let mut channel = ChannelUi::default();
        assert_eq!(kbps_text(Some(&channel)), "—kbps", "the codec is known, the rate is not");
        assert_eq!(fps_text(Some(&channel)), "—fps");

        // One frame counted and there is something to report.
        channel.total_frames = 1;
        channel.bitrate_kbps = 1800.0;
        channel.fps = 25.0;
        assert_eq!(kbps_text(Some(&channel)), "1800kbps");
        assert_eq!(fps_text(Some(&channel)), "25.00fps");

        // A held recording is not measured again, so the last number stands -
        // it is a measurement, and the corner keeps it.
        channel.fps = 0.0;
        assert_eq!(fps_text(Some(&channel)), "0.00fps", "a measured zero is a zero");

        assert_eq!(kbps_text(None), "—kbps", "and no channel at all is no measurement");
    }

    /// The mark is placed on the ink, not on the middle of the line box.
    ///
    /// The two are not the same place: a box is the font's ascent and descent,
    /// and what is drawn inside it sits where the letters put it. A dot in the
    /// middle of the box is what put the mark low beside Chinese and high
    /// beside English, and it is the reason the corners looked misaligned.
    #[test]
    fn the_mark_sits_on_the_ink_and_not_in_the_middle_of_the_box() {
        let ctx = egui::Context::default();
        let mut measured = None;
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            let lay = |text: &str| {
                ctx.fonts(|fonts| {
                    fonts.layout_no_wrap(text.to_owned(), FontId::monospace(40.0), Color32::WHITE)
                })
            };
            measured = Some((lay("Playback"), lay("   ")));
        });
        let (text, spaces) = measured.expect("a frame is laid out");

        let ink = ink_centre(&text).expect("a line of letters has ink");
        assert!(
            (ink - text.size().y * 0.5).abs() > 0.5,
            "the ink centre {ink} is not the box's middle {}",
            text.size().y * 0.5
        );
        // Nothing drawn is nothing to centre on, and the caller falls back to
        // the box: a line of spaces is what a corner must not panic on.
        assert_eq!(ink_centre(&spaces), None, "a space has no ink");
    }

    /// The transport corner names the server the segments come from, not the
    /// camera's own address: the camera is not the thing being watched.
    #[test]
    fn a_recording_names_the_server_it_is_read_from() {
        let plain = FrigateOrigin {
            base_url: "http://192.168.17.88:5000/".to_string(),
            camera: "front_door".to_string(),
        };
        assert_eq!(recording_address(&plain), "HTTP 192.168.17.88:5000/api/front_door");

        // The scheme is the transport word, so it is not repeated in the address.
        let secure = FrigateOrigin {
            base_url: "https://frigate.lan:8971".to_string(),
            camera: "gate".to_string(),
        };
        assert_eq!(recording_address(&secure), "HTTPS frigate.lan:8971/api/gate");
        assert!(!recording_address(&secure).contains("://"), "one scheme, one word");

        // And a password in the base url never reaches the picture.
        let secret = FrigateOrigin {
            base_url: "https://user:hunter2@frigate.lan:8971".to_string(),
            camera: "gate".to_string(),
        };
        assert!(!recording_address(&secret).contains("hunter2"));
    }

    /// A Sub frame held while Main opens is the same picture whether it is
    /// the magnified viewport or a grid tile that was just promoted: the
    /// switch, not the zoom, is what makes it a waiting frame.
    #[test]
    fn a_grid_tile_switching_to_main_is_waiting_too() {
        let mut channel = ChannelUi::default();
        assert!(!holds_sub_while_main_opens(&channel), "a live sub tile is not waiting");

        channel.switching_from = Some(StreamKind::Sub);
        assert!(holds_sub_while_main_opens(&channel), "the switch is named");

        channel.switching_from = None;
        channel.stream = Some(StreamKind::Main);
        assert!(holds_sub_while_main_opens(&channel), "a main session with no frames yet");

        channel.total_frames = 1;
        assert!(!holds_sub_while_main_opens(&channel), "its picture has arrived");

        channel.stream = Some(StreamKind::Sub);
        channel.total_frames = 0;
        assert!(!holds_sub_while_main_opens(&channel), "a sub stream is not a main wait");
    }

    /// Waiting for a main stream, the wall has a 640x480 texture holding a
    /// 16:9 picture squeezed into 4:3. It is laid out in the main stream's
    /// box with the *whole* texture sampled. A camera whose main stream is
    /// really 4:3 keeps its own shape - stretching that one is the mistake.
    #[test]
    fn a_waiting_picture_is_stretched_whole_into_the_main_streams_shape() {
        let sub = vec2(640.0, 480.0);
        let main_16x9 = vec2(1920.0, 1080.0);
        let main_4x3 = vec2(2560.0, 1920.0);

        assert_eq!(waiting_main_shape(sub, main_16x9), Some(main_16x9));
        assert_eq!(waiting_main_shape(sub, main_4x3), None, "a 4:3 camera is left alone");
        assert_eq!(waiting_main_shape(main_16x9, main_16x9), None,
            "a byte-buffer main frame is not stretched");
        assert_eq!(waiting_main_shape(vec2(0.0, 0.0), main_16x9), None);

        // Original is the only fit that takes the stream's shape; the others
        // put the picture in the box the fit asks for, whatever size it is.
        let tile = Rect::from_min_size(egui::pos2(0.0, 0.0), main_16x9);
        assert_eq!(picture_area(main_16x9, tile, TileAspect::Original, false), tile);
        assert!((picture_area(sub, tile, TileAspect::Original, false).width()
            - 1440.0).abs() < 1e-5, "4:3 is letterboxed at 1920x1080");
        assert_eq!(fitted(sub, tile, TileAspect::Stretch), tile);
        assert_eq!(fitted(sub, tile, TileAspect::Ratio16x9),
            fitted(main_16x9, tile, TileAspect::Ratio16x9));
        assert_eq!(fitted(sub, tile, TileAspect::Ratio4x3),
            fitted(main_4x3, tile, TileAspect::Ratio4x3),
            "a fixed fit is the same box whichever stream is named");
        assert_eq!(picture_area(sub, tile, TileAspect::Ratio16x9, false),
            picture_area(main_16x9, tile, TileAspect::Ratio16x9, false),
            "a fixed fit needs no main size, even before one is reported");

        // The UV window is never narrowed by the shape correction, even when
        // the view is pushed in: the whole texture is what gets stretched.
        let whole = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
        assert_eq!(PictureZoom::FULL.window(), whole);
        let pushed = PictureZoom { scale: 2.0, center: vec2(0.5, 0.5) };
        assert_eq!(pushed.window(), Rect::from_center_size(egui::pos2(0.5, 0.5), Vec2::splat(0.5)));
        assert!((pushed.window().width() / pushed.window().height() - 1.0).abs() < 1e-5,
            "a pinch keeps its window instead of cropping to 16:9");
    }
}
