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
    pub(super) fn try_verify_pin(&mut self) -> bool {
        if self.access.cooling_down(Instant::now()) {
            return false;
        }
        let entered = self.access_pin.payload.as_ref()
            .map(|p| p.entered.clone()).unwrap_or_default();
        let record = self.config.access.pin.clone();
        let ok = record.as_ref().is_some_and(|r| monitor_core::access::verify_pin(&entered, r));
        if ok {
            self.access.authorize(Instant::now());
            self.access_granted = self.access.pending.take();
            return true;
        }
        self.access.failed(Instant::now());
        if let Some(prompt) = self.access_pin.payload.as_mut() {
            prompt.entered.clear();
            prompt.error = Some(if self.access.cooling_down(Instant::now()) {
                monitor_i18n::tr("pin-cooldown")
            } else {
                monitor_i18n::tr("pin-wrong")
            });
        }
        false
    }

    /// The PIN prompt. Twelve keys in three rows of four: digits 1-9, a delete
    /// key, 0, then confirm on the last row. A remote walks them with the arrow
    /// keys; a keyboard types digits, Backspace, Enter and Escape through
    /// `handle_keys_on`. The dots say how many digits are in, never how long
    /// the PIN is.
    pub(super) fn access_pin_window(&mut self, ctx: &egui::Context) {
        let mut verify = false;
        let mut cancelled = false;
        self.modal_frame(
            ctx,
            "xgview-access-pin",
            320.0,
            |app| &mut app.access_pin,
            |app, ui, prompt| {
                dialogs::title_bar(ui, &monitor_i18n::tr("pin-verify-title"), false, "");
                if let Some(intent) = app.access.pending.as_ref() {
                    ui.label(RichText::new(intent_label(intent)).small().color(theme::TEXT_DIM));
                }
                ui.add_space(theme::space::S);

                let dots = "•".repeat(prompt.entered.len().min(16));
                ui.horizontal(|ui| {
                    ui.add_space(Self::center_offset(ui, &[&dots]));
                    ui.label(RichText::new(&dots).size(20.0));
                });
                if let Some(error) = &prompt.error {
                    ui.label(RichText::new(error).color(theme::ERROR));
                }

                let rows: [[&str; 4]; 3] = [
                    ["1", "2", "3", "⌫"],
                    ["4", "5", "6", "0"],
                    ["7", "8", "9", "✓"],
                ];
                for (row_index, row) in rows.iter().enumerate() {
                    app.nav.open(access_row_scope(row_index));
                    ui.horizontal(|ui| {
                        ui.add_space(Self::center_offset(ui, row));
                        for key in row.iter() {
                            let button = app.nav.tracked(ui.button(*key));
                            if row_index == 0 && *key == "1" {
                                app.access_pin.anchor = Some(button.id);
                            }
                            if button.clicked() {
                                match *key {
                                    "⌫" => { prompt.entered.pop(); }
                                    "✓" => { verify = true; }
                                    digit => { prompt.entered.push_str(digit); }
                                }
                            }
                        }
                    });
                    app.nav.close();
                }

                app.nav.open("pin-pad-actions");
                ui.horizontal(|ui| {
                    let cancel_label = monitor_i18n::tr("action-cancel");
                    ui.add_space(Self::center_offset(ui, &[&cancel_label]));
                    if app.nav.tracked(ui.button(cancel_label)).clicked() {
                        cancelled = true;
                    }
                });
                app.nav.close();

                if cancelled {
                    return Answer::CLOSE;
                }
                if verify && app.try_verify_pin() {
                    return Answer::CLOSE_CHANGED;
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
    pub(super) fn commit_pin_setup(&mut self) -> bool {
        let (first, second) = self.pin_setup.payload.as_ref()
            .map(|p| (p.first.clone(), p.second.clone()))
            .unwrap_or_default();
        if monitor_core::access::valid_pin(&first).is_err() {
            if let Some(setup) = self.pin_setup.payload.as_mut() {
                setup.error = Some(monitor_i18n::tr("pin-set-error-short"));
            }
            return false;
        }
        if first != second {
            if let Some(setup) = self.pin_setup.payload.as_mut() {
                setup.error = Some(monitor_i18n::tr("pin-set-error-mismatch"));
            }
            return false;
        }
        let Ok(record) = monitor_core::access::set_pin(&first) else {
            return false;
        };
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
                if confirm && app.commit_pin_setup() {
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

fn access_row_scope(row: usize) -> &'static str {
    match row {
        0 => "pin-pad-row-0",
        1 => "pin-pad-row-1",
        _ => "pin-pad-row-2",
    }
}

fn intent_label(intent: &PendingIntent) -> String {
    let key = match intent {
        PendingIntent::Settings(_) => "pin-why-settings",
        PendingIntent::Devices => "pin-why-devices",
        PendingIntent::LayoutPicker(_) | PendingIntent::SetLayout(_) => "pin-why-layout",
        PendingIntent::ZoomChannel(_) | PendingIntent::ZoomHere => "pin-why-zoom",
        PendingIntent::Playback | PendingIntent::TileBar(_) => "pin-why-recording",
        PendingIntent::Swap => "pin-why-swap",
        PendingIntent::DisableAccess => "pin-why-disable",
        PendingIntent::ChangePin => "pin-why-change",
    };
    monitor_i18n::tr(key)
}
