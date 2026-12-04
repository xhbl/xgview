use crate::config::LayoutScope;
use crate::layout::{self, Direction, GridLayout, NavigateOutcome, PageInfo};
use crate::model::{
    TalkMode,CameraSource, ConnectionMode, RtspTransport, StreamKind};

/// Decoding decision for a single channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelMode {
    /// The channel is decoded using the given stream.
    Decode(StreamKind),
    /// The channel is parked: no socket, no decoder, no GPU texture.
    Suspend,
}

impl ChannelMode {
    pub fn is_suspended(self) -> bool {
        matches!(self, ChannelMode::Suspend)
    }

    /// Stream used for decoding, if any.
    pub fn stream(self) -> Option<StreamKind> {
        match self {
            ChannelMode::Decode(stream) => Some(stream),
            ChannelMode::Suspend => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ChannelMode::Decode(StreamKind::Main) => "main",
            ChannelMode::Decode(StreamKind::Sub) => "sub",
            ChannelMode::Suspend => "suspended",
        }
    }
}

/// Planned mode of one channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelPlan {
    /// Global channel index (index inside the enabled camera list).
    pub index: usize,
    pub camera_id: String,
    pub mode: ChannelMode,
    /// URL the worker opens, `None` while the channel is parked.
    ///
    /// It is part of the plan because a worker only reopens its socket when the
    /// plan changes: filling in a sub stream from the settings must re-target
    /// the channel, otherwise it keeps streaming the URL it was started with.
    pub uri: Option<String>,
    /// Transport the worker opens the stream with. Part of the plan too, so
    /// switching a camera between TCP and UDP reconnects it.
    pub transport: RtspTransport,
    /// How the worker reaches the camera. Part of the plan so that switching a
    /// camera between `Auto`, `Rtsp` and `Mse` reconnects it - two of those
    /// share a URL, so the URL alone would not tell them apart.
    pub connect: ConnectionMode,
    /// How the camera's speaker is reached. Part of the plan for the same
    /// reason: the channel that answers the talk probe is the one the plan
    /// started, and a camera switched to `off` keeps answering `auto` until
    /// something makes it reopen.
    pub talk: TalkMode,
    /// Fingerprint of the logins the channel is opened with, both pairs.
    ///
    /// Part of the plan for the same reason the URL is: a worker reopens only
    /// when its plan changes, so a password that has just been corrected has to
    /// move something. Without it the channel keeps being refused with the old
    /// one until something else reopens it - a page away and back, in practice.
    ///
    /// A fingerprint rather than the strings: a plan is `Debug` and lands in
    /// logs, and a password must not be printable. Nothing reads the value,
    /// only whether it changed, so a hash carries all the meaning and none of
    /// the secret. Both pairs are in it because which one a channel uses
    /// depends on `connect` - see [`credentials_fingerprint`].
    pub credentials: u64,
}

/// Fingerprint of the logins a camera is opened with.
///
/// Both pairs, because which one a channel is opened with depends on its
/// connection mode: the MSE login for a camera pulled over MSE, the RTSP one
/// otherwise, and the MSE one again as the fallback of an `Auto` camera. The
/// plan does not need to know which is which - only that a channel whose
/// password was just corrected has something different to open with.
fn credentials_fingerprint(camera: &CameraSource) -> u64 {
    use std::hash::{Hash, Hasher};

    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    camera.username.hash(&mut hasher);
    camera.password.hash(&mut hasher);
    camera.mse_username.hash(&mut hasher);
    camera.mse_password.hash(&mut hasher);
    hasher.finish()
}

/// What one window is asking the planner for.
///
/// A window is a viewport showing one page, and it may be magnifying one
/// channel. The planner needs every window's answer, not only the one it is
/// building a schedule for: a magnification parks the rest of its own page, and
/// it must not park a channel another window is watching.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewDemand {
    pub page: usize,
    /// The channel this window has magnified, if any.
    pub single: Option<usize>,
}

/// The complete decoding plan derived from layout, page, zoom and focus.
#[derive(Debug, Clone, PartialEq)]
pub struct Schedule {
    /// Grid layout currently displayed.
    pub layout: GridLayout,
    /// Current page (already clamped).
    pub page: usize,
    pub page_info: PageInfo,
    /// When set, the referenced channel is displayed full screen (temporary
    /// 1x1 magnification) using its main stream.
    pub zoom: Option<usize>,
    pub focus: Option<usize>,
    /// Per channel plan, one entry per camera passed to the scheduler.
    pub plans: Vec<ChannelPlan>,
    /// Grid cells of the current page: `Some(channel index)` or `None` when the
    /// cell is empty (partial last page). Length equals the layout capacity,
    /// or 1 when zoomed.
    pub visible: Vec<Option<usize>>,
}

impl Schedule {

    /// Number of grid cells to draw.
    pub fn cells(&self) -> usize {
        self.visible.len()
    }

    pub fn is_zoomed(&self) -> bool {
        self.zoom.is_some()
    }

    /// Channels that must be decoded.
    pub fn live(&self) -> impl Iterator<Item = &ChannelPlan> {
        self.plans.iter().filter(|plan| !plan.mode.is_suspended())
    }

    pub fn mode_of(&self, index: usize) -> ChannelMode {
        self.plans
            .iter()
            .find(|plan| plan.index == index)
            .map(|plan| plan.mode)
            .unwrap_or(ChannelMode::Suspend)
    }

    /// Grid cell of a channel on the current page, if visible.
    pub fn cell_of(&self, index: usize) -> Option<usize> {
        self.visible.iter().position(|cell| *cell == Some(index))
    }

    pub fn is_visible(&self, index: usize) -> bool {
        self.cell_of(index).is_some()
    }

    /// Computes the transitions needed to move from `previous` to `self`.
    pub fn changes_from(&self, previous: &Schedule) -> Vec<ScheduleChange> {
        let mut changes = Vec::new();
        for plan in &self.plans {
            let previous_plan = previous.plans.iter().find(|item| item.index == plan.index);
            // The whole plan is compared, not only its mode: a camera whose URL
            // was edited keeps decoding the same kind of stream, and would
            // otherwise stay on the URL it was started with.
            if previous_plan == Some(plan) {
                continue;
            }
            match plan.mode {
                ChannelMode::Decode(stream) => {
                    // Only a real stream change keeps the last frame as a
                    // placeholder: a plan that changed for another reason - the
                    // transport of the camera, say - reconnects without a
                    // transition, because the stream being pulled is the same.
                    let previous_stream = previous_plan
                        .and_then(|item| item.mode.stream())
                        .filter(|previous| *previous != stream);
                    changes.push(ScheduleChange::Activate {
                        index: plan.index,
                        camera_id: plan.camera_id.clone(),
                        stream,
                        previous_stream,
                    });
                }
                ChannelMode::Suspend => changes.push(ScheduleChange::Suspend {
                    index: plan.index,
                    camera_id: plan.camera_id.clone(),
                }),
            }
        }
        // Channels that disappeared from the schedule entirely must be parked.
        for plan in &previous.plans {
            if self.plans.iter().any(|item| item.index == plan.index) {
                continue;
            }
            changes.push(ScheduleChange::Suspend {
                index: plan.index,
                camera_id: plan.camera_id.clone(),
            });
        }
        changes
    }
}

/// A single transition emitted by the scheduler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScheduleChange {
    /// Start (or re-target) the streaming worker of a channel.
    Activate {
        index: usize,
        camera_id: String,
        stream: StreamKind,
        /// Stream that was previously decoded, when it changes the pipeline
        /// keeps the last frame until the new stream delivers a key frame.
        previous_stream: Option<StreamKind>,
    },
    /// Stop the streaming worker of a channel and release its resources.
    Suspend { index: usize, camera_id: String },
}

impl ScheduleChange {
    pub fn index(&self) -> usize {
        match self {
            ScheduleChange::Activate { index, .. } => *index,
            ScheduleChange::Suspend { index, .. } => *index,
        }
    }

    pub fn camera_id(&self) -> &str {
        match self {
            ScheduleChange::Activate { camera_id, .. } => camera_id,
            ScheduleChange::Suspend { camera_id, .. } => camera_id,
        }
    }

    /// `true` when this change switches the stream of an already live channel.
    pub fn is_stream_switch(&self) -> bool {
        matches!(
            self,
            ScheduleChange::Activate { previous_stream: Some(_), .. }
        )
    }
}

/// Owns the navigation state (layout / page / focus / zoom) and produces the
/// decoding [`Schedule`] plus the transitions between two schedules.
#[derive(Debug, Clone)]
pub struct Scheduler {
    layout: GridLayout,
    /// One grid per page, once the viewer has given a page its own.
    ///
    /// `None` is a page that was never set apart and draws `layout`. Empty is
    /// what a wall that never opened the advanced layout mode has, and it never
    /// grows there: see [`Self::page_layouts_enabled`].
    page_layouts: Vec<Option<GridLayout>>,
    /// Whether the per-page grids above are in force.
    ///
    /// Mirrors `AppConfig::workspace`. `false` makes every method below behave
    /// as it did before pages could have grids of their own, including the one
    /// that would otherwise read a list left over from a time the mode was on.
    page_layouts_enabled: bool,
    /// Camera indices in the order the wall draws them. Empty is identity:
    /// every slot is the channel of the same number. A swap rewrites two
    /// entries; nothing else here needs to know a swap happened.
    order: Vec<usize>,
    /// The page the viewer asked for.
    ///
    /// `page` is this one clamped to the pages there are at this moment. A
    /// layout or a camera list can take pages away and later give them back;
    /// keeping the wish means the wall returns to the page the viewer chose
    /// instead of sticking to the first one, which is what a wall that clamped
    /// the wish itself did.
    wanted_page: usize,
    page: usize,
    focus: Option<usize>,
    zoom: Option<usize>,
    channel_count: usize,
    current: Option<Schedule>,
    /// Set while the wall is blacked out: every channel is parked regardless of
    /// what the grid is showing.
    suspended: bool,
    /// Whether a magnification parks the rest of the page.
    ///
    /// `true` is what a magnification means: one picture, and the bandwidth and
    /// the decoders of the others given up for as long as it is up. `false` is
    /// the first few seconds of one - the grid kept live, so that a viewer who
    /// looks at a tile and comes straight back pays for one stream switch
    /// rather than for a page's worth of sessions being torn down and opened
    /// again. The viewer sets it; see `XgViewApp::zoom_park_at`.
    park_others: bool,
    /// The channel playing a recording, if one is. See [`Self::set_recording`].
    recording: Option<usize>,
}

impl Scheduler {
    pub fn new(
        layout: GridLayout,
        page: usize,
        focus: Option<usize>,
        channel_count: usize,
    ) -> Self {
        let mut scheduler = Self {
            layout,
            page_layouts: Vec::new(),
            page_layouts_enabled: false,
            order: Vec::new(),
            wanted_page: page,
            page,
            focus,
            zoom: None,
            channel_count,
            current: None,
            suspended: false,
            park_others: true,
            recording: None,
        };
        scheduler.normalize();
        scheduler
    }

    pub fn layout(&self) -> GridLayout {
        self.layout_at(self.page)
    }

    /// The group's own grid: the first page's grid, and the one every page
    /// follows while per-page layouts are off.
    pub fn base_layout(&self) -> GridLayout {
        self.layout
    }

    /// The grid page `page` is drawn in.
    ///
    /// The first page is the group's own grid and never an override; the list
    /// holds pages after it. While the per-page grids are off this is the
    /// group's grid whatever the list happens to hold - a configuration that
    /// once turned the mode on and later off must not draw the grids it kept.
    /// While they are on, a page without one falls back to the group's grid.
    pub fn layout_at(&self, page: usize) -> GridLayout {
        if page == 0 || !self.page_layouts_enabled {
            return self.layout;
        }
        self.page_layouts
            .get(page)
            .copied()
            .flatten()
            .unwrap_or(self.layout)
    }

    /// The per-page grids as stored, for parking them in the configuration.
    pub fn layouts(&self) -> &[Option<GridLayout>] {
        &self.page_layouts
    }

    /// Whether layouts are per page, mirroring `AppConfig::workspace`.
    pub fn page_layouts_enabled(&self) -> bool {
        self.page_layouts_enabled
    }

    /// Turns the per-page grids on or off, the way the settings switch does.
    ///
    /// Off does not forget the grids: they are left where they are for the day
    /// the switch goes back on, and [`Self::layout_at`] stops reading them.
    pub fn set_page_layouts_enabled(&mut self, enabled: bool) {
        if self.page_layouts_enabled == enabled {
            return;
        }
        self.page_layouts_enabled = enabled;
        self.normalize();
    }

    /// Puts the grids a configuration kept back, as they were stored.
    pub fn restore_layouts(&mut self, mut layouts: Vec<Option<GridLayout>>) {
        // A list written before the first page was defined as the base may
        // still hold an entry for it. It is never read, and keeping it would
        // write it back on the next sync.
        if !layouts.is_empty() {
            layouts[0] = None;
            while matches!(layouts.last(), Some(None)) {
                layouts.pop();
            }
        }
        self.page_layouts = layouts;
        self.normalize();
    }

    /// Puts the camera order a configuration kept back, as it was stored.
    /// Empty means the file order and is the identity mapping.
    pub fn restore_order(&mut self, order: Vec<usize>) {
        self.order = order;
        self.normalize();
    }

    pub fn order(&self) -> &[usize] {
        &self.order
    }

    /// Channel drawn in a slot. A page still owns a range of slots; only the
    /// camera at each one changes after a swap.
    pub fn channel_at(&self, slot: usize) -> usize {
        if self.order.is_empty() {
            slot
        } else {
            self.order.get(slot).copied().unwrap_or(slot).min(self.channel_count.saturating_sub(1))
        }
    }

    /// Slot a channel is drawn in, if the order still holds it.
    pub fn slot_of(&self, channel: usize) -> Option<usize> {
        if self.order.is_empty() {
            (channel < self.channel_count).then_some(channel)
        } else {
            self.order.iter().position(|index| *index == channel)
        }
    }

    /// Steps one slot forward or back and answers with the channel there.
    /// Magnification walks slots, not channel numbers: after a swap the next
    /// picture is the one in the next cell, not the one with the next id.
    pub fn channel_step(&self, from: usize, forward: bool) -> Option<usize> {
        let slot = self.slot_of(from)?;
        let next = if forward { slot + 1 } else { slot.checked_sub(1)? };
        (next < self.channel_count).then(|| self.channel_at(next))
    }

    /// Exchanges the cells of two channels. The first swap materialises an
    /// identity order; further swaps only move two entries, so page capacities
    /// and every other camera's cell stay exactly where they were.
    pub fn swap_channels(&mut self, a: usize, b: usize) -> bool {
        if a == b || a >= self.channel_count || b >= self.channel_count {
            return false;
        }
        if self.order.is_empty() {
            self.order = (0..self.channel_count).collect();
        }
        let Some(slot_a) = self.slot_of(a) else { return false };
        let Some(slot_b) = self.slot_of(b) else { return false };
        if slot_a == slot_b {
            return false;
        }
        self.order.swap(slot_a, slot_b);
        true
    }

    /// Channels drawn on the page whose slot range is `info`.
    fn page_channels(&self, info: crate::layout::PageInfo) -> Vec<usize> {
        (info.start..info.end).map(|slot| self.channel_at(slot)).collect()
    }

    /// The page the viewer asked for, before it is clamped to the pages there
    /// are.
    ///
    /// A window keeps this wish for its own page, so a page hidden by a layout
    /// change is still the page it goes back to when the pages come back.
    pub fn wanted_page(&self) -> usize {
        self.wanted_page
    }

    /// Puts the wish back as it was, without asking the pages.
    ///
    /// Only for a caller that took the wish out for a frame and is putting it
    /// back - [`Self::set_page`] stays the way a viewer names a page.
    pub fn set_wanted_page(&mut self, page: usize) {
        self.wanted_page = page.min(crate::config::MAX_PAGES - 1);
    }

    pub fn page(&self) -> usize {
        self.page
    }

    pub fn focus(&self) -> Option<usize> {
        self.focus
    }

    pub fn zoom(&self) -> Option<usize> {
        self.zoom
    }

    /// Sets the magnified channel outright, for a window that paints a page of
    /// its own for a frame: the wall's magnification is put aside before and
    /// put back after, never chosen here.
    pub fn set_zoom(&mut self, zoom: Option<usize>) {
        self.zoom = zoom.filter(|index| *index < self.channel_count);
    }

    pub fn channel_count(&self) -> usize {
        self.channel_count
    }

    pub fn page_count(&self) -> usize {
        layout::page_count_with(self.channel_count, |page| self.layout_at(page))
    }

    pub fn page_info(&self) -> PageInfo {
        self.info_at(self.page)
    }

    /// Where page `page` starts and ends, and how many cells it holds.
    ///
    /// Two linear passes and no allocation: this runs for every window on every
    /// frame, and once per page the widths can differ it cannot be a
    /// multiplication any more. The first pass counts the pages by walking the
    /// channels through them, the second walks to the one asked for, which is
    /// clamped to the last page.
    pub fn info_at(&self, page: usize) -> PageInfo {
        self.page_layout_info(page, self.channel_count)
    }

    /// [`Self::info_at`] against a channel count the caller already has.
    ///
    /// A schedule is built from the camera list it is handed, which is the same
    /// list the channel count was taken from - passing it in only keeps the two
    /// from disagreeing if a refresh ever runs between the two.
    fn page_layout_info(&self, page: usize, total: usize) -> PageInfo {
        let count = layout::page_count_with(total, |index| self.layout_at(index));
        let page = page.min(count - 1);
        let start = layout::page_start_with(page, |index| self.layout_at(index));
        let capacity = self.layout_at(page).capacity();
        let end = (start + capacity).min(total);
        PageInfo { page, page_count: count, capacity, total, start, end }
    }

    pub fn is_zoomed(&self) -> bool {
        self.zoom.is_some()
    }

    /// Last computed schedule, if [`Scheduler::refresh`] was called already.
    pub fn current(&self) -> Option<&Schedule> {
        self.current.as_ref()
    }

    pub fn set_channel_count(&mut self, count: usize) {
        self.channel_count = count;
        self.normalize();
    }

    /// Parks every channel, or lets them back on screen, and reports whether
    /// that was a change.
    ///
    /// It goes through the ordinary schedule rather than around it: the diff
    /// that stops the streams is the same one a layout change uses, so a
    /// channel is parked exactly the way it is parked when the page turns, and
    /// turning this off activates precisely what the grid is showing now.
    pub fn set_suspended(&mut self, suspended: bool) -> bool {
        let changed = self.suspended != suspended;
        self.suspended = suspended;
        changed
    }

    /// Whether the wall is blacked out.
    pub fn is_suspended(&self) -> bool {
        self.suspended
    }

    /// Applies a layout the viewer just chose.
    ///
    /// Where it lands depends on the mode and on the scope the settings hold:
    /// with the per-page grids off, or with every page in scope, the group's
    /// own grid takes it and the per-page ones are left untouched, just not
    /// read - the viewer has said they want no difference between pages, and
    /// turning the mode back on finds the grids as they were. Otherwise only
    /// the page on screen takes it, and the group's grid is the base every
    /// unset page falls back to.
    ///
    /// The test is the mode flag, not whether the list is empty: the first
    /// layout press after turning the mode on must land on the page, and a list
    /// that happens to be empty would send it to the base instead - the exact
    /// confusion the community patch caused.
    pub fn set_layout(&mut self, layout: GridLayout, scope: LayoutScope) {
        if !self.page_layouts_enabled || scope == LayoutScope::AllPages {
            // Every page follows the group's grid while the per-page scope is
            // off, but the grids kept for each page stay untouched: turning
            // the scope back on brings them back rather than giving everyone
            // the grid that was pressed last.
            if scope == LayoutScope::AllPages {
                self.page_layouts_enabled = false;
            }
            self.layout = layout;
        } else {
            // The pages this press is not about are given the grid they are
            // drawn in before it lands. Without that they follow the group's
            // grid, and the group's grid is what the press moves: a window
            // showing one of them would change because a window on another page
            // was given a new grid - the viewer asking for one page and getting
            // several. The scope switch is how every page is asked for at once.
            self.pin_layouts();
            if self.page == 0 {
                // The first page is the group's grid; pressing a grid while
                // standing there sets the grid the other pages fall back to.
                self.layout = layout;
            } else {
                // A press on another page belongs to that page alone. Writing
                // the base here would move the first page, and every page
                // without an override, underneath the viewer.
                self.set_page_layout(self.page, layout);
            }
        }
        self.normalize();
    }

    /// Gives each page that follows the group's grid an entry of its own,
    /// holding the grid it is drawn in now.
    ///
    /// The pages are the ones the wall has at this moment. A page that appears
    /// later - a camera added, a grid that cuts the wall into more pages - has
    /// no entry and follows the group's grid, which is the grid last pressed.
    fn pin_layouts(&mut self) {
        let pages = self.page_count();
        if self.page_layouts.len() < pages {
            self.page_layouts.resize(pages, None);
        }
        // The first page is the base grid itself, so it needs no entry.
        for page in 1..pages {
            if self.page_layouts[page].is_none() {
                self.page_layouts[page] = Some(self.layout);
            }
        }
    }

    /// Sets the group's own grid without touching the per-page ones.
    ///
    /// This is restoring a group, not a layout press: the base and the
    /// per-page grids arrive together and neither may erase the other.
    pub fn set_base_layout(&mut self, layout: GridLayout) {
        self.layout = layout;
        self.normalize();
    }

    /// Forgets every per-page grid, leaving the base - the first page's grid -
    /// exactly as it was. The pages fall back to the base; the page the viewer
    /// stands on is clamped again because the count may shrink.
    pub fn clear_page_layouts(&mut self) {
        self.page_layouts.clear();
        self.normalize();
    }

    /// Gives one page its own grid, leaving the others as they are.
    ///
    /// Gaps up to `page` are filled with `None`, not with the grid that happened
    /// to be up: this is the raw setter, used to restore what a configuration
    /// holds, and a page without an entry is a page that follows the group's
    /// grid. A layout press does not come here directly - it goes through
    /// [`Self::set_layout`], which pins the other pages first, so that the grid
    /// it moves cannot reach them.
    pub fn set_page_layout(&mut self, page: usize, layout: GridLayout) {
        if page == 0 {
            // The first page is the group's own grid, not an override. Use
            // set_base_layout to change it.
            return;
        }
        if self.page_layouts.len() <= page {
            self.page_layouts.resize(page + 1, None);
        }
        self.page_layouts[page] = Some(layout);
        self.normalize();
    }

    /// Cycles 1x1 -> 2x2 -> 3x3 -> 4x4 (or the reverse).
    ///
    /// Starts from the grid on screen, not the group's: with per-page grids a
    /// page can be showing a different one, and stepping should move on from
    /// what the viewer sees.
    pub fn cycle_layout(&mut self, forward: bool, scope: LayoutScope) {
        let layout = if forward {
            self.layout().next()
        } else {
            self.layout().prev()
        };
        self.set_layout(layout, scope);
    }

    pub fn set_page(&mut self, page: usize) -> bool {
        let target = page.min(self.page_count().saturating_sub(1));
        let changed = target != self.page;
        self.wanted_page = target;
        self.page = target;
        self.normalize();
        changed
    }

    pub fn next_page(&mut self) -> bool {
        if self.page + 1 >= self.page_count() {
            return false;
        }
        self.wanted_page = self.page + 1;
        self.page += 1;
        self.normalize();
        true
    }

    pub fn prev_page(&mut self) -> bool {
        if self.page == 0 {
            return false;
        }
        self.wanted_page = self.page - 1;
        self.page -= 1;
        self.normalize();
        true
    }

    pub fn set_focus(&mut self, focus: Option<usize>) {
        self.focus = focus;
        self.normalize();
    }

    /// Focuses the n-th cell of the current page.
    pub fn focus_cell(&mut self, cell: usize) {
        let info = self.page_info();
        if cell >= info.len() {
            self.focus = None;
        } else {
            self.focus = Some(self.channel_at(info.start + cell));
        }
        self.normalize();
    }

    /// Moves the focus; turns the page when the focus leaves the current page.
    pub fn navigate(&mut self, dir: Direction) -> NavigateOutcome {
        // Navigation walks cells in slot order. Focus is kept as a camera
        // index, so it has to go into the walk as a slot and come back out as
        // the camera now drawn there.
        let focus_slot = self.focus.and_then(|focus| self.slot_of(focus));
        let outcome = layout::navigate_with(
            |page| self.layout_at(page),
            self.page,
            focus_slot,
            dir,
            self.channel_count,
        );
        match outcome {
            NavigateOutcome::Moved { focus } => self.focus = Some(self.channel_at(focus)),
            NavigateOutcome::PageTurned { page, focus } => {
                self.page = page;
                self.wanted_page = page;
                self.focus = Some(self.channel_at(focus));
            }
            NavigateOutcome::Blocked => {}
        }
        if self.zoom.is_some() {
            // A magnified viewport follows the DPAD focus.
            self.zoom = self.focus;
        }
        outcome
    }

    /// Magnifies the focused channel to full screen (1x1) using its main stream.
    pub fn zoom_in(&mut self) -> bool {
        if self.channel_count == 0 {
            return false;
        }
        let Some(focus) = self
            .focus
            .or_else(|| Some(self.channel_at(self.page_info().start)))
        else {
            return false;
        };
        let focus = focus.min(self.channel_count - 1);
        self.focus = Some(focus);
        self.zoom = Some(focus);
        // A magnification starts with the page kept live; whoever put it up
        // decides when to let the rest go. See [`Self::park_others`].
        self.park_others = false;
        true
    }

    /// Leaves the magnified view.
    pub fn zoom_out(&mut self) -> bool {
        // Set here rather than at the call sites: a group switch, a page turn
        // and the Back key all leave the magnification without going through
        // the viewer's own zoom-out, and the next magnification must start
        // unparked however this one ended.
        self.park_others = true;
        self.zoom.take().is_some()
    }

    /// Whether a magnification is still holding the rest of the page.
    pub fn parks_others(&self) -> bool {
        self.park_others
    }

    /// Lets the rest of the page go, or holds it, and reports whether that was
    /// a change.
    ///
    /// Only meaningful while magnified: with nothing magnified every channel of
    /// the page is live either way.
    pub fn set_park_others(&mut self, parks: bool) -> bool {
        let changed = self.park_others != parks;
        self.park_others = parks;
        changed
    }

    /// Says which channel is playing a recording, and reports whether that was
    /// a change.
    ///
    /// A channel playing a recording is not showing its camera: what the
    /// viewport draws comes from the recording's own session, and the camera's
    /// is a decoder nobody looks at. On a box that decodes one 1080p stream at
    /// a time that is not a spare - the recording plays at half the pictures
    /// per second it could, and a recording of a camera at 25 frames a second
    /// then runs at two thirds of its own speed with the picture stepping.
    pub fn set_recording(&mut self, recording: Option<usize>) -> bool {
        let changed = self.recording != recording;
        self.recording = recording;
        changed
    }

    /// Steps the magnified viewport to the previous or next channel.
    ///
    /// A magnified viewport is one channel, not a grid: there is no cell to
    /// walk to, so the step is along the channel list - `Right` is the next
    /// channel, `Left` the previous one - whatever the layout. The ends are a
    /// stop rather than a wrap. The page follows the channel, so leaving the
    /// magnification lands on the grid page that holds it.
    ///
    /// Returns false when nothing is magnified or the step is past either end.
    pub fn zoom_step(&mut self, forward: bool) -> bool {
        let Some(current) = self.zoom else {
            return false;
        };
        let Some(next) = self.channel_step(current, forward) else {
            return false;
        };
        self.focus = Some(next);
        self.zoom = Some(next);
        self.page = self.page_of(next);
        self.wanted_page = self.page;
        true
    }

    /// The page a channel is shown on.
    ///
    /// Walking the pages rather than dividing: once each page has its own grid,
    /// the width of the page a channel falls on is not the width of a fixed
    /// one.
    pub fn page_of(&self, index: usize) -> usize {
        // Pages are ranges of slots. After a swap a channel's number says
        // nothing about where it is drawn, so find its slot first.
        let index = self.slot_of(index).unwrap_or(index);
        let mut start = 0;
        let mut page = 0;
        loop {
            let capacity = self.layout_at(page).capacity();
            let end = (start + capacity).min(self.channel_count);
            if index < end || end >= self.channel_count {
                return page;
            }
            start = end;
            page += 1;
        }
    }

    pub fn toggle_zoom(&mut self) -> bool {
        if self.is_zoomed() {
            self.zoom_out();
            false
        } else {
            self.zoom_in();
            true
        }
    }

    /// Builds the decoding schedule for the given (enabled) cameras.
    ///
    /// `views` is what every window on the wall is asking for, this one
    /// included. The schedule describes this window, but what stays decoded is
    /// the union: a magnification parks the rest of its own page and must not
    /// park a page another window is watching, or that window would go black.
    /// With one window the union is the window itself, and the schedule is
    /// exactly the one a single-window wall always produced.
    pub fn schedule(&self, cameras: &[CameraSource], views: &[ViewDemand]) -> Schedule {
        let total = cameras.len();
        let page_info = self.page_layout_info(self.page, total);
        let layout = self.layout_at(page_info.page);

        let zoom = match self.zoom {
            Some(index) if index < total => Some(index),
            _ => None,
        };

        let (visible, mut live): (Vec<Option<usize>>, Vec<usize>) = match zoom {
            Some(index) => {
                // A magnified viewport shows one camera. What it decodes is one
                // camera too, unless the viewer has not settled yet: for the
                // first seconds of a magnification the page is kept live, so
                // that a look and a step back costs one stream switch rather
                // than a page's worth of sessions - see [`Self::park_others`].
                let mut live = vec![index];
                if !self.park_others {
                    live.extend(self.page_channels(page_info));
                    live.sort_unstable();
                    live.dedup();
                }
                // A magnified channel playing a recording is not showing its
                // camera at all: what the viewport draws comes from the
                // recording's session, and the camera's own would be a decoder
                // drawing nothing - one 1080p stream's worth of the box, taken
                // from the one picture on screen. See [`Self::set_recording`].
                if self.recording == Some(index) {
                    live.retain(|slot| *slot != index);
                }
                (vec![Some(index)], live)
            }
            None => {
                let channels = self.page_channels(page_info);
                let mut cells = vec![None; page_info.capacity];
                for (slot, index) in channels.iter().enumerate() {
                    cells[slot] = Some(*index);
                }
                (cells, channels)
            }
        };

        // The other windows are watching pages of their own. Whatever they show
        // stays decoded: a magnification parks the rest of its own page, and the
        // point of the union is that it never parks somebody else's.
        let mut magnified: Vec<usize> = zoom.into_iter().collect();
        for view in views {
            if view.page == page_info.page && view.single == zoom {
                continue;
            }
            let info = self.page_layout_info(view.page, total);
            live.extend(self.page_channels(info));
            if let Some(single) = view.single.filter(|index| *index < total) {
                live.push(single);
                magnified.push(single);
            }
        }
        live.sort_unstable();
        live.dedup();
        magnified.sort_unstable();
        magnified.dedup();

        // Every grid pulls the cheap sub stream, the 1x1 layout included: what
        // the wall is showing is a wall either way, and one cell on screen does
        // not mean the viewer is studying it. Only a magnification does - the
        // viewport a double click or the remote put full screen - and that one
        // switches to the main stream.
        //
        // A tile the viewer pinned to a stream in the settings is the exception
        // and pulls it, in a grid: the wall is where a camera is watched while
        // everything else is on screen too, and a camera can be worth its main
        // stream from there - see `CameraSource::grid_stream`. A magnification
        // is above all of that: it is the viewer asking for the close look, and
        // it pulls the main stream whatever a tile was pinned to.
        //
        // Per channel rather than for the whole schedule: a magnification that
        // is still holding the page live has eight channels on their sub
        // streams and the ninth on its main one, and asking for all nine mains
        // would be nine times the bandwidth for one picture.
        let plans = cameras
            .iter()
            .enumerate()
            .map(|(index, camera)| {
                let mode = if self.suspended {
                    // A blacked-out wall shows nothing, so nothing needs to be
                    // pulled or decoded: the point of this mode is that no
                    // socket stays open and no decoder stays running.
                    ChannelMode::Suspend
                } else if live.contains(&index) {
                    let stream = if magnified.contains(&index) {
                        StreamKind::Main
                    } else {
                        camera.grid_stream()
                    };
                    ChannelMode::Decode(stream)
                } else {
                    ChannelMode::Suspend
                };
                let uri = mode.stream().map(|stream| camera.active_uri(stream).to_string());
                ChannelPlan {
                    index,
                    camera_id: camera.id.clone(),
                    mode,
                    uri,
                    transport: camera.transport,
                    connect: camera.connect,
                    talk: camera.talk,
                    credentials: credentials_fingerprint(camera),
                }
            })
            .collect();

        Schedule {
            layout,
            page: page_info.page,
            page_info,
            zoom,
            focus: self.focus.filter(|focus| *focus < total),
            plans,
            visible,
        }
    }

    /// Recomputes the schedule and returns the transitions since the previous
    /// call. The first call activates the channels that must be live right away.
    pub fn refresh(
        &mut self,
        cameras: &[CameraSource],
        views: &[ViewDemand],
    ) -> Vec<ScheduleChange> {
        let schedule = self.schedule(cameras, views);
        let changes = match &self.current {
            Some(previous) => schedule.changes_from(previous),
            None => schedule
                .plans
                .iter()
                .filter(|plan| !plan.mode.is_suspended())
                .map(|plan| match plan.mode {
                    ChannelMode::Decode(stream) => ScheduleChange::Activate {
                        index: plan.index,
                        camera_id: plan.camera_id.clone(),
                        stream,
                        previous_stream: None,
                    },
                    ChannelMode::Suspend => ScheduleChange::Suspend {
                        index: plan.index,
                        camera_id: plan.camera_id.clone(),
                    },
                })
                .collect(),
        };
        self.current = Some(schedule);
        changes
    }

    /// Clamps page / focus / zoom to the current channel count and layout.
    pub fn normalize(&mut self) {
        let pages = self.page_count();
        // The wish is kept, the drawn page is clamped: a layout that takes
        // pages away only hides them, and giving them back returns the viewer
        // to the page they chose.
        self.wanted_page = self.wanted_page.min(crate::config::MAX_PAGES - 1);
        self.page = self.wanted_page.min(pages - 1);
        if self.channel_count == 0 {
            self.order.clear();
            self.focus = None;
            self.zoom = None;
            return;
        }
        if !self.order.is_empty() {
            let mut clean = Vec::with_capacity(self.channel_count);
            for &index in &self.order {
                if index < self.channel_count && !clean.contains(&index) {
                    clean.push(index);
                }
            }
            for index in 0..self.channel_count {
                if !clean.contains(&index) {
                    clean.push(index);
                }
            }
            self.order = clean;
        }
        match self.focus {
            Some(focus) if focus >= self.channel_count => {
                self.focus = Some(self.channel_count - 1);
            }
            None => {
                self.focus = Some(self.channel_at(self.page_info().start));
            }
            _ => {}
        }
        if let Some(zoom) = self.zoom {
            if zoom >= self.channel_count {
                self.zoom = None;
            }
        }
        // Keep the focus on the visible page so DPAD navigation stays coherent.
        let info = self.page_info();
        if let Some(focus) = self.focus {
            let slot = self.slot_of(focus).unwrap_or(focus);
            if !(info.start..info.end).contains(&slot) {
                let target = slot.min(info.end.saturating_sub(1)).max(info.start);
                self.focus = Some(self.channel_at(target));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The demand of the single window these tests put up.
    fn one(scheduler: &Scheduler) -> [ViewDemand; 1] {
        [ViewDemand { page: scheduler.page(), single: scheduler.zoom() }]
    }

    fn cameras(count: usize) -> Vec<CameraSource> {
        (0..count)
            .map(|index| CameraSource::new(format!("cam {index}"), format!("rtsp://10.0.0.{index}/live")))
            .collect()
    }

    #[test]
    fn a_swap_moves_pictures_not_pages_focus_or_zoom() {
        let cameras = cameras(10);
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), 10);
        let before = scheduler.schedule(&cameras, &one(&scheduler));

        // Duplicates and stale indices are cleaned, missing ones appended.
        scheduler.restore_order(vec![2, 2, 99]);
        assert_eq!(scheduler.order(), &(0..10).map(|index| if index == 0 { 2 } else if index == 1 { 0 } else if index == 2 { 1 } else { index }).collect::<Vec<_>>());

        let after = scheduler.schedule(&cameras, &one(&scheduler));
        assert_eq!(after.page_info, before.page_info, "a swap changes no page count");
        assert_eq!(after.visible[..4], [Some(2), Some(0), Some(1), Some(3)]);
        assert_eq!(scheduler.focus(), Some(0), "focus stays a camera, not a cell");
        assert_eq!(scheduler.slot_of(2), Some(0));
        assert_eq!(scheduler.channel_at(0), 2);

        scheduler.focus_cell(1);
        assert_eq!(scheduler.focus(), Some(0), "the next cell holds camera 0");
        scheduler.zoom_in();
        assert_eq!(scheduler.zoom(), Some(0));
        assert!(scheduler.zoom_step(true));
        assert_eq!(scheduler.zoom(), Some(1), "a magnified step follows cells");
        scheduler.zoom_out();

        scheduler.restore_order(vec![]);
        assert_eq!(scheduler.channel_at(0), 0, "an empty order is identity again");
        assert_eq!(scheduler.schedule(&cameras, &one(&scheduler)).visible, before.visible);
    }

    #[test]
    fn a_swap_leaves_the_last_pages_empty_cells_empty() {
        let cameras = cameras(5);
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), cameras.len());
        scheduler.restore_order(vec![4, 1, 2, 3, 0]);
        scheduler.set_page(1);
        let schedule = scheduler.schedule(&cameras, &one(&scheduler));
        assert_eq!(schedule.page_info.start, 4);
        assert_eq!(
            schedule.visible,
            vec![Some(0), None, None, None],
            "mapping an empty slot to the last camera must not fill the wall with it"
        );
    }

    #[test]
    fn single_page_schedules_sub_streams() {
        let cameras = cameras(4);
        let scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), cameras.len());
        let schedule = scheduler.schedule(&cameras, &one(&scheduler));
        assert_eq!(schedule.live().count(), 4);
        assert!(schedule.plans.iter().all(|plan| plan.mode == ChannelMode::Decode(StreamKind::Sub)));
    }

    #[test]
    fn channels_outside_the_page_are_suspended() {
        let cameras = cameras(32);
        let scheduler = Scheduler::new(GridLayout::G4x4, 0, Some(0), cameras.len());
        let schedule = scheduler.schedule(&cameras, &one(&scheduler));
        assert_eq!(schedule.page_info.page_count, 2);
        assert_eq!(schedule.live().count(), 16);
        assert_eq!(schedule.mode_of(16), ChannelMode::Suspend);
    }

    #[test]
    fn a_blacked_out_wall_parks_every_channel_and_lets_them_back() {
        let cameras = cameras(4);
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), cameras.len());
        assert_eq!(scheduler.refresh(&cameras, &one(&scheduler)).len(), 4);

        // Blacking out parks all of them, and it does so through the ordinary
        // diff rather than around it, so the streams are stopped the same way a
        // page turn stops them.
        assert!(scheduler.set_suspended(true));
        let changes = scheduler.refresh(&cameras, &one(&scheduler));
        assert_eq!(changes.len(), 4);
        assert!(changes.iter().all(|change| matches!(change, ScheduleChange::Suspend { .. })));
        assert!(scheduler.schedule(&cameras, &one(&scheduler)).plans.iter().all(|plan| plan.mode.is_suspended()));

        // Asking for the same thing again is not a change, so it redoes nothing.
        assert!(!scheduler.set_suspended(true));
        assert!(scheduler.refresh(&cameras, &one(&scheduler)).is_empty());

        // Coming out of it activates exactly what the grid is showing.
        assert!(scheduler.set_suspended(false));
        let changes = scheduler.refresh(&cameras, &one(&scheduler));
        assert_eq!(changes.len(), 4);
        assert!(changes.iter().all(|change| matches!(change, ScheduleChange::Activate { .. })));
        assert_eq!(scheduler.schedule(&cameras, &one(&scheduler)).live().count(), 4);
    }

    /// The 1x1 layout is a grid like any other: it pulls the sub stream, and
    /// only a magnification switches a channel to the main one.
    #[test]
    fn single_grid_layout_pulls_the_sub_stream() {
        let cameras = cameras(4);
        let scheduler = Scheduler::new(GridLayout::G1x1, 0, Some(0), cameras.len());
        let schedule = scheduler.schedule(&cameras, &one(&scheduler));
        assert_eq!(schedule.live().count(), 1);
        assert_eq!(schedule.mode_of(0), ChannelMode::Decode(StreamKind::Sub));
    }

    /// A tile the viewer pinned to the main stream pulls it in a grid, and the
    /// pin does not reach past a magnification: the viewer who magnifies a tile
    /// has asked for the close look whichever stream the tile was showing.
    #[test]
    fn a_pinned_tile_pulls_its_stream_in_the_grid_and_not_when_magnified() {
        let mut cameras = cameras(4);
        cameras[1].rtsp_sub = Some("rtsp://10.0.0.1/sub".to_string());
        cameras[1].advance_stream();
        assert_eq!(cameras[1].stream, Some(StreamKind::Main), "pinned to the main stream");

        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), cameras.len());
        let schedule = scheduler.schedule(&cameras, &one(&scheduler));
        assert_eq!(schedule.mode_of(0), ChannelMode::Decode(StreamKind::Sub), "the wall's own rule");
        assert_eq!(schedule.mode_of(1), ChannelMode::Decode(StreamKind::Main), "the pinned tile");

        // Magnified, the close look pulls the main stream whichever stream the
        // tile was pinned to: the pin does not reach past it.
        scheduler.set_focus(Some(1));
        assert!(scheduler.zoom_in());
        cameras[1].advance_stream();
        assert_eq!(cameras[1].stream, None, "the pin is cleared rather than kept at sub");
        let schedule = scheduler.schedule(&cameras, &one(&scheduler));
        assert_eq!(schedule.mode_of(1), ChannelMode::Decode(StreamKind::Main), "magnified");
    }

    /// A press on the switch moves between the two stops of the pair, and the
    /// pin comes back to the wall's default rather than to a `sub` written down:
    /// what every other camera says by having nothing there.
    #[test]
    fn the_stream_switch_has_two_stops() {
        let mut camera = CameraSource::new("door", "rtsp://10.0.0.1/live").with_sub("rtsp://10.0.0.1/sub");
        assert_eq!(camera.grid_stream(), StreamKind::Sub, "the wall's rule");
        assert!(camera.has_sub());

        camera.advance_stream();
        assert_eq!(camera.grid_stream(), StreamKind::Main);
        camera.advance_stream();
        assert_eq!(camera.grid_stream(), StreamKind::Sub, "back to the default");
        assert_eq!(camera.stream, None, "the pin is not kept where it says nothing");

        // A pin written down by hand is a stop like any other.
        camera.stream = Some(StreamKind::Sub);
        camera.advance_stream();
        assert_eq!(camera.grid_stream(), StreamKind::Main);
    }

    /// The switch is drawn where there is something to switch: a camera with no
    /// sub address of its own pulls the same url on both of its stops.
    #[test]
    fn a_camera_with_one_address_has_no_stream_to_switch() {
        let camera = CameraSource::new("solo", "rtsp://10.0.0.1/live");
        assert!(!camera.has_sub());
        let mut mse = CameraSource::new("web", "ws://10.0.0.2/api/ws");
        mse.mse_sub = Some("ws://10.0.0.2/api/ws?src=sub".to_string());
        assert!(mse.has_sub(), "the sub address may be the MSE one");
    }

    #[test]
    fn zoom_switches_to_main_stream_and_holds_the_page_at_first() {
        let cameras = cameras(9);
        let mut scheduler = Scheduler::new(GridLayout::G3x3, 0, Some(0), cameras.len());
        assert!(scheduler.zoom_in());
        // A magnification starts with the page kept live - one main stream and
        // eight subs, which is the grid's own load - so that looking at a tile
        // and stepping back does not tear a page's worth of sessions down.
        let schedule = scheduler.schedule(&cameras, &one(&scheduler));
        assert_eq!(schedule.live().count(), 9);
        assert_eq!(schedule.mode_of(0), ChannelMode::Decode(StreamKind::Main));
        assert_eq!(schedule.mode_of(1), ChannelMode::Decode(StreamKind::Sub));
        // Once the viewer has settled on it, the rest is let go.
        assert!(scheduler.set_park_others(true));
        let schedule = scheduler.schedule(&cameras, &one(&scheduler));
        assert_eq!(schedule.live().count(), 1);
        assert_eq!(schedule.mode_of(0), ChannelMode::Decode(StreamKind::Main));
        assert_eq!(schedule.mode_of(1), ChannelMode::Suspend);
    }

    /// The whole point of holding the page: a magnification and a step back
    /// cost one stream switch each, not a page of sessions opened and closed.
    #[test]
    fn a_magnification_that_holds_the_page_restarts_one_channel() {
        let cameras = cameras(9);
        let mut scheduler = Scheduler::new(GridLayout::G3x3, 0, Some(0), cameras.len());
        assert_eq!(scheduler.refresh(&cameras, &one(&scheduler)).len(), 9, "the page comes up");
        assert!(scheduler.zoom_in());
        let magnified = scheduler.refresh(&cameras, &one(&scheduler));
        assert_eq!(magnified.len(), 1, "only the magnified channel changes");
        assert_eq!(magnified[0].index(), 0);
        assert!(magnified[0].is_stream_switch(), "sub to main, not a fresh start");
        assert!(scheduler.zoom_out());
        let back = scheduler.refresh(&cameras, &one(&scheduler));
        assert_eq!(back.len(), 1, "and one on the way back");
        assert_eq!(back[0].index(), 0);
    }

    /// Letting the page go is a page of suspensions, and nothing else.
    #[test]
    fn letting_the_page_go_suspends_the_rest() {
        let cameras = cameras(9);
        let mut scheduler = Scheduler::new(GridLayout::G3x3, 0, Some(0), cameras.len());
        assert!(scheduler.zoom_in());
        scheduler.refresh(&cameras, &one(&scheduler));
        assert!(scheduler.set_park_others(true));
        let parked = scheduler.refresh(&cameras, &one(&scheduler));
        assert_eq!(parked.len(), 8);
        assert!(parked.iter().all(|change| !change.is_stream_switch()));
    }

    /// A magnification left by something other than the viewer's own zoom-out -
    /// a group switch, a page turn - must not leave the next one parked.
    #[test]
    fn leaving_the_magnification_any_way_parks_the_next_one() {
        let cameras = cameras(9);
        let mut scheduler = Scheduler::new(GridLayout::G3x3, 0, Some(0), cameras.len());
        assert!(scheduler.zoom_in());
        assert!(!scheduler.parks_others());
        assert!(scheduler.zoom_out());
        assert!(scheduler.parks_others(), "the next magnification starts fresh");
    }

    /// A channel playing a recording is not showing its camera, so the camera's
    /// own session is let go: on a box that carries one 1080p picture at a time
    /// the recording would otherwise play at half the pictures a second it could.
    #[test]
    fn a_channel_playing_a_recording_lets_its_camera_go() {
        let cameras = cameras(9);
        let mut scheduler = Scheduler::new(GridLayout::G3x3, 0, Some(0), cameras.len());
        assert!(scheduler.zoom_in());
        scheduler.refresh(&cameras, &one(&scheduler));
        assert!(scheduler.set_park_others(true));
        scheduler.refresh(&cameras, &one(&scheduler));

        // The magnified channel is live on its main stream until a recording
        // plays on it.
        let magnified = scheduler
            .current()
            .expect("a schedule")
            .plans
            .iter()
            .find(|plan| plan.index == 0)
            .expect("the magnified channel");
        assert_eq!(magnified.mode.stream(), Some(StreamKind::Main), "the camera's own picture");

        assert!(scheduler.set_recording(Some(0)));
        let changes = scheduler.refresh(&cameras, &one(&scheduler));
        assert_eq!(changes.len(), 1, "one channel let go, and nothing else");
        let paused = scheduler
            .current()
            .expect("a schedule")
            .plans
            .iter()
            .find(|plan| plan.index == 0)
            .expect("the magnified channel");
        assert!(paused.mode.is_suspended(), "the recording draws this viewport");

        // And back to the camera when the recording is put away.
        assert!(scheduler.set_recording(None));
        let changes = scheduler.refresh(&cameras, &one(&scheduler));
        assert_eq!(changes.len(), 1);
        let resumed = scheduler
            .current()
            .expect("a schedule")
            .plans
            .iter()
            .find(|plan| plan.index == 0)
            .expect("the magnified channel");
        assert_eq!(resumed.mode.stream(), Some(StreamKind::Main));
    }

    /// A magnified viewport steps along the channel list, not the grid, and
    /// keeps the page under it so leaving the magnification lands on the grid
    /// that holds the channel.
    #[test]
    fn zoom_step_walks_channels_in_order_and_keeps_the_page() {
        // Eight channels in 2x2: two pages of four.
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), 8);
        assert!(!scheduler.zoom_step(true), "nothing is magnified");
        assert!(scheduler.zoom_in());
        assert_eq!(scheduler.zoom(), Some(0));
        // The first channel is one end: Left is a stop, not a wrap.
        assert!(!scheduler.zoom_step(false));
        assert_eq!(scheduler.zoom(), Some(0));
        // Right is the next channel, past the end of the row included.
        assert!(scheduler.zoom_step(true));
        assert!(scheduler.zoom_step(true));
        assert!(scheduler.zoom_step(true));
        assert_eq!(scheduler.zoom(), Some(3));
        // Crossing a page boundary moves the page with the channel.
        assert!(scheduler.zoom_step(true));
        assert_eq!(scheduler.zoom(), Some(4));
        assert_eq!(scheduler.focus(), Some(4));
        assert_eq!(scheduler.page(), 1);
        // And the last channel is the other end.
        for _ in 0..3 {
            assert!(scheduler.zoom_step(true));
        }
        assert_eq!(scheduler.zoom(), Some(7));
        assert!(!scheduler.zoom_step(true));
        assert_eq!(scheduler.zoom(), Some(7));
    }

    #[test]
    fn refresh_emits_stream_switch_on_zoom() {
        let cameras = cameras(4);
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), cameras.len());
        let first = scheduler.refresh(&cameras, &one(&scheduler));
        assert_eq!(first.len(), 4);
        scheduler.zoom_in();
        let changes = scheduler.refresh(&cameras, &one(&scheduler));
        assert!(changes.iter().any(ScheduleChange::is_stream_switch));
        // The rest of the page is held while the viewer is still arriving at
        // the picture, so nothing is parked yet.
        assert!(!changes.iter().any(|change| matches!(change, ScheduleChange::Suspend { .. })));
        // Once they have settled, the page is let go.
        scheduler.set_park_others(true);
        let parked = scheduler.refresh(&cameras, &one(&scheduler));
        assert!(parked.iter().all(|change| matches!(change, ScheduleChange::Suspend { .. })));
    }

    #[test]
    fn editing_a_stream_reactivates_the_channel() {
        let mut cameras = cameras(4);
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), cameras.len());
        assert_eq!(scheduler.refresh(&cameras, &one(&scheduler)).len(), 4);
        // Nothing moved: an unchanged schedule must not restart any channel.
        assert!(scheduler.refresh(&cameras, &one(&scheduler)).is_empty());

        // Filling in the sub stream of one camera re-targets that channel only.
        cameras[1].rtsp_sub = Some("rtsp://10.0.0.1/sub".to_string());
        let changes = scheduler.refresh(&cameras, &one(&scheduler));
        assert_eq!(changes.len(), 1);
        assert!(matches!(
            &changes[0],
            ScheduleChange::Activate { index: 1, stream: StreamKind::Sub, .. }
        ));
    }

    /// A camera whose password was corrected has to be asked again with it: the
    /// channel stays refused until it is, and a plan that did not move would
    /// leave it refused until something else reopened it - a page away and
    /// back, in practice.
    #[test]
    fn a_corrected_password_reactivates_the_channel() {
        let mut cameras = cameras(4);
        cameras[1].username = Some("admin".to_string());
        cameras[1].password = Some("wrong".to_string());
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), cameras.len());
        assert_eq!(scheduler.refresh(&cameras, &one(&scheduler)).len(), 4);
        assert!(scheduler.refresh(&cameras, &one(&scheduler)).is_empty());

        // Typing the same password again is not a change.
        let mut unchanged = cameras.clone();
        unchanged[1].password = Some("wrong".to_string());
        assert!(scheduler.refresh(&unchanged, &one(&scheduler)).is_empty());

        // A corrected one is, and only for the channel it belongs to. The
        // stream did not move, so the channel reconnects without the band that
        // holds the last frame of a stream being left behind.
        cameras[1].password = Some("right".to_string());
        let changes = scheduler.refresh(&cameras, &one(&scheduler));
        assert_eq!(changes.len(), 1);
        assert!(matches!(
            &changes[0],
            ScheduleChange::Activate { index: 1, stream: StreamKind::Sub, previous_stream: None, .. }
        ));
    }

    #[test]
    fn page_turn_changes_the_live_set() {
        let cameras = cameras(8);
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), cameras.len());
        scheduler.refresh(&cameras, &one(&scheduler));
        assert!(scheduler.next_page());
        let changes = scheduler.refresh(&cameras, &one(&scheduler));
        assert_eq!(changes.len(), 8);
    }

    /// Turning the per-page grids off hides the ones a configuration kept:
    /// every page reads the group's grid, whatever the list still holds. That
    /// is what makes "off" the same wall it was before pages could have grids.
    #[test]
    fn per_page_grids_are_ignored_while_the_mode_is_off() {
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), 10);
        assert!(!scheduler.page_layouts_enabled());
        // The first page is the base; an override on page two is ignored while
        // the mode is off and a stray index zero is dropped on the way in.
        scheduler.restore_layouts(vec![Some(GridLayout::G1x1), Some(GridLayout::G3x3)]);
        assert_eq!(scheduler.layout_at(0), GridLayout::G2x2);
        assert_eq!(scheduler.layout(), GridLayout::G2x2);
        assert_eq!(scheduler.layout_at(1), GridLayout::G2x2);

        scheduler.set_page_layouts_enabled(true);
        assert_eq!(scheduler.layout_at(0), GridLayout::G2x2, "the first page is the base");
        assert_eq!(scheduler.layout_at(1), GridLayout::G3x3);
        // A page nobody set apart follows the group.
        assert_eq!(scheduler.layout_at(2), GridLayout::G2x2);

        scheduler.set_page_layouts_enabled(false);
        assert_eq!(scheduler.layout_at(0), GridLayout::G2x2);
        assert_eq!(scheduler.layout_at(1), GridLayout::G2x2);
        // Off does not forget: the grid is still there for the day it goes back on.
        assert_eq!(scheduler.layouts(), &[None, Some(GridLayout::G3x3)]);
    }

    /// With no page given its own grid, every page lookup must be exactly the
    /// arithmetic it was before pages could have grids - for every layout and
    /// every length a wall can have.
    #[test]
    fn page_lookup_matches_the_old_arithmetic_for_every_layout() {
        let mut layouts = GridLayout::ALL.to_vec();
        layouts.extend(GridLayout::PORTRAIT);
        for layout in layouts {
            for total in 1..=64 {
                let scheduler = Scheduler::new(layout, 0, Some(0), total);
                assert_eq!(
                    scheduler.page_count(),
                    layout::page_count(total, layout.capacity()),
                    "layout {layout:?} total {total}"
                );
                for page in 0..scheduler.page_count() {
                    assert_eq!(
                        scheduler.info_at(page),
                        layout::page_info(page, layout, total),
                        "layout {layout:?} total {total} page {page}"
                    );
                }
                // A page past the end clamps to the last one, as before.
                assert_eq!(
                    scheduler.info_at(usize::MAX),
                    layout::page_info(usize::MAX, layout, total),
                );
            }
        }
    }

    /// Where a layout press lands: the base while the mode is off, the page on
    /// screen while it is on, and the base again when the scope says every
    /// page. The per-page grids are kept aside in both of the base cases.
    #[test]
    fn a_layout_press_lands_where_the_mode_and_scope_say() {
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), 10);
        scheduler.set_layout(GridLayout::G3x3, LayoutScope::ThisPage);
        assert_eq!(scheduler.layout(), GridLayout::G3x3);
        assert!(scheduler.layouts().is_empty(), "off stores nothing per page");

        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), 10);
        scheduler.set_page_layouts_enabled(true);
        // The first page is the base and cannot be given an override.
        scheduler.set_page_layout(0, GridLayout::G3x3);
        assert_eq!(scheduler.layout_at(0), GridLayout::G2x2, "index zero is not an override");
        scheduler.set_page(1);
        scheduler.set_layout(GridLayout::G4x4, LayoutScope::ThisPage);
        assert_eq!(scheduler.layout_at(0), GridLayout::G2x2, "the first page is untouched");
        assert_eq!(scheduler.base_layout(), GridLayout::G2x2, "and so is the base");
        assert_eq!(scheduler.layout_at(1), GridLayout::G4x4);
        assert_eq!(scheduler.layout_at(2), GridLayout::G2x2, "so is the one after it");

        scheduler.set_layout(GridLayout::G1x1, LayoutScope::AllPages);
        assert_eq!(scheduler.layout_at(0), GridLayout::G1x1);
        assert_eq!(scheduler.layout_at(1), GridLayout::G1x1);
        // Page two keeps the grid it was pinned to before the press; index
        // zero stays empty because the first page is the base.
        assert_eq!(scheduler.layouts(), &[None, Some(GridLayout::G4x4), Some(GridLayout::G2x2)]);

        scheduler.set_page_layouts_enabled(false);
        assert_eq!(scheduler.layout_at(0), GridLayout::G1x1, "still unified");
        scheduler.set_page_layouts_enabled(true);
        assert_eq!(scheduler.layout_at(1), GridLayout::G4x4, "the old grid came back");
    }

    /// A grid pressed on one page is that page's business alone: every page
    /// beside it - including the ones that had never been given a grid of their
    /// own and were following the group's - keeps the grid it is drawn in.
    ///
    /// This is what a window showing one page must be promised when a window
    /// showing another page has its grid pressed.
    #[test]
    fn a_layout_press_leaves_every_other_page_drawn_as_it_was() {
        let mut scheduler = Scheduler::new(GridLayout::G3x3, 0, Some(0), 40);
        scheduler.set_page_layouts_enabled(true);
        scheduler.set_page_layout(1, GridLayout::G2x2);
        let pages = scheduler.page_count();
        assert!(pages >= 5, "the wall needs pages that follow the group's grid");
        let before: Vec<GridLayout> = (0..pages).map(|page| scheduler.layout_at(page)).collect();

        scheduler.set_page(2);
        scheduler.set_layout(GridLayout::G4x4, LayoutScope::ThisPage);

        assert_eq!(scheduler.layout_at(2), GridLayout::G4x4, "the page pressed takes it");
        let after = scheduler.page_count();
        for page in 0..after.min(pages) {
            if page != 2 {
                assert_eq!(
                    scheduler.layout_at(page),
                    before[page],
                    "page {page} was drawn {before:?} before the press"
                );
            }
        }
        // The group's own grid is the first page's and a press on another page
        // does not move it; a page that appears later starts from it.
        assert_eq!(scheduler.base_layout(), GridLayout::G3x3);
        assert_eq!(scheduler.layout_at(200), GridLayout::G3x3);
    }

    /// Stepping a grid starts from the one on screen, even when the group's
    /// grid has moved on with a press on some other page.
    #[test]
    fn stepping_a_grid_starts_from_the_page_shown() {
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), 40);
        scheduler.set_page_layouts_enabled(true);
        scheduler.set_layout(GridLayout::G3x3, LayoutScope::ThisPage);
        scheduler.set_page(1);
        assert_eq!(scheduler.layout(), GridLayout::G2x2, "this page stayed behind");

        scheduler.cycle_layout(true, LayoutScope::ThisPage);
        assert_eq!(
            scheduler.layout_at(1),
            GridLayout::G3x3,
            "one step forward from 2x2, not from the group's 3x3"
        );
        assert_eq!(scheduler.layout_at(0), GridLayout::G3x3, "the other page still has its own");
    }

    /// A page can be set apart on its own, and the pages in between keep
    /// following the base rather than freezing the grid that was up when the
    /// neighbour was set.
    #[test]
    fn pages_between_the_base_and_a_set_page_follow_the_base() {
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), 40);
        scheduler.set_page_layouts_enabled(true);
        scheduler.set_page_layout(2, GridLayout::G1x1);
        assert_eq!(
            scheduler.layouts(),
            &[None, None, Some(GridLayout::G1x1)]
        );
        assert_eq!(scheduler.layout_at(0), GridLayout::G2x2);

        scheduler.set_base_layout(GridLayout::G4x4);
        assert_eq!(scheduler.layout_at(0), GridLayout::G4x4);
        assert_eq!(scheduler.layout_at(1), GridLayout::G4x4);
        assert_eq!(scheduler.layout_at(2), GridLayout::G1x1, "its own grid survives");
    }

    /// Turning the mode off stops reading the kept grids. A press while it is
    /// off gives every page the group's grid for now, without throwing the
    /// saved ones away: the box can be ticked again to get them back.
    #[test]
    fn grids_kept_per_page_are_ignored_but_kept_while_the_mode_is_off() {
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), 10);
        scheduler.set_page_layouts_enabled(true);
        scheduler.set_page_layout(1, GridLayout::N10);
        assert_eq!(scheduler.layout_at(1), GridLayout::N10);
        assert_eq!(scheduler.layout(), GridLayout::G2x2, "the base itself did not move");

        scheduler.set_page_layouts_enabled(false);
        assert_eq!(scheduler.layout_at(1), GridLayout::G2x2, "nothing reads it now");
        scheduler.set_layout(GridLayout::G3x3, LayoutScope::ThisPage);
        assert_eq!(scheduler.layout_at(1), GridLayout::G3x3);
        assert_eq!(scheduler.layouts()[1], Some(GridLayout::N10), "the press unifies for now");
        scheduler.set_page_layouts_enabled(true);
        assert_eq!(scheduler.layout_at(1), GridLayout::N10, "the old grid came back");
    }

    /// One window's demand produces exactly the schedule a single-window wall
    /// produced, for every layout, every page, magnified or not.
    #[test]
    fn one_view_demand_is_the_schedule_it_always_was() {
        let cameras = cameras(10);
        for layout in GridLayout::ALL {
            let mut scheduler = Scheduler::new(layout, 0, Some(0), cameras.len());
            for page in 0..scheduler.page_count() {
                scheduler.set_page(page);
                let info = layout::page_info(page, layout, cameras.len());
                for zoomed in [false, true] {
                    if zoomed {
                        scheduler.set_focus(Some(info.start));
                        scheduler.zoom_in();
                        // Past the grace a magnification holds the page for, so
                        // the schedule is the settled one.
                        scheduler.set_park_others(true);
                    } else {
                        scheduler.zoom_out();
                    }
                    let plan = scheduler.schedule(&cameras, &one(&scheduler));
                    let live: Vec<usize> = plan.live().map(|plan| plan.index).collect();
                    match plan.zoom {
                        Some(index) => {
                            assert_eq!(plan.visible, vec![Some(index)]);
                            assert_eq!(live, vec![index]);
                            assert_eq!(plan.mode_of(index), ChannelMode::Decode(StreamKind::Main));
                        }
                        None => {
                            let expected: Vec<Option<usize>> = (0..layout.capacity())
                                .map(|slot| {
                                    let index = info.start + slot;
                                    (index < cameras.len()).then_some(index)
                                })
                                .collect();
                            assert_eq!(plan.visible, expected, "{layout:?} page {page}");
                            assert_eq!(live, (info.start..info.end).collect::<Vec<_>>());
                            for index in info.start..info.end {
                                assert_eq!(plan.mode_of(index), ChannelMode::Decode(StreamKind::Sub));
                            }
                        }
                    }
                }
                scheduler.zoom_out();
            }
        }
    }

    /// A magnification parks its own page only. A second window watching
    /// another page keeps every channel of it decoded - the wall would go black
    /// on that screen otherwise - and the channel it magnified pulls its main
    /// stream for as long as it holds it.
    #[test]
    fn a_magnification_does_not_park_another_windows_page() {
        let cameras = cameras(10);
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), cameras.len());
        scheduler.zoom_in();
        scheduler.set_park_others(true);
        let demands = [
            ViewDemand { page: 0, single: Some(0) },
            ViewDemand { page: 2, single: None },
        ];
        let plan = scheduler.schedule(&cameras, &demands);

        assert_eq!(plan.mode_of(0), ChannelMode::Decode(StreamKind::Main));
        assert!(plan.mode_of(1).is_suspended(), "the magnified page's own rest is parked");
        assert_eq!(plan.mode_of(8), ChannelMode::Decode(StreamKind::Sub));
        assert_eq!(plan.mode_of(9), ChannelMode::Decode(StreamKind::Sub));
    }

    /// A page taken away by a layout change comes back when the pages do: the
    /// wall clamps what it draws, not what the viewer asked for. Clamping the
    /// wish is what left the community patch's second window stuck on the first
    /// page for good.
    #[test]
    fn a_page_taken_away_is_remembered_and_comes_back() {
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), 10);
        assert_eq!(scheduler.page_count(), 3);
        scheduler.set_page(2);
        assert_eq!(scheduler.page(), 2);

        // Five cells over ten channels is two pages: the third has nowhere to
        // show, so the wall stands on the last one.
        scheduler.set_layout(GridLayout::N5, LayoutScope::AllPages);
        assert_eq!(scheduler.page_count(), 2);
        assert_eq!(scheduler.page(), 1, "clamped to the last page that exists");

        scheduler.set_layout(GridLayout::G2x2, LayoutScope::AllPages);
        assert_eq!(scheduler.page_count(), 3);
        assert_eq!(scheduler.page(), 2, "the page the viewer chose is back");
    }

    /// A page turn is a wish too: the arrows move to the page that exists, and
    /// that is the page the wall returns to afterwards.
    #[test]
    fn turning_a_page_moves_the_wish_with_it() {
        let mut scheduler = Scheduler::new(GridLayout::G2x2, 0, Some(0), 10);
        assert!(scheduler.next_page());
        assert_eq!(scheduler.page(), 1);
        scheduler.set_layout(GridLayout::N5, LayoutScope::AllPages);
        assert_eq!(scheduler.page(), 1);
        scheduler.set_layout(GridLayout::G2x2, LayoutScope::AllPages);
        assert_eq!(scheduler.page(), 1, "where the arrows left it, not the first page");
    }
}
