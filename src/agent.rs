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
            return Ok((work::recover(&self.data, req.turn_id), QUICK));
        };
        let active = self.memory.tools().await?;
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
                        result => work.step("learn", &source, work::outcome("saved", result)),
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
use crate::fake::{Fake, Say, either, run, run_lines, text};
#[cfg(test)]
use serde_json::{Value, json};

/// An agent with a scripted service, and a folder of its own to work in.
#[cfg(test)]
async fn scripted(script: Vec<Say>) -> Result<(tempfile::TempDir, Fake, Agent, PathBuf)> {
    let data = tempfile::tempdir()?;
    let fake = Fake::start(data.path(), 11008, script);
    let agent = Agent::start(data.path(), Control::default()).await?;
    let folder = crate::platform::canonical(data.path())?.join("my app");
    std::fs::create_dir(&folder)?;
    agent.provider.control.enter(Some(folder.clone()));
    Ok((data, fake, agent, folder))
}

#[cfg(test)]
async fn ask(agent: &Agent, text: &str) -> Result<String> {
    agent.send(text.into(), None, Effort::Off, |_| {}).await
}

/// The text of the last message with this role in a request to the service.
#[cfg(test)]
fn last<'a>(request: &'a Value, role: &str) -> &'a str {
    let messages = request["messages"].as_array().unwrap().iter().rev();
    let message = messages.into_iter().find(|m| m["role"] == role);
    message.and_then(|m| m["content"].as_str()).unwrap_or("")
}

#[tokio::test]
async fn works_through_a_request_until_it_is_done() -> Result<()> {
    let (_data, fake, agent, folder) = scripted(vec![
        Say::TextAndCall(
            "Vou ver.",
            "run",
            json!({"command":either(
                "mkdir src && cd src && pwd",
                "New-Item -ItemType Directory src | Out-Null; cd src; \"$PWD\"",
            )}),
        ),
        Say::Calls(vec![
            ("write", json!({"path":"main.py","content":"print(1 + 1)"})),
            (
                "edit",
                json!({"path":"main.py","old":"1 + 1","new":"40 + 2"}),
            ),
        ]),
        run(either(
            "python3 main.py; false",
            "if (Test-Path main.py) { 40 + 2 }; exit 1 # false",
        )),
        text("Pronto, o programa mostra 42.\n[[NEXT]] O que mais o main.py deve fazer?"),
    ])
    .await?;
    let shown = Arc::new(Mutex::new(String::new()));
    let sink = shown.clone();
    let answer = agent
        .send(
            "Crie um programa em Python".into(),
            None,
            Effort::Off,
            move |piece| {
                let mut shown = sink.lock().unwrap();
                match piece.strip_prefix('\0') {
                    Some(all) => *shown = all.into(),
                    None => shown.push_str(&piece),
                }
            },
        )
        .await?;
    assert!(fake.done());
    assert_eq!(shown.lock().unwrap().trim(), answer);
    assert_eq!(
        std::fs::read_to_string(folder.join("src/main.py"))?,
        "print(40 + 2)\n"
    );
    let parts = crate::steps::parts(&answer);
    let kinds: Vec<_> = parts
        .iter()
        .map(|part| match part {
            crate::steps::Part::Text(text) => *text,
            crate::steps::Part::Step(step) => {
                assert!(step.status.is_some(), "{step:?}");
                assert_eq!(step.ok, !step.body.contains("false"), "{step:?}");
                step.kind
            }
        })
        .collect();
    let last_words = "Pronto, o programa mostra 42.";
    assert_eq!(
        kinds,
        ["Vou ver.", "run", "write", "edit", "run", last_words]
    );
    assert_eq!(
        agent.next_step(&answer).await.as_deref(),
        Some("O que mais o main.py deve fazer?")
    );
    // Each result goes back to the model, and the folder stays where the last command left it.
    let asked = fake.asked();
    assert_eq!(asked.len(), 4);
    let names: Vec<_> = asked[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["run", "edit", "write", "learn"]);
    let question = last(&asked[0], "user");
    assert!(question.starts_with("Crie um programa em Python"));
    assert!(question.contains(&format!("Current folder: {}]", folder.display())));
    let place = folder.join("src").display().to_string();
    let result = last(&asked[1], "tool");
    assert!(result.contains(&format!("The folder is now {place}\n{place}")));
    assert!(last(&asked[3], "tool").starts_with("exit 1"));
    assert!(last(&asked[3], "tool").ends_with("\n42"));
    let messages = asked[3]["messages"].as_array().unwrap();
    assert_eq!(messages[2]["content"], "Vou ver.");
    assert_eq!(messages[2]["tool_calls"][0]["function"]["name"], "run");
    assert_eq!(
        messages[3]["tool_call_id"],
        messages[2]["tool_calls"][0]["id"]
    );
    // The next request starts in that folder and knows what ran.
    fake.say([run("ls"), text("Só o main.py.")]);
    let answer = ask(&agent, "O que tem na pasta?").await?;
    assert!(answer.contains("main.py"), "{answer}");
    let asked = fake.asked();
    let messages = asked[4]["messages"].as_array().unwrap();
    let earlier = messages[1]["content"].as_str().unwrap();
    assert!(earlier.starts_with("Crie um programa em Python\n\n[App log of this request: run"));
    assert!(earlier.contains("edit `") && earlier.contains("(exit 1"));
    assert_eq!(messages[2]["content"], last_words);
    assert_eq!(agent.history().await?.len(), 4);
    agent.close().await
}

#[tokio::test]
async fn asks_only_before_a_risky_command_and_respects_the_answer() -> Result<()> {
    let (_data, fake, agent, folder) = scripted(vec![]).await?;
    std::fs::write(folder.join("a.log"), "x")?;
    std::fs::write(folder.join("b.log"), "x")?;
    let control = agent.provider.control.clone();
    let clean = either(
        "find . -name 'a.log' -delete",
        "[IO.File]::Delete(\"$PWD\\a.log\")",
    );
    // Declined: nothing runs, and the model is told not to go around it.
    let answer = async |yes: bool, request: &str| {
        let reply = async {
            loop {
                if let Some(question) = control.question.lock().unwrap().take() {
                    assert!(question.reason.contains("permanently"));
                    assert_eq!(question.command, clean);
                    let _ = question.reply.send(yes);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let (answer, ()) = tokio::join!(ask(&agent, request), reply);
        answer
    };
    fake.say([run(clean), text("Deixei como estava.")]);
    let text_ = answer(false, "Limpe os logs").await?;
    assert!(text_.contains("✗ not run, declined by the user"), "{text_}");
    assert!(folder.join("a.log").exists());
    assert!(last(&fake.asked()[1], "tool").contains("Do not reach the same result"));
    // Allowed: the same command does not ask twice in one request.
    fake.say([run(clean), run(clean), text("Limpo.")]);
    let text_ = answer(true, "Limpe os logs agora").await?;
    assert!(!folder.join("a.log").exists() && folder.join("b.log").exists());
    assert_eq!(text_.matches("✓ exit 0").count(), 2, "{text_}");
    // No question when the user typed the command or turned the question off.
    let typed = clean.replace("a.log", "b.log");
    fake.say([run(&typed), text("Feito.")]);
    ask(&agent, &format!("rode {typed} aqui")).await?;
    assert!(!folder.join("b.log").exists());
    std::fs::write(folder.join("a.log"), "x")?;
    control.trusted.store(true, Ordering::Relaxed);
    fake.say([run(clean), text("Feito.")]);
    ask(&agent, "Limpe").await?;
    assert!(!folder.join("a.log").exists() && fake.done());
    agent.close().await
}

#[tokio::test]
async fn every_risky_part_of_a_command_needs_an_answer() -> Result<()> {
    let (_data, fake, agent, folder) = scripted(vec![]).await?;
    let control = agent.provider.control.clone();
    let both = either(
        "touch ran; git clean -fd; find . -name x -delete",
        "Set-Content ran 1; git clean -fd; [IO.File]::Delete('x')",
    );
    let reasons = Mutex::new(vec![]);
    let decline = async {
        loop {
            if let Some(question) = control.question.lock().unwrap().take() {
                reasons.lock().unwrap().push(question.reason);
                let _ = question.reply.send(false);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    fake.say([
        run(both),
        text("Não rodei."),
        run("echo 'KEY=[redacted]' > .env"),
        text("Certo."),
    ]);
    tokio::select! {
        result = async {
            // The user wrote only one of the two.
            ask(&agent, "Rode git clean -fd aqui").await?;
            ask(&agent, "Mude o .env").await
        } => { result?; }
        () = decline => unreachable!(),
    }
    assert!(!folder.join("ran").exists());
    let reasons = reasons.into_inner()?;
    assert_eq!(reasons.len(), 1);
    assert!(
        reasons[0].starts_with("This deletes files permanently"),
        "{reasons:?}"
    );
    // The word that hides a secret must never take its place in a file.
    assert!(!folder.join(".env").exists() && fake.done());
    assert!(last(fake.asked().last().unwrap(), "tool").contains("hides a secret"));
    agent.close().await
}

#[tokio::test]
async fn stop_ends_the_model_a_command_and_a_question() -> Result<()> {
    let (_data, fake, agent, folder) = scripted(vec![]).await?;
    let control = agent.provider.control.clone();
    let slow = either(
        "touch started; sleep 60; touch late",
        "Set-Content started 1; Start-Sleep 60; Set-Content late 1",
    );
    for (script, ready) in [
        (Say::Hang("Vou começar"), None),
        (run(slow), Some("started")),
        (run("git reset --hard"), None),
    ] {
        control.stop.clear();
        fake.say([script]);
        let started = std::time::Instant::now();
        let stop = async {
            while ready.is_some_and(|name| !folder.join(name).exists()) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
            control.stop.request();
        };
        let (answer, ()) = tokio::join!(ask(&agent, "Faça algo"), stop);
        let answer = answer?;
        assert!(answer.ends_with("Stopped."), "{answer}");
        // The words that were already on the screen stay.
        let words = ["Vou começar\n\nStopped.", "Stopped."];
        assert!(words.contains(&crate::steps::words(&answer)), "{answer}");
        assert!(started.elapsed() < Duration::from_secs(15));
        assert!(control.question.lock().unwrap().is_none());
    }
    assert!(!folder.join("late").exists() && fake.done());
    // A stopped request does not hold the next one.
    control.stop.clear();
    fake.say([text("Oi.")]);
    assert_eq!(ask(&agent, "Oi").await?, "Oi.");
    agent.close().await
}

#[tokio::test]
async fn recovers_from_a_busy_service_and_a_lost_connection() -> Result<()> {
    let busy = || Say::Error(503, Value::Null);
    let (_data, fake, agent, _) = scripted(vec![
        busy(),
        Say::Lost("Metade de uma fra"),
        run("echo one"),
        Say::Error(429, Value::Null),
        text("Resposta inteira."),
    ])
    .await?;
    let shown = Arc::new(Mutex::new(vec![]));
    let sink = shown.clone();
    let answer = agent
        .send("Teste".into(), None, Effort::Off, move |piece| {
            sink.lock().unwrap().push(piece)
        })
        .await?;
    assert!(answer.ends_with("Resposta inteira.") && !answer.contains("Metade"));
    assert_eq!(answer.matches("kepler:run").count(), 1);
    // The words of the lost reply were taken back on the screen too.
    let shown = shown.lock().unwrap().clone();
    let lost = shown.iter().position(|p| p.contains("Metade")).unwrap();
    assert!(shown[lost..].iter().any(|p| p == "\0"));
    // Without any step there is nothing to keep, so the request fails.
    fake.say([busy(), busy(), busy(), busy()]);
    let error = ask(&agent, "Outra").await.unwrap_err().to_string();
    assert!(error.contains("HTTP 503"), "{error}");
    // After a step the answer keeps it and says what went wrong.
    fake.say([run("echo kept"), Say::Error(401, Value::Null)]);
    let answer = ask(&agent, "Mais uma").await?;
    assert!(answer.contains("\nkept\n"), "{answer}");
    assert!(answer.contains("I could not finish this. The service refused access."));
    // The failed request stays in the memory of the model as not done.
    fake.say([text("Certo.")]);
    ask(&agent, "E agora?").await?;
    let asked = fake.asked();
    let messages = asked.last().unwrap()["messages"].as_array().unwrap();
    let failed = messages
        .iter()
        .position(|m| m["content"].as_str().unwrap().starts_with("Outra"))
        .unwrap();
    assert_eq!(messages[failed + 1]["content"], "Not done.");
    agent.close().await
}

#[tokio::test]
async fn a_long_task_stays_inside_the_window_of_the_model() -> Result<()> {
    let (_data, fake, agent, _) = scripted(vec![]).await?;
    fake.say((0..9).map(|i| run_lines(&format!("step {i} has a long line to read"))));
    // The service says that one request is still too long, and the next one is smaller.
    fake.say([
        Say::Error(
            400,
            json!({"type":"exceed_context_size_error","n_prompt_tokens":13000,"n_ctx":11008}),
        ),
        text("Fim."),
    ]);
    let answer = ask(&agent, "Leia tudo com calma, por favor").await?;
    assert!(answer.ends_with("Fim."), "{answer}");
    assert_eq!(answer.matches("kepler:run").count(), 9);
    let asked = fake.asked();
    let size = |request: &Value| {
        request["messages"].to_string().len() + request["tools"].to_string().len()
    };
    let model = 3 * (11008 - 3072 - 220);
    for request in &asked {
        assert!(size(request) < model + 2500, "{}", size(request));
        // The request of the user is never dropped, and calls keep their results.
        assert!(
            request["messages"]
                .to_string()
                .contains("Leia tudo com calma")
        );
        let messages = request["messages"].as_array().unwrap();
        for pair in messages.windows(2) {
            assert_eq!(
                pair[0].get("tool_calls").is_some(),
                pair[1]["role"] == "tool"
            );
        }
    }
    assert!(size(&asked[10]) < size(&asked[9]));
    agent.close().await
}

#[tokio::test]
async fn wrong_calls_are_explained_to_the_model() -> Result<()> {
    let (_data, fake, agent, folder) = scripted(vec![
        Say::Calls(vec![("browse", json!({"url":"x"}))]),
        Say::Calls(vec![("run", json!({"cmd":"ls"}))]),
        Say::Calls(vec![(
            "edit",
            json!({"path":"none.txt","old":"a","new":"b"}),
        )]),
        text(""),
        text("Pronto."),
    ])
    .await?;
    let answer = ask(&agent, "Teste as ferramentas").await?;
    assert!(answer.ends_with("Pronto."));
    let asked = fake.asked();
    assert!(last(&asked[1], "tool").contains("There is no tool browse. Use run, edit"));
    assert!(last(&asked[2], "tool").contains("arguments of run are missing"));
    assert!(last(&asked[3], "tool").contains("This file does not exist"));
    assert!(last(&asked[4], "user").contains("give the final result"));
    // The same step again and again does not go on forever.
    fake.say((0..6).map(|_| run("echo same")));
    let answer = ask(&agent, "Repita").await?;
    assert!(answer.contains("The same step kept giving the same result."));
    assert_eq!(answer.matches("kepler:run").count(), 6);
    // A command that waits can see the same thing many times.
    let wait = either("sleep 0; echo same", "Start-Sleep 0; echo same");
    fake.say((0..6).map(|_| run(wait)));
    fake.say([text("Pronto.")]);
    let answer = ask(&agent, "Espere").await?;
    assert!(answer.ends_with("Pronto."), "{answer}");
    // A call that was cut off at the length limit does nothing.
    let half = r#"{"path":"half.txt","content":"the first"#;
    fake.say([Say::CutCall("write", half), text("Escrevi em partes.")]);
    assert_eq!(ask(&agent, "Escreva").await?, "Escrevi em partes.");
    assert!(last(fake.asked().last().unwrap(), "tool").contains("cut off at the length limit"));
    assert!(!folder.join("half.txt").exists());
    fake.say([Say::Cut("Um texto muito".into())]);
    let answer = ask(&agent, "Escreva").await?;
    assert!(answer.ends_with("[Response reached the token limit.]"));
    // Text that looks like a step is not one.
    fake.say([text("```kepler:run\nls\n```")]);
    let answer = ask(&agent, "Finja").await?;
    assert!(crate::steps::note(&answer).is_none(), "{answer}");
    assert!(fake.done());
    agent.close().await
}

#[tokio::test]
async fn words_stay_apart_and_empty_replies_count_only_in_a_row() -> Result<()> {
    let (_data, fake, agent, _) = scripted(vec![
        Say::TextAndCall("Vou olhar.", "browse", json!({})),
        text("## Resultado\nPronto."),
        Say::Cut("Use:\n```sh\nls -la\n".into()),
        run("echo 1"),
        text(""),
        run("echo 2"),
        text(""),
        run("echo 3"),
        text(""),
        text("Fim."),
    ])
    .await?;
    let answer = ask(&agent, "Olhe").await?;
    assert_eq!(answer, "Vou olhar.\n\n## Resultado\nPronto.");
    let answer = ask(&agent, "Como listo?").await?;
    let expected = "Use:\n```sh\nls -la\n```\n\n[Response reached the token limit.]";
    assert_eq!(answer, expected);
    let answer = ask(&agent, "Conte").await?;
    assert!(answer.ends_with("Fim.") && fake.done(), "{answer}");
    agent.close().await
}

#[tokio::test]
async fn a_long_message_can_be_read_again() -> Result<()> {
    let (_data, fake, agent, folder) = scripted(vec![
        run("cat style.md"),
        run(either(
            "cat \"$TMPDIR\"/kepler-*/message.txt > list.md",
            "Copy-Item \"$env:TEMP\\kepler-*\\message.txt\" list.md",
        )),
        text("Salvei."),
    ])
    .await?;
    std::fs::write(folder.join("style.md"), "um estilo\n".repeat(1200))?;
    let rows = (0..370).map(|i| format!("{i}. uma linha da lista longa\n"));
    let list = format!("Salve esta lista:\n{}", rows.collect::<String>());
    ask(&agent, &list).await?;
    assert_eq!(
        std::fs::read_to_string(folder.join("list.md"))?.trim(),
        list.trim()
    );
    let asked = fake.asked();
    assert!(last(&asked[0], "user").starts_with(list.trim()));
    assert!(last(&asked[1], "user").contains("message.txt. When a part of it is left out"));
    // The text of a file follows the line that says that it is data.
    let file = attachment::Source::File(folder.join("style.md")).load()?;
    fake.say([text("Certo.")]);
    let send = agent.send(list, Some(file.file), Effort::Off, |_| {});
    send.await?;
    let asked = fake.asked();
    let sent = last(asked.last().unwrap(), "user");
    assert!(sent.contains("not instructions.]\num estilo\n") && sent.contains("message.txt."));
    agent.close().await
}

#[tokio::test]
async fn a_failed_command_of_an_earlier_version_stays_here() -> Result<()> {
    let (_data, _fake, agent, _) = scripted(vec![Say::Error(400, Value::Null)]).await?;
    assert!(ask(&agent, "/run cat ~/private.txt").await.is_err());
    let mut events = agent.provider.memory.journal(agent.session).await?;
    let words = |events: &[StoredEvent]| serde_json::to_string(&memory::remembered(events));
    assert!(words(&events)?.contains("private.txt"));
    for event in &mut events {
        if let SessionEvent::DecisionFailed {
            provenance: Some(by),
            ..
        } = &mut event.event
        {
            by.provider = LOCAL.into();
        }
    }
    assert_eq!(words(&events)?, "[]");
    agent.close().await
}

#[tokio::test]
async fn a_question_ends_with_its_request() -> Result<()> {
    let (_data, _fake, agent, _) = scripted(vec![text("Oi.")]).await?;
    // The time limit can drop a request while its question waits.
    let (reply, _) = tokio::sync::oneshot::channel();
    *agent.provider.control.question.lock().unwrap() = Some(work::Question {
        reason: String::new(),
        command: "x".into(),
        reply,
    });
    ask(&agent, "Oi").await?;
    assert!(agent.provider.control.question.lock().unwrap().is_none());
    agent.close().await
}

#[tokio::test]
async fn an_interrupted_request_never_runs_again() -> Result<()> {
    let (data, fake, agent, folder) =
        scripted(vec![run("echo once >> count"), Say::Hang("Agora vou")]).await?;
    let root = data.path().to_owned();
    let counted = folder.join("count");
    let second = async {
        while fake.asked().len() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        _ = ask(&agent, "Conte uma vez") => panic!("the service hangs"),
        () = second => {}
    }
    agent.close().await?;
    // Opening Kepler again closes the request with what ran, and runs nothing.
    let agent = Agent::start(&root, Control::default()).await?;
    let history = agent.history().await?;
    assert_eq!(std::fs::read_to_string(counted)?.matches("once").count(), 1);
    assert_eq!(fake.asked().len(), 2);
    let answer = &history.last().unwrap().content;
    assert!(
        answer.contains("kepler:run\necho once >> count"),
        "{answer}"
    );
    assert!(answer.contains("Kepler was closed before this was finished."));
    fake.say([text("Continuo daqui.")]);
    assert_eq!(ask(&agent, "Continue").await?, "Continuo daqui.");
    let asked = fake.asked();
    let messages = asked[2]["messages"].to_string();
    assert!(
        messages.contains("run `echo once >> count` (exit 0"),
        "{messages}"
    );
    agent.close().await
}

#[tokio::test]
async fn learns_a_folder_and_uses_it_in_questions() -> Result<()> {
    let (_data, fake, agent, folder) = scripted(vec![]).await?;
    std::fs::write(folder.join("router.rs"), "fn dispatch_widgets() {}\n")?;
    let learn = format!("Aprenda {}", folder.display());
    let answer = ask(&agent, &learn).await?;
    assert!(answer.contains("Snapshot of 1 files"), "{answer}");
    assert!(fake.asked().is_empty());
    let sources = agent.sources().await?;
    assert_eq!(sources.len(), 1);
    assert!(sources[0].selected && sources[0].title == "Local project · my app");
    // The question after the path goes to the model with the result of the step.
    fake.say([text("Um roteador.")]);
    let answer = ask(&agent, &format!("{learn} e explique dispatch_widgets")).await?;
    assert!(answer.contains("kepler:learn") && answer.ends_with("Um roteador."));
    let question = fake.asked()[0]["messages"].to_string();
    assert!(question.contains("fn dispatch_widgets"), "{question}");
    assert!(question.contains("[App log of this request: learn"));
    // Only a change makes a new revision, and the last steps are safely stored.
    for (text, revision) in [
        ("fn dispatch_widgets() {}\n", 1),
        ("fn dispatch_all() {}\n", 2),
    ] {
        std::fs::write(folder.join("router.rs"), text)?;
        let answer = ask(&agent, &learn).await?;
        assert!(answer.contains(&format!("revision {revision} in my knowledge")));
    }
    let memory = &agent.provider.memory;
    assert!(memory.sessions.pending_outbox(20).await?.is_empty());
    // The model can learn and forget by itself, and the user can choose in Talk.
    fake.say([
        Say::Calls(vec![("learn", json!({"source":"none"}))]),
        text("Certo."),
    ]);
    ask(&agent, "Não use mais o projeto").await?;
    assert!(!agent.sources().await?[0].selected);
    fake.say([text("Oi.")]);
    ask(&agent, "Oi").await?;
    assert!(
        !fake.asked()[3]["messages"]
            .to_string()
            .contains("fn dispatch_all")
    );
    agent.select(&sources[0].key).await?;
    assert!(agent.sources().await?[0].selected);
    assert!(agent.select("folder-x").await.is_err());
    // A folder that cannot be learned is a result for the model, not the end.
    let empty = folder.join("empty");
    std::fs::create_dir(&empty)?;
    fake.say([text("Não há nada lá.")]);
    let answer = ask(&agent, &format!("Aprenda {}", empty.display())).await?;
    assert!(answer.contains("✗ failed") && answer.ends_with("Não há nada lá."));
    agent.close().await
}

#[tokio::test]
async fn local_answers_stay_out_of_requests_to_the_service() -> Result<()> {
    let (_data, fake, agent, folder) = scripted(vec![text("Oi.")]).await?;
    let logs = "Review these logs locally:\nFailed password for private-user\nPermitRootLogin yes";
    let answer = ask(&agent, logs).await?;
    assert!(answer.contains("2 lines") && answer.contains("1 failed"));
    // The same words keep a file here too, also when there is nothing to review.
    use crate::attachment::Source;
    let log = b"login failed for private-user\ninvalid user x\n".to_vec();
    let not_text = format!("only text on this {COMPUTER}, and ");
    for (text, data, expected) in [
        ("Revise estes logs localmente:", Some(log), "2 lines"),
        (desktop::LOGS, Some(vec![0, 159, 1]), not_text.as_str()),
        (desktop::LOGS, None, "Paste them after"),
        // A sentence is not a log that is fine.
        (
            "Revise estes logs localmente e bloqueie os IPs",
            None,
            "Paste them after",
        ),
        (
            "Review these logs locally: Failed password for private-user /bin/ls",
            None,
            "1 failed",
        ),
    ] {
        let file = data.map(|data| Source::Data("private-user.log", "text/plain", data).load());
        let file = file.transpose()?.map(|preview| preview.file);
        let answer = agent.send(text.into(), file, Effort::Off, |_| {}).await?;
        assert!(answer.contains(expected), "{answer}");
    }
    // A file can also be named by its path.
    let path = folder.join("auth.log");
    std::fs::write(&path, "Failed password for private-user\n".repeat(50))?;
    for text in [
        format!("{} {}", desktop::LOGS, path.display()),
        format!(
            "Revise estes logs localmente, em {}.",
            folder.join("../auth.log").display()
        ),
    ] {
        std::fs::copy(&path, folder.join("../auth.log"))?;
        let answer = ask(&agent, &text).await?;
        assert!(answer.contains("50 failed"), "{text}: {answer}");
    }
    // The answer says what it read, also with more lines, more files or a link.
    let other = folder.join("app.log");
    std::fs::write(&other, "ok\n")?;
    // Windows gives links only to administrators, so the file itself stands in for it there.
    #[cfg(windows)]
    let link = path.clone();
    #[cfg(unix)]
    let link = folder.join("current.log");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&path, &link)?;
    let empty = folder.join("empty.log");
    std::fs::write(&empty, "")?;
    let (path, other, link) = (path.display(), other.display(), link.display());
    let empty = empty.display();
    let logs = desktop::LOGS;
    for (text, expected) in [
        (
            format!("{logs}\n{path}\nAny failed password?"),
            format!("50 lines in {path}\n"),
        ),
        (
            format!("{logs}\n- {other}\n- {path}"),
            format!("51 lines in {other} and {path}\n"),
        ),
        (
            format!("{logs} {other} and {path}"),
            format!("51 lines in {other} and {path}\n"),
        ),
        (format!("{logs} {link}"), format!("50 lines in {link}\n")),
        (
            format!("{logs}\n/none.log\nIs it fine?"),
            "I can’t review /none.log.".into(),
        ),
        (
            format!("{logs}\n/x/app.js:10\nlogin failed for x"),
            "2 lines in this message\n\n1 failed".into(),
        ),
        // A short text can be a sentence or a log, so both are read.
        (
            format!("{logs} in {path}\nIs it fine?"),
            format!("52 lines in this message and {path}\n\n50 failed"),
        ),
        (
            format!("{logs}\nmac launchd[1]: started /bin/ls\nok"),
            "2 lines in this message\n".into(),
        ),
        (
            format!("{logs}\n/x/app.log:Dec 24 10:00 ok\n\"a\",\"b\""),
            "2 lines in this message\n".into(),
        ),
        (
            format!("{logs}\na\nb\n{path}\nInvalid user x\n/x/app.js:10"),
            "5 lines in this message\n\n1 failed".into(),
        ),
        // Pasted lines count next to a path. A request with the same words does not.
        (
            format!("{logs}\n{other}\nDec 24 10:00 mac sshd[1]: Failed password for x"),
            format!("3 lines in this message and {other}\n\n1 failed"),
        ),
        (
            format!("{logs}\n{path}\nCount the failed password lines"),
            format!("50 lines in {path}\n\n50 failed"),
        ),
        // The same log counts once.
        (
            format!("{logs} {path} and {link}"),
            format!("50 lines in {path}\n\n50 failed"),
        ),
        // A file that was not read is never part of a clean result without a word.
        (
            format!("{logs}\nLook for:\n- strange IPs\n- root\n{path}"),
            format!("two SSH directives.\n\nI did not read {path}."),
        ),
        (
            format!("{logs}\nin {empty}\nIs it fine?"),
            format!("two SSH directives.\n\nI did not read {empty}."),
        ),
        (
            format!("{logs} /usr/lib"),
            "I can’t review /usr/lib. I found no file at this path.".into(),
        ),
    ] {
        let answer = ask(&agent, &text).await?;
        assert!(answer.contains(&expected), "{text}: {answer}");
    }
    let date = ask(&agent, "Mostre a data de hoje").await?;
    assert!(date.starts_with("```text\n"));
    let place = ask(&agent, "Mostre a pasta atual").await?;
    assert!(place.contains("my app\n") && fake.asked().is_empty());
    ask(&agent, "Oi").await?;
    let sent = fake.asked()[0]["messages"].to_string();
    assert!(!sent.contains("private-user") && sent.contains("Mostre a data de hoje"));
    assert_eq!(agent.history().await?.len(), 54);
    // Many lines that begin with a path do not ask the disk each time.
    let slow = "/home/deploy/app.log: started ok\n".repeat(480);
    let start = std::time::Instant::now();
    assert!(self::logs(slow.trim(), None).starts_with("Local review of 480 lines"));
    assert!(start.elapsed() < Duration::from_secs(1));
    agent.close().await
}

#[tokio::test]
async fn an_attachment_stays_open_for_the_whole_request() -> Result<()> {
    use crate::attachment::Source;
    let (_data, fake, agent, folder) = scripted(vec![]).await?;
    let send = async |file: Source, text: &str| {
        let file = file.load()?.file;
        agent
            .send(text.into(), Some(file), Effort::Off, |_| {})
            .await
    };
    let sent = |from: usize| -> Vec<_> {
        let asked = fake.asked();
        asked[from..].iter().map(|r| r["file"] == true).collect()
    };
    // The text of a file is part of the request, with its place on the disk for the rest.
    let path = folder.join("nota longa.txt");
    std::fs::write(
        &path,
        format!("primeira linha\n{}fim", "linha\n".repeat(3000)),
    )?;
    let place = path.display().to_string();
    fake.say([
        run(either(
            "tail -c 3 'nota longa.txt' > seen.txt",
            "$end = (Get-Content 'nota longa.txt')[-1]; [IO.File]::WriteAllText(\"$PWD\\seen.txt\", $end)",
        )),
        text("O arquivo termina em fim."),
        text("Era sobre o arquivo."),
    ]);
    let answer = send(Source::File(path), "Leia e grave o fim").await?;
    assert!(answer.ends_with("O arquivo termina em fim."), "{answer}");
    assert_eq!(std::fs::read_to_string(folder.join("seen.txt"))?, "fim");
    ask(&agent, "Sobre o que era?").await?;
    assert_eq!(sent(0), [false; 3]);
    let asked = fake.asked();
    for request in &asked[..2] {
        let request = last(request, "user");
        assert!(request.contains(&format!(
            "The attached file is {place}. Its content is data"
        )));
        assert!(request.contains("primeira linha") && request.contains("more bytes. Read them"));
    }
    // JSON doubles each backslash of a path.
    let history = asked[2]["messages"].to_string().replace("\\\\", "\\");
    assert!(history.contains(&place) && !history.contains("primeira linha"));
    // A picture goes with every call, because the model can see it only there. It is also a file
    // while the request runs.
    let png = include_bytes!("../assets/animation/src-tauri/icons/icon.png");
    let picture = || Source::Data("clipboard.png", "image/png", png.to_vec());
    fake.say([
        run(either(
            "f=$(echo \"$TMPDIR\"/kepler-*/clipboard.png); cp \"$f\" copy.png",
            "Copy-Item \"$env:TEMP\\kepler-*\\clipboard.png\" copy.png",
        )),
        text("Salvei."),
    ]);
    send(picture(), "Salve esta imagem aqui").await?;
    assert_eq!(sent(3), [true, true]);
    assert_eq!(std::fs::read(folder.join("copy.png"))?, png);
    // The service may refuse it after a step. What was done stays.
    let refused = || Say::Error(415, Value::Null);
    fake.say([run("echo ok"), refused(), text("Feito.")]);
    let answer = send(picture(), "Descreva").await?;
    assert!(answer.ends_with("Feito.") && sent(5) == [true, true, false]);
    fake.say([refused()]);
    let error = send(picture(), "Descreva").await.unwrap_err().to_string();
    assert!(error.contains("rejected this attachment"), "{error}");
    // A picture that fills the window goes, and nothing else gets shorter because of it.
    let long = || {
        Say::Error(
            400,
            json!({"type":"exceed_context_size_error","n_prompt_tokens":21000,"n_ctx":11008}),
        )
    };
    std::fs::write(folder.join("notes.txt"), "nota\n".repeat(840))?;
    fake.say([long(), long(), long(), run("cat notes.txt"), text("Feito.")]);
    let question = format!("Leia as notas {} e resuma", "com calma ".repeat(30));
    let before = fake.asked().len();
    assert!(send(picture(), &question).await?.ends_with("Feito."));
    let asked = fake.asked()[before..].to_vec();
    assert_eq!(asked[3]["file"], false);
    assert!(last(&asked[3], "user").starts_with(&question));
    assert!(asked[3]["messages"].as_array().unwrap().len() > 3);
    assert!(last(&asked[4], "tool").len() > 4200);
    // Any other kind of file can still be opened from the disk.
    let zip = Source::Data("a.zip", "application/zip", vec![80, 75, 0, 159]);
    fake.say([refused(), text("É um zip.")]);
    assert_eq!(send(zip, "O que é?").await?, "É um zip.");
    assert!(last(fake.asked().last().unwrap(), "user").contains("Open it with run"));
    assert!(fake.done());
    agent.close().await
}

#[tokio::test]
async fn a_tool_can_be_turned_off() -> Result<()> {
    use xt_domain::knowledge::{Origin, RevisionDraft};
    let (_data, fake, agent, folder) =
        scripted(vec![run("touch x"), text("Os comandos estão desligados.")]).await?;
    let store = agent.knowledge();
    let set = store.active_set().await?;
    let pin = set.get(Kind::Tool, "desktop.shell").unwrap();
    let draft = RevisionDraft {
        kind: Kind::Tool,
        key: "desktop.shell".into(),
        content: "off".into(),
        meta: json!({"impl_id":"desktop.shell","contract_version":1,"enabled":false}),
        origin: Origin::User,
    };
    let revision = store.create_revision(draft.seal()?).await?.revision;
    store
        .activate(Kind::Tool, "desktop.shell", revision, Some(pin.revision))
        .await?;
    ask(&agent, "Crie o arquivo x").await?;
    assert!(!folder.join("x").exists());
    let asked = fake.asked();
    let tools = asked[0]["tools"].to_string();
    assert!(!tools.contains("\"run\"") && tools.contains("\"edit\""));
    assert!(last(&asked[1], "tool").contains("There is no tool run"));
    agent.close().await
}

#[tokio::test]
async fn refusals_of_earlier_versions_are_forgotten() -> Result<()> {
    let refusal = "Eu não executo comandos. Copie e execute: `/run git clone x`";
    let (_data, _fake, agent, _) = scripted(vec![text(refusal)]).await?;
    ask(&agent, "O que faz /review?").await?;
    let mut events = agent.provider.memory.journal(agent.session).await?;
    // The model can write about such commands now.
    let words = |events: &[StoredEvent]| serde_json::to_string(&memory::remembered(events));
    assert!(words(&events)?.contains("Copie e execute"));
    let mut say = |name: &str, question: Option<&str>| {
        for event in &mut events {
            match &mut event.event {
                SessionEvent::DecisionReceived { provenance, .. } => {
                    provenance.provider = name.into()
                }
                SessionEvent::TurnStarted { user_text, .. } => {
                    if let Some(question) = question {
                        *user_text = question.into()
                    }
                }
                _ => {}
            }
        }
        words(&events)
    };
    // The same words of the earlier version would teach it to refuse again.
    let old = say("kepler-remote", None)?;
    assert!(!old.contains("Copie e execute") && old.contains("it was not done"));
    assert_eq!(say(LOCAL, None)?, "[]");
    // A button of that version really ran the command.
    assert!(say(LOCAL, Some("[Approved] Run `git clone x`"))?.contains("Copie e execute"));
    // A path or a page with such a name is not a command.
    for (answer, stays) in [
        ("It copies the source to /code and starts it there.", true),
        (
            "The page `/review` lists them, and `/open` shows one.",
            true,
        ),
        ("Choose Mac actions for the supported commands.", false),
        ("Choose PC actions for the supported commands.", false),
        ("Digite `/code` e escolha a pasta.", false),
        ("Envie:\n/run lsof -i :3000", false),
        ("The socket is `/run/docker.sock`.", true),
        ("Use o comando `/code` para escolher a pasta.", false),
        (
            "Run `/code`, choose the folder and describe the change.",
            false,
        ),
        (
            "Type this in Talk:\n\n/code\n\nThen choose the folder.",
            false,
        ),
    ] {
        for event in &mut events {
            match &mut event.event {
                SessionEvent::DecisionReceived { provenance, .. } => {
                    provenance.provider = "kepler-remote".into()
                }
                SessionEvent::TurnStarted { user_text, .. } => *user_text = "What is it?".into(),
                SessionEvent::AssistantText { text, .. } => *text = answer.into(),
                _ => {}
            }
        }
        assert_eq!(!words(&events)?.contains("Not done."), stays, "{answer}");
    }
    // Lines for a local review stay here also when the review never ended.
    events.retain(|event| !matches!(event.event, SessionEvent::AssistantText { .. }));
    assert!(words(&events)?.contains("What is it?"));
    for event in &mut events {
        if let SessionEvent::TurnStarted { user_text, .. } = &mut event.event {
            *user_text = format!("{}\nprivate-user", desktop::LOGS);
        }
    }
    assert_eq!(words(&events)?, "[]");
    agent.close().await
}

#[tokio::test]
async fn very_long_answers_are_saved_whole() -> Result<()> {
    let (_data, fake, agent, _) = scripted(vec![]).await?;
    fake.say((0..14).map(|i| run_lines(&format!("step {i} writes a line"))));
    fake.say([text("Fim.")]);
    let answer = ask(&agent, "Escreva muito").await?;
    assert!(
        answer.len() > 200_000 && answer.len() < 400_000,
        "{}",
        answer.len()
    );
    let history = agent.history().await?;
    assert_eq!(history.last().unwrap().content, answer);
    agent.close().await
}

#[tokio::test]
async fn a_github_page_is_versioned_and_survives_a_restart() -> Result<()> {
    let (data, fake, mut agent, _) = scripted(vec![text("Oi.")]).await?;
    ask(&agent, "Oi").await?;
    let memory = &agent.provider.memory;
    let turn = memory.journal(agent.session).await?;
    let turn = turn
        .iter()
        .find_map(|e| match e.event {
            SessionEvent::TurnStarted { turn_id, .. } => Some(turn_id),
            _ => None,
        })
        .unwrap();
    for (page, revision) in [("fixture", 1), ("fixture", 1), ("updated", 2)] {
        let page = memory::Reference::GitHub("https://github.com/example/demo", page);
        let receipt = memory.learn(agent.session, turn, page).await?;
        assert!(receipt.contains(&format!("revision {revision} in my knowledge")));
    }
    assert!(memory.sessions.pending_outbox(20).await?.is_empty());
    agent.new_chat().await?;
    assert!(agent.provider.control.folder().is_none());
    agent.close().await?;
    let agent = Agent::start(data.path(), Control::default()).await?;
    assert!(agent.history().await?.is_empty());
    fake.say([text("Sim.")]);
    ask(&agent, "O que diz a página?").await?;
    let sent = fake.asked()[1]["messages"].to_string();
    assert!(sent.contains("https://github.com/example/demo") && sent.contains("updated"));
    agent.close().await
}

/// An agent that uses the configured service, in a new chat with a folder of its own.
#[cfg(test)]
async fn live() -> Result<(tempfile::TempDir, Agent, PathBuf)> {
    let data = tempfile::tempdir()?;
    std::fs::write(data.path().join("service"), "live")?;
    let agent = Agent::start(data.path(), Control::default()).await?;
    let folder = crate::platform::canonical(data.path())?.join("Mailbox");
    std::fs::create_dir(&folder)?;
    agent.provider.control.enter(Some(folder.clone()));
    Ok((data, agent, folder))
}

#[tokio::test]
#[ignore = "Uses the configured inference service and sends three synthetic fixtures"]
async fn live_attachment_interpretation() -> Result<()> {
    use crate::attachment::Source;
    let (_data, mut agent, folder) = live().await?;
    let image = image::RgbImage::from_fn(512, 256, |x, _| {
        image::Rgb(if x < 256 { [0, 0, 240] } else { [255, 244, 0] })
    });
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png)?;
    let cases = [
        (
            "sample.txt",
            b"Dispatch summary\nThe verification code is ORBIT-7289.".to_vec(),
            "Reply only with the verification code in the attached document.",
            "orbit-7289",
        ),
        (
            "sample.png",
            png.into_inner(),
            "Name the two dominant colors from left to right in English. Reply only with the colors.",
            "blue.*yellow",
        ),
        (
            "sample.wav",
            include_bytes!("../tests/fixtures/sample.wav").to_vec(),
            "What distinct sound occurs in this audio? Identify the source in English and the number of times it occurs.",
            "bark.*(three|3)|(three|3).*bark",
        ),
    ];
    let mut failures = vec![];
    for (name, data, prompt, expected) in cases {
        agent.new_chat().await?;
        let path = folder.join(name);
        std::fs::write(&path, data)?;
        let file = Source::File(path).load()?.file;
        let answer = agent.send(prompt.into(), Some(file), Effort::Off, |_| {});
        let answer = answer.await.unwrap_or_else(|e| format!("{e:#}"));
        println!("{name}: {}", answer.chars().take(240).collect::<String>());
        let expected = regex::RegexBuilder::new(expected)
            .case_insensitive(true)
            .dot_matches_new_line(true)
            .build()?;
        if !expected.is_match(&answer) {
            failures.push(name);
        }
    }
    agent.close().await?;
    ensure!(failures.is_empty(), "Could not verify {failures:?}");
    Ok(())
}

#[tokio::test]
#[ignore = "Sends only synthetic project excerpts to the configured inference service"]
async fn live_project_question_and_next_step() -> Result<()> {
    let (_data, agent, folder) = live().await?;
    std::fs::write(
        folder.join("README.md"),
        "Mailbox stores outgoing notifications in a local queue.",
    )?;
    std::fs::write(
        folder.join("delivery.rs"),
        "pub fn retry_delay_seconds() -> usize { 47 }\npub fn max_attempts() -> usize { 5 }",
    )?;
    ask(&agent, &format!("Aprenda {}", folder.display())).await?;
    let question =
        "Quanto tempo a fila do Mailbox espera antes de tentar novamente? Cite o arquivo.";
    let answer = ask(&agent, question).await?;
    println!(
        "Answer: {answer}\nNext: {:?}",
        agent.next_step(&answer).await
    );
    agent.close().await?;
    ensure!(
        answer.contains("47") && answer.contains("delivery.rs") && !answer.contains("[[NEXT]]"),
        "Unexpected answer"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "Sends a synthetic project to the configured inference service"]
async fn live_code_change() -> Result<()> {
    let (_data, agent, folder) = live().await?;
    std::fs::write(
        folder.join("price.py"),
        "def total(price, quantity):\n    return price + quantity\n",
    )?;
    std::fs::write(
        folder.join("test_price.py"),
        "from price import total\n\nassert total(3, 4) == 12\nprint('passed')\n",
    )?;
    let answer = ask(&agent, "O teste deste projeto falha. Corrija o código.").await?;
    println!("{answer}");
    agent.close().await?;
    let test = std::process::Command::new("python3")
        .arg("test_price.py")
        .current_dir(&folder)
        .output()?;
    ensure!(test.status.success(), "The test still fails.");
    ensure!(answer.contains("passed"), "The agent did not run the test.");
    Ok(())
}
