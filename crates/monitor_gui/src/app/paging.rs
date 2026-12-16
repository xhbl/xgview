//! Which page, which layout, which channel is magnified, and the window the
//! wall is drawn in.

use super::*;

/// How long a magnification keeps the rest of the page live before it lets it
/// go.
///
/// A magnification parks the other channels: one picture, and the bandwidth and
/// the decoders of the rest given up for as long as it is up. That is right for
/// watching and wrong for looking - the sessions of a whole page are torn down
/// on the way in and opened again on the way out, which on a box that cannot
/// afford nine of them at once is seconds of blank tiles, and starves decoders
/// past the deadline that ends a session and waits out a backoff. Holding the
/// page for this long makes a look and a step back cost one stream switch;
/// whoever stays pays the bandwidth of the rest for these seconds and no
/// longer.
const ZOOM_PARK_GRACE: Duration = Duration::from_secs(10);

impl XgViewApp {
    pub(super) fn set_layout(&mut self, layout: GridLayout) {
        // Every route to a layout - digits, toolbar, picker, settings - lands
        // here, so one check covers them all. Replayed actions arrive with the
        // session already authorized and pass straight through. The surface
        // comes from the action's own context, so a grid pressed in a window
        // opens its prompt in that window rather than on the wall.
        let surface = self.action_surface();
        if !self.require_access(PendingIntent::SetLayout(layout, surface.window_id()), surface) {
            return;
        }
        // The scope follows the per-page switch: with it on a press belongs to
        // the page on screen, with it off every page follows the same grid.
        let scope = if self.config.per_page_layouts(false) {
            LayoutScope::ThisPage
        } else {
            LayoutScope::AllPages
        };
        // A press that would unify every page is not a no-op when the page on
        // screen already has that grid: the other pages may not, and the press
        // is the viewer saying they want no difference between pages. Grids
        // kept from before the per-page mode was turned off are not a
        // difference - nothing is reading them, so pressing the grid already
        // on screen has nothing to do.
        let unifies = scope == LayoutScope::AllPages;
        let already = self.scheduler.layout() == layout
            && !self.any_zoomed()
            && (!unifies
                || !self.scheduler.page_layouts_enabled()
                || self.scheduler.layouts().is_empty());
        if already {
            return;
        }
        self.tile_bar.hide();
        // The viewport is closing, and the recording it was showing goes with
        // it: there is nowhere else for it to be drawn.
        self.leave_playback();
        self.zoom_out();
        self.scheduler.set_layout(layout, scope);
        self.slide = Slide::default();
        self.needs_sync = true;
        self.mark_dirty();
        self.apply_audio();
    }

    /// Whether the wall stands upright. False whenever the device cannot.
    pub(super) fn is_portrait(&self) -> bool {
        self.orientation.is_portrait()
    }

    /// Scales a bar's text and spacing down on a screen narrower than the
    /// reference width. The larger screen dimension is used so portrait and
    /// landscape on the same device share the same scale.
    pub(super) fn scale_bar(ui: &mut egui::Ui) {
        let size = ui.ctx().screen_rect().size();
        let width = size.x.max(size.y);
        let scale = (width / TOOLBAR_REFERENCE_WIDTH).clamp(TOOLBAR_MIN_SCALE, 1.0);
        if scale < 1.0 {
            let style = ui.style_mut();
            for font in style.text_styles.values_mut() {
                font.size *= scale;
            }
            style.spacing.button_padding.x *= scale;
            style.spacing.interact_size.x *= scale;
            style.spacing.item_spacing.x = (style.spacing.item_spacing.x * scale).max(2.0);
        }
    }

    /// Switches the wall between landscape and portrait.
    ///
    /// The view of the orientation being left is parked first - through
    /// [`Self::sync`], which writes the scheduler's grid, page and cursor back
    /// to the side being drawn - so the other side's view is not overwritten.
    /// The grid of the orientation being entered is loaded next, then its page
    /// and cursor: each side has its own, and the order matters because
    /// changing the grid clamps the page, and changing the page clamps the
    /// cursor into it.
    pub(super) fn set_orientation(&mut self, portrait: bool) {
        let wanted = if portrait && self.supports_portrait {
            Orientation::Portrait
        } else {
            Orientation::Landscape
        };
        if self.orientation == wanted {
            return;
        }
        self.needs_sync = true;
        self.sync();
        self.orientation = wanted;
        self.tile_bar.hide();
        let (layout, page, focus) = self.config.group().view(wanted.is_portrait());
        self.leave_playback();
        self.zoom_out();
        // The page is clamped by the grid, and the cursor by the page, so the
        // three have to be loaded in that order - the other way round loses a
        // cursor that sat on a page the new grid no longer has.
        //
        // The per-page grids belong to the landscape side alone: upright is one
        // column of two to four rows and keeps the group's single grid, so the
        // mode is switched off on the way in and its grids restored on the way
        // back. Neither side may read the other's.
        self.scheduler
            .set_page_layouts_enabled(self.config.per_page_layouts(wanted.is_portrait()));
        self.scheduler.restore_layouts(if wanted.is_portrait() {
            Vec::new()
        } else {
            self.config.group().page_layouts.clone()
        });
        self.scheduler.restore_order(self.config.active_order());
        self.scheduler.set_base_layout(layout);
        self.scheduler.set_page(page);
        self.scheduler.set_focus(focus);
        self.slide = Slide::default();
        // The settings panel and the layout picker are built for landscape.
        self.show_settings = false;
        self.layout_picker.close();
        self.portrait_aspect_picker.close();
        self.combined_info_picker.close();
        self.config.android_orientation = wanted;
        self.needs_sync = true;
        self.mark_dirty();
        self.apply_audio();
    }

    pub(super) fn turn_page(&mut self, forward: bool, keyboard: bool) -> bool {
        // A window stands on the page it was opened for. Turning it would move
        // the picture out from under the screen showing it, and the window has
        // no place to turn to: the page keys, the remote, a swipe and the bar's
        // arrows all come through here. The wall keeps its own pages.
        if self.window_view.is_some() {
            return false;
        }
        let previous = self.scheduler.page();
        let changed = if forward { self.scheduler.next_page() } else { self.scheduler.prev_page() };
        if changed {
            let total = self.config.enabled_count();
            // The page being left keeps its own grid: on the way out the planner
            // already stands on the next page, so both the grid and the first
            // channel of the outgoing page come from that page's own entry.
            let layout = self.scheduler.layout_at(previous);
            let info = self.scheduler.info_at(previous);
            let outgoing = PageView {
                layout,
                first: info.start,
                cells: grid::page_cells_with(layout, info.start, total, |slot| self.scheduler.channel_at(slot)),
            };
            self.slide.start(if forward { 1.0 } else { -1.0 }, Some(outgoing));
            self.needs_sync = true;
            self.mark_dirty();
            if keyboard {
                self.last_turn = Some(forward);
            }
        }
        self.slide.drag = 0.0;
        changed
    }

    /// Walks the grid one cell, with the slide a page turn uses.
    ///
    /// Only the grid: a magnified viewport is not a grid and steps along the
    /// channel list instead. See [`Self::step_zoom`].
    pub(super) fn navigate(&mut self, dir: Direction) -> NavigateOutcome {
        let previous_page = self.scheduler.page();
        let previous_focus = self.scheduler.focus();
        let outcome = self.scheduler.navigate(dir);
        if self.window_view.is_some() && matches!(outcome, NavigateOutcome::PageTurned { .. }) {
            // Walking off the edge of a window's grid stops at the edge: the
            // planner has already stepped to the next page, so put it back,
            // focus included, and report the step as blocked.
            self.scheduler.set_page(previous_page);
            self.scheduler.set_wanted_page(previous_page);
            self.scheduler.set_focus(previous_focus);
            return NavigateOutcome::Blocked;
        }
        if matches!(outcome, NavigateOutcome::Blocked) {
            return outcome;
        }

        let sign = if dir == Direction::Left { -1.0 } else { 1.0 };
        let outgoing = if matches!(outcome, NavigateOutcome::PageTurned { .. }) {
            let layout = self.scheduler.layout_at(previous_page);
            let total = self.config.enabled_count();
            let info = self.scheduler.info_at(previous_page);
            Some(PageView {
                layout,
                first: info.start,
                cells: grid::page_cells_with(layout, info.start, total, |slot| self.scheduler.channel_at(slot)),
            })
        } else {
            None
        };
        if let Some(outgoing) = outgoing {
            self.slide.start(sign, Some(outgoing));
        }
        self.needs_sync = true;
        self.mark_dirty();
        outcome
    }

    /// Moves the view one step the way a swipe, a drag, a page key or a bar
    /// button asked for: the page turn on a grid, the channel step while
    /// magnified. A borrowed window is answered here too - the wall's keys,
    /// the window's own keys and a pointer drag all come through this one
    /// door, so they must all stop at the same edge.
    pub(super) fn advance(&mut self, forward: bool, keyboard: bool) -> bool {
        if self.scheduler.is_zoomed() {
            let kind = self.window_view.map(SurfaceKind::Window).unwrap_or(SurfaceKind::Wall);
            self.step_zoom_kind(kind, forward)
        } else {
            self.turn_page(forward, keyboard)
        }
    }

    /// Whether a page button has a step to take, on the surface drawing it.
    ///
    /// The wall turns pages on the grid and steps the whole channel list when
    /// magnified. A window stands on one page: its grid has no turn at all,
    /// and its magnified picture steps only the cameras that page shows - the
    /// same bound `step_zoom_on` uses, so the button cannot offer a step the
    /// key would refuse.
    pub(super) fn can_advance_on(&self, kind: SurfaceKind, forward: bool) -> bool {
        let Some(zoom) = self.scheduler.zoom() else {
            return kind == SurfaceKind::Wall && {
                let info = self.scheduler.page_info();
                if forward { info.has_next() } else { info.has_previous() }
            };
        };
        if kind == SurfaceKind::Wall {
            self.scheduler.channel_step(zoom, forward).is_some()
        } else {
            let info = self.scheduler.page_info();
            let Some(slot) = self.scheduler.slot_of(zoom) else {
                return false;
            };
            let target = if forward { slot + 1 } else { slot.saturating_sub(1) };
            (!forward || slot > 0) && target >= info.start && target < info.end
        }
    }

    pub(super) fn can_advance(&self, forward: bool) -> bool {
        // The wall's toolbar draws with the wall's own state; a window asks
        // `can_advance_on` while its page is borrowed.
        if self.window_view.is_some() {
            return false;
        }
        self.can_advance_on(SurfaceKind::Wall, forward)
    }

    /// Steps the magnified viewport to the previous or next channel, with the
    /// slide a page turn uses.
    ///
    /// The magnified view is one channel, not a grid, so its step is the
    /// channel order the swipe preview already showed - see
    /// [`Scheduler::zoom_step`] - and the ends are a stop. Without this a swipe
    /// turned the grid page behind the magnification: the picture did not
    /// change, and leaving the magnification landed on a different camera.
    /// Steps the magnified channel, with the slide a page turn uses.
    ///
    /// The step itself is passed in so the wall can walk the whole channel list
    /// while a secondary window stays inside the cameras its page shows. A
    /// window that stepped past the end of its page would move the page itself
    /// and take the picture away from the screen that was showing it.
    fn step_zoom_with<F>(&mut self, forward: bool, step: F) -> bool
    where
        F: FnOnce(&mut Self, bool) -> bool,
    {
        let Some(current) = self.scheduler.zoom() else {
            return false;
        };
        // The end of the channel list is a stop, and a stopped step is no
        // gesture at all: the picture is the one it was, and so is its bar.
        // Taken down here, the bar would be gone for good - upright it is
        // pinned, and a pinned bar has no press that brings it back until the
        // picture changes. See `tile_bar_pinned`.
        if !step(self, forward) {
            self.slide.drag = 0.0;
            return false;
        }
        // The bar belongs to one picture: stepping to the next one leaves it
        // behind, the way the window a pinch left behind is.
        self.tile_bar.hide();
        // The recording belonged to the camera being left, and it is shown
        // nowhere else: it goes with the picture, and its channel stops. Left
        // behind it would play on unseen - a request to the server and a
        // decoder held for a camera nobody is looking at.
        self.leave_playback();
        let outgoing = PageView {
            layout: GridLayout::G1x1,
            first: current,
            cells: vec![Some(current)],
        };
        self.slide.start(if forward { 1.0 } else { -1.0 }, Some(outgoing));
        // The channel that slides in comes up whole, the way a magnify does: the
        // window was the last camera's, and a part of it is not a part of this
        // one.
        self.picture_zoom = PictureZoom::FULL;
        self.needs_sync = true;
        self.mark_dirty();
        // The viewport is a different camera now, and the sound and the back
        // channel follow the viewport: without this the new camera never asked
        // its session for a back channel, so its bar carried no microphone, and
        // the sound stayed on the camera that was left.
        self.apply_audio();
        self.settle_tile_bar();
        true
    }

    pub(super) fn step_zoom(&mut self, forward: bool) -> bool {
        self.step_zoom_with(forward, |app, forward| app.scheduler.zoom_step(forward))
    }

    /// The magnified step on one surface. The wall owns the channel list; a
    /// window owns one page of it and stops at the cameras that page shows,
    /// whichever key or gesture asked for the step.
    pub(super) fn step_zoom_on(&mut self, surface: Surface, forward: bool) -> bool {
        self.step_zoom_kind(surface.kind, forward)
    }

    /// The same step without a context, for a call made while a window is
    /// borrowed and its surface is already known from `window_view`. A drag
    /// on a magnified window arrives here from the wall's shared draw path.
    fn step_zoom_kind(&mut self, kind: SurfaceKind, forward: bool) -> bool {
        if kind == SurfaceKind::Wall {
            return self.step_zoom(forward);
        }
        self.step_zoom_with(forward, |app, forward| {
            let Some(current) = app.scheduler.zoom() else {
                return false;
            };
            let info = app.scheduler.page_info();
            let Some(slot) = app.scheduler.slot_of(current) else {
                return false;
            };
            let target = if forward { slot + 1 } else { slot.saturating_sub(1) };
            if (!forward && slot == 0) || !(info.start..info.end).contains(&target) {
                return false;
            }
            let next = app.scheduler.channel_at(target);
            app.scheduler.set_zoom(Some(next));
            app.scheduler.set_focus(Some(next));
            true
        })
    }

    pub(super) fn zoom_in(&mut self) {
        // On Android a window has no surface of its own to draw a magnified
        // picture into; magnifying there still belongs to the activity. On the
        // desktop a window paints the same grid the wall does, so it can hold
        // the one magnification just as well.
        #[cfg(target_os = "android")]
        if self.action_owner().is_some() {
            self.flash(monitor_i18n::tr("window-zoom-hint"), ToastKind::Info);
            return;
        }
        // Who claims the picture is the surface that asked for it. On replay
        // that is the window stored with the intent, not `window_view` - the
        // window has given its state back by then.
        let claimed = self.action_owner();
        if self.scheduler.zoom_in() {
            // The last viewer to magnify owns the picture. If another surface
            // held it - and possibly a recording on it - that claim ends here:
            // a recording left running under a magnified picture nobody sees is
            // a decoder and a server request spent for nothing.
            self.take_zoom_from(claimed);
            // A replayed window's zoom is written back at the end of
            // `replay_granted`, together with its page and focus: all three
            // come from the same lent state and go back in one hand-off.
            // The page is held for a while yet: see [`ZOOM_PARK_GRACE`].
            self.zoom_park_at = Some(Instant::now() + ZOOM_PARK_GRACE);
            // The viewport comes up whole: the window the last one was left at is
            // a part of another picture, and there is none of this one to keep.
            self.picture_zoom = PictureZoom::FULL;
            self.needs_sync = true;
            self.mark_dirty();
            self.apply_audio();
        }
        self.settle_tile_bar();
    }

    /// Hands the one magnification to `owner`, ending whoever held it before.
    ///
    /// Called after the scheduler has set the new zoom. A recording belongs to
    /// the magnified picture, so a claim taken from another surface stops it;
    /// the tile bar and the park timer start over on the new picture. The
    /// windows keep their own claims, but a claim is only read while its owner
    /// is being painted - see `borrow_view` - so clearing them here is what
    /// makes the hand-off visible rather than two pictures at once.
    pub(super) fn take_zoom_from(&mut self, owner: Option<u64>) {
        if self.zoom_owner != owner {
            self.leave_playback();
        }
        self.zoom_owner = owner;
        for window in &mut self.windows {
            if Some(window.id) != owner {
                window.clear_zoom();
            }
        }
        self.zoom_park_at = None;
    }

    pub(super) fn zoom_out(&mut self) {
        // Leaving the viewport is leaving the recording: playback has no
        // picture of its own anywhere else, and a channel left running unseen
        // is a request to the server for nothing.
        self.leave_playback();
        // Whatever the next magnification does, it starts its own wait. The
        // scheduler puts its parking back itself, so a magnification left by a
        // group switch or a page turn is covered too.
        self.zoom_park_at = None;
        // The magnification may belong to a secondary window, whose zoom is
        // kept in its own state while the scheduler holds the wall's claim.
        // Handing the picture back with no owner clears both, stops the
        // recording on it, and leaves the wall's own zoom alone. Asking the
        // scheduler directly could not see a window's magnification at all.
        let was_zoomed = self.any_zoomed();
        self.take_zoom_from(None);
        // The scheduler's claim has to be given up *before* the audio is
        // reconciled. `take_zoom_from` only clears a secondary window's own
        // zoom and the owner; the wall's zoom still lives in the scheduler, so
        // `effective_zoom` would answer `Some` here and `apply_audio` would
        // keep the speaker and the microphone open on a picture that is going
        // back to the grid. Nothing re-applies audio on a later frame, so the
        // two tracks stayed open until the app exited.
        self.scheduler.zoom_out();
        if was_zoomed {
            self.needs_sync = true;
            self.mark_dirty();
            self.apply_audio();
        }
        self.settle_tile_bar();
    }

    /// Lets the rest of the page go once the magnification has lasted long
    /// enough.
    ///
    /// Called once a frame, before the schedule is applied. The wall repaints
    /// while it has pictures to draw, so the wait needs no clock of its own: a
    /// magnification that is up is a wall that is being drawn.
    pub(super) fn settle_zoom_park(&mut self) {
        // Called on the wall's frame. A window's magnification is still a
        // magnification: clearing the park timer here let every other channel
        // keep its decoder while one full picture was on screen.
        if !self.any_zoomed() {
            self.zoom_park_at = None;
            return;
        }
        let Some(at) = self.zoom_park_at else {
            return;
        };
        if Instant::now() < at {
            return;
        }
        self.zoom_park_at = None;
        if self.scheduler.set_park_others(true) {
            self.needs_sync = true;
        }
    }

    pub(super) fn zoom_to(&mut self, index: usize) {
        // Leaving magnification is free; entering it is a protected action.
        // The toggle below decides which this is, so the guard sits after it.
        // A double press toggles, the way Enter does: the magnified viewport
        // goes back to the grid, and any other one is magnified in its place.
        // On Android a window has no surface to magnify into, so the double
        // press there still says so rather than changing the wall underneath.
        #[cfg(target_os = "android")]
        if self.action_owner().is_some() {
            self.flash(monitor_i18n::tr("window-zoom-hint"), ToastKind::Info);
            return;
        }
        if self.scheduler.zoom() == Some(index) {
            self.zoom_out();
        } else {
            // Entering the magnified view is protected; leaving it above is
            // not. The owner follows the surface whose tile was pressed, which
            // a replay carries in `replay_owner` after the window is gone.
            let surface = self.action_surface();
            if !self.require_access(
                PendingIntent::ZoomChannel(index, surface.window_id()),
                surface,
            ) {
                return;
            }
            // Another camera's picture is a different camera's recordings.
            // Stop this one first: `take_zoom_from` only ends playback when
            // ownership changes, and switching channels on the same surface
            // leaves the owner where it was.
            self.leave_playback();
            self.scheduler.set_focus(Some(index));
            self.zoom_in();
        }
    }

    pub(super) fn set_fullscreen(&mut self, ctx: &egui::Context, enabled: bool) {
        // On Android this is not about the window at all. The activity owns it
        // and keeps it full screen - the system's own bars are never shown
        // there - so leaving full screen asks only that the wall keep its two
        // bars up. The viewport commands below would reach no window manager on
        // the surfaces front end and, on the older one, would take the system
        // bars back out of hiding; skipped rather than sent and ignored.
        let window = !cfg!(target_os = "android");
        if window {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(enabled));
        }
        self.fullscreen = enabled;
        // A window created full screen was never given a windowed size - asking
        // for one at creation is what drops it back out of full screen, see
        // `native_options` - so the first time full screen is left it is handed
        // one rather than coming back at whatever size it happens to be.
        //
        // Spend the flag only on the call that actually sends the size. Taking
        // it unconditionally spent it on the first frame's `set_fullscreen(true)`
        // and left the eventual exit with nothing to send, so a desktop that
        // started full screen came back at whatever size the compositor had.
        if owes_windowed_size(window, enabled, self.windowed_size_pending) {
            self.windowed_size_pending = false;
            self.refresh_screens();
            let geometry = self.windowed_start_geometry();
            // The geometry is in desktop points; viewport commands are in egui
            // points, which egui-winit multiplies by the live interface scale
            // when it applies them.
            let zoom = crate::zoom_or_one(ctx.zoom_factor());
            if let Some([x, y]) = geometry.position {
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
                    x / zoom,
                    y / zoom,
                )));
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                geometry.size[0] / zoom,
                geometry.size[1] / zoom,
            )));
            if geometry.maximized {
                ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
            }
        }
        // Leaving full screen brings the bars back on an explicit action, not
        // on a timer: the viewer is about to use them. Entering it is the
        // opposite request - the picture and nothing else - so they go at once
        // rather than after the idle delay. A configured idle of zero means the
        // bars never hide, so entering full screen leaves them up as well. So
        // does unchecking Clean View's full-screen switch - an explicit choice
        // to keep the bars in that mode.
        let hide = enabled
            && self.config.clean_view_fullscreen
            && self.config.chrome_idle_secs > 0.0;
        self.chrome.visible = !hide;
        self.chrome.hide_now = hide;
        self.chrome.last_input = Instant::now();
        // On Android the choice is about the wall's own bars rather than a
        // viewport's, and a wall that is not a kiosk should come back the way
        // the viewer left it - the launch after this one reads it. Written only
        // when it changes: the first frame calls this with the state the window
        // was created in, which is not a choice the viewer made.
        #[cfg(target_os = "android")]
        {
            let pinned = !enabled;
            if self.config.android_pin_bars != pinned {
                self.config.android_pin_bars = pinned;
                self.mark_dirty();
            }
        }
        // The option to stay on top is about the wall that has the screen to
        // itself, so entering and leaving full screen is when it moves.
        self.apply_window_level(ctx);
    }

    /// Asks the window manager for the window level the current state wants.
    ///
    /// Sent when something the answer is decided from moves - the option, full
    /// screen, a suspension - rather than every frame: it is a request to the
    /// window manager, and one per frame would be a repaint's worth of noise for
    /// an answer that has not changed.
    pub(super) fn apply_window_level(&mut self, ctx: &egui::Context) {
        let level = window::level(
            window::supported(),
            self.config.always_on_top_fullscreen,
            self.fullscreen,
            self.on_top,
            Instant::now(),
        );
        ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(level));
    }

    /// Says what the window's place among the others is doing from now on.
    ///
    /// Used around anything the viewer opened that has to come up in front of
    /// the wall; [`crate::window`] describes the two shapes its end can take.
    /// Nothing is remembered where the platform cannot hold a window above the
    /// others, since nothing can be asked of it.
    pub(super) fn set_on_top(&mut self, ctx: &egui::Context, on_top: OnTop) {
        if !window::supported() {
            return;
        }
        self.on_top = on_top;
        if let OnTop::SuspendedUntil(until) = on_top {
            // Nothing else would wake the app to put the wall back when the
            // clock runs out.
            ctx.request_repaint_after(until.saturating_duration_since(Instant::now()));
        }
        self.apply_window_level(ctx);
    }

    /// Turns the magnified picture a quarter turn, or back.
    ///
    /// The choice is the configuration's own, one answer for every camera: the
    /// viewer who wants an upright screen filled wants it filled for whatever
    /// they step to next, and the letterbox is not a property of a camera. Only
    /// the magnified picture is turned: the wall's tiles are drawn upright
    /// whatever this says, and a landscape wall never turns one.
    pub(super) fn toggle_zoom_rotate(&mut self) {
        self.config.zoom_rotate = !self.config.zoom_rotate;
        self.mark_dirty();
        // The picture's shape is the bar's default too: turned, it goes; back
        // upright, it comes.
        self.settle_tile_bar();
    }
}

/// Whether this call owes the window its windowed size, and may spend the flag
/// that says one is still owed.
///
/// The first frame of a full-screen launch calls `set_fullscreen(true)`, which
/// is not a departure from full screen and must not consume the flag - only the
/// eventual `set_fullscreen(false)` does that. Asking this as one answer rather
/// than relying on the short circuit of a `&&` keeps a later rearrangement from
/// quietly spending the flag again. Off Android there is no window manager to
/// ask, and the flag is false there in any case.
fn owes_windowed_size(window: bool, enabled: bool, pending: bool) -> bool {
    window && !enabled && pending
}

#[cfg(test)]
mod tests {
    use super::owes_windowed_size;

    #[test]
    fn a_full_screen_launch_keeps_its_windowed_size_until_it_leaves() {
        let mut pending = true;
        // The window was built full screen: the first frame, and every later
        // request to stay full screen, must leave the flag alone. This is the
        // frame that used to spend it and lose the 1280x720 restore.
        assert!(!owes_windowed_size(true, true, pending));
        assert!(!owes_windowed_size(true, true, pending));
        // Leaving full screen sends the size once...
        assert!(owes_windowed_size(true, false, pending));
        pending = false;
        // ...and a second exit, or another trip through full screen, does not
        // send it again.
        assert!(!owes_windowed_size(true, false, pending));
        assert!(!owes_windowed_size(true, true, pending));
    }

    #[test]
    fn a_window_that_never_started_full_screen_owes_no_size() {
        assert!(!owes_windowed_size(true, true, false));
        assert!(!owes_windowed_size(true, false, false));
    }

    #[test]
    fn a_television_has_no_window_to_resize() {
        assert!(!owes_windowed_size(false, true, true));
        assert!(!owes_windowed_size(false, false, true));
    }

    /// Grids kept from a workspace that is now off are not pages that differ:
    /// nothing reads them, so pressing the grid already on screen must stay a
    /// no-op. Without that the wall left playback and restarted the slide for
    /// a press that changed no picture at all.
    #[test]
    fn a_parked_page_grid_is_not_a_difference_to_unify() {
        let source = include_str!("paging.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let at = source.find("pub(super) fn set_layout").unwrap();
        let end = source[at..].find("if already {").unwrap() + at;
        let condition = &source[at..end];
        assert!(
            condition.contains("!self.scheduler.page_layouts_enabled()"),
            "parked grids must count as no difference"
        );
        assert!(
            condition.contains("self.scheduler.layouts().is_empty()"),
            "grids still in force must still be unified"
        );
    }

    /// A step at the end of the channel list goes nowhere, and a step that is
    /// not taken is no gesture at all: the picture is the one it was, and so is
    /// its bar. Taken down before the step is asked for, a pinned bar stayed
    /// down for the rest of the magnification - upright there is no press that
    /// brings it back, and the band at the foot of the screen was left empty.
    #[test]
    fn a_refused_step_leaves_the_bar_alone() {
        let source = include_str!("paging.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let step = source.find("fn step_zoom_with").unwrap();
        let body = &source[step..step + 1200];
        let asked = body.find("if !step(self, forward)").unwrap();
        let hide = body.find("self.tile_bar.hide();").expect("a step still leaves the old bar");
        assert!(asked < hide, "only a step that is taken may put the bar away");
    }

    /// Taking the one magnification from another surface ends its recording
    /// before the new owner is named, so the old playback cannot be left
    /// running under a picture nobody sees. Every other window gives up its
    /// claim, leaving only the new owner's.
    #[test]
    fn a_stolen_zoom_ends_the_old_recording_and_the_old_claims() {
        let source = include_str!("paging.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let at = source.find("pub(super) fn take_zoom_from").unwrap();
        let body = &source[at..at + 900];
        let stop = body.find("self.leave_playback();").expect("the old recording stops");
        let owner = body.find("self.zoom_owner = owner;").expect("the new owner is named");
        let clear = body.find("window.clear_zoom()").expect("other windows drop their claim");
        assert!(stop < owner, "playback ends before ownership changes");
        assert!(owner < clear, "the winner keeps its claim while others drop theirs");
    }

    /// Turning the wall parks the side being left before loading the side being
    /// entered, and loads that side's grid before its page and its cursor.
    /// `sync` reads the old orientation because it runs before the switch;
    /// loading in any other order lets the new grid clamp a page that was
    /// valid on the old one, and lets the page pull the cursor off its channel.
    #[test]
    fn turning_the_wall_parks_one_view_before_loading_the_other() {
        let source = include_str!("paging.rs");
        let source = &source[..source.find("#[cfg(test)]").unwrap_or(source.len())];
        let at = source.find("pub(super) fn set_orientation(").unwrap();
        let body = &source[at..(at + 2600).min(source.len())];
        let sync = body.find("self.sync();").expect("the old side is parked first");
        let switched = body.find("self.orientation = wanted;").expect("then the side changes");
        let (layout, page, focus) = (
            body.find("self.scheduler.set_base_layout(layout);").unwrap(),
            body.find("self.scheduler.set_page(page);").unwrap(),
            body.find("self.scheduler.set_focus(focus);").unwrap(),
        );
        assert!(sync < switched, "sync must see the orientation being left");
        assert!(switched < layout, "the new view is read after the switch");
        assert!(layout < page && page < focus, "grid, then page, then cursor");
        assert!(
            body.contains("self.config.group().view(wanted.is_portrait())"),
            "the new side's own page and cursor are loaded"
        );
    }

    /// Every place that parks a view writes it to the side it belongs to. A
    /// direct write to `page` or `focus` here would let a rotation or a group
    /// switch save a portrait page into the landscape field.
    #[test]
    fn a_parked_view_is_written_to_the_side_being_drawn() {
        let persist = include_str!("persist.rs");
        let at = persist.find("pub(super) fn sync(").unwrap();
        let body = &persist[at..persist[at..].find("\n    ///").map(|e| at + e).unwrap_or(persist.len())];
        assert!(
            body.contains("let portrait = self.orientation.is_portrait();"),
            "the side being drawn is read once, from the orientation"
        );
        let parked = body.find("set_view(portrait,").unwrap();
        assert!(
            !body[..parked].contains("view.page =")
                && !body[..parked].contains("view.portrait_page ="),
            "no direct page write beside the orientation-aware one"
        );
        let cameras = include_str!("cameras.rs");
        assert_eq!(
            cameras.matches("set_view(portrait,").count(),
            1,
            "the group park goes through the same view"
        );
        assert!(
            cameras.contains("self.config.group().view(self.orientation.is_portrait())"),
            "and so does the group load"
        );
    }
}
