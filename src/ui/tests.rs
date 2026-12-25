use super::*;

use crate::fake::{Fake, Say, either, run, text};
use eframe::egui::Event as Input;

/// The panel with a scripted service, drawn without a window.
struct Probe {
    ctx: Context,
    app: Desktop,
    fake: Fake,
    folder: PathBuf,
    size: Vec2,
    data: tempfile::TempDir,
}

impl Probe {
    fn new(script: Vec<Say>) -> Self {
        let data = tempfile::tempdir().unwrap();
        let fake = Fake::start(data.path(), 11008, script);
        let folder = crate::platform::canonical(data.path())
            .unwrap()
            .join("my app");
        std::fs::create_dir(&folder).unwrap();
        let ctx = Context::default();
        voice::test_profile(data.path());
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
    let png = include_bytes!("../../assets/animation/src-tauri/icons/icon.png");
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

#[test]
fn name_calibration_stays_local_and_can_be_removed() {
    let mut probe = Probe::new(vec![]);
    probe.app.tab = Tab::Settings;
    probe.size = vec2(500., 1600.);
    probe.click("Forget name sample");
    assert!(!probe.app.voice.calibrated());
    assert!(!probe.app.prefs.wake);
    voice::utter_all(probe.data.path(), &[1]);
    probe.click("Record name sample");
    probe.until("name sample", |app| app.voice.calibrated());
    assert!(probe.voice().is_empty());
    assert!(probe.app.history.is_empty());
    assert!(!probe.app.prefs.wake);
    probe.click("Forget name sample");
    assert!(!probe.app.voice.calibrated());
}
