//! Clipboard input is read only after an explicit paste in Talk.
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use std::{
    fs,
    io::{Cursor, Read},
    path::{Path, PathBuf},
};

const MAX_BYTES: usize = 16 * 1024 * 1024;
const MAX_BITMAP: usize = 64 * 1024 * 1024;
pub const PREFIX: &str = "[Attachment] ";
pub const SCREEN: &str = "[Screen] ";

#[derive(Clone)]
pub struct Attachment {
    pub name: String,
    pub mime: String,
    pub bytes: Bytes,
    /// Where a file copied from Finder or File Explorer is. Other data has no place on the disk.
    path: Option<PathBuf>,
    screen: bool,
}

impl Attachment {
    pub fn is_screen(&self) -> bool {
        self.screen
    }

    pub fn screen(png: Vec<u8>) -> Self {
        Self {
            name: "region.png".into(),
            mime: "image/png".into(),
            bytes: png.into(),
            path: None,
            screen: true,
        }
    }

    /// The message as it is saved. The path lets a later request open the file again.
    pub fn message(&self, prompt: &str) -> String {
        if self.screen {
            return format!("{SCREEN}{prompt}");
        }
        let path = self.path.as_ref().and_then(|path| path.to_str());
        let path = path.filter(|path| !path.contains(char::is_control));
        format!("{PREFIX}{}\n{prompt}", path.unwrap_or(&self.name))
    }

    /// The content of a text file. None for pictures, sounds and other data.
    pub fn text(&self) -> Option<&str> {
        std::str::from_utf8(&self.bytes)
            .ok()
            .filter(|text| !text.contains('\0'))
    }

    /// The file on the disk, or a copy of other data in this folder.
    pub fn place(&self, folder: &Path) -> Result<PathBuf> {
        if let Some(path) = &self.path {
            return Ok(path.clone());
        }
        let path = folder.join(&self.name);
        fs::write(&path, &self.bytes)?;
        Ok(path)
    }

    pub fn kind(&self) -> &'static str {
        match self.mime.split('/').next() {
            Some("audio") => "Audio",
            Some("image") => "Image",
            _ => "File",
        }
    }

    pub fn summary(&self) -> String {
        let n = self.bytes.len();
        let size = if n >= 1024 * 1024 {
            format!("{:.1} MiB", n as f64 / 1048576.)
        } else if n >= 1024 {
            format!("{:.1} KiB", n as f64 / 1024.)
        } else {
            format!("{n} B")
        };
        format!("{}  ·  {size}", self.kind())
    }

    fn new(name: &str, mime: &str, data: Vec<u8>) -> Result<Self> {
        ensure!(!data.is_empty(), "This file is empty.");
        ensure!(data.len() <= MAX_BYTES, "Choose a file up to 16 MiB.");
        let name = name.replace(
            |c: char| c.is_control() || matches!(c, '/' | '\\' | '"' | '\u{202e}'),
            "_",
        );
        Ok(Self {
            name,
            mime: mime.into(),
            bytes: data.into(),
            path: None,
            screen: false,
        })
    }
}

/// File contents and image decoding are handled off the UI thread.
pub enum Source {
    File(PathBuf),
    Data(&'static str, &'static str, Vec<u8>),
}

#[cfg(target_os = "macos")]
pub use mac::from_system_clipboard;
#[cfg(windows)]
pub use windows::from_system_clipboard;

#[cfg(target_os = "macos")]
mod mac {
    use super::{MAX_BITMAP, MAX_BYTES, Source};
    use anyhow::{Context, Result, ensure};
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::{NSString, ns_string};

    const TYPES: &[(&str, &str, &str)] = &[
        ("public.png", "clipboard.png", "image/png"),
        ("public.jpeg", "clipboard.jpg", "image/jpeg"),
        ("public.tiff", "clipboard.tiff", "image/tiff"),
        ("com.compuserve.gif", "clipboard.gif", "image/gif"),
        ("public.heic", "clipboard.heic", "image/heic"),
        ("com.microsoft.waveform-audio", "clipboard.wav", "audio/wav"),
        ("public.wav", "clipboard.wav", "audio/wav"),
        ("public.mp3", "clipboard.mp3", "audio/mpeg"),
        ("public.mpeg-4-audio", "clipboard.m4a", "audio/mp4"),
        ("com.apple.m4a-audio", "clipboard.m4a", "audio/mp4"),
        ("public.aiff-audio", "clipboard.aiff", "audio/aiff"),
        ("com.apple.coreaudio-format", "clipboard.caf", "audio/x-caf"),
        ("org.xiph.flac", "clipboard.flac", "audio/flac"),
        (
            "public.audio",
            "clipboard.audio",
            "application/octet-stream",
        ),
    ];

    pub fn clipboard(board: &NSPasteboard) -> Result<Option<Source>> {
        let Some(items) = board.pasteboardItems() else {
            return Ok(None);
        };
        let Some(item) = items.firstObject() else {
            return Ok(None);
        };
        if let Some(value) = item.stringForType(ns_string!("public.file-url")) {
            ensure!(items.len() == 1, "Paste one file per message.");
            let url = url::Url::parse(&value.to_string()).context("Invalid file URL.")?;
            ensure!(url.scheme() == "file", "Copy a local file from Finder.");
            let path = url
                .to_file_path()
                .map_err(|_| anyhow::anyhow!("Copy a local file from Finder."))?;
            return Ok(Some(Source::File(path)));
        }
        let types = item.types();
        for &(uti, name, mime) in TYPES {
            let key = NSString::from_str(uti);
            if !types.containsObject(&key) {
                continue;
            }
            ensure!(items.len() == 1, "Paste one item per message.");
            let data = item
                .dataForType(&key)
                .context("Clipboard data unavailable.")?;
            let limit = if mime == "image/tiff" {
                MAX_BITMAP
            } else {
                MAX_BYTES
            };
            ensure!(
                data.length() <= limit,
                "Clipboard item is too large. Choose a smaller file."
            );
            return Ok(Some(Source::Data(name, mime, data.to_vec())));
        }
        Ok(None)
    }

    pub fn from_system_clipboard() -> Result<Option<Source>> {
        clipboard(&NSPasteboard::generalPasteboard())
    }

    #[test]
    fn mac_pasteboard_file_png_audio_and_text() -> Result<()> {
        use objc2_foundation::NSData;
        use std::fs;
        // Use a private board so a test can never overwrite the user's clipboard.
        let board = NSPasteboard::pasteboardWithUniqueName();
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("notes 1.txt");
        fs::write(&path, "hello")?;
        let url = url::Url::from_file_path(&path).unwrap();
        board.clearContents();
        assert!(board.setString_forType(
            &NSString::from_str(url.as_str()),
            ns_string!("public.file-url")
        ));
        let doc = clipboard(&board)?.unwrap().load()?.file;
        assert_eq!(doc.name, "notes 1.txt");
        assert_eq!(doc.mime, "text/plain");
        assert_eq!(doc.bytes, "hello");
        assert_eq!(
            doc.message("summarize"),
            format!("[Attachment] {}\nsummarize", path.display())
        );
        assert_eq!(doc.place(dir.path())?, path);
        assert_eq!(doc.text(), Some("hello"));
        for (uti, bytes, kind) in [
            (
                "public.png",
                include_bytes!("../assets/animation/src-tauri/icons/icon.png").as_slice(),
                "Image",
            ),
            (
                "com.microsoft.waveform-audio",
                include_bytes!("../assets/animation/ui/audio/alerta.wav").as_slice(),
                "Audio",
            ),
        ] {
            board.clearContents();
            assert!(
                board.setData_forType(Some(&NSData::with_bytes(bytes)), &NSString::from_str(uti))
            );
            let preview = clipboard(&board)?.unwrap().load()?;
            assert_eq!(preview.file.kind(), kind);
            assert_eq!(&preview.file.bytes[..], bytes);
            assert_eq!(preview.file.text(), None);
            let copy = preview.file.place(dir.path())?;
            assert!(copy.starts_with(dir.path()) && fs::read(copy)? == bytes);
            assert_eq!(preview.thumbnail.is_some(), kind == "Image");
        }
        board.clearContents();
        assert!(board.setString_forType(
            ns_string!("Ordinary text"),
            ns_string!("public.utf8-plain-text")
        ));
        assert!(clipboard(&board)?.is_none());
        board.clearContents();
        Ok(())
    }
}

#[cfg(windows)]
mod windows {
    use super::{MAX_BITMAP, MAX_BYTES, Source};
    use anyhow::{Context, Result, ensure};
    use clipboard_win::{formats, get_clipboard, is_format_avail, raw::register_format};
    use std::path::PathBuf;

    /// `CF_UNICODETEXT` and `CF_DIB`.
    const TEXT: u32 = 13;
    const DIB: u32 = 8;

    /// What is on the clipboard, read without keeping it open.
    #[derive(Default)]
    struct Board {
        files: Vec<PathBuf>,
        text: bool,
        png: Option<Vec<u8>>,
        bitmap: Option<Vec<u8>>,
        wave: Option<Vec<u8>>,
    }

    fn raw(format: u32) -> Option<Vec<u8>> {
        is_format_avail(format)
            .then(|| get_clipboard::<Vec<u8>, _>(formats::RawData(format)).ok())
            .flatten()
    }

    fn choose(board: Board) -> Result<Option<Source>> {
        if !board.files.is_empty() {
            ensure!(board.files.len() == 1, "Paste one file per message.");
            return Ok(board.files.into_iter().next().map(Source::File));
        }
        // Text goes to the editor, even when an app also offers a picture of it.
        if board.text {
            return Ok(None);
        }
        let found = [
            (board.png, "clipboard.png", "image/png", MAX_BYTES),
            (board.bitmap, "clipboard.png", "image/png", MAX_BITMAP),
            (board.wave, "clipboard.wav", "audio/wav", MAX_BYTES),
        ]
        .into_iter()
        .find_map(|(data, name, mime, limit)| data.map(|data| (data, name, mime, limit)));
        let Some((data, name, mime, limit)) = found else {
            return Ok(None);
        };
        ensure!(
            data.len() <= limit,
            "Clipboard item is too large. Choose a smaller file."
        );
        Ok(Some(Source::Data(name, mime, data)))
    }

    pub fn from_system_clipboard() -> Result<Option<Source>> {
        let files = if is_format_avail(formats::CF_HDROP) {
            get_clipboard::<Vec<PathBuf>, _>(formats::FileList)
                .context("Clipboard data unavailable.")?
        } else {
            Vec::new()
        };
        let text = is_format_avail(TEXT);
        let png = register_format("PNG").and_then(|format| raw(format.get()));
        // Decode a plain bitmap only when nothing better is there.
        let bitmap = if files.is_empty() && !text && png.is_none() && is_format_avail(DIB) {
            Some(crate::screen::paste()?)
        } else {
            None
        };
        choose(Board {
            files,
            text,
            png,
            bitmap,
            wave: raw(formats::CF_WAVE),
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn name(board: Board) -> Option<String> {
            match choose(board).unwrap()? {
                Source::File(path) => Some(path.display().to_string()),
                Source::Data(name, mime, _) => Some(format!("{name} {mime}")),
            }
        }

        #[test]
        fn prefers_files_then_leaves_text_then_takes_media() {
            let data = || Some(vec![1]);
            assert_eq!(
                name(Board {
                    files: vec!["a.txt".into()],
                    text: true,
                    png: data(),
                    ..Default::default()
                }),
                Some("a.txt".into())
            );
            assert_eq!(
                name(Board {
                    text: true,
                    png: data(),
                    ..Default::default()
                }),
                None
            );
            assert_eq!(
                name(Board {
                    png: data(),
                    wave: data(),
                    ..Default::default()
                }),
                Some("clipboard.png image/png".into())
            );
            assert_eq!(
                name(Board {
                    wave: data(),
                    ..Default::default()
                }),
                Some("clipboard.wav audio/wav".into())
            );
            assert_eq!(name(Board::default()), None);
        }

        #[test]
        fn refuses_several_files_and_oversized_data() {
            let two = Board {
                files: vec!["a".into(), "b".into()],
                ..Default::default()
            };
            assert!(choose(two).is_err());
            let big = Board {
                png: Some(vec![0; MAX_BYTES + 1]),
                ..Default::default()
            };
            assert!(choose(big).is_err());
        }
    }
}

fn decode(data: &[u8]) -> Result<image::DynamicImage> {
    let mut reader = image::ImageReader::new(Cursor::new(data)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?)
}

pub struct Preview {
    pub file: Attachment,
    pub thumbnail: Option<eframe::egui::ColorImage>,
}

impl Source {
    pub fn load(self) -> Result<Preview> {
        let file = match self {
            Self::File(path) => {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .context("Invalid file name.")?;
                let meta = fs::symlink_metadata(&path).context("Cannot access the copied file.")?;
                ensure!(
                    meta.is_file(),
                    "Copy one regular file from {}.",
                    crate::platform::FILES
                );
                ensure!(
                    meta.len() <= MAX_BYTES as u64,
                    "Choose a file up to 16 MiB."
                );
                let mut bytes = Vec::new();
                fs::File::open(&path)
                    .context("Cannot open the copied file.")?
                    .take(MAX_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)?;
                let mime = mime_guess::from_path(&path).first_or_octet_stream();
                let mut file = Attachment::new(name, mime.essence_str(), bytes)?;
                file.path = Some(path);
                file
            }
            Self::Data(_, "image/tiff", data) => {
                let png = crate::screen::encode(
                    decode(&data).context("Could not decode the clipboard image.")?,
                )?;
                Attachment::new("clipboard.png", "image/png", png)?
            }
            Self::Data(name, "application/octet-stream", data) => {
                let (name, mime) = if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WAVE")
                {
                    ("clipboard.wav", "audio/wav")
                } else if data.starts_with(b"ID3") {
                    ("clipboard.mp3", "audio/mpeg")
                } else if data.starts_with(b"fLaC") {
                    ("clipboard.flac", "audio/flac")
                } else if data.get(4..8) == Some(b"ftyp") {
                    ("clipboard.m4a", "audio/mp4")
                } else {
                    (name, "audio/octet-stream")
                };
                Attachment::new(name, mime, data)?
            }
            Self::Data(name, mime, data) => Attachment::new(name, mime, data)?,
        };
        let thumbnail = if file.kind() == "Image" {
            decode(&file.bytes).ok().map(|img| {
                let img = img.thumbnail(128, 128).to_rgba8();
                eframe::egui::ColorImage::from_rgba_unmultiplied(
                    [img.width() as usize, img.height() as usize],
                    img.as_raw(),
                )
            })
        } else {
            None
        };
        Ok(Preview { file, thumbnail })
    }
}

#[test]
fn rejects_empty_oversized_and_indirect_files() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let path = folder.path().join("test.bin");
    let file = fs::File::create(&path)?;
    assert!(Source::File(path.clone()).load().is_err());
    file.set_len(MAX_BYTES as u64 + 1)?;
    assert!(Source::File(path.clone()).load().is_err());
    file.set_len(10)?;
    #[cfg(unix)]
    let link = folder.path().join("link.bin");
    // Creating a link on Windows needs a privilege, so only Unix checks that case.
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&path, &link)?;
        assert!(Source::File(link).load().is_err());
    }
    assert!(Source::File(folder.path().into()).load().is_err());
    Ok(())
}

impl Attachment {
    /// Estimate separated activity spans in short WAVs without assuming the source of a sound.
    pub fn audio_timing(&self) -> Option<String> {
        use rodio::Source as _;
        if !matches!(
            self.mime.as_str(),
            "audio/wav" | "audio/x-wav" | "audio/wave"
        ) || self.bytes.len() > 8 * 1024 * 1024
        {
            return None;
        }
        let decoder = rodio::Decoder::new_wav(Cursor::new(self.bytes.clone())).ok()?;
        let rate = usize::try_from(decoder.sample_rate())
            .ok()?
            .checked_mul(decoder.channels() as usize)?;
        if !(1000..=384000).contains(&rate) {
            return None;
        }
        let window = rate / 20;
        let mut energy = Vec::new();
        for (i, sample) in decoder.enumerate() {
            if i >= rate * 60 {
                return None;
            }
            if i % window == 0 {
                energy.push(0_f32);
            }
            *energy.last_mut()? += sample * sample;
        }
        let peak = energy.iter().copied().fold(0., f32::max);
        if peak < window as f32 * 0.00001 {
            return None;
        }
        let mut spans: Vec<(usize, usize)> = vec![];
        for (i, &e) in energy.iter().enumerate() {
            if e < peak * 0.0025 {
                continue;
            }
            if let Some((_, end)) = spans.last_mut()
                && i < *end + 6
            {
                *end = i + 1;
            } else {
                spans.push((i, i + 1));
            }
        }
        if spans.is_empty() || spans.len() > 32 {
            return None;
        }
        let times = spans
            .iter()
            .map(|(s, e)| format!("{:.2}–{:.2}s", *s as f32 / 20., *e as f32 / 20.))
            .collect::<Vec<_>>()
            .join(", ");
        Some(format!(
            "Measured waveform activity in {} separate intervals ({times}). Use these approximate timings to check the audio. Intervals can include noise or pauses in speech.",
            spans.len()
        ))
    }
}

#[test]
fn short_wav_activity_uses_signal_only() {
    let clip = Source::Data(
        "demo.wav",
        "audio/wav",
        include_bytes!("../tests/fixtures/sample.wav").to_vec(),
    )
    .load()
    .unwrap();
    let timing = clip.file.audio_timing().unwrap();
    assert!(timing.contains("3 separate intervals") && !timing.contains("dog"));
}
