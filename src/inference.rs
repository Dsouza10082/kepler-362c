use crate::{attachment::Attachment, credentials};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, header::ACCEPT, multipart};
use serde_json::{Value, json};
use std::time::Duration;
use xt_domain::{
    chat::{ChatMessage, GenerateRequest, OutputContract},
    ports::DecisionRequest,
};
use xt_model::openai_chat::request_body;

pub const BASE: &str = "https://inference.tacflow.ai/v1";

const DEADLINE: Duration = Duration::from_secs(430);

pub fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent("Kepler-362c/0.1")
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(DEADLINE)
        .build()?)
}

async fn fetch(client: &Client, key: &str, path: &str) -> Result<Value> {
    let reply = client
        .get(format!("{BASE}/{path}"))
        .bearer_auth(key)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .context("Could not reach the service.")?;
    match reply.status().as_u16() {
        200 => reply.json().await.context("Invalid service response."),
        401 | 403 => bail!("Access denied. Check the key in Settings."),
        status => bail!("The service returned HTTP {status}."),
    }
}

fn model_id(models: &Value) -> Result<String> {
    models["data"]
        .as_array()
        .and_then(|list| {
            list.iter()
                .filter_map(|m| m["id"].as_str())
                .find(|id| !id.trim().is_empty())
        })
        .map(str::to_owned)
        .context("No chat model available.")
}

pub async fn status() -> Result<String> {
    let c = client()?;
    let key = credentials::read()?;
    model_id(&fetch(&c, key.expose(), "models").await?)?;
    let queue = fetch(&c, key.expose(), "chat/status").await?;
    Ok(format!(
        "Connected   ·   {} active   ·   {} queued",
        queue["active"], queue["queued"]
    ))
}

fn body(request: &DecisionRequest, messages: Vec<ChatMessage>, model: String) -> Value {
    let mut body = request_body(&GenerateRequest {
        turn_id: request.turn_id,
        model,
        messages,
        instruction_segments: request.instructions.clone(),
        tools: vec![],
        output_contract: OutputContract::Text,
        max_output_tokens: Some(1536),
        deadline: DEADLINE,
    });
    body.as_object_mut().unwrap().remove("stream_options");
    body["chat_template_kwargs"] = json!({"enable_thinking":false,"reasoning_effort":"off"});
    body
}

fn upload_form(upload: Attachment, body: &Value) -> Result<multipart::Form> {
    let len = upload.bytes.len() as u64;
    let file = multipart::Part::stream_with_length(upload.bytes, len)
        .file_name(upload.name)
        .mime_str(&upload.mime)?;
    Ok(multipart::Form::new()
        .text("request", body.to_string())
        .part("file", file))
}

pub async fn chat(
    request: &DecisionRequest,
    messages: Vec<ChatMessage>,
    upload: Option<Attachment>,
    mut emit: impl FnMut(String),
) -> Result<String> {
    let key = credentials::read()?;
    let c = client()?;
    let model = model_id(&fetch(&c, key.expose(), "models").await?)?;
    let body = body(request, messages, model);
    let post = c
        .post(format!("{BASE}/chat/completions"))
        .bearer_auth(key.expose())
        .header(ACCEPT, "text/event-stream");
    let attached = upload.is_some();
    let post = if let Some(upload) = upload {
        post.multipart(upload_form(upload, &body)?)
    } else {
        post.json(&body)
    };
    let mut response = post.send().await.context("Could not reach the service.")?;
    match response.status().as_u16() {
        200 => {}
        401 | 403 => bail!("The service refused access. Check the key in Settings."),
        429 => bail!("The service queue is full. Try again shortly."),
        413 if attached => bail!("This file exceeds the service limit. Try a smaller file."),
        400 | 415 | 422 if attached => {
            bail!("The service rejected this attachment. Try another format or a smaller file.")
        }
        status => bail!("The service returned HTTP {status}. Check the input and model status."),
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
    while let Some(bytes) = response.chunk().await? {
        if stream.feed(&bytes, &mut emit)? {
            ensure!(
                !stream.answer.trim().is_empty(),
                "The service returned no text."
            );
            return Ok(stream.answer);
        }
    }
    bail!("The service closed the stream before completion.")
}

// Xtended localmodel::chat::Reply line protocol, shared by JSON and multipart requests.
#[derive(Default)]
struct Stream {
    line: Vec<u8>,
    answer: String,
    received: usize,
}
impl Stream {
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
                return Ok(true);
            }
            let chunk: Value =
                serde_json::from_str(data).context("Invalid event from the service.")?;
            ensure!(
                chunk.get("error").is_none(),
                "The service reported a stream error."
            );
            let choice = &chunk["choices"][0];
            if let Some(text) = choice["delta"]["content"]
                .as_str()
                .filter(|s| !s.is_empty())
            {
                self.answer.push_str(text);
                emit(text.to_owned());
            }
            if choice["finish_reason"] == "length" {
                self.answer
                    .push_str("\n\n[Response reached the token limit.]");
            }
        }
        Ok(false)
    }
}

#[test]
fn split_unicode_and_reasoning() {
    let mut s = Stream::default();
    let mut visible = String::new();
    let mut done = false;
    for byte in "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hidden\",\"content\":\"café\"}}]}\r\n\r\ndata: [DONE]\n".bytes() {
        done=s.feed(&[byte],&mut |p|visible.push_str(&p)).unwrap();
    }
    assert!(done);
    assert_eq!(visible, "café");
}

#[test]
fn rejects_broken_events_and_reports_truncation() {
    for data in [r#"{"error":{"code":"failure"}}"#, "bad"] {
        let mut s = Stream::default();
        assert!(
            s.feed(format!("data: {data}\n").as_bytes(), &mut |_| {})
                .is_err()
        );
    }
    let mut s = Stream::default();
    let data = r#"{"choices":[{"finish_reason":"length","delta":{"content":"partial"}}]}"#;
    assert!(
        !s.feed(format!("data: {data}\n").as_bytes(), &mut |_| {})
            .unwrap()
    );
    assert!(s.answer.contains("token limit"));
}

#[test]
fn discovers_the_service_model() {
    assert_eq!(
        model_id(&json!({"data":[{"id":"demo-chat"}]})).unwrap(),
        "demo-chat"
    );
    assert!(model_id(&json!({"data":[]})).is_err());
    assert!(model_id(&json!({"data":[{"id":" "}]})).is_err());
}

#[tokio::test]
async fn multipart_preserves_name_type_and_bytes() -> Result<()> {
    use crate::attachment::Source;
    use futures::StreamExt;
    let file = Source::Data("sound.wav", "audio/wav", vec![0, 255, 1, 17, 42])
        .load()?
        .file;
    let form = upload_form(file, &json!({"stream":true}))?;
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
