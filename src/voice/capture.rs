use super::*;

/// The default input device. The recording ends when it is dropped.
pub(super) struct Microphone {
    pub(super) _stream: Option<cpal::Stream>,
    /// None when the device is gone.
    pub(super) samples: mpsc::Receiver<Option<Vec<f32>>>,
    pub(super) channels: usize,
    pub(super) rate: usize,
}

impl Microphone {
    #[cfg(not(test))]
    pub(super) fn open(_: &Path) -> Result<Self> {
        use cpal::traits::*;
        // Windows does not open the microphone that the user turned off. macOS gives silence.
        const CLOSED: &str = if cfg!(windows) {
            "Could not open the microphone. Allow desktop apps in Settings → Privacy & security → Microphone, and check that no other app keeps it for itself."
        } else {
            "Could not open the microphone."
        };
        let device = cpal::default_host()
            .default_input_device()
            .with_context(|| format!("This {COMPUTER} has no microphone."))?;
        let config = device.default_input_config().context(CLOSED)?;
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
        .context(CLOSED)?;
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
    pub(super) fn open(root: &Path) -> Result<Self> {
        let path = root.join("microphone.wav");
        for _ in 0..50 {
            if !path.exists() {
                thread::sleep(Duration::from_millis(10));
            }
        }
        let sound =
            std::fs::read(&path).with_context(|| format!("This {COMPUTER} has no microphone."))?;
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
    pub(super) fn record(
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
                        bail!(MICROPHONE);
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

pub(super) fn rms(frame: &[f32]) -> f32 {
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
