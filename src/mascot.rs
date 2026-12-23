use eframe::egui::{self, ColorImage, Context, TextureHandle, Ui, Vec2};
use rodio::{OutputStream, OutputStreamBuilder, Sink};
use serde::Deserialize;
use std::{
    collections::HashMap,
    io::Cursor,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mood {
    Idle,
    Analysis,
    Working,
    Finding,
    Alert,
    Intrusion,
    Done,
}

macro_rules! cues {
    ($($name:literal),+) => {[$(($name, include_bytes!(concat!("../assets/animation/ui/audio/",$name,".wav")) as &[u8])),+]};
}
const CUES: [(&str, &[u8]); 7] = cues!(
    "repouso",
    "analise",
    "execucao",
    "vulnerabilidade_encontrada",
    "alerta",
    "tentativa_invasao",
    "conclusao"
);
pub const MOODS: [Mood; 7] = [
    Mood::Idle,
    Mood::Analysis,
    Mood::Working,
    Mood::Finding,
    Mood::Alert,
    Mood::Intrusion,
    Mood::Done,
];
const PNG: &[u8] = include_bytes!("../assets/animation/ui/xtended-agent.png");
const JSON: &str = include_str!("../assets/animation/ui/xtended-agent.json");

impl Mood {
    pub fn label(self) -> &'static str {
        [
            "Ready",
            "Analyzing",
            "Working",
            "Finding",
            "Alert",
            "Sign-in alert",
            "Complete",
        ][self as usize]
    }
}

#[derive(Deserialize)]
struct Atlas {
    columns: u32,
    rows: u32,
    animations: HashMap<String, Clip>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Clip {
    row: u32,
    frames: u32,
    frame_ms: u64,
    r#loop: bool,
    poster: u32,
}
impl Clip {
    fn frame(&self, ms: u64, reduced: bool) -> u32 {
        if reduced {
            return self.poster;
        }
        let frame = (ms / self.frame_ms) as u32;
        if self.r#loop {
            frame % self.frames
        } else {
            frame.min(self.frames - 1)
        }
    }
}

pub struct Mascot {
    atlas: Atlas,
    textures: Vec<TextureHandle>,
    pub mood: Mood,
    start: Instant,
    player: Option<(OutputStream, Sink)>,
}

impl Mascot {
    pub fn new(ctx: &Context) -> Self {
        let image = image::load_from_memory(PNG).unwrap().to_rgba8();
        let atlas: Atlas = serde_json::from_str(JSON).unwrap();
        // Keep individual frames below the initial OpenGL texture limit.
        let w = image.width() / atlas.columns;
        let h = image.height() / atlas.rows;
        let textures = (0..atlas.rows * atlas.columns)
            .map(|i| {
                let tile = image::imageops::crop_imm(
                    &image,
                    (i % atlas.columns) * w,
                    (i / atlas.columns) * h,
                    w,
                    h,
                )
                .to_image();
                ctx.load_texture(
                    format!("frame-{i}"),
                    ColorImage::from_rgba_unmultiplied([w as usize, h as usize], tile.as_raw()),
                    egui::TextureOptions::LINEAR,
                )
            })
            .collect();
        Self {
            atlas,
            textures,
            mood: Mood::Idle,
            start: Instant::now(),
            player: None,
        }
    }

    pub fn volume(&self, v: f32) {
        if let Some((_, sink)) = &self.player {
            sink.set_volume(v);
            if v == 0.0 {
                sink.stop()
            }
        }
    }

    pub fn change(&mut self, mood: Mood, volume: f32, replay: bool) {
        if mood == self.mood && !replay {
            return;
        }
        self.mood = mood;
        self.start = Instant::now();
        if let Some((_, sink)) = &self.player {
            sink.stop()
        }
        if volume <= 0.0 {
            return;
        }
        if self.player.is_none()
            && let Ok(mut stream) = OutputStreamBuilder::open_default_stream()
        {
            stream.log_on_drop(false);
            let sink = Sink::connect_new(stream.mixer());
            self.player = Some((stream, sink));
        }
        if let Some((stream, sink)) = &mut self.player
            && let Ok(next) = rodio::play(stream.mixer(), Cursor::new(CUES[mood as usize].1))
        {
            *sink = next;
            sink.set_volume(volume);
        }
    }
    pub fn show(&self, ui: &mut Ui, size: f32, reduced: bool) {
        let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
        self.paint(ui, rect, reduced);
    }

    pub fn paint(&self, ui: &Ui, rect: egui::Rect, reduced: bool) {
        let clip = &self.atlas.animations[CUES[self.mood as usize].0];
        let frame = clip.frame(self.start.elapsed().as_millis() as u64, reduced);
        let texture = &self.textures[(clip.row * self.atlas.columns + frame) as usize];
        egui::Image::new((texture.id(), rect.size())).paint_at(ui, rect);
        if !reduced && (clip.r#loop || frame + 1 < clip.frames) {
            ui.ctx()
                .request_repaint_after(Duration::from_millis(clip.frame_ms));
        }
    }
}

#[test]
fn atlas_and_audio() {
    let atlas: Atlas = serde_json::from_str(JSON).unwrap();
    let png = image::load_from_memory(PNG).unwrap();
    assert_eq!(
        (png.width(), png.height()),
        (atlas.columns * 256, atlas.rows * 256)
    );
    for (row, (name, data)) in CUES.iter().enumerate() {
        let clip = &atlas.animations[*name];
        assert_eq!(clip.row, row as u32);
        assert_eq!(
            clip.frame(clip.frame_ms * 16, false),
            if row == 6 { 15 } else { 0 }
        );
        assert_eq!(clip.frame(0, true), clip.poster);
        assert!(
            rodio::Decoder::try_from(Cursor::new(*data))
                .unwrap()
                .next()
                .is_some()
        );
    }
}
