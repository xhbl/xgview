//! Keys, gestures and the exit question: everything that turns an input into
//! something the viewer sees.

use super::*;

/// The two keys that mean "confirm".
///
/// egui 0.32 turns *either* of them into a click on a focused widget whose
/// `Sense` includes click (`Ui::interact` sets `FAKE_PRIMARY_CLICKED`). Where
/// this application answers the confirm key itself, it therefore has to take
/// both out of the queue - `key_pressed` and `consume_key` read the same
/// `InputState.events`, so consuming before the widget is drawn is what stops
/// the same press arriving twice.
pub(super) const CONFIRM_KEYS: [Key; 2] = [Key::Enter, Key::Space];

/// Back as a window reads it, before a field's caret is considered.
pub(super) const BACK_KEYS: [Key; 2] = [Key::Escape, Key::BrowserBack];

/// Back with the keyboard's Backspace, where no field is being typed into.
pub(super) const BACK_WITH_BACKSPACE: [Key; 3] =
    [Key::Escape, Key::BrowserBack, Key::Backspace];

/// Takes *every* synonym out of the queue and says whether any was pressed.
///
/// `|=` rather than `||`: a frame that happens to carry two of them must not
/// short-circuit and leave the second one in flight for the next layer to
/// answer. `consume_key` removes all matching events, repeats included.
pub(super) fn consume_any(input: &mut egui::InputState, keys: &[Key]) -> bool {
    let mut pressed = false;
    for &key in keys {
        pressed |= input.consume_key(Modifiers::NONE, key);
    }
    pressed
}

/// Every key the shared pipeline can read, on either surface.
///
/// A secondary window borrows its view only when its own input queue carries
/// one of these. A key the pipeline reads but this list omits is dropped before
/// `handle_keys_on` can see it - F1 and F2 were missed exactly that way. The
/// list is kept here, next to the parser, so a new key has one place to be
/// added; both the wall and the window answer from the same table.
pub(super) const ANSWERED_KEYS: &[Key] = &[
    Key::ArrowLeft,
    Key::ArrowRight,
    Key::ArrowUp,
    Key::ArrowDown,
    Key::Enter,
    Key::Space,
    Key::Escape,
    Key::Backspace,
    Key::BrowserBack,
    Key::F1,
    Key::F2,
    Key::F11,
    Key::PageUp,
    Key::PageDown,
    Key::Plus,
    Key::Equals,
    Key::Minus,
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
];

/// A focus answer that has to be made in the surface that drew the widget,
/// rather than in the frame that happened to learn about it.
#[derive(Clone, Copy)]
pub(super) enum FocusOp {
    Focus(Id),
    /// Let go of the strip's seat if it still holds the focus. The question
    /// which seat that is can only be answered in the surface that drew it.
    SurrenderBarSeat,
}

/// Which of the surfaces the viewer can be looking at.
///
/// The two are not two copies of the application: the scheduler, the bar and the
/// playback are shared, and only the context and the page are a surface's own.
/// Naming the surface at every input and focus call is what keeps a wall-only
/// assumption from creeping back into code a secondary window also runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SurfaceKind {
    Wall,
    Window(u64),
}

/// A surface and the context its widgets were drawn in.
///
/// egui keeps focus, the event queue and the accessibility tree per `Context`.
/// A `ViewportCommand` or a `request_focus` sent through the wall's context to
/// an id drawn in a window lands on a widget that context never saw; the strip
/// and its recorder are the proof. Every focus answer therefore travels with
/// the surface it belongs to.
#[derive(Clone, Copy)]
pub(super) struct Surface<'a> {
    pub(super) ctx: &'a egui::Context,
    pub(super) kind: SurfaceKind,
}

impl SurfaceKind {
    pub(super) fn window_id(self) -> Option<u64> {
        match self {
            SurfaceKind::Window(id) => Some(id),
            SurfaceKind::Wall => None,
        }
    }
}

/// A press on the strip, with the focus it was aimed at.
///
/// Usually the focus is the surface's own, read from its context. A system
/// media key is the exception: it arrives on the wall's frame while the strip
/// may belong to a window, so its context is the wall's but its focus has to be
/// read from the surface that drew the controls. One entrance then answers all
/// three ways in - key, pointer and media - with the same ring rules.
#[derive(Clone, Copy)]
pub(super) struct BarPress<'a> {
    pub(super) ctx: &'a egui::Context,
    pub(super) kind: SurfaceKind,
    pub(super) focused: Option<Id>,
}

impl<'a> BarPress<'a> {
    pub(super) fn on(surface: Surface<'a>) -> Self {
        Self { ctx: surface.ctx, kind: surface.kind, focused: surface.focused() }
    }

    /// A command that arrived on `ctx` but belongs to another surface's strip.
    pub(super) fn for_kind(ctx: &'a egui::Context, kind: SurfaceKind, focused: Option<Id>) -> Self {
        Self { ctx, kind, focused }
    }
}

impl<'a> Surface<'a> {
    pub(super) fn wall(ctx: &'a egui::Context) -> Self {
        Self { ctx, kind: SurfaceKind::Wall }
    }

    pub(super) fn window(ctx: &'a egui::Context, id: u64) -> Self {
        Self { ctx, kind: SurfaceKind::Window(id) }
    }

    pub(super) fn is_wall(&self) -> bool {
        self.kind == SurfaceKind::Wall
    }

    pub(super) fn window_id(&self) -> Option<u64> {
        self.kind.window_id()
    }

    pub(super) fn focused(&self) -> Option<Id> {
        self.ctx.memory(|memory| memory.focused())
    }

    pub(super) fn request_focus(&self, id: Id) {
        self.ctx.memory_mut(|memory| memory.request_focus(id));
    }

    pub(super) fn surrender_focus(&self, id: Id) {
        self.ctx.memory_mut(|memory| memory.surrender_focus(id));
    }

    /// Whether this surface is the one drawing the magnified picture's strip.
    ///
    /// The bar itself is one application-wide object. Only its widgets are
    /// painted in one surface at a time, and every focus net that touches them
    /// has to be answered there.
    pub(super) fn draws_bar(&self, app: &XgViewApp) -> bool {
        match self.kind {
            SurfaceKind::Wall => app.wall_draws_tile_bar(),
            SurfaceKind::Window(id) => app.zoom_owner == Some(id),
        }
    }

    /// Spent when a wall key was read in a secondary window: the panels are
    /// drawn on the wall, so the wall has to be brought forward to see one.
    pub(super) fn raise_wall(&self, app: &mut XgViewApp) {
        if !self.is_wall() {
            app.activate_wall_pending = true;
        }
    }
}

/// A press that is waiting to become a tile swap.
///
/// `claimed` means a sideways slide won the race: the 18% paging threshold was
/// crossed before the long press could take over, so this press must never
/// swap. `active` is the opposite - the long press took the gesture over, and
/// the page must not turn.
#[derive(Debug, Clone, Copy)]
pub(super) struct SwapDrag {
    pub(super) surface: SurfaceKind,
    pub(super) source: usize,
    pub(super) source_cell: usize,
    pub(super) origin: egui::Pos2,
    pub(super) started: f64,
    pub(super) claimed: bool,
    pub(super) active: bool,
    pub(super) last: egui::Pos2,
    pub(super) target: Option<(usize, usize)>,
    /// Which viewport the target cell belongs to. A cell number means nothing
    /// on its own: every window draws its own page with the same numbering.
    pub(super) target_surface: Option<SurfaceKind>,
    /// The source tile's picture, held for the thumbnail that follows the
    /// pointer. `None` until the first frame, and on Android, where a native
    /// pointer cannot be sampled across windows.
    pub(super) preview: Option<crate::video::VideoSurface>,
    /// The viewport believed to be in front, starting with the one the press
    /// went down in and following every hover that raised another one. A
    /// rectangle alone cannot say which surface is visible at a point: a
    /// window lying under the wall still covers that point geometrically.
    pub(super) front: SurfaceKind,
}

impl XgViewApp {
    /// Ends a swap that did not complete: Escape, the pointer leaving the
    /// desktop, a window closing, a group losing the page, zoom taking over.
    /// Every one of these must do what a normal release does for the cursor:
    /// the frame began by asking for `Grabbing`, so leaving any of them to the
    /// next repaint can strand the hand on a viewport that stops painting -
    /// and on macOS that is the global cursor. Also wake the frame so the
    /// state-bar hint goes away even on an otherwise idle viewer.
    pub(super) fn cancel_swap_drag(&mut self, ctx: &egui::Context) {
        if self.swap_drag.take().is_some() {
            // A blank hides the pointer entirely. Restoring the default here
            // would put it back halfway through a blacked-out frame, after
            // `update_blackout` (or a window's own blank branch) hid it.
            if !self.blackout_on {
                ctx.set_cursor_icon(egui::CursorIcon::Default);
            }
            ctx.request_repaint();
        }
    }

    /// Reads the pointer during a press and decides whether it is a page slide
    /// or a long-press swap. The two are mutually exclusive: whichever
    /// threshold arrives first owns the rest of the gesture.
    ///
    /// Call from the grid's draw pass, where the page's cells and the wall's
    /// rectangle are known. A swap only exists on a desktop and never over a
    /// magnified picture.
    pub(super) fn track_swap_drag(
        &mut self,
        surface: Surface,
        area: egui::Rect,
        view: &PageView,
        actions: &mut crate::grid::TileActions,
    ) {
        let ctx = surface.ctx;
        // A panel over the wall owns every press inside it. The tap at the
        // bottom of the stack is still recorded before anything is drawn, so
        // without this the click that opens the settings - or one that lands
        // on the wall while the panel is up - becomes the origin of a swap:
        // hold it a moment and a thumbnail with two lit tiles appears under
        // the panel as it closes. Magnification already cancels here; so do
        // the sheet and the pickers, which are the other things covering the
        // grid.
        let wall_covered = self.show_settings
            || self.layout_picker.is_open()
            || self.tile_bar.is_open()
            || self.modal_is_up();
        // A blanked screen owns every press too: the tap that wakes the wall
        // must not become the start of a swap under the black.
        if self.blackout_on || self.any_zoomed() || wall_covered {
            self.cancel_swap_drag(ctx);
            return;
        }
        let (pressed, released, pos, gone, multi, cancelled) = ctx.input(|input| {
            (
                input.pointer.button_pressed(egui::PointerButton::Primary),
                // Only the primary button ends a swap. A right-click on the
                // timeline while holding a tile must not silently finish it.
                input.pointer.button_released(egui::PointerButton::Primary),
                input.pointer.interact_pos(),
                input.events.iter().any(|event| matches!(event, egui::Event::PointerGone)),
                input.multi_touch().is_some(),
                input.events.iter().any(|event| matches!(
                    event,
                    egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. }
                )),
            )
        });
        let native = self.swap_pointer;
        // A second finger is a pinch, and a touch the system took away is an
        // interruption, not a drop. Both carry a synthetic primary release on
        // touch (see push_touch), so they must be caught before the release
        // below can complete a swap at whatever cell was under the finger when
        // the gesture was broken.
        if (multi || cancelled) && self.swap_drag.is_some() {
            self.cancel_swap_drag(ctx);
            return;
        }
        let released = released
            || native.is_some_and(|pointer| {
                !pointer.primary_down && self.swap_drag.is_some()
            });

        // Any viewport may end the gesture. An active drag drops onto the
        // window under the pointer, which is often not the one it started in;
        // a press that never became active can just as well be released over
        // another window, and leaving it behind would freeze this app's input
        // until Escape. Requiring only that *some* drag exists lets both end,
        // while `finished.active` below keeps the non-swap case a clean no-op.
        let take = released && self.swap_drag.is_some();
        let finished = if take { self.swap_drag.take() } else { None };

        // A touch lift arrives as a release and a PointerGone in the same
        // frame. The release above has already taken the drag by now, so this
        // only fires for a pointer that vanished without a drop - a mouse
        // leaving the window on a backend with no desktop sampling. Checking
        // after the take is what lets the touch drop complete at all.
        if gone && native.is_none() && self.swap_drag.is_some() {
            self.cancel_swap_drag(ctx);
            return;
        }

        if let Some(drag) = finished {
            if drag.active {
                // Restore the arrow in the frame the gesture ends. The state
                // at the top of `frame` still said active, so it asked for
                // `Grabbing`, and a viewport that stops painting right after
                // the drop would keep that as its last output forever.
                ctx.set_cursor_icon(egui::CursorIcon::Default);
                // A swap owns the click as well: the release must not also set
                // focus, magnify a tile or put the bar up.
                self.tap_press = None;
                self.tap_view = None;
                actions.focus = None;
                actions.zoom = None;
                actions.click_pos = None;
                actions.double_click_pos = None;
                if let Some((_, target)) = drag.target {
                    // The session can expire between the first press and this
                    // release. Check again before writing the order. A refused
                    // check here opens the prompt but leaves the wall as it was.
                    if !self.require_access(PendingIntent::Swap, drag.surface) {
                        return;
                    }
                    if self.scheduler.swap_channels(drag.source, target) {
                        // Both the wall and the settings list read this one
                        // order. Writing ids now also lets a later camera
                        // add/remove clean it by identity, not by a stale
                        // channel number.
                        let ids = self.config.ids_for_order(self.scheduler.order());
                        self.config.apply_wall_order(&ids);
                        self.needs_sync = true;
                        self.mark_dirty();
                    }
                }
                ctx.request_repaint();
            }
        }

        if released || !pressed || self.swap_drag.is_some() {
            if let Some(drag) = &mut self.swap_drag {
                if drag.surface != surface.kind {
                    return;
                }
                drag.last = pos.unwrap_or(drag.last);
            }
            return;
        }

        let Some((origin, started)) = self.tap_press else { return };
        if self.tap_view != surface.window_id() {
            return;
        }
        let Some(cell) = crate::grid::cell_at(area, view.layout, origin, crate::grid::LINE) else {
            return;
        };
        let Some(source) = view.cells.get(cell).copied().flatten() else {
            return;
        };
        // A press is not yet a swap: the same down can become a click that
        // only moves the focus, or a double click that magnifies. Asking for
        // the PIN here made every single click on a tile demand "Move camera".
        // The gate is checked when the gesture actually becomes a drag, in
        // `settle_swap_drag`, and again at the drop before the order is written.
        self.swap_drag = Some(SwapDrag {
            surface: surface.kind,
            source,
            source_cell: cell,
            origin,
            started,
            claimed: false,
            active: false,
            last: origin,
            target: None,
            target_surface: None,
            preview: None,
            front: surface.kind,
        });
    }

    /// Which viewport a desktop point actually lands on.
    ///
    /// Rectangles alone cannot answer this: a window lying behind the wall
    /// still covers the point geometrically, but the viewer cannot see it
    /// there. The surface last brought forward therefore owns the point if it
    /// contains it; only where it does not do we look through to the ones
    /// below. That is also what makes a drag back onto the wall work after a
    /// window was raised over part of it.
    ///
    /// The surface being painted is taken out of `self.windows` while it draws,
    /// so its rectangle is handed in by the caller.
    pub(super) fn swap_surface_at(
        &self,
        pointer: crate::displays::Pointer,
        here: SurfaceKind,
        here_rect: Option<egui::Rect>,
        here_ppp: f32,
        front: SurfaceKind,
    ) -> Option<SurfaceKind> {
        // Each rectangle is in its own viewport's points. Converting the
        // pointer with the wrong ppp slides it by an amount that grows with
        // the distance from the desktop origin - read as the dragged picture
        // drifting away from the cursor on a mixed-DPI wall.
        let rect_of = |kind: SurfaceKind| -> Option<(egui::Rect, f32)> {
            match kind {
                SurfaceKind::Wall => self.main_rect.map(|rect| (rect, self.main_ppp)),
                SurfaceKind::Window(id) if Some(id) == here.window_id() => {
                    here_rect.map(|rect| (rect, here_ppp))
                }
                SurfaceKind::Window(id) => self
                    .windows
                    .iter()
                    .find(|window| window.id == id)
                    .and_then(|window| window.inner.map(|rect| (rect, window.ppp))),
            }
        };
        if rect_of(front).is_some_and(|(rect, ppp)| rect.contains(pointer.in_points(ppp))) {
            return Some(front);
        }
        if here != front
            && here_rect.is_some_and(|rect| rect.contains(pointer.in_points(here_ppp)))
        {
            return Some(here);
        }
        for window in self.windows.iter().rev() {
            let kind = SurfaceKind::Window(window.id);
            if kind == front || kind == here {
                continue;
            }
            if window
                .inner
                .is_some_and(|rect| rect.contains(pointer.in_points(window.ppp)))
            {
                return Some(kind);
            }
        }
        if front != SurfaceKind::Wall
            && self
                .main_rect
                .is_some_and(|rect| rect.contains(pointer.in_points(self.main_ppp)))
        {
            return Some(SurfaceKind::Wall);
        }
        None
    }

    /// Advances an already-started swap. Called every frame after
    /// [`Self::track_swap_drag`] so a long press can take the gesture over
    /// before the page-slide code reads this frame's drag actions.
    /// Finds the cell under a desktop point, in this viewport or another one.
    /// No window enumeration is needed: the wall already knows the rectangle
    /// of every viewport it owns, on every platform.
    pub(super) fn swap_target_global(
        &self,
        pointer: crate::displays::Pointer,
        source: usize,
        here: SurfaceKind,
        here_rect: Option<egui::Rect>,
        here_ppp: f32,
        front: SurfaceKind,
    ) -> Option<(SurfaceKind, usize, usize)> {
        // One viewport owns this point. Asking every rectangle in turn used to
        // light up a cell in a window hidden behind the one being dragged in:
        // the point fell through as soon as the visible cell was the source
        // itself, or had no camera. Stopping at the owner keeps the highlight
        // on the surface the viewer can actually see.
        let owner = self.swap_surface_at(pointer, here, here_rect, here_ppp, front)?;
        let (rect, ppp, page) = match owner {
            SurfaceKind::Wall => (
                self.main_rect?,
                self.main_ppp,
                // While the wall itself paints, the borrowed scheduler is the
                // wall's. In a window's frame it holds that window's page, and
                // the wall's own was kept when the windows started drawing.
                if here == SurfaceKind::Wall {
                    self.scheduler.page()
                } else {
                    self.swap_wall_page.unwrap_or_else(|| self.scheduler.page())
                },
            ),
            SurfaceKind::Window(id) if Some(id) == here.window_id() => {
                (here_rect?, here_ppp, self.scheduler.page())
            }
            SurfaceKind::Window(id) => {
                let window = self.windows.iter().find(|window| window.id == id)?;
                (window.inner?, window.ppp, window.page)
            }
        };
        let at = pointer.in_points(ppp);
        let total = self.scheduler.channel_count();
        let layout = self.scheduler.layout_at(page);
        let info = self.scheduler.info_at(page);
        let cells = crate::grid::page_cells_with(layout, info.start, total, |slot| {
            self.scheduler.channel_at(slot)
        });
        // `tile_rect` takes a rect already in desktop points and returns a
        // rect in the same space, so the global point is compared as is.
        let cell = crate::grid::cell_at(rect, layout, at, crate::grid::LINE)?;
        let channel = cells
            .get(cell)
            .copied()
            .flatten()
            .filter(|channel| *channel != source)?;
        Some((owner, cell, channel))
    }

    pub(super) fn settle_swap_drag(
        &mut self,
        surface: Surface,
        area: egui::Rect,
        view: &PageView,
        actions: &mut crate::grid::TileActions,
    ) {
        let Some(mut drag) = self.swap_drag else { return };
        if drag.surface != surface.kind || drag.claimed {
            return;
        }
        let pos = drag.last;
        let move_x = (pos.x - drag.origin.x).abs();
        if !drag.active {
            if move_x > area.width() * 0.18 {
                drag.claimed = true;
                self.swap_drag = Some(drag);
                return;
            }
            let time = surface.ctx.input(|input| input.time);
            // A finger resting on glass wanders far more than a mouse at rest:
            // six points would lose the long press to ordinary contact drift.
            // The sideways threshold above still decides a real swipe; this
            // only widens how far the finger may stray while it waits.
            #[cfg(target_os = "android")]
            const STILL_POINTS: f32 = 16.0;
            #[cfg(not(target_os = "android"))]
            const STILL_POINTS: f32 = 6.0;
            if time - drag.started >= 0.4 && (pos - drag.origin).length() <= STILL_POINTS {
                // The long press has now declared itself a swap. This - not
                // the first press, which may still turn out to be a click or
                // a double click - is the moment to ask for the PIN. A refused
                // check drops the gesture instead of leaving a drag the
                // release could commit; the drop checks again for a session
                // that expires mid-gesture.
                if !self.require_access(PendingIntent::Swap, surface.kind) {
                    self.cancel_swap_drag(surface.ctx);
                    return;
                }
                drag.active = true;
                // The picture is grabbed once, when the gesture becomes a
                // swap: the drag is short and the tile must not be re-read
                // from a page another window may now be showing.
                drag.preview = self.view_texture(drag.source).map(|entry| entry.surface);
            } else {
                return;
            }
        }
        // The long press owns this gesture: no page slide, no click, no zoom.
        self.slide.dragging = false;
        self.slide.drag = 0.0;
        actions.drag_started = false;
        actions.drag_delta = 0.0;
        actions.drag_stopped = false;
        actions.focus = None;
        actions.zoom = None;
        actions.click_pos = None;
        actions.double_click_pos = None;
        surface.ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
        // The native sample is the truth while crossing windows: egui's local
        // pointer freezes at the viewport edge, so a frozen local hit must not
        // win over a global point that is now in another window.
        let here_rect = surface.ctx.input(|input| input.viewport().inner_rect);
        let here_ppp = surface.ctx.pixels_per_point();
        let pointer = self.swap_pointer;
        let sampling = pointer.filter(|_| monitor_core::workspace::caps().can_drag_across_windows);
        let global_target = sampling.and_then(|pointer| {
            self.swap_target_global(
                pointer,
                drag.source,
                surface.kind,
                here_rect,
                here_ppp,
                drag.front,
            )
        });
        let (target, target_surface) = if sampling.is_some() {
            // Where the desktop pointer is, is the truth. If it is over a gap,
            // an empty cell, or no viewport at all, there is no target: falling
            // back to the local point would use the position frozen at the
            // viewport edge before the drag crossed over, swapping a tile the
            // viewer is no longer pointing at.
            match global_target {
                Some((kind, cell, channel)) => (Some((cell, channel)), Some(kind)),
                None => (None, None),
            }
        } else {
            // No desktop sampling (Wayland, touch): egui's own pointer is all
            // there is, and it follows the drag inside this viewport.
            let local = crate::grid::cell_at(area, view.layout, pos, crate::grid::LINE).and_then(
                |cell| {
                    view.cells
                        .get(cell)
                        .copied()
                        .flatten()
                        .filter(|channel| *channel != drag.source)
                        .map(|channel| (cell, channel))
                },
            );
            (local, local.map(|_| surface.kind))
        };
        drag.target = target;
        drag.target_surface = target_surface;

        // Move the front to whatever the pointer is over, including the
        // surface the press started in: a window raised earlier may be hiding
        // part of it, and coming back into view must bring it forward again.
        // A secondary window has its own context and sends its own focus
        // command; the wall is raised through the main one on the next pump.
        let wanted = pointer
            .and_then(|pointer| {
                self.swap_surface_at(pointer, surface.kind, here_rect, here_ppp, drag.front)
            })
            .filter(|kind| *kind != drag.front);
        if let Some(kind) = wanted {
            match kind {
                SurfaceKind::Window(id) if Some(id) == surface.kind.window_id() => {
                    // This is the viewport currently painting. It is taken
                    // out of `self.windows` for the duration of its frame, so
                    // there is no `WallWindow` here to mark. Its own context
                    // is the one that can raise it: send from right here.
                    surface.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
                SurfaceKind::Window(id) => {
                    if let Some(window) = self.windows.iter_mut().find(|window| window.id == id) {
                        window.focus_pending = true;
                    }
                }
                SurfaceKind::Wall => self.activate_wall_pending = true,
            }
            drag.front = kind;
        }

        self.swap_drag = Some(drag);
        surface.ctx.request_repaint();
    }

    /// Remembers where a press went down, so the release can be read as a tap.
    ///
    /// egui forgets a press's start time on the frame the press ends, which is
    /// exactly the frame the answer is needed on; the press is therefore kept
    /// here while it lasts. A second finger while the press is down is a pinch -
    /// or the beginning of one - and is remembered too, because the touches are
    /// gone by the release.
    pub(super) fn track_tap(&mut self, surface: Surface) {
        let ctx = surface.ctx;
        self.tap_view = surface.window_id();
        ctx.input(|input| {
            // A tap is the left button's, and a touch's: the right one is the
            // timeline's to widen itself with, and reading it here as well would
            // have that press also take the strip away.
            if input.pointer.button_pressed(egui::PointerButton::Primary) {
                if let Some(origin) = input.pointer.press_origin() {
                    self.tap_press = Some((origin, input.time));
                    self.tap_multi = false;
                }
            }
            if input.multi_touch().is_some() {
                self.tap_multi = true;
            }
        });
    }

    /// Where a tap ended this frame, if the press was one.
    ///
    /// A tap is a press that came up quickly, stayed where it went down, and was
    /// the only finger on the glass. A press that lingered is a thumb resting on
    /// the picture, one that slid is a pan being reached for, and a pinch is two
    /// fingers: the magnified viewport's bar goes on none of them. See
    /// [`TAP_SECS`] and [`TAP_POINTS`].
    pub(super) fn tap_release(&mut self, surface: Surface) -> Option<egui::Pos2> {
        let ctx = surface.ctx;
        let (origin, started) = self.tap_press?;
        // A press belongs to the viewport it went down in. The release reads
        // this viewport's pointer position; pairing it with a press from
        // another screen judged a click by two unrelated points.
        if self.tap_view != surface.window_id() {
            return None;
        }
        let released = ctx.input(|input| input.pointer.any_released());
        if !released {
            return None;
        }
        // The press is over either way, so it is never read twice.
        self.tap_press = None;
        self.tap_view = None;
        let multi = std::mem::take(&mut self.tap_multi);
        if multi {
            return None;
        }
        ctx.input(|input| {
            let at = input.pointer.interact_pos()?;
            let quick = input.time - started <= TAP_SECS;
            let still = (at - origin).length() <= TAP_POINTS;
            (quick && still).then_some(at)
        })
    }

    /// Whether a Back, on this frame, is the viewer asking for the bars.
    ///
    /// Back unwinds one layer at a time - the magnified viewport, then whatever
    /// is open over the wall - and a Back that does that is the wall's, which is
    /// not a request for the bars. With nothing left to unwind it is the viewer
    /// asking for the menus instead, and it is the one key a remote control has
    /// that reads that way: the bars are where the settings, the device window
    /// and full screen are, and a remote has no function keys at all. See
    /// [`Self::back`], which leaves the exit question to a Back that arrives
    /// with the bars already on screen.
    pub(super) fn back_is_a_door(&self) -> bool {
        self.back_is_a_door_on(self.any_zoomed())
    }

    /// The same answer for a surface that already knows whether it is showing
    /// a magnified picture.
    ///
    /// The wall reads that from the scheduler. A window cannot: it is taken
    /// out of `self.windows` while its viewport is drawn, so a lookup by
    /// `zoom_owner` comes back empty for the very window whose keys are being
    /// answered. Esc then read as a door and woke the bars it had just closed
    /// the strip over. Passing the surface's own answer in keeps one rule for
    /// both - a Back is a request for the menus only with nothing to unwind.
    pub(super) fn back_is_a_door_on(&self, zoomed: bool) -> bool {
        !zoomed && !self.discovery.open && !self.show_settings
    }

    /// Whether one event, with the remote's focus on the wall, asks for the
    /// bars. The wall's whole answer, one event at a time; see
    /// [`Self::viewer_active`] for why.
    ///
    /// `back_is_a_door` is [`Self::back_is_a_door`], read once for the frame.
    ///
    /// `band_is_a_door` is whether a press in the band a bar sits in is that
    /// bar's: true on the grid, and true while magnified with the bars on
    /// screen, where the wall's own band lies below theirs. It is false only in
    /// the one state where the two bands are the same part of the screen - the
    /// magnified viewport with the bars away - and there the band is the
    /// viewport's own bar being asked for. The menus are still reachable there:
    /// `F1`/`F2`, or Back a layer at a time. See [`crate::tilebar`].
    pub(super) fn wall_event(
        bars: Option<(Rect, Rect)>,
        back_is_a_door: bool,
        band_is_a_door: bool,
        event: &egui::Event,
    ) -> bool {
        match event {
            // Back is the wall's own key while there is something on the wall
            // for it to unwind - see `back` - and the viewer asking for the
            // menus when there is not.
            egui::Event::Key { key, pressed: true, .. } => {
                if matches!(*key, Key::Escape | Key::Backspace | Key::BrowserBack) {
                    back_is_a_door
                } else {
                    !Self::wall_key(*key)
                }
            }
            egui::Event::Key { pressed: false, .. } => false,
            // A press on the wall is a press on the picture - a tile to focus,
            // or a double press to magnify it - and a press in the band a bar
            // sits in is the pointer asking for that bar. A release is the tail
            // of a press that has already been answered, and never a request of
            // its own.
            //
            // Magnified with the bars away, that band belongs to the viewport's
            // own bar; see above.
            egui::Event::PointerButton { pos, pressed: true, .. } => {
                band_is_a_door && Self::in_a_bar_band(bars, *pos)
            }
            egui::Event::PointerButton { pressed: false, .. } => false,
            // A touch is placed by where it is, whatever phase it is in. A tap
            // on a touch screen arrives as a `Start` and an `End` at the same
            // place, and the end is not a second request for the bars - reading
            // it as one is what brought the bars back under every touch on the
            // wall, however carefully its start had been placed.
            egui::Event::Touch { pos, .. } => band_is_a_door && Self::in_a_bar_band(bars, *pos),
            // What a printable key arrives as *on top of* its key event, which
            // is why the grid digits are read as keys above: a character typed
            // at the wall does nothing at all - there is no field on the wall to
            // type into - and counting it would put the bars back every time the
            // viewer picked a grid with `0` through `9`.
            egui::Event::Text(_) => false,
            egui::Event::PointerMoved(_)
            | egui::Event::MouseMoved(_)
            | egui::Event::WindowFocused(_)
            | egui::Event::Screenshot { .. }
            | egui::Event::PointerGone => false,
            // A wheel and a trackpad's pinch are the viewer at the *picture*: in
            // the magnified viewport a wheel pushes it in and a drag moves it.
            // Turning one is no more a request for the bars than turning a page
            // is - the wall's own keys and a swipe are read the same way - so in
            // full screen a zoom leaves the bars to their own clock rather than
            // bringing them back, and either is answered by the picture rather
            // than by a press in the band the bars sit in.
            egui::Event::MouseWheel { .. } | egui::Event::Zoom(_) => false,
            // The IME being switched on or off is the platform's doing, not the
            // viewer's. A window going full screen makes winit send
            // `Ime(Disabled)` on some desktops and not others; counting it here
            // would restart the idle clock on the resize and leave the bars up
            // for a whole idle time after they should have gone. What a person
            // types into an IME is different, and still counts below.
            egui::Event::Ime(egui::ImeEvent::Enabled | egui::ImeEvent::Disabled) => false,
            // A dropped file, and anything an integration sends that is not named
            // here: the viewer, and none of it is something done on the wall. The
            // bars are asked for by a press in their band, by Back or by a
            // function key, and by nothing else.
            _ => true,
        }
    }

    /// Whether `input` holds anything the viewer did, as opposed to the
    /// window's own bookkeeping.
    ///
    /// Only what a person does counts. The window being resized or focused is
    /// the system, and entering full screen makes both happen; a key or a button
    /// coming back up is the tail of a press that has already counted. Reading
    /// any of it as "a viewer is here" would undo the hiding that the press
    /// itself asked for - which is exactly what entering full screen means - so
    /// the bars would come straight back.
    ///
    /// The two mouse-motion events egui sends have to be told apart, because
    /// egui sends both for one movement of the mouse:
    ///
    /// * `PointerMoved` carries a position relative to the window, so a resize
    ///   moves it under a cursor that never moved, and it cannot be trusted;
    /// * `MouseMoved` carries the raw hardware delta, which no resize produces,
    ///   and which is therefore what lets a desktop wake the bars by moving the
    ///   mouse without a change of the window's shape doing it too.
    ///
    /// This is the whole of [`Self::viewer_active`] for a viewer who is in the
    /// menus: with the focus on a control there is no wall to leave alone, and
    /// anything that keeps the control reachable keeps the bars - which the
    /// control it is part of cannot be drawn without. See
    /// [`Self::chrome_visible`].
    /// Whether what the viewer did this frame is for the menus, when the focus is
    /// already in them.
    ///
    /// This is the whole of [`Self::viewer_active`] for a viewer who is in the
    /// menus: with the focus on a control there is no wall to leave alone, and
    /// anything that keeps the control reachable keeps the bars - which the
    /// control it is part of cannot be drawn without. See
    /// [`Self::chrome_visible`].
    ///
    /// **A press on the wall is not one of them.** The wall takes the focus back
    /// from a control on any press (see the `actions.focus` arm in `paint_wall`),
    /// and waking the bars for that press would move the wall under the very
    /// click that placed it: the bars take their height from the wall, so the
    /// tile under the pointer is no longer where the press was answered - and the
    /// second press of a double click lands on a different one, or on none. That
    /// is why the picture could be magnified once after a start and never again
    /// after coming back from it. What keeps the bars up is a key, or a press on
    /// the bars themselves - the band they occupy, which is where the pointer
    /// asks for them.
    /// The same answer with the Back question already settled by the caller.
    ///
    /// A Back is a request for the menus only when there is nothing to unwind;
    /// on a magnified picture it is the key that takes the strip or the zoom
    /// away. That was already true when no widget held the focus, but the
    /// focused branch counted *every* key press - so the same Esc woke the bars
    /// on one window and not on another, depending only on where egui had left
    /// the focus. One rule, whichever branch answers.
    pub(super) fn menus_input_on(
        input: &egui::InputState,
        bars: Option<(Rect, Rect)>,
        back_is_a_door: bool,
    ) -> bool {
        input.events.iter().any(|event| match event {
            egui::Event::Key { key, pressed: true, .. }
                if matches!(*key, Key::Escape | Key::Backspace | Key::BrowserBack) =>
            {
                back_is_a_door
            }
            egui::Event::Key { pressed, .. } => *pressed,
            egui::Event::PointerButton { pos, pressed: true, .. } => {
                Self::in_a_bar_band(bars, *pos)
            }
            egui::Event::PointerButton { pressed: false, .. } => false,
            egui::Event::Touch { pos, .. } => Self::in_a_bar_band(bars, *pos),
            egui::Event::PointerMoved(_)
            | egui::Event::WindowFocused(_)
            | egui::Event::Screenshot { .. }
            | egui::Event::PointerGone
            // Turning an IME on or off is the platform's bookkeeping, as it is
            // on the wall; a full screen resize sends `Ime(Disabled)` on some
            // desktops. A composition the viewer is typing still counts below.
            | egui::Event::Ime(egui::ImeEvent::Enabled | egui::ImeEvent::Disabled) => false,
            _ => true,
        })
    }

    /// Whether the keys read this frame walk the focus ring, which is what arms
    /// it.
    ///
    /// The arrows walk it - wherever it is, on the wall or on a control - and so
    /// do Back and the F1/F2 that open the bars and carry it into them. Enter and
    /// Space count only while the **wall** owns the keys (`wall_owns`): on the
    /// wall they act on what the ring is on, while on a control they activate the
    /// control - which is how a remote page button gets pressed, and that is a
    /// page turn rather than an aim. The **page keys and the layout digits are
    /// left out on purpose**: they change what the wall is showing, not where the
    /// ring is standing, and that is also what a swipe and the toolbar's page
    /// arrows do, so all three ways of turning a page behave alike. See
    /// [`Self::ring_follows_cursor`], which takes a ring that is already showing
    /// down when the wall moves its own cursor - a page turned, or a layout that
    /// re-places the focus.
    pub(super) fn ring_keys(keys: &Keys, wall_owns: bool) -> bool {
        keys.left
            || keys.right
            || keys.up
            || keys.down
            || (keys.enter && wall_owns)
            || keys.back
            || keys.settings
            || keys.devices
    }

    /// Whether this frame's keys arm the ring: the keys that walk it - see
    /// [`Self::ring_keys`] - and only while no window of this program is up.
    ///
    /// A window's arrows are that window's. Arming the ring for them left a
    /// focus box standing on the picture behind the save panel, and on a
    /// magnified picture that box is drawn around the picture's edge, outside
    /// the window covering it: the viewer pressed an arrow in a form and a ring
    /// lit up on the recording behind it.
    pub(super) fn ring_armed_by(keys: &Keys, wall_owns: bool, window_up: bool) -> bool {
        !window_up && Self::ring_keys(keys, wall_owns)
    }

    /// Keys that act on the wall and nowhere else.
    ///
    /// Enter and Space magnify the focused viewport and unwind it again;
    /// PageUp and PageDown turn the page; the arrows move the focus, and turn
    /// the page when the focus leaves a side; the digits pick a grid, which is
    /// a shape of the wall and nothing else. The arrows that walk off the *top*
    /// and *bottom* are not the way into the bars any more either: with the bars
    /// hidden there is nothing for them to land on, and they are asked of
    /// [`Self::hand_off`], which only hands over to a bar that is on screen.
    ///
    /// Back is not here on purpose. It is the one key a remote control has that
    /// a viewer reads as "the menus" - the bars are where the settings, the
    /// device window and full screen are, and a remote has no function keys at
    /// all - so it is left to wake them, by the same rule that gives that job to
    /// F1, F2 and F11. See [`Self::viewer_active`].
    pub(super) fn wall_key(key: Key) -> bool {
        matches!(
            key,
            Key::ArrowLeft
                | Key::ArrowRight
                | Key::ArrowUp
                | Key::ArrowDown
                | Key::Enter
                | Key::Space
                | Key::PageUp
                | Key::PageDown
                | Key::Num1
                | Key::Num2
                | Key::Num3
                | Key::Num4
                | Key::Num5
                | Key::Num6
                | Key::Num7
                | Key::Num8
                | Key::Num9
                | Key::Num0
        )
    }

    /// Whether `pos` is in the band one of the bars occupies.
    ///
    /// The bands are the ones the bars were last drawn in, **held to the screen
    /// the viewer is looking at** - see [`Self::bands`]. Before they have been
    /// drawn once there is no band at all, and a press anywhere is a press on the
    /// wall.
    pub(super) fn in_a_bar_band(bars: Option<(Rect, Rect)>, pos: egui::Pos2) -> bool {
        bars.is_some_and(|(top, bottom)| {
            (top.top()..=top.bottom()).contains(&pos.y)
                || (bottom.top()..=bottom.bottom()).contains(&pos.y)
        })
    }

    /// The bands the bars occupy, on the screen the viewer is looking at.
    ///
    /// Only their **heights** are kept from the rectangles the bars were last
    /// drawn in: a bar spans the width of the window, and a rectangle from
    /// another window size is a band in the *middle* of this one - one that eats
    /// every press meant for a tile there, and wakes the bars for it. A window
    /// made full screen since the bars were last drawn is exactly that case, and
    /// it is why a double press on a tile worked in a window and in full screen
    /// only once the bars had been shown again.
    pub(super) fn bands(bars: Option<(Rect, Rect)>, screen: Rect) -> Option<(Rect, Rect)> {
        let (top, bottom) = bars?;
        Some((
            Rect::from_min_max(screen.min, egui::pos2(screen.max.x, screen.min.y + top.height())),
            Rect::from_min_max(egui::pos2(screen.min.x, screen.max.y - bottom.height()), screen.max),
        ))
    }

    /// The invisible strips that keep the pointer's door open while the bars
    /// are away, shared by the wall and every secondary window.
    ///
    /// The band a bar occupied is the pointer's way of asking for it back -
    /// see [`Self::viewer_active`] - and the wall or picture is drawn under it,
    /// so it has to be the pointer's alone: without these, the press that asks
    /// for the bars would also move a tile, and a viewer reaching for the menu
    /// would change the picture. Held to this frame's screen in
    /// [`Self::bands`], because a rectangle from a window that has since been
    /// made full screen sits in the middle of the taller one and would eat
    /// every press meant for a tile. Only claimed off the grid: while magnified
    /// the band belongs to the viewport's own bar, and the tile under it must
    /// still see the press that opens the strip.
    pub(super) fn paint_bar_bands(
        ctx: &egui::Context,
        bars: Option<(Rect, Rect)>,
        hidden: bool,
        zoomed: bool,
    ) {
        if !hidden || zoomed {
            return;
        }
        if let Some((top, bottom)) = Self::bands(bars, ctx.screen_rect()) {
            for (id, band) in [
                ("xgview-toolbar-band", top),
                ("xgview-status-band", bottom),
            ] {
                // The size is given, never left to the area's default: an
                // area with none starts at `default_area_size` and is then
                // constrained back onto the screen, which for the bottom band
                // moves its top to the top of the window - an overlay over the
                // whole wall eating every press. See the band tests.
                egui::Area::new(egui::Id::new(id))
                    .order(egui::Order::Middle)
                    .fixed_pos(band.min)
                    .default_size(band.size())
                    .show(ctx, |ui| {
                        ui.allocate_rect(band, egui::Sense::click());
                    });
            }
        }
    }

    pub(super) fn back(&mut self, surface: Surface) {
        let ctx = surface.ctx;
        // BACK / Esc unwinds one layer at a time: the magnified viewport, then
        // whatever was opened over the wall. With nothing left to close, the
        // wall answers - and with the bars away that answer is the bars
        // themselves, which this press has already asked for; the question of
        // leaving is asked from the bars, where both it and the answer are on
        // screen. Leaving the program is not something a press reaching for the
        // menus should be able to start.
        //
        // `chrome.visible` is read here as the frame began: `chrome_visible`
        // runs after the keys have been handed out, so this is the state the
        // viewer was looking at.
        //
        // Full screen is not one of these layers any more: on a television the
        // viewer is in it from the start, so it cannot have been what the press
        // meant, and unwinding it would put an exit out of reach. F11 and the
        // settings panel's own checkbox are what toggle it.
        if self.any_zoomed() {
            // Back unwinds the magnification a layer at a time: the bar the
            // viewport carries, and then the magnification itself. It is the one
            // key that gets out of it now - the confirm key is the bar's.
            //
            // A call is a layer of its own and Back is its way out, the same as
            // the handset: it goes before the bar, because the bar is what is
            // showing the handset.
            if self.talking {
                self.set_talking(false);
                // The handset is the call's one control and the microphone is
                // the control the row goes back to: Back ends the call the same
                // way the handset does, so the ring lands where the handset's
                // press would have put it - on the microphone, not on whichever
                // control happens to hold that index now. See
                // [`XgViewApp::ring_follows_the_call`].
                self.ring_follows_the_call(BarPress::on(surface), TileBarAction::Hangup);
            } else if self.tile_bar.is_open() && !self.tile_bar_pinned() {
                // A pinned strip is not a layer to back out of: it is up for as
                // long as the picture is magnified, and Back is the way out of
                // the magnification rather than of the strip. See
                // `tile_bar_pinned`.
                self.tile_bar.hide();
            } else {
                self.zoom_out();
            }
            self.exit_armed = None;
        } else if !surface.is_wall() {
            // The panels behind a window belong to the wall. A Back with no
            // picture magnified here is spent: asking to leave the program from
            // a second screen would close the viewer's wall out from under
            // them.
            self.exit_armed = None;
        } else if self.discovery.open {
            self.discovery.open = false;
            self.exit_armed = None;
        } else if self.show_settings {
            self.show_settings = false;
            self.exit_armed = None;
        } else if self.chrome.visible && !self.supervised {
            self.arm_exit(ctx);
        } else {
            // Under a supervisor the wall is meant to stay up: Back is not a way
            // out of the program, only the exit button in the settings is.
            self.exit_armed = None;
        }
    }

    /// Asks before leaving the program, and leaves on the second Back.
    ///
    /// The question is drawn in the middle of the screen for [`EXIT_WINDOW`];
    /// a Back inside that window ends the program, and a Back after it has
    /// lapsed asks again rather than leaving on a press the viewer has already
    /// forgotten making.
    pub(super) fn arm_exit(&mut self, ctx: &egui::Context) {
        if self.exit_armed.is_some_and(|at| at.elapsed() < EXIT_WINDOW) {
            self.quit(ctx);
            return;
        }
        self.exit_armed = Some(Instant::now());
        // The hint has to be taken down when it lapses, and a wall with no live
        // channel is not repainting on its own.
        ctx.request_repaint_after(EXIT_WINDOW);
    }

    /// Ends the program, once the viewer has confirmed it.
    ///
    /// The configuration is written and the streaming runtime stopped first:
    /// on Android the process is ended outright, and neither would otherwise
    /// happen. Ending the process, rather than only asking the viewport to
    /// close, is what Android needs - the activity's event loop cannot be built
    /// a second time in the same process, so a viewer that came back from a
    /// closed loop could never be started again. On the desktop the viewport is
    /// simply asked to close, and the close request saves and stops the runtime
    /// through the path already there.
    pub(super) fn quit(&mut self, ctx: &egui::Context) {
        // The download is the one background task with a file in progress. On
        // Android the process ends below without running a destructor, and on
        // the desktop the runtime is dropped with the task still attached.
        // Setting the flag is all a dying process can do: a task that reaches
        // its next check before the end removes its export and its part, and
        // one that does not leaves a part the next start sweeps. An export
        // whose delete had not gone out is left on the box - no client can
        // make a server-side cleanup atomic with its own death.
        self.download.cancel();
        #[cfg(target_os = "android")]
        {
            let _ = ctx;
            self.save_now();
            self.manager.shutdown();
            // Explicitly, and before the process ends: `exit` runs no
            // destructors at all, so a `Drop` that released the wake request
            // would never be reached and the lock would outlive the program.
            // Android never switches the display off itself, but a config
            // carried over from a desktop can still say so - restore is a
            // no-op unless this process actually darkened the screen.
            if let Err(err) = monitor_core::display_off::restore() {
                tracing::warn!(target: "xgview::display_off", %err, "cannot restore the display on exit");
            }
            if let Err(err) = power::release() {
                tracing::warn!(target: "xgview::power", %err, "cannot take the wake request back");
            }
            std::process::exit(0);
        }
        #[cfg(not(target_os = "android"))]
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    // ---------------------------------------------------------------- events

    /// Android: the floating input box.
    ///
    /// The soft keyboard covers the lower part of a full screen window, and a
    /// window that is full screen is not moved up out of its way. So while a
    /// field is being edited a copy of it is drawn at the top of the screen -
    /// the part that is always in sight - with the caret where the field's own
    /// is. The focus stays on the field and the keystrokes still reach it
    /// through `keyboard::drain`; this only shows what they did, and carries
    /// the buttons that act on the field: select all, copy, paste, clear, done.
    ///
    /// The buttons are for a touch screen or a pointer. A remote has neither,
    /// and while the keyboard is up its arrows belong to the keyboard.
    #[cfg(target_os = "android")]
    pub(super) fn input_overlay(&mut self, ctx: &egui::Context) {
        enum Act {
            SelectAll,
            Copy,
            Paste,
            Clear,
            /// Take the text and put the keyboard away - the only way out of a
            /// multi-line field, whose input method action key is a newline.
            Done,
        }

        let Some(mirror) = ctx.data(|data| data.get_temp::<dialogs::Mirror>(Id::new(dialogs::MIRROR))) else {
            return;
        };
        if self.editing != Some(mirror.id) {
            return;
        }

        let shown: String = if mirror.password {
            "\u{2022}".repeat(mirror.text.chars().count())
        } else {
            mirror.text.clone()
        };
        let range = egui::TextEdit::load_state(ctx, mirror.id).and_then(|state| state.cursor.char_range());
        let selecting = range.is_some_and(|range| range.primary.index != range.secondary.index);
        let text = if selecting {
            // Only select-all makes a selection here, so the whole text is it.
            RichText::new(shown).size(20.0).color(theme::TEXT).background_color(theme::FOCUS_FILL)
        } else {
            let mut chars: Vec<char> = shown.chars().collect();
            let caret = range.map(|range| range.primary.index).unwrap_or(chars.len()).min(chars.len());
            chars.insert(caret, '|');
            RichText::new(chars.into_iter().collect::<String>()).size(20.0).color(theme::TEXT)
        };

        let screen = ctx.screen_rect();
        let mut act = None;
        let area = egui::Area::new(Id::new("xg-input-overlay"))
            .order(egui::Order::Tooltip)
            .fixed_pos(screen.center_top() + vec2(0.0, 12.0))
            .pivot(egui::Align2::CENTER_TOP)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .stroke(egui::Stroke::new(theme::FOCUS_WIDTH, theme::FOCUS))
                    .corner_radius(egui::CornerRadius::same(8))
                    .inner_margin(egui::Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_max_width(screen.width() * 0.8);
                        ui.label(RichText::new(&mirror.label).small().color(theme::TEXT_DIM));
                        ui.add(egui::Label::new(text).wrap_mode(egui::TextWrapMode::Wrap));
                        ui.horizontal(|ui| {
                            if ui.button(monitor_i18n::tr("input-select-all")).clicked() {
                                act = Some(Act::SelectAll);
                            }
                            // A password is not put on the clipboard.
                            if ui.add_enabled(!mirror.password, egui::Button::new(monitor_i18n::tr("input-copy"))).clicked() {
                                act = Some(Act::Copy);
                            }
                            if ui.button(monitor_i18n::tr("input-paste")).clicked() {
                                act = Some(Act::Paste);
                            }
                            if ui.button(monitor_i18n::tr("input-clear")).clicked() {
                                act = Some(Act::Clear);
                            }
                            if ui.button(monitor_i18n::tr("input-done")).clicked() {
                                act = Some(Act::Done);
                            }
                        });
                    });
            });

        // A press on the box is a click elsewhere to the field, which lets go
        // of the focus - and with it the keyboard, a frame later. The box is
        // not a place the viewer left the field for, so the focus is handed
        // straight back.
        let rect = area.response.rect;
        let touched = ctx.input(|input| {
            (input.pointer.any_pressed() || input.pointer.any_released())
                && input.pointer.interact_pos().is_some_and(|pos| rect.contains(pos))
        });
        if touched && ctx.memory(|memory| memory.focused()) != Some(mirror.id) {
            ctx.memory_mut(|memory| memory.request_focus(mirror.id));
        }

        if let Some(act) = act {
            match act {
                Act::SelectAll => crate::keyboard::select_all(),
                Act::Copy => crate::android::set_clipboard_text(&mirror.text),
                Act::Paste => crate::keyboard::paste(crate::android::clipboard_text()),
                Act::Clear => crate::keyboard::clear(),
                Act::Done => {
                    // Confirm the edit the way Enter would on a single-line
                    // field: drop the focus, which drops the keyboard and the
                    // floating box together, and hand it to the next control -
                    // the same move the form makes for a value control that
                    // confirms with Enter - rather than only closing the box.
                    self.editing = None;
                    ctx.memory_mut(|memory| memory.surrender_focus(mirror.id));
                    if let Some(next) = self.nav.next_in_scope(mirror.id) {
                        ctx.memory_mut(|memory| memory.request_focus(next));
                        self.reveal_next.insert(None, next);
                    }
                }
            }
            ctx.request_repaint();
        }
    }

    /// Whether a control of this kind takes typed text while it has the focus.
    ///
    /// A drag value is one of them: egui hands its keyboard-edit mode a
    /// `TextEdit`, and its caret keys belong to it while it is focused. A
    /// slider is not - it has no text to type into.
    pub(super) fn types(kind: Kind) -> bool {
        matches!(kind, Kind::Text | Kind::DragValue)
    }

    /// Whether a control of this kind raises the Android soft keyboard.
    ///
    /// Only a text field does. A drag value can be typed into on the desktop,
    /// where a keyboard is already at hand, but on Android it is stepped by
    /// dragging or with the remote's Up / Down; raising the keyboard for it
    /// would only cover the box, and unlike a text field it leaves no copy for
    /// the floating input box to mirror.
    #[cfg(target_os = "android")]
    pub(super) fn soft_keyboard(kind: Kind) -> bool {
        matches!(kind, Kind::Text)
    }

    /// Whether a text field is being typed into, which is what the soft
    /// keyboard follows.
    ///
    /// The navigation layer answers it: every text field in the application
    /// registers itself as [`Kind::Text`], and nothing else does. The obvious
    /// test - whether a [`egui::text_edit::TextEditState`] sits under the
    /// focused id - is wrong, and wrong for the rest of the process: egui keeps
    /// that state *persisted*, so an id that belonged to a field once keeps
    /// answering yes for whatever else is drawn with it later. That is how the
    /// keyboard came up on a television when the remote reached the transport
    /// button of the first camera row.
    pub(super) fn typing(&self, ctx: &egui::Context) -> bool {
        ctx.memory(|memory| memory.focused())
            .is_some_and(|focused| Self::types(self.nav.kind(focused)))
    }

    /// The room to leave before a row of buttons to put it in the middle.
    ///
    /// egui hands a nested row the full width and lays its widgets out from the
    /// left, so a row that wants to be centred measures itself and pads its
    /// left side. The button labels are the only thing that decides the width:
    /// button padding is the theme's, and a label wider than the minimum size
    /// is the usual case here.
    pub(super) fn center_offset(ui: &egui::Ui, labels: &[&str]) -> f32 {
        let padding = ui.spacing().button_padding.x * 2.0;
        let font = egui::TextStyle::Button.resolve(ui.style());
        let mut total = 0.0;
        for label in labels {
            total += ui.fonts(|fonts| {
                fonts
                    .layout_no_wrap((*label).to_owned(), font.clone(), egui::Color32::PLACEHOLDER)
                    .size()
                    .x
            }) + padding;
        }
        total += ui.spacing().item_spacing.x * labels.len().saturating_sub(1) as f32;
        ((ui.available_width() - total) * 0.5).max(0.0)
    }

    /// Whether a Back key was pressed, taking it out of the queue so the
    /// window behind it cannot answer the same press as well. `true` means
    /// the picker is to close - on every platform, and whichever of the three
    /// keys it was.
    ///
    /// Escape, the remote's `BrowserBack` and a keyboard's Backspace all read
    /// as Back elsewhere in the program, and the file window is no longer an
    /// exception: it used to step out of one directory instead, with Escape
    /// meaning something else again on a television, where BACK *is* Escape.
    /// Walking up a directory is the button beside the shortcuts now; see
    /// [`super::file_picker`].
    ///
    /// `typing` is whether the focused control is a text field of the
    /// navigation layer - in this window, the save field at its foot. A
    /// Backspace there is not a Back at all: it is the key that deletes a
    /// character, and the `TextEdit` has to be left to read it. The rest of
    /// the interface answers the same question the same way; see
    /// [`XgViewApp::typing`] and [`XgViewApp::dialog_back_pressed`].
    fn picker_back(ctx: &egui::Context, typing: bool) -> bool {
        ctx.input_mut(|input| {
            let none = Modifiers::NONE;
            if consume_any(input, &BACK_KEYS) {
                // A Backspace in the same frame is the same Back: take it too,
                // so a press cannot close a second window behind this one. It
                // stays with the field's caret while one is being typed into.
                if !typing {
                    input.consume_key(none, Key::Backspace);
                }
                return true;
            }
            // The remote's Back is BrowserBack; a keyboard's Backspace is only
            // a Back while no field is being typed into.
            !typing && input.consume_key(none, Key::Backspace)
        })
    }

    /// Back as a window reads it: Escape and BrowserBack always, and Backspace
    /// too while no text field is being typed into.
    ///
    /// The wall reads Back as those three keys as well, so a remote or keyboard
    /// whose Back arrives as Backspace has to be able to leave a window the same
    /// way it leaves the panel - otherwise the press falls through to the panel
    /// behind and closes that instead. A field with the focus keeps Backspace
    /// for its own text.
    ///
    /// All three leave the queue in the same frame. Answering on the first hit
    /// and returning used to leave a Backspace from that frame behind, and the
    /// wall then closed a second layer with the same press.
    pub(super) fn dialog_back_pressed(&self, ctx: &egui::Context) -> bool {
        let typing = self.typing(ctx);
        ctx.input_mut(|input| {
            let mut back = consume_any(input, &BACK_KEYS);
            if !typing {
                back |= input.consume_key(Modifiers::NONE, Key::Backspace);
            }
            back
        })
    }

    /// Whether this frame carries input that is not a Back press.
    ///
    /// Used to cancel the exit question: a viewer who presses something else has
    /// answered it by doing something else. Every key the wall answers Back to
    /// is a Back here and not an interruption - Escape, the remote's
    /// `BrowserBack`, and Backspace, which is the Back a keyboard offers and
    /// what the wall already reads as one. Movement of a pointer is not input
    /// in that sense either: a mouse nudged on a desk, or a finger resting on a
    /// touch screen, must not take the question down.
    pub(super) fn input_other_than_back(ctx: &egui::Context) -> bool {
        ctx.input(|input| {
            input.events.iter().any(|event| match event {
                egui::Event::Key { key, pressed: true, .. } => {
                    !matches!(key, Key::Escape | Key::BrowserBack | Key::Backspace)
                }
                egui::Event::PointerButton { pressed: true, .. } => true,
                egui::Event::Text(_) | egui::Event::MouseWheel { .. } => true,
                _ => false,
            })
        })
    }

    /// Routes one frame of keys to whoever owns them.
    ///
    /// The four directions, Enter and Escape have two possible owners, and the
    /// choice is made by where the remote's focus was when the frame began -
    /// which is the only thing the viewer can see. A widget of the bars, the
    /// settings panel or a window owning them means egui's own focus walk does
    /// the work; it has already run by the time the application is called, and
    /// it runs on the very events read here, which is why they are *not* taken
    /// out of the queue in that case. The wall is not made of widgets, so it
    /// answers the same keys itself.
    /// Keyboard handler for the combined-info picker modal.  Called from
    /// `handle_keys` so the arrows are consumed before the nav layer or the
    /// wall can act on them.
    pub(super) fn handle_combined_info_keys(&mut self, ctx: &egui::Context) {
        let none = Modifiers::NONE;
        let back = ctx.input_mut(|input| consume_any(input, &BACK_WITH_BACKSPACE));
        if back {
            let restore_focus = self.combined_info_picker.close_restoring();
            self.set_restore_focus(restore_focus, SurfaceKind::Wall);
            return;
        }

        let slot = self.combined_info_picker_slot;
        let mut selected = self.config.combined_info[slot].clone();
        let focus_id = Id::new("xgview-combined-info-focus");
        let (mut focus_col, mut focus_idx): (usize, usize) =
            ctx.data(|d| d.get_temp(focus_id).unwrap_or((0, 0)));

        let available: Vec<OsdItem> = OsdItem::ATOMIC
            .iter()
            .filter(|atom| !selected.contains(atom))
            .copied()
            .collect();

        if focus_col == 0 && available.is_empty() && !selected.is_empty() {
            focus_col = 1;
            focus_idx = 0;
        }
        if focus_col == 1 && selected.is_empty() && !available.is_empty() {
            focus_col = 0;
            focus_idx = 0;
        }
        let col_len = if focus_col == 0 { available.len() } else { selected.len() };
        if focus_idx >= col_len {
            focus_idx = col_len.saturating_sub(1);
        }

        let (up, down, left, right, activate) = ctx.input_mut(|i| (
            i.consume_key(none, Key::ArrowUp),
            i.consume_key(none, Key::ArrowDown),
            i.consume_key(none, Key::ArrowLeft),
            i.consume_key(none, Key::ArrowRight),
            consume_any(i, &CONFIRM_KEYS),
        ));

        let mut changed = false;
        if up && focus_idx > 0 {
            focus_idx -= 1;
        }
        if down {
            let len = if focus_col == 0 { available.len() } else { selected.len() };
            if focus_idx + 1 < len {
                focus_idx += 1;
            }
        }
        if left && focus_col == 1 && !available.is_empty() {
            focus_col = 0;
            focus_idx = focus_idx.min(available.len() - 1);
        }
        if right && focus_col == 0 && !selected.is_empty() {
            focus_col = 1;
            focus_idx = focus_idx.min(selected.len() - 1);
        }
        if activate {
            if focus_col == 0 && focus_idx < available.len() {
                let atom = available[focus_idx];
                selected.push(atom);
                changed = true;
                if available.len() > 1 {
                    if focus_idx >= available.len() - 1 {
                        focus_idx = available.len() - 2;
                    }
                } else {
                    focus_col = 1;
                    focus_idx = selected.len() - 1;
                }
            } else if focus_col == 1 && focus_idx < selected.len() {
                selected.remove(focus_idx);
                changed = true;
                if selected.is_empty() {
                    focus_col = 0;
                    focus_idx = focus_idx.min(available.len().saturating_sub(1));
                } else if focus_idx >= selected.len() {
                    focus_idx = selected.len() - 1;
                }
            }
        }

        ctx.data_mut(|d| d.insert_temp(focus_id, (focus_col, focus_idx)));
        if changed {
            self.config.combined_info[slot] = selected;
            self.mark_dirty();
        }
    }

    /// Whether the keys belonged to the field that has the focus.
    ///
    /// Called only when the focused control takes typed text. A field being
    /// typed into owns the letters, the paste and the caret keys; two kinds of
    /// key are taken away from it here.
    ///
    /// Back, because it is the remote control's only way out of a field: it
    /// leaves the field and not the panel - one step - and the press after it
    /// closes the panel.
    ///
    /// And the four directions, because a form with a field in the middle has to
    /// be walkable past it. `TextEdit` reads its input through `filtered_events`,
    /// so taking the arrows out of the queue before the field is drawn keeps it
    /// from spending them on its caret. The focus still moves: egui read the
    /// same events for its focus walk in `begin_pass`, which happens before the
    /// keys are handed out.
    ///
    /// This is deliberately *not* `Context::wants_keyboard_input`, which is true
    /// for any focused widget at all. The bars hand the focus to a button
    /// whenever a panel opens, so asking that question would leave a viewer
    /// unable to press anything - F1, F2, BACK, anything - from the moment a
    /// panel appeared.
    ///
    /// A control on the navigation layer is the exception: its arrows are
    /// answered by [`crate::nav`], a field among them included, because a field
    /// in the middle of a form still has to be walkable past. Only the keys that
    /// are not the arrows - the letters, Back - fall through to the field.
    // `nav_kind` is read by the Android arm alone: what kind of control has the
    // focus decides only whether Enter confirms a field for the soft keyboard,
    // and there is no soft keyboard anywhere else.
    #[cfg_attr(not(target_os = "android"), allow(unused_variables))]
    fn keys_of_the_field(
        &mut self,
        ctx: &egui::Context,
        nav_owns: bool,
        nav_kind: Option<Kind>,
    ) -> bool {
        // Android: the soft keyboard is not raised by focus alone. Enter on
        // a text field that is not yet being edited confirms it - `editing`
        // takes the focus and the keyboard comes up next frame; the Enter
        // itself is consumed so `TextEdit` does not read it as a submit. A
        // drag value is left out: it is stepped, not typed into, on Android.
        // Back on a field that is being edited drops the keyboard but keeps
        // the focus, so the viewer can read the field and re-confirm it.
        // Back on a field that is not being edited falls through to `leave`
        // below and walks the focus out, as on the desktop. A touch click is
        // handled at the end of the frame, where it can be told apart from a
        // DPAD walk.
        #[cfg(target_os = "android")]
        {
            let focused = ctx.memory(|memory| memory.focused());
            let none = Modifiers::NONE;
            if self.editing == focused {
                if ctx.input_mut(|input| consume_any(input, &BACK_KEYS)) {
                    self.editing = None;
                    return true;
                }
            } else if nav_kind.is_some_and(Self::soft_keyboard)
                && ctx.input_mut(|input| input.consume_key(none, Key::Enter))
            {
                self.editing = focused;
                return true;
            }
        }
        // Back leaves the field; the arrows walk the form. Where a field
        // keeps its caret keys for itself - the bars and the wall - the
        // arrows are taken out of the queue here, as before; on the
        // navigation layer they are left for the layer to move the focus.
        let leave = ctx.input_mut(|input| {
            let none = Modifiers::NONE;
            let leave = consume_any(input, &BACK_KEYS);
            if !nav_owns {
                for key in [Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown] {
                    input.consume_key(none, key);
                }
            }
            leave
        });
        if leave {
            if let Some(focused) = ctx.memory(|memory| memory.focused()) {
                ctx.memory_mut(|memory| memory.surrender_focus(focused));
            }
            return true;
        }
        // The arrows are the layer's, and the field took only the letters
        // and Back: there is nothing left for this frame to stop.
        !nav_owns
    }

    /// Reads the keys out of the queue, taking the ones this application acts on.
    ///
    /// What it takes depends on what has the focus, and the three answers are
    /// arguments rather than fields: the wall keeps the arrows, Enter and Back
    /// for itself; a control on the navigation layer has its arrows taken here
    /// so that the widget does not also read them; a field keeps the letters.
    /// Nothing of the application is read - the queue and those three answers
    /// are the whole of the input.
    pub(super) fn parse_keys(
        ctx: &egui::Context,
        grid_owns: bool,
        nav_owns: bool,
        nav_kind: Option<Kind>,
        typing: bool,
        bar_owns: bool,
    ) -> Keys {
        ctx.input_mut(|input| {
            let none = Modifiers::NONE;
            // Read before the press is consumed: `consume_key` matches key
            // repeats too, and a repeated Enter must not press the magnified
            // viewport's bar over and over. See `Keys::enter_fresh`.
            let mut keys = Keys {
                enter_fresh: input.events.iter().any(|event| {
                    matches!(
                        event,
                        egui::Event::Key { key: Key::Enter | Key::Space, pressed: true, repeat: false, .. }
                    )
                }),
                ..Default::default()
            };
            // Back is Escape on a keyboard and `BrowserBack` from an Android
            // remote: winit maps `AKEYCODE_BACK` onto that, not onto Escape, so
            // a remote that only ever sends BACK would otherwise have no way out
            // of anything.
            if grid_owns {
                keys.left = input.consume_key(none, Key::ArrowLeft);
                keys.right = input.consume_key(none, Key::ArrowRight);
                keys.up = input.consume_key(none, Key::ArrowUp);
                keys.down = input.consume_key(none, Key::ArrowDown);
                keys.enter = consume_any(input, &CONFIRM_KEYS);
                keys.back = consume_any(input, &BACK_WITH_BACKSPACE);
            } else {
                // A control of the navigation layer has its arrows taken out of
                // the queue here: the layer decides where they go, and the
                // widget must not also read them. Everything else is left in
                // the queue for egui's own walk, which ran already.
                if nav_owns {
                    // On a remote Up and Down always move the focus. The two
                    // value controls are adjusted sideways instead: the slider
                    // reads the sideways keys itself, and a drag value has them
                    // recorded on the layer for the widget to apply as it is
                    // drawn (see `controls::drag_value`), because it steps with
                    // Up / Down and those are the focus's.
                    match nav_kind {
                        Some(Kind::Slider) => {
                            keys.left = input.key_pressed(Key::ArrowLeft);
                            keys.right = input.key_pressed(Key::ArrowRight);
                            keys.up = input.consume_key(none, Key::ArrowUp);
                            keys.down = input.consume_key(none, Key::ArrowDown);
                        }
                        Some(Kind::DragValue) | Some(Kind::Cycle) => {
                            // Taken so the field's caret does not move on them;
                            // the value change happens at the widget.
                            keys.up = input.consume_key(none, Key::ArrowUp);
                            keys.down = input.consume_key(none, Key::ArrowDown);
                            keys.left = input.consume_key(none, Key::ArrowLeft);
                            keys.right = input.consume_key(none, Key::ArrowRight);
                        }
                        Some(Kind::Text) => {
                            // The caret is the field's, so the sideways keys are
                            // left in the queue for it. The vertical ones still
                            // walk the form.
                            keys.up = input.consume_key(none, Key::ArrowUp);
                            keys.down = input.consume_key(none, Key::ArrowDown);
                        }
                        _ if bar_owns => {
                            // The bar is a row of controls whichever way the
                            // picture is drawn - a turned strip runs down the
                            // screen, but its controls are still walked
                            // left-to-right, so Left and Right are the pair that
                            // moves the ring. Up and Down are read but not
                            // taken: Down is the strip's underneath, which is
                            // where it leads - see `timeline_input` - and, on a
                            // pinned strip, Up is the way back to the picture.
                            // See `XgViewApp::keys_off_the_grid`.
                            keys.left = input.consume_key(none, Key::ArrowLeft);
                            keys.right = input.consume_key(none, Key::ArrowRight);
                            keys.up = input.key_pressed(Key::ArrowUp);
                            keys.down = input.key_pressed(Key::ArrowDown);
                        }
                        _ => {
                            // A plain control: all four arrows move the focus.
                            keys.left = input.consume_key(none, Key::ArrowLeft);
                            keys.right = input.consume_key(none, Key::ArrowRight);
                            keys.up = input.consume_key(none, Key::ArrowUp);
                            keys.down = input.consume_key(none, Key::ArrowDown);
                        }
                    }
                } else {
                    keys.left = input.key_pressed(Key::ArrowLeft);
                    keys.right = input.key_pressed(Key::ArrowRight);
                    keys.up = input.key_pressed(Key::ArrowUp);
                    keys.down = input.key_pressed(Key::ArrowDown);
                }
                keys.enter = input.key_pressed(Key::Enter) || input.key_pressed(Key::Space);
                // Backspace is the field's own when a field has the focus: it
                // deletes a character rather than unwinding a window.
                keys.back = input.key_pressed(Key::Escape)
                    || (!typing && input.key_pressed(Key::Backspace))
                    || input.key_pressed(Key::BrowserBack);
            }
            // The rest belong to the application whatever has the focus, and
            // are consumed so that nothing downstream acts on them as well.
            keys.settings = input.consume_key(none, Key::F1);
            keys.devices = input.consume_key(none, Key::F2);
            keys.fullscreen = input.consume_key(none, Key::F11);
            // The layout digits and the page keys are the exception: a field
            // being typed into keeps them. An address is made of the digits -
            // `192.168.1.4` - so consuming them changes the wall's shape under a
            // viewer who was only naming a camera. The page keys are not text,
            // but a page turning behind a dialog is the same surprise.
            if !typing {
                keys.page_prev = input.consume_key(none, Key::PageUp);
                keys.page_next = input.consume_key(none, Key::PageDown);
                keys.layout = [
                    input.consume_key(none, Key::Num1),
                    input.consume_key(none, Key::Num2),
                    input.consume_key(none, Key::Num3),
                    input.consume_key(none, Key::Num4),
                    input.consume_key(none, Key::Num5),
                    input.consume_key(none, Key::Num6),
                    input.consume_key(none, Key::Num7),
                    input.consume_key(none, Key::Num8),
                    input.consume_key(none, Key::Num9),
                    input.consume_key(none, Key::Num0),
                ];
            }
            keys
        })
    }

    /// Whether a dialog or a picker owns the keyboard, so a panel key is spent
    /// doing nothing rather than stacking a second window over it. Shared with
    /// a secondary window: F1 and F2 work wherever the viewer's focus is, but
    /// the panels they open are the wall's, drawn on the main window.
    pub(super) fn dialog_open_for_panels(&self) -> bool {
        self.any_panel_is(Self::DIALOG_PANELS) || self.panel_is(PanelKind::FileJob)
    }

    /// The two panel keys, F1 for settings and F2 for adding devices.
    ///
    /// These belong to the application, not to the wall or to any one window:
    /// a viewer whose focus is in a secondary window still expects F1 to reach
    /// the settings, which are drawn on the main window. The guard is the same
    /// here as on the wall - a dialog or a picker owns the keys while it is up -
    /// so the two routes cannot disagree about when a panel may open.
    ///
    /// Returns whether a panel was opened (as opposed to closed or left alone).
    /// A secondary window uses that to bring the wall forward: the panel is
    /// drawn there, and opening it on a window the viewer cannot see would be
    /// pointless.
    pub(super) fn panel_keys(&mut self, settings: bool, devices: bool, surface: SurfaceKind) -> bool {
        let dialog_open = self.dialog_open_for_panels();
        let mut opened = false;
        // The layout picker is a modal of its own, and it owns the keys while
        // it is up: opening a panel behind it would stack two of them.
        if settings && !dialog_open && !self.layout_picker.is_open() && !self.portrait_aspect_picker.is_open() && !self.combined_info_picker.is_open() && !self.is_portrait() {
            if self.show_settings {
                self.show_settings = false;
            } else {
                let tab = self.settings_tab;
                // The prompt follows the key press; the panel itself still
                // opens on the wall, which the caller then raises.
                opened |= self.open_settings(tab, surface);
            }
        }
        if devices && !dialog_open && !self.layout_picker.is_open() && !self.portrait_aspect_picker.is_open() && !self.combined_info_picker.is_open() {
            if self.discovery.open {
                self.discovery.open = false;
            } else {
                // Opened from the keyboard, so there is no button to hand the
                // focus back to when it closes.
                opened |= self.open_discovery(surface, None);
            }
        }
        opened
    }

    /// The keys that reach the panels: settings, the device window and full
    /// screen - how a keyboard, and whatever button a remote offers beside the
    /// DPAD, gets to them at all.
    ///
    /// A dialog owns the screen while it is up, so none of these opens a panel
    /// behind one, and a picker is a modal of its own and owns them the same
    /// way. The magnified viewport's bar is taken down before any of them acts,
    /// so that the two are never up at once - see [`crate::tilebar`].
    fn keys_of_the_application(&mut self, surface: Surface, keys: &Keys) {
        let ctx = surface.ctx;
        // A dialog owns the screen while it is up: nothing behind it answers the
        // pointer, and the keys that open a panel are spent the same way, so one
        // dialog can never be stacked on another.
        let dialog_open = self.dialog_open_for_panels();
        // On the wall the panel is already on the screen in front; only a
        // secondary window needs the wall brought forward, and it asks for that
        // from its own key handler.
        if self.panel_keys(keys.settings, keys.devices, surface.kind) {
            surface.raise_wall(self);
        }
        // The layout picker is a modal of its own, like the settings and the
        // device windows above - a full screen behind it is another change to
        // a picture the viewer cannot see past. F1 and F2 name it explicitly
        // for the same reason.
        let picker_open = self.layout_picker.is_open()
            || self.portrait_aspect_picker.is_open()
            || self.combined_info_picker.is_open();
        if keys.fullscreen && !dialog_open && !picker_open {
            if surface.is_wall() {
                let enabled = !self.fullscreen;
                self.set_fullscreen(ctx, enabled);
            } else {
                // The window itself is taken out of `self.windows` while it is
                // painted, so it cannot be reached from here. Its own key
                // handler applies this once the shared pipeline returns.
                self.fullscreen_toggle_window = surface.window_id();
                // The hand-off reads this pending toggle to keep an arrow in
                // the same press from putting the ring on a bar this frame is
                // about to hide. A frame that brings the bars back leaves it
                // alone, the same as the wall's `set_fullscreen`.
            }
        }
        // A key that opens a panel, or changes the shape of the wall, is not the
        // magnified viewport's bar's: it takes the bar down before it acts, so
        // the two are never up at once. See [`crate::tilebar`]. The page keys are
        // the exception while the strip has the focus - there they are the
        // events, and a bar that went down on them would take the strip with it.
        //
        // A pinned strip is none of their business: it is not a layer the keys
        // step out of, it is part of the picture, and the picture is what they
        // act on. Taken down here it would stay down - a page key at the end of
        // the channel list steps nowhere, and there is no press that brings a
        // pinned strip back. See [`Self::tile_bar_pinned`].
        let pages_are_the_strips = self.strip_has_focus(ctx);
        // A key spent under a dialog is spent doing nothing, so it must not take
        // the magnified viewport's bar down as a side effect either.
        if !dialog_open
            && !self.tile_bar_pinned()
            && (keys.settings
                || keys.devices
                || keys.fullscreen
                || (!pages_are_the_strips
                    && (keys.page_prev || keys.page_next)
                    && (surface.is_wall() || self.scheduler.is_zoomed()))
                || keys.layout.iter().any(|pressed| *pressed))
        {
            self.tile_bar.hide();
        }
    }

    /// Whether the strip under the bar has the keyboard.
    ///
    /// Its arrows are its own, and the page keys are the events rather than the
    /// wall's pages: one press cannot mean both. It is also the one focus the
    /// navigation layer does not own - see the two rules at the end of a frame.
    pub(super) fn strip_has_focus(&self, ctx: &egui::Context) -> bool {
        self.timeline_id()
            .is_some_and(|id| ctx.memory(|memory| memory.focused()) == Some(id))
    }

    /// Whether the remote's ring stands on one of the strip's controls.
    ///
    /// The seat does not count: it draws nothing, so a press answered from it
    /// is a press nobody can see being answered. A control does.
    pub(super) fn bar_has_focus(&self, ctx: &egui::Context) -> bool {
        ctx.memory(|memory| memory.focused())
            .is_some_and(|focused| tilebar::index_of(focused).is_some())
    }

    /// Whether a picker or a file window owns the wall's layout keys.
    ///
    /// The digits and the page keys are spent while one is up, so a press
    /// cannot change the wall behind a window the viewer is not looking at.
    fn layout_keys_are_spent(&self) -> bool {
        self.any_panel_is(Self::LAYOUT_PANELS)
    }

    /// Page keys: the wall turns pages, a magnified surface steps its channels.
    ///
    /// A secondary window's grid stands on one page and does not turn it; its
    /// magnified picture steps the cameras that page shows, not the whole
    /// channel list. While the strip has the focus these keys are its events,
    /// answered by `keys_off_the_grid` instead.
    fn keys_of_the_page(&mut self, surface: Surface, keys: &Keys) {
        if self.layout_keys_are_spent() || self.strip_has_focus(surface.ctx) {
            return;
        }
        if surface.is_wall() {
            // A page key turns the page from wherever the focus is, but the
            // bounce at the edge belongs to a focus standing on a page button.
            let on_page_button = self.page_button_has_focus(surface.ctx);
            if keys.page_prev {
                self.page_command(false, on_page_button);
            }
            if keys.page_next {
                self.page_command(true, on_page_button);
            }
        } else if self.scheduler.is_zoomed() {
            if keys.page_prev {
                self.step_zoom_on(surface, false);
            }
            if keys.page_next {
                self.step_zoom_on(surface, true);
            }
        }
    }

    /// The layout digits, on whichever surface read them.
    ///
    /// A window shows one page but its grid is still the viewer's to choose;
    /// the same command the toolbar and the picker use answers the digits here.
    fn keys_of_the_layout(&mut self, keys: &Keys) {
        if self.layout_keys_are_spent() {
            return;
        }
        for (slot, pressed) in keys.layout.iter().enumerate() {
            if !*pressed {
                continue;
            }
            if self.is_portrait() {
                if let Some(layout) = GridLayout::PORTRAIT.get(slot) {
                    self.set_layout(*layout);
                }
            } else {
                // The digit is the viewport count; the last slot is `0`,
                // which stands for the ten-cell layout. 12, 13 and 16 have
                // no digit.
                let digit = if slot == 9 { 0 } else { slot as u8 + 1 };
                if let Some(layout) = GridLayout::for_digit(digit) {
                    self.set_layout(layout);
                }
            }
        }
    }

    /// The magnified viewport's keys: one channel, not a grid.
    ///
    /// This is the frame with nothing focused, which is why it is the one that
    /// steps channels: with the remote on the bar's controls the keys are
    /// [`Self::keys_off_the_grid`]'s, and with it on the strip the strip reads
    /// them itself - the time moves under a cursor that does not, and a held key
    /// walks further the longer it is held. See [`XgViewApp::timeline_input`].
    fn keys_of_the_magnified(&mut self, surface: Surface, keys: &Keys) {
        let ctx = surface.ctx;
        let bar_owns_keys = self.tile_bar.is_open()
            && ctx.memory(|memory| memory.focused()).is_some_and(tilebar::owns);
        if bar_owns_keys {
            return;
        }
        // A magnified viewport is one channel, not a grid: Right and Left
        // are the next and previous channel in channel order, and Up and
        // Down have no grid to walk, so they go straight to the bars.
        if keys.left {
            self.step_zoom_on(surface, false);
        }
        if keys.right {
            self.step_zoom_on(surface, true);
        }
        if keys.down {
            // Upright, the pinned strip stands along the bottom of the picture
            // and Down points straight at it: the ring goes onto its first
            // control, which is the answer the confirm key gives as well. It
            // used to hand the keys down to the status row - which on this wall
            // is under the strip, so the press walked past the controls the
            // viewer was aiming at.
            //
            // Asked for rather than done: the arrows this frame are egui's as
            // well, and it spends them at the end of the frame walking the focus
            // by geometry - off the very control this frame has just given it.
            // See [`Self::claim_the_strip`].
            if self.tile_bar_pinned() {
                self.strip_claims.insert(surface.kind.window_id());
            } else {
                // A floating bar is not up unless it has been asked for, and
                // the status row is what lies below the picture.
                self.hand_off_on(surface, Bar::Status);
            }
        }
        if keys.up {
            self.hand_off_on(surface, Bar::Toolbar);
        }
        // The confirm key brings the viewport's bar up rather than unwinding
        // the magnification: Back is the way out now, a layer at a time. A
        // held key is not a second press.
        //
        // A floating bar appears without its selection drawn - the focus is put
        // on its seat, not on a control - and the first arrow is what lights
        // it. A bar that is already up is entered the same way, without being
        // shown again.
        //
        // A pinned strip is not that bar: see [`Self::claim_the_strip`]. The
        // confirm key latches no direction for egui to spend, so this request
        // sticks on the frame it is made; only the arrow waits a frame.
        //
        // It comes up along the bottom: the remote asks for it without
        // pointing at an edge, and the status side is where the hand and the
        // eye expect a strip of controls.
        if keys.enter && keys.enter_fresh {
            if !self.tile_bar.is_open() {
                self.tile_bar.show(tilebar::Dock::Bottom, Instant::now());
            }
            if self.tile_bar_pinned() {
                self.claim_the_strip(surface);
            } else {
                surface.request_focus(tilebar::seat());
            }
        }
    }

    /// Puts the ring on the first control of a pinned strip that can be pressed.
    ///
    /// A pinned strip is not a layer a key opens - it is part of the picture and
    /// it is up already - so a press asking for it is the viewer asking for the
    /// ring, and the ring goes where a press would land. On the seat it drew
    /// nothing, and a press answered by nothing on screen reads as a press the
    /// program did not hear. An all-grey strip has no control to hold it and
    /// keeps the seat, which still takes the keys and still answers Back.
    ///
    /// **An arrow cannot be answered here on its own frame.** egui reads the
    /// arrows before the frame's keys are handed out and spends them when the
    /// frame ends, walking the focus by geometry from whatever holds it - and a
    /// widget given the focus on that frame has no lock to stop it: a lock only
    /// takes hold on a widget that had the focus last frame (`Memory::
    /// set_focus_lock_filter`). A ring put on the first control by a Down was
    /// therefore walked off it as the frame ended, onto whatever the layout had
    /// below: on a recording, whose strip is three lines deep, the fit button on
    /// the second - the fifth control of thirteen, which is where a viewer saw
    /// the ring appear and asked why. Nothing is latched on the frame after a
    /// press, so an arrow asks for the ring through `strip_claims` and it
    /// is put down as the next frame begins. The confirm key latches no
    /// direction and may ask directly.
    fn claim_the_strip(&self, surface: Surface) {
        let target =
            self.first_live_control().map(tilebar::control).unwrap_or_else(tilebar::seat);
        surface.request_focus(target);
    }

    /// The navigation scope a bar's controls are registered under. Shared by
    /// both surfaces: the wall registers its rows as well as the window does,
    /// so a question about a bar has one name on every surface.
    fn bar_scope(bar: Bar) -> &'static str {
        match bar {
            Bar::Toolbar => "toolbar",
            Bar::Status => "status",
        }
    }

    /// Whether the remote's ring is on a bar of the surface that owns the keys.
    ///
    /// The wall answers from the cached ids it drew; a window answers from its
    /// own navigation layer, which is borrowed into the app while its frame is
    /// painted. One question, one entrance, with the answer's source decided
    /// by the surface.
    fn bar_has_focus_on(&self, surface: Surface, bar: Bar) -> bool {
        if surface.is_wall() {
            match bar {
                Bar::Toolbar => self.toolbar_has_focus(surface.ctx),
                Bar::Status => self.status_has_focus(surface.ctx),
            }
        } else {
            surface
                .focused()
                .and_then(|id| self.nav.scope_of(id))
                .is_some_and(|found| found == Self::bar_scope(bar))
        }
    }

    /// Hands the remote's ring to a bar on the surface that owns the keys.
    /// The wall's row is entered by its cached geometry, a window's by the
    /// first control of its scope; the target is never requested in another
    /// surface's context.
    fn hand_off_on(&mut self, surface: Surface, bar: Bar) {
        if surface.is_wall() {
            // The wall's own hand-off is gated on `chrome.visible`: an arrow
            // off the grid into a hidden bar must not wake it.
            self.hand_off(surface.ctx, bar);
            return;
        }
        // An F11 this frame asked for the picture alone: its bars are about to
        // go, and an arrow in the same press must not put the ring on a control
        // the next frame will not draw. Every other frame answers through the
        // navigation layer, whose scope is empty whenever its bar was not
        // drawn - that is the gate, and an idle snapshot taken before the keys
        // would only close a bar the viewer had just asked back.
        if surface
            .window_id()
            .is_some_and(|id| self.fullscreen_toggle_window == Some(id))
        {
            return;
        }
        if let Some(id) = self.nav.first_in_scope(Self::bar_scope(bar)) {
            surface.request_focus(id);
        }
    }

    /// Walk the grid with the arrow keys, whichever surface owns the keys.
    ///
    /// The wall and a secondary window read the same keys against the same
    /// planner. They differ only in *how* a step is delivered: the wall may have
    /// to hand a media key to the window in front (`navigate_command`), while a
    /// window's keys arrive in its own context with its page already borrowed,
    /// so it steps its scheduler directly. Passing the step in keeps the order
    /// and the blocked-edge test in one place; the caller decides what a blocked
    /// up or down leads to, because its bars are its own.
    ///
    /// Returns the outcome of a vertical press that hit the top or bottom edge,
    /// if any - the signal to hand the keys to the bar above or below.
    pub(super) fn walk_grid<F>(&mut self, keys: &Keys, mut step: F) -> Option<Direction>
    where
        F: FnMut(&mut Self, Direction) -> NavigateOutcome,
    {
        if keys.left {
            step(self, Direction::Left);
        }
        if keys.right {
            step(self, Direction::Right);
        }
        let down_blocked = keys.down && step(self, Direction::Down) == NavigateOutcome::Blocked;
        let up_blocked = keys.up && step(self, Direction::Up) == NavigateOutcome::Blocked;
        if up_blocked {
            Some(Direction::Up)
        } else if down_blocked {
            Some(Direction::Down)
        } else {
            None
        }
    }

    /// The arrows walk this surface's grid, and Confirm magnifies what has the
    /// focus. An arrow off the top or bottom hands the keys to this surface's
    /// bar: `hand_off_on` answers for the wall's cached ids or the borrowed
    /// window's navigation layer. A hidden bar needs no gate here - its scope
    /// was never registered, so `first_in_scope` finds nothing.
    ///
    /// A window steps its own scheduler directly. Calling `navigate_command`
    /// here would look the window up in `self.windows`, where it is not while
    /// its viewport is being drawn, and clear `active_view` on the way.
    fn keys_of_the_grid(&mut self, surface: Surface, keys: &Keys) {
        if let Some(edge) = self.walk_grid(keys, |app, dir| {
            if surface.is_wall() {
                app.navigate_command(dir)
            } else {
                app.navigate(dir)
            }
        }) {
            match edge {
                Direction::Up => self.hand_off_on(surface, Bar::Toolbar),
                Direction::Down => self.hand_off_on(surface, Bar::Status),
                _ => {}
            }
        }
        if keys.enter {
            self.magnify_command();
        }
    }

    /// A vertical arrow in the layout editor goes to the cell that is really
    /// above or below the one under the ring. The row scopes only carry seats;
    /// a wide cell covers several rows, so the nearest overlapping shape is
    /// picked from the grid itself.
    fn editor_vertical_target(&self, focused: Id, dir: Dir) -> Option<Id> {
        let state = self.layout_editor.payload.as_ref()?;
        let index = (0..state.grid.cells().len())
            .find(|&i| egui::Id::new(("layout-editor-cell", i)) == focused)?;
        state
            .vertical_neighbor(index, dir)
            .map(|next| egui::Id::new(("layout-editor-cell", next)))
    }

    /// The keys a control of the navigation layer answers.
    ///
    /// The arrow moves by declaration - the scope's order, then its exits - and
    /// not by geometry. Answered before the Back handling below, so that Back
    /// still unwinds a window.
    pub(super) fn keys_of_the_layer(
        &mut self,
        ctx: &egui::Context,
        keys: &Keys,
        nav_kind: Option<Kind>,
    ) {
        // A value control - a drag value, or the language button - takes
        // its step from the sideways presses recorded here; the widget
        // applies it as it is drawn this frame. Left steps down and Right
        // up, the way a slider reads them.
        if matches!(nav_kind, Some(Kind::DragValue) | Some(Kind::Cycle)) {
            if keys.left {
                self.nav.step_value(-1);
            }
            if keys.right {
                self.nav.step_value(1);
            }
        }
        // Up and Down always move the focus. A value control - slider, drag
        // value, text field or cycling button - answers its sideways keys
        // itself, so they never reach here; a plain control walks with all
        // four.
        let dir = match nav_kind {
            Some(Kind::Slider) | Some(Kind::DragValue) | Some(Kind::Text) | Some(Kind::Cycle) => {
                if keys.up {
                    Some(Dir::Up)
                } else if keys.down {
                    Some(Dir::Down)
                } else {
                    None
                }
            }
            _ => {
                if keys.up {
                    Some(Dir::Up)
                } else if keys.down {
                    Some(Dir::Down)
                } else if keys.left {
                    Some(Dir::Left)
                } else if keys.right {
                    Some(Dir::Right)
                } else {
                    None
                }
            }
        };
        if let (Some(dir), Some(focused)) = (dir, ctx.memory(|memory| memory.focused())) {
            let editor_target = if self.layout_editor.is_open() && matches!(dir, Dir::Up | Dir::Down) {
                self.editor_vertical_target(focused, dir)
            } else {
                None
            };
            match editor_target.or_else(|| self.nav.step(focused, dir)) {
                Some(target) => {
                    ctx.memory_mut(|memory| memory.request_focus(target));
                }
                None => {
                    if dir == Dir::Down
                        && matches!(
                            self.nav.scope_of(focused),
                            Some("settings-body" | "dialog-body")
                        )
                    {
                        // The press had nowhere to move the focus, which is
                        // the case at the end of a tab or a long form: what
                        // follows the last control is text with no stop in
                        // the ring. A remote has no wheel, so the press moves
                        // the body instead. Asked for here rather than
                        // applied here: only a scroll area that is being
                        // drawn reads a scroll request.
                        let points = ctx.screen_rect().height() * REMOTE_SCROLL_FRACTION;
                        self.body_scroll = Some(points);
                    }
                }
            }
        }
    }

    /// The keys the bars, the panels and the windows answer, while the wall does
    /// not have them.
    ///
    /// The layer ends the chain: with the wall not holding the keys, one of
    /// these surfaces has them, and nothing below this point is reached.
    fn keys_off_the_grid(&mut self, surface: Surface, keys: &Keys) {
        let ctx = surface.ctx;
        // The recording's strip has the focus: its arrows are its own and it
        // reads them itself, and the page keys are the events - the marks on the
        // strip and the two buttons on the bar are the same list. Back is not
        // answered here: it still unwinds the bar below, which is the layer the
        // strip lives in.
        if self.strip_has_focus(ctx) {
            if keys.page_prev {
                self.jump_event(false);
            }
            if keys.page_next {
                self.jump_event(true);
            }
            // And the confirm key is the calendar's: it picks the day the ring is
            // on. The strip itself has nothing to confirm, and the date axis is
            // the one row where a press has to mean "this one".
            if keys.enter {
                self.pick_day_cursor();
            }
        }
        // egui has walked the focus already - and dropped it, if this was
        // Escape. Back is therefore one step out of the controls and not
        // two: a panel opened over the wall closes, and otherwise the wall
        // takes the keys back.
        if keys.back {
            #[cfg(juanz)]
            if crate::juanz::close(ctx) {
                return;
            }
            // Back unwinds one layer at a time, and the magnified viewport's
            // bar is a layer: it goes first, before the panels behind it and
            // long before the magnification. The focus goes back to the wall
            // with it, or the next press would be read by nothing at all.
            //
            // A call is a layer of its own, above the bar: Back ends it, the
            // same as the handset, and leaves the picture where it is.
            if self.talking {
                self.set_talking(false);
                // The handset is the call's one control and the microphone is
                // the control the row goes back to: Back ends the call the same
                // way the handset does, so the ring lands where the handset's
                // press would have put it - on the microphone, not on whichever
                // control happens to hold that index now. See
                // [`XgViewApp::ring_follows_the_call`].
                self.ring_follows_the_call(BarPress::on(surface), TileBarAction::Hangup);
            } else if self.tile_bar.is_open() && !self.tile_bar_pinned() {
                self.tile_bar.hide();
                self.leave_controls(ctx);
            } else if self.layout_editor.is_open_on(surface.kind) {
                // The editor hangs over the Custom page: Back leaves it and
                // puts that page back on the surface that opened it, with the
                // ring on the control that asked for it.
                let owner = self.layout_editor.owner();
                let restore_focus = self.layout_editor.close_restoring();
                self.set_restore_focus(restore_focus, owner);
                self.layout_picker.open_on((), owner.window_id());
                self.layout_picker_tab = Some(PickerTab::Custom);
                // Keep the control that first opened the picker: leaving the
                // editor and then backing out of the picker still has to
                // return the ring to it. Clearing this here lost it forever.
            } else if self.portrait_aspect_picker.is_open() {
                let restore_focus = self.portrait_aspect_picker.close_restoring();
                self.set_restore_focus(restore_focus, SurfaceKind::Wall);
            } else if self.discovery.open {
                self.discovery.open = false;
                let restore_focus = self.discovery.from.take();
                self.set_restore_focus(restore_focus, SurfaceKind::Wall);
            } else if self.show_settings {
                self.show_settings = false;
            } else {
                // Nothing else is a layer, so what is left is the ring. On a
                // pinned strip it is the ring alone: the strip is not a layer to
                // back out of - it is up for as long as the picture is magnified
                // - so Back cannot mean the strip, and it is not the
                // magnification either. The strip lets go of the keyboard and
                // the picture takes it back, which is the state the viewer was
                // in before a ring was asked for. A second Back finds nothing
                // focused and is `back`'s own answer, the way out. See
                // [`Self::tile_bar_pinned`].
                //
                // Unless the last frame ended on the seat. The seat draws no
                // ring and still owns the keyboard: a finger on the switch
                // between a picture and its recording leaves it behind, and so
                // does the wait for the box's answer on the way in, which holds
                // the keys on the seat for as long as the strip is one waiting
                // mark. A fast answer lands before any frame has done that, a
                // slow one leaves the seat focused in the recording that opens
                // - the same invisible cursor either way. There is no ring for
                // this press to put away, so it goes straight to `back`: one
                // press, the way out. Read from `focus_at_end`, the focus the
                // last frame ended on, and not from this one's: egui drops the
                // focus on a Back/Escape press before the key is handed out,
                // and a ring that was there a frame ago would read as none.
                // See [`Self::start_playback`] and `tile_bar_overlay`.
                if self.tile_bar_pinned() && self.focus_at_end == Some(tilebar::seat()) {
                    self.back(surface);
                } else {
                    self.leave_controls(ctx);
                }
            }
        } else if keys.down
            && !self.show_settings
            && (self.bar_has_focus_on(surface, Bar::Toolbar))
        {
            // Below the bar there is only the wall, so the arrow that walks
            // off the bottom of it hands the keys back.
            self.leave_controls(ctx);
        } else if keys.up && self.tile_bar_pinned() && self.any_zoomed()
            && self.bar_has_focus(ctx)
        {
            // Upright, the strip stands under the picture, so Up from it points
            // at the picture - and there is nothing else up there to hand the
            // keys to. It therefore answers what Back answers: the ring goes and
            // the picture keeps the keyboard. Up unwinds no magnification of its
            // own here; that is the second Back, once nothing has the ring.
            self.leave_controls(ctx);
        } else if keys.up
            && (self.bar_has_focus_on(surface, Bar::Status))
        {
            // The status row is below the wall, so the arrow back to the
            // wall from it is Up, the mirror of the one that came down.
            self.leave_controls(ctx);
        }
        if keys.enter {
            let focused = ctx.memory(|memory| memory.focused());
            let forward = if focused == Some(Id::new("portrait-prev-page")) {
                Some(false)
            } else if focused == Some(Id::new("portrait-next-page")) {
                Some(true)
            } else {
                None
            };
            if let Some(forward) = forward {
                // The two portrait arrows are `ui.interact(.., Sense::click())`
                // widgets, so egui turns a confirm key left in the queue into a
                // fake click on the focused one and `portrait_page_buttons`
                // turns the page a *second* time. This branch owns the press:
                // take both synonyms before anything is drawn.
                ctx.input_mut(|input| consume_any(input, &CONFIRM_KEYS));
                self.page_command(forward, true);
            }
        }
    }

    /// The control the window that owns the screen opens on, when one is up.
    ///
    /// Only the windows that take the whole screen - the picker and the prompts.
    /// The settings panel is left out on purpose: it is an overlay over a wall
    /// the viewer is still watching, and losing the ring from it means the
    /// arrows go back to the wall, which is where they were before it opened.
    fn screen_anchor(&self) -> Option<Id> {
        for (open, anchor) in [
            (self.file_picker.is_open(), self.file_picker.anchor),
            (self.layout_editor.is_open(), self.layout_editor.anchor),
            (self.layout_picker.is_open(), self.layout_picker.anchor),
            (self.portrait_aspect_picker.is_open(), self.portrait_aspect_picker.anchor),
            (self.passphrase.is_open(), self.passphrase.anchor),
            (self.camera_edit.is_open(), self.camera_edit.anchor),
            (self.remove_confirm.is_open(), self.remove_confirm.anchor),
            (self.system_confirm.is_open(), self.system_confirm.anchor),
            // The save panel is opened by a press on the bar, and a press moves
            // no focus in this program - so the ring stayed on the bar behind
            // the window, and every arrow walked the bar instead of the panel.
            (self.download_panel.is_open(), self.download_panel.anchor),
        ] {
            if open {
                return anchor;
            }
        }
        None
    }

    /// Whether a direction key is pressed this frame, held or fresh.
    ///
    /// A held key counts: the focus is gone, and whichever arrow is walking it
    /// is the one that has to bring it back.
    fn direction_pressed(ctx: &egui::Context) -> bool {
        ctx.input(|input| {
            input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key {
                        key: Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown,
                        pressed: true,
                        ..
                    }
                )
            })
        })
    }

    /// The one key pipeline both surfaces run.
    ///
    /// The wall and a secondary window differ in *where* the widgets were drawn,
    /// not in what a key means. Passing the surface in keeps the waiting strip,
    /// the confirm key, the recording's timeline and the layered Back in one
    /// place: a secondary window used to carry a shortened copy of this body,
    /// and every rule added here had to be rediscovered there.
    /// Back closes the innermost application window, in the context that
    /// painted it. One entrance for the full pipeline and for a surface whose
    /// own modal has stood the rest of the pipeline down: without the second
    /// call a form opened in a secondary window had no Back at all, because
    /// the wall's context never sees that viewport's key events.
    ///
    /// Only the owner answers. A Back pressed on the wall must not close a
    /// form another screen is looking at.
    pub(super) fn back_out_of_modal(&mut self, surface: Surface) -> bool {
        let ctx = surface.ctx;
        let kind = surface.kind;
        let mine = |owner: SurfaceKind| owner == kind;
        let any = (self.passphrase.payload.as_ref().is_some_and(|prompt| !prompt.working)
            && mine(SurfaceKind::Wall))
            || (self.camera_edit.is_open() && mine(self.camera_edit.owner()))
            || (self.remove_confirm.is_open() && mine(self.remove_confirm.owner()))
            || (self.layout_picker.is_open() && mine(self.layout_picker.owner()))
            || (self.layout_editor.is_open() && mine(self.layout_editor.owner()))
            || (self.system_confirm.is_open() && mine(SurfaceKind::Wall))
            || (self.download_panel.is_open() && mine(SurfaceKind::Wall));
        if !any || !self.dialog_back_pressed(ctx) {
            return false;
        }
        if self.passphrase.is_open() && kind == SurfaceKind::Wall {
            self.passphrase.close();
            // Backing out of it leaves the export or import unasked for, and
            // the button behind the prompt takes the focus again.
            let restore_focus = self.file_dialog_anchor.take().or(self.restore_focus);
            self.set_restore_focus(restore_focus, SurfaceKind::Wall);
        } else if self.remove_confirm.is_open_on(kind) {
            // The focus goes back to the button that opened it, which is then
            // forgotten: a closed window does not keep pointing at one. It
            // goes back in that same surface's context - a focus requested in
            // the wall would name a widget the wall never drew.
            let owner = self.remove_confirm.owner();
            let restore_focus = self.remove_confirm.close_restoring();
            self.set_restore_focus(restore_focus, owner);
        } else if self.system_confirm.is_open() && kind == SurfaceKind::Wall {
            let restore_focus = self.system_confirm.close_restoring();
            self.set_restore_focus(restore_focus, SurfaceKind::Wall);
        } else if self.camera_edit.is_open_on(kind) {
            let owner = self.camera_edit.owner();
            let restore_focus = self.camera_edit.close_restoring();
            self.set_restore_focus(restore_focus, owner);
        } else if self.layout_editor.is_open_on(kind) {
            // The editor owns the surface it was opened from, so Back leaves
            // it there and puts the Custom page back underneath on that same
            // screen, with the ring on the control that opened it.
            let owner = self.layout_editor.owner();
            let restore_focus = self.layout_editor.close_restoring();
            self.set_restore_focus(restore_focus, owner);
            self.layout_picker.open_on((), owner.window_id());
            self.layout_picker_tab = Some(PickerTab::Custom);
        } else if self.layout_picker.is_open_on(kind) {
            // The picker is owned by the surface that opened it, so the same
            // Back closes it on either screen and puts the ring back there.
            // This used to live in the grid's own key chain, which a window
            // showing a modal never reached.
            let owner = self.layout_picker.owner();
            let restore_focus = self.layout_picker.close_restoring();
            self.set_restore_focus(restore_focus, owner);
        } else if self.download_panel.is_open() && kind == SurfaceKind::Wall {
            let restore_focus = self.download_panel.close_restoring();
            self.set_restore_focus(restore_focus, SurfaceKind::Wall);
        }
        true
    }

    pub(super) fn handle_keys_on(&mut self, surface: Surface) {
        let ctx = surface.ctx;
        // The PIN prompt owns the keypad while it is up, on whichever surface
        // asked for it. Digits build the PIN, Backspace removes one, Enter
        // verifies and Back (Escape or the remote's BrowserBack) cancels;
        // every other key is spent here so a digit cannot also change a layout
        // and a Back cannot close a panel behind the prompt. This runs before
        // the wall-only guard:
        // a prompt owned by a window must be answered in that window's own
        // context, where its widgets were drawn.
        if self.access_pin.is_open_on(surface.kind) {
            let digits = [
                Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4,
                Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9,
            ];
            let mut digit: Option<&str> = None;
            let mut delete = false;
            let mut cancel = false;
            let mut dir = None;
            ctx.input_mut(|input| {
                let none = egui::Modifiers::NONE;
                for (index, key) in digits.iter().enumerate() {
                    if input.consume_key(none, *key) {
                        digit = Some(match index { 0 => "0", 1 => "1", 2 => "2", 3 => "3", 4 => "4", 5 => "5", 6 => "6", 7 => "7", 8 => "8", _ => "9" });
                    }
                }
                delete = input.consume_key(none, Key::Backspace);
                // Escape and the remote's Back both cancel, the same two keys
                // every other dialog closes on through `dialog_back_pressed`.
                // A keypad reachable by remote needs the same way out: without
                // BrowserBack here the remote has no key that dismisses the
                // prompt, and the press fell through with nothing answering.
                // Backspace is deliberately not one of them - here it deletes
                // a digit. During the start-up lock `startup_lock_input` takes
                // both keys first, so this only answers the ordinary prompt.
                cancel = consume_any(input, &BACK_KEYS);
                // The arrows walk the pad's ring, the same declaration the
                // other dialogs use: four row scopes, each a row. Taking them
                // here stops the wall behind the modal from stepping too.
                if input.consume_key(none, Key::ArrowLeft) { dir = Some(Dir::Left); }
                if input.consume_key(none, Key::ArrowRight) { dir = Some(Dir::Right); }
                if input.consume_key(none, Key::ArrowUp) { dir = Some(Dir::Up); }
                if input.consume_key(none, Key::ArrowDown) { dir = Some(Dir::Down); }
                // F1 must not open settings behind the prompt. Enter and Space
                // are deliberately left in the queue: egui turns either into
                // a click on the focused key, which is what makes a remote's
                // confirm press the button the ring is standing on.
                for key in [Key::F1, Key::F2, Key::F11] {
                    input.consume_key(none, key);
                }
            });
            if let (Some(direction), Some(focused)) =
                (dir, ctx.memory(|memory| memory.focused()))
            {
                if let Some(target) = self.nav.step(focused, direction) {
                    ctx.memory_mut(|memory| memory.request_focus(target));
                }
            }
            if let Some(prompt) = self.access_pin.payload.as_mut() {
                // Only a real edit clears the last error. Clearing it on
                // every frame removed the answer to a wrong PIN before the
                // window had a chance to draw it, so Confirm looked dead.
                if digit.is_some() || delete {
                    if let Some(d) = digit { prompt.entered.push_str(d); }
                    if delete { prompt.entered.pop(); }
                    prompt.error = None;
                }
            }
            // The keypad has no Confirm: once the sequence is as long as the
            // stored PIN it checks itself, whether typed on the number row
            // or pressed on the keypad. Enter still submits early.
            let entered = self.access_pin.payload.as_ref()
                .map(|p| p.entered.clone()).unwrap_or_default();
            let submitted = digit.is_some() && self.auto_check_pin(&entered);
            if submitted {
                // Carry the ring's place into the replay. A panel the action
                // opens takes the ring itself; a grid, a zoom or an unlock
                // changes only the picture, so the ring comes back here.
                let from = self.access_pin.close_restoring();
                self.replay_focus = Some((from, surface.kind));
            } else if digit.is_some() && entered.len() >= self.pin_ready() {
                let error = self.pin_failure();
                if let Some(prompt) = self.access_pin.payload.as_mut() {
                    prompt.entered.clear();
                    prompt.error = Some(error);
                }
            }
            if cancel {
                self.access.pending = None;
                self.replay_focus = None;
                let restore_focus = self.access_pin.close_restoring();
                self.set_restore_focus(restore_focus, surface.kind);
            }
            return;
        }
        // The PIN setup owns its two fields the same way. Back closes this
        // dialog, never the settings panel behind it: the passphrase window
        // has this hand-back, and without one the press walks on and closes
        // the panel the dialog was opened from.
        if self.pin_setup.is_open_on(surface.kind) {
            // A PIN is digits only. Drop every text event that is not one
            // before the fields see it - egui 0.32 has no character filter,
            // and cleaning the string afterwards leaves the caret sitting on
            // a character that is no longer there.
            ctx.input_mut(|input| {
                input.events.retain(|event| match event {
                    egui::Event::Text(text) => text.chars().all(|c| c.is_ascii_digit()),
                    _ => true,
                });
            });
            // A panel hotkey must not open a second panel under this one.
            // Arrows, Enter and Space still belong to the navigation ring,
            // and Backspace to the field being typed into.
            ctx.input_mut(|input| {
                for key in [Key::F1, Key::F2, Key::F11] {
                    input.consume_key(egui::Modifiers::NONE, key);
                }
            });
            if self.dialog_back_pressed(ctx) {
                let restore_focus = self.pin_setup.close_restoring();
                self.set_restore_focus(restore_focus, surface.kind);
            }
            // Do not return: the ring still has to walk the two fields and
            // the two buttons. The Back press is already out of the queue,
            // so the settings panel cannot answer the same press again.
        }
        // A panel drawn on the wall has no copy in a secondary window. Its keys
        // are answered in the wall's context; letting a window step into one of
        // these branches would move the focus of a widget this context never
        // drew. The settings and the device window are the exception: F1/F2 are
        // application keys and their guards decide when one may close.
        if !surface.is_wall()
            && (self.any_panel_is(Self::WALL_ONLY_PANELS)
                || self.foreign_modal_is_up(surface.kind))
        {
            return;
        }
        // A swap in flight owns Escape: the first Back cancels the drag rather
        // than unwinding the wall underneath it.
        if self.swap_drag.is_some()
            && ctx.input(|input| input.key_pressed(Key::Escape))
        {
            self.cancel_swap_drag(ctx);
            ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, Key::Escape));
            return;
        }
        // The ring a direction press asked for, put down before anything of this
        // frame can be read against it - and before the early ways out below, so
        // that a request made on the frame a window opened is not left lying
        // about to be answered a minute later. The press is one frame behind the
        // request by design: see [`Self::claim_the_strip`].
        if self.strip_claims.remove(&surface.kind.window_id())
            && self.tile_bar.is_open()
            && self.tile_bar_pinned()
        {
            self.claim_the_strip(surface);
        }
        // The old mouse dialog owns the keyboard while it is up. Its own
        // keybindings and egui's focus walk are how a viewer moves around it,
        // and the arrows and Back taken out of the queue below would reach
        // neither; it is left to close itself, by its Cancel button or the Esc
        // it reads.
        //
        // The viewer's own picker is different: its rows are walked by the very
        // navigation layer below, so handing the keys back to it is what makes
        // Up and Down move the ring and Back close the window.
        //
        // Read as the frame began rather than now: a Back that has just closed
        // the dialog is the dialog's to answer, and it is the same press that a
        // `file_dialog_open` read here would find still in the queue and hand to
        // the wall - closing the panel the dialog was opened from.
        if self.file_dialog_keys && !self.file_picker.is_open() {
            return;
        }

        // The combined-info picker handles its own keyboard: arrows move the
        // selection within and between columns, Enter moves an item, Back
        // closes.  All consumed here so the rest of `handle_keys` — the wall,
        // the nav walk — does not also act on them.
        if self.combined_info_picker.is_open() {
            self.handle_combined_info_keys(ctx);
            return;
        }

        // Android: a field's edit confirmation is dropped the moment the focus
        // leaves it - whether by an arrow, a click, or Back. Without this, a
        // field confirmed once would raise the keyboard again on re-entering
        // it, and a walk from one field to the next would carry the keyboard
        // along. `set_wanted` already gates on `editing == focused`, so a stale
        // value would not raise the keyboard on the wrong field, but clearing
        // it here keeps the state honest.
        #[cfg(target_os = "android")]
        {
            let focused = ctx.memory(|memory| memory.focused());
            if self.editing.is_some_and(|e| focused != Some(e)) {
                self.editing = None;
            }
        }

        // The question the first Back asks on the wall is answered by a second
        // Back and by nothing else. Any *input* between the two presses - a
        // direction, a click, the key that opens a panel - was the viewer doing
        // something else, and calls it off.
        //
        // Input, and not the frame: the wall repaints several times a second on
        // its own, and a rule that cancelled on a frame would take the question
        // down before it could be read.
        if self.exit_armed.is_some() && Self::input_other_than_back(ctx) {
            self.exit_armed = None;
        }

        // Every Back key closes the picker, on every platform: Escape on a
        // desktop, Escape on a television (where BACK *is* Escape), the remote's
        // BrowserBack and a keyboard's Backspace. Read here, before the shared
        // window handling below, and consumed so the panel behind it does not
        // also answer the press. The save field keeps its Backspace: there it
        // deletes a character, see [`XgViewApp::picker_back`].
        if self.file_picker.is_open() && Self::picker_back(ctx, self.typing(ctx)) {
            // A footer asking whether to replace a file is a question of its
            // own: the first Back takes the question down, leaving the folder
            // and the window where they were. Closing out from under it would
            // throw away the name the viewer has just typed.
            let asked = self
                .file_picker
                .payload
                .as_mut()
                .is_some_and(|picker| picker.dismiss_ask());
            if !asked {
                self.file_picker_cancelled = true;
            }
            // Closing is left to the window's own answer, which clears the
            // dialog's flags. Doing it here would leave `file_job` set and
            // the keyboard swallowed by a window that is no longer up.
            return;
        }

        // A window this application opened is the innermost layer: Back closes
        // it, whatever inside it has the focus. A field's caret must not hold it
        // open - Back on the first field would otherwise hand the focus back to
        // that same field, and the window could never be left.
        // A prompt whose passphrase is being stretched is the exception: it is
        // the one thing on this side of the answer that cannot be backed out of,
        // because the answer would then have nowhere to go.
        if self.back_out_of_modal(surface) {
            return;
        }

        // A text field being typed into owns the letters, the paste and the
        // caret keys. Two kinds of key are taken away from it here.
        //
        // Back, because it is the remote control's only way out of a field: it
        // leaves the field and not the panel - one step - and the press after it
        // closes the panel.
        //
        // And the four directions, because a form with a field in the middle has
        // to be walkable past it. `TextEdit` reads its input through
        // `filtered_events`, so taking the arrows out of the queue before the
        // field is drawn keeps it from spending them on its caret. The focus
        // still moves: egui read the same events for its focus walk in
        // `begin_pass`, which happens before the keys are handed out.
        //
        // This is deliberately *not* `Context::wants_keyboard_input`, which is
        // true for any focused widget at all. The bars hand the focus to a
        // button whenever a panel opens, so asking that question would leave a
        // viewer unable to press anything - F1, F2, BACK, anything - from the
        // moment a panel appeared.
        //
        // A control on the navigation layer is the exception: its arrows are
        // answered by [`crate::nav`], a field among them included, because a
        // field in the middle of a form still has to be walkable past. Only the
        // keys that are not the arrows - the letters, Back - fall through to
        // the field.
        let nav_owns =
            ctx.memory(|memory| memory.focused()).is_some_and(|focused| self.nav.owns(focused));
        // A window that owns the screen keeps the keyboard even when none of its
        // controls has the focus - and a pointer press on its empty space is
        // exactly what takes the focus away: egui clears it, and nothing here
        // puts it back. The window then sat there with no ring, and the arrows
        // walked the wall behind it - a press that was supposed to move inside
        // the window moved the wall instead. So a direction press pulls the
        // focus back to the control the window opened on and is spent doing
        // that, the way a seat's first arrow is spent on the magnified bar's
        // first control. See `tilebar::first_arrow_target`.
        if !nav_owns && surface.is_wall() {
            if let Some(anchor) = self.screen_anchor() {
                if Self::direction_pressed(ctx) {
                    ctx.memory_mut(|memory| memory.request_focus(anchor));
                    ctx.input_mut(|input| {
                        for key in
                            [Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown]
                        {
                            input.consume_key(Modifiers::NONE, key);
                        }
                    });
                }
            }
        }
        // What the focused control keeps for itself: a slider is moved with
        // Left and Right, a drag value with Up and Down, and only the other
        // axis moves the focus. A plain control keeps neither.
        let nav_kind = if nav_owns {
            ctx.memory(|memory| memory.focused()).map(|focused| self.nav.kind(focused))
        } else {
            None
        };
        // The layer already knows what kind of control it focused, so a field
        // is one that registered as a kind that takes typed text - the same
        // answer `typing` gives at the end of the frame.
        let typing = nav_kind.is_some_and(Self::types);
        if typing && self.keys_of_the_field(ctx, nav_owns, nav_kind) {
            return;
        }

        let grid_owns = self.owner == Owner::Grid;
        // The magnified bar's own controls, and the strip under them: the two
        // answers the arrow keys are read against.
        let bar_owns = ctx.memory(|memory| memory.focused()).is_some_and(tilebar::owns);
        // While the box answers, the strip is one waiting mark and the seat is
        // the only place on it that can hold the focus. Take the arrows and the
        // confirm key away before they are read: there is no control to walk
        // onto, a second press is not another question, Left and Right step the
        // picture's channel only when the strip is not waiting, and the anchor
        // the switch is keeping is not the viewer's to give up. Back is left
        // alone - leaving the picture is still theirs to do.
        // A call that is up is the one exception: the strip is still showing
        // its handset, and a viewer must be able to hang up even in the wait.
        // See `tile_bar_entries`.
        if self.playback_is_asking() && !self.talking {
            ctx.input_mut(|input| {
                for key in [Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown] {
                    input.consume_key(Modifiers::NONE, key);
                }
                consume_any(input, &CONFIRM_KEYS);
            });
            if ctx.memory(|memory| memory.focused()) != Some(tilebar::seat()) {
                ctx.memory_mut(|memory| memory.request_focus(tilebar::seat()));
            }
        }
        let keys = Self::parse_keys(ctx, grid_owns, nav_owns, nav_kind, typing, bar_owns);
        // The remote is walking the strip itself: the ring is the viewer's own
        // cursor again, and the anchor that was holding it on one control lets
        // go. Left and right are the pair that walk the row; up and down are
        // the picture's, and the timeline's.
        if bar_owns && (keys.left || keys.right) {
            self.ring_anchor = None;
        }

        // The bar opens on a seat, which draws nothing: the first arrow steps
        // off it onto the first control, and every direction means the same
        // thing. Answered here, before either branch below, because the
        // magnified branch returns as soon as it sees one of the bar's ids -
        // and this used to be answered only when the wall did *not* own the
        // keys, an answer stored at the end of the last frame.
        let arrow = keys.left || keys.right || keys.up || keys.down;
        if let Some(first) = tilebar::first_arrow_target(
            self.tile_bar.is_open(),
            ctx.memory(|memory| memory.focused()),
            arrow,
        ) {
            ctx.memory_mut(|memory| memory.request_focus(first));
            // By the time `timeline_input` runs the focus is on `control(0)` -
            // a control, so `down_enters_strip` would answer yes, and Down
            // would put the focus straight into the strip on the very frame
            // it earned a button. The press is spent here. `begin_pass` reads
            // the raw events rather than this queue, so what stops egui
            // walking the focus is the seat's lock, not this.
            ctx.input_mut(|input| {
                for key in [Key::ArrowLeft, Key::ArrowRight, Key::ArrowUp, Key::ArrowDown] {
                    input.consume_key(Modifiers::NONE, key);
                }
            });
        }

        // The focus ring is armed here, before any of these keys is acted on:
        // what arms it is the keys that walk it, whatever else they end up
        // doing. See `ring_keys`.
        //
        // Not while a window of this program is up: the arrows are that
        // window's, and the ring is the wall's cursor - arming it here left a
        // focus box standing on the picture behind the save panel, drawn
        // around the magnified picture's own edge and outside the window that
        // was covering it, for the ring's whole idle after the window had gone.
        if Self::ring_armed_by(&keys, self.owner == Owner::Grid, self.modal_is_up()) {
            self.ring_seen = Some(Instant::now());
            self.ring_seen_on = surface.kind.window_id();
            self.ring_aimed = true;
        }

        // The magnified viewport's bar goes when the viewer stops using it, not
        // eight seconds after it opened: every key it answers keeps its clock
        // running. This is done here, before any of the branches below can
        // return - the bar's own keys are the navigation layer's, and that path
        // leaves this function early.
        if self.tile_bar.is_open()
            && (keys.left || keys.right || keys.up || keys.down || keys.enter || keys.back)
        {
            self.tile_bar.touch(Instant::now());
        }

        // The confirm key is a press on the control the ring is on, answered
        // here before the bar is drawn. The bar's controls are `ui.interact`
        // widgets with `Sense::click()`, so egui *also* turns a focused one's
        // Enter or Space into a fake click as it is drawn - see
        // `tilebar::draw`. One press therefore has to leave the queue here, in
        // both spellings, or the control fires twice: a toggle returns to where
        // it started, a speed walks two steps, a stepper jumps two marks. Only
        // Enter used to be taken, which is exactly why Space looked broken.
        //
        // Taken on a held frame too, so repeats cannot reach the widget as fake
        // clicks; only a fresh press does the activating. `enter_fresh` on its
        // own was not enough: it guarded this branch, not the widget's.
        //
        // Not while a window of this program is up: the bar stays on screen
        // behind one - a recording's bar behind the save panel it opened - and
        // a focus left on it would re-run the control that opened the window on
        // every press, closing and reopening it and throwing away the anchor the
        // focus was about to land on.
        if self.tile_bar.is_open() && keys.enter && !self.modal_is_up() {
            let focused = ctx.memory(|memory| memory.focused());
            if let Some(index) = focused.and_then(tilebar::index_of) {
                if let Some((_, action)) = self.tile_bar_entries().0.get(index).copied() {
                    // A greyed control is not a control: it takes no focus, so
                    // this is only ever reached for one that can act.
                    if self.tile_bar_available(action) {
                        ctx.input_mut(|input| consume_any(input, &CONFIRM_KEYS));
                        if keys.enter_fresh {
                            // The call's handset and the recording's way back
                            // are both handled by the one entrance, so a key, a
                            // pointer and a media command keep the same ring.
                            self.activate_bar_action(BarPress::on(surface), action);
                            return;
                        }
                    }
                }
            }
        }

        // The reorder mode owns Back: it drops the arrangement and nothing
        // else, so a press that means "never mind" cannot also close the panel
        // behind it.
        if keys.back && self.reorder.is_some() {
            self.cancel_reorder();
            return;
        }

        // The magnified picture's own zoom, about its centre. Handled here,
        // before the grid/strip split, because the strip holds the focus through
        // most of a recording and a viewer pointing at its controls still expects
        // +/- to work on the picture. `consume_key(NONE, ..)` leaves Ctrl+/- to
        // egui's UI zoom. Plus and Equals are OR-ed non-short-circuit so both
        // events are drained; Shift+= and the keypad key are separate variants.
        if self.any_zoomed() && !self.modal_is_up() && !self.show_settings {
            let (zoom_in, zoom_out) = ctx.input_mut(|input| {
                let none = Modifiers::NONE;
                (
                    input.consume_key(none, Key::Plus) | input.consume_key(none, Key::Equals),
                    input.consume_key(none, Key::Minus),
                )
            });
            if zoom_in {
                self.step_picture_zoom(1.25);
            }
            if zoom_out {
                self.step_picture_zoom(1.0 / 1.25);
            }
        }

        self.keys_of_the_application(surface, &keys);
        self.keys_of_the_page(surface, &keys);
        self.keys_of_the_layout(&keys);

        // A control of the navigation layer: the arrow moves by declaration -
        // the scope's order, then its exits - and not by geometry. Answered
        // before the Back handling below, so that Back still unwinds a window.
        // See `keys_of_the_layer`.
        if nav_owns {
            self.keys_of_the_layer(ctx, &keys, nav_kind);
        }

        if !grid_owns {
            self.keys_off_the_grid(surface, &keys);
            return;
        }

        if self.scheduler.is_zoomed() {
            self.keys_of_the_magnified(surface, &keys);
        } else {
            self.keys_of_the_grid(surface, &keys);
        }
        if keys.back {
            self.back(surface);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Switching an IME on or off is the platform's doing. A window going full
    /// screen sends `Ime(Disabled)` on some desktops; if that restarted the idle
    /// clock the bars the wall just hid would stay up for a whole idle time.
    /// What the viewer types into the IME still counts as their doing.
    #[test]
    fn ime_state_changes_do_not_ask_for_the_bars() {
        for event in [
            egui::Event::Ime(egui::ImeEvent::Enabled),
            egui::Event::Ime(egui::ImeEvent::Disabled),
        ] {
            assert!(
                !XgViewApp::wall_event(None, true, true, &event),
                "an IME state change is not a request on the wall"
            );
            let mut input = egui::InputState::default();
            input.events = vec![event.clone()];
            assert!(
                !XgViewApp::menus_input_on(&input, None, true),
                "an IME state change is not a request in the menus"
            );
        }
    }

    #[test]
    fn typing_into_an_ime_still_counts_as_viewer_input() {
        for event in [
            egui::Event::Ime(egui::ImeEvent::Preedit("ni".to_owned())),
            egui::Event::Ime(egui::ImeEvent::Commit("你".to_owned())),
        ] {
            assert!(
                XgViewApp::wall_event(None, true, true, &event),
                "a composition is input the viewer made"
            );
            let mut input = egui::InputState::default();
            input.events = vec![event.clone()];
            assert!(
                XgViewApp::menus_input_on(&input, None, true),
                "a composition keeps the menus reachable"
            );
        }
    }

    /// The frame a full screen resize actually sends: the IME going away, the
    /// window losing and finding focus, and the cursor landing at a negative
    /// coordinate as the window grows. None of it is a request for the bars,
    /// and together they must not restart the clock that hides them.
    #[test]
    fn a_full_screen_resize_is_not_a_request_for_the_bars() {
        let events = [
            egui::Event::Ime(egui::ImeEvent::Disabled),
            egui::Event::WindowFocused(false),
            egui::Event::WindowFocused(true),
            egui::Event::PointerMoved(egui::pos2(-1463.0, 834.0)),
            egui::Event::WindowFocused(false),
        ];
        let ctx = egui::Context::default();
        let input = egui::RawInput { events: events.to_vec(), ..Default::default() };
        let mut asked = true;
        let _ = ctx.run(input, |ctx| {
            asked = XgViewApp::bars_requested(ctx, None, None, false, true, true);
        });
        assert!(!asked, "the resize alone must not bring the bars back");
    }

    /// A commit arrives in the same frame as the IME being switched off. The
    /// question asks whether *any* event is the viewer's, so a real composition
    /// still wins over the platform's bookkeeping beside it.
    #[test]
    fn a_commit_and_its_ime_shutdown_still_count_as_typing() {
        let mut input = egui::InputState::default();
        input.events = vec![
            egui::Event::Ime(egui::ImeEvent::Disabled),
            egui::Event::Ime(egui::ImeEvent::Commit("你".to_owned())),
        ];
        assert!(
            XgViewApp::menus_input_on(&input, None, true),
            "the composition in the frame counts even as the IME closes"
        );
    }

    /// One frame carrying one key, as the picker's reader sees it.
    fn pressed(key: Key, typing: bool) -> bool {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
            ..Default::default()
        };
        let mut answer = false;
        let _ = ctx.run(input, |ctx| answer = XgViewApp::picker_back(ctx, typing));
        answer
    }

    #[test]
    fn every_back_key_closes_the_picker_on_every_platform() {
        // A television's BACK arrives as Escape, a remote's as BrowserBack and
        // a keyboard's as Backspace. None of them walks out of a directory any
        // more, and the answer no longer depends on the platform the window was
        // built for - one press, one way out.
        assert!(pressed(Key::Escape, false), "Escape closes it");
        assert!(pressed(Key::BrowserBack, false), "the remote's Back closes it");
        assert!(pressed(Key::Backspace, false), "a keyboard's Back closes it");
        assert!(!pressed(Key::ArrowDown, false), "a direction belongs to the listing");
    }

    /// In the save field a Backspace deletes a character. Taking it as a Back
    /// would close the window on every press that was only trying to fix a
    /// typo. Escape and the remote's Back are still the window's, wherever the
    /// focus is.
    #[test]
    fn backspace_in_the_name_field_belongs_to_the_field() {
        assert!(!pressed(Key::Backspace, true), "the field keeps its Backspace");
        // Not consumed, so `TextEdit` still sees it - the reader must not have
        // taken it out of the queue on its way to answering `None`.
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            events: vec![egui::Event::Key {
                key: Key::Backspace,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
            ..Default::default()
        };
        let mut left_in_queue = false;
        let _ = ctx.run(input, |ctx| {
            let _ = XgViewApp::picker_back(ctx, true);
            left_in_queue = ctx.input(|input| input.key_pressed(Key::Backspace));
        });
        assert!(left_in_queue, "the TextEdit has to see the press");

        assert!(pressed(Key::Escape, true), "Escape still closes from the field");
        assert!(pressed(Key::BrowserBack, true), "the remote's Back still closes from the field");
    }

    /// A Down off the last control is the only scroll a remote has. The
    /// settings panel already used the request; the Add devices body must
    /// spend the same one or its status line stays below the fold.
    #[test]
    fn a_remote_scrolls_the_devices_body_too() {
        let input = include_str!("input.rs");
        let input = &input[..input.find("#[cfg(test)]").unwrap_or(input.len())];
        let scopes = format!("Some(\"settings-body\" | \"{}\")", "dialog-body");
        assert!(input.contains(&scopes), "both bodies ask for the scroll");
        let dialogs = include_str!("../dialogs.rs");
        let spent = format!("{}.take()", "body_scroll");
        assert!(dialogs.contains(&spent), "the dialog body spends it");
    }

    /// A pinned strip is part of the picture, not a layer the application's keys
    /// step out of. Taken down by a page key it stayed down: upright the strip
    /// has no press that brings it back, and a page key at the end of the
    /// channel list steps nowhere.
    #[test]
    fn a_pinned_bar_is_not_the_application_keys_to_take_down() {
        let source = include_str!("input.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let keys = source.find("let pages_are_the_strips = self.strip_has_focus(ctx);").unwrap();
        let tail = &source[keys..keys + 800];
        let hide = tail.find("self.tile_bar.hide();").expect("the keys still clear a floating bar");
        assert!(
            tail[..hide].contains("!self.tile_bar_pinned()"),
            "a pinned strip is left where it is"
        );
    }

    #[test]
    fn the_remote_back_dismisses_the_pin_pad_like_every_other_dialog() {
        let source = include_str!("input.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let at = source.find("if self.access_pin.is_open_on(surface.kind)").unwrap();
        let pad = &source[at..(at + 2400).min(source.len())];
        let cancel = pad.find("                cancel = ").unwrap();
        let line = &pad[cancel..pad[cancel..].find(';').unwrap() + cancel];
        assert!(
            line.contains("consume_any(input, &BACK_KEYS)"),
            "the remote's Back closes the PIN pad on the same keys other dialogs use"
        );
        assert!(
            !line.contains("Backspace"),
            "Backspace still deletes a digit rather than dismissing the pad"
        );
    }
}
