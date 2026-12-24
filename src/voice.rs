//! Voice: what the user says goes to the service as a recording and comes back as text, and the
//! answer to a spoken request is read aloud. One thread owns the microphone, another one speaks.
use crate::{
    inference::{Heard, Service, Unsteady},
    worker::Language,
};
use anyhow::{Context as _, Result, bail};
use eframe::egui::Context;
use rodio::{Source, cpal};
use std::{
    cell::Cell,
    collections::VecDeque,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst},
        mpsc,
    },
    thread::{self, Thread},
    time::{Duration, Instant},
};
use tokio::runtime::Runtime;

/// The name that starts a request while Kepler listens for it.
pub const NAME: &str = "Kepler";
/// Works in every app. macOS keeps Control+Option+Space for the keyboard layout.
pub const SHORTCUT: &str = "Control+Option+K";

const RATE: usize = 16_000;
/// A frame of the voice detector.
const FRAME: usize = RATE * 30 / 1000;
/// Kept before the first frame with voice, so the first syllable is not lost.
const LEAD: usize = RATE * 3 / 10;
/// The silence that ends a request.
const PAUSE: usize = RATE * 13 / 10;
/// The frames of the shortest word. A click, or a device that opens, makes a shorter sound.
const WORD: usize = 6;
/// How long to wait for the user to start.
const PATIENCE: usize = RATE * 7;
/// The service takes up to 60 seconds.
const LONGEST: usize = RATE * 59;
/// The longest request that starts with the name: 15 seconds, and the pause after them.
const LONGEST_CALL: usize = RATE * 17;
/// The end of a request can change what the rest means, so it never starts without it.
const NO_END: &str = "I heard no end to that, so I did not start it. Say it in shorter parts, or choose the microphone again when you finish.";
/// macOS sends pure silence until the user allows the microphone.
const MUTE: usize = RATE * 10;
/// The service reads up to 2,000 characters at once. Short pieces start to sound earlier.
const PIECE: usize = 400;
/// How much later than expected a sound can end.
const SLACK: Duration = Duration::from_secs(5);
/// From the end of the work to an open microphone. The last sound of the mascot takes a second.
const REST: Duration = Duration::from_millis(1200);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Idle,
    /// The microphone gives no sound yet.
    Opening,
    Listening,
    Understanding,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Event {
    Said {
        text: String,
        /// Started with the button in the panel, so it goes with the file shown there.
        button: bool,
        /// Said before the user chose Stop, so it waits like the messages that were typed.
        held: bool,
    },
    Failed(String),
    /// An answer could not be read aloud. It is still in the chat.
    Mute(String),
}

#[derive(Default)]
struct Shared {
    phase: Mutex<Phase>,
    /// Loudness from 0 to 1, as the bits of a float.
    level: AtomicU32,
    pressed: AtomicBool,
    button: AtomicBool,
    /// The user finished speaking.
    enough: AtomicBool,
    cancelled: AtomicBool,
    held: AtomicBool,
    /// Listen for the name.
    wake: AtomicBool,
    /// The agent works, so only a press opens the microphone.
    busy: AtomicBool,
    language: Mutex<Language>,
    quit: AtomicBool,
    /// Why the name does not work, when it does not.
    problem: Mutex<Option<String>>,
    /// Answers given before the last hush are not read.
    generation: AtomicU64,
    /// Answers that still have to be read to the end.
    unread: AtomicU32,
}

impl Shared {
    fn language(&self) -> &'static str {
        self.language.lock().unwrap().code()
    }

    /// Nothing else needs the microphone, and Kepler is silent, so it never hears itself.
    fn free(&self) -> bool {
        self.wake.load(SeqCst)
            && !self.busy.load(SeqCst)
            && !self.pressed.load(SeqCst)
            && !self.quit.load(SeqCst)
            && self.unread.load(SeqCst) == 0
    }

    fn left(&self) -> bool {
        self.cancelled.load(SeqCst) || self.quit.load(SeqCst)
    }
}

fn runtime() -> Runtime {
    let mut builder = tokio::runtime::Builder::new_current_thread();
    builder.enable_all().build().unwrap()
}

async fn until(done: impl Fn() -> bool) {
    while !done() {
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

pub struct Voice {
    shared: Arc<Shared>,
    pub events: mpsc::Receiver<Event>,
    ear: Thread,
    answers: mpsc::Sender<(u64, String)>,
    /// The shortcut ends with it.
    _keys: Option<global_hotkey::GlobalHotKeyManager>,
}

impl Voice {
    /// On the main thread, which receives the shortcut.
    pub fn start(ctx: &Context, root: &Path) -> Self {
        let shared = Arc::new(Shared::default());
        let (tx, events) = mpsc::channel();
        let (answers, queue) = mpsc::channel();
        let ear = Ear {
            shared: shared.clone(),
            service: Service::new(root),
            events: tx.clone(),
            ctx: ctx.clone(),
            root: root.to_owned(),
            lock: Cell::default(),
        };
        let mouth = Mouth {
            shared: shared.clone(),
            service: Service::new(root),
            events: tx,
            ctx: ctx.clone(),
        };
        let ear = thread::spawn(move || ear.run()).thread().clone();
        thread::spawn(move || mouth.run(queue));
        let mut voice = Self {
            shared,
            events,
            ear,
            answers,
            _keys: None,
        };
        if !cfg!(test) {
            match voice.shortcut() {
                Ok(keys) => voice._keys = Some(keys),
                Err(e) => eprintln!("The voice shortcut is not available: {e}"),
            }
        }
        voice
    }

    fn shortcut(&self) -> Result<global_hotkey::GlobalHotKeyManager> {
        use global_hotkey::{hotkey::*, *};
        let keys = GlobalHotKeyManager::new()?;
        let combination = Modifiers::CONTROL | Modifiers::ALT;
        keys.register(HotKey::new(Some(combination), Code::KeyK))?;
        let (shared, ear) = (self.shared.clone(), self.ear.clone());
        GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
            if event.state() == HotKeyState::Pressed {
                press(&shared, &ear, false);
            }
        }));
        Ok(keys)
    }

    /// Start to listen, or finish what is being said.
    pub fn press(&self) {
        press(&self.shared, &self.ear, true);
    }

    /// Forget what is being said.
    pub fn cancel(&self) {
        self.shared.cancelled.store(true, SeqCst);
    }

    /// Keep what was already said for later.
    pub fn hold(&self) {
        let said = self.phase() == Phase::Understanding;
        self.shared.held.store(said, SeqCst);
    }

    pub fn phase(&self) -> Phase {
        *self.shared.phase.lock().unwrap()
    }

    pub fn level(&self) -> f32 {
        f32::from_bits(self.shared.level.load(SeqCst))
    }

    pub fn problem(&self) -> Option<String> {
        self.shared.problem.lock().unwrap().clone()
    }

    pub fn configure(&self, language: Language, wake: bool) {
        *self.shared.language.lock().unwrap() = language;
        self.shared.wake.store(wake, SeqCst);
        if !wake {
            *self.shared.problem.lock().unwrap() = None;
        }
    }

    pub fn busy(&self, busy: bool) {
        self.shared.busy.store(busy, SeqCst);
    }

    /// Read the words of an answer aloud, after the ones that wait.
    pub fn say(&self, answer: &str) {
        let text = speakable(answer);
        if text.is_empty() {
            return;
        }
        self.shared.unread.fetch_add(1, SeqCst);
        let generation = self.shared.generation.load(SeqCst);
        if self.answers.send((generation, text)).is_err() {
            self.shared.unread.fetch_sub(1, SeqCst);
        }
    }

    pub fn hush(&self) {
        self.shared.generation.fetch_add(1, SeqCst);
    }

    pub fn speaking(&self) -> bool {
        self.shared.unread.load(SeqCst) > 0
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.shared.quit.store(true, SeqCst);
        self.hush();
        self.ear.unpark();
    }
}

fn press(shared: &Shared, ear: &Thread, button: bool) {
    match *shared.phase.lock().unwrap() {
        Phase::Idle => {
            shared.generation.fetch_add(1, SeqCst);
            shared.button.store(button, SeqCst);
            shared.pressed.store(true, SeqCst);
            ear.unpark();
        }
        Phase::Listening => shared.enough.store(true, SeqCst),
        Phase::Opening | Phase::Understanding => {}
    }
}

/// Nothing that was said is lost because the service is busy for a moment.
async fn patient<T>(call: impl AsyncFn() -> Result<T>) -> Result<T> {
    let start = Instant::now();
    for wait in [1, 3] {
        match call().await {
            // One that hangs already took long enough.
            Err(e) if e.is::<Unsteady>() && start.elapsed() < Duration::from_secs(30) => {}
            result => return result,
        }
        tokio::time::sleep(Duration::from_secs(wait)).await;
    }
    call().await
}

/// The thread that owns the microphone.
struct Ear {
    shared: Arc<Shared>,
    service: Service,
    events: mpsc::Sender<Event>,
    ctx: Context,
    root: PathBuf,
    /// Whether the screen was locked, and when Kepler looked.
    lock: Cell<Option<(Instant, bool)>>,
}

impl Ear {
    fn run(self) {
        let runtime = runtime();
        // Stays open from one sentence to the next, also while the service writes one down.
        let mut microphone = None;
        let mut silent = Instant::now();
        while !self.shared.quit.load(SeqCst) {
            if self.shared.pressed.load(SeqCst) {
                self.phase(Phase::Opening);
                self.shared.enough.store(false, SeqCst);
                self.shared.cancelled.store(false, SeqCst);
                self.shared.held.store(false, SeqCst);
                self.shared.pressed.store(false, SeqCst);
                let result = self.request(&runtime, microphone.take());
                let button = self.shared.button.load(SeqCst);
                let held = self.shared.held.load(SeqCst);
                let left = self.shared.left();
                self.phase(Phase::Idle);
                match result {
                    _ if left => {}
                    Ok(text) => self.publish(Event::Said { text, button, held }),
                    Err(e) => self.publish(Event::Failed(e.to_string())),
                }
                silent = Instant::now();
            } else if silent.elapsed() > REST && self.free() {
                match self.called(&runtime, &mut microphone) {
                    Ok(Some(text)) if text.is_empty() => {
                        self.shared.button.store(false, SeqCst);
                        self.shared.pressed.store(true, SeqCst);
                        // The same microphone goes on, because the request can already be there.
                        continue;
                    }
                    Ok(Some(text)) => {
                        // Until the panel takes it, so nothing else is heard in between.
                        self.shared.busy.store(true, SeqCst);
                        let (button, held) = (false, false);
                        self.publish(Event::Said { text, button, held });
                    }
                    Ok(None) => {}
                    Err(e) => {
                        self.problem(Some(e.to_string()));
                        // Only a device needs time to come back. The service was asked again.
                        if microphone.is_none() {
                            thread::park_timeout(Duration::from_secs(10));
                        }
                    }
                }
                // A press opens another one, without the words from before it.
                if !self.free() {
                    microphone = None;
                }
            } else {
                if !self.free() {
                    microphone = None;
                    silent = Instant::now();
                }
                let wake = self.shared.wake.load(SeqCst);
                thread::park_timeout(if wake { REST / 6 } else { REST });
            }
        }
    }

    /// Kepler can listen for its name. Nobody gives orders to a locked Mac.
    fn free(&self) -> bool {
        self.shared.free() && !self.locked()
    }

    /// Whether the screen is locked, or was in the last two seconds.
    fn locked(&self) -> bool {
        if cfg!(test) {
            return self.root.join("locked").exists();
        }
        match self.lock.get() {
            Some((when, locked)) if when.elapsed() < Duration::from_secs(2) => locked,
            _ => {
                let mut session = Command::new("/usr/sbin/ioreg");
                let session = session.args(["-n", "Root", "-d1", "-a"]).output();
                let locked = session.map_or(true, |session| {
                    String::from_utf8_lossy(&session.stdout).contains("CGSSessionScreenIsLocked")
                });
                self.lock.set(Some((Instant::now(), locked)));
                locked
            }
        }
    }

    fn publish(&self, event: Event) {
        let _ = self.events.send(event);
        self.ctx.request_repaint();
    }

    fn phase(&self, phase: Phase) {
        *self.shared.phase.lock().unwrap() = phase;
        self.ctx.request_repaint();
    }

    /// Tell Settings why the name does not work, or that it works.
    fn problem(&self, problem: Option<String>) {
        let new = problem.clone();
        if std::mem::replace(&mut *self.shared.problem.lock().unwrap(), new) != problem {
            self.ctx.request_repaint();
        }
    }

    /// What the user says after a press, as text.
    fn request(&self, runtime: &Runtime, microphone: Option<Microphone>) -> Result<String> {
        let shared = &self.shared;
        // The press ends what Kepler reads aloud. Its last word is not a word of the user.
        let _ = runtime.block_on(async {
            let silence = until(|| shared.unread.load(SeqCst) == 0);
            tokio::time::timeout(Duration::from_millis(500), silence).await
        });
        let stop = || shared.enough.load(SeqCst) || shared.left();
        let level = |level: f32| {
            shared.level.store(level.to_bits(), SeqCst);
            if *shared.phase.lock().unwrap() == Phase::Opening {
                *shared.phase.lock().unwrap() = Phase::Listening;
            }
            self.ctx.request_repaint();
        };
        let record = |open: Microphone| open.record(stop, Some(PATIENCE), LONGEST, level);
        let sound = match microphone.map(record) {
            Some(Ok(sound)) => sound,
            // None is open, or it left with the headphones.
            _ => record(Microphone::open(&self.root)?)?,
        };
        if shared.left() {
            return Ok(String::new());
        }
        if sound.is_empty() {
            bail!("I heard nothing. Choose the microphone and speak right after it.");
        }
        if sound.len() >= LONGEST {
            bail!(NO_END);
        }
        self.phase(Phase::Understanding);
        let sound = wav(&sound);
        let language = shared.language();
        let ask = patient(async || self.service.transcribe(&sound, language, None).await);
        let heard = runtime.block_on(async {
            tokio::select! {
                result = ask => result,
                () = until(|| shared.left()) => Ok(Heard::default()),
            }
        })?;
        // A noise can come back as a few dots.
        if !heard.text.contains(char::is_alphanumeric) && !shared.left() {
            bail!("I could not understand what you said. Try again closer to the microphone.");
        }
        Ok(heard.text)
    }

    /// One sentence said near the Mac: what was asked after the name, if it starts with it.
    fn called(
        &self,
        runtime: &Runtime,
        microphone: &mut Option<Microphone>,
    ) -> Result<Option<String>> {
        let shared = &self.shared;
        let new = microphone.is_none();
        let open = microphone
            .take()
            .map_or_else(|| Microphone::open(&self.root), Ok)?;
        // It works again. A problem of the service stays until the service answers.
        let works = |_| {
            if new {
                self.problem(None);
            }
        };
        let sound = match open.record(|| !self.free(), None, LONGEST_CALL, works) {
            // Headphones that left. The next round opens the microphone that is there now.
            Err(_) if !new => return Ok(None),
            sound => sound?,
        };
        *microphone = Some(open);
        // Cut short, or too short to hold the name beside the lead and the pause.
        if !self.free() || sound.len() < LEAD + WORD * FRAME + PAUSE {
            return Ok(None);
        }
        let cut = sound.len() >= LONGEST_CALL;
        let sound = wav(&sound);
        let language = shared.language();
        let ask = patient(async || self.service.transcribe(&sound, language, Some(NAME)).await);
        let heard = runtime.block_on(async {
            tokio::select! {
                result = ask => result,
                () = until(|| !self.free()) => Ok(Heard::default()),
            }
        })?;
        self.problem(None);
        let command = heard.command.filter(|_| self.free());
        if cut && command.is_some() {
            // Until the panel takes it, as with a request.
            shared.busy.store(true, SeqCst);
            self.publish(Event::Failed(NO_END.into()));
            return Ok(None);
        }
        Ok(command)
    }
}

/// The thread that reads answers.
struct Mouth {
    shared: Arc<Shared>,
    service: Service,
    events: mpsc::Sender<Event>,
    ctx: Context,
}

impl Mouth {
    fn run(self, queue: mpsc::Receiver<(u64, String)>) {
        let runtime = runtime();
        for (generation, text) in queue {
            let hushed = || self.shared.generation.load(SeqCst) != generation;
            if !hushed()
                && let Err(e) = runtime.block_on(self.read(&text, hushed))
            {
                let text = format!("I could not read the answer aloud. {e}");
                let _ = self.events.send(Event::Mute(text));
            }
            self.shared.unread.fetch_sub(1, SeqCst);
            self.ctx.request_repaint();
        }
    }

    async fn read(&self, text: &str, hushed: impl Fn() -> bool) -> Result<()> {
        // Opened for each answer, because headphones come and go. Tests make no sound.
        let player = if cfg!(test) {
            None
        } else {
            let mut stream = rodio::OutputStreamBuilder::open_default_stream()
                .context("This Mac has no sound output.")?;
            stream.log_on_drop(false);
            let sink = rodio::Sink::connect_new(stream.mixer());
            Some((stream, sink))
        };
        // Headphones that leave in the middle must not keep the answer waiting forever.
        let mut end = Instant::now();
        let mut result = Ok(());
        for piece in pieces(text) {
            let language = self.shared.language();
            let sound = tokio::select! {
                sound = patient(async || self.service.speech(&piece, language).await) => sound,
                () = until(&hushed) => return Ok(()),
            };
            let sound = match sound {
                Ok(sound) => sound,
                Err(e) => {
                    // What plays now goes on to its end.
                    result = Err(e);
                    break;
                }
            };
            let sound = rodio::Decoder::try_from(std::io::Cursor::new(sound))
                .context("The service sent a sound that cannot be played.")?;
            let length = sound.total_duration().unwrap_or(Duration::from_secs(60));
            end = end.max(Instant::now()) + length;
            if let Some((_, sink)) = &player {
                sink.append(sound);
                // The next piece is ready before this one ends.
                until(|| hushed() || sink.len() < 2 || Instant::now() > end + SLACK).await;
            } else {
                let _ = tokio::time::timeout(Duration::from_secs(1), until(&hushed)).await;
            }
            if hushed() {
                return Ok(());
            }
        }
        if let Some((_, sink)) = &player {
            until(|| hushed() || sink.empty() || Instant::now() > end + SLACK).await;
        }
        result
    }
}

/// The default input device. The recording ends when it is dropped.
struct Microphone {
    _stream: Option<cpal::Stream>,
    /// None when the device is gone.
    samples: mpsc::Receiver<Option<Vec<f32>>>,
    channels: usize,
    rate: usize,
}

impl Microphone {
    #[cfg(not(test))]
    fn open(_: &Path) -> Result<Self> {
        use cpal::traits::*;
        let device = cpal::default_host()
            .default_input_device()
            .context("This Mac has no microphone.")?;
        let config = device
            .default_input_config()
            .context("Could not open the microphone.")?;
        let (channels, rate) = (config.channels() as usize, config.sample_rate().0 as usize);
        // About 20 seconds can wait for a slow service. More would only fill the memory.
        let (tx, samples) = mpsc::sync_channel(2000);
        let lost = tx.clone();
        let lost = move |_| drop(lost.try_send(None));
        let format = config.sample_format();
        let config = config.into();
        let stream = match format {
            cpal::SampleFormat::F32 => device.build_input_stream(
                &config,
                move |data: &[f32], _: &_| drop(tx.try_send(Some(data.to_vec()))),
                lost,
                None,
            ),
            cpal::SampleFormat::I16 => device.build_input_stream(
                &config,
                move |data: &[i16], _: &_| {
                    let data = data.iter().map(|s| f32::from(*s) / 32768.).collect();
                    drop(tx.try_send(Some(data)))
                },
                lost,
                None,
            ),
            other => bail!("The microphone uses a sound format that Kepler cannot read: {other}."),
        }
        .context("Could not open the microphone.")?;
        stream.play().context("Could not start the microphone.")?;
        Ok(Self {
            _stream: Some(stream),
            samples,
            channels,
            rate,
        })
    }

    /// Tests put what the user says in a file, which one recording takes.
    #[cfg(test)]
    fn open(root: &Path) -> Result<Self> {
        let path = root.join("microphone.wav");
        for _ in 0..50 {
            if !path.exists() {
                thread::sleep(Duration::from_millis(10));
            }
        }
        let sound = std::fs::read(&path).context("This Mac has no microphone.")?;
        std::fs::remove_file(path)?;
        let sound = rodio::Decoder::try_from(std::io::Cursor::new(sound))?;
        let (channels, rate) = (sound.channels() as usize, sound.sample_rate() as usize);
        let (tx, samples) = mpsc::channel();
        let sound: Vec<f32> = sound.collect();
        for chunk in sound.chunks(512 * channels) {
            tx.send(Some(chunk.to_vec()))?;
        }
        Ok(Self {
            _stream: None,
            samples,
            channels,
            rate,
        })
    }

    /// One utterance, from a little before the voice starts to the pause that ends it, as 16 kHz
    /// mono. It also ends when `stop` answers true or at `longest`. It is empty when nobody spoke
    /// for `patience`, which without one never ends. `level` gets the loudness from 0 to 1.
    fn record(
        &self,
        stop: impl Fn() -> bool,
        patience: Option<usize>,
        longest: usize,
        mut level: impl FnMut(f32),
    ) -> Result<Vec<f32>> {
        let mut input = Resampler::new(self.channels, self.rate);
        let mut detector = Detector::default();
        let (mut pending, mut kept) = (VecDeque::new(), VecDeque::new());
        let (mut waited, mut mute, mut idle) = (0, 0, 0);
        while !stop() {
            match self.samples.recv_timeout(Duration::from_millis(100)) {
                Ok(Some(chunk)) => {
                    idle = 0;
                    input.feed(&chunk, &mut pending);
                }
                Err(mpsc::RecvTimeoutError::Timeout) if idle < 50 => {
                    idle += 1;
                    continue;
                }
                _ => bail!("The microphone stopped sending sound. Check it and try again."),
            }
            while pending.len() >= FRAME {
                let frame: Vec<f32> = pending.drain(..FRAME).collect();
                let loudness = rms(&frame);
                if loudness == 0. {
                    mute += FRAME;
                    if mute >= MUTE && !detector.started {
                        bail!(
                            "macOS sends no sound from the microphone. Allow Kepler in System Settings → Privacy & Security → Microphone, and check that the microphone is not muted."
                        );
                    }
                    if !detector.started {
                        continue;
                    }
                } else {
                    mute = 0;
                }
                level((loudness * 12.).min(1.));
                let before = detector.started;
                let over = detector.feed(loudness);
                kept.extend(frame);
                if detector.started {
                    if !before {
                        let said = detector.said() * FRAME + LEAD;
                        kept.drain(..kept.len().saturating_sub(said));
                    }
                    if over || kept.len() >= longest {
                        return Ok(kept.into());
                    }
                    continue;
                }
                // The voice can be there before the detector knows the room.
                kept.drain(..kept.len().saturating_sub(PATIENCE));
                waited += FRAME;
                if patience.is_some_and(|patience| waited > patience) {
                    return Ok(vec![]);
                }
            }
        }
        // Ended by hand, so quiet words count too, but not the noise of the room.
        let words = detector.lasted(WORD, detector.floor.unwrap_or_default() * 2.);
        Ok(if detector.started || words {
            kept.into()
        } else {
            vec![]
        })
    }
}

/// Turns the samples of a device into 16 kHz mono, also across the chunks that it sends.
struct Resampler {
    /// How loud each channel is. The microphone can be one input of many.
    power: Vec<f32>,
    channel: usize,
    /// Output samples for each input frame.
    ratio: f64,
    due: f64,
    sum: f32,
    count: f32,
}

impl Resampler {
    fn new(channels: usize, rate: usize) -> Self {
        Self {
            power: vec![0.; channels.max(1)],
            channel: 0,
            ratio: RATE as f64 / rate.max(1) as f64,
            due: 0.,
            sum: 0.,
            count: 0.,
        }
    }

    /// Each output sample is the mean of the input it spans, which also filters what 16 kHz
    /// cannot carry.
    fn feed(&mut self, samples: &[f32], out: &mut VecDeque<f32>) {
        for frame in samples.chunks_exact(self.power.len()) {
            for (i, sample) in frame.iter().enumerate() {
                self.power[i] = self.power[i] * 0.9999 + sample * sample;
                // Two that are about the same do not take turns, because each change is a click.
                if self.power[i] > self.power[self.channel] * 4. {
                    self.channel = i;
                }
            }
            self.sum += frame[self.channel];
            self.count += 1.;
            self.due += self.ratio;
            if self.due < 1. - 1e-9 {
                continue;
            }
            let mean = self.sum / self.count;
            while self.due >= 1. - 1e-9 {
                self.due -= 1.;
                out.push_back(mean);
            }
            (self.sum, self.count) = (0., 0.);
        }
    }
}

fn rms(frame: &[f32]) -> f32 {
    (frame.iter().map(|s| s * s).sum::<f32>() / frame.len().max(1) as f32).sqrt()
}

/// Finds where an utterance starts and ends in a series of frames.
#[derive(Default)]
struct Detector {
    /// The level of the quiet moments, taken as the noise of the room.
    floor: Option<f32>,
    /// The levels of the utterance, or of the last seconds while nobody speaks.
    levels: Vec<f32>,
    loud: usize,
    started: bool,
    quiet: usize,
}

impl Detector {
    /// Takes the loudness of one frame. True once the voice is followed by a pause.
    fn feed(&mut self, level: f32) -> bool {
        // It falls in the gaps between words, and rises slowly when the room gets louder.
        let floor = self.floor.map_or(level, |floor| {
            let speed = if level < floor { 0.3 } else { 0.001 };
            floor + (level - floor) * speed
        });
        self.floor = Some(floor);
        if !self.started && self.levels.len() >= PATIENCE / FRAME {
            self.levels.remove(0);
        }
        self.levels.push(level);
        let least = self.least();
        if level > least {
            self.loud += 1;
            // A click or a key press is shorter than three frames. It starts nothing, and a pause
            // goes on after it. Near the noise of the room, a voice can stand out as briefly.
            if self.loud >= 3 || !self.lasted(3, least * 4.) {
                self.quiet = 0;
            }
        } else {
            self.loud = 0;
            if self.started {
                self.quiet += FRAME;
            }
        }
        // A voice that was there before the first quiet moment only stands out after it.
        self.started = self.started || self.loud >= 3 || self.lasted(WORD, least);
        self.quiet >= PAUSE
    }

    /// The least level of a voice in the room of this moment.
    fn least(&self) -> f32 {
        (self.floor.unwrap_or_default() * 3.5).max(0.006)
    }

    /// Something was louder than this for so many frames in a row.
    fn lasted(&self, frames: usize, least: f32) -> bool {
        let loud = |levels: &[f32]| levels.iter().all(|level| *level > least);
        self.levels.windows(frames).any(loud)
    }

    /// The frames since the first word, which follows the last long pause.
    fn said(&self) -> usize {
        let least = self.least();
        let quiet = |level: &f32| *level <= least;
        let mut pauses = self.levels.windows(PAUSE / FRAME);
        let pause = pauses.rposition(|levels| levels.iter().all(quiet));
        let rest = &self.levels[pause.unwrap_or(0)..];
        rest.iter().skip_while(|level| quiet(level)).count()
    }
}

/// 16 kHz mono samples as a WAV file of 16 bits.
fn wav(samples: &[f32]) -> Vec<u8> {
    let size = samples.len() as u32 * 2;
    let mut file = Vec::with_capacity(44 + size as usize);
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(36 + size).to_le_bytes());
    file.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    file.extend_from_slice(&(RATE as u32).to_le_bytes());
    file.extend_from_slice(&(RATE as u32 * 2).to_le_bytes());
    file.extend_from_slice(b"\x02\0\x10\0data");
    file.extend_from_slice(&size.to_le_bytes());
    for sample in samples {
        let sample = (sample.clamp(-1., 1.) * 32767.) as i16;
        file.extend_from_slice(&sample.to_le_bytes());
    }
    file
}

/// The words of an answer without code, tables' rules, addresses and Markdown signs.
fn speakable(text: &str) -> String {
    let mut out = String::new();
    let mut code = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("```") {
            // One line can hold both ends of the code.
            code ^= !rest.contains("```");
            continue;
        }
        if code || !line.contains(char::is_alphanumeric) {
            continue;
        }
        let marks = ['#', '>', '•', '|', ' '];
        let mut line = line.trim_start_matches(marks);
        // The mark of a list has a space after it. In "-7" and "**-7**" it is a sign.
        while let Some(rest) = line.strip_prefix("- ").or(line.strip_prefix("* ")) {
            line = rest.trim_start_matches(marks);
        }
        // Between two spaces it multiplies.
        let line = line.replace(" * ", " × ");
        let mut chars = line.chars().peekable();
        let mut plain = String::new();
        while let Some(c) = chars.next() {
            match c {
                '*' | '`' | '[' => {}
                '|' => plain.push(','),
                // A link is read as its text.
                ']' if chars.peek() == Some(&'(') => {
                    chars.by_ref().find(|c| *c == ')');
                }
                ']' => {}
                c => plain.push(c),
            }
        }
        let words = plain.split_whitespace().filter(|w| !w.contains("://"));
        let words = words.collect::<Vec<_>>().join(" ").replace(" ,", ",");
        let words = words.trim_end_matches([',', ' ']);
        if words.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(words);
        // A pause between the items of a list.
        if !words.ends_with(['.', '!', '?', ':', ';']) {
            out.push('.');
        }
    }
    out
}

/// A text in pieces that end with a sentence, or with a word when a sentence is very long.
fn pieces(text: &str) -> Vec<String> {
    let mut pieces = vec![String::new()];
    let mut sentence = String::new();
    let mut words = text.split_whitespace().peekable();
    while let Some(word) = words.next() {
        if !sentence.is_empty() {
            sentence.push(' ');
        }
        // A word this long is no word, and the service refuses it.
        sentence.extend(word.chars().take(PIECE));
        let ends = word.ends_with(['.', '!', '?', ':', ';']);
        if !ends && sentence.chars().count() < PIECE && words.peek().is_some() {
            continue;
        }
        let last = pieces.last_mut().unwrap();
        if last.is_empty() {
            *last = std::mem::take(&mut sentence);
        } else if last.chars().count() + sentence.chars().count() < PIECE {
            last.push(' ');
            last.push_str(&std::mem::take(&mut sentence));
        } else {
            pieces.push(std::mem::take(&mut sentence));
        }
    }
    pieces.retain(|piece| !piece.is_empty());
    pieces
}

/// The user only asks to end what runs now, maybe twice or with a small word, as in "stop it
/// now". "Não pare" asks for the opposite.
pub fn stops(text: &str) -> bool {
    const END: &str = "pare para parar cancela cancele cancelar stop cancel";
    const SMALL: &str = "it this that everything now no ok please kepler isso tudo agora ja ai com";
    let among = |list: &str, word: &str| list.split(' ').any(|known| known == word);
    let text = crate::desktop::request(text);
    let words = text.split(|c: char| !c.is_alphanumeric());
    let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
    words.iter().any(|word| among(END, word))
        && words
            .iter()
            .all(|word| among(END, word) || among(SMALL, word))
}

pub fn settings() -> Result<()> {
    crate::screen::privacy("Privacy_Microphone")
}

/// Put a sentence in front of the microphone of a test: some noise, a voice and a pause.
#[cfg(test)]
pub fn utter(root: &Path) {
    utter_all(root, &[2]);
}

/// Sentences one after another, by the number of their words. Without words it is only a noise.
#[cfg(test)]
pub fn utter_all(root: &Path, sentences: &[usize]) {
    let sentence = |count: &usize| {
        let noise = tone(if *count == 0 { 0.1 } else { 0. }, 0.3);
        [tone(0.4, 0.001), noise, words(*count), tone(1.5, 0.001)].concat()
    };
    let sound: Vec<f32> = sentences.iter().flat_map(sentence).collect();
    // The ear must not find half a file.
    let whole = root.join("sentence.wav");
    std::fs::write(&whole, wav(&sound)).unwrap();
    std::fs::rename(whole, root.join("microphone.wav")).unwrap();
}

#[cfg(test)]
fn recorded(samples: Vec<f32>, patience: Option<usize>, longest: usize) -> Result<Vec<f32>> {
    recorded_until(samples, |_| false, patience, longest)
}

/// `stop` gets how many chunks are left.
#[cfg(test)]
fn recorded_until(
    samples: Vec<f32>,
    stop: impl Fn(usize) -> bool,
    patience: Option<usize>,
    longest: usize,
) -> Result<Vec<f32>> {
    let (tx, rx) = mpsc::channel();
    for chunk in samples.chunks(441) {
        tx.send(Some(chunk.to_vec()))?;
    }
    let microphone = Microphone {
        _stream: None,
        samples: rx,
        channels: 1,
        rate: RATE,
    };
    // It is asked before each chunk.
    let left = Cell::new(samples.chunks(441).len() + 1);
    let stop = || {
        left.set(left.get().saturating_sub(1));
        stop(left.get())
    };
    microphone.record(stop, patience, longest, |_| {})
}

#[cfg(test)]
fn tone(seconds: f32, volume: f32) -> Vec<f32> {
    let length = (RATE as f32 * seconds) as usize;
    let wave = (0..length).map(|i| volume * (i as f32 * 0.3).sin());
    wave.collect()
}

/// Words of half a second, with the short gaps between them.
#[cfg(test)]
fn words(count: usize) -> Vec<f32> {
    [tone(0.5, 0.3), tone(0.2, 0.001)].concat().repeat(count)
}

#[cfg(test)]
fn softly(count: usize, share: f32) -> Vec<f32> {
    words(count).iter().map(|sample| sample * share).collect()
}

#[test]
fn a_recording_starts_with_the_voice_and_ends_with_a_pause() -> Result<()> {
    let quiet = |seconds| tone(seconds, 0.001);
    // The words "a short pause" keep their place inside one request.
    let said = [
        quiet(2.),
        tone(1., 0.3),
        quiet(1.),
        tone(1., 0.3),
        quiet(3.),
    ]
    .concat();
    let sound = recorded(said, Some(PATIENCE), LONGEST)?;
    let seconds = sound.len() as f32 / RATE as f32;
    assert!((4.3..4.8).contains(&seconds), "{seconds}");
    // A click is no voice, and nobody waits forever.
    let click = [quiet(1.), tone(0.05, 0.6), quiet(8.)].concat();
    assert!(recorded(click, Some(PATIENCE), LONGEST)?.is_empty());
    // The user can speak before the microphone opens, and for longer than a few seconds.
    let speech = words(40);
    let long = recorded(speech.clone(), None, LONGEST_CALL)?;
    assert!(long.len() >= LONGEST_CALL && long.len() < LONGEST_CALL + FRAME);
    // README.md promises 15 and 57 seconds, and the pause at the end comes after them.
    for (count, longest) in [(22, LONGEST_CALL), (82, LONGEST)] {
        let whole = recorded([words(count), quiet(2.)].concat(), None, longest)?;
        assert!(whole.len() < longest, "{count}");
    }
    let whole = recorded([speech, quiet(2.)].concat(), None, LONGEST)?;
    let seconds = whole.len() as f32 / RATE as f32;
    assert!((29.0..29.3).contains(&seconds), "{seconds}");
    assert!(!recorded([words(1), quiet(2.)].concat(), None, LONGEST)?.is_empty());
    // The device starts with silence. It must not count as the noise of the room.
    let noisy = [
        vec![0.; RATE],
        tone(0.5, 0.02),
        tone(1., 0.4),
        tone(2., 0.02),
    ]
    .concat();
    let seconds = recorded(noisy, None, LONGEST)?.len() as f32 / RATE as f32;
    assert!((2.4..2.8).contains(&seconds), "{seconds}");
    let error = recorded(vec![0.; MUTE + FRAME], None, LONGEST).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("Privacy & Security → Microphone")
    );
    let gone = recorded(quiet(1.), None, LONGEST).unwrap_err();
    assert!(gone.to_string().contains("stopped sending"));
    Ok(())
}

#[test]
fn a_noisy_room_does_not_keep_a_recording_open() -> Result<()> {
    // Typing after the words.
    let key = [tone(0.03, 0.1), tone(0.27, 0.001)].concat();
    let said = [tone(0.4, 0.001), words(3), key.repeat(40)].concat();
    let sound = recorded(said, Some(PATIENCE), LONGEST)?;
    let seconds = sound.len() as f32 / RATE as f32;
    assert!((3.5..6.).contains(&seconds), "{seconds}");
    // Quiet words count when the user ends them by hand. The noise of the room and a key do not.
    let by_hand = |sound| recorded_until(sound, |left| left == 0, Some(PATIENCE), LONGEST);
    assert!(!by_hand([tone(1., 0.0005), softly(2, 1. / 60.)].concat())?.is_empty());
    assert!(by_hand(tone(3., 0.005))?.is_empty());
    let key = [tone(1., 0.001), tone(0.05, 0.1), tone(0.09, 0.0025)].concat();
    assert!(by_hand([key, tone(1., 0.001)].concat())?.is_empty());
    Ok(())
}

/// The first part of a sentence would start alone.
#[test]
fn a_loud_moment_does_not_cut_a_sentence() -> Result<()> {
    let slam = [tone(0.3, 0.9), tone(0.3, 0.001)].concat();
    for said in [
        [slam.clone(), softly(9, 0.1)].concat(),
        [softly(3, 0.1), slam, softly(9, 0.1)].concat(),
        // The voice drops.
        [words(3), softly(9, 0.1)].concat(),
    ] {
        let whole = [tone(0.4, 0.001), said.clone(), tone(2., 0.001)].concat();
        let sound = recorded(whole, Some(PATIENCE), LONGEST)?;
        assert!((said.len()..said.len() + 2 * RATE).contains(&sound.len()));
    }
    Ok(())
}

#[test]
fn every_device_becomes_16_khz_mono() {
    for (channels, rate) in [
        (1, 16_000),
        (2, 48_000),
        (1, 44_100),
        (2, 44_100),
        (1, 8_000),
    ] {
        let mut resampler = Resampler::new(channels, rate);
        let mut out = VecDeque::new();
        // Two seconds in chunks that do not divide evenly.
        let input = vec![0.5; 2 * rate * channels];
        for chunk in input.chunks(512 * channels) {
            resampler.feed(chunk, &mut out);
        }
        assert!(out.len().abs_diff(2 * RATE) <= 1, "{rate}: {}", out.len());
        assert!(out.iter().all(|s| (s - 0.5).abs() < 1e-4));
    }
    let mut out = VecDeque::new();
    Resampler::new(2, 48_000).feed(&[0., 2., 1., 3., 2., 4.], &mut out);
    assert_eq!(out, [3.]);
    // The microphone can be the second input. One that gets a bit louder does not take over.
    let mut both = Resampler::new(2, RATE);
    for first in [0., 0.6] {
        out.clear();
        both.feed(&[first, 0.5].repeat(4 * RATE), &mut out);
        assert!(out.iter().all(|s| *s == 0.5), "{first}");
    }
}

#[test]
fn a_recording_is_a_valid_wav_file() -> Result<()> {
    let file = wav(&[0., 0.5, -0.5, 2.]);
    let sound = rodio::Decoder::try_from(std::io::Cursor::new(file))?;
    assert_eq!((sound.channels(), sound.sample_rate()), (1, 16_000));
    let samples: Vec<f32> = sound.collect();
    assert_eq!(samples.len(), 4);
    assert!((samples[1] - 0.5).abs() < 1e-3 && samples[3] > 0.99);
    Ok(())
}

#[test]
fn only_the_words_of_an_answer_are_read() {
    let answer = "## Pronto\n- **Feito**: veja `a.txt` e o [site](https://example.com/a)\n\n```sh\nrm x\n```\n| Nome | Uso |\n| --- | --- |\n| a | 3 |\nMais em https://example.com/b\nFim!";
    assert_eq!(
        speakable(answer),
        "Pronto. Feito: veja a.txt e o site. Nome, Uso. a, 3. Mais em. Fim!"
    );
    assert_eq!(speakable("```\ncode\n```\n---"), "");
    assert_eq!(speakable("```ls -la```\nPronto"), "Pronto.");
    assert_eq!(
        speakable("O arquivo snake_case.rs"),
        "O arquivo snake_case.rs."
    );
    // A minus sign is no mark of a list.
    let signs = "- -7 °C\n* **-3** °C\n2 * 3 = 6";
    assert_eq!(speakable(signs), "-7 °C. -3 °C. 2 × 3 = 6.");
}

#[test]
fn a_long_answer_is_read_in_pieces() {
    let text = "Uma frase com algumas palavras. ".repeat(60);
    let read = pieces(&text);
    assert!(
        read.len() > 3
            && read
                .iter()
                .all(|p| p.chars().count() <= PIECE && p.ends_with('.'))
    );
    assert_eq!(read.join(" "), text.trim());
    let endless = pieces(&"palavra ".repeat(200));
    assert!(endless.iter().all(|p| p.chars().count() < PIECE + 10));
    assert_eq!(endless.join(" "), "palavra ".repeat(200).trim());
    assert!(pieces(&"x".repeat(5000)).iter().all(|p| p.len() <= PIECE));
    assert!(pieces("").is_empty());
}

#[test]
fn a_word_can_end_the_work() {
    for text in [
        "Pare.",
        "Kepler, pare",
        "Stop!",
        "Cancela, por favor",
        "Pode parar.",
        "Stop, stop!",
        "No, stop it now!",
        "Pare agora.",
        "Para com isso!",
        "Cancele tudo, por favor.",
    ] {
        assert!(stops(text), "{text}");
    }
    for text in [
        "Pare o servidor",
        "Stop the server on port 3000",
        "Para que serve?",
        "Não pare",
        "Don't stop now",
        "Cancel my order",
        "Agora isso",
        "",
    ] {
        assert!(!stops(text), "{text}");
    }
}
