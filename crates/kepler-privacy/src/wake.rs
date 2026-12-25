//! Optional local acoustic prefilter. A match is a candidate for transcription,
//! never proof of identity. Persist only the normalized spectral envelope.
/// Mono input samples per second.
pub const RATE: usize = 16_000;
fn rms(frame: &[f32]) -> f32 {
    (frame.iter().map(|s| s * s).sum::<f32>() / frame.len().max(1) as f32).sqrt()
}
use anyhow::{Result, ensure};
use rustfft::{FftPlanner, num_complex::Complex};
use std::{fs, path::Path};

const FILE: &str = "wake-profile-v1.json";
const BANDS: usize = 20;
const WINDOW: usize = 400;
const HOP: usize = RATE / 100;
const MIN: usize = 18;
const MAX: usize = 150;
type Frame = [f32; BANDS];

pub struct Profile(Vec<Frame>);

impl Profile {
    pub fn load(root: &Path) -> Option<Self> {
        let file = fs::File::open(root.join(FILE)).ok()?;
        if file.metadata().ok()?.len() > 96 * 1024 {
            return None;
        }
        let frames: Vec<Frame> = serde_json::from_reader(std::io::BufReader::new(file)).ok()?;
        ((MIN..=MAX).contains(&frames.len())
            && frames
                .iter()
                .flatten()
                .all(|v| v.is_finite() && v.abs() <= 1.01))
        .then_some(Self(frames))
    }

    pub fn forget(root: &Path) -> Result<()> {
        match fs::remove_file(root.join(FILE)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    pub fn enroll(root: &Path, samples: &[f32]) -> Result<Self> {
        let frames = features(samples);
        ensure!(
            (MIN..=MAX).contains(&frames.len()),
            "Say only “Kepler” once, then pause."
        );
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        serde_json::to_writer(&mut file, &frames)?;
        file.as_file().sync_all()?;
        file.persist(root.join(FILE))?;
        Ok(Self(frames))
    }

    pub fn matches(&self, samples: &[f32]) -> bool {
        // Only compare the beginning. An occurrence later in a sentence is not a request.
        let input = features(&samples[..samples.len().min(RATE * 3)]);
        let n = self.0.len();
        if input.len() < n * 2 / 3 {
            return false;
        }
        // Bounded dynamic time warping accommodates small changes in speaking rate.
        let m = input.len().min(n * 3 / 2);
        let mut previous = vec![f32::INFINITY; m + 1];
        previous[0] = 0.;
        let mut row = previous.clone();
        for reference in &self.0 {
            row[0] = f32::INFINITY;
            for (j, frame) in input[..m].iter().enumerate() {
                let similarity = reference.iter().zip(frame).map(|(a, b)| a * b).sum::<f32>();
                let stretch = 0.06 + row[j].min(previous[j + 1]);
                row[j + 1] = previous[j].min(stretch) + (1. - similarity).max(0.);
            }
            std::mem::swap(&mut previous, &mut row);
        }
        previous[n * 2 / 3..]
            .iter()
            .any(|cost| *cost < 0.24 * n as f32)
    }
}

/// 25 ms windows at 10 ms intervals. Subtract mean log energy for level invariance.
fn features(samples: &[f32]) -> Vec<Frame> {
    let levels: Vec<_> = samples.windows(WINDOW).step_by(HOP).map(rms).collect();
    let floor = (levels.iter().copied().fold(0., f32::max) * 0.09).max(0.003);
    let Some(start) = levels.iter().position(|v| *v >= floor) else {
        return vec![];
    };
    let end = levels.iter().rposition(|v| *v >= floor).unwrap();
    let fft = FftPlanner::new().plan_fft_forward(512);
    let mut buffer = [Complex::default(); 512];
    let mut frames = Vec::new();
    for index in start..=end {
        let offset = index * HOP;
        buffer.fill(Complex::default());
        for (i, sample) in samples[offset..offset + WINDOW].iter().enumerate() {
            let phase = std::f32::consts::TAU * i as f32 / WINDOW as f32;
            buffer[i].re = sample * (0.5 - 0.5 * phase.cos());
        }
        fft.process(&mut buffer);
        let mut frame = [0.; BANDS];
        for (i, bin) in buffer[3..203].iter().enumerate() {
            frame[i / 10] += bin.norm_sqr();
        }
        let peak = frame.iter().copied().fold(0., f32::max).max(1e-8);
        for value in &mut frame {
            *value = (*value / peak + 1e-4).ln();
        }
        let mean = frame.iter().sum::<f32>() / BANDS as f32;
        for value in &mut frame {
            *value -= mean;
        }
        let norm = frame.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-6);
        for value in &mut frame {
            *value /= norm;
        }
        frames.push(frame);
    }
    frames
}

#[test]
fn rejects_unrelated_audio_and_missing_profiles() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    assert!(Profile::load(root).is_none());
    assert!(Profile::enroll(root, &[0.; 8000]).is_err());
    let sample: Vec<_> = (0..RATE / 2)
        .map(|i| (0.3 * i as f32).sin() * 0.3)
        .collect();
    Profile::enroll(root, &sample)?;
    let profile = Profile::load(root).unwrap();
    assert!(profile.matches(&sample.iter().map(|v| v * 0.4).collect::<Vec<_>>()));
    let different: Vec<_> = (0..RATE).map(|i| (1.3 * i as f32).sin() * 0.3).collect();
    assert!(!profile.matches(&different));
    assert!(!profile.matches(&[0.; 8000]));
    Profile::forget(root)?;
    assert!(Profile::load(root).is_none());
    Ok(())
}
