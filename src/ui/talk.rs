use super::*;

impl Desktop {
    pub(super) fn start_paste(&mut self, ctx: &Context, button: bool) {
        use eframe::egui::Event as Input;
        if self.tab != Tab::Talk || !self.can_compose() {
            return;
        }
        match crate::attachment::from_system_clipboard() {
            Ok(None) => {
                if button {
                    self.notice = format!(
                        "Copy a file from {FILES}, an image or an audio clip, then paste it here."
                    );
                    self.error = false;
                }
                // Leave ordinary paste events untouched for the text editor.
                return;
            }
            Ok(Some(source)) => {
                self.preparing = true;
                self.worker.preview(source, ctx.clone());
            }
            Err(e) => {
                self.notice = e.to_string();
                self.error = true;
            }
        }
        ctx.input_mut(|i| i.events.retain(|ev| !matches!(ev, Input::Paste(_))));
    }

    pub(super) fn paste_shortcut(&mut self, ctx: &Context) {
        use eframe::egui::Event as Input;
        // egui-winit consumes the Cmd+V key press. For binary-only pasteboards
        // there is no text Paste event, but the key release still reaches us.
        let mut paste = false;
        ctx.input(|i| {
            for event in &i.events {
                match event {
                    Input::Paste(_) => {
                        self.paste_handled = true;
                        paste = true;
                    }
                    Input::Key {
                        key: Key::V,
                        pressed: false,
                        modifiers,
                        ..
                    } => {
                        paste |= modifiers.command && !self.paste_handled;
                        self.paste_handled = false;
                    }
                    Input::WindowFocused(false) => self.paste_handled = false,
                    _ => {}
                }
            }
        });
        if paste {
            self.start_paste(ctx, false);
        }
    }

    fn attachment_bar(&mut self, ui: &mut Ui) {
        let Some((file, thumbnail)) = &self.attachment else {
            return;
        };
        let mut remove = false;
        Frame::new()
            .fill(SURFACE)
            .stroke(Stroke::new(1_f32, EDGE))
            .corner_radius(10)
            .inner_margin(8)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    if let Some(tex) = thumbnail {
                        ui.add(Image::new(tex).max_size(vec2(48., 48.)).corner_radius(6));
                    } else {
                        ui.label(label(
                            if file.kind() == "Audio" { "♫" } else { "▤" },
                            23.,
                            ACCENT,
                        ));
                    }
                    ui.vertical(|ui| {
                        ui.set_width((ui.available_width() - 50.).max(60.));
                        ui.add(Label::new(label(&file.name, 14., TEXT).strong()).truncate())
                            .on_hover_text(&file.name);
                        ui.label(label(&file.summary(), 12., DIM));
                    });
                    remove = ui
                        .add_enabled(!self.preparing, button("×"))
                        .on_hover_text("Remove attachment")
                        .clicked();
                });
            });
        if remove {
            self.attachment = None;
            self.focus = true;
        }
    }

    pub(super) fn send(&mut self) {
        if !self.can_compose() || self.draft.trim().is_empty() {
            return;
        }
        if self.draft.trim().len() > MAX_TEXT {
            self.notice = format!(
                "This text is longer than 16 KiB. Save it as a file, copy the file in {FILES} and paste it here."
            );
            self.error = true;
            return;
        }
        let file = self.take_file(self.tab);
        if file.is_none() && self.tab == Tab::Screen {
            return;
        }
        self.voice.hush();
        self.tab = Tab::Talk;
        self.notice.clear();
        self.error = false;
        let message = Message {
            text: std::mem::take(&mut self.draft),
            file,
            effort: self.prefs.effort,
            spoken: false,
        };
        self.enqueue(message);
    }

    /// The preview or the attachment of a tab.
    pub(super) fn take_file(&mut self, tab: Tab) -> Option<crate::attachment::Attachment> {
        match tab {
            Tab::Talk => self.attachment.take().map(|(file, _)| file),
            Tab::Screen => {
                let (bytes, _) = self.region.take()?;
                Some(crate::attachment::Attachment::screen(bytes))
            }
            Tab::Settings => None,
        }
    }

    /// A request made with a button. The text in the editor stays.
    pub(super) fn request(&mut self, text: String) {
        let message = Message {
            text,
            file: None,
            effort: self.prefs.effort,
            spoken: false,
        };
        self.enqueue(message);
    }

    pub(super) fn pick(&mut self, message: &str) -> Option<PathBuf> {
        crate::project::choose_folder(message).unwrap_or_else(|e| {
            self.notice = e.to_string();
            self.error = true;
            None
        })
    }

    pub(super) fn composer(&mut self, ctx: &Context) {
        TopBottomPanel::bottom("compose")
            .default_height(108.)
            .show_separator_line(false)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(BG)
                    .inner_margin(Margin::symmetric(18, 12)),
            )
            .show(ctx, |ui| {
                let screen = self.tab == Tab::Screen;
                // A question needs the room that the other rows take.
                if self.asked.is_none() {
                    self.reference(ui);
                }
                self.working(ui);
                self.voice_row(ui);
                if self.asked.is_none() {
                    self.queued(ui);
                }
                if !screen {
                    self.paste_shortcut(ctx);
                    if self.asked.is_none() {
                        self.attachment_bar(ui);
                    }
                }
                let enabled = self.can_compose() && (!screen || self.region.is_some());
                let hint = suggestion::next(
                    self.next_step.as_deref(),
                    self.portuguese,
                    &self.draft,
                    self.attachment.as_ref().map(|(f, _)| f.kind()),
                    screen,
                )
                .filter(|_| enabled)
                .map(str::to_owned);
                let mut submit = false;
                card().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let width = (ui.available_width() - 94.).max(60.);
                        let id = Id::new("prompt");
                        if ui.memory(|m| m.has_focus(id)) && enabled {
                            submit = ui.input_mut(|i| {
                                // consume_key matches additional Shift and Alt modifiers.
                                let mut send = false;
                                i.events.retain(|e| {
                                    if let eframe::egui::Event::Key {
                                        key: Key::Enter,
                                        pressed: true,
                                        modifiers,
                                        repeat,
                                        ..
                                    } = e
                                        && modifiers.is_none()
                                    {
                                        send |= !repeat;
                                        false
                                    } else {
                                        true
                                    }
                                });
                                send
                            });
                        }
                        let hint_text = if screen {
                            "Ask about this region…"
                        } else if self.attachment.is_some() {
                            "Ask about the attachment…"
                        } else {
                            "Tell Kepler what to do, or ask…"
                        };
                        let editor = TextEdit::multiline(&mut self.draft)
                            .id(id)
                            .frame(false)
                            .desired_rows(2)
                            .desired_width(width)
                            .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter))
                            .hint_text(label(hint_text, 15., DIM));
                        let resp = ScrollArea::vertical()
                            .id_salt("edit")
                            .max_height(100.)
                            .max_width(width)
                            .show(ui, |ui| ui.add(editor))
                            .inner;
                        if enabled && self.focus {
                            resp.request_focus();
                            self.focus = false
                        }
                        let phase = self.voice.phase();
                        let can_speak = match phase {
                            Phase::Idle => enabled,
                            phase => phase == Phase::Listening,
                        };
                        let speak = microphone(ui, phase, self.voice.level(), can_speak);
                        let about = match phase {
                            Phase::Listening => "Send what you said".to_owned(),
                            _ if self.voice.taken => {
                                format!("Speak in {}", self.prefs.language.label())
                            }
                            _ => format!(
                                "Speak in {} · {VOICE_KEYS} in any app",
                                self.prefs.language.label(),
                            ),
                        };
                        if speak.on_hover_text(about).clicked() {
                            if phase == Phase::Idle {
                                // On the Screen tab nobody can speak without a preview.
                                let file = screen || self.attachment.is_some();
                                self.seen = file.then_some(self.tab);
                            }
                            self.voice.press();
                        }
                        let active = enabled && !self.draft.trim().is_empty();
                        let (rect, response) =
                            ui.allocate_exact_size(Vec2::splat(38.), Sense::click());
                        let center = rect.center();
                        let painter = ui.painter();
                        painter.circle_filled(
                            center,
                            19.,
                            if active {
                                ACCENT
                            } else {
                                Color32::from_gray(95)
                            },
                        );
                        let stroke = Stroke::new(2_f32, BG);
                        let top = center - vec2(0., 8.);
                        painter.line_segment([top, center + vec2(0., 8.)], stroke);
                        painter.line_segment([top, center + vec2(-7., -1.)], stroke);
                        painter.line_segment([top, center + vec2(7., -1.)], stroke);
                        if active
                            && response
                                .on_hover_text(if self.running_turn {
                                    "Add to queue · Enter"
                                } else {
                                    "Send · Enter"
                                })
                                .clicked()
                        {
                            submit = true
                        }
                    });
                    if let Some(hint) = hint {
                        let reply = ui.add(
                            Button::new(label(&format!("Next  ·  {hint}"), 13., ACCENT))
                                .frame(false)
                                .wrap(),
                        );
                        if reply.on_hover_text("Use suggestion").clicked() {
                            self.draft = hint;
                            self.end_of_draft(ctx);
                        }
                    }
                });
                ui.horizontal(|ui| {
                    if !screen
                        && ui
                            .add_enabled(
                                enabled,
                                Button::new(label("Paste", 13., ACCENT)).frame(false),
                            )
                            .on_hover_text(format!(
                                "Paste a file, image or audio clip · {PASTE_KEYS}"
                            ))
                            .clicked()
                    {
                        self.start_paste(ctx, true);
                    }
                    let previous = self.prefs.effort;
                    ui.add_enabled_ui(self.ready, |ui| {
                        ComboBox::from_id_salt("reasoning_effort")
                            .width(164.)
                            .selected_text(label(&format!("Reasoning  ·  {}", previous.label()),13.,TEXT))
                            .show_ui(ui, |ui| {
                                for level in crate::inference::Effort::LEVELS {
                                    ui.selectable_value(&mut self.prefs.effort,level,level.label());
                                }
                            }).response.on_hover_text("Reasoning effort for the next message. Higher levels may take longer.");
                    });
                    if previous != self.prefs.effort {
                        let _ = self.worker.tx.send(Action::Settings(self.prefs));
                        self.focus = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let (stays, done) = (
                            format!("Stays on this {COMPUTER}"),
                            format!("Done on this {COMPUTER}"),
                        );
                        let status=if self.preparing {"Preparing file…"}
                        else if desktop::logs(&self.draft).is_some() {&stays}
                        else if screen && self.region.is_some() {"Send includes the preview"}
                        else if screen {"Choose or paste a screenshot"}
                        else if self.attachment.is_some() {"One file · 16 MiB"}
                        else if self.running_turn {"Enter adds to queue"}
                        else if self.draft.len()<400 && desktop::fact(&self.draft) {&done}
                        else {"Shift + Enter for a new line"};
                        ui.label(label(status,12.,DIM));
                    });
                });
                if submit {
                    self.send()
                }
            });
    }

    /// The saved reference that goes with each question.
    pub(super) fn reference(&mut self, ui: &mut Ui) {
        let Some(source) = self.sources.iter().find(|source| source.selected) else {
            return;
        };
        let title = source.title.trim_start_matches(crate::local::LABEL);
        let mut clear = false;
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                clear = ui
                    .add_enabled(!self.busy && self.ready, Button::new("Clear").small())
                    .on_hover_text("Stop using this reference in questions")
                    .clicked();
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    let text = format!("Questions share excerpts of {title}");
                    ui.add(Label::new(label(&text, 13., ACCENT)).truncate());
                });
            });
        });
        if clear {
            self.action(Action::Use(String::new()));
        }
    }

    fn saved_sources(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(label("Saved in my knowledge", 18., TEXT).strong());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(button("Close")).clicked() {
                    self.show_sources = false;
                    self.focus = true;
                }
            });
        });
        let about = "One reference at a time goes with your questions, as short excerpts.";
        ui.label(label(about, 14., DIM));
        ui.add_space(6.);
        if self.sources.is_empty() {
            let empty = "Nothing here yet. Ask me to learn a project folder or a GitHub page.";
            ui.label(label(empty, 15., TEXT));
        }
        let mut choice = None;
        ScrollArea::vertical().show(ui, |ui| {
            for source in &self.sources {
                card().inner_margin(10).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let (name, key) = if source.selected {
                                ("Clear", "")
                            } else {
                                ("Use", source.key.as_str())
                            };
                            if ui
                                .add_enabled(!self.busy && self.ready, button(name))
                                .clicked()
                            {
                                choice = Some(key.to_owned());
                            }
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let color = if source.selected { ACCENT } else { TEXT };
                                ui.add(Label::new(label(&source.title, 14., color)).truncate())
                                    .on_hover_text(format!("Revision {}", source.revision));
                            });
                        });
                    });
                });
            }
        });
        if let Some(key) = choice {
            self.action(Action::Use(key));
        }
    }

    /// Links under the greeting and above the chat.
    fn links(&mut self, ui: &mut Ui, color: Color32) {
        let (enabled, free) = (self.can_compose(), !self.busy);
        let link = |ui: &mut Ui, enabled: bool, name: &str, about: &str| {
            let link = Button::new(label(name, 13., color)).frame(false);
            ui.add_enabled(enabled, link).on_hover_text(about).clicked()
        };
        if link(ui, enabled, "Sources", "References saved in my knowledge") {
            self.show_sources = !self.show_sources;
        }
        let about = "Save a project folder in my knowledge";
        if link(ui, enabled, "Learn project", about)
            && let Some(folder) = self.pick("Choose the project folder to save in my knowledge.")
        {
            let verb = if self.portuguese { "Aprenda" } else { "Learn" };
            self.request(format!("{verb} {}", folder.display()));
        }
        // Commands of a running request must not change folder in the middle.
        let about = "Choose where commands start";
        if link(ui, enabled && free, "Work in a folder", about)
            && let Some(folder) = self.pick("Choose the folder where Kepler should work.")
        {
            self.worker.control.enter(Some(folder));
            self.focus = true;
        }
    }

    pub(super) fn talk(&mut self, ui: &mut Ui) {
        if self.show_sources {
            return self.saved_sources(ui);
        }
        if self.history.is_empty() {
            ScrollArea::vertical().show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(((ui.available_height() - 293.) * 0.42).max(0.));
                    self.mascot.show(ui, 124., self.prefs.reduced);
                    ui.add_space(6.);
                    ui.label(label("How can I help?", 26., TEXT).strong());
                    ui.label(label(
                        &format!(
                            "Ask in your own words. I do it on this {COMPUTER} and check the result."
                        ),
                        15.,
                        DIM,
                    ));
                    ui.add_space(13.);
                    let gap = ((ui.available_width() - 441.) / 2.).max(0.);
                    ui.horizontal(|ui| {
                        ui.add_space(gap);
                        for (width, name, draft) in [
                            (153., "Learn from GitHub", "Learn https://github.com/"),
                            (115., "Review logs", desktop::LOGS),
                        ] {
                            if ui.add_sized([width, 36.], button(name)).clicked() {
                                self.draft = draft.into();
                                if draft == desktop::LOGS {
                                    self.draft.push('\n');
                                }
                                self.end_of_draft(ui.ctx());
                            }
                        }
                        let help = ui.add_enabled_ui(self.can_compose(), |ui| {
                            ui.add_sized([157., 36.], button("What can you do?"))
                        });
                        if help.inner.clicked() {
                            self.request(format!("What can you do on this {COMPUTER}?"));
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.add_space(((ui.available_width() - 230.) / 2.).max(0.));
                        self.links(ui, ACCENT);
                    });
                });
            });
            return;
        }
        ui.horizontal(|ui| {
            self.mascot.show(ui, 52., self.prefs.reduced);
            ui.label(label(self.mascot.mood.label(), 14., DIM));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.links(ui, DIM);
            });
        });
        let mut toggled = false;
        ScrollArea::vertical()
            .id_salt("messages")
            .stick_to_bottom(!std::mem::take(&mut self.toggled))
            .animated(false)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let live = (!self.partial.is_empty()).then_some(self.partial.as_str());
                let saved = self
                    .history
                    .iter()
                    .map(|message| (message.role == ChatRole::User, message.content.as_str()));
                for (i, (user, text)) in saved.chain(live.map(|text| (false, text))).enumerate() {
                    ui.add_space(10.);
                    let (name, color) = if user {
                        ("You", DIM)
                    } else {
                        ("Kepler", ACCENT)
                    };
                    ui.label(label(name, 13., color).strong());
                    if user {
                        crate::markdown::show(ui, &mut self.markdown, (i, 0), text);
                        continue;
                    }
                    let live = i == self.history.len();
                    for (n, part) in steps::parts(text).iter().enumerate() {
                        match part {
                            Part::Text(text) => {
                                crate::markdown::show(ui, &mut self.markdown, (i, n), text)
                            }
                            Part::Step(step) => {
                                let id = Id::new(("step", i, n, step.body));
                                toggled |= step_row(ui, id, step, live);
                            }
                        }
                    }
                }
                ui.add_space(10.);
                if std::mem::take(&mut self.to_end) {
                    let below = ui.cursor().min + vec2(0., 400.);
                    ui.scroll_to_rect(Rect::from_min_size(below, Vec2::ZERO), Some(Align::BOTTOM));
                }
            });
        if toggled {
            self.toggled = true;
            ui.ctx().request_repaint();
        }
    }

    /// Put the cursor after a text that a button wrote.
    pub(super) fn end_of_draft(&mut self, ctx: &Context) {
        let id = Id::new("prompt");
        if let Some(mut state) = TextEdit::load_state(ctx, id) {
            let end = text::CCursor::new(self.draft.chars().count());
            state
                .cursor
                .set_char_range(Some(text::CCursorRange::one(end)));
            state.store(ctx, id);
        }
        self.focus = true;
    }
}
