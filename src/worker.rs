//! The thread that owns the agent. Talk sends it actions and draws the events that come back.
use crate::{
    agent::Agent, attachment, credentials, inference::Effort, memory::Source, screen, work::Control,
};
use eframe::egui::Context;
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{atomic::Ordering, mpsc},
    thread,
};
use tokio::sync::mpsc::{self as channel, UnboundedSender};
use xt_domain::chat::ChatMessage;

/// The language that the user speaks. The service cannot tell it from the sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    English,
    Portuguese,
}
impl Default for Language {
    /// Portuguese when it is one of the languages of this Mac.
    fn default() -> Self {
        use objc2_foundation::{NSUserDefaults, ns_string};
        let list =
            NSUserDefaults::standardUserDefaults().stringArrayForKey(ns_string!("AppleLanguages"));
        let portuguese =
            list.is_some_and(|list| list.iter().any(|name| name.to_string().starts_with("pt")));
        if portuguese && !cfg!(test) {
            Self::Portuguese
        } else {
            Self::English
        }
    }
}
impl Language {
    pub const ALL: [Self; 2] = [Self::English, Self::Portuguese];
    pub fn label(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::Portuguese => "Portuguese",
        }
    }
    /// As the service writes it.
    pub fn code(self) -> &'static str {
        match self {
            Self::English => "en-US",
            Self::Portuguese => "pt-BR",
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub effort: Effort,
    pub sound: bool,
    pub volume: f32,
    pub reduced: bool,
    /// Ask before a command that cannot be undone.
    pub ask: bool,
    /// The language of spoken requests and answers.
    pub language: Language,
    /// Read the answer to a spoken request aloud.
    pub speak: bool,
    /// Keep the microphone open and listen for the name.
    pub wake: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            effort: Effort::default(),
            sound: true,
            volume: 0.65,
            reduced: false,
            ask: true,
            language: Language::default(),
            speak: true,
            wake: false,
        }
    }
}
impl Preferences {
    pub fn level(&self) -> f32 {
        if self.sound { self.volume } else { 0. }
    }
}

/// A message of the user, with the options chosen when it was sent.
#[derive(Clone)]
pub struct Message {
    pub text: String,
    pub file: Option<attachment::Attachment>,
    pub effort: Effort,
    /// Said instead of typed, so the answer is read aloud.
    pub spoken: bool,
}

pub enum Action {
    Send(Message),
    New,
    /// Use this saved reference in later questions, or none with an empty key.
    Use(String),
    Capture,
    PickWindow(screen::WindowSelection),
    PasteImage,
    SaveKey(String),
    Forget,
    Status,
    Settings(Preferences),
}

pub enum Event {
    Ready(Vec<ChatMessage>, Preferences, Option<String>),
    New,
    /// More of the answer. One that starts with a NUL replaces all of it.
    Piece(String),
    Answer(String, Option<String>),
    Sources(Vec<Source>),
    Region(Option<Vec<u8>>),
    Preview(anyhow::Result<attachment::Preview>),
    SettingsError(String),
    Note(String),
    Error(String),
    Fatal(String),
}

pub struct Worker {
    pub tx: UnboundedSender<Action>,
    pub rx: mpsc::Receiver<Event>,
    pub control: Control,
    previews: mpsc::Sender<Event>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<thread::JoinHandle<()>>,
}

/// None when the action has nothing to show.
async fn perform(
    agent: &mut Agent,
    action: Action,
    publish: &impl Fn(Event),
) -> anyhow::Result<Option<Event>> {
    Ok(Some(match action {
        Action::Settings(preferences) => {
            let value = serde_json::to_string(&preferences)?;
            let store = agent.knowledge();
            store.set_tac_setting("ui.preferences", &value).await?;
            return Ok(None);
        }
        Action::New => {
            agent.new_chat().await?;
            Event::New
        }
        Action::Use(key) => {
            agent.select(&key).await?;
            Event::Note(if key.is_empty() {
                "Questions no longer use a saved reference.".into()
            } else {
                "Questions now use this reference.".into()
            })
        }
        Action::PickWindow(selection) => Event::Region(selection.preview().await?),
        Action::Capture => Event::Region(screen::select()?),
        Action::PasteImage => Event::Region(Some(screen::paste()?)),
        Action::Status => Event::Note(agent.status().await?),
        Action::SaveKey(key) => {
            credentials::save(&key)?;
            Event::Note("Saved to Keychain.".into())
        }
        Action::Forget => {
            credentials::remove()?;
            Event::Note("Key removed from Keychain.".into())
        }
        Action::Send(message) => {
            let Message {
                text, file, effort, ..
            } = message;
            let emit = |piece| publish(Event::Piece(piece));
            let answer = agent.send(text, file, effort, emit).await?;
            let step = agent.next_step(&answer).await;
            Event::Answer(answer, step)
        }
    }))
}

impl Worker {
    // A slow answer must not block preparation of the next message.
    pub fn preview(&self, source: attachment::Source, ctx: Context) {
        let tx = self.previews.clone();
        thread::spawn(move || {
            let _ = tx.send(Event::Preview(source.load()));
            ctx.request_repaint();
        });
    }

    pub fn start(ctx: Context, root: PathBuf) -> Self {
        thread::spawn(crate::shell::prepare);
        let (tx, mut requests) = channel::unbounded_channel();
        let (events, rx) = mpsc::channel();
        let (stop, mut shutdown) = tokio::sync::oneshot::channel();
        let previews = events.clone();
        let control = Control::default();
        let shared = control.clone();
        let handle = thread::spawn(move || {
            let publish = |ev| {
                let _ = events.send(ev);
                ctx.request_repaint();
            };
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let mut agent = match Agent::start(&root, shared.clone()).await {
                    Ok(agent) => agent,
                    Err(e) => return publish(Event::Fatal(format!("{e:#}"))),
                };
                let settings: Preferences = agent
                    .knowledge()
                    .tac_setting("ui.preferences")
                    .await
                    .ok()
                    .flatten()
                    .and_then(|v| serde_json::from_str(&v).ok())
                    .unwrap_or_default();
                shared.trusted.store(!settings.ask, Ordering::Relaxed);
                publish(Event::Sources(agent.sources().await.unwrap_or_default()));
                match agent.history().await {
                    Ok(history) => {
                        let step = match history.last() {
                            Some(last) => agent.next_step(&last.content).await,
                            None => None,
                        };
                        publish(Event::Ready(history, settings, step))
                    }
                    Err(e) => return publish(Event::Fatal(e.to_string())),
                }
                let work = async {
                    while let Some(action) = requests.recv().await {
                        let settings = matches!(action, Action::Settings(_));
                        let learns = matches!(action, Action::Send(_) | Action::Use(_));
                        let result = perform(&mut agent, action, &publish).await;
                        if learns && let Ok(list) = agent.sources().await {
                            publish(Event::Sources(list));
                        }
                        match result {
                            Ok(Some(e)) => publish(e),
                            Err(e) if settings => publish(Event::SettingsError(e.to_string())),
                            Err(e) => publish(Event::Error(e.to_string())),
                            Ok(None) => {}
                        }
                    }
                };
                tokio::select! {_ = work=>{},_ = &mut shutdown=>{}}
                // A choice in Settings that waited for a long request is not lost.
                while let Ok(action) = requests.try_recv() {
                    if matches!(action, Action::Settings(_)) {
                        let _ = perform(&mut agent, action, &publish).await;
                    }
                }
                if let Err(e) = agent.close().await {
                    eprintln!("Storage shutdown failed: {e}")
                }
            })
        });
        Self {
            tx,
            rx,
            control,
            previews,
            stop: Some(stop),
            handle: Some(handle),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // A command that still runs must end before the storage closes.
        self.control.stop.quit();
        drop(self.stop.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[test]
fn preferences_keep_existing_options_and_restore_effort() {
    let mut old: Preferences =
        serde_json::from_str(r#"{"sound":false,"volume":0.2,"reduced":true}"#).unwrap();
    assert_eq!(old.effort, Effort::Off);
    assert!(!old.sound && old.reduced && old.ask);
    // The microphone never stays open before the user asks for it.
    assert!(!old.wake && old.speak && old.language == Language::English);
    old.effort = Effort::Max;
    old.ask = false;
    let saved: Preferences = serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
    assert!(saved.effort == old.effort && !saved.ask);
}
