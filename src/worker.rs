use crate::{agent::Agent, attachment, credentials, inference, screen};
use eframe::egui::Context;
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, sync::mpsc, thread};
use tokio::sync::mpsc::{self as channel, UnboundedSender};
use xt_domain::chat::ChatMessage;

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct Preferences {
    pub sound: bool,
    pub volume: f32,
    pub reduced: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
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
    Send(String, Option<attachment::Attachment>),
    Attach(attachment::Source),
    Confirmed(String, crate::desktop::Approval),
    New,
    Capture,
    PasteImage,
    SaveKey(String),
    Forget,
    Status,
    Settings(Preferences),
}
pub enum Event {
    Ready(Vec<ChatMessage>, Preferences),
    New,
    Piece(String),
    Answer(String),
    Region(Option<Vec<u8>>),
    Preview(attachment::Preview),
    Note(String),
    Error(String),
    Fatal(String),
}
pub struct Worker {
    pub tx: UnboundedSender<Action>,
    pub rx: mpsc::Receiver<Event>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub fn start(ctx: Context, root: PathBuf) -> Self {
        let (tx, mut requests) = channel::unbounded_channel();
        let (events, rx) = mpsc::channel();
        let (stop, mut shutdown) = tokio::sync::oneshot::channel();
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
                match agent.history().await {
                    Ok(history) => publish(Event::Ready(history, settings)),
                    Err(e) => return publish(Event::Fatal(e.to_string())),
                }
                let work = async {
                    while let Some(action) = requests.recv().await {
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
                                Action::New => {
                                    agent.new_chat().await?;
                                    Event::New
                                }
                                Action::Attach(source) => Event::Preview(source.load()?),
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
                                    Event::Answer(agent.confirmed_action(text, action).await?)
                                }
                                Action::Send(text, upload) => Event::Answer(
                                    agent
                                        .send(text, upload, |p| publish(Event::Piece(p)))
                                        .await?,
                                ),
                            }))
                        }
                        .await;
                        match result {
                            Ok(Some(e)) => publish(e),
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
