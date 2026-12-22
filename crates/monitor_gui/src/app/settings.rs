//! The settings panel, and the tabs that are about neither cameras nor sound:
//! display (which holds the language), blackout, system and about.

use super::*;

impl XgViewApp {
    /// Opens a link the way the desktop does.
    ///
    /// egui would hand the URL to eframe, which opens it through the
    /// `webbrowser` crate - and on Windows that crate always runs the *default
    /// browser*, passing the URL to it as an argument. A `mailto:` therefore
    /// reaches a browser tab instead of the mail client, because it never meets
    /// the shell that resolves a protocol to its handler. The shell is asked
    /// here instead: `ShellExecuteW` on Windows, and the desktop's opener
    /// elsewhere.
    ///
    /// Whatever answers opens a window of its own - a browser, the mail client -
    /// and a wall held on top would be sitting in front of it, so the wall is
    /// taken off the top while it happens and put back on a clock. The clock is
    /// what says when: nothing reports that another program's window has
    /// appeared.
    pub(super) fn open_link(&mut self, ctx: &egui::Context, url: &str) {
        self.set_on_top(ctx, OnTop::SuspendedUntil(Instant::now() + LINK_TAKEOVER));
        #[cfg(windows)]
        {
            #[link(name = "shell32")]
            extern "system" {
                fn ShellExecuteW(
                    hwnd: *mut core::ffi::c_void,
                    operation: *const u16,
                    file: *const u16,
                    parameters: *const u16,
                    directory: *const u16,
                    show: i32,
                ) -> *mut core::ffi::c_void;
            }
            fn wide(text: &str) -> Vec<u16> {
                use std::os::windows::ffi::OsStrExt;
                std::ffi::OsStr::new(text).encode_wide().chain(std::iter::once(0)).collect()
            }
            const SW_SHOWNORMAL: i32 = 1;
            let operation = wide("open");
            let file = wide(url);
            // Safety: two NUL terminated wide strings that outlive the call,
            // and null for the rest. `ShellExecuteW` reports through its return
            // value, but a shell that found no handler leaves nothing to do
            // here - the wall has already stepped off the top - so it is
            // dropped.
            unsafe {
                ShellExecuteW(
                    std::ptr::null_mut(),
                    operation.as_ptr(),
                    file.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    SW_SHOWNORMAL,
                );
            }
        }
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open").arg(url).spawn();
            return;
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
        {
            let _ = std::process::Command::new("xdg-open").arg(url).spawn();
        }
        // Android has no shell to ask. egui's own opener is compiled out on this
        // target - eframe is built without its `webbrowser` feature - so the
        // activity is asked to open it with an Intent instead, which is what lets
        // a `mailto:` reach the mail app.
        #[cfg(target_os = "android")]
        crate::android::open_uri(url);
    }

    /// The settings side panel: a tab strip that stays put, and the tab's body
    /// scrolling underneath it.
    pub(super) fn settings_panel(&mut self, ui: &mut egui::Ui) {
        // The tab strip is a row of the navigation layer: Left and Right move
        // between the tabs and select as they land - the panel follows the
        // focus the way it follows a click - and Down drops into the body.
        ui.horizontal_wrapped(|ui| {
            let mut ids = [Id::NULL; SettingsTab::COUNT];
            let mut focused = None;
            self.nav.open("settings-tabs");
            for (slot, tab) in SettingsTab::ALL.into_iter().enumerate() {
                let selected = self.settings_tab == tab;
                let label = match tab {
                    SettingsTab::Cameras => monitor_i18n::tr_args(
                        "settings-tab-cameras-count",
                        &[("count", self.config.group_camera_count(self.config.active_group).into())],
                    ),
                    other => monitor_i18n::tr(other.label()),
                };
                let response = self.nav.tracked(ui.selectable_label(selected, label));
                self.name(&response, tab.label());
                if response.clicked() {
                    self.settings_tab = tab;
                    // A press takes the focus away from whatever had it and
                    // never gives it to what was pressed, so the tab just
                    // chosen takes it here and now.
                    response.request_focus();
                }
                if response.has_focus() {
                    focused = Some(tab);
                }
                ids[slot] = response.id;
            }
            // An arrow lands on a tab without a press; the panel has to follow
            // it, or the body would keep showing the old tab under the focus.
            if let Some(tab) = focused {
                self.settings_tab = tab;
            }
            // The tab in use is where an Up out of the body comes back to.
            let slot = SettingsTab::ALL.iter().position(|tab| *tab == self.settings_tab).unwrap_or(0);
            self.settings_anchor = Some(ids[slot]);
            self.nav.set_entry("settings-tabs", ids[slot]);
            self.nav.close();
        });
        ui.separator();

        // The body is one column of the navigation layer. See the "Add
        // devices" window for why sideways is spent inside a body.
        self.nav.open("settings-body");
        let mut asked = None;
        let output = egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // The scroll a direction press asked for when it had nowhere to
                // move the focus: it is spent here because this is the only
                // place egui reads a scroll request from - see `body_scroll`.
                if let Some(points) = self.body_scroll.take() {
                    // Negative is downwards, the sign a wheel delta carries:
                    // egui inverts the value again before adding it to the
                    // offset, so a positive one here would scroll up and be
                    // clamped away at the top. See the test in `crate::nav`.
                    ui.scroll_with_delta(egui::vec2(0.0, -points));
                    asked = Some(points);
                }
                match self.settings_tab {
                    SettingsTab::Display => self.settings_display(ui),
                    SettingsTab::Cameras => self.settings_cameras(ui),
                    SettingsTab::Streams => self.settings_streams(ui),
                    SettingsTab::System => self.settings_system(ui),
                    SettingsTab::Blackout => self.settings_blackout(ui),
                    SettingsTab::About => {
                        self.settings_about(ui);
                        false
                    }
                }
            });
        if let Some(points) = asked {
            tracing::debug!(
                target: "xgview::gui",
                points,
                offset = output.state.offset.y,
                content = output.content_size.y,
                view = output.inner_rect.height(),
                "the remote scrolled the settings body"
            );
        }
        let dirty = output.inner;
        self.nav.close();
        if dirty {
            self.mark_dirty();
        }
    }

    /// The wall itself: the grid, what the tiles show, and how the window opens.
    pub(super) fn settings_display(&mut self, ui: &mut egui::Ui) -> bool {
        let mut dirty = false;

        ui.label(RichText::new(monitor_i18n::tr("settings-grid")).strong());
        ui.horizontal_wrapped(|ui| {
            for layout in GridLayout::STANDARD {
                let selected = self.scheduler.layout() == layout;
                let response = self.nav.tracked(ui.selectable_label(selected, layout.label()));
                self.name(&response, layout_hint(layout));
                if response.clicked() {
                    self.set_layout(layout);
                }
            }
            let current = self.scheduler.layout();
            let active = !current.is_standard();
            let more = self
                .nav
                .tracked(ui.selectable_label(active || self.layout_picker.is_open(), current.toolbar_label()));
            self.name(&more, "toolbar-layout-more");
            if more.clicked() {
                if self.layout_picker.is_open() {
                    self.layout_picker.close();
                } else {
                    self.layout_picker.open(());
                    self.layout_picker_tab = None;
                }
                // Only for a press that came from the keyboard or a remote: a
                // pointer does not move the focus anywhere else in this program,
                // so it must not appear to move it here either.
                self.layout_picker.from = (self.layout_picker.is_open()
                    && !more.clicked_by(egui::PointerButton::Primary))
                .then_some(more.id);
            }
        });
        ui.add_space(theme::space::S);
        // Two independent abilities. A wall on a single display - including
        // the phone's one window - may still want a different grid on each
        // page. That needs no second window, so the switch is shown on every
        // platform; only the landscape wall reads the grids, the upright one
        // keeps its single portrait grid. Windows are desktop-only.
        {
            let mut per_page = self.config.per_page_layouts;
            let response = self
                .nav
                .tracked(ui.checkbox(&mut per_page, monitor_i18n::tr("settings-per-page-layouts")));
            if response.changed() {
                self.config.per_page_layouts = per_page;
                let portrait = self.is_portrait();
                self.scheduler
                    .set_page_layouts_enabled(self.config.per_page_layouts(portrait));
                self.needs_sync = true;
                dirty = true;
            }
            ui.label(
                RichText::new(monitor_i18n::tr("settings-per-page-layouts-hint"))
                    .small()
                    .color(theme::TEXT_DIM),
            );
            if self.config.per_page_layouts {
                ui.add_space(theme::space::XS);
                let clear = ui.button(monitor_i18n::tr("settings-clear-page-layouts"));
                if self.nav.tracked(clear).clicked() {
                    self.scheduler.clear_page_layouts();
                    self.needs_sync = true;
                    self.mark_dirty();
                    dirty = true;
                    self.flash(monitor_i18n::tr("settings-clear-page-layouts-cleared"), ToastKind::Info);
                }
                ui.label(
                    RichText::new(monitor_i18n::tr("settings-clear-page-layouts-hint"))
                        .small()
                        .color(theme::TEXT_DIM),
                );
            }
        }

        #[cfg(not(target_os = "android"))]
        {
            ui.add_space(theme::space::S);
            let mut multi_window = self.config.multi_window;
            let response = self
                .nav
                .tracked(ui.checkbox(&mut multi_window, monitor_i18n::tr("settings-multi-window")));
            if response.changed() {
                // Where the windows stood is worth keeping even as the switch
                // goes off: turning it back on finds the screens as they were.
                if !multi_window {
                    self.flush_windows();
                    self.close_all_windows();
                }
                self.config.multi_window = multi_window;
                self.needs_sync = true;
                if multi_window {
                    self.restore_windows();
                }
                dirty = true;
            }
            ui.label(
                RichText::new(monitor_i18n::tr("settings-multi-window-hint"))
                    .small()
                    .color(theme::TEXT_DIM),
            );
            if self.config.multi_window {
                ui.add_space(theme::space::XS);
                let clear = ui.button(monitor_i18n::tr("settings-clear-window-positions"));
                if self.nav.tracked(clear).clicked() {
                    self.clear_window_memory();
                }
                ui.label(
                    RichText::new(monitor_i18n::tr("settings-clear-window-positions-hint"))
                        .small()
                        .color(theme::TEXT_DIM),
                );
            }
        }
        ui.add_space(theme::space::S);
        ui.label(RichText::new(monitor_i18n::tr("settings-osd")).strong());
        ui.label(
            RichText::new(monitor_i18n::tr("settings-osd-hint"))
                .small()
                .color(theme::TEXT_DIM),
        );
        let corners: [(&str, &mut OsdItem); 4] = [
            ("corner-top-left", &mut self.config.osd.top_left),
            ("corner-top-right", &mut self.config.osd.top_right),
            ("corner-bottom-left", &mut self.config.osd.bottom_left),
            ("corner-bottom-right", &mut self.config.osd.bottom_right),
        ];
        let cycle_opts = OsdItem::cycle_options(&self.config.combined_info);
        for (corner, item) in corners {
            ui.horizontal(|ui| {
                ui.label(monitor_i18n::tr(corner));
                let button = controls::cycle_button(
                    &mut self.nav,
                    ui,
                    &cycle_opts,
                    item,
                    |choice| monitor_i18n::tr(choice.label()),
                );
                self.focus_names.insert(button.id, corner);
                if button.changed() {
                    dirty = true;
                }
            });
        }
        ui.add_space(theme::space::S);
        ui.horizontal(|ui| {
            ui.label(monitor_i18n::tr("settings-combined-info"));
            for slot in 0..4 {
                let label = monitor_i18n::tr_args(
                    "settings-combined-info-slot",
                    &[("n", (slot + 1).to_string().into())],
                );
                let response = self.nav.tracked(ui.button(label));
                self.name(&response, "combined-info-button");
                if response.clicked() {
                    self.combined_info_picker.open(());
                    self.combined_info_picker_slot = slot;
                    self.combined_info_picker.from =
                        (!response.clicked_by(egui::PointerButton::Primary)).then_some(response.id);
                    ui.ctx().data_mut(|d| {
                        d.insert_temp(Id::new("xgview-combined-info-focus"), (0usize, 0usize))
                    });
                }
            }
        });
        ui.add_space(theme::space::S);
        // Desktop: the full-screen switch and the two switches that follow it.
        // Android keeps only the full-screen switch - the one control that
        // means something there (the wall's own bars may hide or stay pinned);
        // `start_fullscreen` is never read on Android and staying on top is
        // unsupported there.
        let mut fullscreen = self.fullscreen;
        let full = self.nav.tracked(ui.checkbox(&mut fullscreen, monitor_i18n::tr("settings-fullscreen")));
        if full.changed() {
            self.set_fullscreen(ui.ctx(), fullscreen);
        }
        #[cfg(not(target_os = "android"))]
        {
            let mut start_fullscreen = self.config.start_fullscreen;
            let start = self.nav.tracked(ui.checkbox(&mut start_fullscreen, monitor_i18n::tr("settings-start-fullscreen")));
            if start.changed() {
                self.config.start_fullscreen = start_fullscreen;
                dirty = true;
            }
            // Windows, macOS and X11 can hold a window above the others; a Wayland
            // session and Android cannot. There it is greyed out rather than left to
            // be a switch that does nothing, the way `monitor_core::power` treats the
            // switches it cannot honour. See `crate::window`.
            let on_top_supported = window::supported();
            let mut on_top = self.config.always_on_top_fullscreen;
            ui.add_enabled_ui(on_top_supported, |ui| {
                let on_top_check = self.nav.tracked(ui.checkbox(&mut on_top, monitor_i18n::tr("settings-on-top")));
                if on_top_check.changed() {
                    self.config.always_on_top_fullscreen = on_top;
                    self.apply_window_level(ui.ctx());
                    dirty = true;
                }
            });
            if !on_top_supported {
                ui.label(RichText::new(monitor_i18n::tr("settings-on-top-unsupported")).small().color(theme::TEXT_DIM));
            }

            let mut remember = self.config.remember_window_geometry;
            let remember_check = self.nav.tracked(ui.checkbox(
                &mut remember,
                monitor_i18n::tr("settings-window-remember"),
            ));
            self.name(&remember_check, "settings-window-remember");
            if remember_check.changed() {
                self.config.remember_window_geometry = remember;
                if remember {
                    // The line below is drawn this same frame: take the
                    // current window's size and place now, not a frame later.
                    self.sample_main_memory(ui.ctx());
                }
                dirty = true;
            }
            ui.label(
                RichText::new(monitor_i18n::tr("settings-window-remember-hint"))
                    .small()
                    .color(theme::TEXT_DIM),
            );
            if !self.caps.remembers_place() {
                ui.label(
                    RichText::new(monitor_i18n::tr("settings-window-remember-hint-wayland"))
                        .small()
                        .color(theme::TEXT_DIM),
                );
            }
            if remember {
                if let Some(geometry) = self.main_memory.as_ref().and_then(|state| state.geometry) {
                    let size = format!(
                        "{} × {}",
                        geometry.width.round() as i32,
                        geometry.height.round() as i32
                    );
                    let text = if self.caps.remembers_place() {
                        monitor_i18n::tr_args(
                            "settings-window-remembered",
                            &[
                                ("size", size.into()),
                                ("x", (geometry.x.round() as i32).to_string().into()),
                                ("y", (geometry.y.round() as i32).to_string().into()),
                            ],
                        )
                    } else {
                        monitor_i18n::tr_args("settings-window-remembered-size", &[("size", size.into())])
                    };
                    ui.label(RichText::new(text).small().color(theme::TEXT_DIM));
                }
            }

            // Greyed out where a minimized window is not reported, for the reason
            // the on-top switch above is.
            let pause_supported = crate::minimized::supported();
            let mut pause = self.config.pause_when_minimized;
            ui.add_enabled_ui(pause_supported, |ui| {
                let check = self.nav.tracked(ui.checkbox(&mut pause, monitor_i18n::tr("settings-pause-minimized")));
                self.name(&check, "settings-pause-minimized");
                if check.changed() {
                    self.config.pause_when_minimized = pause;
                    dirty = true;
                }
            });
            let note = if pause_supported { "settings-pause-minimized-hint" } else { "settings-pause-minimized-unsupported" };
            ui.label(RichText::new(monitor_i18n::tr(note)).small().color(theme::TEXT_DIM));

            // Linux on a Wayland desktop: let the viewer choose XWayland,
            // because only an X11 client can be given a position there. The
            // switch shows only where it means something, and a change is for
            // the next start - the backend is chosen before winit creates the
            // event loop, so the running window cannot be moved across.
            #[cfg(target_os = "linux")]
            if crate::xwayland::wayland_desktop() {
                ui.add_space(theme::space::S);
                let mut use_xwayland = self.config.use_xwayland;
                let response = self.nav.tracked(ui.checkbox(
                    &mut use_xwayland,
                    monitor_i18n::tr("settings-xwayland"),
                ));
                self.name(&response, "settings-xwayland");
                if response.changed() {
                    self.config.use_xwayland = use_xwayland;
                    dirty = true;
                }
                ui.label(
                    RichText::new(monitor_i18n::tr("settings-xwayland-hint"))
                        .small()
                        .color(theme::TEXT_DIM),
                );
                ui.label(
                    RichText::new(monitor_i18n::tr("settings-xwayland-hint-detail"))
                        .small()
                        .color(theme::TEXT_DIM),
                );
                let running_x11 = crate::xwayland::active();
                if self.config.use_xwayland != running_x11 {
                    ui.label(
                        RichText::new(monitor_i18n::tr("settings-xwayland-restart"))
                            .small()
                            .color(theme::TEXT_DIM),
                    );
                } else if running_x11 {
                    ui.label(
                        RichText::new(monitor_i18n::tr("settings-xwayland-active"))
                            .small()
                            .color(theme::TEXT_DIM),
                    );
                }
            }
        }

        // Android only: whether the navigation bar keeps its strip (the wall is
        // narrower) or is hidden with the status bar (immersive). The activity is
        // told from the frame's layout; see `update`.
        #[cfg(target_os = "android")]
        {
            let mut reserve = self.config.reserve_navigation_bar;
            let response = self.nav.tracked(ui.checkbox(&mut reserve, monitor_i18n::tr("settings-reserve-navigation-bar")));
            if response.changed() {
                self.config.reserve_navigation_bar = reserve;
                dirty = true;
            }
            ui.label(
                RichText::new(monitor_i18n::tr("settings-reserve-navigation-bar-hint"))
                    .small()
                    .color(theme::TEXT_DIM),
            );
        }

        ui.add_space(theme::space::S);
        // Clean View: which modes hide the bars, and whether the corner OSD goes
        // with them. The delay is the old auto-hide setting, reused so an upgrade
        // keeps its value and its meaning. A change re-arms the clock: the next
        // frame must not take the bars away mid-adjustment.
        ui.label(RichText::new(monitor_i18n::tr("settings-clean-view")).strong());
        ui.label(
            RichText::new(monitor_i18n::tr("settings-clean-view-hint"))
                .small()
                .color(theme::TEXT_DIM),
        );
        ui.horizontal_wrapped(|ui| {
            let fullscreen = self.nav.tracked(ui.checkbox(
                &mut self.config.clean_view_fullscreen,
                monitor_i18n::tr("settings-clean-view-fullscreen"),
            ));
            self.name(&fullscreen, "settings-clean-view-fullscreen");
            dirty |= fullscreen.changed();
            fullscreen.on_hover_text(monitor_i18n::tr("settings-clean-view-fullscreen-tip"));

            // A real window can hide on a desktop. There is no window mode on
            // Android - `fullscreen == false` is the viewer pinning their own
            // bars - so the switch is not drawn there at all rather than shown
            // greyed out: a dead control still in the focus order has no visual
            // feedback when a remote walks onto it.
            #[cfg(not(target_os = "android"))]
            {
                let windowed = self.nav.tracked(ui.checkbox(
                    &mut self.config.clean_view_windowed,
                    monitor_i18n::tr("settings-clean-view-windowed"),
                ));
                self.name(&windowed, "settings-clean-view-windowed");
                dirty |= windowed.changed();
                windowed.on_hover_text(monitor_i18n::tr("settings-clean-view-windowed-tip"));
            }

            let osd = self.nav.tracked(ui.checkbox(
                &mut self.config.clean_view_osd,
                monitor_i18n::tr("settings-clean-view-osd"),
            ));
            self.name(&osd, "settings-clean-view-osd");
            dirty |= osd.changed();
            osd.on_hover_text(monitor_i18n::tr("settings-clean-view-osd-tip"));
        });
        ui.add_space(theme::space::XS);
        let idle = controls::slider(
            &mut self.nav,
            ui,
            &mut self.config.chrome_idle_secs,
            0.0..=10.0,
            0.5,
            "s",
            &monitor_i18n::tr("settings-chrome-idle"),
            3.5,
        );
        if idle.changed() {
            dirty = true;
        }
        ui.label(
            RichText::new(monitor_i18n::tr("settings-chrome-idle-hint"))
                .small()
                .color(theme::TEXT_DIM),
        );
        ui.label(
            RichText::new(monitor_i18n::tr("settings-clean-view-behaviour"))
                .small()
                .color(theme::TEXT_DIM),
        );

        // Interface scale. The slider shows egui's live zoom so a Ctrl/+/-/0
        // press is reflected here too, but it is applied only once the drag
        // ends: egui computes a slider's value from the pointer's logical
        // position, so changing zoom mid-drag would move the thumb under the
        // finger. Every other change (reset button, keyboard arrows) is not a
        // drag and is applied at once. Android feeds the display density as
        // `native_pixels_per_point` now, so this channel is the viewer's own
        // scale there too; see `XgViewApp::sync_zoom`.
        ui.add_space(theme::space::S);
        let mut zoom_pct = (ui.ctx().zoom_factor() * 100.0).round() as i32;
        let zoom = controls::slider(
            &mut self.nav,
            ui,
            &mut zoom_pct,
            (UI_ZOOM_MIN * 100.0) as i32..=(UI_ZOOM_MAX * 100.0) as i32,
            10.0,
            "%",
            &monitor_i18n::tr("settings-ui-zoom"),
            100,
        );
        if zoom.drag_stopped() || (zoom.changed() && !zoom.dragged()) {
            let value = (zoom_pct as f32 / 100.0).clamp(UI_ZOOM_MIN, UI_ZOOM_MAX);
            self.config.ui_zoom = value;
            ui.ctx().set_zoom_factor(value);
            dirty = true;
        }
        ui.label(
            RichText::new(monitor_i18n::tr("settings-ui-zoom-hint"))
                .small()
                .color(theme::TEXT_DIM),
        );

        ui.add_space(theme::space::S);
        if self.settings_language(ui) {
            dirty = true;
        }

        dirty
    }

    /// The interface language picker.
    ///
    /// Switching it takes effect at once: the catalogue is swapped, the fonts
    /// are reinstalled for the language's own glyphs, and a repaint draws the
    /// new text. The choice is written back to the configuration like any other
    /// setting, so the next start comes up in it.
    pub(super) fn settings_language(&mut self, ui: &mut egui::Ui) -> bool {
        let mut dirty = false;
        ui.label(RichText::new(monitor_i18n::tr("settings-language")).strong());
        ui.label(
            RichText::new(monitor_i18n::tr("settings-language-hint"))
                .small()
                .color(theme::TEXT_DIM),
        );

        // The languages are one cycling button, drawn by `controls::cycle_button`
        // - the same helper the OSD corners below use: the language in force is
        // shown, and a Left / Right press - or Enter, as on those buttons -
        // steps to the next one. The whole list never has to fit on the panel,
        // and the remote needs no other gesture to reach it.
        let chosen = monitor_i18n::current_language();
        let available = monitor_i18n::available();
        let is_auto = self.config.language.is_empty() || self.config.language == "auto";
        // `None` is auto, then a language by id in the order the catalogue
        // lists them - English first.
        let mut choices: Vec<Option<String>> = Vec::with_capacity(available.len() + 1);
        choices.push(None);
        choices.extend(available.iter().map(|info| Some(info.id.clone())));
        let mut choice = if is_auto { None } else { Some(chosen) };
        let auto_label = monitor_i18n::tr("settings-language-auto");
        let button = controls::cycle_button(&mut self.nav, ui, &choices, &mut choice, |choice| {
            match choice {
                None => auto_label.clone(),
                Some(id) => available
                    .iter()
                    .find(|info| info.id == *id)
                    .map(|info| info.name.clone())
                    .unwrap_or_else(|| id.clone()),
            }
        });
        self.focus_names.insert(button.id, "settings-language");
        if button.changed() {
            if let Some(id) = choice {
                // Always record the explicit choice so the user leaves auto
                // mode even when the language is the same as the one
                // auto-detection picked.
                let switched = monitor_i18n::set_language(&id);
                self.config.language = id.clone();
                if switched {
                    fonts::install_for(ui.ctx(), &id);
                }
            } else {
                self.config.language = "auto".to_string();
                monitor_i18n::set_language("auto");
                fonts::install_for(ui.ctx(), &monitor_i18n::current_language());
            }
            ui.ctx().request_repaint();
            dirty = true;
        }

        dirty
    }

    /// The hours the wall blacks itself out, and what that does.
    pub(super) fn settings_blackout(&mut self, ui: &mut egui::Ui) -> bool {
        // The tab strip already says which tab this is, so the body opens with
        // its hint - small and dim, as the other tabs open.
        ui.label(
            RichText::new(monitor_i18n::tr("settings-blackout-hint"))
                .small()
                .color(theme::TEXT_DIM),
        );
        ui.add_space(theme::space::M);

        // The navigation layer and the schedule are taken as locals for the
        // whole body: its rows are drawn inside layout closures, and a closure
        // cannot borrow `self` while the rows are walking it.
        let nav = &mut self.nav;
        let blackout = &mut self.config.blackout;
        let enabled = blackout.enabled;
        let mut dirty = false;

        // The switch comes first because everything below it is inert while it
        // is off, and the rows are greyed rather than hidden so that what is
        // being switched off can still be read. It carries its own label, as
        // every other standalone setting does - a bare box under a heading left
        // it unclear what it switched.
        let switch = ui.checkbox(&mut blackout.enabled, monitor_i18n::tr("settings-blackout-on"));
        nav.item(&switch);
        dirty |= switch.changed();

        // Turning the display off is a second, machine-dependent step. Where
        // there is no way to do it - Android, Wayland, an X server without
        // DPMS - the switch is not drawn at all: a greyed box would suggest a
        // setting that is merely unavailable rather than one that does not
        // exist here. The field stays in the configuration either way.
        #[cfg(not(target_os = "android"))]
        if monitor_core::display_off::supported() {
            let power_off = ui
                .add_enabled_ui(enabled, |ui| {
                    ui.checkbox(
                        &mut blackout.power_off_display,
                        monitor_i18n::tr("settings-blackout-power-off"),
                    )
                })
                .inner;
            nav.item(&power_off);
            dirty |= power_off.changed();
            ui.label(
                RichText::new(monitor_i18n::tr("settings-blackout-power-off-hint"))
                    .small()
                    .color(theme::TEXT_DIM),
            );
            if let Some(error) = &monitor_core::display_off::status().error {
                ui.label(
                    RichText::new(monitor_i18n::tr_args(
                        "settings-blackout-power-off-failed",
                        &[("error", error.as_str().into())],
                    ))
                    .small()
                    .color(theme::ERROR),
                );
            }
        }

        // The wait after an interruption. Zero is a real choice - the
        // interruption then lasts the period out - so it is a slider value
        // rather than something hidden behind a checkbox.
        let resume = controls::slider(
            nav,
            ui,
            &mut blackout.resume_after_minutes,
            0..=60,
            1.0,
            &monitor_i18n::tr("settings-blackout-minutes"),
            &monitor_i18n::tr("settings-blackout-resume"),
            1,
        );
        dirty |= resume.changed();
        // Shown whether or not the wait is zero: what zero means has to be
        // readable at the moment it is chosen.
        ui.label(
            RichText::new(monitor_i18n::tr("settings-blackout-resume-hint"))
                .small()
                .color(theme::TEXT_DIM),
        );
        ui.add_space(theme::space::M);

        // Which period is in force, or why none can be: a viewer should be able
        // to tell a wall that is about to blank from one that will not.
        let status = if !blackout.enabled {
            monitor_i18n::tr("settings-blackout-off")
        } else if let Some(window) = monitor_core::blackout::current(blackout) {
            monitor_i18n::tr_args(
                "settings-blackout-active",
                &[("until", monitor_core::blackout::format_clock(window.end).into())],
            )
        } else if blackout.is_empty() {
            monitor_i18n::tr("settings-blackout-empty")
        } else {
            monitor_i18n::tr("settings-blackout-idle")
        };
        ui.label(RichText::new(status).small().color(theme::TEXT_DIM));
        ui.add_space(theme::space::M);

        // Borrowed only now, so that the status line above could read the whole
        // schedule: a mutable borrow of the entries would have excluded it.
        let entries = &mut blackout.entries;
        let mut remove = None;
        ui.add_enabled_ui(enabled, |ui| {
            for (index, window) in entries.iter_mut().enumerate() {
                ui.horizontal_wrapped(|ui| {
                    let switch = ui.checkbox(&mut window.enabled, "");
                    nav.item(&switch);
                    dirty |= switch.changed();
                    // Last, because it takes the response with it.
                    switch.on_hover_text(monitor_i18n::tr("settings-blackout-enabled"));

                    ui.label(monitor_i18n::tr("settings-blackout-days"));
                    for day in 0..7u8 {
                        let on = window.days & (1 << day) != 0;
                        let label = monitor_i18n::tr(crate::blackout::DAY_KEYS[usize::from(day)]);
                        let toggle = ui.selectable_label(on, label);
                        nav.item(&toggle);
                        if toggle.clicked() {
                            window.days ^= 1 << day;
                            dirty = true;
                        }
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    dirty |= clock_field(nav, ui, &mut window.start);
                    ui.label(monitor_i18n::tr("settings-blackout-to"));
                    dirty |= clock_field(nav, ui, &mut window.end);
                    let trash = icons::button(
                        ui,
                        icons::Icon::Trash,
                        false,
                        &monitor_i18n::tr("settings-blackout-remove"),
                    );
                    nav.item(&trash);
                    if trash.clicked() {
                        remove = Some(index);
                    }
                });
                ui.add_space(8.0);
            }

            if let Some(index) = remove {
                entries.remove(index);
                dirty = true;
            }
            let add = ui.add_enabled(
                enabled,
                egui::Button::new(monitor_i18n::tr("settings-blackout-add")),
            );
            nav.item(&add);
            if add.clicked() {
                entries.push(monitor_core::config::BlackoutWindow::default());
                dirty = true;
            }
        });

        if dirty {
            // The blank is worked out from the configuration on every frame, so
            // there is nothing to hand to anything: the next frame acts on this.
            self.needs_sync = true;
            // A change to the display switch takes effect now, not at the next
            // schedule boundary: unchecking it while the wall is dark has to
            // light the screen again straight away.
            self.apply_power_for_blackout();
        }
        dirty
    }

    /// What the box does around the viewer: it starts it at boot, and it is the
    /// machine the decoder is chosen for.
    pub(super) fn settings_system(&mut self, ui: &mut egui::Ui) -> bool {
        // Only the desktop start-up section below changes anything on this tab.
        #[cfg(not(target_os = "android"))]
        let mut dirty = false;
        #[cfg(target_os = "android")]
        let mut dirty = false;

        ui.label(RichText::new(monitor_i18n::tr("settings-startup")).strong());
        // Desktop: the registration is ours to make, so it is a checkbox. On
        // Android it belongs to the manifest and the system, and the section
        // below shows the two things the device asks for instead.
        #[cfg(not(target_os = "android"))]
        {
            let supported = self.autostart.supported;
            let mut enabled = self.config.autostart;
            ui.add_enabled_ui(supported, |ui| {
                let boot = ui.checkbox(&mut enabled, monitor_i18n::tr("settings-autostart"));
                self.nav.item(&boot);
                if boot.changed() {
                    match autostart::set_enabled(enabled) {
                        Ok(()) => {
                            self.config.autostart = enabled;
                            self.autostart = autostart::status();
                            dirty = true;
                            self.flash(
                                monitor_i18n::tr(if enabled { "toast-autostart-on" } else { "toast-autostart-off" }),
                                ToastKind::Info,
                            );
                        }
                        Err(err) => {
                            self.autostart = autostart::status();
                            self.flash(
                                monitor_i18n::tr_args(
                                    "toast-autostart-failed",
                                    &[("error", err.to_string().into())],
                                ),
                                ToastKind::Error,
                            );
                        }
                    }
                }
            });
            if !supported {
                ui.label(RichText::new(monitor_i18n::tr("settings-autostart-unsupported")).small().color(theme::TEXT_DIM));
            }
            ui.label(
                RichText::new(monitor_i18n::tr_args(
                    "settings-mechanism",
                    &[("name", monitor_i18n::tr(&self.autostart.mechanism).into())],
                ))
                .small()
                .color(theme::TEXT_DIM),
            );
            ui.label(RichText::new(&self.autostart.detail).small().color(theme::TEXT_DIM));

            ui.add_space(theme::space::S);
            // One window per configuration: a second launch of this
            // configuration asks the one that is up to come forward instead of
            // opening another wall over it. It takes effect on the next launch,
            // like the start-up full screen above, and the lock follows the
            // configuration file rather than the installation - see
            // `crate::instance`.
            let mut one_instance = self.config.single_instance;
            let only = ui.checkbox(&mut one_instance, monitor_i18n::tr("settings-single-instance"));
            self.nav.item(&only);
            if only.changed() {
                self.config.single_instance = one_instance;
                dirty = true;
            }
        }
        #[cfg(target_os = "android")]
        self.android_boot_section(ui);

        ui.add_space(theme::space::L);
        ui.label(RichText::new(monitor_i18n::tr("settings-power")).strong());
        // Two switches, one request: `monitor_core::power` normalises them, so
        // the line under them says what the pair actually asks the machine for
        // rather than leaving the viewer to work out why one tick moved both.
        let power_supported = self.power.supported;
        let mut prevent_sleep = self.config.prevent_sleep;
        let mut keep_screen_on = self.config.keep_screen_on;
        ui.add_enabled_ui(power_supported, |ui| {
            let sleep = ui.checkbox(&mut prevent_sleep, monitor_i18n::tr("settings-prevent-sleep"));
            self.nav.item(&sleep);
            if sleep.changed() {
                dirty |= self.apply_power(prevent_sleep, keep_screen_on);
            }
            let screen = ui.checkbox(&mut keep_screen_on, monitor_i18n::tr("settings-keep-screen-on"));
            self.nav.item(&screen);
            if screen.changed() {
                dirty |= self.apply_power(prevent_sleep, keep_screen_on);
            }
        });
        ui.label(RichText::new(monitor_i18n::tr("settings-power-hint")).small().color(theme::TEXT_DIM));
        if !power_supported {
            ui.label(RichText::new(monitor_i18n::tr("settings-power-unsupported")).small().color(theme::TEXT_DIM));
        }
        ui.label(
            RichText::new(monitor_i18n::tr_args(
                "settings-mechanism",
                &[("name", monitor_i18n::tr(self.power.mechanism).into())],
            ))
            .small()
            .color(theme::TEXT_DIM),
        );
        if let Some(error) = &self.power.error {
            ui.label(RichText::new(error).small().color(theme::ERROR));
        }

        ui.add_space(theme::space::L);
        ui.label(RichText::new(monitor_i18n::tr("settings-keys")).strong());
        // One shortcut per row, the key in a monospace column of its own so the
        // list reads down the keys and not across a line of dots.
        egui::Grid::new("xgview-system-keys")
            .num_columns(2)
            .spacing([theme::space::L, theme::space::XS])
            .show(ui, |ui| {
                for (keyname, action) in [
                    ("keyname-dpad", "key-move-focus"),
                    ("keyname-enter", "key-enter"),
                    ("keyname-back", "key-back"),
                    ("keyname-num", "key-grid"),
                    ("keyname-page", "key-page"),
                    ("keyname-f1", "key-settings"),
                    ("keyname-f2", "key-add-devices"),
                    ("keyname-f11", "key-fullscreen"),
                ] {
                    ui.label(RichText::new(monitor_i18n::tr(keyname)).monospace().strong());
                    ui.label(RichText::new(monitor_i18n::tr(action)).small().color(theme::TEXT_DIM));
                    ui.end_row();
                }
            });

        ui.add_space(theme::space::L);
        dirty |= self.settings_access_section(ui);

        ui.add_space(theme::space::L);
        ui.label(RichText::new(monitor_i18n::tr("settings-actions")).strong());
        // Two actions that end the session. Exit leaves at once — a viewer that
        // pressed it has read the label. Reboot is behind a confirmation window:
        // a press beside a neighbour must not restart the machine on its own,
        // and it is drawn only where the process has the privilege to do it.
        let mut do_exit = false;
        let mut ask_reboot: Option<Option<Id>> = None;
        ui.horizontal(|ui| {
            let exit_label = monitor_i18n::tr("action-exit");
            let exit_btn = self.nav.tracked(ui.button(exit_label));
            if exit_btn.clicked() {
                do_exit = true;
            }
            if reboot::is_supported() {
                let reboot_label = monitor_i18n::tr("action-reboot");
                let reboot_btn = self.nav.tracked(ui.button(reboot_label));
                if reboot_btn.clicked() {
                    // Only for a press that came from the keyboard or a remote:
                    // a pointer does not move the focus anywhere else in this
                    // program, so it must not appear to move it here either.
                    ask_reboot = Some(
                        (!reboot_btn.clicked_by(egui::PointerButton::Primary))
                            .then_some(reboot_btn.id),
                    );
                }
            }
        });
        if do_exit {
            self.quit(ui.ctx());
        }
        if let Some(from) = ask_reboot {
            self.system_confirm.open(());
            self.system_confirm.from = from;
        }

        dirty
    }

    /// The access-control section on the System tab.
    ///
    /// The whole section turns on from one box on its title row. Everything
    /// below that row is drawn only when a PIN exists: an off switch should
    /// not show a viewer what they cannot yet use, and a disabled row left
    /// visible would only be a promise of a setting they have not unlocked.
    /// The box itself is the PIN's presence - there is no second flag to keep
    /// in step with it.
    fn settings_access_section(&mut self, ui: &mut egui::Ui) -> bool {
        let mut dirty = false;
        let enabled = self.config.access.pin.is_some();
        let mut checked = enabled;
        // The box *is* the title, not a control beside one: on the other
        // settings a row is a label plus its value, but here the label and
        // the switch are the same decision. Folding them into one widget
        // also lets the remote's ring name it and click its text as well as
        // the square, where a separate label was only decoration.
        let title = RichText::new(monitor_i18n::tr("settings-access")).strong();
        let box_ = self.nav.tracked(ui.checkbox(&mut checked, title));
        if box_.clicked() {
            // Only a press that came from the ring gives the focus back. A
            // pointer press moves no focus anywhere else in this program,
            // so nothing is owed on the way out.
            let from = (!box_.clicked_by(egui::PointerButton::Primary))
                .then_some(box_.id);
            if checked && !enabled {
                // Turning on asks for a new PIN at once. Nothing is written
                // until the window confirms, so cancelling it leaves the box
                // unchecked and the viewer untouched.
                self.pin_setup.open(PinSetup::default());
                self.pin_setup.from = from;
            } else if !checked && enabled {
                // Turning off needs the current PIN even though the settings
                // panel is already authorized: this is a confirmation, not
                // an entrance.
                self.require_pin_confirm(PendingIntent::DisableAccess, from);
            }
        }
        ui.label(RichText::new(monitor_i18n::tr("settings-access-hint"))
            .small().color(theme::TEXT_DIM));

        if !enabled {
            return dirty;
        }

        ui.add_space(theme::space::XS);
        // One number replaces the three radio choices: zero is a whole-run
        // session, any positive value is an idle window in minutes. The
        // slider carries its own reset button, set to zero so pressing it
        // returns to the default "no timeout" rather than a remembered number.
        // `controls::slider` also turns the remote's Left and Right into steps
        // while Up and Down keep walking the form.
        let timeout = controls::slider(
            &mut self.nav,
            ui,
            &mut self.config.access.timeout_minutes,
            0..=240,
            1.0,
            // Reuse the blackout tab's minutes unit: its Fluent value carries
            // the leading space that makes the slider read "0 min" rather
            // than "0Minutes", in every language at once.
            &monitor_i18n::tr("settings-blackout-minutes"),
            &monitor_i18n::tr("settings-timeout"),
            0,
        );
        dirty |= timeout.changed();
        // Zero is a real choice, so say what it does where the slider is: the
        // gate stays open until the viewer locks it or the program closes.
        ui.label(
            RichText::new(monitor_i18n::tr("settings-timeout-hint"))
                .small()
                .color(theme::TEXT_DIM),
        );

        ui.add_space(theme::space::XS);
        // Both directions are free. The setting only decides what the *next*
        // run asks for; it grants no access now and hides nothing in this run,
        // so a second PIN question here would be one too many.
        let mut locked = self.config.access.lock_at_startup;
        let lock = self.nav.tracked(ui.checkbox(
            &mut locked,
            monitor_i18n::tr("settings-lock-at-startup"),
        ));
        if lock.clicked() && locked != self.config.access.lock_at_startup {
            self.config.access.lock_at_startup = locked;
            dirty = true;
        }
        ui.label(
            RichText::new(monitor_i18n::tr("settings-lock-at-startup-hint"))
                .small()
                .color(theme::TEXT_DIM),
        );

        ui.add_space(theme::space::XS);
        // Both actions end the section on one row. Changing the PIN is a
        // confirmation of the current one; locking needs none and takes
        // effect at once, closing the panels with it.
        ui.horizontal(|ui| {
            let change = self.nav.tracked(ui.button(monitor_i18n::tr("settings-change-pin")));
            if change.clicked() {
                let from = (!change.clicked_by(egui::PointerButton::Primary))
                    .then_some(change.id);
                self.require_pin_confirm(PendingIntent::ChangePin, from);
            }
            if self.nav.tracked(ui.button(monitor_i18n::tr("settings-lock-now"))).clicked() {
                self.lock_access();
            }
        });
        dirty
    }

    /// The Android start-on-boot section.
    ///
    /// Android starts nothing from the boot broadcast unless the system allows
    /// it, and there is nothing to toggle from here: the receiver is declared in
    /// the manifest. What the device asks for is one of two things, so both are
    /// shown with the screen that sets each, and the adb route is written out
    /// for a deployment that has a computer at hand.
    #[cfg(target_os = "android")]
    pub(super) fn android_boot_section(&mut self, ui: &mut egui::Ui) {
        // The two states only change while the viewer is away in the system
        // settings, so reading them twice a second is enough and keeps the JNI
        // calls off every frame.
        if self.time - self.android_boot_at > 0.5 {
            self.android_boot = (crate::android::overlay_allowed(), crate::android::is_home_app());
            self.android_boot_at = self.time;
        }
        let (overlay, home) = self.android_boot;

        ui.label(
            RichText::new(monitor_i18n::tr("android-boot-hint"))
                .small()
                .color(theme::TEXT_DIM),
        );
        ui.add_space(theme::space::S);

        ui.horizontal(|ui| {
            let button = ui.button(monitor_i18n::tr("android-home-button"));
            self.nav.item(&button);
            self.name(&button, "android-home-name");
            if button.clicked() {
                crate::android::open_home_settings();
                self.android_boot_at = f64::NEG_INFINITY;
            }
            ui.label(
                RichText::new(monitor_i18n::tr(if home { "android-home-yes" } else { "android-home-no" }))
                    .small()
                    .color(if home { theme::LIVE } else { theme::TEXT_DIM }),
            );
        });
        ui.horizontal(|ui| {
            let button = ui.button(monitor_i18n::tr("android-overlay-button"));
            self.nav.item(&button);
            self.name(&button, "android-overlay-name");
            if button.clicked() {
                crate::android::open_overlay_settings();
                self.android_boot_at = f64::NEG_INFINITY;
            }
            ui.label(
                RichText::new(monitor_i18n::tr(if overlay { "android-overlay-yes" } else { "android-overlay-no" }))
                    .small()
                    .color(if overlay { theme::LIVE } else { theme::TEXT_DIM }),
            );
        });

        ui.add_space(theme::space::S);
        ui.label(
            RichText::new(monitor_i18n::tr_args("android-adb-hint", &[("nl", "\n".into())]))
            .small()
            .color(theme::TEXT_DIM),
        );
    }

    /// What the program is, where its configuration lives, and the export /
    /// import of that configuration.
    pub(super) fn settings_about(&mut self, ui: &mut egui::Ui) {
        // Version and authors come from the manifest, declared once in
        // `[workspace.package]` and inherited by every crate, so the about
        // panel cannot drift from Cargo.toml. The description is translated
        // (`about-description`), with the English pack matching the manifest.
        // The name is the display name, not the crate name (this crate is
        // `monitor_gui`).
        ui.label(monitor_i18n::tr_args(
            "about-title",
            &[
                ("app", monitor_core::APP_DISPLAY_NAME.into()),
                ("description", monitor_i18n::tr("about-description").into()),
            ],
        ));
        // The author is a mailto link, with the version and the copyright years
        // either side of it so the line still reads as one sentence. The years
        // are the ones the binary was built in; see `copyright_years`.
        let (author, email) = monitor_core::author();
        ui.horizontal(|ui| {
            ui.label(monitor_i18n::tr_args("about-version-by", &[("version", env!("CARGO_PKG_VERSION").into())]));
            if email.is_empty() {
                ui.label(author);
            } else {
                // `Ui::link` rather than `hyperlink_to`: the click is opened
                // through the shell here, so a `mailto:` reaches the mail
                // client. See `open_link`.
                let link = ui.link(format!("{author} <{email}>"));
                self.nav.item(&link);
                self.name(&link, "about-author-name");
                if link.clicked() {
                    self.open_link(ui.ctx(), &monitor_core::author_mailto());
                }
            }
            ui.label(monitor_i18n::tr_args("about-copyright", &[("years", monitor_core::copyright_years().into())]));
        });
        // Where the project lives, right under the version line. A link like the
        // author's, but a wrapping label rather than `Ui::link`: the settings
        // panel is narrow and the URL is longer than one line there.
        ui.label(monitor_i18n::tr("about-repository"));
        let repository = ui.add(
            egui::Label::new(RichText::new(REPOSITORY_URL).color(theme::ACCENT))
                .wrap()
                .sense(egui::Sense::click()),
        );
        let repository = self.nav.tracked(repository);
        self.name(&repository, "about-repository");
        if repository.clicked() {
            self.open_link(ui.ctx(), REPOSITORY_URL);
        }
        #[cfg(juanz)]
        {
            let mut link: Option<String> = None;
            let juanz = crate::juanz::button(ui, &mut self.nav, &mut |url| link = Some(url.to_owned()));
            self.name(&juanz, "about-donate");
            if let Some(url) = link {
                self.open_link(ui.ctx(), &url);
            }
        }
        let decoder_mode = monitor_i18n::tr(if self.hardware_decoder {
            "about-decoder-hardware"
        } else {
            "about-decoder-software"
        });
        ui.label(monitor_i18n::tr_args(
            "about-decoder",
            &[("backend", self.decoder.into()), ("mode", decoder_mode.into())],
        ));
        ui.label(monitor_i18n::tr_args(
            "about-config",
            &[("path", self.config_path.display().to_string().into())],
        ));

        // The export / import pair. The export is sealed with a passphrase by
        // default, which the prompt asks for before the file is written;
        // unticking the box beside it writes the JSON in clear instead. On a
        // desktop both directions open the viewer's own file picker; on Android
        // the export goes into the public Download/xgview folder through the
        // activity, and the import walks the picker through that same folder.
        // The hint says where the file goes.
        ui.add_space(theme::space::M);
        ui.horizontal(|ui| {
            let export = ui.button(monitor_i18n::tr("about-export"));
            self.nav.item(&export);
            self.name(&export, "about-export-name");
            if export.clicked() {
                // The passphrase first: nothing is written until it has been
                // typed twice, and the file dialog that follows is opened from
                // the prompt. With the box unticked there is none to ask for,
                // and the dialog opens straight away.
                //
                // The button is remembered here, because by the time that dialog
                // is up the focus has been through the prompt on the way.
                //
                // Only for a press that came from the keyboard or a remote: a
                // pointer does not move the focus anywhere else in this program,
                // so it must not appear to move it here either.
                if !export.clicked_by(egui::PointerButton::Primary) {
                    self.file_dialog_anchor = Some(export.id);
                }
                if self.encrypt_export {
                    self.passphrase.open(Passphrase::for_export());
                } else {
                    self.ask_for_file(FileJob::Export(None));
                }
            }
            let encrypt = ui.checkbox(&mut self.encrypt_export, monitor_i18n::tr("about-encrypt-export"));
            self.nav.item(&encrypt);
            self.name(&encrypt, "about-encrypt-export-name");
        });
        ui.horizontal(|ui| {
            let import = ui.button(monitor_i18n::tr("about-import"));
            self.nav.item(&import);
            self.name(&import, "about-import-name");
            if import.clicked() {
                // A sealed document opens the passphrase prompt instead, which
                // is drawn on the wall. See `ask_for_file`.
                //
                // Remembered for a keyboard or remote press only, as the export
                // is: a pointer leaves the focus where it found it.
                if !import.clicked_by(egui::PointerButton::Primary) {
                    self.file_dialog_anchor = Some(import.id);
                }
                self.ask_for_file(FileJob::Import);
            }
            let only = ui.checkbox(&mut self.import_cameras_only, monitor_i18n::tr("about-only-cameras"));
            self.nav.item(&only);
            self.name(&only, "about-only-cameras-name");
        });
        ui.label(RichText::new(self.import_hint()).small().color(theme::TEXT_DIM));

        // The machine itself, under everything else the page says - the one
        // place a viewer looks to see what this installation is running on. The
        // numbers are re-read at most once a second and only while the page is
        // open; the page asks for the repaint that keeps them moving.
        ui.add_space(theme::space::M);
        ui.separator();
        self.vitals.refresh(Duration::from_secs(1));
        ui.ctx().request_repaint_after(Duration::from_millis(500));
        match self.vitals.memory_percent() {
            Some(percent) if self.vitals.total_memory() > 0 => {
                let megabytes = |bytes: u64| (bytes / (1024 * 1024)) as usize;
                ui.label(monitor_i18n::tr_args(
                    "about-memory",
                    &[
                        ("used", megabytes(self.vitals.used_memory()).into()),
                        ("total", megabytes(self.vitals.total_memory()).into()),
                        ("percent", (percent as usize).into()),
                    ],
                ));
            }
            _ => {
                ui.label(monitor_i18n::tr("about-memory-unknown"));
            }
        }
        // Android does not let an application read the processor counters, so
        // the line is left out there rather than drawn as an unknown.
        #[cfg(not(target_os = "android"))]
        match self.vitals.cpu_percent() {
            Some(percent) => {
                ui.label(monitor_i18n::tr_args(
                    "about-cpu",
                    &[("percent", (percent.round() as usize).into())],
                ));
            }
            None => {
                ui.label(monitor_i18n::tr("about-cpu-unknown"));
            }
        }
        ui.label(monitor_i18n::tr_args(
            "about-network-current",
            &[("mbps", format!("{:.2}", self.network_traffic.current_mbps()).into())],
        ));
        ui.label(monitor_i18n::tr_args(
            "about-network-average",
            &[("mbps", format!("{:.2}", self.network_traffic.average_mbps()).into())],
        ));
        ui.label(monitor_i18n::tr_args("about-system", &[("os", self.vitals.os().into())]));
        ui.label(monitor_i18n::tr_args(
            "about-uptime",
            &[("duration", uptime_text(self.started.elapsed()).into())],
        ));
    }
}
