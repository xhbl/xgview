//! The Cameras tab, the group list and the reorder mode: what a camera is called,
//! where it sits and which group it is in.

use super::*;

/// Row width kept for the controls after the camera name: sub-stream badge,
/// infer button, aspect button, address and origin. The name takes what is
/// left so a long name cannot push the controls off the row.
const NAME_RESERVE: f32 = 205.0;
/// Row width kept for the origin label and the remove icon after the RTSP
/// address. "Synology" is the longest origin; the icon is 24pt.
const ADDRESS_RESERVE: f32 = 85.0;
/// The theme's monospace style is 14pt; the address sits one step below it.
const ADDRESS_FONT_SIZE: f32 = 12.0;

/// What the camera list collected while it was drawn.
///
/// Every control in a row writes here rather than to the configuration: the
/// row borrows its camera in order to draw it, and the actions that change
/// one are applied once the whole list has been drawn.
#[derive(Default)]
struct RowActions {
    toggle: Option<(usize, bool)>,
    ask_remove: Option<(usize, String, Option<Id>)>,
    edit: Option<(usize, Option<Id>)>,
    aspect_change: Option<(usize, TileAspect)>,
    infer: Option<usize>,
    connect_change: Option<usize>,
    stream_change: Option<usize>,
}

impl XgViewApp {
    /// The cameras the wall shows, and the way to add more.
    pub(super) fn settings_cameras(&mut self, ui: &mut egui::Ui) -> bool {
        // The reorder mode draws its own list and writes nothing back until it
        // is confirmed. See `cameras_reorder`.
        if let Some(order) = self.reorder.clone() {
            self.cameras_reorder(ui, &order);
            ui.add_space(theme::space::M);
            let mut confirm_clicked = false;
            let mut cancel_clicked = false;
            ui.horizontal(|ui| {
                let confirm = ui.button(monitor_i18n::tr("cameras-confirm-order"));
                self.nav.item(&confirm);
                self.name(&confirm, "cameras-confirm-order");
                confirm_clicked = confirm.clicked();
                let cancel = ui.button(monitor_i18n::tr("cancel"));
                self.nav.item(&cancel);
                self.name(&cancel, "cameras-cancel-order");
                cancel_clicked = cancel.clicked();
            });
            if cancel_clicked {
                self.cancel_reorder();
                return false;
            }
            if confirm_clicked {
                return self.apply_reorder();
            }
            return false;
        }
        self.cameras_list(ui)
    }

    /// Parks the view the scheduler holds into the group it belongs to: the
    /// configuration is where a group's layout, paging and focus wait while it
    /// is not on the wall.
    pub(super) fn park_group_view(&mut self) {
        // Park the group's own grid - the first page's - not the grid of
        // whichever page is on screen, which may be an override.
        let (layout, page, focus) =
            (self.scheduler.base_layout(), self.scheduler.page(), self.scheduler.focus());
        let portrait = self.orientation.is_portrait();
        // The per-page grids are part of the view being parked, but they only
        // exist on the landscape side; upright keeps the single grid the view
        // already carries.
        let layouts = (!portrait).then(|| self.scheduler.layouts().to_vec());
        let group = self.config.group_mut();
        group.set_view(portrait, layout, page, focus);
        if let Some(layouts) = layouts {
            group.page_layouts = layouts;
        }
        // The order is not parked here: a drag and a list rearrangement both
        // write it where they happen, and copying the scheduler's enabled-only
        // view back would drop the disabled entries the list keeps.
    }

    /// Loads the active group's view into the scheduler. The cameras follow on
    /// the next [`Self::sync`].
    ///
    /// The magnified viewport goes with the wall it was opened on: a channel
    /// index is a place in a group's camera list, so keeping it would open the
    /// new group magnified on whatever sits at that index there. A group
    /// arriving on the wall arrives whole, on the page and focus it was left at.
    pub(super) fn load_group_view(&mut self) {
        self.tile_bar.hide();
        // A recording belongs to a camera of the group being left; the group
        // arriving has its own, and nothing of the old one is drawn here.
        self.leave_playback();
        self.zoom_out();
        let (layout, page, focus) = self.config.group().view(self.orientation.is_portrait());
        // The length of the group first: `set_page` and `set_focus` keep to the
        // grid that is there, and a group that arrived with more cameras than
        // the one being left would otherwise have its page and its focus cut
        // down to the old size - and `sync` would write the loss back.
        self.scheduler.set_channel_count(self.config.enabled_count());
        // Whatever the group being left kept is replaced whole, and the mode
        // follows: per-page grids belong to the landscape side.
        let portrait = self.orientation.is_portrait();
        self.scheduler.set_page_layouts_enabled(self.config.per_page_layouts(portrait));
        self.scheduler.restore_layouts(if portrait {
            Vec::new()
        } else {
            self.config.group().page_layouts.clone()
        });
        self.scheduler.restore_order(self.config.active_order());
        self.scheduler.set_base_layout(layout);
        self.scheduler.set_page(page);
        self.scheduler.set_focus(focus);
        self.needs_sync = true;
        self.apply_audio();
    }

    /// Switches the wall to another camera group.
    pub(super) fn switch_group(&mut self, index: usize) {
        if index == self.config.active_index() {
            return;
        }
        self.park_group_view();
        // The pages the windows are on belong to the group being left; the
        // group arriving brings its own. The windows themselves do not close:
        // they are screens, and a screen does not stop being one.
        self.store_window_pages();
        self.config.active_group = index;
        self.load_group_view();
        self.restore_window_pages();
        // A group switch is one of the moments a wait cannot be taken.
        self.flush_windows();
    }

    /// The camera list as configured, with the button that opens the reorder
    /// mode at its foot. Returns `true` when the configuration changed.
    /// The Cameras tab: the group selector, the list, and the group's own
    /// two uncommon actions at the foot.
    pub(super) fn cameras_list(&mut self, ui: &mut egui::Ui) -> bool {
        let mut dirty = self.group_strip(ui);
        self.add_buttons(ui);
        dirty |= self.camera_rows(ui);
        self.reorder_trigger(ui);
        dirty |= self.group_foot(ui);
        dirty
    }

    /// The group selector: a tab per group, and the button that adds one.
    fn group_strip(&mut self, ui: &mut egui::Ui) -> bool {
        let mut dirty = false;

        // Which group the wall is showing comes first, as a strip of tabs like
        // the settings tabs above, with the button that adds one at its end: the
        // buttons under it add to that group, and the list below it is that
        // group's. Renaming and removing are the uncommon half of the choice, so
        // their controls are at the foot of the page instead.
        let active = self.config.active_group;
        let labels: Vec<String> = (0..self.config.groups.len())
            .map(|index| {
                monitor_i18n::tr_args(
                    "settings-group-label",
                    &[
                        ("name", dialogs::group_name(&self.config, index).into()),
                        ("count", self.config.group_camera_count(index).into()),
                    ],
                )
            })
            .collect();
        let mut switch = None;
        let mut add = false;
        ui.horizontal_wrapped(|ui| {
            for (index, label) in labels.into_iter().enumerate() {
                let tab = ui.selectable_label(active == index, label);
                self.nav.item(&tab);
                if tab.clicked() {
                    switch = Some(index);
                }
            }
            let button = ui.button(monitor_i18n::tr("settings-group-add"));
            self.nav.item(&button);
            if button.clicked() {
                add = true;
            }
        });
        if let Some(index) = switch {
            self.switch_group(index);
            dirty = true;
        }
        if add {
            // The new group is named for the viewer to type over, and it is the
            // one on the wall - so the page under the strip is its page, and the
            // field that names it takes the focus.
            let index = self.config.add_group(monitor_i18n::tr("settings-group-new"));
            self.switch_group(index);
            self.focus_group_name = true;
            dirty = true;
        }
        ui.add_space(theme::space::S);
        dirty
    }

    /// The two ways a camera gets into the group: found on the network, or
    /// typed in. Both open the discovery window on the tab that asks for it.
    fn add_buttons(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let devices = ui.button(monitor_i18n::tr("cameras-add-devices"));
            self.nav.item(&devices);
            if devices.clicked() {
                self.discovery.open = true;
                self.discovery.tab = Tab::Onvif;
                // Only for a press that came from the keyboard or a remote: a
                // pointer does not move the focus anywhere else in this program,
                // so it must not appear to move it here either.
                self.discovery.from =
                    (!devices.clicked_by(egui::PointerButton::Primary)).then_some(devices.id);
            }
            let manual = ui.button(monitor_i18n::tr("cameras-add-manually"));
            self.nav.item(&manual);
            if manual.clicked() {
                self.discovery.open = true;
                self.discovery.tab = Tab::Manual;
                self.discovery.from =
                    (!manual.clicked_by(egui::PointerButton::Primary)).then_some(manual.id);
            }
        });
        ui.add_space(theme::space::S);
    }

    /// The cameras of the group on the wall, and the actions their controls ask
    /// for.
    fn camera_rows(&mut self, ui: &mut egui::Ui) -> bool {
        let mut dirty = false;

        let mut actions = RowActions::default();
        // Only the group the selector chose, in the one order the wall also
        // reads. The slot is still a position in the whole list, which is what
        // the actions below write back through.
        let active = self.config.active_group;
        let slots = self.config.group_slots_in_display_order(active);
        for (row, slot) in slots.into_iter().enumerate() {
            let fill = if row % 2 == 0 {
                theme::PANEL
            } else {
                theme::ROW_ALT
            };
            egui::Frame::new()
                .fill(fill)
                .inner_margin(egui::Margin::symmetric(4, 1))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    self.camera_row(ui, slot, &mut actions);
                });
        }
        if let Some((slot, aspect)) = actions.aspect_change {
            if let Some(camera) = self.config.cameras.get_mut(slot) {
                camera.aspect = aspect;
            }
            // A display choice: nothing is reopened, the tiles just paint
            // differently from this frame on.
            dirty = true;
        }
        if let Some((slot, name, from)) = actions.ask_remove {
            self.remove_confirm.open(RemoveConfirm { slot, name });
            self.remove_confirm.from = from;
        }
        if let Some((slot, enabled)) = actions.toggle {
            if let Some(camera) = self.config.cameras.get_mut(slot) {
                camera.enabled = enabled;
            }
            self.needs_sync = true;
            dirty = true;
        }
        if let Some(slot) = actions.infer {
            if let Some(camera) = self.config.cameras.get_mut(slot) {
                if camera.apply_sub_inference() {
                    self.needs_sync = true;
                    dirty = true;
                } else {
                    self.flash(monitor_i18n::tr("toast-no-sub"), ToastKind::Error);
                }
            }
        }
        if let Some((slot, from)) = actions.edit {
            let draft = self.config.cameras.get(slot).map(CameraDraft::from_source);
            if let Some(draft) = draft {
                self.camera_edit.open(CameraEdit { slot, draft });
                self.camera_edit.from = from;
            }
        }
        if let Some(slot) = actions.connect_change {
            if let Some(camera) = self.config.cameras.get_mut(slot) {
                camera.advance_connection();
            }
            // The connection is part of the schedule plan, so the channel is
            // reopened with the new one on the next sync.
            self.needs_sync = true;
            dirty = true;
        }
        if let Some(slot) = actions.stream_change {
            if let Some(camera) = self.config.cameras.get_mut(slot) {
                camera.advance_stream();
            }
            // The stream a tile pulls is part of the plan in the same way, so the
            // channel re-targets on the next sync - and holds its last frame
            // until the new stream delivers one; see `ScheduleChange`.
            self.needs_sync = true;
            dirty = true;
        }

        dirty
    }

    /// One camera of the group, on two lines. What was pressed is left in
    /// `actions` for the caller to apply once the whole list has been drawn.
    fn camera_row(&mut self, ui: &mut egui::Ui, slot: usize, actions: &mut RowActions) {
        let camera = &mut self.config.cameras[slot];
        ui.horizontal(|ui| {
            let mut camera_enabled = camera.enabled;
            let enable = ui.checkbox(&mut camera_enabled, "");
            self.nav.item(&enable);
            if enable.changed() {
                actions.toggle = Some((slot, camera_enabled));
            }
            let name_width = (ui.available_width() - NAME_RESERVE).max(32.0);
            ui.allocate_ui_with_layout(
                egui::vec2(name_width, ui.spacing().interact_size.y),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(camera.name.trim()).strong())
                            .truncate()
                            .halign(egui::Align::LEFT)
                            .show_tooltip_when_elided(true),
                    );
                },
            );
            if let Some(sub) = camera.rtsp_sub.as_deref() {
                let inferred = sub_is_derived(camera, sub);
                ui.label(
                    RichText::new(monitor_i18n::tr(if inferred { "cameras-sub-derived" } else { "cameras-sub-set" }))
                        .small()
                        .color(theme::ACCENT),
                );
            } else if !camera.is_restream() && infer_sub_stream(&camera.rtsp_main).is_some() {
                // The vendor sub-stream rules only match a camera's own
                // address; a go2rtc or Frigate restream is a stream name, so
                // the offer is drawn only where there is something to infer.
                let infer_button = ui.small_button(monitor_i18n::tr("cameras-infer-sub"));
                self.nav.item(&infer_button);
                if infer_button.clicked() {
                    actions.infer = Some(slot);
                }
            }
            // The stream switch: a press moves this tile between the sub
            // stream the wall pulls on every other one and the main stream
            // the viewer pinned it to. It reads the tag the tile's corner
            // reads - see `grid`'s stream item - under the same dot, so the
            // row and the picture say the same thing, and it is drawn only
            // where there is a second address to pull: with one address both
            // of its stops are the same stream.
            if camera.has_sub() {
                let stream_button = ui
                    .small_button(
                        RichText::new(format!("● {}", monitor_i18n::tr(camera.grid_stream().tag())))
                            .small()
                            .color(theme::ACCENT),
                    )
                    .on_hover_text(monitor_i18n::tr("cameras-stream-tip"));
                self.nav.item(&stream_button);
                if stream_button.clicked() {
                    actions.stream_change = Some(slot);
                }
            }
            // The connection switch: a press moves the camera on to the next
            // stop it offers - `AUTO/RTSP/MSE` for a camera with an MSE
            // address, `TCP/UDP` for one on RTSP alone. Its tip names what it
            // switches: the protocol where there are two to choose from, the
            // RTSP transport where there is only RTSP. A camera carried over
            // a WebSocket url has a single transport, so it has nothing to
            // switch and the button is left off.
            if !camera.is_ws_stream() {
                let tip = if camera.has_mse() { "cameras-connect-tip" } else { "cameras-transport-tip" };
                let connect_button = ui
                    .small_button(RichText::new(camera.connection_label()).small().color(theme::ACCENT))
                    .on_hover_text(monitor_i18n::tr(tip));
                self.nav.item(&connect_button);
                if connect_button.clicked() {
                    actions.connect_change = Some(slot);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // The edit icon stays on the controller row; the remove icon
                // has its own row with the address. Registered here first so
                // a remote reaches the change before the delete.
                let edit_button = icons::button_sized(ui, Icon::Edit, false, false, &monitor_i18n::tr("cameras-edit-tip"), ROW_ICON);
                self.nav.item(&edit_button);
                self.focus_names.insert(edit_button.id, "cameras-edit-name");
                if edit_button.clicked() {
                    let from = (!edit_button.clicked_by(egui::PointerButton::Primary))
                        .then_some(edit_button.id);
                    actions.edit = Some((slot, from));
                }
            });
        });
        // The address, the display mode and where the camera came from, on
        // a line of their own: squeezed onto the row above, they ran into
        // each other. The mode is a button - a press moves it on to the
        // next one - and the tile carries the same mode in its corner.
        ui.horizontal(|ui| {
            ui.add_space(theme::space::S);
            let aspect = camera.aspect;
            let aspect_button = ui
                .small_button(RichText::new(monitor_i18n::tr(aspect.label())).small().color(theme::ACCENT))
                .on_hover_text(monitor_i18n::tr("cameras-aspect-tip"));
            self.nav.item(&aspect_button);
            self.focus_names.insert(aspect_button.id, "cameras-aspect-name");
            if aspect_button.clicked() {
                actions.aspect_change = Some((slot, aspect.next()));
            }
            // The address follows the connection mode, so a camera on MSE
            // reads out its MSE address. Where there is a second address,
            // the tooltip names both.
            let address = camera.masked_uri(StreamKind::Main);
            let address_width = (ui.available_width() - ADDRESS_RESERVE).max(32.0);
            let address_label = ui.allocate_ui_with_layout(
                egui::vec2(address_width, ui.spacing().interact_size.y),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(&address).monospace().size(ADDRESS_FONT_SIZE).color(theme::TEXT_DIM))
                            .truncate()
                            .halign(egui::Align::LEFT)
                            .show_tooltip_when_elided(!camera.has_mse()),
                    )
                },
            ).inner;
            if let Some(mse) = camera.masked_mse_uri(StreamKind::Main) {
                address_label.on_hover_text(format!(
                    "rtsp: {}\nmse:  {}",
                    camera.masked_rtsp_uri(StreamKind::Main),
                    mse
                ));
            }
            ui.label(RichText::new(monitor_i18n::tr(camera.origin.label())).small().color(theme::TEXT_DIM));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // The remove icon has the address row to itself, away from
                // the edit icon above. A pointer does not move the focus in
                // this program, so only a key press hands it back on delete.
                let remove_button = icons::button_sized(ui, Icon::Trash, false, false, &monitor_i18n::tr("cameras-remove-tip"), ROW_ICON);
                self.nav.item(&remove_button);
                self.focus_names.insert(remove_button.id, "cameras-remove-name");
                if remove_button.clicked() {
                    let from = (!remove_button.clicked_by(egui::PointerButton::Primary))
                        .then_some(remove_button.id);
                    actions.ask_remove = Some((slot, camera.name.clone(), from));
                }
            });
        });
    }

    /// The button that starts rearranging.
    fn reorder_trigger(&mut self, ui: &mut egui::Ui) {
        // Rearranging begins here, and changes nothing yet: the mode works on a
        // copy of the order and the configuration is written only when it is
        // confirmed. Hidden with fewer than two cameras - there is nothing to
        // arrange. The identifier is fixed, so the button that opens the mode
        // can be given the focus back when the mode closes.
        if self.config.group_camera_count(self.config.active_group) >= 2 {
            ui.add_space(theme::space::M);
            let trigger =
                ui.push_id("xgview-reorder-trigger", |ui| ui.button(monitor_i18n::tr("cameras-reorder"))).inner;
            self.nav.item(&trigger);
            self.name(&trigger, "cameras-reorder");
            self.reorder_trigger_anchor = Some(trigger.id);
            if trigger.clicked() {
                let active = self.config.active_group;
                // Start from what is on screen, not from the file: a wall drag
                // and this list are the same order now.
                let slots = self.config.group_slots_in_display_order(active);
                let order = slots
                    .into_iter()
                    .filter_map(|slot| self.config.cameras.get(slot).map(|camera| camera.id.clone()))
                    .collect();
                self.reorder = Some(order);
                self.reorder_focus = true;
                self.flash(monitor_i18n::tr("toast-reorder"), ToastKind::Info);
            }
        }
    }

    /// The group's own name, and its removal.
    fn group_foot(&mut self, ui: &mut egui::Ui) -> bool {
        let mut dirty = false;

        // Renaming and removing a group are the uncommon half of the selector,
        // so they are down here rather than in the strip: one field and one
        // button, for the group on the wall.
        ui.add_space(theme::space::M);
        let active = self.config.active_index();
        let default_name = dialogs::group_name(&self.config, active);
        let mut remove = false;
        let mut confirmed = None;
        let mut make_default = false;
        ui.horizontal(|ui| {
            ui.label(monitor_i18n::tr("settings-group-name"));
            let field = dialogs::text_field(
                ui,
                &mut self.nav,
                &mut self.config.groups[active].name,
                &monitor_i18n::tr("settings-group-name"),
                false,
                false,
                |text| egui::TextEdit::singleline(text).hint_text(default_name).desired_width(200.0),
            );
            if field.changed() {
                dirty = true;
            }
            if std::mem::take(&mut self.focus_group_name) {
                // Just added: the focus goes to the field, so the name is typed
                // over at once rather than hunted for at the foot of the page.
                field.request_focus();
                field.scroll_to_me(Some(Align::Center));
            }
        });
        // The group's own actions, on a row of their own: the built-in group has
        // nothing to set or to remove.
        if active != 0 {
            ui.horizontal(|ui| {
                let set_default = ui.button(monitor_i18n::tr("settings-group-default-set"));
                self.nav.item(&set_default);
                if set_default.clicked() {
                    make_default = true;
                }
                let button = ui.button(monitor_i18n::tr("settings-group-remove"));
                self.nav.item(&button);
                if button.clicked() {
                    remove = true;
                }
            });
        }
        if make_default {
            // The group takes the built-in slot and stays on the wall, so the
            // view the scheduler holds is still its own; only the names moved.
            self.group_remove = None;
            if self.config.set_default_group(active) {
                dirty = true;
            }
        }
        if remove {
            self.group_remove = Some(active);
        }
        if let Some(index) = self.group_remove.filter(|index| *index == active) {
            // The question is asked where the button was, rather than in a
            // window: the group is about to go with its cameras, and a line of
            // text says so without hiding what is being lost.
            let name = dialogs::group_name(&self.config, index);
            let count = self.config.group_camera_count(index);
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(monitor_i18n::tr_args(
                        "settings-group-remove-confirm",
                        &[("name", name.into()), ("count", count.into())],
                    ))
                    .small()
                    .color(theme::WARN),
                );
                let yes = ui.button(monitor_i18n::tr("settings-group-remove-yes"));
                self.nav.item(&yes);
                let no = ui.button(monitor_i18n::tr("settings-group-remove-no"));
                self.nav.item(&no);
                if yes.clicked() {
                    confirmed = Some(index);
                } else if no.clicked() {
                    self.group_remove = None;
                }
            });
        } else if self.group_remove.is_some() {
            // The page moved to another group while the question stood.
            self.group_remove = None;
        }
        if let Some(index) = confirmed {
            self.group_remove = None;
            // The view the scheduler holds belongs to the group about to go, so
            // it is parked before the list moves under it; the group the wall
            // falls back to then loads its own.
            self.park_group_view();
            if self.config.remove_group(index) {
                self.load_group_view();
                dirty = true;
            }
        }

        dirty
    }

    /// The camera list in its reorder mode.
    ///
    /// One row per camera, with up and down buttons where the ordinary list
    /// keeps its edit and remove buttons, and nothing else: the controls that
    /// change a camera are hidden while the list is being arranged. The order
    /// is the preview held in [`Self::reorder`]; it is written to the
    /// configuration only on Confirm, so the wall is untouched while the viewer
    /// arranges, and Back drops the whole thing.
    pub(super) fn cameras_reorder(&mut self, ui: &mut egui::Ui, order: &[String]) {
        let last = order.len().saturating_sub(1);
        let mut moved: Option<(usize, i32, Id)> = None;
        let mut anchor = None;
        // The list is the active group's, so its labels come from that group:
        // the identifier alone would find the entry in whichever group comes
        // first in the file.
        let active = self.config.active_group;
        for (slot, id) in order.iter().enumerate() {
            let label = self
                .config
                .find_camera_in_group(id, active)
                .map(|camera| camera.short_label(24))
                .unwrap_or_default();
            let first = slot == 0;
            let bottom = slot == last;
            ui.horizontal(|ui| {
                ui.label(RichText::new(label).strong());
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    // Drawn right to left so the pair reads up, down; registered
                    // up first, so the walk reaches it first.
                    //
                    // The identifiers are the camera's, not the row's place.
                    // egui's own are seeded from the sibling position and change
                    // when the row moves, which would drop the focus on the row
                    // the viewer was working on and hand it to the list anchor
                    // at the top. Under a fixed id the focus follows the camera
                    // through the list. See `icons::button_at`.
                    let down = icons::button_at(
                        ui,
                        Id::new(id).with("down"),
                        Icon::Down,
                        false,
                        bottom,
                        &monitor_i18n::tr("cameras-move-down"),
                        ROW_ICON,
                    );
                    let up = icons::button_at(
                        ui,
                        Id::new(id).with("up"),
                        Icon::Up,
                        false,
                        first,
                        &monitor_i18n::tr("cameras-move-up"),
                        ROW_ICON,
                    );
                    // Only the arrows with somewhere to go join the walk: a
                    // muted one is inert - see `icons::button_at` - and must not
                    // be reachable either, or the viewer would land on a button
                    // that does nothing. They are still drawn, so the row keeps
                    // its shape.
                    //
                    // egui gives focus from the keyboard, not from the pointer:
                    // a press hands the focus of whatever held it back to
                    // nothing, and the panel anchor would then take it to the
                    // first row while the pointer is still down on this button.
                    // The press takes the focus here instead, as the tab strip
                    // does after a click.
                    if !first {
                        self.nav.item(&up);
                        self.name(&up, "cameras-move-camera-up");
                        if up.is_pointer_button_down_on() {
                            up.request_focus();
                        }
                    }
                    if !bottom {
                        self.nav.item(&down);
                        self.name(&down, "cameras-move-camera-down");
                        if down.is_pointer_button_down_on() {
                            down.request_focus();
                        }
                    }
                    if first {
                        // The mode opens on the down arrow of the first row: the
                        // up arrow beside it is muted - the first camera has
                        // nowhere to go up - and a mode that opens on a dead
                        // button reads as a mode that does not work.
                        anchor = Some(down.id);
                    }
                    if up.clicked() && !first {
                        moved = Some((slot, -1, up.id));
                    }
                    if down.clicked() && !bottom {
                        moved = Some((slot, 1, down.id));
                    }
                });
            });
            ui.add_space(theme::space::XS);
        }
        self.reorder_anchor = anchor;
        let Some((slot, delta, pressed)) = moved else {
            return;
        };
        let to = (slot as i32 + delta).clamp(0, last as i32) as usize;
        let Some(order) = self.reorder.as_mut() else {
            return;
        };
        order.swap(slot, to);
        let camera = order[to].clone();
        // The button that was just pressed may have run out of room: the down
        // arrow at the foot of the list, the up arrow at the top are drawn
        // muted and do nothing. The focus goes to the arrow that still has
        // somewhere to go, so a run of presses keeps moving the camera instead
        // of landing on a dead button. Anywhere else it stays where it was.
        let follow = if to == last && delta > 0 {
            Id::new(&camera).with("up")
        } else if to == 0 && delta < 0 {
            Id::new(&camera).with("down")
        } else {
            pressed
        };
        // The focus went with the camera - to the other arrow when the pressed
        // one is spent - and the row it is on has to be brought into view. The
        // reveal is armed here and made next frame, as the button is drawn
        // again. See `reveal_next`.
        self.reveal_next.insert(None, follow);
        ui.ctx().memory_mut(|memory| memory.request_focus(follow));
    }

    /// Writes the arranged order back and leaves the mode. `true` when the
    /// order actually changed, so that the wall is only retargeted then.
    pub(super) fn apply_reorder(&mut self) -> bool {
        let Some(order) = self.reorder.take() else {
            return false;
        };
        self.reorder_focus = false;
        let restore_focus = self.reorder_trigger_anchor;
        self.set_restore_focus(restore_focus, SurfaceKind::Wall);
        if !self.config.set_group_order(&order) {
            return false;
        }
        // The list wrote the one order the wall reads. The planner still holds
        // the old permutation, so it has to be rebuilt from the new ids.
        self.scheduler.restore_order(self.config.active_order());
        self.needs_sync = true;
        self.mark_dirty();
        true
    }

    /// Leaves the reorder mode without writing anything. The configuration was
    /// never touched, so the list simply goes back to what it was.
    pub(super) fn cancel_reorder(&mut self) {
        if self.reorder.take().is_none() {
            return;
        }
        self.reorder_focus = false;
        let restore_focus = self.reorder_trigger_anchor;
        self.set_restore_focus(restore_focus, SurfaceKind::Wall);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn camera_list_layout_uses_named_palette_and_widths() {
        let source = include_str!("cameras.rs");
        let raw_alt = format!("Color32::from_rgb({}, {}, {})", 26, 30, 38);
        assert!(!source.contains(&raw_alt), "the striped row colour belongs to the theme");
        let name_reserve = format!("ui.available_width() - {}", "NAME_RESERVE");
        let address_reserve = format!("ui.available_width() - {}", "ADDRESS_RESERVE");
        assert!(source.contains(&name_reserve), "the name reserve is named");
        assert!(source.contains(&address_reserve), "the address reserve is named");
        let tooltip = format!("show_tooltip_when_elided({})", true);
        assert!(source.contains(&tooltip), "a long camera name reveals itself on hover");
        let address_size = format!("size({})", "ADDRESS_FONT_SIZE");
        assert!(source.contains(&address_size), "the address uses the smaller font");
    }
}
