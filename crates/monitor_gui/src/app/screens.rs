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

use monitor_core::workspace::{WindowRect, WindowState, WindowsFile};

/// How many windows the wall may have open at once.
///
/// Each one costs the decoders of the page it shows, and the box driving two
/// screens already runs the plan of one. Four is the ceiling the plan commits
/// to; a group without enough pages cannot reach it anyway.
pub(super) const MAX_WINDOWS: usize = 4;

/// The smallest a window may be.
///
/// The bar is one row of controls and needs this much before it would have to
/// wrap; a wrapped bar costs a row of the wall to say nothing more.
const MIN_SIZE: egui::Vec2 = egui::vec2(420.0, 270.0);

/// The size a window opens at.
const DEFAULT_SIZE: egui::Vec2 = egui::vec2(960.0, 540.0);

/// How long a change waits before the window memory is written.
///
/// A window being dragged reports a rectangle every frame; writing each one
/// would churn the disk for nothing, and the last one is the only one that
/// matters.
const WINDOW_WRITE_COALESCE: Duration = Duration::from_millis(800);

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
}

impl WallWindow {
    /// The page this window is showing, as last clamped to the group's pages.
    pub(super) fn page(&self) -> usize {
        self.page
    }

    /// What has to survive a restart: where it stood, whether it was full
    /// screen, and the page the viewer chose - the wish, not the clamp, so a
    /// page hidden by a layout change is still the page it goes back to.
    fn state(&self) -> WindowState {
        WindowState {
            geometry: self.geometry.map(|rect| WindowRect {
                x: rect.min.x,
                y: rect.min.y,
                width: rect.width(),
                height: rect.height(),
            }),
            fullscreen: self.fullscreen,
            ..Default::default()
        }
    }

    fn restore(id: u64, page: usize, state: &WindowState) -> Self {
        let mut window = Self::new(id, page);
        window.geometry = state.geometry.map(|rect| {
            egui::Rect::from_min_size(
                egui::pos2(rect.x, rect.y),
                egui::vec2(rect.width, rect.height),
            )
        });
        window.fullscreen = state.fullscreen;
        window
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
        }
    }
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
        None
    }

    /// The reason the control is muted, in the viewer's language, if it is.
    pub(super) fn blocker_text(&self) -> Option<String> {
        self.window_blocker().map(monitor_i18n::tr)
    }

    /// Opens a window on the first page no window is showing.
    ///
    /// A one-off starting point, not an arrangement: once open it turns its own
    /// pages, and two windows on the same page are allowed - a wall may repeat
    /// a page on purpose.
    pub(super) fn open_window(&mut self) {
        if self.window_blocker().is_some() {
            return;
        }
        let pages = self.scheduler.page_count();
        let shown: Vec<usize> = std::iter::once(self.scheduler.page())
            .chain(self.windows.iter().map(|window| window.page))
            .collect();
        let page = (0..pages)
            .find(|page| !shown.contains(page))
            .unwrap_or(pages.saturating_sub(1));
        let id = self.next_window_id;
        self.next_window_id += 1;
        self.windows.push(WallWindow::new(id, page));
        // The page it shows comes alive with it: the plan is the union of every
        // window's page, and this one has just joined it.
        self.needs_sync = true;
        self.mark_dirty();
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
    /// Only the count, the pages and each window's own rectangle: which screen
    /// a window belongs on is a question the platform answers, and this step
    /// does not ask it yet. A wall that has never had a window opens none.
    pub(super) fn restore_windows(&mut self) {
        if !self.config.workspace {
            return;
        }
        let path = self.windows_path();
        let Some(file) = WindowsFile::load(&path) else {
            self.windows_persisted = Some(WindowsFile::default());
            return;
        };
        self.group_pages = file.group_pages.clone();
        let pages = file.pages(self.config.active_index()).to_vec();
        let total = self.scheduler.page_count();
        for (index, state) in file.windows.iter().enumerate() {
            let page = pages.get(index).copied().unwrap_or(0).min(total.saturating_sub(1));
            let id = self.next_window_id;
            self.next_window_id += 1;
            self.windows.push(WallWindow::restore(id, page, state));
        }
        if !self.windows.is_empty() {
            // Their pages are part of the plan from the first frame.
            self.needs_sync = true;
        }
        self.windows_persisted = Some(file);
    }

    /// Where the window memory lives: beside the configuration.
    fn windows_path(&self) -> std::path::PathBuf {
        WindowsFile::beside(&self.config_path)
    }

    /// What the wall would write right now.
    fn window_snapshot(&self) -> WindowsFile {
        let mut file = WindowsFile::default();
        file.set_windows(self.windows.iter().map(WallWindow::state).collect());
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
                if !window.fullscreen {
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
                            window.geometry = Some(rect);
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
