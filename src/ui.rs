mod screen_view;
mod settings;
mod talk;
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
                    if p.wake && !self.voice.calibrated() {
                        self.prefs.wake = false;
                        let _ = self.worker.tx.send(Action::Settings(self.prefs));
                    }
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
                voice::Event::Calibrated => {
                    self.notice =
                        "Name sample saved locally. You can now turn on listening.".into();
                }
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
            content: crate::privacy::redact(&content),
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
mod tests;
