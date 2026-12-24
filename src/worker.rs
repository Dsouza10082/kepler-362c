use crate::{agent::Agent, attachment, credentials, inference, screen};
use eframe::egui::Context;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::mpsc, thread};
use tokio::sync::mpsc::{self as channel, UnboundedSender};
use xt_domain::chat::ChatMessage;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Preferences {
    #[serde(default)]
    pub effort: inference::Effort,
    pub sound: bool,
    pub volume: f32,
    pub reduced: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            effort: Default::default(),
            sound: true,
            volume: 0.65,
            reduced: false,
        }
    }
}
impl Preferences {
    pub fn level(&self) -> f32 {
        if self.sound { self.volume } else { 0. }
    }
}

pub enum Action {
    Send(String, Option<attachment::Attachment>, inference::Effort),
    Confirmed(String, crate::desktop::Approval),
    Workspace(Option<PathBuf>),
    Approved(crate::coding::Proposal, crate::shell::Stop),
    New,
    Capture,
    PickWindow(screen::WindowSelection),
    PasteImage,
    SaveKey(String),
    Forget,
    Status,
    Settings(Preferences),
}
pub enum Event {
    Proposal(crate::coding::Proposal),
    ProjectSource(Option<String>),
    Ready(Vec<ChatMessage>, Preferences, Option<String>),
    New,
    Piece(String),
    Answer(String, Option<String>),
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
    previews: mpsc::Sender<Event>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<thread::JoinHandle<()>>,
}

async fn project_source(agent: &Agent) -> Event {
    let source = agent
        .knowledge()
        .tac_setting(crate::memory::SELECTED)
        .await
        .ok()
        .flatten();
    Event::ProjectSource(
        source
            .as_deref()
            .filter(|key| key.starts_with("folder-"))
            .and_then(crate::memory::source_id)
            .map(str::to_owned),
    )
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
        let handle = thread::spawn(move || {
            let publish = |ev| {
                let _ = events.send(ev);
                ctx.request_repaint();
            };
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                let mut agent = match Agent::start(&root).await {
                    Ok(agent) => agent,
                    Err(e) => return publish(Event::Fatal(format!("{e:#}"))),
                };
                let settings = agent
                    .knowledge()
                    .tac_setting("ui.preferences")
                    .await
                    .ok()
                    .flatten()
                    .and_then(|v| serde_json::from_str(&v).ok())
                    .unwrap_or_default();
                publish(project_source(&agent).await);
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
                        let changes_source = match &action {
                            Action::Confirmed(_, approval) => {
                                matches!(
                                    approval.action,
                                    crate::desktop::LocalAction::LearnProject(_)
                                )
                            }
                            Action::Send(text, None, _) => {
                                text.trim_start().starts_with("/use ")
                                    || text.trim_start().starts_with("/learn ")
                            }
                            _ => false,
                        };
                        let result: anyhow::Result<Option<Event>> = async {
                            Ok(Some(match action {
                                Action::Settings(p) => {
                                    agent
                                        .knowledge()
                                        .set_tac_setting(
                                            "ui.preferences",
                                            &serde_json::to_string(&p)?,
                                        )
                                        .await?;
                                    return Ok(None);
                                }
                                Action::Workspace(folder) => {
                                    agent.set_workspace(folder);
                                    return Ok(None);
                                }
                                Action::Approved(proposal, stop) => {
                                    Event::Answer(agent.approve(proposal, stop).await?, None)
                                }
                                Action::New => {
                                    agent.new_chat().await?;
                                    Event::New
                                }
                                Action::PickWindow(selection) => {
                                    Event::Region(selection.preview().await?)
                                }
                                Action::Capture => Event::Region(screen::select()?),
                                Action::PasteImage => Event::Region(Some(screen::paste()?)),
                                Action::Status => Event::Note(inference::status().await?),
                                Action::SaveKey(key) => {
                                    credentials::save(&key)?;
                                    Event::Note(format!("Saved to {}.", crate::platform::KEY_STORE))
                                }
                                Action::Forget => {
                                    credentials::remove()?;
                                    Event::Note(format!(
                                        "Key removed from {}.",
                                        crate::platform::KEY_STORE
                                    ))
                                }
                                Action::Confirmed(text, action) => {
                                    Event::Answer(agent.confirmed_action(text, action).await?, None)
                                }
                                Action::Send(text, upload, effort) => {
                                    let local = crate::desktop::is_local(&text);
                                    let answer = agent
                                        .send_with_effort(text, upload, effort, |p| {
                                            publish(Event::Piece(p))
                                        })
                                        .await?;
                                    if let Some(proposal) = agent.proposal() {
                                        publish(Event::Proposal(proposal));
                                    }
                                    let step = if local {
                                        None
                                    } else {
                                        agent.next_step(&answer).await
                                    };
                                    Event::Answer(answer, step)
                                }
                            }))
                        }
                        .await;
                        if changes_source {
                            publish(project_source(&agent).await);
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
                if let Err(e) = agent.close().await {
                    eprintln!("Storage shutdown failed: {e}")
                }
            })
        });
        Self {
            tx,
            rx,
            previews,
            stop: Some(stop),
            handle: Some(handle),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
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
    assert_eq!(old.effort, inference::Effort::Off);
    assert!(!old.sound && old.reduced);
    old.effort = inference::Effort::Max;
    let saved: Preferences = serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
    assert_eq!(saved.effort, old.effort);
}
