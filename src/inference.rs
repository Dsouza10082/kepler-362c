//! The remote chat service, with its native tool calls.
use crate::{attachment::Attachment, credentials};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, header::ACCEPT, multipart};
use serde_json::{Value, json};
use std::{
    fmt,
    path::Path,
    time::{Duration, Instant},
};

const BASE: &str = "https://inference.tacflow.ai/v1";
/// A queued request with a long prompt stays silent for a while before its first word.
const SILENCE: Duration = Duration::from_secs(240);
/// Used when the service does not tell the size of its context window.
const CONTEXT: usize = 8192;

pub fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent("Kepler-362c/0.1")
        // Offline tests use a local stand-in for the service.
        .https_only(!cfg!(test))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(SILENCE)
        .timeout(Duration::from_secs(30 * 60))
        .build()?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    #[default]
    Off,
    Low,
    High,
    #[serde(rename = "xhigh")]
    Max,
}
impl Effort {
    pub const LEVELS: [Self; 4] = [Self::Off, Self::Low, Self::High, Self::Max];
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Low => "Low",
            Self::High => "High",
            Self::Max => "Maximum",
        }
    }
    fn kwargs(self) -> Value {
        json!({"enable_thinking": self!=Self::Off, "reasoning_effort":self})
    }
    /// Room for the reply. A new file needs more than an ordinary answer.
    fn tokens(self) -> usize {
        match self {
            Self::Off | Self::Low => 3072,
            Self::High => 6144,
            Self::Max => 8192,
        }
    }
}

/// The conversation no longer fits in the context window.
#[derive(Debug)]
pub struct TooLong {
    pub tokens: usize,
}
impl fmt::Display for TooLong {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "This request is too long for the service.")
    }
}
impl std::error::Error for TooLong {}

/// A failure that often passes by itself, such as a full queue or a lost connection.
#[derive(Debug)]
pub struct Unsteady(String);
impl fmt::Display for Unsteady {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Unsteady {}

/// The service does not take this attachment.
#[derive(Debug)]
pub struct Refused(&'static str);
impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for Refused {}

fn unsteady(message: impl Into<String>) -> anyhow::Error {
    Unsteady(message.into()).into()
}

#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    id: String,
    context: usize,
}

impl Model {
    fn read(models: &Value) -> Result<Self> {
        models["data"]
            .as_array()
            .and_then(|list| {
                list.iter()
                    .find(|m| m["id"].as_str().is_some_and(|id| !id.trim().is_empty()))
            })
            .map(|m| Self {
                id: m["id"].as_str().unwrap_or_default().to_owned(),
                context: m["meta"]["n_ctx"]
                    .as_u64()
                    .map_or(CONTEXT, |n| (n as usize).max(2048)),
            })
            .context("No chat model available.")
    }

    fn reply(&self, effort: Effort) -> usize {
        effort.tokens().min(self.context / 2)
    }

    /// Tokens left for instructions, tools and the conversation.
    pub fn room(&self, effort: Effort) -> usize {
        self.context - self.reply(effort) - self.context / 50
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    pub calls: Vec<Call>,
    /// A question that the user could ask next.
    pub hint: Option<String>,
    /// The reply reached its token limit.
    pub cut: bool,
}

/// What the service understood in a recording.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Heard {
    pub text: String,
    /// The request after the name, or nothing when only the name was said. None when the sentence
    /// does not start with the name.
    pub command: Option<String>,
}

/// Where the model runs. Tests replace the address with a local stand-in.
#[derive(Clone)]
pub struct Service {
    base: String,
    key: Option<String>,
}

impl Service {
    #[cfg(not(test))]
    pub fn new(_: &Path) -> Self {
        Self::remote()
    }

    /// The address of a stand-in, or one that nobody answers. Only a live test writes "live".
    #[cfg(test)]
    pub fn new(root: &Path) -> Self {
        let address = std::fs::read_to_string(root.join("service"));
        let address = address.unwrap_or_else(|_| "http://127.0.0.1:9".into());
        if address == "live" {
            return Self::remote();
        }
        Self {
            base: address,
            key: Some("test".into()),
        }
    }

    pub fn remote() -> Self {
        Self {
            base: BASE.into(),
            key: None,
        }
    }

    fn key(&self) -> Result<String> {
        match &self.key {
            Some(key) => Ok(key.clone()),
            None => Ok(credentials::read()?.expose().to_owned()),
        }
    }

    async fn fetch(&self, path: &str) -> Result<Value> {
        let reply = client()?
            .get(format!("{}/{path}", self.base))
            .bearer_auth(self.key()?)
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|_| unsteady("Could not reach the service."))?;
        match reply.status().as_u16() {
            200 => reply.json().await.context("Invalid service response."),
            401 | 403 => bail!("Access denied. Check the key in Settings."),
            status @ (429 | 500..) => Err(unsteady(format!("The service returned HTTP {status}."))),
            status => bail!("The service returned HTTP {status}."),
        }
    }

    pub async fn model(&self) -> Result<Model> {
        Model::read(&self.fetch("models").await?)
    }

    pub async fn status(&self) -> Result<String> {
        self.model().await?;
        let queue = self.fetch("chat/status").await?;
        Ok(format!(
            "Connected   ·   {} active   ·   {} queued",
            queue["active"], queue["queued"]
        ))
    }

    /// Speech as text, from a WAV file of up to 60 seconds. With a `name` the service also tells
    /// whether the sentence starts with it.
    pub async fn transcribe(
        &self,
        wav: &[u8],
        language: &str,
        name: Option<&str>,
    ) -> Result<Heard> {
        let sound = multipart::Part::bytes(wav.to_vec())
            .file_name("speech.wav")
            .mime_str("audio/wav")?;
        let mut form = multipart::Form::new()
            .part("file", sound)
            .text("language", language.to_owned());
        if let Some(name) = name {
            form = form.text("wake_word", name.to_owned());
        }
        let post = client()?.post(format!("{}/audio/transcriptions", self.base));
        let refused = "The service cannot use this recording. Try it again in shorter parts.";
        let reply = self.voice(post.multipart(form), refused).await?;
        let heard: Value = reply.json().await.context("Invalid service response.")?;
        let field = |name: &str| heard[name].as_str().map(|text| text.trim().to_owned());
        Ok(Heard {
            text: field("text").context("Invalid service response.")?,
            command: field("command"),
        })
    }

    /// A text of up to 2,000 characters read aloud, as a WAV file.
    pub async fn speech(&self, text: &str, language: &str) -> Result<Vec<u8>> {
        let post = client()?.post(format!("{}/audio/speech", self.base));
        let body = json!({
            "model": "xtended-windows",
            "input": text,
            "language": language,
            "response_format": "wav",
        });
        let refused = "The service cannot read this text.";
        let mut reply = self.voice(post.json(&body), refused).await?;
        let mut sound = vec![];
        while let Some(bytes) = reply
            .chunk()
            .await
            .map_err(|_| unsteady("The connection to the service was lost."))?
        {
            sound.extend_from_slice(&bytes);
            ensure!(sound.len() <= 64 * 1024 * 1024, "Response limit exceeded.");
        }
        Ok(sound)
    }

    /// `refused` tells what is wrong when the service does not take the sound or the text.
    async fn voice(
        &self,
        post: reqwest::RequestBuilder,
        refused: &'static str,
    ) -> Result<reqwest::Response> {
        let reply = post
            .bearer_auth(self.key()?)
            .timeout(Duration::from_secs(90))
            .send()
            .await
            .map_err(|_| unsteady("Could not reach the service."))?;
        let status = reply.status().as_u16();
        if status != 200 {
            let error: Value = reply.json().await.unwrap_or_default();
            ensure!(!matches!(status, 400 | 413 | 415 | 422), refused);
            return Err(refusal(status, &error["error"], false));
        }
        Ok(reply)
    }

    pub async fn chat(
        &self,
        model: &Model,
        messages: &[Value],
        tools: &Value,
        file: Option<&Attachment>,
        effort: Effort,
        mut emit: impl FnMut(String),
    ) -> Result<Reply> {
        let body = json!({
            "model": model.id,
            "messages": messages,
            "tools": tools,
            "tool_choice": "auto",
            "stream": true,
            "max_tokens": model.reply(effort),
            "chat_template_kwargs": effort.kwargs(),
        });
        let post = client()?
            .post(format!("{}/chat/completions", self.base))
            .bearer_auth(self.key()?)
            .header(ACCEPT, "text/event-stream");
        let post = match file {
            Some(file) => post.multipart(form(file.clone(), &body)?),
            None => post.json(&body),
        };
        let mut response = post
            .send()
            .await
            .map_err(|_| unsteady("Could not reach the service."))?;
        let status = response.status().as_u16();
        if status != 200 {
            let error: Value = response.json().await.unwrap_or_default();
            return Err(refusal(status, &error["error"], file.is_some()));
        }
        ensure!(
            response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("text/event-stream")),
            "Expected a chat event stream."
        );
        let mut stream = Stream::default();
        let (started, mut first) = (Instant::now(), None);
        loop {
            let bytes = response
                .chunk()
                .await
                .map_err(|_| unsteady("The connection to the service was lost."))?
                .ok_or_else(|| unsteady("The service closed the stream before completion."))?;
            let done = stream.feed(&bytes, &mut emit)?;
            if stream.received > 0 {
                first.get_or_insert_with(|| started.elapsed());
            }
            if done {
                if std::env::var_os("KEPLER_SMOKE_TEST").is_some() {
                    let first = first.unwrap_or_default().as_secs_f32();
                    let all = started.elapsed().as_secs_f32();
                    eprintln!(
                        "[{first:.1}s to the first event, {all:.1}s in all] {}",
                        stream.usage
                    );
                }
                return Ok(stream.reply);
            }
        }
    }
}

fn refusal(status: u16, error: &Value, attached: bool) -> anyhow::Error {
    let message = error["message"].as_str().unwrap_or_default();
    if error["type"] == "exceed_context_size_error" || message.contains("context size") {
        let tokens = error["n_prompt_tokens"].as_u64().unwrap_or_default();
        return TooLong {
            tokens: tokens as usize,
        }
        .into();
    }
    match status {
        401 | 403 => {
            anyhow::anyhow!("The service refused access. Check the key in Settings.")
        }
        429 => unsteady("The service queue is full. Try again shortly."),
        413 if attached => {
            Refused("This file exceeds the service limit. Try a smaller file.").into()
        }
        400 | 415 | 422 if attached => {
            Refused("The service rejected this attachment. Try another format or a smaller file.")
                .into()
        }
        500.. => unsteady(format!("The service returned HTTP {status}.")),
        _ => {
            anyhow::anyhow!("The service returned HTTP {status}. Check the input and model status.")
        }
    }
}

fn form(file: Attachment, body: &Value) -> Result<multipart::Form> {
    let len = file.bytes.len() as u64;
    let part = multipart::Part::stream_with_length(file.bytes, len)
        .file_name(file.name)
        .mime_str(&file.mime)?;
    Ok(multipart::Form::new()
        .text("request", body.to_string())
        .part("file", part))
}

/// Server-sent events of one reply, shared by JSON and multipart requests.
#[derive(Default)]
struct Stream {
    line: Vec<u8>,
    received: usize,
    /// Text that may turn out to be the start of the marker.
    held: String,
    hint: Option<String>,
    reply: Reply,
    /// What the service tells about its work, for the smoke test.
    usage: String,
}

impl Stream {
    fn push(&mut self, text: &str, emit: &mut impl FnMut(String)) {
        const MARKER: &str = "\n[[NEXT]]";
        self.held.push_str(text);
        loop {
            if let Some(mut hint) = self.hint.take() {
                hint.push_str(&std::mem::take(&mut self.held));
                // The hint is one line. Anything after it belongs to the answer again.
                let Some((line, rest)) = hint.trim_start().split_once('\n') else {
                    self.hint = Some(hint);
                    return;
                };
                self.reply.hint = crate::suggestion::validate(line);
                self.held = format!("\n{rest}");
            }
            let marker = self.held.find(MARKER);
            let end = marker.unwrap_or_else(|| {
                let start = (1..MARKER.len())
                    .rev()
                    .find(|&n| self.held.ends_with(&MARKER[..n]));
                self.held.len() - start.unwrap_or(0)
            });
            if end > 0 {
                let piece = self.held.drain(..end).collect::<String>();
                self.reply.text.push_str(&piece);
                emit(piece);
            }
            if marker.is_none() {
                return;
            }
            self.held.drain(..MARKER.len());
            self.hint = Some(String::new());
        }
    }

    /// The model sometimes writes the marker after other words, or as its only line.
    fn last_line(&mut self) {
        const MARKER: &str = "[[NEXT]]";
        let text = &self.reply.text;
        if self.reply.hint.is_none()
            && let Some(at) = text.rfind(MARKER)
            && let Some(hint) =
                crate::suggestion::validate(text[at + MARKER.len()..].trim_matches([' ', '*']))
        {
            let end = text[..at].trim_end_matches([' ', '*', '\n']).len();
            self.reply.text.truncate(end);
            self.reply.hint = Some(hint);
        }
    }

    /// True after the last event.
    fn feed(&mut self, bytes: &[u8], emit: &mut impl FnMut(String)) -> Result<bool> {
        self.received += bytes.len();
        ensure!(self.received <= 8 * 1024 * 1024, "Response limit exceeded.");
        for part in bytes.split_inclusive(|c| *c == b'\n') {
            self.line.extend_from_slice(part);
            if !part.ends_with(b"\n") {
                continue;
            }
            let raw = std::mem::take(&mut self.line);
            let Some(data) = std::str::from_utf8(&raw)?
                .trim()
                .strip_prefix("data:")
                .map(str::trim)
            else {
                continue;
            };
            if data == "[DONE]" {
                if !self.held.is_empty() {
                    self.reply.text.push_str(&self.held);
                    emit(std::mem::take(&mut self.held));
                }
                if let Some(hint) = self.hint.take() {
                    self.reply.hint = crate::suggestion::validate(&hint);
                }
                self.last_line();
                return Ok(true);
            }
            let chunk: Value =
                serde_json::from_str(data).context("Invalid event from the service.")?;
            if let Some(error) = chunk.get("error") {
                return Err(refusal(500, error, false));
            }
            for part in ["usage", "timings"] {
                if chunk[part].is_object() {
                    self.usage.push_str(&chunk[part].to_string());
                }
            }
            let choice = &chunk["choices"][0];
            if let Some(text) = choice["delta"]["content"]
                .as_str()
                .filter(|s| !s.is_empty())
            {
                self.push(text, emit);
            }
            for call in choice["delta"]["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
            {
                self.call(call)?;
            }
            self.reply.cut |= choice["finish_reason"] == "length";
        }
        Ok(false)
    }

    /// The name comes first and the arguments follow in pieces.
    fn call(&mut self, piece: &Value) -> Result<()> {
        let index = piece["index"].as_u64().unwrap_or_default() as usize;
        ensure!(index < 16, "Too many tool calls in one reply.");
        let calls = &mut self.reply.calls;
        calls.resize_with(calls.len().max(index + 1), Call::default);
        let call = &mut calls[index];
        if let Some(id) = piece["id"].as_str().filter(|id| !id.is_empty()) {
            call.id = id.into();
        }
        let function = &piece["function"];
        call.name
            .push_str(function["name"].as_str().unwrap_or_default());
        call.arguments
            .push_str(function["arguments"].as_str().unwrap_or_default());
        Ok(())
    }
}

#[cfg(test)]
fn stream(events: &[&str]) -> Result<(Reply, String)> {
    let (mut stream, mut visible) = (Stream::default(), String::new());
    let text: String = events
        .iter()
        .map(|e| format!("data: {e}\r\n\r\n"))
        .collect();
    // One byte at a time also splits characters and markers.
    for byte in text.bytes() {
        if stream.feed(&[byte], &mut |piece| visible.push_str(&piece))? {
            return Ok((stream.reply, visible));
        }
    }
    bail!("unfinished")
}

#[test]
fn reads_text_and_tool_calls_in_pieces() -> Result<()> {
    let (reply, visible) = stream(&[
        r#"{"choices":[{"delta":{"reasoning_content":"hidden","content":"café"}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a1","type":"function","function":{"name":"run","arguments":"{\"comm"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"and\":\"ls\"}"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"a2","function":{"name":"run","arguments":"{}"}}]}}]}"#,
        r#"{"choices":[{"finish_reason":"tool_calls","delta":{}}]}"#,
        "[DONE]",
    ])?;
    assert_eq!((visible.as_str(), reply.text.as_str()), ("café", "café"));
    let call = |id: &str, arguments: &str| Call {
        id: id.into(),
        name: "run".into(),
        arguments: arguments.into(),
    };
    assert_eq!(
        reply.calls,
        [call("a1", r#"{"command":"ls"}"#), call("a2", "{}")]
    );
    assert!(!reply.cut);
    let (reply, _) = stream(&[
        r#"{"choices":[{"finish_reason":"length","delta":{"content":"partial"}}]}"#,
        "[DONE]",
    ])?;
    assert!(reply.cut);
    assert!(stream(&["bad"]).is_err() && stream(&[]).is_err());
    let error = stream(&[r#"{"error":{"code":"failure"}}"#]).unwrap_err();
    assert!(error.is::<Unsteady>());
    Ok(())
}

#[test]
fn a_suggested_question_never_reaches_the_answer() -> Result<()> {
    let delta = |text: &str| json!({"choices":[{"delta":{"content":text}}]}).to_string();
    for (text, answer, hint) in [
        (
            "Check it.\n[[NEXT]] How does the cache expire?",
            "Check it.",
            Some("How does the cache expire?"),
        ),
        (
            "First.\n[[NEXT]] How does the cache expire?\nLast.",
            "First.\nLast.",
            Some("How does the cache expire?"),
        ),
        ("Ends in a\n[[NE", "Ends in a\n[[NE", None),
        ("A.\n[[NEXT]] Open Safari", "A.", None),
    ] {
        let (reply, visible) = stream(&[&delta(text), "[DONE]"])?;
        assert_eq!((reply.text.as_str(), visible.as_str()), (answer, answer));
        assert_eq!(reply.hint.as_deref(), hint, "{text}");
    }
    // Not on a line of its own, and an answer that is about the marker.
    let hint = Some("How does the cache expire?");
    for (text, answer, hint) in [
        ("Done. [[NEXT]] How does the cache expire?", "Done.", hint),
        (
            "Done.\n**[[NEXT]]** How does the cache expire?",
            "Done.",
            hint,
        ),
        ("[[NEXT]] How does the cache expire?", "", hint),
        (
            "The code looks for `[[NEXT]]` and keeps the question.",
            "",
            None,
        ),
    ] {
        let (reply, _) = stream(&[&delta(text), "[DONE]"])?;
        let answer = if hint.is_some() { answer } else { text };
        assert_eq!(reply.text, answer);
        assert_eq!(reply.hint.as_deref(), hint, "{text}");
    }
    Ok(())
}

#[test]
fn finds_the_model_and_the_size_of_its_window() -> Result<()> {
    let model = Model::read(&json!({"data":[{"id":" "},{"id":"demo","meta":{"n_ctx":11008}}]}))?;
    assert_eq!((model.id.as_str(), model.context), ("demo", 11008));
    assert_eq!(model.room(Effort::Off), 11008 - 3072 - 220);
    assert_eq!(model.room(Effort::Max), 11008 - 5504 - 220);
    let model = Model::read(&json!({"data":[{"id":"demo"}]}))?;
    assert_eq!(model.context, CONTEXT);
    assert!(Model::read(&json!({"data":[]})).is_err());
    Ok(())
}

#[test]
fn tells_apart_what_can_be_solved_without_the_user() {
    let long = json!({"type":"exceed_context_size_error","n_prompt_tokens":35631});
    let error = refusal(400, &long, false);
    assert_eq!(error.downcast_ref::<TooLong>().unwrap().tokens, 35631);
    for status in [429, 500, 503] {
        assert!(refusal(status, &Value::Null, false).is::<Unsteady>());
    }
    for (status, attached, message) in [
        (401, false, "key in Settings"),
        (400, false, "HTTP 400"),
        (415, true, "attachment"),
    ] {
        let error = refusal(status, &Value::Null, attached);
        assert!(!error.is::<Unsteady>() && error.to_string().contains(message));
    }
}

#[tokio::test]
async fn multipart_preserves_name_type_and_bytes() -> Result<()> {
    use crate::attachment::Source;
    use futures::StreamExt;
    let file = Source::Data("sound.wav", "audio/wav", vec![0, 255, 1, 17, 42])
        .load()?
        .file;
    let form = form(file, &json!({"stream":true}))?;
    let mut parts = form.into_stream();
    let mut bytes = vec![];
    while let Some(part) = parts.next().await {
        bytes.extend_from_slice(&part?);
    }
    let headers = String::from_utf8_lossy(&bytes).to_lowercase();
    assert!(headers.contains("name=\"request\"") && headers.contains("name=\"file\""));
    assert!(
        headers.contains("filename=\"sound.wav\"") && headers.contains("content-type: audio/wav")
    );
    assert!(bytes.windows(5).any(|s| s == [0, 255, 1, 17, 42]));
    Ok(())
}

#[test]
fn effort_sets_template_for_text_and_attachments() {
    for (level, name) in Effort::LEVELS
        .into_iter()
        .zip(["off", "low", "high", "xhigh"])
    {
        assert_eq!(
            level.kwargs(),
            json!({"enable_thinking":name!="off","reasoning_effort":name})
        );
    }
}

#[tokio::test]
#[ignore = "Verifies the reasoning levels with short synthetic requests to the configured service"]
async fn live_reasoning_levels() -> Result<()> {
    let service = Service::remote();
    let model = service.model().await?;
    for level in Effort::LEVELS {
        let messages = [json!({"role":"user","content":"Reply only with the result of 1+2."})];
        let reply = service
            .chat(&model, &messages, &json!([]), None, level, |_| {})
            .await?;
        println!("{level:?}: {}", reply.text);
        ensure!(reply.text.contains('3'), "Unexpected reply for {level:?}");
    }
    Ok(())
}
