use super::*;

impl Desktop {
    pub(super) fn settings(&mut self, ui: &mut Ui) {
        ScrollArea::vertical().show(ui, |ui| {
            ui.horizontal(|ui| {
                self.mascot.show(ui, 64., self.prefs.reduced);
                ui.vertical(|ui| {
                    ui.label(label("Settings", 22., TEXT).strong());
                    ui.label(label(crate::VERSION, 12., DIM));
                });
            });
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(label("Desktop", 16., TEXT).strong());
                if let Err(e) = crate::login::settings(ui) {
                    self.error = true;
                    self.notice = e.to_string();
                }
                ui.horizontal_wrapped(|ui| {
                    if ui.add(button("Reset position")).clicked() {
                        self.companion.reset(ui.ctx())
                    }
                    if ui.add(button("Quit Kepler")).clicked() {
                        ui.ctx()
                            .send_viewport_cmd_to(ViewportId::ROOT, ViewportCommand::Close);
                    }
                });
            });
            ui.add_space(6.);
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(label("Actions", 16., TEXT).strong());
                let about = format!(
                    "Kepler runs commands and edits files by itself, with your permissions. \
                     Deleted files go to the {TRASH}, and the previous version of an edited or \
                     replaced file is kept for 30 days."
                );
                ui.label(label(&about, 13., DIM));
                let ask = "Ask before an action that cannot be undone";
                // Before that, a click would save the defaults over the other choices.
                let ask = Checkbox::new(&mut self.prefs.ask, ask);
                if ui.add_enabled(self.ready, ask).changed() {
                    let trusted = &self.worker.control.trusted;
                    trusted.store(!self.prefs.ask, Ordering::Relaxed);
                    let _ = self.worker.tx.send(Action::Settings(self.prefs));
                }
            });
            ui.add_space(6.);
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.voice_settings(ui);
            });
            ui.add_space(6.);
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(label("Connection", 16., TEXT).strong());
                ui.label(label("Kepler-362c   ·   Prototype   ·   English", 13., DIM));
                let privacy = concat!(
                    "Messages, recordings of your voice, recent history, the selected source, the ",
                    "output of commands and the files that Kepler reads go to the remote service. ",
                    "Log review stays here."
                );
                ui.label(label(privacy, 13., DIM));
                let key_field = TextEdit::singleline(&mut self.key)
                    .password(true)
                    .hint_text("New API key")
                    .desired_width(f32::INFINITY)
                    .margin(8);
                ui.add(key_field);
                ui.horizontal_wrapped(|ui| {
                    let can_save = !self.key.trim().is_empty() && !self.busy && self.ready;
                    if ui.add_enabled(can_save, button("Save key")).clicked() {
                        let key = std::mem::take(&mut self.key);
                        self.action(Action::SaveKey(key))
                    }
                    let free = self.ready && !self.busy;
                    if ui.add_enabled(free, button("Test connection")).clicked() {
                        self.action(Action::Status)
                    }
                    if ui.add_enabled(free, button("Remove key")).clicked() {
                        self.action(Action::Forget)
                    }
                });
            });
            ui.add_space(6.);
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(label("Reactions", 16., TEXT).strong());
                if !self.ready {
                    ui.disable();
                }
                let mut changed = ui
                    .checkbox(&mut self.prefs.sound, "Sound effects")
                    .changed();
                let slider = Slider::new(&mut self.prefs.volume, 0.0..=1.0)
                    .text("Volume")
                    .fixed_decimals(2);
                changed |= ui.add(slider).changed();
                changed |= ui
                    .checkbox(&mut self.prefs.reduced, "Reduce motion")
                    .changed();
                if changed {
                    self.mascot.volume(self.prefs.level());
                    let _ = self.worker.tx.send(Action::Settings(self.prefs));
                }
                ui.add_space(4.);
                ui.label(label("Preview animation and sound", 13., DIM));
                ui.horizontal_wrapped(|ui| {
                    for mood in MOODS {
                        if ui.add_enabled(!self.busy, button(mood.label())).clicked() {
                            self.mascot.change(mood, self.prefs.level(), true);
                            self.reset = Some(Instant::now() + Duration::from_secs(4));
                        }
                    }
                });
            });
        });
    }
}

impl Desktop {
    fn voice_settings(&mut self, ui: &mut Ui) {
        ui.label(label("Voice", 16., TEXT).strong());
        let about = format!(
            "Choose the microphone beside the editor, or press {VOICE_KEYS} in any app, and \
             speak. The recording goes to the remote service, which returns it as text."
        );
        ui.label(label(&about, 13., DIM));
        if self.voice.taken {
            let about = format!(
                "Another app already uses {VOICE_KEYS}, so these keys do not reach Kepler. Change \
                 them in that app and open Kepler again."
            );
            ui.label(label(&about, 13., ACCENT));
        }
        if !self.ready {
            ui.disable();
        }
        let mut changed = false;
        ComboBox::from_id_salt("voice_language")
            .width(210.)
            .selected_text(format!("I speak  ·  {}", self.prefs.language.label()))
            .show_ui(ui, |ui| {
                for language in Language::ALL {
                    let choice = &mut self.prefs.language;
                    changed |= ui
                        .selectable_value(choice, language, language.label())
                        .changed();
                }
            });
        let read = "Read the answers to spoken requests aloud";
        changed |= ui.checkbox(&mut self.prefs.speak, read).changed();
        let calibrated = self.voice.calibrated();
        let idle = self.voice.phase() == Phase::Idle && !self.busy;
        let wake = format!("Listen for “{}”", voice::NAME);
        changed |= ui
            .add_enabled(calibrated, Checkbox::new(&mut self.prefs.wake, wake))
            .changed();
        if calibrated {
            ui.label(label("Kepler checks the start of each sentence locally. Possible matches, including false matches, go to the remote service for transcription. This cannot verify who spoke.", 13., DIM));
            if ui.add_enabled(idle, button("Forget name sample")).clicked() {
                self.prefs.wake = false;
                changed = true;
                if let Err(e) = self.voice.forget_profile() {
                    self.error = true;
                    self.notice = e.to_string();
                }
            }
        } else {
            ui.label(label("Say “Kepler” once, then pause. Only a sound profile is saved on this device. The recording stays local.", 13., DIM));
            if ui.add_enabled(idle, button("Record name sample")).clicked() {
                self.voice.calibrate();
            }
            if !idle && self.voice.phase() == Phase::Listening {
                ui.label(label("Listening for the name…", 13., ACCENT));
            }
        }
        if self.prefs.language == Language::Portuguese {
            let about = format!(
                "In Portuguese the service rarely recognizes the name for now. The microphone \
                 beside the editor and {VOICE_KEYS} work without it."
            );
            ui.label(label(&about, 13., DIM));
        }
        if let Some(problem) = self.voice.problem() {
            ui.label(label(&problem, 13., ACCENT));
        }
        let settings = format!("Open Microphone settings of {SYSTEM}");
        if ui.link(settings).clicked()
            && let Err(e) = crate::screen::microphone()
        {
            self.notice = e.to_string();
            self.error = true;
        }
        if changed {
            if !self.prefs.speak {
                self.voice.hush();
            }
            self.tune();
            let _ = self.worker.tx.send(Action::Settings(self.prefs));
        }
    }
}
