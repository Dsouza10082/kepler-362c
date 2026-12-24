use crate::{
    mascot::{MOODS, Mascot, Mood},
    worker::{Action, Event, Preferences, Worker},
};
use eframe::egui::*;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use xt_domain::chat::{ChatMessage, ChatRole};

const BG: Color32 = Color32::from_gray(12);
const SURFACE: Color32 = Color32::from_gray(24);
const EDGE: Color32 = Color32::from_gray(50);
const TEXT: Color32 = Color32::from_gray(242);
const DIM: Color32 = Color32::from_gray(164);
const ACCENT: Color32 = Color32::from_rgb(255, 144, 61);
const GREEN: Color32 = Color32::from_rgb(86, 218, 156);

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Talk,
    Screen,
    Settings,
}

pub struct Desktop {
    companion: crate::companion::Companion,
    worker: Worker,
    mascot: Mascot,
    prefs: Preferences,
    tab: Tab,
    ready: bool,
    busy: bool,
    draft: String,
    confirm: Option<(String, crate::desktop::Approval)>,
    key: String,
    history: Vec<ChatMessage>,
    markdown: egui_commonmark::CommonMarkCache,
    attachment: Option<(crate::attachment::Attachment, Option<TextureHandle>)>,
    sending_file: Option<String>,
    paste_handled: bool,
    partial: String,
    notice: String,
    error: bool,
    screen_access: Option<bool>,
    region: Option<(Vec<u8>, TextureHandle)>,
    focus: bool,
    reset: Option<Instant>,
}

fn label(t: &str, size: f32, color: Color32) -> RichText {
    RichText::new(t).size(size).color(color)
}
fn button(t: &str) -> Button<'_> {
    Button::new(label(t, 14., TEXT))
        .corner_radius(10)
        .stroke(Stroke::new(1_f32, EDGE))
        .fill(SURFACE)
        .min_size(vec2(0., 35.))
}
fn card() -> Frame {
    Frame::new()
        .fill(SURFACE)
        .corner_radius(15)
        .stroke(Stroke::new(1_f32, EDGE))
        .inner_margin(14)
}
fn icon(ui: &mut Ui, glyph: &str, name: &str) -> bool {
    ui.add_sized([32., 32.], Button::new(label(glyph, 21., DIM)).frame(false))
        .on_hover_text(name)
        .clicked()
}

impl Desktop {
    pub fn new(ctx: &Context, root: PathBuf) -> Self {
        ctx.set_theme(Theme::Dark);
        ctx.set_visuals(Visuals::dark());
        ctx.style_mut(|s| {
            s.visuals.panel_fill = BG;
            s.visuals.weak_text_color = Some(DIM);
            s.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1_f32, EDGE);
            s.visuals.text_cursor.stroke = Stroke::new(1.5_f32, ACCENT);
            s.visuals.override_text_color = Some(TEXT);
            s.visuals.extreme_bg_color = Color32::from_gray(8);
            s.visuals.selection.bg_fill = Color32::from_rgb(111, 63, 29);
            s.visuals.selection.stroke = Stroke::new(1_f32, ACCENT);
            s.visuals.hyperlink_color = ACCENT;
            s.visuals.widgets.active.bg_fill = ACCENT;
            s.visuals.widgets.hovered.bg_fill = Color32::from_gray(44);
            s.visuals.widgets.hovered.bg_stroke = Stroke::new(1_f32, Color32::from_gray(85));
            s.visuals.widgets.inactive.bg_fill = Color32::from_gray(38);
            s.spacing.item_spacing = vec2(8., 7.);
            s.spacing.button_padding = vec2(12., 7.);
            s.text_styles
                .insert(TextStyle::Body, FontId::proportional(15.));
        });
        Self {
            companion: crate::companion::Companion::default(),
            worker: Worker::start(ctx.clone(), root),
            mascot: Mascot::new(ctx),
            prefs: Preferences::default(),
            tab: Tab::Talk,
            ready: false,
            busy: false,
            draft: String::new(),
            confirm: None,
            key: String::new(),
            history: vec![],
            markdown: Default::default(),
            attachment: None,
            sending_file: None,
            paste_handled: false,
            partial: String::new(),
            notice: String::new(),
            error: false,
            screen_access: None,
            region: None,
            focus: true,
            reset: None,
        }
    }

    fn mood(&mut self, mood: Mood) {
        self.mascot.change(mood, self.prefs.level(), false);
        self.reset =
            (!self.busy && mood != Mood::Idle).then(|| Instant::now() + Duration::from_secs(3));
    }

    fn events(&mut self, ctx: &Context) {
        while let Ok(event) = self.worker.rx.try_recv() {
            if let Event::Piece(p) = event {
                if self.partial.is_empty() && self.mascot.mood == Mood::Analysis {
                    self.mood(Mood::Working);
                }
                self.partial.push_str(&p);
                continue;
            }
            self.busy = false;
            self.partial.clear();
            self.error = false;
            match event {
                Event::Ready(history, p) => {
                    self.history = history;
                    self.prefs = p;
                    self.ready = true;
                }
                Event::New => {
                    self.confirm = None;
                    self.history.clear();
                    self.attachment = None;
                    self.sending_file = None;
                    self.markdown = Default::default();
                    self.draft.clear();
                    self.region = None;
                    self.tab = Tab::Talk;
                    self.focus = true;
                    self.mood(Mood::Idle)
                }
                Event::Preview(preview) => {
                    let texture = preview
                        .thumbnail
                        .map(|img| ctx.load_texture("attachment", img, TextureOptions::LINEAR));
                    self.attachment = Some((preview.file, texture));
                    self.confirm = None;
                    self.focus = true;
                    self.mood(Mood::Idle);
                }
                Event::Answer(text) => {
                    if self.sending_file.take().is_some() {
                        self.attachment = None;
                    }
                    let mood = if text.starts_with("Local review of ") {
                        if !text.contains("\n0 failed") {
                            Mood::Intrusion
                        } else if !text.contains("· 0 SSH") {
                            Mood::Finding
                        } else {
                            Mood::Done
                        }
                    } else {
                        Mood::Done
                    };
                    self.history.push(ChatMessage {
                        role: ChatRole::Assistant,
                        content: text,
                    });
                    self.mood(mood);
                    self.focus = true;
                }
                Event::Note(t) => {
                    self.notice = t;
                    self.mood(Mood::Done)
                }
                Event::Error(t) | Event::Fatal(t) => {
                    if let Some(original) = self.sending_file.take() {
                        self.history.pop();
                        if self.draft.is_empty() {
                            self.draft = original;
                        }
                    }
                    self.screen_access = None;
                    self.notice = t;
                    self.error = true;
                    self.mood(Mood::Alert)
                }
                Event::Region(None) => {
                    self.notice = "Selection cancelled.".into();
                    self.mood(Mood::Idle);
                }
                Event::Region(Some(data)) => {
                    if let Ok(image) = image::load_from_memory(&data) {
                        let img = image.to_rgba8();
                        let color = ColorImage::from_rgba_unmultiplied(
                            [img.width() as usize, img.height() as usize],
                            img.as_raw(),
                        );
                        self.region = Some((
                            data,
                            ctx.load_texture("region", color, TextureOptions::LINEAR),
                        ));
                        self.mood(Mood::Idle);
                    } else {
                        self.region = None;
                        self.notice = "Could not load the preview. Try another screenshot.".into();
                        self.error = true;
                        self.mood(Mood::Alert);
                    }
                    self.focus = true;
                }
                Event::Piece(_) => unreachable!(),
            }
        }
        if let Some(deadline) = self.reset {
            // Keep the outcome visible until the user can see the reply.
            if !self.ready || self.companion.panel().is_none() {
                return;
            }
            if Instant::now() >= deadline {
                self.mood(Mood::Idle)
            } else {
                ctx.request_repaint_after(deadline.saturating_duration_since(Instant::now()));
            }
        }
    }

    fn action(&mut self, action: Action) {
        if self.busy || !self.ready {
            return;
        }
        self.busy = true;
        self.error = false;
        self.notice.clear();
        let mood = match &action {
            Action::Send(text, _) if !text.starts_with('/') => Mood::Analysis,
            Action::Capture | Action::PasteImage => Mood::Analysis,
            _ => Mood::Working,
        };
        self.mood(mood);
        if self.worker.tx.send(action).is_err() {
            self.notice = "Agent stopped. Reopen Kepler.".into();
            self.error = true;
            self.busy = false;
            self.ready = false;
        }
    }

    fn header(&mut self, ctx: &Context) {
        TopBottomPanel::top("head")
            .default_height(99.)
            .frame(
                Frame::new()
                    .fill(Color32::from_gray(17))
                    .inner_margin(Margin::symmetric(16, 0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.set_height(56.);
                    let (dot, _) = ui.allocate_exact_size(Vec2::splat(11.), Sense::hover());
                    ui.painter().circle_filled(
                        dot.center(),
                        4.5,
                        if self.ready && !self.busy && !self.error {
                            GREEN
                        } else {
                            ACCENT
                        },
                    );
                    ui.label(label("Kepler-362c", 18., TEXT).strong());
                    ui.label(label(
                        if !self.ready {
                            if self.error { "Offline" } else { "Starting…" }
                        } else {
                            self.mascot.mood.label()
                        },
                        13.,
                        DIM,
                    ));
                    let gap = (ui.available_width() - 156.).max(5.);
                    let drag = ui.allocate_response(vec2(gap, 46.), Sense::drag());
                    if drag.drag_started() {
                        ctx.send_viewport_cmd(ViewportCommand::StartDrag)
                    }
                    if icon(ui, "⚙", "Settings") {
                        self.tab = if self.tab == Tab::Settings {
                            Tab::Talk
                        } else {
                            Tab::Settings
                        };
                    }
                    if icon(ui, "+", "New chat") {
                        self.action(Action::New)
                    }
                    if icon(ui, "−", "Collapse to mascot") {
                        self.companion.collapse(ctx)
                    }
                    if icon(ui, "×", "Close") {
                        self.companion.collapse(ctx)
                    }
                });
                ui.horizontal(|ui| {
                    ui.set_height(40.);
                    for (tab, name) in [(Tab::Talk, "Talk"), (Tab::Screen, "Screen")] {
                        let selected = self.tab == tab;
                        let response = ui.add_sized(
                            [76., 38.],
                            Button::new(label(name, 15., if selected { TEXT } else { DIM }))
                                .frame(false),
                        );
                        if selected {
                            ui.painter().line_segment(
                                [response.rect.left_bottom(), response.rect.right_bottom()],
                                Stroke::new(2_f32, ACCENT),
                            );
                        }
                        if response.clicked() {
                            self.screen_access = None;
                            self.confirm = None;
                            self.tab = tab;
                            self.focus = true;
                        }
                    }
                });
            });
    }

    fn start_paste(&mut self, ctx: &Context, button: bool) {
        use eframe::egui::Event as Input;
        if self.tab != Tab::Talk || self.busy || !self.ready {
            return;
        }
        match crate::attachment::from_system_clipboard() {
            Ok(None) => {
                if button {
                    self.notice = if cfg!(windows) {
                        "Copy a file in File Explorer, an image or an audio clip, then paste it here."
                    } else {
                        "Copy a file from Finder, an image or an audio clip, then paste it here."
                    }
                    .into();
                    self.error = false;
                }
                // Leave ordinary paste events untouched for the text editor.
                return;
            }
            Ok(Some(source)) => {
                self.confirm = None;
                self.action(Action::Attach(source));
            }
            Err(e) => {
                self.notice = e.to_string();
                self.error = true;
            }
        }
        ctx.input_mut(|i| i.events.retain(|ev| !matches!(ev, Input::Paste(_))));
    }

    fn paste_shortcut(&mut self, ctx: &Context) {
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
                        .add_enabled(!self.busy, button("×"))
                        .on_hover_text("Remove attachment")
                        .clicked();
                });
            });
        if remove {
            self.attachment = None;
            self.focus = true;
        }
    }

    fn send(&mut self) {
        if !self.ready || self.busy || self.draft.trim().is_empty() {
            return;
        }
        if self.tab == Tab::Screen && self.draft.trim().starts_with('/') {
            self.notice = "Use Talk for local actions. Your preview has not been sent.".into();
            self.error = true;
            return;
        }
        if self.tab == Tab::Talk {
            if self.attachment.is_some() && crate::desktop::is_local(&self.draft) {
                self.notice =
                    "Remove the attachment before a local action, or ask a question about it."
                        .into();
                self.error = true;
                return;
            }
            match crate::desktop::LocalAction::parse(&self.draft) {
                Ok(Some(action)) => {
                    self.confirm = Some((self.draft.clone(), action.into()));
                    self.error = false;
                    self.notice.clear();
                    return;
                }
                Err(e) => {
                    self.notice = e.to_string();
                    self.error = true;
                    return;
                }
                Ok(None) => {}
            }
        }
        let upload = if self.tab == Tab::Screen {
            let Some((bytes, _)) = self.region.take() else {
                return;
            };
            Some(crate::attachment::Attachment::screen(bytes))
        } else {
            if self.attachment.is_some() {
                self.sending_file = Some(self.draft.clone());
            }
            self.attachment.as_ref().map(|(file, _)| file.clone())
        };
        let text = std::mem::take(&mut self.draft);
        self.history.push(ChatMessage {
            role: ChatRole::User,
            content: upload
                .as_ref()
                .map_or_else(|| text.clone(), |file| file.message(text.trim())),
        });
        self.tab = Tab::Talk;
        self.action(Action::Send(text, upload));
    }

    fn composer(&mut self, ctx: &Context) {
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
                if !screen {
                    self.paste_shortcut(ctx);
                    self.attachment_bar(ui);
                }
                if let Some((draft, approval)) = self.confirm.clone() {
                    if !screen && draft == self.draft {
                        let project =
                            matches!(approval.action, crate::desktop::LocalAction::Project(_));
                        ui.label(label(&approval.action.prompt(), 14., ACCENT));
                        if let Some(folder) = &approval.folder {
                            ui.label(label(&folder.display().to_string(), 13., DIM));
                        }
                        ui.horizontal_wrapped(|ui| {
                            let confirm = if !project {
                                "Confirm"
                            } else if approval.folder.is_some() {
                                "Check Mac and folder"
                            } else if cfg!(windows) {
                                "Check PC only"
                            } else {
                                "Check Mac only"
                            };
                            if project && ui.add(button("Choose folder…")).clicked() {
                                match crate::project::choose_folder() {
                                    Ok(Some(path)) => {
                                        let mut updated = approval.clone();
                                        updated.folder = Some(path);
                                        self.confirm = Some((draft, updated));
                                    }
                                    Ok(None) => (),
                                    Err(e) => {
                                        self.error = true;
                                        self.notice = e.to_string();
                                    }
                                }
                            }
                            if ui
                                .add_enabled(!self.busy && self.ready, button(confirm))
                                .clicked()
                            {
                                self.confirm = None;
                                let text = std::mem::take(&mut self.draft);
                                self.history.push(ChatMessage {
                                    role: ChatRole::User,
                                    content: text.clone(),
                                });
                                self.action(Action::Confirmed(text, approval));
                            }
                            if ui.add(button("Cancel")).clicked() {
                                self.confirm = None;
                                self.focus = true;
                            }
                        });
                    } else {
                        self.confirm = None
                    }
                }
                let enabled = self.ready && !self.busy && (!screen || self.region.is_some());
                let mut submit = false;
                card().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let width = (ui.available_width() - 48.).max(60.);
                        let id = Id::new("prompt");
                        if ui.memory(|m| m.has_focus(id)) && enabled {
                            submit = ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));
                        }
                        let editor = TextEdit::multiline(&mut self.draft)
                            .id(id)
                            .frame(false)
                            .desired_rows(2)
                            .desired_width(width)
                            .return_key(KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter))
                            .hint_text(if screen {
                                "Ask about this region…"
                            } else if self.attachment.is_some() {
                                "Ask about the attachment…"
                            } else {
                                "Ask Kepler or try “Open Notes”…"
                            });
                        let resp = ScrollArea::vertical()
                            .id_salt("edit")
                            .max_height(100.)
                            .max_width(width)
                            .show(ui, |ui| ui.add(editor))
                            .inner;
                        if resp.changed() {
                            self.confirm = None;
                        }
                        if enabled && self.focus {
                            resp.request_focus();
                            self.focus = false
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
                        if active && response.on_hover_text("Send  ·  Enter").clicked() {
                            submit = true
                        }
                    });
                });
                ui.horizontal(|ui| {
                    if !screen
                        && ui
                            .add_enabled(
                                enabled,
                                Button::new(label("Paste", 13., ACCENT)).frame(false),
                            )
                            .on_hover_text(format!(
                                "Paste a file, image or audio clip · {}",
                                crate::platform::PASTE_KEYS
                            ))
                            .clicked()
                    {
                        self.start_paste(ctx, true);
                    }
                    let local = !screen && crate::desktop::is_local(&self.draft);
                    ui.label(label(
                        if !screen && self.attachment.is_some() {
                            "Send includes the file"
                        } else if self.draft.starts_with("/learn ") && local {
                            "Save in my knowledge"
                        } else if self.draft.starts_with("/review ") && local {
                            "Paste redacted log lines"
                        } else if local {
                            "Local action"
                        } else {
                            "Kepler  ·  Prototype"
                        },
                        12.,
                        DIM,
                    ));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(label(
                            if screen {
                                "Send includes the preview"
                            } else if self.attachment.is_some() {
                                "One file · 16 MiB"
                            } else {
                                "Shift + Enter for a new line"
                            },
                            12.,
                            DIM,
                        ));
                    });
                });
                if submit {
                    self.send()
                }
            });
    }

    fn talk(&mut self, ui: &mut Ui) {
        if self.history.is_empty() {
            ScrollArea::vertical().show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.add_space(((ui.available_height() - 293.) * 0.42).max(0.));
                    self.mascot.show(ui, 124., self.prefs.reduced);
                    ui.add_space(6.);
                    ui.label(label("How can I help?", 26., TEXT).strong());
                    ui.label(label(
                        "Ask a security question or choose an action.",
                        15.,
                        DIM,
                    ));
                    ui.add_space(13.);
                    let gap = ((ui.available_width() - 296.) / 2.).max(0.);
                    ui.horizontal(|ui| {
                        ui.add_space(gap);
                        if ui
                            .add_sized([153., 36.], button("Learn from GitHub"))
                            .clicked()
                        {
                            self.draft = "/learn ".into();
                            self.focus = true
                        }
                        if ui.add_sized([135., 36.], button("Review logs")).clicked() {
                            self.draft = "/review ".into();
                            self.focus = true
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.add_space(((ui.available_width() - 244.) / 2.).max(0.));
                        for (title, action) in [
                            ("Saved sources", "/sources"),
                            (crate::platform::ACTIONS, "/mac"),
                        ] {
                            if ui
                                .add_enabled(
                                    self.ready
                                        && !self.busy
                                        && self.draft.is_empty()
                                        && self.attachment.is_none(),
                                    Button::new(label(title, 13., ACCENT)).frame(false),
                                )
                                .clicked()
                            {
                                self.draft = action.into();
                                self.send()
                            }
                        }
                    });
                });
            });
        } else {
            ui.horizontal(|ui| {
                self.mascot.show(ui, 52., self.prefs.reduced);
                ui.label(label(self.mascot.mood.label(), 14., DIM));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    for (title, action) in
                        [("Sources", "/sources"), (crate::platform::ACTIONS, "/mac")]
                    {
                        if ui
                            .add_enabled(
                                self.ready
                                    && !self.busy
                                    && self.draft.is_empty()
                                    && self.attachment.is_none(),
                                Button::new(label(title, 13., DIM)).frame(false),
                            )
                            .clicked()
                        {
                            self.draft = action.into();
                            self.send()
                        }
                    }
                });
            });
            ScrollArea::vertical()
                .id_salt("messages")
                .stick_to_bottom(true)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (i, message) in self.history.iter().enumerate() {
                        let user = message.role == ChatRole::User;
                        ui.add_space(10.);
                        ui.label(
                            label(
                                if user { "You" } else { "Kepler" },
                                13.,
                                if user { DIM } else { ACCENT },
                            )
                            .strong(),
                        );
                        let output = !user
                            && i > 0
                            && (crate::desktop::has_command_output(&self.history[i - 1].content)
                                || message.content.starts_with("Local setup check · "));
                        if output {
                            ui.add(
                                Label::new(label(&message.content, 14., TEXT).monospace())
                                    .wrap()
                                    .selectable(true),
                            );
                        } else {
                            crate::markdown::show(ui, &mut self.markdown, i, &message.content);
                        }
                    }
                    if !self.partial.is_empty() {
                        ui.add_space(10.);
                        ui.label(label("Kepler", 13., ACCENT).strong());
                        crate::markdown::show(
                            ui,
                            &mut self.markdown,
                            self.history.len(),
                            &self.partial,
                        );
                    }
                    ui.add_space(10.);
                });
        }
    }

    fn screen(&mut self, ui: &mut Ui) {
        let allowed = *self
            .screen_access
            .get_or_insert_with(crate::screen::authorized);
        let enabled = self.ready && !self.busy;
        ScrollArea::vertical().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                if self.region.is_none() {
                    self.mascot.show(ui, 72., self.prefs.reduced);
                    ui.label(label("Review a screen region", 21., TEXT).strong());
                }
                ui.label(label("Only Send shares the preview with the remote service.", 14., DIM));
                ui.add_space(6.);
                if let Some((_, tex)) = &self.region {
                    ui.add(
                        Image::new(tex)
                            .max_size(vec2(ui.available_width(), 195.))
                            .corner_radius(8),
                    );
                    if ui.add_enabled(!self.busy, button("Discard preview")).clicked() {
                        self.region = None
                    }
                }
                if allowed {
                    if ui.add_enabled(enabled, button("Select region")).clicked() {
                        self.action(Action::Capture)
                    }
                } else if self.region.is_none() {
                    ui.label(label("Screen Recording access is off", 15., ACCENT).strong());
                    ui.label(label("Enable Kepler-362c in Privacy & Security. If missing, use + to add the app. Reopen Kepler if macOS asks.", 14., DIM));
                    if ui.add(button("Open Screen Recording settings")).clicked()
                        && let Err(e) = crate::screen::settings() {
                            self.notice = e.to_string();
                            self.error = true;
                        }
                    if ui.link("Check access again").clicked() {
                        self.screen_access = None;
                    }
                }
                ui.add_space(4.);
                ui.label(label(
                    &format!("Copy an area with {}.", crate::platform::SCREENSHOT_KEYS),
                    14.,
                    DIM,
                ));
                if ui.add_enabled(enabled, button("Paste screenshot")).clicked() {
                    self.action(Action::PasteImage)
                }
            });
        });
    }

    fn settings(&mut self, ui: &mut Ui) {
        ScrollArea::vertical().show(ui, |ui| {
            ui.horizontal(|ui| {
                self.mascot.show(ui, 64., self.prefs.reduced);
                ui.label(label("Settings", 22., TEXT).strong());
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
                ui.label(label("Connection", 16., TEXT).strong());
                ui.label(label("Kepler-362c   ·   Prototype   ·   English", 13., DIM));
                let privacy = concat!(
                    "Messages, recent history and the selected source go to the remote service. ",
                    "Local actions stay out of chat requests."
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
                    if ui.add(button("Test connection")).clicked() {
                        self.action(Action::Status)
                    }
                    if ui.add(button("Remove key")).clicked() {
                        self.action(Action::Forget)
                    }
                });
            });
            ui.add_space(6.);
            card().show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(label("Reactions", 16., TEXT).strong());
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
impl eframe::App for Desktop {
    fn clear_color(&self, _: &Visuals) -> [f32; 4] {
        [0.; 4]
    }
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.events(ctx);
        if self.companion.draw(
            ctx,
            &self.mascot,
            self.prefs.reduced,
            !self.ready && !self.error,
        ) {
            self.tab = Tab::Settings;
        }
        if let Some(view) = self.companion.panel() {
            ctx.show_viewport_immediate(ViewportId::from_hash_of("panel"), view, |ctx, _| {
                if self.companion.focus {
                    self.screen_access = None;
                    self.confirm = None;
                    self.companion.focus = false;
                    self.focus = true;
                    if self.reset.is_some() {
                        self.reset = Some(Instant::now() + Duration::from_secs(3));
                    }
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                if ctx.input(|i| {
                    i.viewport().close_requested()
                        || i.key_pressed(Key::Escape)
                        || (i.modifiers.command && i.key_pressed(Key::W))
                }) {
                    self.companion.collapse(ctx);
                }
                self.panel(ctx);
            });
        }
    }
}

impl Desktop {
    fn panel(&mut self, ctx: &Context) {
        self.header(ctx);
        if self.tab != Tab::Talk {
            self.confirm = None;
        }
        if self.tab == Tab::Screen
            && ctx.input(|i| i.events.contains(&eframe::egui::Event::WindowFocused(true)))
        {
            self.screen_access = None;
        }
        if self.tab != Tab::Settings {
            self.composer(ctx)
        }
        if !self.notice.is_empty() {
            TopBottomPanel::bottom("note")
                .frame(Frame::new().fill(SURFACE).inner_margin(12))
                .show(ctx, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(label(
                            &self.notice,
                            14.,
                            if self.error { ACCENT } else { GREEN },
                        ));
                        if self.ready && icon(ui, "×", "Dismiss") {
                            self.notice.clear();
                            self.error = false;
                        }
                    });
                });
        }
        CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(BG)
                    .inner_margin(Margin::symmetric(20, 12)),
            )
            .show(ctx, |ui| match self.tab {
                Tab::Talk => self.talk(ui),
                Tab::Screen => self.screen(ui),
                Tab::Settings => self.settings(ui),
            });
    }
}

#[test]
fn panel_gates_capture_and_previews_local_actions() {
    // Render only the app's own widgets, without calling the macOS capture APIs.
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut desktop = Desktop::new(&ctx, tmp.path().to_owned());
    desktop.ready = true;
    desktop.prefs.sound = false;
    let render = |app: &mut Desktop| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(500., 660.))),
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| app.panel(ctx));
        output
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                epaint::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    desktop.tab = Tab::Screen;
    for allowed in [false, true, false] {
        desktop.screen_access = Some(allowed);
        let text = render(&mut desktop);
        assert!(text.contains("Paste screenshot"), "{text}");
        assert_eq!(text.contains("Select region"), allowed, "{text}");
        assert_eq!(text.contains("Open Screen Recording settings"), !allowed);
    }
    desktop.tab = Tab::Talk;
    let (app, other) = if cfg!(windows) {
        ("Paint", "PC")
    } else {
        ("Safari", "Mac")
    };
    desktop.draft = format!("Por favor, abra o {app}");
    desktop.send();
    let text = render(&mut desktop);
    assert!(
        text.contains(&format!("Open {app} on this {other}?")) && text.contains("Confirm"),
        "{text}"
    );
    assert!(!desktop.busy && desktop.history.is_empty());
    let target = if cfg!(windows) {
        "Microsoft.Paint"
    } else {
        "Safari.app"
    };
    assert!(text.contains(target), "{text}");
    desktop.draft = format!("Não abra o {app}");
    render(&mut desktop);
    assert!(desktop.confirm.is_none());
    desktop.draft = "Execute uptime no Terminal".into();
    desktop.send();
    let text = render(&mut desktop);
    let uptime = crate::utilities::Utility::find("uptime").unwrap().command();
    let shown = text.replace('\n', " ");
    assert!(shown.contains("in a new Terminal window?"), "{text}");
    assert!(shown.contains(&uptime[..12]), "{text}");
    assert!(!desktop.busy && desktop.history.is_empty());
}

#[test]
fn project_confirmation_runs_through_talk() {
    use eframe::egui::Event as Input;
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = Desktop::new(&ctx, tmp.path().to_owned());
    let wait = |app: &mut Desktop| {
        let start = Instant::now();
        while !app.ready || app.busy {
            app.events(&ctx);
            assert!(!app.error, "{}", app.notice);
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(12));
        }
    };
    wait(&mut app);
    app.prefs.sound = false;
    let render = |app: &mut Desktop, events| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(500., 660.))),
            events,
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| app.panel(ctx));
        output.shapes.into_iter().find_map(|s| match s.shape {
            epaint::Shape::Text(t)
                if t.galley.text() == "Check Mac only" || t.galley.text() == "Check PC only" =>
            {
                Some(t.visual_bounding_rect().center())
            }
            _ => None,
        })
    };
    app.draft = "Configure the artex project in my computer".into();
    app.send();
    assert!(app.confirm.is_some() && !app.busy && app.history.is_empty());
    render(&mut app, vec![]);
    let pos = render(&mut app, vec![]).unwrap();
    for pressed in [true, false] {
        render(
            &mut app,
            vec![
                Input::PointerMoved(pos),
                Input::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
    }
    assert!(app.busy && app.confirm.is_none());
    wait(&mut app);
    let output = &app.history.last().unwrap().content;
    let (version, disk, only) = if cfg!(windows) {
        ("BuildNumber", "FreeGB", "PC only")
    } else {
        ("ProductVersion", "/bin/df", "Mac only")
    };
    assert!(
        output.contains(version) && output.contains(disk) && output.contains(only),
        "{output}"
    );
}

#[test]
fn preview_blocks_local_commands_and_preserves_pending_question() {
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = Desktop::new(&ctx, tmp.path().into());
    app.ready = true;
    let file = crate::attachment::Source::Data("demo.txt", "text/plain", b"sample".to_vec())
        .load()
        .unwrap()
        .file;
    app.attachment = Some((file, None));
    app.draft = "Open Calculator".into();
    app.send();
    assert!(
        app.error
            && app.attachment.is_some()
            && app.confirm.is_none()
            && !app.busy
            && app.history.is_empty()
    );
    assert_eq!(app.draft, "Open Calculator");
}
