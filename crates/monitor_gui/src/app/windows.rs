//! The four windows the application opens over the wall: the camera form, two
//! confirmations and the passphrase prompt.

use super::*;

impl XgViewApp {
    /// The window one camera of the settings panel is edited in.
    ///
    /// It lays out the same form as the "Manual entry" tab - see
    /// [`dialogs::camera_fields`] - and writes back under the identifier of the
    /// entry it is editing, so a changed url repoints the camera instead of
    /// adding a second one. Returns `true` when the configuration changed.
    pub(super) fn camera_edit_window(&mut self, ctx: &egui::Context) -> bool {
        self.modal_frame(
            ctx,
            "xgview-edit-camera",
            480.0,
            |app| &mut app.camera_edit,
            |app, ui, edit| {
                // The form edits the camera where it lives, so the heading names
                // the group it is in - when there is more than one to tell apart.
                let group = app
                    .config
                    .cameras
                    .get(edit.slot)
                    .map(|camera| usize::from(camera.group))
                    .unwrap_or(0);
                let title = dialogs::group_heading(
                    &app.config,
                    group,
                    "camera-edit-title",
                    "camera-edit-title-group",
                );
                // The form reads the entry to decide what it draws - greyed
                // addresses for an imported camera, and no "infer sub" offer on a
                // restream. It is read afresh each frame, so pressing Detach
                // unlocks it on the spot.
                let camera = app.config.cameras.get(edit.slot);

                dialogs::title_bar(ui, &title, false, "");
                app.nav.open("edit-body");
                let fields =
                    dialogs::camera_fields(ui, &mut app.nav, "edit-camera", &mut edit.draft, camera);
                // The dialog opens on the first control of the form.
                app.camera_edit.anchor = fields.first;
                ui.add_space(theme::space::M);
                let mut save = false;
                let mut cancel = false;
                ui.horizontal(|ui| {
                    let save_label = monitor_i18n::tr("save");
                    let cancel_label = monitor_i18n::tr("cancel");
                    ui.add_space(Self::center_offset(ui, &[&save_label, &cancel_label]));
                    if app.nav.tracked(ui.button(save_label)).clicked() {
                        save = true;
                    }
                    if app.nav.tracked(ui.button(cancel_label)).clicked() {
                        cancel = true;
                    }
                });
                app.nav.close();

                if fields.test {
                    match edit.draft.build() {
                        Ok(source) => app.spawn_test_tone(source),
                        Err(error) => app.flash(error, ToastKind::Error),
                    }
                }

                if fields.detach {
                    // The camera leaves the import's hands: its MSE address and
                    // login go with the mark, so its addresses can be edited by
                    // hand without one falling out of step. The window stays
                    // open, now unlocked.
                    if let Some(camera) = app.config.cameras.get_mut(edit.slot) {
                        camera.detach();
                    }
                    app.needs_sync = true;
                    return Answer::STAY_CHANGED;
                }

                if save {
                    match edit.draft.build() {
                        Ok(source) => {
                            // Only what the form shows is written back. The entry
                            // keeps its identifier, its origin, its transport and
                            // everything else the form has no field for - the
                            // display aspect among them - so an edit to a name or
                            // a url cannot reset them.
                            match app.config.cameras.get_mut(edit.slot) {
                                Some(camera) => camera.apply_edit(&source),
                                None => {
                                    app.config.upsert_camera(source);
                                }
                            }
                            app.needs_sync = true;
                            // The focus goes back to the button the window was
                            // opened from, not to the first control of the panel -
                            // and only when that button was reached with the
                            // keyboard or a remote. See `Modal::from`.
                            return Answer::CLOSE_CHANGED;
                        }
                        Err(error) => app.flash(error, ToastKind::Error),
                    }
                }

                if cancel {
                    Answer::CLOSE
                } else {
                    Answer::STAY
                }
            },
        )
        .changed
    }

    /// The window the settings panel asks about removing a camera in.
    ///
    /// A window rather than a question drawn into the row: a row that turns into
    /// its own question can be walked past and left that way, while a window has
    /// one way out. Returns `true` when the camera was removed.
    pub(super) fn remove_confirm_window(&mut self, ctx: &egui::Context) -> bool {
        let answer = self.modal_frame(
            ctx,
            "xgview-remove-camera",
            380.0,
            |app| &mut app.remove_confirm,
            |app, ui, confirm| {
                // The heading names the group the camera is leaving when there is
                // more than one to tell apart, as the edit window's names the
                // group it is in: two groups can hold a camera of the same name.
                let group = app
                    .config
                    .cameras
                    .get(confirm.slot)
                    .map(|camera| usize::from(camera.group))
                    .unwrap_or(0);
                let title = dialogs::remove_title(&app.config, group, &confirm.name);

                // The question is its own column of the navigation layer, as the
                // edit window is: without it the two answers are not registered
                // at all, and the arrows are left to egui's geometric walk -
                // which the panel behind then takes away from them.
                app.nav.open("confirm-body");
                dialogs::title_bar(ui, &title, false, "");
                ui.label(
                    RichText::new(monitor_i18n::tr("remove-hint"))
                        .small()
                        .color(theme::TEXT_DIM),
                );
                ui.add_space(theme::space::M);
                let mut remove = false;
                let mut cancel = false;
                ui.horizontal(|ui| {
                    let keep_label = monitor_i18n::tr("action-keep");
                    let remove_label = monitor_i18n::tr("action-remove");
                    ui.add_space(Self::center_offset(ui, &[&keep_label, &remove_label]));
                    let keep_button = app.nav.tracked(ui.button(keep_label));
                    // The dialog opens on the answer that changes nothing.
                    app.remove_confirm.anchor = Some(keep_button.id);
                    if keep_button.clicked() {
                        cancel = true;
                    }
                    if app
                        .nav
                        .tracked(ui.button(RichText::new(remove_label).color(theme::ERROR)))
                        .clicked()
                    {
                        remove = true;
                    }
                });
                app.nav.close();

                if remove && confirm.slot < app.config.cameras.len() {
                    app.config.cameras.remove(confirm.slot);
                    // The row is gone, so there is no button to hand the focus
                    // back to; the panel anchor picks it up.
                    app.needs_sync = true;
                    return Answer::CLOSE_LEAVING_THE_FOCUS;
                }
                if cancel {
                    Answer::CLOSE
                } else {
                    Answer::STAY
                }
            },
        );
        answer.changed
    }

    /// The reboot confirmation window.
    ///
    /// A modal, like the remove window: centred, and nothing behind it
    /// answers. Its own buttons (or Back) are the only way out, and the dialog
    /// opens on the answer that changes nothing.
    pub(super) fn system_confirm_window(&mut self, ctx: &egui::Context) {
        // The one window whose work is not done when it closes: a reboot ends
        // the process, so it is asked for after the window is gone and the
        // focus has been settled.
        let mut reboot_now = false;
        self.modal_frame(
            ctx,
            "xgview-system-confirm",
            380.0,
            |app| &mut app.system_confirm,
            |app, ui, ()| {
                let mut confirm = false;
                let mut cancel = false;

                app.nav.open("confirm-body");
                dialogs::title_bar(ui, &monitor_i18n::tr("reboot-confirm-title"), false, "");
                ui.label(
                    RichText::new(monitor_i18n::tr("reboot-confirm-hint"))
                        .small()
                        .color(theme::TEXT_DIM),
                );
                ui.add_space(theme::space::M);
                ui.horizontal(|ui| {
                    let cancel_label = monitor_i18n::tr("action-cancel");
                    let reboot_label = monitor_i18n::tr("action-reboot");
                    ui.add_space(Self::center_offset(ui, &[&cancel_label, &reboot_label]));
                    let cancel_button = app.nav.tracked(ui.button(cancel_label));
                    // The dialog opens on the answer that changes nothing.
                    app.system_confirm.anchor = Some(cancel_button.id);
                    if cancel_button.clicked() {
                        cancel = true;
                    }
                    if app
                        .nav
                        .tracked(ui.button(RichText::new(reboot_label).color(theme::ERROR)))
                        .clicked()
                    {
                        confirm = true;
                    }
                });
                app.nav.close();

                if confirm {
                    reboot_now = true;
                    // The focus is not given back yet: the machine is about to
                    // restart, and the answer below may still need it.
                    return Answer::CLOSE_LEAVING_THE_FOCUS;
                }
                if cancel {
                    Answer::CLOSE
                } else {
                    Answer::STAY
                }
            },
        );

        if reboot_now {
            // Save first: a reboot ends the process, and the debounced save
            // would otherwise never happen.
            self.save_now();
            match reboot::reboot() {
                Ok(()) => self.quit(ctx),
                Err(err) => {
                    self.flash(
                        monitor_i18n::tr_args(
                            "toast-reboot-failed",
                            &[("error", err.to_string().into())],
                        ),
                        ToastKind::Error,
                    );
                    // The machine was not restarted, so the viewer is still
                    // here - give the button its focus back.
                    let restore_focus = self.system_confirm.from.take();
                    self.set_restore_focus(restore_focus, SurfaceKind::Wall);
                }
            }
        }
    }

    /// The passphrase prompt: what seals a configuration for the trip, and what
    /// opens one that was sealed. Returns `true` when the configuration changed.
    ///
    /// Sealing asks twice, so a mistyped passphrase cannot put the configuration
    /// out of reach before it has even left. Opening asks once and, when the
    /// passphrase does not take, leaves the prompt up with that said - the
    /// document is kept here, so a second try costs nothing but the typing.
    pub(super) fn passphrase_window(&mut self, ctx: &egui::Context) -> bool {
        self.modal_frame(
            ctx,
            "xgview-passphrase",
            440.0,
            |app| &mut app.passphrase,
            |app, ui, prompt| {
                let mut confirm = false;
                let mut leave = false;

                app.nav.open("passphrase-body");
                dialogs::title_bar(ui, &prompt.title(), false, "");
                ui.label(RichText::new(prompt.hint()).small().color(theme::TEXT_DIM));
                ui.add_space(theme::space::S);

                // Read off once: the field is drawn with the entry hidden unless
                // the viewer asked to see it.
                let reveal = prompt.reveal;
                ui.label(monitor_i18n::tr("prompt-passphrase"));
                let first = dialogs::text_field(
                    ui,
                    &mut app.nav,
                    &mut prompt.first,
                    &monitor_i18n::tr("prompt-passphrase"),
                    !reveal,
                    false,
                    |s| egui::TextEdit::singleline(s).password(!reveal).desired_width(f32::INFINITY),
                );
                // The prompt opens on this field.
                app.passphrase.anchor = Some(first.id);

                if prompt.job == SealJob::Export {
                    ui.add_space(theme::space::XS);
                    ui.label(monitor_i18n::tr("prompt-passphrase-again"));
                    dialogs::text_field(
                        ui,
                        &mut app.nav,
                        &mut prompt.again,
                        &monitor_i18n::tr("prompt-passphrase-again"),
                        !reveal,
                        false,
                        |s| {
                            egui::TextEdit::singleline(s)
                                .password(!reveal)
                                .desired_width(f32::INFINITY)
                        },
                    );
                }

                ui.add_space(theme::space::XS);
                app.nav
                    .tracked(ui.checkbox(&mut prompt.reveal, monitor_i18n::tr("prompt-reveal")));

                if let Some(error) = &prompt.error {
                    ui.add_space(theme::space::XS);
                    ui.label(RichText::new(error).color(theme::ERROR));
                }

                ui.add_space(theme::space::M);
                if prompt.working {
                    // The passphrase is being stretched away from this thread:
                    // the window stays up and says so, and its two buttons are
                    // gone, because there is nothing to press until the answer
                    // is in.
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.add_space(theme::space::S);
                        ui.label(monitor_i18n::tr("prompt-open-working"));
                    });
                } else {
                    let action = prompt.action();
                    let cancel_label = monitor_i18n::tr("cancel");
                    ui.horizontal(|ui| {
                        ui.add_space(Self::center_offset(ui, &[&action, &cancel_label]));
                        if app.nav.tracked(ui.button(action)).clicked() {
                            confirm = true;
                        }
                        if app.nav.tracked(ui.button(cancel_label)).clicked() {
                            leave = true;
                        }
                    });
                }
                app.nav.close();

                if confirm {
                    match prompt.job {
                        SealJob::Export => {
                            if prompt.first.is_empty() {
                                prompt.error = Some(monitor_i18n::tr("prompt-passphrase-empty"));
                            } else if prompt.first != prompt.again {
                                prompt.error = Some(monitor_i18n::tr("prompt-passphrase-mismatch"));
                            } else {
                                // Asked for here, and drawn from the next frame
                                // on by `poll_file_dialog`.
                                app.ask_for_file(FileJob::Export(Some(prompt.first.clone())));
                                leave = true;
                            }
                        }
                        SealJob::Import => {
                            // Handed to a thread of its own, because stretching
                            // the passphrase is the better part of a second of
                            // arithmetic: what comes of it is taken by
                            // `poll_sealing`, and the prompt waits for it with
                            // its buttons gone.
                            let data = prompt.sealed.clone().unwrap_or_default();
                            // The file the sealed document was read from: an
                            // import prompt always knows it, and the toast that
                            // follows names it.
                            let origin = prompt.origin.clone().unwrap_or_default();
                            app.spawn_open(data, prompt.first.clone(), origin);
                            prompt.working = true;
                        }
                    }
                }

                // Nothing here changes the configuration any more: what an
                // opened file becomes is settled by `poll_sealing`, on the frame
                // the answer arrives.
                if leave {
                    Answer::CLOSE
                } else {
                    Answer::STAY
                }
            },
        )
        .changed
    }

    /// Checks what has been typed against the stored PIN.
    ///
    /// Both the keypad's confirm key and the keyboard's Enter come here, so a
    /// wrong guess has the same result whichever way it was entered. Returns
    /// whether the prompt should close: a good PIN authorizes the run and hands
    /// the original intent to the frame's replay; a wrong one stays up with an
    /// error, and a cooldown refuses even a correct guess until it ends.
    pub(super) fn try_verify_pin(&mut self, entered: &str) -> bool {
        if self.access.cooling_down(Instant::now()) {
            return false;
        }
        let record = self.config.access.pin.clone();
        let ok = record.as_ref().is_some_and(|r| monitor_core::access::verify_pin(entered, r));
        if ok {
            // Take the intent before authorizing: `authorize` clears `pending`
            // as part of a successful run, so taking it afterwards yielded
            // None on every verification. The replay at the end of the frame
            // then had nothing to carry out - the change-PIN prompt closed
            // without opening its setup window, and every other gated action
            // silently lost its follow-up.
            self.access_granted = self.access.pending.take();
            self.access.authorize(Instant::now());
            return true;
        }
        self.access.failed(Instant::now());
        false
    }

    /// How many digits a complete PIN has. The record remembers the length
    /// it was set with; one written before that field existed falls back to
    /// the minimum, so an old configuration still opens.
    pub(super) fn pin_ready(&self) -> usize {
        self.config.access.pin.as_ref()
            .map(|record| {
                if record.len == 0 { monitor_core::access::PIN_MIN_LEN } else { record.len }
            })
            .unwrap_or(monitor_core::access::PIN_MIN_LEN)
    }

    /// Checks a sequence as soon as it is as long as the stored PIN. Returns
    /// whether it passed. `try_verify_pin` owns the failure count - counting
    /// again here charged a wrong guess twice and locked the viewer out after
    /// three tries instead of five. The caller, which holds the live prompt,
    /// writes the message and clears the digits on a miss.
    pub(super) fn auto_check_pin(&mut self, entered: &str) -> bool {
        if entered.len() < self.pin_ready() {
            return false;
        }
        self.try_verify_pin(entered)
    }

    /// The line a rejected guess earns. Kept separate from the verification
    /// so both the keypad buttons and the keyboard can write it to the copy
    /// of the prompt they hold: while a modal is being drawn its payload has
    /// been taken out of the modal, and any error written there is lost.
    pub(super) fn pin_failure(&self) -> String {
        if self.access.cooling_down(Instant::now()) {
            monitor_i18n::tr("pin-cooldown")
        } else {
            monitor_i18n::tr("pin-wrong")
        }
    }

    /// The PIN prompt. Twelve keys in four rows of three: digits 1-9, then
    /// clear / 0 / backspace on the last row; the PIN checks itself once it is
    /// as long as the stored record. The ring starts on an invisible target
    /// over the read-out, so no key is lit until an arrow is pressed, then Up
    /// and Down walk the same seat in each row. A keyboard types digits,
    /// Backspace, Enter and Escape through `handle_keys_on`. The dots say how
    /// many digits are in, never how long the PIN is.
    pub(super) fn access_pin_window(&mut self, ctx: &egui::Context) {
        let mut verify = false;
        let mut cancelled = false;
        // Sized for the tightest screen this runs on: a 720x1520 phone laid
        // sideways gives egui about 360 points of height. Four 44-point keys
        // plus three 8-point gaps leave room for the title, the intent line,
        // the read-out and an error row without pushing Confirm off the edge.
        // The side and bottom margins are kept tight so the keys can be tall.
        // One static geometry everywhere: a taller window just gets more air.
        let gap = 8.0_f32;
        let key_h = 44.0_f32;
        let key_w = 70.0_f32;
        let pad_w = key_w * 3.0 + gap * 2.0;
        let font_size = 18.0_f32;
        let dot_h = 32.0_f32;
        let width = pad_w + 20.0;
        self.modal_frame(
            ctx,
            "xgview-access-pin",
            width,
            |app| &mut app.access_pin,
            |app, ui, prompt| {
                // Behind the start-up lock there is nothing to go back to, so
                // the cross is not drawn at all: the only ways out are a right
                // PIN or two Back/Esc presses, and offering a third that does
                // nothing would only invite a press that seems ignored.
                // The key glyph names the dialog itself, so it belongs on
                // the title, not on the reason line below it.
                let title = format!("\u{1f511} {}", monitor_i18n::tr("pin-verify-title"));
                let bar = dialogs::title_bar(
                    ui,
                    &title,
                    !app.startup_locked,
                    &monitor_i18n::tr("dialog-close"),
                );
                // The X is a pointer/touch target only, not a ring member:
                // the way out on the remote is Escape/Back, and the layout
                // editor leaves its close button out of the ring too.
                if bar.close.is_some_and(|button| button.clicked()) {
                    cancelled = true;
                }
                // The reason line sits in the same centred column as the
                // read-out. A left-aligned line at one width and a centred
                // dot row at another read as two separate blocks; here they
                // share one block and one breath.
                let pad = ((ui.available_width() - pad_w) / 2.0).max(0.0);
                if let Some(intent) = app.access.pending.as_ref() {
                    ui.horizontal(|ui| {
                        ui.add_space(pad);
                        ui.allocate_ui_with_layout(
                            egui::vec2(pad_w, ui.text_style_height(&egui::TextStyle::Small)),
                            egui::Layout::centered_and_justified(egui::Direction::TopDown),
                            |ui| {
                                ui.label(
                                    RichText::new(intent_label(intent))
                                        .small()
                                        .color(theme::TEXT_DIM),
                                );
                            },
                        );
                    });
                }
                // The same 6pt the dot row keeps under it before the keys.
                ui.add_space(6.0);

                // One fixed geometry, centred as a block. `columns` spread
                // the keys to the edges of a wide dialog, which left the
                // outer columns stranded; here every key is the same size
                // and the gap between them is the same on every row.
                let key = egui::vec2(key_w, key_h);
                let c_num = egui::Color32::from_rgb(44, 48, 58);
                let c_func = egui::Color32::from_rgb(34, 37, 46);
                let c_text = egui::Color32::from_rgb(235, 238, 245);
                let max_len = 32usize;

                // The read-out is painted rather than laid out as a label:
                // it stays centred whatever the language pack says, and the
                // dots never shift the keys below it.
                let hint = monitor_i18n::tr("pin-at-least");
                ui.horizontal(|ui| {
                    ui.add_space(pad);
                    ui.vertical(|ui| {
                        let (rect, _) = ui.allocate_exact_size(
                            egui::vec2(pad_w, dot_h), egui::Sense::hover());
                        // The ring rests on an invisible target over the
                        // read-out, so no key is lit on opening: the same
                        // trick the layout editor's hint uses. The first
                        // arrow steps down onto the pad; hand-off puts the
                        // focus here, not on the "1" key.
                        let entry_focus = ui.interact(
                            rect,
                            ui.id().with("pin-pad-entry-focus"),
                            egui::Sense::focusable_noninteractive(),
                        );
                        app.nav.open("pin-pad-entry");
                        app.nav.item(&entry_focus);
                        app.nav.close();
                        app.access_pin.anchor = Some(entry_focus.id);
                        let painter = ui.painter_at(rect);
                        // The error is painted into this always-present slot,
                        // never laid out as its own label. A label that came
                        // and went ahead of the keypad changed the widget
                        // tree, shifted every key's generated id, and egui
                        // dropped the focused key on the frame the error
                        // appeared or cleared - the "focus refreshes" the
                        // viewer saw after a wrong PIN and on the next digit.
                        if let Some(error) = &prompt.error {
                            painter.text(
                                rect.center(), egui::Align2::CENTER_CENTER, error,
                                egui::FontId::proportional((font_size * 0.66).clamp(10.0, 13.0)),
                                theme::ERROR,
                            );
                        } else if prompt.entered.is_empty() {
                            painter.text(
                                rect.center(), egui::Align2::CENTER_CENTER, &hint,
                                egui::FontId::proportional((font_size * 0.72).clamp(11.0, 14.0)),
                                egui::Color32::from_gray(110),
                            );
                        } else {
                            // A fixed step, not `pad_w / max_len`: with a
                            // 32-digit ceiling that divided to under 8px,
                            // less than the dot's own width, so the dots ran
                            // together. The row is centred on what is there.
                            // A fifth tighter than before, so a run of dots
                            // reads as one group without touching.
                            let n = prompt.entered.len().min(max_len);
                            let step = ((key_w * 0.55).clamp(18.0, 30.0) * 0.8).clamp(16.0, 24.0);
                            let radius = (key_h * 0.17).clamp(4.5, 7.0);
                            let start = rect.center().x - step * (n as f32 - 1.0) / 2.0;
                            for i in 0..n {
                                painter.circle_filled(
                                    egui::pos2(start + step * i as f32, rect.center().y),
                                    radius, c_text,
                                );
                            }
                        }
                    });
                });
                ui.add_space(6.0);

                let rows: [[&str; 3]; 4] = [
                    ["1", "2", "3"],
                    ["4", "5", "6"],
                    ["7", "8", "9"],
                    ["C", "0", "←"],
                ];
                ui.horizontal(|ui| {
                    ui.add_space(pad);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(gap, gap);
                        // A focused key grows outside its frame and cancels
                        // that growth in layout. With a fixed key size the
                        // cancellation is ours, or the first key jumps out.
                        ui.visuals_mut().widgets.hovered.expansion = 0.0;
                        ui.visuals_mut().widgets.active.expansion = 0.0;
                        for (row_index, row) in rows.iter().enumerate() {
                            app.nav.open(access_row_scope(row_index));
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing = egui::vec2(gap, gap);
                                for label in row.iter() {
                                    let base = if *label == "C" || *label == "←" {
                                        c_func
                                    } else {
                                        c_num
                                    };
                                    // Tint the three states rather than pin a
                                    // single fill: an incoming hover, a touch
                                    // and a remote's focus each lighten the
                                    // key, the way the bar buttons do.
                                    let widgets = &mut ui.visuals_mut().widgets;
                                    widgets.inactive.weak_bg_fill = base;
                                    widgets.hovered.weak_bg_fill = base.gamma_multiply(1.35);
                                    widgets.active.weak_bg_fill = base.gamma_multiply(1.8);
                                    widgets.inactive.bg_stroke = egui::Stroke::NONE;
                                    widgets.hovered.bg_stroke = egui::Stroke::NONE;
                                    widgets.active.bg_stroke = egui::Stroke::NONE;
                                    let button = app.nav.tracked(ui.add_sized(
                                        key, pin_key(label, c_text, font_size),
                                    ));
                                    if button.clicked() {
                                        match *label {
                                            "C" => { prompt.entered.clear(); prompt.error = None; }
                                            "←" => { prompt.entered.pop(); prompt.error = None; }
                                            digit => {
                                                if prompt.entered.len() < max_len {
                                                    prompt.entered.push_str(digit);
                                                }
                                                prompt.error = None;
                                                // The last digit is the submit:
                                                // the sequence checks itself
                                                // once it is as long as the PIN.
                                                if app.auto_check_pin(&prompt.entered) {
                                                    verify = true;
                                                } else if prompt.entered.len() >= app.pin_ready() {
                                                    prompt.error = Some(app.pin_failure());
                                                    prompt.entered.clear();
                                                }
                                            }
                                        }
                                    }
                                }
                            });
                            app.nav.close();
                        }
                    });
                });
                // The last row was flush with the modal's frame at M; 6pt
                // is enough, and the height goes into the keys above.
                ui.add_space(6.0);

                if cancelled {
                    return Answer::CLOSE;
                }
                if verify {
                    // The last digit already passed `try_verify_pin` in the
                    // key's callback; checking again would fail on the
                    // cleared field and leave a good PIN stuck here.
                    // The keypad's own buttons send the ring into the replay
                    // just as the number keys do: the action takes it over
                    // when it opens a panel, and gives it back otherwise.
                    let from = app.access_pin.from;
                    app.replay_focus = Some((from, app.access_pin.owner()));
                    return Answer::CLOSE_LEAVING_THE_FOCUS;
                }
                Answer::STAY
            },
        );
    }

    /// Writes the PIN just entered in the setup window.
    ///
    /// Returns whether the window should close: a well-formed pair of copies
    /// is stored as a fresh salted hash and the session is authorized, since
    /// the viewer has just proved they know the new PIN. A bad pair stays up
    /// with an error and nothing is written.
    pub(super) fn commit_pin_setup(&mut self, setup: &mut PinSetup) -> bool {
        // `modal_lifecycle` takes the payload out of the modal before it draws
        // the body, so the modal itself has nothing to read at this point.
        // The body hands us the live copy instead: validating the modal's
        // (empty) slot was why Confirm never answered and no error appeared.
        let first = setup.first.clone();
        let second = setup.second.clone();
        match monitor_core::access::valid_pin(&first) {
            Ok(()) => {}
            Err(monitor_core::access::PinError::TooShort) => {
                setup.error = Some(monitor_i18n::tr("pin-set-error-short"));
                return false;
            }
            Err(monitor_core::access::PinError::NotDigits) => {
                setup.error = Some(monitor_i18n::tr("pin-set-error-digits"));
                return false;
            }
            Err(_) => return false,
        }
        if first != second {
            setup.error = Some(monitor_i18n::tr("pin-set-error-mismatch"));
            return false;
        }
        let Ok(record) = monitor_core::access::set_pin(&first) else {
            return false;
        };
        setup.error = None;
        self.config.access.pin = Some(record);
        self.access.authorize(Instant::now());
        self.mark_dirty();
        true
    }

    /// The window that writes a new PIN. Changing one is only reached after a
    /// verification, so `kind` records whether a current PIN was needed.
    pub(super) fn pin_setup_window(&mut self, ctx: &egui::Context) -> Answer {
        self.modal_frame(
            ctx,
            "xgview-pin-setup",
            320.0,
            |app| &mut app.pin_setup,
            |app, ui, setup| {
                let mut confirm = false;
                let mut leave = false;
                app.nav.open("pin-set-body");
                dialogs::title_bar(ui, &monitor_i18n::tr("pin-set-title"), false, "");
                ui.label(RichText::new(monitor_i18n::tr("pin-set-hint")).small().color(theme::TEXT_DIM));
                ui.add_space(theme::space::XS);

                // The input filter in `handle_keys_on` keeps letters out of
                // the fields; this catches anything an IME inserts by a path
                // that does not go through `Event::Text` as well.
                setup.first.retain(|c| c.is_ascii_digit());
                setup.second.retain(|c| c.is_ascii_digit());
                // An error describes the pair that was tried. Once either
                // box changes it is stale, so drop it instead of leaving a
                // wrong-PIN warning over a PIN that may now be right.
                let typed = (setup.first.clone(), setup.second.clone());
                let first = dialogs::text_field(
                    ui,
                    &mut app.nav,
                    &mut setup.first,
                    &monitor_i18n::tr("pin-set-new"),
                    true,
                    false,
                    |s| egui::TextEdit::singleline(s).password(true).desired_width(f32::INFINITY),
                );
                app.pin_setup.anchor = Some(first.id);
                ui.add_space(theme::space::XS);
                dialogs::text_field(
                    ui,
                    &mut app.nav,
                    &mut setup.second,
                    &monitor_i18n::tr("pin-set-again"),
                    true,
                    false,
                    |s| egui::TextEdit::singleline(s).password(true).desired_width(f32::INFINITY),
                );
                if (setup.first.as_str(), setup.second.as_str())
                    != (typed.0.as_str(), typed.1.as_str())
                {
                    setup.error = None;
                }
                if let Some(error) = &setup.error {
                    ui.add_space(theme::space::XS);
                    ui.label(RichText::new(error).color(theme::ERROR));
                }
                ui.add_space(theme::space::M);
                ui.horizontal(|ui| {
                    let cancel_label = monitor_i18n::tr("action-cancel");
                    let ok_label = monitor_i18n::tr("action-confirm");
                    ui.add_space(Self::center_offset(ui, &[&cancel_label, &ok_label]));
                    if app.nav.tracked(ui.button(cancel_label)).clicked() {
                        leave = true;
                    }
                    if app.nav.tracked(ui.button(ok_label)).clicked() {
                        confirm = true;
                    }
                });
                app.nav.close();
                if confirm && app.commit_pin_setup(setup) {
                    return Answer::CLOSE_CHANGED;
                }
                if leave {
                    Answer::CLOSE
                } else {
                    Answer::STAY
                }
            },
        )
    }
}

/// One key of the PIN pad: its own colours and a soft frame, shared by the
/// digits and the two function keys so the whole grid reads as one control.
fn pin_key(label: &str, fg: egui::Color32, font_size: f32) -> egui::Button<'static> {
    // No fixed fill or stroke: the caller tints the widget's three visual
    // states, so a hover, a press and the focus ring show the way every other
    // button in the program does. Painting one colour over all of them made
    // the pad look dead under a finger or a remote.
    egui::Button::new(egui::RichText::new(label.to_owned()).size(font_size).color(fg))
        .corner_radius((font_size * 0.5).clamp(6.0, 12.0))
}

fn access_row_scope(row: usize) -> &'static str {
    match row {
        0 => "pin-pad-row-0",
        1 => "pin-pad-row-1",
        2 => "pin-pad-row-2",
        _ => "pin-pad-row-3",
    }
}

fn intent_label(intent: &PendingIntent) -> String {
    let key = match intent {
        PendingIntent::Settings(_) => "pin-why-settings",
        PendingIntent::Devices => "pin-why-devices",
        PendingIntent::LayoutPicker(_) | PendingIntent::SetLayout(..) => "pin-why-layout",
        PendingIntent::ZoomChannel(..) | PendingIntent::ZoomHere(_) => "pin-why-zoom",
        PendingIntent::TileBar(..) => "pin-why-recording",
        PendingIntent::ContextMenu => "pin-why-camera-menu",
        PendingIntent::Unlock => "pin-why-unlock",
        PendingIntent::StartupUnlock => "pin-why-startup",
        PendingIntent::Swap => "pin-why-swap",
        PendingIntent::DisableAccess => "pin-why-disable",
        PendingIntent::ChangePin => "pin-why-change",
    };
    monitor_i18n::tr(key)
}
