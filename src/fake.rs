//! A stand-in for the chat service in offline tests. It answers with a script and keeps what
//! it was asked.
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

pub enum Say {
    Text(String),
    /// Text that reached the token limit.
    Cut(String),
    /// A call that reached the token limit inside its arguments.
    CutCall(&'static str, &'static str),
    Calls(Vec<(&'static str, Value)>),
    /// Text before a call, as models often write.
    TextAndCall(&'static str, &'static str, Value),
    Error(u16, Value),
    /// Some text, and then the connection breaks.
    Lost(&'static str),
    /// Some text, and then nothing until the client leaves.
    Hang(&'static str),
}

pub fn text(text: &str) -> Say {
    Say::Text(text.into())
}

pub fn run(command: &str) -> Say {
    Say::Calls(vec![("run", json!({"command":command}))])
}

/// The command for the shell of this system.
pub fn either(unix: &'static str, windows: &'static str) -> &'static str {
    if cfg!(windows) { windows } else { unix }
}

/// A command that writes this line 900 times.
pub fn run_lines(line: &str) -> Say {
    run(&if cfg!(windows) {
        format!("@('{line}') * 900")
    } else {
        format!("yes '{line}' | head -n 900")
    })
}

type Shared<T> = Arc<Mutex<T>>;

#[derive(Clone)]
pub struct Fake {
    script: Shared<VecDeque<Say>>,
    asked: Shared<Vec<Value>>,
    /// Replies to recordings, in order. An error has a status, and words that take a while a
    /// delay in milliseconds.
    pub hears: Shared<VecDeque<Value>>,
    /// The status of each text to read aloud, in order. Without one it works.
    pub reads: Shared<VecDeque<u16>>,
    /// The fields that came with each recording, and the texts to read aloud.
    pub voice: Shared<Vec<String>>,
    context: usize,
}

impl Fake {
    /// Listen for the agent that keeps its data in `root`.
    pub fn start(root: &Path, context: usize, script: Vec<Say>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("service"), address).unwrap();
        let fake = Self {
            script: Arc::new(Mutex::new(script.into())),
            asked: Default::default(),
            hears: Default::default(),
            reads: Default::default(),
            voice: Default::default(),
            context,
        };
        let server = fake.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let server = server.clone();
                thread::spawn(move || server.answer(stream));
            }
        });
        fake
    }

    pub fn say(&self, more: impl IntoIterator<Item = Say>) {
        self.script.lock().unwrap().extend(more);
    }

    /// The requests for a reply so far, oldest first.
    pub fn asked(&self) -> Vec<Value> {
        self.asked.lock().unwrap().clone()
    }

    /// True when every line of the script was used.
    pub fn done(&self) -> bool {
        self.script.lock().unwrap().is_empty()
    }

    fn answer(&self, mut stream: TcpStream) -> Option<()> {
        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let mut first = String::new();
        reader.read_line(&mut first).ok()?;
        let mut length = 0;
        let mut chunked = false;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).ok()?;
            let line = line.trim().to_ascii_lowercase();
            if line.is_empty() {
                break;
            }
            if let Some(value) = line.strip_prefix("content-length:") {
                length = value.trim().parse().ok()?;
            }
            chunked |= line == "transfer-encoding: chunked";
        }
        let mut body = vec![0; length];
        if chunked {
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).ok()?;
                let size = usize::from_str_radix(line.trim(), 16).ok()?;
                let mut part = vec![0; size + 2];
                reader.read_exact(&mut part).ok()?;
                if size == 0 {
                    break;
                }
                body.extend_from_slice(&part[..size]);
            }
        } else {
            reader.read_exact(&mut body).ok()?;
        }
        if first.starts_with("GET /models ") {
            let list = json!({"data":[{"id":"demo","meta":{"n_ctx":self.context}}]});
            return plain(&mut stream, 200, &list);
        }
        if first.starts_with("GET /chat/status ") {
            return plain(&mut stream, 200, &json!({"active":0,"queued":0}));
        }
        let body = String::from_utf8_lossy(&body);
        if first.starts_with("POST /audio/transcriptions ") {
            let field = |name: &str| {
                let (_, rest) = body.split_once(&format!("name=\"{name}\"\r\n\r\n"))?;
                rest.split_once("\r\n").map(|(value, _)| value)
            };
            let fields = ["language", "wake_word"].map(|name| field(name).unwrap_or("-"));
            let sound = body.contains("RIFF") && body.contains("filename=\"speech.wav\"");
            self.voice
                .lock()
                .unwrap()
                .push(format!("{} {} {sound}", fields[0], fields[1]));
            let heard = self.hears.lock().unwrap().pop_front();
            let heard = heard.unwrap_or_else(|| json!({"text":""}));
            thread::sleep(Duration::from_millis(heard["delay"].as_u64().unwrap_or(0)));
            let status = heard["status"].as_u64().unwrap_or(200) as u16;
            return plain(&mut stream, status, &heard);
        }
        if first.starts_with("POST /audio/speech ") {
            let asked: Value = serde_json::from_str(&body).ok()?;
            let line = format!(
                "{}: {}",
                asked["language"].as_str()?,
                asked["input"].as_str()?
            );
            self.voice.lock().unwrap().push(line);
            let status = self.reads.lock().unwrap().pop_front();
            if let Some(status) = status.filter(|status| *status != 200) {
                return plain(&mut stream, status, &Value::Null);
            }
            let sound = include_bytes!("../tests/fixtures/sample.wav");
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: audio/wav\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                sound.len()
            );
            stream.write_all(head.as_bytes()).ok()?;
            return stream.write_all(sound).ok();
        }
        // A request with a file has several parts. Only one of them is the JSON object.
        let asked = body.lines().find_map(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .filter(Value::is_object)
        });
        let mut asked = asked.unwrap_or_default();
        asked["file"] = body.contains("filename=").into();
        self.asked.lock().unwrap().push(asked);
        let next = self.script.lock().unwrap().pop_front();
        let Some(next) = next else {
            return plain(&mut stream, 400, &json!({"error":{"message":"no script"}}));
        };
        let delta = |delta: Value| json!({"choices":[{"delta":delta}]});
        let say = |text: &str| {
            // Words arrive one by one.
            text.split_inclusive(' ')
                .map(|word| delta(json!({"content":word})))
                .collect::<Vec<_>>()
        };
        let call = |index: usize, name: &str, arguments: String| {
            let id = format!("call{index}");
            let half = arguments.floor_char_boundary(arguments.len() / 2);
            let part = |text: &str| json!({"index":index,"function":{"arguments":text}});
            [
                delta(
                    json!({"tool_calls":[{"index":index,"id":id,"type":"function","function":{"name":name,"arguments":""}}]}),
                ),
                delta(json!({"tool_calls":[part(&arguments[..half])]})),
                delta(json!({"tool_calls":[part(&arguments[half..])]})),
            ]
        };
        let end = |reason: &str| json!({"choices":[{"delta":{},"finish_reason":reason}]});
        let (events, last) = match next {
            Say::Error(status, error) => {
                return plain(&mut stream, status, &json!({"error":error}));
            }
            Say::Text(text) => (say(&text), Some(end("stop"))),
            Say::Cut(text) => (say(&text), Some(end("length"))),
            Say::CutCall(name, arguments) => {
                let events = call(0, name, arguments.into());
                (events.into(), Some(end("length")))
            }
            Say::Lost(text) => (say(text), None),
            Say::Hang(text) => {
                send(&mut stream, &say(text))?;
                // Leaves when the client closes the connection.
                stream
                    .set_read_timeout(Some(Duration::from_secs(60)))
                    .ok()?;
                let _ = reader.read(&mut [0; 1]);
                return None;
            }
            Say::Calls(calls) => {
                let calls = calls.into_iter().enumerate();
                let events =
                    calls.flat_map(|(i, (name, arguments))| call(i, name, arguments.to_string()));
                (events.collect(), Some(end("tool_calls")))
            }
            Say::TextAndCall(text, name, arguments) => {
                let call = call(0, name, arguments.to_string());
                let events = say(text).into_iter().chain(call);
                (events.collect(), Some(end("tool_calls")))
            }
        };
        send(&mut stream, &events)?;
        if let Some(last) = last {
            write!(stream, "data: {last}\n\ndata: [DONE]\n\n").ok()?;
        }
        Some(())
    }
}

fn send(stream: &mut TcpStream, events: &[Value]) -> Option<()> {
    let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n";
    stream.write_all(head.as_bytes()).ok()?;
    for event in events {
        write!(stream, "data: {event}\n\n").ok()?;
    }
    stream.flush().ok()
}

fn plain(stream: &mut TcpStream, status: u16, body: &Value) -> Option<()> {
    let body = body.to_string();
    write!(
        stream,
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .ok()
}
