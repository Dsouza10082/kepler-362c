use crate::{
    agent::MAX_TEXT,
    companion::{Companion, QUESTION},
    desktop,
    mascot::{MOODS, Mascot, Mood},
    memory::Source,
    platform::{
        COMPUTER, FILES, PASTE_KEYS, SCREENSHOT_KEYS, STOP_KEYS, SYSTEM, TRASH, VOICE_KEYS,
    },
    shell,
    steps::{self, Part, Step},
    suggestion,
    voice::{self, Phase, Voice},
    worker::{Action, Event, Language, Message, Preferences, Worker},
};
use eframe::egui::*;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::atomic::Ordering,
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
const RED: Color32 = Color32::from_rgb(240, 120, 120);
/// A click meant for something else must not land on a button that just appeared.
const SETTLE: Duration = Duration::from_millis(600);

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Talk,
    Screen,
    Settings,
}

pub struct Desktop {
    companion: Companion,
    worker: Worker,
    mascot: Mascot,
    voice: Voice,
    prefs: Preferences,
    tab: Tab,
    ready: bool,
    busy: bool,
    draft: String,
    sources: Vec<Source>,
    show_sources: bool,
    next_step: Option<String>,
    portuguese: bool,
    key: String,
    history: Vec<ChatMessage>,
    markdown: egui_commonmark::CommonMarkCache,
    attachment: Option<(crate::attachment::Attachment, Option<TextureHandle>)>,
    sending_file: Option<(String, crate::attachment::Attachment)>,
    pending: VecDeque<Message>,
    /// How many messages at the end of the queue wait for Continue, because Stop was used.
    held: usize,
    running_turn: bool,
    /// The answer to the request that runs is read aloud, because it was said.
    spoken_turn: bool,
    /// When the question on the screen appeared.
    asked: Option<Instant>,
    expand_queue: bool,
    /// A row was just opened or closed, so the chat must not jump to its end.
    toggled: bool,
    /// Show the end of the chat again, because the user sent something.
    to_end: bool,
    preparing: bool,
    paste_handled: bool,
    partial: String,
    notice: String,
    error: bool,
    screen_access: Option<bool>,
    region: Option<(Vec<u8>, TextureHandle)>,
    /// The tab with a file in sight when the user chose the microphone.
    seen: Option<Tab>,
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

/// The button that opens the microphone. Its ring follows the voice.
fn microphone(ui: &mut Ui, phase: Phase, level: f32, enabled: bool) -> Response {
    let (_, rect) = ui.allocate_space(Vec2::splat(38.));
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui.interact(rect, Id::new("microphone"), sense);
    let (center, painter) = (rect.center(), ui.painter());
    let (fill, ink) = match phase {
        Phase::Listening => (ACCENT, BG),
        _ if !enabled => (SURFACE, Color32::from_gray(95)),
        _ if response.hovered() => (Color32::from_gray(60), TEXT),
        _ => (Color32::from_gray(44), TEXT),
    };
    if phase == Phase::Listening {
        painter.circle_filled(center, 15. + 4. * level, ACCENT.gamma_multiply(0.4));
    }
    painter.circle_filled(center, 15., fill);
    let body = Rect::from_center_size(center - vec2(0., 3.), vec2(6.5, 11.));
    painter.rect_filled(body, 3, ink);
    let cradle = (0..=12).map(|i| {
        let angle = std::f32::consts::PI * i as f32 / 12.;
        center + vec2(-6. * angle.cos(), 6. * angle.sin() - 1.5)
    });
    let stroke = Stroke::new(1.5_f32, ink);
    painter.add(Shape::line(cradle.collect(), stroke));
    painter.line_segment([center + vec2(0., 4.5), center + vec2(0., 8.)], stroke);
    response
}

/// Output of a program, or the lines of a change. Every line can be reached and selected.
fn listing(ui: &mut Ui, id: Id, text: &str, height: f32, color: impl Fn(&str) -> Color32) {
    let lines: Vec<_> = text.lines().collect();
    let row = ui.fonts_mut(|f| f.row_height(&FontId::monospace(12.5)));
    Frame::new()
        .fill(Color32::from_gray(8))
        .stroke(Stroke::new(1_f32, EDGE))
        .corner_radius(8)
        .inner_margin(8)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.;
            // Always show a bar when part of the text is out of sight.
            ui.spacing_mut().scroll = style::ScrollStyle {
                bar_width: 6.,
                ..style::ScrollStyle::solid()
            };
            ScrollArea::both()
                .id_salt(id)
                .max_height(height)
                // Inside another scroll area it would get only the room that is left there.
                .min_scrolled_height(height)
                .auto_shrink([false, true])
                .show_rows(ui, row, lines.len(), |ui, range| {
                    for line in &lines[range] {
                        let text = label(&line.replace('\t', "    "), 12.5, color(line));
                        ui.add(Label::new(text.monospace()).extend().selectable(true));
                    }
                });
        });
}

/// A path that starts at the home folder, which leaves room for the rest of it.
fn short(path: &str) -> String {
    match crate::platform::home().and_then(|home| Path::new(path).strip_prefix(home).ok()) {
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.to_owned(),
    }
}

/// One step of the agent as a row. A click shows all of it in the next frame, and returns true.
fn step_row(ui: &mut Ui, id: Id, step: &Step<'_>, live: bool) -> bool {
    let open = ui.data(|d| d.get_temp(id)).unwrap_or(false);
    let first = step.body.lines().next().unwrap_or_default();
    let name = first
        .rsplit(std::path::is_separator)
        .next()
        .unwrap_or(first);
    let title = match step.kind {
        "run" if step.body.lines().nth(1).is_some() => format!("{first} …"),
        "run" => first.to_owned(),
        "edit" => format!("Edit {name}"),
        "write" => format!("Write {name}"),
        _ => format!("Learn {}", short(first)),
    };
    let (mark, color) = match step.status {
        None => ("·", DIM),
        Some(_) if step.ok => ("✔", GREEN),
        Some(_) => ("✖", RED),
    };
    let header = ui
        .scope(|ui| {
            Frame::new()
                .fill(SURFACE)
                .corner_radius(8)
                .inner_margin(Margin::symmetric(9, 5))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        if live && step.status.is_none() {
                            ui.add(Spinner::new().size(13.));
                        } else {
                            ui.add(Label::new(label(mark, 13., color)).selectable(false));
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let status = match step.status {
                                Some(status) => status,
                                None if live => "running",
                                None => "not finished",
                            };
                            ui.add(Label::new(label(status, 12., DIM)).selectable(false));
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let text = label(&title, 13., TEXT).monospace();
                                ui.add(Label::new(text).truncate().selectable(false));
                            });
                        });
                    });
                });
        })
        .response
        .interact(Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    if header.clicked() {
        ui.data_mut(|d| d.insert_temp(id, !open));
    }
    if open {
        let change = matches!(step.kind, "edit" | "write");
        // A command is always shown exactly as it ran.
        let body = match step.kind {
            "run" => step.body.to_owned(),
            _ => step.body.replacen(first, &short(first), 1),
        };
        listing(ui, id.with("body"), &body, 180., |line| {
            match line.as_bytes() {
                [b'+', ..] if change => GREEN,
                [b'-', ..] if change => RED,
                _ => TEXT,
            }
        });
        if !step.output.is_empty() {
            listing(ui, id.with("output"), step.output, 240., |_| DIM);
        }
    }
    header.clicked()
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
            companion: Companion::default(),
            voice: Voice::start(ctx, &root),
            worker: Worker::start(ctx.clone(), root),
            mascot: Mascot::new(ctx),
            prefs: Preferences::default(),
            tab: Tab::Talk,
            ready: false,
            busy: false,
            draft: String::new(),
            sources: vec![],
            show_sources: false,
            next_step: None,
            portuguese: false,
            key: String::new(),
            history: vec![],
            markdown: Default::default(),
            attachment: None,
            sending_file: None,
            pending: Default::default(),
            held: 0,
            running_turn: false,
            spoken_turn: false,
            asked: None,
            expand_queue: false,
            toggled: false,
            to_end: false,
            preparing: false,
            paste_handled: false,
            partial: String::new(),
            notice: String::new(),
            error: false,
            screen_access: None,
            region: None,
            seen: None,
            focus: true,
            reset: None,
        }
    }

    fn mood(&mut self, mood: Mood) {
        // An open microphone hears the sounds of the mascot. The one of rest tells nothing new.
        let open = matches!(self.voice.phase(), Phase::Opening | Phase::Listening);
        let rest = mood == Mood::Idle && (self.prefs.wake || self.voice.speaking());
        let volume = if open || rest { 0. } else { self.prefs.level() };
        self.mascot.change(mood, volume, false);
        self.reset =
            (!self.busy && mood != Mood::Idle).then(|| Instant::now() + Duration::from_secs(3));
    }

    fn events(&mut self, ctx: &Context) {
        while let Ok(event) = self.worker.rx.try_recv() {
            if let Event::Piece(p) = event {
                match p.strip_prefix('\0') {
                    Some(all) => self.partial = all.to_owned(),
                    None => self.partial.push_str(&p),
                }
                continue;
            }
            if let Event::Sources(list) = event {
                self.sources = list;
                continue;
            }
            if let Event::SettingsError(message) = event {
                self.error = true;
                self.notice = message;
                continue;
            }
            if let Event::Preview(result) = event {
                self.preparing = false;
                match result {
                    Ok(preview) => {
                        let texture = preview
                            .thumbnail
                            .map(|img| ctx.load_texture("attachment", img, TextureOptions::LINEAR));
                        self.attachment = Some((preview.file, texture));
                        self.focus = true;
                    }
                    Err(e) => {
                        self.error = true;
                        self.notice = e.to_string();
                    }
                }
                continue;
            }
            let finished = std::mem::take(&mut self.running_turn);
            let spoken = std::mem::take(&mut self.spoken_turn);
            self.busy = false;
            self.partial.clear();
            self.error = false;
            match event {
                Event::Ready(history, p, step) => {
                    self.history = history;
                    self.refresh_suggestion(step);
                    self.prefs = p;
                    self.tune();
                    self.ready = true;
                    self.advance();
                }
                Event::New => {
                    // Messages that wait belong to the chat and the folder that end here.
                    self.pending.clear();
                    self.held = 0;
                    self.voice.cancel();
                    self.voice.hush();
                    self.history.clear();
                    self.refresh_suggestion(None);
                    self.attachment = None;
                    self.sending_file = None;
                    self.markdown = Default::default();
                    self.draft.clear();
                    self.region = None;
                    self.tab = Tab::Talk;
                    self.focus = true;
                    self.mood(Mood::Idle)
                }
                Event::Piece(_)
                | Event::Sources(_)
                | Event::SettingsError(_)
                | Event::Preview(_) => unreachable!(),
                Event::Answer(text, step) => {
                    self.sending_file = None;
                    let mood = if text.starts_with("Local review of ") {
                        if !text.contains("\n0 failed") {
                            Mood::Intrusion
                        } else if !text.contains("· 0 SSH") {
                            Mood::Finding
                        } else {
                            Mood::Done
                        }
                    } else if text.trim_end().ends_with("Stopped.") {
                        Mood::Idle
                    } else if steps::words(&text).contains("I could not finish this.") {
                        Mood::Alert
                    } else {
                        Mood::Done
                    };
                    let read = spoken && self.prefs.speak && mood != Mood::Idle;
                    if read
                        && self.voice.phase() == Phase::Idle
                        && let Some(Part::Text(words)) = steps::parts(&text).last()
                    {
                        self.voice.say(words);
                    }
                    self.history.push(ChatMessage {
                        role: ChatRole::Assistant,
                        content: text,
                    });
                    self.refresh_suggestion(step);
                    self.mood(mood);
                    self.focus = true;
                }
                Event::Note(t) => {
                    self.notice = t;
                    self.mood(Mood::Done)
                }
                Event::Error(t) | Event::Fatal(t) => {
                    if finished {
                        if let Some((original, file)) = self.sending_file.take()
                            && self.draft.is_empty()
                            && self.attachment.is_none()
                            && !self.preparing
                            && self.pending.is_empty()
                            && self.tab == Tab::Talk
                        {
                            self.draft = original;
                            self.attachment = Some((file, None));
                        }
                        self.history.push(ChatMessage {
                            role: ChatRole::Assistant,
                            content: format!("Request failed. {t}"),
                        });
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
            }
            // Something said during a connection test or a capture waits for its end.
            self.advance();
        }
        self.heard();
        self.follow();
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

    /// What the user said, or why it did not work.
    fn heard(&mut self) {
        while let Ok(event) = self.voice.events.try_recv() {
            self.notice.clear();
            self.error = false;
            match event {
                voice::Event::Said { text, button, held } => self.spoken(text, button, held),
                voice::Event::Failed(message) => {
                    self.notice = message;
                    self.error = true;
                    if !self.busy {
                        self.mood(Mood::Alert);
                    }
                }
                voice::Event::Mute(message) => {
                    self.notice = message;
                    self.error = true;
                }
            }
        }
        self.voice.busy(self.busy || !self.ready);
    }

    fn spoken(&mut self, mut text: String, button: bool, held: bool) {
        if voice::stops(&text) {
            // The request can end before the word arrives, and the word must not start another.
            if self.running_turn {
                self.halt();
            }
            return;
        }
        // The file belongs to the words in the editor, when there are any. One that was not in
        // sight when the user started to speak, as with the shortcut, stays too.
        let seen = self.seen.take();
        let seen = seen.filter(|_| button && self.draft.trim().is_empty());
        let file = seen.and_then(|tab| self.take_file(tab));
        if file.is_some() {
            self.tab = Tab::Talk;
            // The log would leave this computer with any other words.
            if desktop::logs(&text).is_none() && desktop::reviews(&text) {
                text = desktop::LOGS.into();
            }
        }
        let message = Message {
            text,
            file,
            effort: self.prefs.effort,
            spoken: true,
        };
        if held {
            self.pending.push_back(message);
            self.held += 1;
        } else {
            self.enqueue(message);
        }
    }

    /// Give the voice its settings.
    fn tune(&self) {
        self.voice.configure(self.prefs.language, self.prefs.wake);
    }

    /// A word about the voice for the mascot and the header.
    fn voice_status(&self) -> Option<&'static str> {
        match self.voice.phase() {
            Phase::Opening => Some("Microphone"),
            Phase::Listening => Some("Listening"),
            Phase::Understanding => Some(Mood::Analysis.label()),
            Phase::Idle => self.voice.speaking().then_some("Speaking"),
        }
    }

    /// Show what the agent does now. Only a question makes a sound, because steps are many.
    fn follow(&mut self) {
        if self.worker.control.question.lock().unwrap().is_some() {
            self.asked.get_or_insert_with(Instant::now);
        } else {
            self.asked = None;
        }
        if !self.running_turn {
            return;
        }
        let step = steps::parts(&self.partial).pop();
        let runs = matches!(step, Some(Part::Step(step)) if step.status.is_none());
        let (mood, level) = match self.asked {
            Some(_) => (Mood::Alert, self.prefs.level()),
            None if runs => (Mood::Working, 0.),
            None => (Mood::Analysis, 0.),
        };
        if mood != self.mascot.mood {
            self.mascot.change(mood, level, false);
        }
    }

    fn refresh_suggestion(&mut self, step: Option<String>) {
        let project = self
            .sources
            .iter()
            .any(|source| source.selected && source.title.starts_with(crate::local::LABEL));
        self.portuguese = suggestion::portuguese(&self.history);
        self.next_step = suggestion::follow_up(&self.history, step, project);
    }

    fn can_compose(&self) -> bool {
        self.ready && (!self.busy || self.running_turn) && !self.preparing
    }

    fn enqueue(&mut self, message: Message) {
        // A correction after Stop goes before the messages that wait.
        let at = self.pending.len() - self.held;
        self.pending.insert(at, message);
        self.focus = true;
        self.show_sources = false;
        self.advance();
    }

    fn advance(&mut self) {
        if self.busy || !self.ready || self.pending.len() <= self.held {
            return;
        }
        let Some(message) = self.pending.pop_front() else {
            return;
        };
        let content = match &message.file {
            Some(file) => {
                if !file.is_screen() {
                    self.sending_file = Some((message.text.clone(), file.clone()));
                }
                file.message(message.text.trim())
            }
            None => message.text.clone(),
        };
        self.history.push(ChatMessage {
            role: ChatRole::User,
            content,
        });
        self.next_step = None;
        self.running_turn = true;
        // The answer to a log review stays here, so the service cannot read it.
        self.spoken_turn = message.spoken && desktop::logs(&message.text).is_none();
        self.to_end = true;
        let control = &self.worker.control;
        control.spoken.store(message.spoken, Ordering::Relaxed);
        control.stop.clear();
        self.action(Action::Send(message));
    }

    /// End the current request. Messages that wait stay in the queue until Continue.
    fn halt(&mut self) {
        self.voice.hush();
        self.voice.hold();
        self.worker.control.stop.request();
        self.held = self.pending.len();
    }

    fn working(&mut self, ui: &mut Ui) {
        if !self.running_turn {
            return;
        }
        let stopping = self.worker.control.stop.requested();
        ui.horizontal(|ui| {
            ui.spinner();
            let text = match self.mascot.mood {
                _ if stopping => "Stopping…",
                Mood::Alert => "Waiting for your answer",
                Mood::Working => "Running",
                _ => "Thinking",
            };
            ui.label(label(text, 13., ACCENT));
            let hover = format!("End this request · {STOP_KEYS}");
            if !stopping && ui.small_button("Stop").on_hover_text(hover).clicked() {
                self.halt();
            }
        });
    }

    /// What the microphone or the voice does now, with a way to end it.
    fn voice_row(&mut self, ui: &mut Ui) {
        let phase = self.voice.phase();
        let listening;
        let (text, end) = match phase {
            Phase::Opening => ("Opening the microphone…", "Cancel"),
            Phase::Listening => {
                let language = self.prefs.language.label();
                listening = format!("Listening in {language}. A pause sends it.");
                (listening.as_str(), "Cancel")
            }
            Phase::Understanding => ("Writing down what you said…", "Cancel"),
            Phase::Idle if self.voice.speaking() => ("Reading the answer aloud", "Silence"),
            Phase::Idle => return,
        };
        ui.horizontal(|ui| {
            ui.label(label(text, 13., ACCENT));
            if ui.small_button(end).clicked() {
                self.voice.cancel();
                self.voice.hush();
            }
        });
    }

    /// The rare command that cannot be undone, in full. Only a click answers.
    fn question(&mut self, ctx: &Context) {
        let slot = self.worker.control.question.clone();
        let mut slot = slot.lock().unwrap();
        let Some(question) = slot.as_ref() else {
            return;
        };
        let shown = self.asked.get_or_insert_with(Instant::now).elapsed();
        if let Some(rest) = SETTLE.checked_sub(shown) {
            ctx.request_repaint_after(rest);
        }
        let mut answer = None;
        // The buttons stay in sight, also in a small window and with more than one reason.
        let more = question.reason.lines().count().saturating_sub(1) as f32 * 40.;
        let height = (ctx.available_rect().height() - 130. - more).clamp(40., 170.);
        TopBottomPanel::bottom("question")
            .show_separator_line(false)
            .frame(
                Frame::new()
                    .fill(SURFACE)
                    .inner_margin(Margin::symmetric(18, 12)),
            )
            .show(ctx, |ui| {
                ui.label(label(&question.reason, 15., ACCENT).strong());
                let id = Id::new(("question", &question.command));
                let command = shell::reveal(&question.command);
                listing(ui, id, &command, height, |_| TEXT);
                ui.horizontal(|ui| {
                    for (name, value) in [("Run", true), ("Skip", false)] {
                        if ui.add_enabled(shown >= SETTLE, button(name)).clicked() {
                            answer = Some(value);
                        }
                    }
                    let text = "You can turn this question off in Settings.";
                    ui.add(Label::new(label(text, 12., DIM)).wrap());
                });
            });
        if let Some(answer) = answer
            && let Some(question) = slot.take()
        {
            let _ = question.reply.send(answer);
            self.asked = None;
            self.focus = true;
        }
    }

    fn queued(&mut self, ui: &mut Ui) {
        let Some(first) = self.pending.front() else {
            self.expand_queue = false;
            return;
        };
        let line = |message: &Message| {
            let text = message.text.lines().next().unwrap_or_default();
            match &message.file {
                Some(file) => format!("{} · {text}", file.name),
                None => text.to_owned(),
            }
        };
        let mut resume = false;
        ui.horizontal(|ui| {
            let state = if self.held > 0 { "Paused" } else { "Queued" };
            ui.label(label(
                &format!("{state} · {}", self.pending.len()),
                13.,
                ACCENT,
            ));
            resume = self.held > 0 && ui.small_button("Continue").clicked();
            if ui
                .small_button(if self.expand_queue { "Hide" } else { "Review" })
                .clicked()
            {
                self.expand_queue = !self.expand_queue;
            }
            if !self.expand_queue {
                ui.add(Label::new(label(&line(first), 13., DIM)).truncate());
            }
        });
        let mut remove = None;
        if self.expand_queue {
            ScrollArea::vertical()
                .id_salt("pending")
                .max_height(90.)
                .show(ui, |ui| {
                    for (idx, message) in self.pending.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if ui
                                .small_button("×")
                                .on_hover_text("Remove from queue")
                                .clicked()
                            {
                                remove = Some(idx);
                            }
                            let text = format!("{}. {}", idx + 1, line(message));
                            ui.add(Label::new(label(&text, 13., TEXT)).truncate())
                                .on_hover_text(&message.text);
                        });
                    }
                });
        }
        if let Some(idx) = remove {
            if idx >= self.pending.len() - self.held {
                self.held -= 1;
            }
            self.pending.remove(idx);
        }
        if resume {
            self.held = 0;
            self.advance();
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
            Action::Send(_) | Action::Capture | Action::PickWindow(_) | Action::PasteImage => {
                Mood::Analysis
            }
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
                        } else if self.asked.is_some() {
                            "Needs your answer"
                        } else if let Some(status) = self.voice_status() {
                            status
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
                    let free = self.ready && !self.busy && !self.preparing;
                    let new = ui.add_enabled_ui(free, |ui| icon(ui, "+", "New chat"));
                    if new.inner {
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
                            self.show_sources = false;
                            self.tab = tab;
                            self.focus = true;
                        }
                    }
                    if self.tab == Tab::Talk
                        && let Some(folder) = self.worker.control.folder()
                    {
                        let name = folder.file_name().unwrap_or_default().to_string_lossy();
                        let title = format!("Folder  ·  {name}");
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled(!self.busy, Button::new("×").small())
                                .on_hover_text("Go back to the home folder")
                                .clicked()
                            {
                                self.worker.control.enter(None);
                            }
                            ui.add(Label::new(label(&title, 13., DIM)).truncate())
                                .on_hover_text(short(&folder.display().to_string()));
                        });
                    }
                });
            });
    }

    fn start_paste(&mut self, ctx: &Context, button: bool) {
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

    fn send(&mut self) {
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
    fn take_file(&mut self, tab: Tab) -> Option<crate::attachment::Attachment> {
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
    fn request(&mut self, text: String) {
        let message = Message {
            text,
            file: None,
            effort: self.prefs.effort,
            spoken: false,
        };
        self.enqueue(message);
    }

    fn pick(&mut self, message: &str) -> Option<PathBuf> {
        crate::project::choose_folder(message).unwrap_or_else(|e| {
            self.notice = e.to_string();
            self.error = true;
            None
        })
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
    fn reference(&mut self, ui: &mut Ui) {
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

    fn talk(&mut self, ui: &mut Ui) {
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
    fn end_of_draft(&mut self, ctx: &Context) {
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

    fn screen(&mut self, ui: &mut Ui) {
        let allowed = *self
            .screen_access
            .get_or_insert_with(crate::screen::authorized);
        let enabled = self.ready && !self.busy;
        ScrollArea::vertical().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                if self.region.is_none() {
                    self.mascot.show(ui, 72., self.prefs.reduced);
                    ui.label(label("Review a screenshot", 21., TEXT).strong());
                }
                ui.label(label("The preview goes to the remote service with the question you send here, or speak while the editor is empty.", 14., DIM));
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
                if crate::screen::picker_available() && ui.add_enabled(enabled, button("Choose window")).clicked() {
                    match crate::screen::WindowSelection::present() {
                        Ok(selection) => self.action(Action::PickWindow(selection)),
                        Err(e) => {
                            self.notice = e.to_string();
                            self.error = true;
                        }
                    }
                }
                if allowed {
                    if ui.add_enabled(enabled, button("Select region")).clicked() {
                        self.action(Action::Capture)
                    }
                } else if self.region.is_none() {
                    ui.collapsing("Region capture options", |ui| {
                        ui.label(label("macOS hasn't confirmed direct region access for this build. You can still paste a screenshot.", 14., DIM));
                        if ui.link("Check access again").clicked() {
                            self.screen_access = None;
                        }
                        if ui.link("Open Screen Recording settings").clicked()
                            && let Err(e) = crate::screen::settings() {
                                self.notice = e.to_string();
                                self.error = true;
                            }
                    });
                }
                ui.add_space(4.);
                ui.label(label(
                    &format!("Copy an area with {SCREENSHOT_KEYS}."),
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
        let wake = format!("Listen for “{}”", voice::NAME);
        changed |= ui.checkbox(&mut self.prefs.wake, wake).changed();
        let about = format!(
            "The microphone stays open while the screen is not locked, and each sentence said near \
             this {COMPUTER} goes to the remote service to look for the name. “{0}, how much disk space \
             is free?” sends the request. “{0}” alone waits for it.",
            voice::NAME
        );
        ui.label(label(&about, 13., DIM));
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

impl eframe::App for Desktop {
    fn clear_color(&self, _: &Visuals) -> [f32; 4] {
        [0.; 4]
    }
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.events(ctx);
        let status = if !self.ready && !self.error {
            Some("Starting")
        } else {
            self.asked.map(|_| QUESTION).or_else(|| self.voice_status())
        };
        if self
            .companion
            .draw(ctx, &self.mascot, self.prefs.reduced, status)
        {
            self.tab = Tab::Settings;
        }
        if let Some(view) = self.companion.panel() {
            ctx.show_viewport_immediate(ViewportId::from_hash_of("panel"), view, |ctx, _| {
                if self.companion.focus {
                    self.screen_access = None;
                    self.companion.focus = false;
                    self.focus = true;
                    if self.reset.is_some() {
                        self.reset = Some(Instant::now() + Duration::from_secs(3));
                    }
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                if self.voice.phase() != Phase::Idle
                    && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
                {
                    self.voice.cancel();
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
        // Also in Settings, which has no Stop button.
        let key = KeyboardShortcut::new(Modifiers::COMMAND, Key::Period);
        if self.running_turn
            && !self.worker.control.stop.requested()
            && ctx.input_mut(|i| i.consume_shortcut(&key))
        {
            self.halt();
        }
        self.header(ctx);
        if self.tab == Tab::Screen
            && ctx.input(|i| i.events.contains(&eframe::egui::Event::WindowFocused(true)))
        {
            self.screen_access = None;
        }
        if self.tab != Tab::Settings {
            self.composer(ctx)
        }
        self.question(ctx);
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

#[cfg(test)]
use crate::fake::{Fake, Say, either, run, text};
#[cfg(test)]
use eframe::egui::Event as Input;

/// The panel with a scripted service, drawn without a window.
#[cfg(test)]
struct Probe {
    ctx: Context,
    app: Desktop,
    fake: Fake,
    folder: PathBuf,
    size: Vec2,
    data: tempfile::TempDir,
}

#[cfg(test)]
impl Probe {
    fn new(script: Vec<Say>) -> Self {
        let data = tempfile::tempdir().unwrap();
        let fake = Fake::start(data.path(), 11008, script);
        let folder = crate::platform::canonical(data.path())
            .unwrap()
            .join("my app");
        std::fs::create_dir(&folder).unwrap();
        let ctx = Context::default();
        let app = Desktop::new(&ctx, data.path().to_owned());
        let mut probe = Self {
            ctx,
            app,
            fake,
            folder: folder.clone(),
            size: vec2(500., 660.),
            data,
        };
        probe.until("ready", |app| app.ready);
        probe.app.prefs.sound = false;
        probe.app.worker.control.enter(Some(folder));
        probe
    }

    fn until(&mut self, what: &str, done: impl Fn(&Desktop) -> bool) {
        let start = Instant::now();
        while !done(&self.app) {
            self.app.events(&self.ctx);
            // One request can start PowerShell twelve times, while other tests start it too.
            assert!(
                start.elapsed() < Duration::from_secs(if cfg!(windows) { 120 } else { 30 }),
                "{what}: {}",
                self.app.notice
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn finish(&mut self) {
        self.until("finished", |app| !app.busy);
    }

    fn draw(&mut self, events: Vec<Input>) -> Vec<(String, Rect)> {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            events,
            ..Default::default()
        };
        let app = &mut self.app;
        let output = self.ctx.run(input, |ctx| app.panel(ctx));
        let shapes = output.shapes.into_iter();
        shapes
            .filter_map(|s| match s.shape {
                epaint::Shape::Text(t) => {
                    Some((t.galley.text().to_owned(), t.visual_bounding_rect()))
                }
                _ => None,
            })
            .collect()
    }

    /// What is on the screen after the layout settled.
    fn settled(&mut self) -> Vec<(String, Rect)> {
        self.draw(vec![]);
        self.draw(vec![]);
        self.draw(vec![])
    }

    fn texts(&mut self) -> Vec<String> {
        self.settled().into_iter().map(|(text, _)| text).collect()
    }

    fn shows(&mut self, wanted: &str) -> bool {
        self.texts().iter().any(|text| text.contains(wanted))
    }

    fn click(&mut self, name: &str) {
        let texts = self.settled();
        let Some((_, rect)) = texts.iter().find(|(text, _)| text == name) else {
            panic!("{name}: {texts:?}")
        };
        let pos = rect.center();
        for pressed in [true, false] {
            self.draw(vec![
                Input::PointerMoved(pos),
                Input::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }
    }

    fn send(&mut self, text: &str) {
        self.app.draft = text.into();
        self.app.send();
        assert!(self.app.draft.is_empty());
    }

    fn last(&self) -> &str {
        &self.app.history.last().unwrap().content
    }
}

#[cfg(test)]
fn enter(modifiers: Modifiers) -> Input {
    Input::Key {
        key: Key::Enter,
        physical_key: Some(Key::Enter),
        pressed: true,
        repeat: false,
        modifiers,
    }
}

#[test]
fn a_request_runs_to_the_end_without_a_click() {
    let mut probe = Probe::new(vec![
        Say::TextAndCall(
            "I will look.",
            "run",
            serde_json::json!({"command":"echo 'first line'\necho 'second line'"}),
        ),
        Say::Calls(vec![(
            "write",
            serde_json::json!({"path":"note.txt","content":"hello"}),
        )]),
        run("cat missing.txt"),
        text("All done.\n[[NEXT]] What else should note.txt have?"),
    ]);
    probe.send("Write a note");
    assert!(probe.app.busy && probe.shows("Thinking") && probe.shows("Stop"));
    probe.finish();
    assert_eq!(
        std::fs::read_to_string(probe.folder.join("note.txt")).unwrap(),
        "hello\n"
    );
    let glyphs = "✔✖·…";
    let font = FontId::proportional(13.);
    assert!(probe.ctx.fonts_mut(|f| f.has_glyphs(&font, glyphs)));
    let texts = probe.texts();
    for wanted in [
        "I will look.",
        "echo 'first line' …",
        "Write note.txt",
        "created · 1 lines",
        "cat missing.txt",
        "✔",
        "✖",
        "All done.",
        "Next  ·  What else should note.txt have?",
        "Folder  ·  my app",
    ] {
        assert!(
            texts.iter().any(|t| t.contains(wanted)),
            "{wanted}: {texts:?}"
        );
    }
    // The details wait for a click, and none of the raw record is on the screen.
    let hidden = |t: &String| t.contains("second line") || t.contains("kepler:");
    assert!(!texts.iter().any(hidden), "{texts:?}");
    probe.click("echo 'first line' …");
    assert!(probe.shows("echo 'second line'") && probe.texts().contains(&"second line".into()));
    probe.click("echo 'first line' …");
    assert!(!probe.shows("echo 'second line'"));
    probe.click("Write note.txt");
    assert!(probe.shows("+ hello"), "{:?}", probe.texts());
}

#[test]
fn a_risky_command_is_shown_in_full_and_waits_for_a_click() {
    let mut command = "git reset --hard".to_owned();
    for i in 0..40 {
        command.push_str(&format!("\necho {i}"));
    }
    let mut probe = Probe::new(vec![
        run(&command),
        text("I left it."),
        run(either(
            "git clean -fd; touch allowed",
            "git clean -fd; Set-Content allowed 1",
        )),
        text("Done."),
    ]);
    let waits = |app: &Desktop| app.asked.is_some();
    probe.send("Clean the project");
    probe.until("question", waits);
    // It is visible in every tab, starts at the top and hides nothing without a bar.
    for tab in [Tab::Settings, Tab::Screen, Tab::Talk] {
        probe.app.tab = tab;
        let texts = probe.texts();
        assert!(texts.iter().any(|t| t.contains("Git may not be able")));
        assert!(texts.contains(&"git reset --hard".into()), "{texts:?}");
        assert!(!texts.contains(&"echo 39".into()));
    }
    assert!(probe.shows("Needs your answer") && probe.shows("Waiting for your answer"));
    // A click that was already on its way does nothing, and Enter never answers. The clock of
    // the card is moved, so a busy computer cannot change the result.
    probe.app.asked = Some(Instant::now() + Duration::from_secs(60));
    probe.click("Run");
    probe.draw(vec![enter(Modifiers::NONE)]);
    assert!(probe.app.worker.control.question.lock().unwrap().is_some());
    probe.app.asked = Some(Instant::now());
    std::thread::sleep(SETTLE);
    probe.click("Skip");
    probe.finish();
    assert!(probe.last().contains("declined by the user"));
    probe.send("Now do it");
    probe.until("question", waits);
    std::thread::sleep(SETTLE);
    probe.click("Run");
    probe.finish();
    assert!(probe.folder.join("allowed").exists() && probe.fake.done());
    // With the option off nothing waits, and the choice is saved.
    probe.app.tab = Tab::Settings;
    probe.click("Ask before an action that cannot be undone");
    assert!(!probe.app.prefs.ask);
    let trusted = either(
        "git clean -fd; touch trusted",
        "git clean -fd; Set-Content trusted 1",
    );
    probe.fake.say([run(trusted), text("Done.")]);
    probe.app.tab = Tab::Talk;
    probe.send("Again");
    probe.finish();
    assert!(probe.folder.join("trusted").exists());
}

#[test]
fn the_question_fits_in_a_small_window() {
    let long = (0..40).map(|i| format!("\necho {i}")).collect::<String>();
    let delete = either("/bin/rm -rf x", "rm.exe -rf x");
    let command = format!("git reset --hard; {delete}; npm publish{long}");
    let mut probe = Probe::new(vec![run(&command), text("I left it.")]);
    probe.size = vec2(410., 480.);
    probe.send("Clean the project");
    for text in ["One", "Two", "Three", "Four"] {
        probe.send(text);
    }
    probe.app.expand_queue = true;
    probe.until("question", |app| app.asked.is_some());
    probe.draw(vec![]);
    let texts = probe.draw(vec![]);
    let place = |wanted: &str| {
        let found = texts.iter().find(|(text, _)| text.contains(wanted));
        found.unwrap_or_else(|| panic!("{wanted}: {texts:?}")).1
    };
    // Every reason, the start of the command and both buttons are above the editor.
    let command = place("git reset --hard; ");
    let editor = place("Tell Kepler what to do").top();
    for reason in [
        "deletes files permanently",
        "discards work",
        "publishes a package",
    ] {
        assert!(place(reason).bottom() <= command.top() + 1., "{reason}");
    }
    for name in ["Run", "Skip"] {
        let button = place(name);
        assert!(
            button.top() > command.bottom() && button.bottom() < editor,
            "{button:?}"
        );
    }
    assert!(command.top() > 99.);
    std::thread::sleep(SETTLE);
    probe.fake.say((0..4).map(|_| text("Hi.")));
    probe.click("Skip");
    probe.until("queue", |app| !app.busy && app.pending.is_empty());
}

#[test]
fn an_opened_row_stays_in_place_and_a_new_message_goes_to_the_end() {
    let count = |i: usize| {
        if cfg!(windows) {
            format!("{i}..{}", i + 60)
        } else {
            format!("seq {i} {}", i + 60)
        }
    };
    let mut script: Vec<_> = (0..12).map(|i| run(&count(i))).collect();
    script.push(text("That was all."));
    let mut probe = Probe::new(script);
    probe.send("Count");
    probe.finish();
    let top = |probe: &mut Probe, wanted: &str| {
        let texts = probe.settled();
        let found = texts.iter().find(|(text, _)| text == wanted);
        found.map(|(_, rect)| rect.top())
    };
    assert!(probe.shows("That was all."));
    let before = top(&mut probe, &count(5)).unwrap();
    probe.click(&count(5));
    let after = top(&mut probe, &count(5)).unwrap();
    assert!((before - after).abs() < 2., "{before} {after}");
    // The output opens to its full height, and not to a slit of four lines.
    let shown = probe.texts();
    assert!((5..14).all(|n| shown.contains(&n.to_string())), "{shown:?}");
    probe.fake.say([text("The newest answer.")]);
    probe.send("Go on");
    probe.finish();
    let end = top(&mut probe, "The newest answer.").unwrap();
    assert!(end > 99. && end < 552., "{end}");
}

#[test]
fn a_text_that_is_too_long_stays_in_the_editor() {
    let mut probe = Probe::new(vec![]);
    probe.app.draft = "a line of a log\n".repeat(1100);
    let draft = probe.app.draft.clone();
    probe.app.send();
    assert!(!probe.app.busy && probe.app.draft == draft && probe.app.history.is_empty());
    assert!(probe.shows("longer than 16 KiB"));
}

#[test]
fn the_editor_says_what_stays_here() {
    let mut probe = Probe::new(vec![]);
    let [done, stays] = ["Done", "Stays"].map(|word| format!("{word} on this {COMPUTER}"));
    let (done, stays) = (done.as_str(), stays.as_str());
    for (draft, status) in [
        ("Mostre a data de hoje", done),
        ("Revise estes logs localmente:\nx", stays),
        ("Leia ~/notas.txt e resuma", "Shift + Enter for a new line"),
        (
            "Abra o projeto e corrija os testes",
            "Shift + Enter for a new line",
        ),
    ] {
        probe.app.draft = draft.into();
        assert!(probe.shows(status), "{draft}: {:?}", probe.texts());
    }
    let file = crate::attachment::Source::Data("a.log", "text/plain", b"ok".to_vec());
    probe.app.attachment = Some((file.load().unwrap().file, None));
    probe.app.draft = desktop::LOGS.into();
    assert!(probe.shows(stays) && !probe.shows("One file · 16 MiB"));
}

#[test]
fn a_choice_in_settings_survives_quitting_in_the_middle_of_a_request() {
    let mut probe = Probe::new(vec![Say::Hang("Let me think")]);
    probe.send("Wait");
    probe.until("words", |app| app.partial.contains("think"));
    probe.app.tab = Tab::Settings;
    probe.click("Ask before an action that cannot be undone");
    assert!(!probe.app.prefs.ask);
    let Probe { app, ctx, data, .. } = probe;
    drop(app);
    let mut again = Desktop::new(&ctx, data.path().to_owned());
    let start = Instant::now();
    while !again.ready && start.elapsed() < Duration::from_secs(30) {
        again.events(&ctx);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(again.ready && !again.prefs.ask);
}

#[test]
fn settings_wait_for_the_saved_choices() {
    let mut probe = Probe::new(vec![]);
    probe.size = vec2(500., 1500.);
    probe.app.prefs.reduced = true;
    let _ = probe.app.worker.tx.send(Action::Settings(probe.app.prefs));
    let data = probe.data.path().to_owned();
    let old = std::mem::replace(&mut probe.app, Desktop::new(&probe.ctx, data.join("other")));
    drop(old);
    probe.app = Desktop::new(&probe.ctx, data);
    probe.app.tab = Tab::Settings;
    assert!(!probe.app.ready);
    probe.click("Ask before an action that cannot be undone");
    probe.click("Sound effects");
    assert!(probe.app.prefs.ask && probe.app.prefs.sound);
    probe.until("ready", |app| app.ready);
    let prefs = probe.app.prefs;
    assert!(prefs.ask && prefs.reduced && !prefs.sound);
    assert!(!probe.app.worker.control.trusted.load(Ordering::Relaxed));
}

#[test]
fn a_new_chat_takes_no_messages_of_the_old_one() {
    let mut probe = Probe::new(vec![Say::Hang("Let me think")]);
    probe.send("First");
    probe.send("Delete the old files here");
    probe.until("words", |app| app.partial.contains("think"));
    // The shortcut also works where no Stop button is.
    probe.app.tab = Tab::Settings;
    probe.draw(vec![Input::Key {
        key: Key::Period,
        physical_key: Some(Key::Period),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    }]);
    probe.finish();
    assert!(probe.last().ends_with("Stopped."), "{}", probe.last());
    assert_eq!((probe.app.pending.len(), probe.app.held), (1, 1));
    probe.click("+");
    probe.until("new", |app| !app.busy && app.history.is_empty());
    assert_eq!((probe.app.pending.len(), probe.app.held), (0, 0));
    assert!(!probe.shows("Continue"));
}

#[test]
fn stop_ends_the_request_and_holds_the_queue() {
    let mut probe = Probe::new(vec![Say::Hang("Let me think")]);
    probe.send("First");
    probe.send("Second");
    probe.send("Third");
    probe.until("words", |app| app.partial.contains("think"));
    probe.click("Stop");
    probe.finish();
    assert!(probe.last().ends_with("Stopped."), "{}", probe.last());
    assert_eq!((probe.app.pending.len(), probe.app.held), (2, 2));
    assert!(probe.shows("Paused · 2"));
    // A correction goes first, and the others still wait.
    probe.fake.say([text("Corrected.")]);
    probe.send("Correction");
    probe.finish();
    assert_eq!(probe.last(), "Corrected.");
    assert_eq!(probe.app.pending.len(), 2);
    // Removing one keeps the count right.
    probe.click("Review");
    probe.click("×");
    probe.app.pending.truncate(1);
    probe.app.held = 1;
    probe.fake.say([text("Resumed.")]);
    probe.click("Continue");
    probe.until("resumed", |app| !app.busy && app.pending.is_empty());
    assert_eq!(probe.last(), "Resumed.");
}

#[test]
fn shift_enter_inserts_a_line_and_enter_queues_in_order() {
    let mut probe = Probe::new(vec![]);
    probe.draw(vec![]);
    probe.draw(vec![Input::Text(format!("{} one", desktop::LOGS))]);
    probe.draw(vec![
        enter(Modifiers::SHIFT),
        Input::Text("Failed password for demo".into()),
    ]);
    let draft = format!("{} one\nFailed password for demo", desktop::LOGS);
    assert_eq!(probe.app.draft, draft);
    assert!(!probe.app.busy && probe.app.history.is_empty());
    assert!(probe.shows(&format!("Stays on this {COMPUTER}")));
    let release = Input::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers: Modifiers::NONE,
    };
    probe.draw(vec![release, enter(Modifiers::NONE)]);
    assert!(probe.app.busy && probe.app.draft.is_empty());
    probe.fake.say([Say::Error(400, serde_json::Value::Null)]);
    for prompt in ["Run date", "This one fails", "Run cal"] {
        probe.send(prompt);
    }
    assert_eq!((probe.app.pending.len(), probe.app.history.len()), (3, 1));
    probe.until("queue", |app| !app.busy && app.pending.is_empty());
    let history: Vec<_> = probe.app.history.iter().map(|m| &m.content).collect();
    assert_eq!(history.len(), 8);
    assert!(history[1].contains("2 lines") && history[1].contains("1 failed"));
    assert_eq!(history[2], "Run date");
    assert!(history[5].starts_with("Request failed. The service returned HTTP 400"));
    assert!(history[7].starts_with("```text\n"), "{}", history[7]);
}

#[test]
fn a_learned_project_can_be_cleared_and_used_again() {
    let mut probe = Probe::new(vec![]);
    std::fs::write(probe.folder.join("main.rs"), "fn launch_probe() {}").unwrap();
    probe.send(&format!("Learn {}", probe.folder.display()));
    probe.finish();
    assert!(probe.last().contains("Snapshot of 1 files"));
    assert!(probe.shows("Questions share excerpts of my app"));
    probe.click("Clear");
    probe.finish();
    assert!(!probe.app.sources[0].selected && !probe.shows("Questions share"));
    probe.click("Sources");
    assert!(probe.shows("Local project · my app"));
    probe.click("Use");
    probe.finish();
    assert!(probe.app.sources[0].selected);
    // Sending a message goes back to the chat.
    probe.fake.say([text("Hello.")]);
    probe.send("Hi");
    probe.finish();
    assert!(!probe.app.show_sources && probe.shows("Hello."));
    probe.app.action(Action::New);
    probe.finish();
    assert!(probe.app.history.is_empty());
    assert!(probe.app.worker.control.folder().is_none());
}

#[test]
fn no_text_asks_for_a_slash_command() {
    let mut probe = Probe::new(vec![text("Hello.")]);
    let mut texts = probe.texts();
    probe.click("Sources");
    texts.extend(probe.texts());
    probe.app.show_sources = false;
    for name in ["Learn from GitHub", "Review logs"] {
        probe.click(name);
        texts.push(probe.app.draft.clone());
        texts.extend(probe.texts());
        probe.app.draft.clear();
    }
    probe.app.screen_access = Some(false);
    for tab in [Tab::Settings, Tab::Screen] {
        probe.app.tab = tab;
        texts.extend(probe.texts());
    }
    probe.app.tab = Tab::Talk;
    probe.click("What can you do?");
    probe.finish();
    texts.extend(probe.texts());
    let help = format!("What can you do on this {COMPUTER}?");
    assert!(texts.contains(&help));
    let slash = regex::Regex::new(r"(?:^|[\s“`])/[a-z]").unwrap();
    let bad: Vec<_> = texts.iter().filter(|t| slash.is_match(t)).collect();
    assert!(bad.is_empty(), "{bad:?}");
}

#[test]
fn a_file_returns_to_the_editor_when_its_request_fails() {
    let mut probe = Probe::new(vec![Say::Error(415, serde_json::Value::Null)]);
    let png = include_bytes!("../assets/animation/src-tauri/icons/icon.png");
    let file = crate::attachment::Source::Data("demo.png", "image/png", png.to_vec());
    probe.app.attachment = Some((file.load().unwrap().file, None));
    assert!(probe.shows("demo.png"));
    probe.send("Open the file and summarize it");
    probe.finish();
    assert!(probe.app.error && probe.last().contains("rejected this attachment"));
    assert_eq!(probe.app.draft, "Open the file and summarize it");
    assert!(probe.app.attachment.is_some() && probe.fake.done());
}

#[test]
fn capture_follows_the_access_that_macos_gives() {
    // Draw only the app's own widgets, without calling the capture APIs of the system.
    let mut probe = Probe::new(vec![]);
    probe.app.tab = Tab::Screen;
    for allowed in [false, true, false] {
        probe.app.screen_access = Some(allowed);
        let text = probe.texts().join("\n");
        assert!(text.contains("Paste screenshot"), "{text}");
        assert_eq!(text.contains("Select region"), allowed, "{text}");
        assert_eq!(
            text.contains("Choose window"),
            crate::screen::picker_available()
        );
        assert!(!text.contains("Open Screen Recording settings"));
    }
}

#[test]
fn the_reasoning_menu_sets_the_effort_of_each_message() {
    let mut probe = Probe::new(vec![]);
    probe.click("Reasoning  ·  Off");
    let choices = probe.texts();
    for level in crate::inference::Effort::LEVELS {
        assert!(choices.iter().any(|t| t == level.label()), "{choices:?}");
    }
    probe.click("Maximum");
    assert!(probe.shows("Reasoning  ·  Maximum"));
    assert_eq!(probe.app.prefs.effort, crate::inference::Effort::Max);
    // Hold the queue to look at the messages in it.
    probe.app.busy = true;
    probe.app.running_turn = true;
    for effort in crate::inference::Effort::LEVELS {
        probe.app.prefs.effort = effort;
        probe.send("Explain a test result");
    }
    let queued: Vec<_> = probe.app.pending.iter().map(|m| m.effort).collect();
    assert_eq!(queued, crate::inference::Effort::LEVELS);
}

#[cfg(test)]
impl Probe {
    fn hears(&self, replies: impl IntoIterator<Item = serde_json::Value>) {
        self.fake.hears.lock().unwrap().extend(replies);
    }

    fn voice(&self) -> Vec<String> {
        self.fake.voice.lock().unwrap().clone()
    }

    /// Choose the microphone and say something that the service understands like this.
    fn speak(&mut self, reply: serde_json::Value) {
        self.hears([reply]);
        voice::utter(self.data.path());
        self.press_microphone();
    }

    fn press_microphone(&mut self) {
        self.settled();
        let button = self.ctx.read_response(Id::new("microphone")).unwrap();
        let pos = button.rect.center();
        for pressed in [true, false] {
            self.draw(vec![
                Input::PointerMoved(pos),
                Input::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }
    }
}

#[test]
fn a_spoken_request_is_sent_and_its_answer_read_aloud() {
    use serde_json::json;
    let mut probe = Probe::new(vec![
        Say::TextAndCall("I will look.", "run", json!({"command":"echo 50"})),
        text("There are **50 GB** free.\n```text\ndf -h\n```"),
        text("Typed."),
    ]);
    // A service that is busy for a moment does not lose the sentence.
    probe.hears([
        json!({"status":503}),
        json!({"text":" How much disk space is free? ","command":null}),
    ]);
    voice::utter(probe.data.path());
    probe.app.draft = "My notes".into();
    probe.press_microphone();
    probe.until("answer", |app| app.history.len() == 2);
    // The program that answers this at once writes a table, which nobody can listen to.
    assert_eq!(probe.app.history[0].content, "How much disk space is free?");
    assert_eq!(probe.app.draft, "My notes");
    assert!(probe.app.voice.speaking() && probe.shows("Reading the answer aloud"));
    assert!(probe.shows("Speaking"));
    probe.until("read", |app| !app.voice.speaking());
    let recording = "en-US - true";
    assert_eq!(
        probe.voice(),
        [recording, recording, "en-US: There are 50 GB free."]
    );
    // The answer to a typed message is silent.
    probe.app.draft.clear();
    probe.send("And now?");
    probe.finish();
    assert!(probe.last() == "Typed." && !probe.app.voice.speaking());
    let asked = probe.fake.asked();
    let told = asked.iter().map(|asked| {
        let asked = asked.to_string();
        asked.contains("a machine wrote it down")
    });
    assert_eq!(told.collect::<Vec<_>>(), [true, true, false]);
    // Without a microphone it says so, and nothing is sent.
    probe.press_microphone();
    probe.until("failure", |app| app.error);
    let none = format!("This {COMPUTER} has no microphone.");
    assert!(probe.shows(&none) && probe.app.history.len() == 4);
    // A choice in Settings is used at once and saved.
    probe.app.tab = Tab::Settings;
    probe.size = vec2(500., 1500.);
    probe.click("I speak  ·  English");
    probe.click("Portuguese");
    probe.click("Read the answers to spoken requests aloud");
    assert!(!probe.app.prefs.speak && probe.app.prefs.language == Language::Portuguese);
    probe.app.tab = Tab::Talk;
    probe.fake.say([text("Certo.")]);
    probe.hears([json!({"text":"Quanto resta?"})]);
    voice::utter(probe.data.path());
    probe.press_microphone();
    probe.until("answer", |app| app.history.len() == 6);
    assert!(!probe.app.voice.speaking());
    assert_eq!(probe.voice().last().unwrap(), "pt-BR - true");
}

#[test]
fn a_spoken_question_takes_the_file_in_sight() {
    let mut probe = Probe::new(vec![text("A picture."), text("A list.")]);
    let attach = |probe: &mut Probe| {
        let file = crate::attachment::Source::Data("a.txt", "text/plain", b"one".to_vec());
        probe.app.attachment = Some((file.load().unwrap().file, None));
    };
    // With words in the editor the file belongs to them.
    for (draft, taken) in [("Compare it", false), ("", true)] {
        attach(&mut probe);
        probe.app.draft = draft.into();
        probe.hears([serde_json::json!({"text":"What is in the file?"})]);
        voice::utter(probe.data.path());
        let count = probe.app.history.len() + 2;
        probe.press_microphone();
        probe.until("answer", |app| app.history.len() == count);
        assert_eq!(probe.app.attachment.is_none(), taken);
        let asked = &probe.app.history[count - 2].content;
        assert_eq!(asked.contains("a.txt"), taken, "{asked}");
        assert_eq!(probe.app.draft, draft);
    }
    // It is the one in sight when the user speaks, and not one that comes before the words do.
    let image = ColorImage::from_rgba_unmultiplied([1, 1], &[0; 4]);
    let texture = probe.ctx.load_texture("region", image, Default::default());
    probe.app.region = Some((vec![0], texture));
    probe.app.screen_access = Some(false);
    probe.app.tab = Tab::Screen;
    probe.fake.say([text("A dialog."), text("Yes.")]);
    for (said, message) in [
        ("What is this?", "[Screen] What is this?"),
        ("Is it cold?", "Is it cold?"),
    ] {
        probe.app.attachment = None;
        probe.speak(serde_json::json!({"text":said,"delay":800}));
        probe.until("words", |app| app.voice.phase() == Phase::Understanding);
        probe.app.tab = Tab::Talk;
        attach(&mut probe);
        let count = probe.app.history.len() + 2;
        probe.until("answer", |app| app.history.len() == count);
        assert_eq!(probe.app.history[count - 2].content, message);
        assert!(probe.app.attachment.is_some() && probe.app.region.is_none());
    }
}

#[test]
fn a_spoken_command_still_waits_for_a_click() {
    let risky = || {
        run(either(
            "git stash drop; touch ran",
            "git stash drop; Set-Content ran 1",
        ))
    };
    let mut probe = Probe::new(vec![risky(), text("I left it."), risky(), text("Dropped.")]);
    let ran = probe.folder.join("ran");
    probe.speak(serde_json::json!({"text":"Run git stash drop."}));
    probe.until("question", |app| app.asked.is_some());
    std::thread::sleep(SETTLE);
    probe.click("Skip");
    probe.finish();
    assert!(probe.last().contains("declined by the user") && !ran.exists());
    // Someone who types it has seen the words.
    probe.send("Run git stash drop.");
    probe.finish();
    assert!(ran.exists() && probe.fake.done());
}

#[test]
fn a_spoken_log_review_keeps_the_file_on_this_mac() {
    let mut probe = Probe::new(vec![]);
    for said in [
        "Review these logs locally.",
        "Kepler, revise esses logs localmente.",
    ] {
        let log = b"Failed password for root".to_vec();
        let file = crate::attachment::Source::Data("auth.log", "text/plain", log);
        probe.app.attachment = Some((file.load().unwrap().file, None));
        let count = probe.app.history.len() + 2;
        probe.speak(serde_json::json!({"text":said}));
        probe.until("review", |app| app.history.len() == count);
        assert!(probe.last().contains("1 failed"), "{}", probe.last());
    }
    // Without a file it finds nothing. The words for that can name a file, so they stay as well.
    probe.speak(serde_json::json!({"text":"Review these logs locally."}));
    probe.until("refusal", |app| app.history.len() == 6);
    assert!(probe.last().ends_with("Nothing was sent."));
    assert!(!probe.app.voice.speaking() && probe.fake.asked().is_empty());
}

#[test]
fn a_request_without_its_end_does_not_start() {
    let mut probe = Probe::new(vec![]);
    voice::utter_all(probe.data.path(), &[90]);
    probe.press_microphone();
    probe.until("limit", |app| app.error);
    assert!(probe.shows("no end") && probe.voice().is_empty());
    // After the name the service has to tell whether the sentence was for Kepler.
    probe.app.error = false;
    probe.hears([serde_json::json!({"text":"Kepler, clean it but","command":"clean it but"})]);
    voice::utter_all(probe.data.path(), &[30]);
    probe.app.prefs.wake = true;
    probe.app.tune();
    probe.until("limit", |app| app.error);
    assert!(probe.shows("no end") && probe.app.history.is_empty());
    // The microphone closed, so it hears neither the rest nor the alert of the mascot.
    probe.until("closed", |app| app.voice.problem().is_some());
    assert_eq!(probe.voice().len(), 1);
}

#[test]
fn a_busy_service_loses_no_words() {
    use serde_json::json;
    let long = "A sentence with several words. ".repeat(20);
    let mut probe = Probe::new(vec![Say::Text(long)]);
    let name = json!({"text":"Kepler, tell me more.","command":"tell me more."});
    probe.hears([json!({"status":429}), name]);
    probe.fake.reads.lock().unwrap().extend([200, 503]);
    voice::utter(probe.data.path());
    probe.app.prefs.wake = true;
    probe.app.tune();
    probe.until("answer", |app| app.history.len() == 2);
    probe.app.prefs.wake = false;
    probe.app.tune();
    probe.until("read", |app| !app.voice.speaking());
    let voice = probe.voice();
    // Twice the sentence, and three times a piece of the answer, of which the last two are one.
    assert!(voice.len() == 5 && voice[2] != voice[3] && voice[3] == voice[4]);
    assert!(!probe.app.error, "{}", probe.app.notice);
    // A noise is no request.
    probe.speak(json!({"text":"..."}));
    probe.until("failure", |app| app.error);
    assert!(probe.shows("could not understand") && probe.app.history.len() == 2);
    probe.app.error = false;
    probe.speak(json!({"status":413}));
    probe.until("failure", |app| app.error);
    assert!(probe.shows("cannot use this recording"));
}

#[test]
fn the_name_starts_a_request_only_when_the_user_wants_it() {
    use serde_json::json;
    let mut probe = Probe::new(vec![text("It is noon."), text("Yes.")]);
    let microphone = probe.data.path().join("microphone.wav");
    voice::utter(probe.data.path());
    std::thread::sleep(Duration::from_millis(1500));
    assert!(microphone.exists() && probe.voice().is_empty());
    std::fs::remove_file(&microphone).unwrap();
    probe.app.tab = Tab::Settings;
    probe.size = vec2(500., 1500.);
    // A cup on the table is too short for the name, and someone else's sentence has none.
    probe.hears([json!({"text":"What time is it?","command":null})]);
    voice::utter_all(probe.data.path(), &[0, 2]);
    probe.click("Listen for “Kepler”");
    probe.until("heard", |_| !microphone.exists());
    let start = Instant::now();
    while probe.voice().is_empty() && start.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(probe.voice(), ["en-US Kepler true"]);
    assert!(probe.app.history.is_empty());
    // No microphone is left in the test, and Settings tells it.
    probe.until("problem", |app| app.voice.problem().is_some());
    assert!(probe.shows(&format!("This {COMPUTER} has no microphone.")));
    // Nobody gives orders to a locked computer.
    let lock = probe.data.path().join("locked");
    std::fs::write(&lock, "").unwrap();
    let again = Voice::start(&probe.ctx, probe.data.path());
    drop(std::mem::replace(&mut probe.app.voice, again));
    probe.app.tune();
    voice::utter(probe.data.path());
    std::thread::sleep(Duration::from_millis(1500));
    assert!(microphone.exists() && probe.voice().len() == 1);
    // After the name alone, the same microphone hears the request, which needs no name.
    probe.hears([
        json!({"text":"Kepler.","command":""}),
        json!({"text":"What time is it?","command":null}),
    ]);
    voice::utter_all(probe.data.path(), &[1, 3]);
    std::fs::remove_file(lock).unwrap();
    probe.until("answer", |app| app.history.len() == 2);
    assert_eq!(probe.app.history[0].content, "What time is it?");
    assert_eq!(probe.voice()[1..3], ["en-US Kepler true", "en-US - true"]);
    // The headphones can leave with their microphone in between.
    probe.hears([
        json!({"text":"Kepler.","command":""}),
        json!({"text":"Is it cold?","command":null}),
    ]);
    voice::utter(probe.data.path());
    probe.until("name", |_| !microphone.exists());
    voice::utter(probe.data.path());
    probe.until("answer", |app| app.history.len() == 4);
    assert_eq!(probe.app.history[2].content, "Is it cold?");
}

#[test]
fn settings_tell_that_another_app_has_the_shortcut() {
    let mut probe = Probe::new(vec![]);
    probe.app.tab = Tab::Settings;
    probe.size = vec2(500., 1500.);
    let taken = format!("Another app already uses {VOICE_KEYS}");
    assert!(!probe.shows(&taken));
    probe.app.voice.taken = true;
    assert!(probe.shows(&taken));
}

#[test]
fn a_press_hears_nothing_from_before_it() {
    use serde_json::json;
    let mut probe = Probe::new(vec![text("Yes.")]);
    let microphone = probe.data.path().join("microphone.wav");
    probe.hears([
        json!({"text":"See you tomorrow.","command":null,"delay":1000}),
        json!({"text":"Is it cold?"}),
    ]);
    // Someone else goes on while the service writes the first sentence down.
    voice::utter_all(probe.data.path(), &[2, 3]);
    probe.app.prefs.wake = true;
    probe.app.tune();
    let start = Instant::now();
    while probe.voice().is_empty() && start.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(10));
    }
    voice::utter(probe.data.path());
    probe.press_microphone();
    probe.until("answer", |app| app.history.len() == 2);
    assert!(!microphone.exists() && probe.app.history[0].content == "Is it cold?");
}

#[test]
fn kepler_hears_what_follows_a_sentence_of_someone_else() {
    use serde_json::json;
    let other = json!({"text":"See you tomorrow.","command":null,"delay":600});
    // The service still writes the first one down when the second one begins, or it gave up.
    for first in [vec![other], vec![json!({"status":503}); 3]] {
        let mut probe = Probe::new(vec![text("Yes.")]);
        probe.hears(first);
        probe.hears([json!({"text":"Kepler, is it cold?","command":"is it cold?"})]);
        voice::utter_all(probe.data.path(), &[2, 3]);
        probe.app.prefs.wake = true;
        probe.app.tune();
        let start = Instant::now();
        probe.until("answer", |app| app.history.len() == 2);
        assert_eq!(probe.app.history[0].content, "is it cold?");
        // Only a missing microphone makes it wait for 10 seconds.
        assert!(start.elapsed() < Duration::from_secs(13));
        assert_eq!(probe.app.voice.problem(), None);
    }
}

#[test]
fn a_word_ends_the_work_and_the_mouth() {
    use serde_json::json;
    let mut probe = Probe::new(vec![Say::Hang("Let me think")]);
    probe.send("Wait");
    probe.until("words", |app| app.partial.contains("think"));
    probe.hears([json!({"text":"Stop."})]);
    voice::utter(probe.data.path());
    probe.press_microphone();
    probe.finish();
    assert!(probe.last().ends_with("Stopped.") && probe.app.pending.is_empty());
    // When it arrives after the end of the request, it starts no other one.
    probe.app.spoken("Stop.".into(), true, false);
    assert!(!probe.app.busy && probe.app.history.len() == 2);
    // Counts from a log review never leave this computer, not even to be read.
    let logs = format!("{} Failed password for demo", desktop::LOGS);
    probe.hears([json!({"text":logs})]);
    voice::utter(probe.data.path());
    probe.press_microphone();
    probe.until("review", |app| app.history.len() == 4);
    assert!(probe.last().starts_with("Local review of") && !probe.app.voice.speaking());
    probe.app.voice.say("A long answer.");
    assert!(probe.shows("Reading the answer aloud"));
    probe.click("Silence");
    let start = Instant::now();
    probe.until("silence", |app| !app.voice.speaking());
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn what_was_said_before_stop_waits_with_the_queue() {
    let mut probe = Probe::new(vec![Say::Hang("Let me think")]);
    probe.send("First");
    probe.until("words", |app| app.partial.contains("think"));
    probe.send("Second");
    probe.speak(serde_json::json!({"text":"Third","delay":800}));
    probe.until("words", |app| app.voice.phase() == Phase::Understanding);
    probe.click("Stop");
    probe.until("queue", |app| !app.busy && app.pending.len() == 2);
    assert_eq!((probe.app.history.len(), probe.app.held), (2, 2));
    assert!(probe.shows("Paused · 2"));
    probe.fake.say([text("Two."), text("Three.")]);
    probe.click("Continue");
    probe.until("resumed", |app| !app.busy && app.pending.is_empty());
    assert_eq!(probe.app.history[4].content, "Third");
}

#[test]
fn quitting_stops_a_running_command() {
    let mut probe = Probe::new(vec![run(either(
        "touch started; sleep 25; touch late",
        "Set-Content started 1; Start-Sleep 25; Set-Content late 1",
    ))]);
    probe.send("Wait");
    let started = probe.folder.join("started");
    probe.until("command", |_| started.exists());
    let late = probe.folder.join("late");
    let start = Instant::now();
    let Probe { app, .. } = probe;
    drop(app);
    assert!(start.elapsed() < Duration::from_secs(8) && !late.exists());
}

#[test]
fn paths_start_at_the_home_folder() {
    let home = crate::platform::home().unwrap();
    let demo = Path::new("Code").join("demo");
    assert_eq!(
        short(home.join(&demo).to_str().unwrap()),
        Path::new("~").join(demo).to_str().unwrap()
    );
    #[cfg(unix)]
    assert_eq!(short(home.to_str().unwrap()), "~/");
    for path in ["https://github.com/example/demo", "/tmp/a b", ""] {
        assert_eq!(short(path), path);
    }
}
