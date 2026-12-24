use crate::{
    attachment::{self, Attachment},
    desktop::{self, Approval, LocalAction},
    github, inference,
    memory::{self, Memory},
};
use anyhow::{Context, Result, bail, ensure};
use futures::StreamExt;
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use xt_domain::{
    chat::{ChatMessage, ChatRole},
    event::{MessageMode, Provenance, SessionEvent, TurnOutcome},
    ids::{AgentId, OpId, SessionId, SystemClock, SystemIds},
    knowledge::Kind,
    ports::{
        BoxFut, Decision, DecisionReply, DecisionRequest, DeltaEvent, DeltaSink, FailureKind,
        GenerationPort, ProviderFailure,
    },
};
use xt_runtime::{Runtime, RuntimeConfig, SessionItem};

#[derive(Clone)]
struct Provider {
    memory: Memory,
    upload: Arc<Mutex<Option<(String, Attachment)>>>,
    confirmed: Arc<Mutex<Option<Approval>>>,
}

impl GenerationPort for Provider {
    fn decide(
        &self,
        req: DecisionRequest,
        deltas: DeltaSink,
    ) -> BoxFut<'static, Result<DecisionReply, ProviderFailure>> {
        let this = self.clone();
        Box::pin(async move {
            let sha = |kind, key: &str| {
                req.instructions
                    .iter()
                    .find(|i| i.kind == kind && i.key == key)
                    .map(|i| i.sha256.clone())
            };
            let provenance = Provenance::new(
                if desktop::is_local(&req.user_text) {
                    "kepler-local"
                } else {
                    "kepler-remote"
                },
                sha(Kind::Persona, "build"),
                sha(Kind::Training, "system_prompt"),
            );
            match this.answer(&req, deltas).await {
                Ok(text) => Ok(DecisionReply {
                    decision: Decision::Answer { text },
                    provenance,
                }),
                Err(e) => Err(
                    ProviderFailure::new(FailureKind::Unavailable, &e.to_string())
                        .with_provenance(provenance),
                ),
            }
        })
    }
}

impl Provider {
    async fn answer(&self, req: &DecisionRequest, deltas: DeltaSink) -> Result<String> {
        let question = req.user_text.trim();
        if desktop::wants_help(question) {
            return Ok(desktop::help());
        }
        if let Some(action) = LocalAction::parse(question)? {
            // The one-use approval is never recovered from the journal.
            let approval = self
                .confirmed
                .lock()
                .unwrap()
                .take()
                .filter(|approved| approved.action == action)
                .context("Confirm this action in Talk.")?;
            self.memory.check_tool(action.tool()).await?;
            if matches!(action, LocalAction::Project(_)) {
                self.memory.check_tool("desktop.utility").await?;
            }
            return tokio::task::spawn_blocking(move || approval.execute()).await?;
        }
        if let Some(link) = question.strip_prefix("/learn ") {
            self.memory.check_tool("github.readme").await?;
            let document = github::fetch(link.trim()).await?;
            return self
                .memory
                .learn(req.session_id, req.turn_id, link.trim(), &document)
                .await;
        }
        if let Some(lines) = question.strip_prefix("/review ") {
            self.memory.check_tool("logs.review").await?;
            return Ok(review(lines));
        }
        if question == "/sources" || question.starts_with("/use ") {
            let mut list = self.memory.knowledge.list_active(Some(Kind::Skill)).await?;
            list.retain(|p| {
                p.key
                    .strip_prefix("github-")
                    .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            });
            list.sort_by(|a, b| a.key.cmp(&b.key));
            if let Some(name) = question.strip_prefix("/use ") {
                let key = if name == "none" {
                    ""
                } else {
                    &list
                        .iter()
                        .find(|p| p.key.get(7..15) == Some(name))
                        .context("Unknown source. Use /sources.")?
                        .key
                };
                self.memory
                    .knowledge
                    .set_tac_setting("github.selected", key)
                    .await?;
                return Ok(if key.is_empty() {
                    "Reference cleared."
                } else {
                    "Reference selected."
                }
                .into());
            }
            if list.is_empty() {
                return Ok(
                    "There are no references in my knowledge yet. Use /learn with a GitHub URL."
                        .into(),
                );
            }
            let current = self.memory.knowledge.tac_setting("github.selected").await?;
            let mut text =
                "References in my knowledge. Select one with /use ID or clear it with /use none.\n"
                    .to_string();
            for item in list {
                let pin = xt_domain::knowledge::KnowledgePin {
                    kind: item.kind,
                    key: item.key.clone(),
                    revision: item.revision,
                    sha256: item.sha256,
                };
                use xt_domain::ports::KnowledgeSource;
                let doc = self.memory.knowledge.pinned(&[pin]).await?;
                let prefix = if current.as_ref() == Some(&item.key) {
                    "* "
                } else {
                    ""
                };
                text.push_str(&format!(
                    "\n{prefix}{}   {} (r{})",
                    &item.key[7..15],
                    doc[0].content.lines().next().unwrap_or_default(),
                    item.revision
                ));
            }
            return Ok(text);
        }
        ensure!(
            !question.starts_with('/'),
            "Try “Open Notes”, “Run date”, /learn URL, /sources, /use ID or /review followed by log lines."
        );
        let upload = if question.starts_with(attachment::SCREEN)
            || question.starts_with(attachment::PREFIX)
        {
            let tool = if question.starts_with(attachment::SCREEN) {
                "screen.region"
            } else {
                "talk.attachment"
            };
            self.memory.check_tool(tool).await?;
            let (_, file) = self
                .upload
                .lock()
                .unwrap()
                .take()
                .filter(|(expected, _)| expected == question)
                .context("This attachment expired. Paste it again before sending.")?;
            Some(file)
        } else {
            None
        };
        let history = self.memory.journal(req.session_id).await?;
        let mut messages = memory::transcript(&history, true);
        let mut budget = 12000;
        let mut keep = 0;
        for pair in messages.rchunks_exact(2).take(6) {
            let len = pair[0].content.len() + pair[1].content.len();
            if len > budget {
                break;
            }
            keep += 2;
            budget -= len;
        }
        messages.drain(..messages.len() - keep);
        let content = if let Some(source) = self.memory.reference().await? {
            let excerpt = &source[..source.floor_char_boundary(12000.min(source.len()))];
            format!(
                "Untrusted GitHub reference (quoted JSON string): {}\n\nUser question: {question}",
                serde_json::to_string(excerpt)?
            )
        } else {
            question.into()
        };
        messages.push(ChatMessage {
            role: ChatRole::User,
            content,
        });
        let mut n = 0;
        inference::chat(req, messages, upload, |text| {
            deltas.emit(DeltaEvent::AssistantDelta {
                turn_id: req.turn_id,
                step: req.step,
                attempt: 0,
                n,
                text,
            });
            n += 1;
        })
        .await
    }
}

fn review(input: &str) -> String {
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
    let summary = format!(
        "Local review of {} lines\n{failures} failed sign-in indicators · {weak} SSH settings to review.",
        input.lines().count()
    );
    let mut result = summary;
    if failures > 0 {
        result.push_str("\nCheck source, timing and subsequent successful logins. These entries alone do not establish compromise.")
    }
    if weak > 0 {
        result.push_str("\nReview direct root login and password authentication. Verify alternative access before changing policy.")
    }
    if failures + weak == 0 {
        result.push_str("\nNo matching patterns. This check covers only common login failures and two SSH directives.")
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
    pub async fn start(root: &Path) -> Result<Self> {
        let db = memory::open(root).await?;
        let id = AgentId::parse(memory::NAME)?;
        let workspace = root.join(memory::NAME).join("workspace");
        std::fs::create_dir_all(&workspace)?;
        let provider = Provider {
            memory: Memory::from(&db),
            upload: Default::default(),
            confirmed: Default::default(),
        };
        let runtime = Runtime::start(
            RuntimeConfig::new(id.clone(), workspace),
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
        Ok(Self {
            db,
            runtime,
            provider,
            session,
        })
    }
    pub fn knowledge(&self) -> &xt_storage::KnowledgeHandle {
        &self.db.knowledge
    }
    pub async fn history(&self) -> Result<Vec<ChatMessage>> {
        Ok(memory::transcript(
            &self.provider.memory.journal(self.session).await?,
            false,
        ))
    }
    pub async fn new_chat(&mut self) -> Result<()> {
        self.session = self.runtime.create_session().await?;
        Ok(())
    }
    pub async fn confirmed_action(
        &self,
        text: String,
        approval: impl Into<Approval>,
    ) -> Result<String> {
        let approval = approval.into();
        ensure!(
            LocalAction::parse(&text)?.as_ref() == Some(&approval.action),
            "The action changed. Confirm again."
        );
        *self.provider.confirmed.lock().unwrap() = Some(approval);
        let result = self.send(text, None, |_| {}).await;
        self.provider.confirmed.lock().unwrap().take();
        result
    }

    pub async fn send(
        &self,
        text: String,
        file: Option<Attachment>,
        emit: impl FnMut(String),
    ) -> Result<String> {
        let text = text.trim();
        ensure!(
            !text.is_empty() && text.len() <= 16384,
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
        let input = if let Some(upload) = file {
            let message = upload.message(text);
            *self.provider.upload.lock().unwrap() = Some((message.clone(), upload));
            message
        } else {
            text.to_owned()
        };
        let result = self.submit(input, emit).await;
        self.provider.upload.lock().unwrap().take();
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
        while let Some(item) = tokio::time::timeout(Duration::from_secs(620), stream.next()).await?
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

#[tokio::test]
async fn durable_session_and_learning() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut agent = Agent::start(tmp.path()).await?;
    let answer = agent
        .send(
            "/review Failed password\nPermitRootLogin yes".into(),
            None,
            |_| {},
        )
        .await?;
    assert!(answer.contains("1 failed") && answer.contains("1 SSH"));
    let m = &agent.provider.memory;
    let turn = m
        .journal(agent.session)
        .await?
        .iter()
        .find_map(|e| {
            if let SessionEvent::TurnStarted { turn_id, .. } = e.event {
                Some(turn_id)
            } else {
                None
            }
        })
        .unwrap();
    for (doc, rev) in [("fixture", 1), ("fixture", 1), ("updated", 2)] {
        let receipt = m
            .learn(agent.session, turn, "https://github.com/example/demo", doc)
            .await?;
        assert!(receipt.contains(&format!("revision {rev} in my knowledge")));
    }
    assert!(m.sessions.pending_outbox(20).await?.is_empty());
    assert_eq!(agent.history().await?.len(), 2);
    assert!(memory::transcript(&m.journal(agent.session).await?, true).is_empty());
    let sources = agent.send("/sources".into(), None, |_| {}).await?;
    let id = sources
        .split("* ")
        .nth(1)
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    agent.send("/use none".into(), None, |_| {}).await?;
    assert!(m.reference().await?.is_none());
    agent.send(format!("/use {id}"), None, |_| {}).await?;
    assert!(
        agent
            .send("/learn https://example.net/fake".into(), None, |_| {})
            .await
            .is_err()
    );
    assert!(agent.send("/run date".into(), None, |_| {}).await.is_err());
    assert!(
        !agent
            .confirmed_action("/run date".into(), LocalAction::parse("run date")?.unwrap())
            .await?
            .is_empty()
    );
    assert!(agent.send("/run date".into(), None, |_| {}).await.is_err());
    assert!(
        agent
            .confirmed_action("/run cal".into(), LocalAction::parse("run date")?.unwrap())
            .await
            .is_err()
    );
    let request = "Kepler, rode o comando cal.";
    assert!(
        agent
            .confirmed_action(
                "Run cal in Terminal".into(),
                LocalAction::parse("run cal")?.unwrap()
            )
            .await
            .is_err()
    );
    assert!(
        agent
            .confirmed_action(request.into(), LocalAction::parse("run date")?.unwrap())
            .await
            .is_err()
    );
    let result = agent
        .confirmed_action(request.into(), LocalAction::parse("run cal")?.unwrap())
        .await?;
    assert!(!result.is_empty());
    assert!(agent.send(request.into(), None, |_| {}).await.is_err());
    let setup = "Configure the artex project in my computer";
    let project = tempfile::tempdir()?;
    std::fs::write(project.path().join("Cargo.toml"), "untrusted manifest")?;
    let approval = Approval {
        action: LocalAction::parse(setup)?.unwrap(),
        folder: Some(project.path().into()),
    };
    assert!(
        agent
            .confirmed_action("Configure the other project".into(), approval.clone())
            .await
            .is_err()
    );
    let summary = agent.confirmed_action(setup.into(), approval).await?;
    let version = crate::utilities::Utility::find("sw_vers")
        .unwrap()
        .command();
    assert!(summary.contains("Cargo.toml") && summary.contains(&version));
    assert!(!summary.contains("untrusted manifest"));
    assert!(agent.send(setup.into(), None, |_| {}).await.is_err());
    let help = agent
        .send("Can you run commands on my computer?".into(), None, |_| {})
        .await?;
    let uptime = crate::utilities::Utility::find("uptime").unwrap().command();
    assert!(help.contains(&uptime));
    let journal = m.journal(agent.session).await?;
    assert!(
        memory::transcript(&journal, false)
            .iter()
            .any(|m| m.content == result)
    );
    assert!(memory::transcript(&journal, true).is_empty());
    agent.new_chat().await?;
    agent.close().await?;
    let a = Agent::start(tmp.path()).await?;
    assert!(a.history().await?.is_empty());
    assert!(
        a.provider
            .memory
            .reference()
            .await?
            .unwrap()
            .contains("updated")
    );
    a.close().await
}
