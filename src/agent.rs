//! The saved chat, and the provider that answers each of its messages.
use crate::{
    attachment::{self, Attachment},
    desktop::{self, Shortcut},
    files, folder,
    inference::{Effort, Service},
    memory::{self, AGENT, LOCAL, Memory, Source},
    platform::COMPUTER,
    work::{self, Control, Work},
};
use anyhow::{Context, Result, bail, ensure};
use futures::StreamExt;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Duration,
};
use xt_domain::{
    chat::ChatMessage,
    event::{MessageMode, Provenance, SessionEvent, TurnOutcome},
    ids::{AgentId, OpId, SessionId, SystemClock, SystemIds},
    knowledge::Kind,
    ports::{
        BoxFut, Decision, DecisionReply, DecisionRequest, DeltaEvent, DeltaSink, FailureKind,
        GenerationPort, ProviderFailure, StoredEvent,
    },
};
use xt_runtime::{Runtime, RuntimeConfig, SessionItem};

/// A task can install, build and test for a long time. Stop ends it at any moment.
const DEADLINE: Duration = Duration::from_secs(6 * 60 * 60);
/// Longest message. A longer text can come as a file.
pub const MAX_TEXT: usize = 16384;
/// Longest silence of a session that still works. The provider speaks more often than this.
const SILENCE: Duration = Duration::from_secs(180);
const HINT: &str = "ui.next_step";
const NEXT: &str = "After the final answer you may add one last line with [[NEXT]] and a short question that the user could ask next, in the same language, about a specific file, result or open point. Leave it out when nothing useful is left.";

/// A message on its way to the provider. It is taken once, so a turn that the runtime repeats
/// after a restart never acts again.
struct Task {
    text: String,
    message: String,
    file: Option<Attachment>,
    effort: Effort,
}

#[derive(Clone)]
struct Provider {
    memory: Memory,
    service: Service,
    control: Control,
    task: Arc<Mutex<Option<Task>>>,
    data: PathBuf,
}

impl GenerationPort for Provider {
    fn decide(
        &self,
        req: DecisionRequest,
        deltas: DeltaSink,
    ) -> BoxFut<'static, Result<DecisionReply, ProviderFailure>> {
        let this = self.clone();
        Box::pin(async move {
            let n = AtomicU32::new(0);
            let emit = |text: String| {
                deltas.emit(DeltaEvent::AssistantDelta {
                    turn_id: req.turn_id,
                    step: req.step,
                    attempt: 0,
                    n: n.fetch_add(1, Ordering::Relaxed),
                    text,
                });
            };
            let work = this.answer(&req, &emit);
            tokio::pin!(work);
            let result = loop {
                tokio::select! {
                    result = &mut work => break result,
                    // A long command is silent, but it still works.
                    () = tokio::time::sleep(SILENCE / 6) => emit(String::new()),
                }
            };
            let sha = |kind, key: &str| {
                req.instructions
                    .iter()
                    .find(|i| i.kind == kind && i.key == key)
                    .map(|i| i.sha256.clone())
            };
            let provenance = |provider: &str| {
                Provenance::new(
                    provider,
                    sha(Kind::Persona, "build"),
                    sha(Kind::Training, "system_prompt"),
                )
            };
            match result {
                Ok((text, provider)) => Ok(DecisionReply {
                    decision: Decision::Answer { text },
                    provenance: provenance(provider),
                }),
                Err(e) => Err(
                    ProviderFailure::new(FailureKind::Unavailable, &format!("{e:#}"))
                        .with_provenance(provenance(AGENT)),
                ),
            }
        })
    }
}

impl Provider {
    async fn answer(
        &self,
        req: &DecisionRequest,
        emit: &(dyn Fn(String) + Send + Sync),
    ) -> Result<(String, &'static str)> {
        const QUICK: &str = "kepler-mac";
        let task = self.task.lock().unwrap().take();
        let Some(task) = task.filter(|task| task.message.trim() == req.user_text.trim()) else {
            return Ok((crate::checkpoint::recover(&self.data, req.turn_id), QUICK));
        };
        let active = self.memory.tools().await?;
        if self.control.stop.requested() {
            return Ok(("Stopped.".into(), QUICK));
        }
        let on = |key: &str| active.iter().any(|tool| tool == key);
        if let Some(lines) = desktop::logs(&task.text) {
            let answer = if on("logs.review") {
                logs(lines, task.file.as_ref())
            } else {
                "Log review is turned off. Nothing was sent.".into()
            };
            return Ok((answer, LOCAL));
        }
        let mut work = Work {
            service: &self.service,
            memory: &self.memory,
            control: &self.control,
            session: req.session_id,
            turn: req.turn_id,
            request: &task.text,
            file: None,
            effort: task.effort,
            data: &self.data,
            emit,
            log: String::new(),
            allowed: vec![],
        };
        if let Some(file) = task.file {
            let tool = if file.is_screen() {
                "screen.region"
            } else {
                "talk.attachment"
            };
            ensure!(on(tool), "Sharing files is turned off.");
            work.file = Some(file);
        } else {
            // A shortcut that fails is not the end. The agent can find another way.
            match desktop::find(&task.text).filter(|shortcut| on(shortcut.tool())) {
                Some(Shortcut::Open(app)) => {
                    if let Ok(text) = app.open() {
                        return Ok((text, QUICK));
                    }
                }
                // The output of a program cannot be read aloud, so the agent answers in words.
                Some(Shortcut::Fact(_)) if self.control.spoken.load(Ordering::Relaxed) => {}
                Some(Shortcut::Fact(fact)) => {
                    if let Ok(text) = fact.answer(self.control.folder()) {
                        return Ok((text, QUICK));
                    }
                }
                Some(Shortcut::Learn { source, asks }) => {
                    let result = work.learn(&source, &self.data).await;
                    if Path::new(&source).is_dir() {
                        self.control.enter(Some(source.clone().into()));
                    }
                    match result {
                        Ok(text) if !asks => return Ok((text, QUICK)),
                        result => work.step("learn", &source, work::outcome("saved", result))?,
                    }
                }
                None => {}
            }
        }
        let enabled: Vec<_> = work::TOOLS
            .iter()
            .filter(|(_, key)| on(key))
            .map(|(name, _)| *name)
            .collect();
        let mut events = self.memory.journal(req.session_id).await?;
        let now = |e: &StoredEvent| matches!(e.event, SessionEvent::TurnStarted { turn_id, .. } if turn_id == req.turn_id);
        events.truncate(events.iter().position(now).unwrap_or(events.len()));
        let history = memory::remembered(&events);
        let instructions = req
            .instructions
            .iter()
            .map(|item| item.content.as_str())
            .chain([NEXT])
            .collect::<Vec<_>>()
            .join("\n\n");
        let hint = work.finish(&instructions, history, &enabled).await?;
        let answer = work.log.trim().to_owned();
        // Never fail a finished answer just because saving the optional hint failed.
        let cache = serde_json::json!([hint_key(req.session_id, &answer), hint]);
        let _ = self
            .memory
            .knowledge
            .set_tac_setting(HINT, &cache.to_string())
            .await;
        Ok((answer, AGENT))
    }
}

fn hint_key(session: SessionId, answer: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{session}:{:x}", Sha256::digest(answer.as_bytes()))
}

/// Review the lines in the message, in its file, or in the files that it names. Nothing of them
/// leaves this Mac.
fn logs(lines: &str, file: Option<&Attachment>) -> String {
    let clean = signs(lines) == (0, 0);
    let (mut paths, mut other) = (vec![], vec![]);
    // A text with three such lines that name no file is a log, and asking the disk can be slow.
    let mut misses = 0;
    let mut exists = |path: &Path| {
        let found = misses < 3 && path.is_file();
        misses += usize::from(!found);
        found
    };
    for line in lines.lines().filter(|line| !line.trim().is_empty()) {
        match folder::alone(line) {
            Some((path, sure)) if file.is_none() && (clean && sure || exists(&path)) => {
                paths.push(path)
            }
            _ => other.push(line),
        }
    }
    let mut missed = vec![];
    // A longer text is a log, and its lines mention files too.
    if other.len() > 2 {
        let named = paths.drain(..).take(3).filter(|path| path.is_file());
        missed.extend(named.map(|path| path.display().to_string()));
    }
    // A question can have the words of a failed sign-in, but a log also has a time or an address.
    let pasted = |line: &&str| {
        let (failures, weak) = signs(line);
        let number = line.contains(|c: char| c.is_ascii_digit());
        weak > 0 || failures > 0 && number && !line.trim_end().ends_with('?')
    };
    // One line without a sign-in is a sentence, and not a log that is fine.
    let asks = !paths.is_empty() && !other.iter().any(pasted);
    let own = if asks || clean && !lines.contains('\n') {
        ""
    } else {
        lines
    };
    if file.is_none() && clean && other.len() < 3 {
        paths.extend(other.into_iter().flat_map(folder::files));
    }
    let mut files = vec![];
    files.extend(file.map(|file| (file.name.clone(), file.clone())));
    let mut seen = HashSet::new();
    for path in paths {
        let name = path.display().to_string();
        // The log can be a link, as current.log often is. The same log counts once.
        let real = crate::platform::canonical(&path).unwrap_or(path);
        if !seen.insert(real.clone()) {
            continue;
        }
        if !real.is_file() {
            return format!(
                "I can’t review {name}. I found no file at this path. Nothing was sent."
            );
        }
        match attachment::Source::File(real).load() {
            Ok(preview) if own.is_empty() || preview.file.text().is_some() => {
                files.push((name, preview.file))
            }
            // A line of a log can mention any file.
            _ if !own.is_empty() => missed.push(name),
            Ok(_) => unreachable!("the first arm takes every file of a sentence"),
            Err(e) => return format!("I can’t review {name}. {e:#} Nothing was sent."),
        }
    }
    let mut all = own.to_owned();
    let mut places = vec![];
    if !own.is_empty() {
        places.push("this message");
    }
    for (name, file) in &files {
        let Some(text) = file.text() else {
            return format!(
                "I can review only text on this {COMPUTER}, and {name} is not text. Nothing was sent."
            );
        };
        all = format!("{all}\n{}", text.trim_end());
        places.push(name);
    }
    if all.trim().is_empty() {
        return format!(
            "I found no log lines in this message. Paste them after “{}” in the same message, name the file by its path, or attach it. Nothing was sent.",
            desktop::LOGS
        );
    }
    let mut answer = review(all.trim(), &places.join(" and "));
    if !missed.is_empty() {
        answer.push_str(&format!("\n\nI did not read {}.", missed.join(" and ")));
    }
    answer
}

/// Failed sign-ins and weak SSH settings.
fn signs(input: &str) -> (usize, usize) {
    let mut failures = 0;
    let mut weak = 0;
    for line in input.lines() {
        let line = line.to_ascii_lowercase();
        if [
            "failed password",
            "authentication failure",
            "login failed",
            "invalid user",
            "sign-in failed",
        ]
        .iter()
        .any(|s| line.contains(s))
        {
            failures += 1
        }
        if ["permitrootlogin yes", "passwordauthentication yes"]
            .iter()
            .any(|s| line.trim() == *s)
        {
            weak += 1
        }
    }
    (failures, weak)
}

fn review(input: &str, place: &str) -> String {
    let (failures, weak) = signs(input);
    let summary = format!(
        "Local review of {} lines in {place}\n\n{failures} failed sign-in indicators · {weak} SSH settings to review.",
        input.lines().count()
    );
    let mut result = summary;
    if failures > 0 {
        result.push_str("\n\nCheck source, timing and subsequent successful logins. These entries alone do not establish compromise.")
    }
    if weak > 0 {
        result.push_str("\n\nReview direct root login and password authentication. Verify alternative access before changing policy.")
    }
    if failures + weak == 0 {
        result.push_str("\n\nNo matching patterns. This check covers only common login failures and two SSH directives.")
    }
    result
}

pub struct Agent {
    db: xt_storage::Storage,
    runtime: Runtime,
    provider: Provider,
    session: SessionId,
}

impl Agent {
    pub async fn start(root: &Path, control: Control) -> Result<Self> {
        let db = memory::open(root).await?;
        let id = AgentId::parse(memory::NAME)?;
        let data = root.join(memory::NAME);
        let workspace = data.join("workspace");
        std::fs::create_dir_all(&workspace)?;
        let undo = data.join("undo");
        std::thread::spawn(move || files::clean(&undo));
        let provider = Provider {
            memory: Memory::from(&db),
            service: Service::new(root),
            control,
            task: Default::default(),
            data,
        };
        let mut config = RuntimeConfig::new(id.clone(), workspace);
        config.decision_deadline_ms = DEADLINE.as_millis() as u64;
        let runtime = Runtime::start(
            config,
            Arc::new(db.sessions.clone()),
            Arc::new(db.knowledge.clone()),
            Arc::new(provider.clone()),
            Arc::new(SystemIds),
            Arc::new(SystemClock),
        )
        .await?;
        let latest = db
            .sessions
            .saved_sessions(&id, None, 1)
            .await?
            .sessions
            .into_iter()
            .next();
        let session = match latest {
            Some(s) => s.session_id,
            None => runtime.create_session().await?,
        };
        let agent = Self {
            db,
            runtime,
            provider,
            session,
        };
        agent.settle().await?;
        Ok(agent)
    }

    /// Close a turn that a restart cut off, before Talk shows the chat.
    async fn settle(&self) -> Result<()> {
        let view = self.runtime.snapshot(self.session).await?;
        if view.state.turn.is_none() {
            return Ok(());
        }
        let mut stream = self.runtime.stream(self.session, view.last_seq);
        let finished = async {
            while let Some(Ok(item)) = stream.next().await {
                if let SessionItem::Event(e) = item
                    && matches!(e.event, SessionEvent::TurnFinished { .. })
                {
                    break;
                }
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(10), finished).await;
        Ok(())
    }

    pub fn knowledge(&self) -> &xt_storage::KnowledgeHandle {
        &self.db.knowledge
    }

    pub async fn next_step(&self, answer: &str) -> Option<String> {
        let value = self.db.knowledge.tac_setting(HINT).await.ok()??;
        let (key, step): (String, Option<String>) = serde_json::from_str(&value).ok()?;
        if key != hint_key(self.session, answer) {
            return None;
        }
        crate::suggestion::validate(&step?)
    }

    pub async fn history(&self) -> Result<Vec<ChatMessage>> {
        Ok(memory::transcript(
            &self.provider.memory.journal(self.session).await?,
        ))
    }

    pub async fn new_chat(&mut self) -> Result<()> {
        self.session = self.runtime.create_session().await?;
        self.provider.control.enter(None);
        Ok(())
    }

    pub async fn sources(&self) -> Result<Vec<Source>> {
        self.provider.memory.sources().await
    }

    pub async fn select(&self, key: &str) -> Result<()> {
        self.provider.memory.select(key).await
    }

    pub async fn status(&self) -> Result<String> {
        self.provider.service.status().await
    }

    /// Send a message and wait until the agent finished it. A piece that starts with a NUL
    /// replaces everything before it.
    pub async fn send(
        &self,
        text: String,
        file: Option<Attachment>,
        effort: Effort,
        emit: impl FnMut(String),
    ) -> Result<String> {
        let text = text.trim();
        ensure!(
            !text.is_empty() && text.len() <= MAX_TEXT,
            "Enter a message up to 16 KiB."
        );
        ensure!(
            !text.contains(xt_domain::ankd::ANKD_COMPARISON_RESPONSE_MARKER),
            "Reserved Xtended marker."
        );
        ensure!(
            !text.starts_with(attachment::SCREEN) && !text.starts_with(attachment::PREFIX),
            "Use the attachment controls to share a file."
        );
        let message = match &file {
            Some(file) => file.message(text),
            None => text.to_owned(),
        };
        let message = crate::privacy::redact(&message);
        // The worker serializes turns, so only this message can take the task.
        *self.provider.task.lock().unwrap() = Some(Task {
            text: text.to_owned(),
            message: message.clone(),
            file,
            effort,
        });
        let result = self.submit(message, emit).await;
        self.provider.task.lock().unwrap().take();
        // The time limit drops a request that still waits for a click.
        self.provider.control.question.lock().unwrap().take();
        result
    }

    async fn submit(&self, input: String, mut emit: impl FnMut(String)) -> Result<String> {
        let seq = self.runtime.snapshot(self.session).await?.last_seq;
        let mut stream = self.runtime.stream(self.session, seq);
        let admitted = self
            .runtime
            .submit(
                self.session,
                OpId::generate(&SystemIds).to_string(),
                MessageMode::Queue,
                input,
            )
            .await?;
        let mut turn = None;
        let mut answer = None;
        while let Some(item) = tokio::time::timeout(SILENCE, stream.next())
            .await
            .context("The session stopped answering. Reopen Kepler.")?
        {
            match item? {
                SessionItem::Delta(DeltaEvent::AssistantDelta { turn_id, text, .. })
                    if turn == Some(turn_id) =>
                {
                    emit(text)
                }
                SessionItem::Event(e) => match e.event {
                    SessionEvent::TurnStarted {
                        turn_id,
                        message_id,
                        ..
                    } if message_id == admitted.message_id => turn = Some(turn_id),
                    SessionEvent::AssistantText { turn_id, text } if turn == Some(turn_id) => {
                        answer = Some(text)
                    }
                    SessionEvent::TurnFinished {
                        turn_id, outcome, ..
                    } if turn == Some(turn_id) => match outcome {
                        TurnOutcome::Succeeded => return answer.context("No reply in session."),
                        TurnOutcome::Failed { reason } if reason.contains("decision_timeout") => {
                            bail!("This took too long. Try a smaller request.")
                        }
                        TurnOutcome::Failed { reason } => bail!("{reason}"),
                        TurnOutcome::Cancelled => bail!("Cancelled."),
                    },
                    _ => {}
                },
                _ => {}
            }
        }
        bail!("Session closed.")
    }

    pub async fn close(self) -> Result<()> {
        self.runtime.shutdown().await;
        self.db.close().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
