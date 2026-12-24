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
    branch_repo: Option<PathBuf>,
    /// The folder where the model may propose edits and commands.
    workspace: Option<PathBuf>,
    proposal: Option<crate::coding::Proposal>,
    /// Gives each review card its own scroll position.
    proposal_id: u64,
    /// Set while an approved change or command runs, so its result goes back to the model.
    approved: bool,
    stop: Option<crate::shell::Stop>,
    /// The question that follows the folder being learned.
    then: Option<(String, crate::inference::Effort)>,
    learned_project: Option<String>,
    next_step: Option<String>,
    portuguese: bool,
    key: String,
    history: Vec<ChatMessage>,
    markdown: egui_commonmark::CommonMarkCache,
    attachment: Option<(crate::attachment::Attachment, Option<TextureHandle>)>,
    sending_file: Option<(String, crate::attachment::Attachment)>,
    pending: std::collections::VecDeque<Action>,
    running_turn: bool,
    expand_queue: bool,
    preparing: bool,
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
            branch_repo: None,
            workspace: None,
            proposal: None,
            proposal_id: 0,
            approved: false,
            stop: None,
            then: None,
            learned_project: None,
            next_step: None,
            portuguese: false,
            key: String::new(),
            history: vec![],
            markdown: Default::default(),
            attachment: None,
            sending_file: None,
            pending: Default::default(),
            running_turn: false,
            expand_queue: false,
            preparing: false,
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
            if let Event::ProjectSource(id) = event {
                self.learned_project = id;
                continue;
            }
            if let Event::Proposal(proposal) = event {
                self.proposal = Some(proposal);
                self.proposal_id += 1;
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
                        self.confirm = None;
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
            let approved = std::mem::take(&mut self.approved);
            let then = self.then.take();
            let stopped = self.stop.take().is_some_and(|stop| stop.requested());
            self.busy = false;
            self.partial.clear();
            self.error = false;
            match event {
                Event::Ready(history, p, step) => {
                    self.history = history;
                    self.refresh_suggestion(step);
                    self.prefs = p;
                    self.ready = true;
                }
                Event::New => {
                    self.branch_repo = None;
                    self.workspace = None;
                    self.proposal = None;
                    self.confirm = None;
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
                Event::ProjectSource(_)
                | Event::SettingsError(_)
                | Event::Preview(_)
                | Event::Proposal(_) => {
                    unreachable!()
                }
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
                    } else {
                        Mood::Done
                    };
                    self.history.push(ChatMessage {
                        role: ChatRole::Assistant,
                        content: text,
                    });
                    self.refresh_suggestion(step);
                    self.mood(mood);
                    self.focus = true;
                    // Ask before anything queued later, and only about a folder that was saved.
                    if let Some((question, effort)) = then {
                        self.pending
                            .push_front(Action::Send(question, None, effort));
                    }
                    // The model sees the result and goes on until it has nothing to propose.
                    // A message already waiting takes its place.
                    if approved && !stopped && self.workspace.is_some() && self.pending.is_empty() {
                        self.pending.push_back(Action::Send(
                            crate::coding::CONTINUE.into(),
                            None,
                            self.prefs.effort,
                        ));
                    }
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
                Event::Piece(_) => unreachable!(),
            }
            if finished {
                self.advance();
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

    fn refresh_suggestion(&mut self, step: Option<String>) {
        self.portuguese = crate::suggestion::portuguese(&self.history);
        self.next_step =
            crate::suggestion::follow_up(&self.history, step, self.learned_project.is_some());
    }

    fn can_compose(&self) -> bool {
        self.ready && (!self.busy || self.running_turn) && !self.preparing
    }

    fn enqueue(&mut self, action: Action) {
        self.pending.push_back(action);
        self.focus = true;
        self.advance();
    }

    fn advance(&mut self) {
        if self.busy || !self.ready {
            return;
        }
        let Some(next) = self.pending.pop_front() else {
            self.expand_queue = false;
            return;
        };
        let content = match &next {
            Action::Send(text, Some(file), _) => {
                if !file.is_screen() {
                    self.sending_file = Some((text.clone(), file.clone()));
                }
                file.message(text.trim())
            }
            Action::Send(text, None, _) | Action::Confirmed(text, _) => text.clone(),
            Action::Approved(proposal, _) => proposal.title(),
            _ => unreachable!("only submitted turns enter the queue"),
        };
        self.proposal = None;
        self.approved = matches!(next, Action::Approved(..));
        self.then = match &next {
            Action::Confirmed(_, approval) => approval.then.clone(),
            _ => None,
        };
        self.stop = match &next {
            Action::Approved(proposal, stop) if proposal.has_command() => Some(stop.clone()),
            Action::Confirmed(_, approval) => match &approval.action {
                crate::desktop::LocalAction::Shell(cmd) if !cmd.terminal => {
                    Some(approval.stop.clone())
                }
                _ => None,
            },
            _ => None,
        };
        self.history.push(ChatMessage {
            role: ChatRole::User,
            content,
        });
        self.next_step = None;
        self.running_turn = true;
        self.action(next);
    }

    fn set_workspace(&mut self, folder: Option<PathBuf>) {
        // Branches use the same folder when it is a repository.
        self.branch_repo = folder
            .as_deref()
            .and_then(|path| crate::branch::repository(path).ok());
        self.proposal = None;
        let _ = self.worker.tx.send(Action::Workspace(folder.clone()));
        self.workspace = folder;
    }

    fn running(&mut self, ui: &mut Ui) {
        let Some(stop) = self.stop.clone() else {
            return;
        };
        ui.horizontal(|ui| {
            ui.spinner();
            if stop.requested() {
                ui.label(label("Stopping…", 13., DIM));
            } else {
                ui.label(label("Running command", 13., ACCENT));
                if ui.small_button("Stop").clicked() {
                    stop.request();
                }
            }
        });
    }

    /// Everything that will change or run, in full. Only a click approves it.
    fn review(&mut self, ui: &mut Ui) {
        let Some(proposal) = &self.proposal else {
            return;
        };
        let action = proposal.button();
        // Rows have one height, so the card can hold a long diff.
        let height = ui.fonts_mut(|f| f.row_height(&FontId::monospace(12.5)));
        Frame::new()
            .fill(Color32::from_gray(8))
            .stroke(Stroke::new(1_f32, EDGE))
            .corner_radius(8)
            .inner_margin(8)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.;
                // Always show a bar when part of the change is out of sight.
                ui.spacing_mut().scroll = style::ScrollStyle::thin();
                ScrollArea::both()
                    .id_salt(("proposal", self.proposal_id))
                    .max_height(210.)
                    .auto_shrink([false, true])
                    .show_rows(ui, height, proposal.rows.len(), |ui, range| {
                        for (kind, text) in &proposal.rows[range] {
                            let color = match kind {
                                '+' => GREEN,
                                '-' => Color32::from_rgb(240, 120, 120),
                                '$' | '…' => ACCENT,
                                _ => DIM,
                            };
                            let line = format!("{kind} {}", text.replace('\t', "    "));
                            ui.add(
                                Label::new(label(&line, 12.5, color).monospace())
                                    .extend()
                                    .selectable(true),
                            );
                        }
                    });
            });
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!self.busy && self.ready, button(&action))
                .clicked()
            {
                if let Some(proposal) = self.proposal.take() {
                    self.enqueue(Action::Approved(proposal, Default::default()));
                }
            } else if ui.add(button("Reject")).clicked() {
                self.proposal = None;
                self.focus = true;
            }
        });
    }

    fn queued(&mut self, ui: &mut Ui) {
        if self.pending.is_empty() {
            return;
        }
        let mut remove = None;
        ui.horizontal(|ui| {
            ui.label(label(
                &format!("Queued · {}", self.pending.len()),
                13.,
                ACCENT,
            ));
            if ui
                .small_button(if self.expand_queue { "Hide" } else { "Review" })
                .clicked()
            {
                self.expand_queue = !self.expand_queue;
            }
            if !self.expand_queue
                && let Some(Action::Send(text, _, _) | Action::Confirmed(text, _)) =
                    self.pending.front()
            {
                ui.add(Label::new(label(text.lines().next().unwrap_or(""), 13., DIM)).truncate());
            }
        });
        if self.expand_queue {
            ScrollArea::vertical()
                .id_salt("pending")
                .max_height(90.)
                .show(ui, |ui| {
                    for (idx, action) in self.pending.iter().enumerate() {
                        let (Action::Confirmed(text, _) | Action::Send(text, _, _)) = action else {
                            continue;
                        };
                        ui.horizontal(|ui| {
                            if ui
                                .small_button("×")
                                .on_hover_text("Remove from queue")
                                .clicked()
                            {
                                remove = Some(idx);
                            }
                            let prefix = if let Action::Send(_, Some(file), _) = action {
                                format!("{} · ", file.name)
                            } else {
                                String::new()
                            };
                            ui.add(
                                Label::new(label(
                                    &format!(
                                        "{}. {prefix}{}",
                                        idx + 1,
                                        text.lines().next().unwrap_or("")
                                    ),
                                    13.,
                                    TEXT,
                                ))
                                .truncate(),
                            )
                            .on_hover_text(text);
                        });
                    }
                });
        }
        if let Some(idx) = remove {
            self.pending.remove(idx);
        }
        if self.pending.is_empty() {
            self.expand_queue = false;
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
            Action::Send(text, _, _) if !text.starts_with('/') => Mood::Analysis,
            Action::Capture | Action::PickWindow(_) | Action::PasteImage => Mood::Analysis,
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
                    if icon(ui, "+", "New chat") && self.can_compose() && !self.busy {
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
                    if self.tab == Tab::Talk
                        && let Some(root) = self.workspace.as_ref().or(self.branch_repo.as_ref())
                    {
                        let name = root.file_name().unwrap_or_default().to_string_lossy();
                        let coding = self.workspace.is_some();
                        let kind = if coding { "Code" } else { "Git" };
                        let title = format!("{kind}  ·  {name}");
                        let path = root.display().to_string();
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .add_enabled(!coding || !self.busy, Button::new("×").small())
                                .on_hover_text(if coding {
                                    "Stop working in this folder"
                                } else {
                                    "Clear repository for future branches"
                                })
                                .clicked()
                            {
                                if coding {
                                    self.set_workspace(None);
                                } else {
                                    self.branch_repo = None;
                                }
                            }
                            ui.add(Label::new(label(&title, 13., DIM)).truncate())
                                .on_hover_text(path);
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
        self.send_with_picker(crate::project::choose_folder);
    }

    fn send_with_picker(
        &mut self,
        mut pick: impl FnMut(crate::project::Purpose<'_>) -> anyhow::Result<Option<PathBuf>>,
    ) {
        use crate::desktop::LocalAction;
        if !self.can_compose() || self.draft.trim().is_empty() {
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
            if let Some(task) = crate::coding::request(&self.draft).map(str::to_owned) {
                self.focus = true;
                if self.workspace.is_none() || task.is_empty() {
                    // Waiting messages were written for the folder selected at the time.
                    let folder = if self.busy || !self.pending.is_empty() {
                        Err(anyhow::anyhow!(
                            "Wait for the current answer before choosing a folder."
                        ))
                    } else {
                        pick(crate::project::Purpose::Code)
                            .and_then(|path| path.as_deref().map(crate::coding::folder).transpose())
                    };
                    match folder {
                        Ok(Some(root)) => self.set_workspace(Some(root)),
                        Ok(None) => return,
                        Err(e) => {
                            self.notice = e.to_string();
                            self.error = true;
                            return;
                        }
                    }
                }
                self.notice.clear();
                self.error = false;
                self.draft = task;
                if self.draft.is_empty() {
                    return;
                }
            }
            match LocalAction::parse(&self.draft) {
                Ok(Some(action)) => {
                    let mut approval = crate::desktop::Approval::from(action);
                    if let LocalAction::Shell(_) = &approval.action {
                        approval.folder = self.workspace.clone();
                    }
                    self.confirm = None;
                    self.error = false;
                    self.notice.clear();
                    if approval.action.review_prompt().is_some() {
                        self.confirm = Some((self.draft.clone(), approval));
                        return;
                    }
                    if let LocalAction::Branch(name) = &approval.action {
                        // Each queued action keeps the repository chosen at submission.
                        self.focus = true;
                        if self.branch_repo.is_none() {
                            match pick(crate::project::Purpose::Branch(name)).and_then(|path| {
                                path.as_deref().map(crate::branch::repository).transpose()
                            }) {
                                Ok(Some(root)) => self.branch_repo = Some(root),
                                Ok(None) => return,
                                Err(e) => {
                                    self.notice = e.to_string();
                                    self.error = true;
                                    return;
                                }
                            }
                        }
                        approval.folder = self.branch_repo.clone();
                    } else if let LocalAction::LearnProject(Some(_)) = &approval.action {
                        let (request, question) = crate::folder::split(&self.draft);
                        approval.then = question.map(|q| (q.to_owned(), self.prefs.effort));
                        self.draft = request.to_owned();
                    } else if let LocalAction::LearnProject(None) = &approval.action {
                        self.focus = true;
                        match pick(crate::project::Purpose::Learn) {
                            Ok(Some(path)) => approval.folder = Some(path),
                            Ok(None) => return,
                            Err(e) => {
                                self.notice = e.to_string();
                                self.error = true;
                                return;
                            }
                        }
                    }
                    let text = std::mem::take(&mut self.draft);
                    self.enqueue(Action::Confirmed(text, approval));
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
            self.attachment.take().map(|(file, _)| file)
        };
        let text = std::mem::take(&mut self.draft);
        self.tab = Tab::Talk;
        self.enqueue(Action::Send(text, upload, self.prefs.effort));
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
                if let Some(id) = self.learned_project.clone() {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(label(
                            &format!("Project {id}  ·  Questions share excerpts"),
                            13.,
                            ACCENT,
                        ));
                        if ui
                            .add_enabled(!self.busy && self.ready, Button::new("Clear").small())
                            .on_hover_text("Stop including this reference in future questions")
                            .clicked()
                        {
                            self.enqueue(Action::Send("/use none".into(), None, Default::default()));
                        }
                    });
                }
                self.running(ui);
                if !screen {
                    self.review(ui);
                }
                self.queued(ui);
                if !screen {
                    self.paste_shortcut(ctx);
                    self.attachment_bar(ui);
                }
                if let Some((draft, approval)) = self.confirm.clone() {
                    if !screen
                        && draft == self.draft
                        && let Some(prompt) = approval.action.review_prompt()
                    {
                        let project =
                            matches!(approval.action, crate::desktop::LocalAction::Project(_));
                        ui.label(label(&prompt, 14., ACCENT));
                        if let Some(folder) = &approval.folder {
                            ui.label(label(&folder.display().to_string(), 13., DIM));
                        }
                        ui.horizontal_wrapped(|ui| {
                            let confirm = if matches!(
                                approval.action,
                                crate::desktop::LocalAction::Shell(_)
                            ) {
                                "Run"
                            } else if !project {
                                "Confirm"
                            } else if approval.folder.is_some() {
                                if cfg!(windows) {
                                    "Check PC and folder"
                                } else {
                                    "Check Mac and folder"
                                }
                            } else if cfg!(windows) {
                                "Check PC only"
                            } else {
                                "Check Mac only"
                            };
                            if project && ui.add(button("Choose folder…")).clicked() {
                                match crate::project::choose_folder(crate::project::Purpose::Check)
                                {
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
                                .add_enabled(self.can_compose(), button(confirm))
                                .clicked()
                            {
                                self.confirm = None;
                                let text = std::mem::take(&mut self.draft);
                                self.enqueue(Action::Confirmed(text, approval));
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
                let enabled = self.can_compose() && (!screen || self.region.is_some());
                let hint = crate::suggestion::next(
                    self.next_step.as_deref(),
                    self.portuguese,
                    &self.draft,
                    self.attachment.as_ref().map(|(f, _)| f.kind()),
                    screen,
                )
                .filter(|_| self.confirm.is_none() && self.proposal.is_none() && enabled)
                .map(str::to_owned);
                let mut submit = false;
                card().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let width = (ui.available_width() - 48.).max(60.);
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
                            } else if self.workspace.is_some() {
                                "Describe a change or ask about the code…"
                            } else {
                                "Ask Kepler…"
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
                        let status=if self.preparing {"Preparing file…"}
                        else if screen && self.region.is_some() {"Send includes the preview"}
                        else if screen {"Choose or paste a screenshot"}
                        else if self.attachment.is_some() {"One file · 16 MiB"}
                        else if self.running_turn {"Enter adds to queue"}
                        else if self.draft.starts_with("/learn ") {"Save in my knowledge"}
                        else if self.draft.starts_with("/run ") {"Runs on Enter"}
                        else if self.draft.starts_with("/code") {"Choose a folder to edit"}
                        else if self.draft.starts_with("/review ") {"Paste redacted log lines"}
                        else if crate::desktop::is_local(&self.draft) {"Local action"}
                        else {"Shift + Enter for a new line"};
                        ui.label(label(status,12.,DIM));
                    });
                });
                if submit {
                    self.send()
                }
            });
    }

    fn choose_code_folder(&mut self) {
        self.draft = "/code".into();
        self.send();
        self.draft.clear();
    }

    fn learn_button(&mut self, ui: &mut Ui) {
        let enabled = self.can_compose() && self.draft.is_empty() && self.attachment.is_none();
        if ui
            .add_enabled(
                enabled,
                Button::new(label("Learn project", 13., ACCENT)).frame(false),
            )
            .on_hover_text("Select a local project folder to save in my knowledge")
            .clicked()
        {
            self.draft = "/learn local".into();
            self.send();
            // Canceling the picker leaves an empty editor when invoked by button.
            self.draft.clear();
        }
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
                    let gap = ((ui.available_width() - 407.) / 2.).max(0.);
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
                        if ui.add_sized([103., 36.], button("Edit code")).clicked() {
                            self.choose_code_folder();
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.add_space(((ui.available_width() - 260.) / 2.).max(0.));
                        self.learn_button(ui);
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
                    self.learn_button(ui);
                    if self.workspace.is_none()
                        && ui
                            .add_enabled(
                                self.ready && !self.busy && self.draft.is_empty(),
                                Button::new(label("Code", 13., DIM)).frame(false),
                            )
                            .on_hover_text("Choose a folder to edit and run commands in")
                            .clicked()
                    {
                        self.choose_code_folder();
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
                                || self.history[i - 1]
                                    .content
                                    .starts_with(crate::coding::APPROVED)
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
                    ui.label(label("Review a screenshot", 21., TEXT).strong());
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
impl Drop for Desktop {
    fn drop(&mut self) {
        // The worker waits for a running command, so end it before the worker closes.
        if let Some(stop) = &self.stop {
            stop.request();
        }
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
        assert_eq!(
            text.contains("Choose window"),
            crate::screen::picker_available()
        );
        assert!(!text.contains("Open Screen Recording settings"));
        assert!(!text.contains("Screen Recording access is off"));
    }
    desktop.tab = Tab::Talk;
    // Hold the queue to inspect submitted actions without launching other apps.
    desktop.busy = true;
    desktop.running_turn = true;
    for effort in crate::inference::Effort::LEVELS {
        desktop.prefs.effort = effort;
        desktop.draft = "Explain a test result".into();
        desktop.send();
    }
    for expected in crate::inference::Effort::LEVELS {
        assert!(
            matches!(desktop.pending.pop_front(),Some(Action::Send(_,None,level)) if level == expected)
        );
    }
    desktop.draft = "Aprenda um projeto local".into();
    desktop.send_with_picker(|purpose| {
        assert_eq!(purpose, crate::project::Purpose::Learn);
        Ok(Some(tmp.path().into()))
    });
    assert!(
        matches!(desktop.pending.pop_front(), Some(Action::Confirmed(_, approval))
        if approval.action == crate::desktop::LocalAction::LearnProject(None) && approval.folder.as_deref()==Some(tmp.path()))
    );
    assert!(desktop.branch_repo.is_none());
    for request in ["Execute uptime no Terminal", "Run date in Terminal"] {
        desktop.draft = request.into();
        desktop.send();
        assert!(desktop.confirm.is_none() && desktop.draft.is_empty());
        assert!(
            matches!(desktop.pending.pop_front(), Some(Action::Confirmed(_, approval))
            if matches!(approval.action, crate::desktop::LocalAction::Run(_, true)))
        );
    }
    let browser = if cfg!(windows) {
        "Open Paint"
    } else {
        "Open Safari"
    };
    for request in [browser, "Abra a Calculadora"] {
        desktop.draft = request.into();
        desktop.send();
        assert!(
            desktop.confirm.is_none() && desktop.draft.is_empty(),
            "{request}"
        );
        assert!(
            matches!(desktop.pending.pop_front(), Some(Action::Confirmed(_, approval))
            if matches!(approval.action, crate::desktop::LocalAction::App(_)))
        );
    }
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

#[test]
fn shift_enter_inserts_newline_and_plain_enter_queues_in_order() {
    use eframe::egui::Event as Input;
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = Desktop::new(&ctx, tmp.path().to_owned());
    let wait = |app: &mut Desktop| {
        let start = Instant::now();
        while !app.ready || app.busy {
            app.events(&ctx);
            assert!(start.elapsed() < Duration::from_secs(30), "{}", app.notice);
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait(&mut app);
    app.prefs.sound = false;
    let render = |app: &mut Desktop, events: Vec<Input>| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(500., 660.))),
            events,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| app.panel(ctx));
    };
    let enter = |modifiers| Input::Key {
        key: Key::Enter,
        physical_key: Some(Key::Enter),
        pressed: true,
        repeat: false,
        modifiers,
    };
    render(&mut app, vec![]);
    render(&mut app, vec![Input::Text("/review first".into())]);
    render(
        &mut app,
        vec![enter(Modifiers::SHIFT), Input::Text("second".into())],
    );
    assert_eq!(app.draft, "/review first\nsecond");
    assert!(!app.busy && app.history.is_empty());
    render(
        &mut app,
        vec![
            Input::Key {
                key: Key::Enter,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers: Modifiers::NONE,
            },
            enter(Modifiers::NONE),
        ],
    );
    assert!(app.busy && app.draft.is_empty());
    for prompt in ["Run date", "/invalid", "Run cal"] {
        app.draft = prompt.into();
        app.send();
        assert!(app.confirm.is_none() && app.draft.is_empty());
    }
    assert_eq!(app.pending.len(), 3);
    assert_eq!(app.history.len(), 1);
    wait(&mut app);
    assert!(app.pending.is_empty());
    assert_eq!(app.history.len(), 8);
    assert!(app.history[1].content.contains("2 lines"));
    assert_eq!(app.history[2].content, "Run date");
    assert!(app.history[5].content.contains("Request failed"));
    assert_eq!(app.history[6].content, "Run cal");
    assert!(
        !app.history[7].content.is_empty() && !app.history[7].content.contains("Request failed")
    );
}

#[test]
fn branches_use_the_selected_repository_without_an_extra_prompt() -> anyhow::Result<()> {
    use crate::branch::{init_test_repo, test_git};
    let ctx = Context::default();
    let data = tempfile::tempdir()?;
    let repo = tempfile::tempdir()?;
    let root = repo.path();
    let mut app = Desktop::new(&ctx, data.path().to_owned());
    let wait = |app: &mut Desktop| {
        let start = Instant::now();
        while !app.ready || app.busy {
            app.events(&ctx);
            assert!(!app.error, "{}", app.notice);
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    wait(&mut app);
    app.prefs.sound = false;
    app.draft = "Create branch Demo/One".into();
    app.send_with_picker(|_| Ok(None));
    assert!(app.history.is_empty() && app.branch_repo.is_none() && !app.busy);
    assert_eq!(app.draft, "Create branch Demo/One");
    app.send_with_picker(|_| Ok(Some(root.into())));
    assert!(app.error && app.branch_repo.is_none() && !app.busy);
    init_test_repo(root);
    app.send_with_picker(|name| {
        assert_eq!(name, crate::project::Purpose::Branch("Demo/One"));
        Ok(Some(root.into()))
    });
    assert!(app.busy && app.confirm.is_none() && app.draft.is_empty());
    app.draft = "Crie uma branch Demo/Two".into();
    app.send_with_picker(|_| panic!("already selected a repository"));
    assert!(app.confirm.is_none() && app.pending.len() == 1);
    wait(&mut app);
    for name in ["Demo/One", "Demo/Two"] {
        let commit = test_git(root, &["rev-parse", "--verify", name]);
        assert!(commit.status.success());
        assert_eq!(commit.stdout, test_git(root, &["rev-parse", "HEAD"]).stdout);
    }
    assert_eq!(
        test_git(root, &["branch", "--show-current"]).stdout,
        b"main\n"
    );
    app.action(Action::New);
    wait(&mut app);
    assert!(app.branch_repo.is_none());
    Ok(())
}

#[test]
fn reasoning_menu_selects_maximum_in_the_composer() {
    use eframe::egui::Event as Input;
    let ctx = Context::default();
    let tmp = tempfile::tempdir().unwrap();
    let mut app = Desktop::new(&ctx, tmp.path().to_owned());
    app.ready = true;
    app.prefs.sound = false;
    let mut render = |events: Vec<Input>| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(500., 660.))),
            events,
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| app.panel(ctx));
        output
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                epaint::Shape::Text(t) => Some((
                    t.galley.text().to_owned(),
                    t.visual_bounding_rect().center(),
                )),
                _ => None,
            })
            .collect::<std::collections::HashMap<_, _>>()
    };
    let click = |render: &mut dyn FnMut(Vec<Input>) -> std::collections::HashMap<String, Pos2>,
                 pos: Pos2| {
        for pressed in [true, false] {
            render(vec![
                Input::PointerMoved(pos),
                Input::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }
    };
    render(vec![]);
    let start = render(vec![]);
    let pos = start["Reasoning  ·  Off"];
    click(&mut render, pos);
    render(vec![]);
    let choices = render(vec![]);
    for level in crate::inference::Effort::LEVELS {
        assert!(choices.contains_key(level.label()), "{choices:?}");
    }
    click(&mut render, choices["Maximum"]);
    assert!(render(vec![]).contains_key("Reasoning  ·  Maximum"));
    assert_eq!(app.prefs.effort, crate::inference::Effort::Max);
}

#[test]
fn code_folder_runs_commands_and_applies_a_reviewed_change() -> anyhow::Result<()> {
    use eframe::egui::Event as Input;
    let ctx = Context::default();
    let data = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let root = crate::platform::canonical(project.path())?;
    std::fs::write(root.join("main.rs"), "let limit = 3;\n")?;
    let mut app = Desktop::new(&ctx, data.path().to_owned());
    let wait = |app: &mut Desktop| {
        let start = Instant::now();
        while !app.ready || app.busy {
            app.events(&ctx);
            assert!(start.elapsed() < Duration::from_secs(30), "{}", app.notice);
            std::thread::sleep(Duration::from_millis(10));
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
        output
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                epaint::Shape::Text(t) => Some((
                    t.galley.text().to_owned(),
                    t.visual_bounding_rect().center(),
                )),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    app.draft = "/code".into();
    app.send_with_picker(|_| Ok(None));
    assert!(app.workspace.is_none() && !app.busy);
    app.send_with_picker(|purpose| {
        assert_eq!(purpose, crate::project::Purpose::Code);
        Ok(Some(root.clone()))
    });
    assert_eq!(app.workspace.as_ref(), Some(&root));
    assert!(app.draft.is_empty() && !app.busy);
    // Any command runs in that folder, with shell syntax.
    let (command, upper) = if cfg!(windows) {
        (
            "/run (Get-Content main.rs).ToUpper() | Set-Content upper.txt; (Get-Location).Path",
            "LET LIMIT = 3;\r\n",
        )
    } else {
        (
            "/run cat main.rs | tr a-z A-Z > upper.txt; pwd",
            "LET LIMIT = 3;\n",
        )
    };
    app.draft = command.into();
    app.send();
    assert!(app.busy && app.stop.is_some());
    wait(&mut app);
    let output = &app.history.last().unwrap().content;
    assert!(output.starts_with(&root.display().to_string()) && output.contains("[exit 0"));
    assert_eq!(std::fs::read_to_string(root.join("upper.txt"))?, upper);
    // A proposal waits for its button. Enter and sending text never approve it.
    let answer = "```kepler:edit main.rs\n<<<<<<< SEARCH\nlet limit = 3;\n=======\nlet limit = 5;\n>>>>>>> REPLACE\n```\n```kepler:run\ncat main.rs\n```";
    let crate::coding::Reply::Propose(proposal) = crate::coding::parse(&root, answer)? else {
        panic!("expected a proposal")
    };
    app.proposal = Some(proposal);
    render(&mut app, vec![]);
    let texts = render(
        &mut app,
        vec![Input::Key {
            key: Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    );
    for expected in [
        "- let limit = 3;",
        "+ let limit = 5;",
        "$ cat main.rs",
        "Reject",
    ] {
        assert!(
            texts.iter().any(|(t, _)| t == expected),
            "{expected}: {texts:?}"
        );
    }
    assert!(!app.busy && app.proposal.is_some());
    assert!(std::fs::read_to_string(root.join("main.rs"))?.contains("= 3"));
    let pos = texts.iter().find(|(t, _)| t == "Apply and run").unwrap().1;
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
    assert!(app.busy && app.proposal.is_none());
    // Keep the follow-up question to the remote model out of this offline test.
    app.pending.push_back(Action::Confirmed(
        "/run true".into(),
        crate::desktop::LocalAction::parse("/run true")?
            .unwrap()
            .into(),
    ));
    wait(&mut app);
    assert_eq!(
        std::fs::read_to_string(root.join("main.rs"))?,
        "let limit = 5;\n"
    );
    let result = app
        .history
        .iter()
        .find(|m| m.content.starts_with("Updated main.rs."))
        .unwrap();
    assert!(result.content.contains("$ cat main.rs\nlet limit = 5;"));
    app.action(Action::New);
    wait(&mut app);
    assert!(app.workspace.is_none());
    Ok(())
}

#[test]
fn a_typed_folder_is_learned_without_a_picker() {
    let ctx = Context::default();
    let data = tempfile::tempdir().unwrap();
    let projects = tempfile::tempdir().unwrap();
    let folder = projects.path().join("kepler-362c");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("main.rs"), "fn launch_probe() {}").unwrap();
    let mut app = Desktop::new(&ctx, data.path().to_owned());
    let wait = |app: &mut Desktop| {
        let start = Instant::now();
        while !app.ready || app.busy || !app.pending.is_empty() {
            app.events(&ctx);
            assert!(!app.error, "{}", app.notice);
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(12));
        }
    };
    wait(&mut app);
    app.prefs.sound = false;
    let path = folder.display();
    // The question after the path is a local command here, so nothing leaves this test.
    for (draft, sent, question) in [
        (
            format!("learn this /learn {path}"),
            format!("learn this /learn {path}"),
            None,
        ),
        (
            format!("Leia o diretório {path} e /sources"),
            format!("Leia o diretório {path}"),
            Some("/sources"),
        ),
    ] {
        app.history.clear();
        app.draft = draft;
        app.send_with_picker(|_| panic!("the path was typed"));
        assert!(app.draft.is_empty() && app.confirm.is_none());
        wait(&mut app);
        assert_eq!(app.history[0].content, sent);
        assert!(app.history[1].content.contains("Snapshot of 1 files"));
        assert!(app.learned_project.is_some());
        assert_eq!(app.history.get(2).map(|m| m.content.as_str()), question);
        assert_eq!(app.history.len(), if question.is_some() { 4 } else { 2 });
    }
    // A wrong path stays in the editor to be corrected.
    let wrong = format!("learn {path}-missing");
    app.draft = wrong.clone();
    app.send_with_picker(|_| panic!("the path was typed"));
    assert!(app.error && app.notice.contains("find the folder") && app.draft == wrong);
}

#[test]
fn quitting_stops_a_command_and_each_review_starts_at_the_top() -> anyhow::Result<()> {
    use eframe::egui::Event as Input;
    let ctx = Context::default();
    let data = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let root = crate::platform::canonical(project.path())?;
    let mut app = Desktop::new(&ctx, data.path().to_owned());
    let start = Instant::now();
    while !app.ready {
        app.events(&ctx);
        assert!(start.elapsed() < Duration::from_secs(30), "{}", app.notice);
        std::thread::sleep(Duration::from_millis(10));
    }
    app.prefs.sound = false;
    let render = |app: &mut Desktop, events| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(500., 660.))),
            events,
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
    };
    let propose = |command: &str| {
        let body: String = (0..80).map(|i| format!("line {i}\n")).collect();
        let answer = format!("```kepler:write a.txt\n{body}```\n```kepler:run\n{command}\n```");
        match crate::coding::parse(&root, &answer).unwrap() {
            crate::coding::Reply::Propose(proposal) => Event::Proposal(proposal),
            _ => panic!("expected a proposal"),
        }
    };
    let (events, rx) = std::sync::mpsc::channel();
    let worker = std::mem::replace(&mut app.worker.rx, rx);
    for (command, scroll) in [("true", true), ("touch other", false)] {
        events.send(propose(command))?;
        app.events(&ctx);
        for _ in 0..3 {
            render(&mut app, vec![]);
        }
        let texts = render(&mut app, vec![]);
        assert!(texts.contains(&format!("$ {command}")), "{texts:?}");
        if scroll {
            for _ in 0..12 {
                render(
                    &mut app,
                    vec![
                        Input::PointerMoved(pos2(200., 380.)),
                        Input::MouseWheel {
                            unit: MouseWheelUnit::Point,
                            delta: vec2(0., -120.),
                            modifiers: Modifiers::NONE,
                        },
                    ],
                );
            }
            let texts = render(&mut app, vec![]);
            assert!(!texts.contains(&format!("$ {command}")), "did not scroll");
            // The card closes after approval, and smooth scrolling ends before the next one.
            app.proposal = None;
            for _ in 0..60 {
                render(&mut app, vec![]);
            }
        }
    }
    app.worker.rx = worker;
    app.proposal = None;
    app.draft = "/run sleep 25".into();
    app.send();
    std::thread::sleep(Duration::from_millis(500));
    let start = Instant::now();
    drop(app);
    assert!(start.elapsed() < Duration::from_secs(8));
    Ok(())
}
