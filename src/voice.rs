//! Voice: what the user says goes to the service as a recording and comes back as text, and the
//! answer to a spoken request is read aloud. One thread owns the microphone, another one speaks.
mod capture;
mod playback;
use crate::privacy::wake;
use crate::{
    inference::{Heard, Service, Unsteady},
    platform::{COMPUTER, MICROPHONE},
    worker::Language,
};
use anyhow::{Context as _, Result, bail};
use capture::Microphone;
use eframe::egui::Context;
use playback::{pieces, speakable};
use rodio::{Source, cpal};
use std::{
    cell::Cell,
    collections::VecDeque,
    path::{Path, PathBuf},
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

const RATE: usize = wake::RATE;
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
/// The system sends pure silence until the user allows the microphone.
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
    Calibrated,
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
    enroll: AtomicBool,
    profile: Mutex<Option<wake::Profile>>,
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
    root: PathBuf,
    shared: Arc<Shared>,
    pub events: mpsc::Receiver<Event>,
    ear: Thread,
    answers: mpsc::Sender<(u64, String)>,
    /// The shortcut ends with it.
    _keys: Option<global_hotkey::GlobalHotKeyManager>,
    /// The shortcut belongs to another app, so nobody should promise it.
    pub taken: bool,
}

impl Voice {
    /// On the main thread, which receives the shortcut.
    pub fn start(ctx: &Context, root: &Path) -> Self {
        let shared = Arc::new(Shared {
            profile: Mutex::new(wake::Profile::load(root)),
            ..Shared::default()
        });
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
            root: root.to_owned(),
            shared,
            events,
            ear,
            answers,
            _keys: None,
            taken: false,
        };
        if !cfg!(test) {
            match voice.shortcut() {
                Ok(keys) => voice._keys = Some(keys),
                Err(e) => {
                    // Windows gives it to the first app that asks. KeePass uses the same keys.
                    voice.taken = cfg!(windows);
                    eprintln!("The voice shortcut is not available: {e}");
                }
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

    pub fn calibrated(&self) -> bool {
        self.shared.profile.lock().unwrap().is_some()
    }

    pub fn calibrate(&self) {
        if self.phase() == Phase::Idle {
            self.shared.wake.store(false, SeqCst);
            self.shared.enroll.store(true, SeqCst);
            self.press();
        }
    }

    pub fn forget_profile(&self) -> Result<()> {
        self.shared.wake.store(false, SeqCst);
        wake::Profile::forget(&self.root)?;
        self.shared.profile.lock().unwrap().take();
        Ok(())
    }

    pub fn configure(&self, language: Language, wake: bool) {
        *self.shared.language.lock().unwrap() = language;
        self.shared.wake.store(wake && self.calibrated(), SeqCst);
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
                let enrolling = self.shared.enroll.swap(false, SeqCst);
                let result = self.request(&runtime, microphone.take(), enrolling);
                let button = self.shared.button.load(SeqCst);
                let held = self.shared.held.load(SeqCst);
                let left = self.shared.left();
                self.phase(Phase::Idle);
                match result {
                    _ if left => {}
                    Ok(_) if enrolling => self.publish(Event::Calibrated),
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

    /// Kepler can listen for its name. Nobody gives orders to a locked computer.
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
                let locked = crate::screen::locked();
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
    fn request(
        &self,
        runtime: &Runtime,
        microphone: Option<Microphone>,
        enrolling: bool,
    ) -> Result<String> {
        self.lock.set(None);
        if self.locked() {
            bail!("Unlock the screen to use the microphone.");
        }
        let shared = &self.shared;
        // The press ends what Kepler reads aloud. Its last word is not a word of the user.
        let _ = runtime.block_on(async {
            let silence = until(|| shared.unread.load(SeqCst) == 0);
            tokio::time::timeout(Duration::from_millis(500), silence).await
        });
        let stop = || shared.enough.load(SeqCst) || shared.left() || self.locked();
        let level = |level: f32| {
            shared.level.store(level.to_bits(), SeqCst);
            if *shared.phase.lock().unwrap() == Phase::Opening {
                *shared.phase.lock().unwrap() = Phase::Listening;
            }
            self.ctx.request_repaint();
        };
        let limit = if enrolling { 4 * RATE } else { LONGEST };
        let record = |open: Microphone| open.record(stop, Some(PATIENCE), limit, level);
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
        self.lock.set(None);
        if self.locked() {
            bail!("Recording discarded because the screen is locked.");
        }
        if enrolling {
            let profile = wake::Profile::enroll(&self.root, &sound)?;
            *shared.profile.lock().unwrap() = Some(profile);
            return Ok(String::new());
        }
        if sound.len() >= LONGEST {
            bail!(NO_END);
        }
        self.phase(Phase::Understanding);
        let sound = wav(&sound);
        let language = shared.language();
        let ask = patient(async || {
            self.lock.set(None);
            if self.locked() || shared.left() {
                bail!("Recording cancelled.");
            }
            self.service.transcribe(&sound, language, None).await
        });
        let heard = runtime.block_on(async {
            tokio::select! {
                result = ask => result,
                () = until(|| shared.left() || self.locked()) => Ok(Heard::default()),
            }
        })?;
        // A noise can come back as a few dots.
        if !heard.text.contains(char::is_alphanumeric) && !shared.left() {
            bail!("I could not understand what you said. Try again closer to the microphone.");
        }
        Ok(heard.text)
    }

    /// One sentence said near the computer: what was asked after the name, if it starts with it.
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
        if !shared
            .profile
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|p| p.matches(&sound))
        {
            return Ok(None);
        }
        let cut = sound.len() >= LONGEST_CALL;
        let sound = wav(&sound);
        let language = shared.language();
        let ask = patient(async || {
            self.lock.set(None);
            if !self.free() {
                return Ok(Heard::default());
            }
            self.service.transcribe(&sound, language, Some(NAME)).await
        });
        let heard = runtime.block_on(async {
            tokio::select! {
                result = ask => result,
                () = until(|| !self.free()) => Ok(Heard::default()),
            }
        })?;
        self.problem(None);
        self.lock.set(None);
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
                .with_context(|| format!("This {COMPUTER} has no sound output."))?;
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

#[cfg(test)]
pub fn test_profile(root: &Path) {
    wake::Profile::enroll(root, &words(1)).unwrap();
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
    assert_eq!(error.to_string(), MICROPHONE);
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
