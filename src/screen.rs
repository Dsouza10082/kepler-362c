use anyhow::{Context, Result, ensure};
use image::{DynamicImage, RgbaImage};
use std::io::Cursor;

#[cfg(target_os = "macos")]
pub use mac::{
    WindowSelection, authorized, locked, microphone, picker_available, select, settings,
};
#[cfg(windows)]
pub use windows::{
    WindowSelection, authorized, locked, microphone, picker_available, select, settings,
};

#[cfg(target_os = "macos")]
mod mac {
    use super::encode;
    use anyhow::{Context, Result, ensure};
    use core_graphics::access::ScreenCaptureAccess;
    use image::{DynamicImage, RgbaImage};
    use screencapturekit::{
        cm::SCFrameStatus,
        content_sharing_picker::{
            SCContentSharingPicker as Picker, SCContentSharingPickerConfiguration,
            SCContentSharingPickerMode, SCPickerEvent, SCPickerResult, SCPickerSubscription,
        },
        prelude::*,
        screenshot_manager::CGImageExt,
        stream::content_filter::SCShareableContentStyle,
    };
    use std::{process::Command, time::Duration};

    pub fn authorized() -> bool {
        ScreenCaptureAccess.preflight()
    }

    pub fn settings() -> Result<()> {
        privacy("Privacy_ScreenCapture")
    }

    /// Where the user allows the microphone.
    pub fn microphone() -> Result<()> {
        privacy("Privacy_Microphone")
    }

    // Only a successful query with the current user's active, logged-in session
    // permits listening. The lock flag is normally absent when unlocked.
    pub fn locked() -> bool {
        let session = Command::new("/usr/sbin/ioreg")
            .args(["-n", "Root", "-d1", "-a"])
            .output();
        !session.is_ok_and(|session| {
            session.status.success()
                && active_session(&session.stdout, rustix::process::getuid().as_raw())
        })
    }

    fn active_session(bytes: &[u8], uid: u32) -> bool {
        let Ok(plist::Value::Dictionary(root)) = plist::from_bytes(bytes) else {
            return false;
        };
        let Some(plist::Value::Array(users)) = root.get("IOConsoleUsers") else {
            return false;
        };
        users.iter().any(|session| {
            let Some(user) = session.as_dictionary() else {
                return false;
            };
            let yes = |key: &str| user.get(key).and_then(plist::Value::as_boolean) == Some(true);
            yes("kCGSSessionOnConsoleKey")
                && yes("kCGSessionLoginDoneKey")
                && user
                    .get("kCGSSessionUserIDKey")
                    .and_then(plist::Value::as_unsigned_integer)
                    == Some(uid.into())
                && matches!(
                    user.get("CGSSessionScreenIsLocked"),
                    None | Some(plist::Value::Boolean(false))
                )
        })
    }

    #[test]
    fn unknown_or_inactive_session_blocks_voice() {
        let sample = |lock: &str| {
            format!(
                r#"<plist version="1.0"><dict><key>IOConsoleUsers</key>
            <array><dict><key>kCGSSessionOnConsoleKey</key><true/>
            <key>kCGSessionLoginDoneKey</key><true/>
            <key>kCGSSessionUserIDKey</key><integer>501</integer>{lock}
            </dict></array></dict></plist>"#
            )
        };
        assert!(active_session(sample("").as_bytes(), 501));
        assert!(!active_session(sample("").as_bytes(), 502));
        for value in ["<true/>", "<string>unknown</string>"] {
            let xml = sample(&format!("<key>CGSSessionScreenIsLocked</key>{value}"));
            assert!(!active_session(xml.as_bytes(), 501));
        }
        assert!(!active_session(b"", 501));
        assert!(!active_session(b"invalid", 501));
    }

    /// Open one list of Privacy & Security in System Settings.
    fn privacy(list: &str) -> Result<()> {
        let page = format!("x-apple.systempreferences:com.apple.preference.security?{list}");
        let status = Command::new("/usr/bin/open").arg(page).status()?;
        ensure!(
            status.success(),
            "Open Privacy & Security in System Settings."
        );
        Ok(())
    }

    pub fn select() -> Result<Option<Vec<u8>>> {
        // Recheck at the point of use, even if the panel still shows an old grant.
        with_access(authorized(), capture)
    }

    fn with_access<T>(allowed: bool, capture: impl FnOnce() -> Result<T>) -> Result<T> {
        ensure!(
            allowed,
            "Direct region access is unavailable for this build. Choose a window or paste a screenshot."
        );
        capture()
    }

    fn capture() -> Result<Option<Vec<u8>>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("region.png");
        let status = Command::new("/usr/sbin/screencapture")
            .args(["-i", "-x", "-t", "png"])
            .arg(&path)
            .status()?;
        if !path.try_exists()? && (status.success() || status.code() == Some(1)) {
            return Ok(None);
        }
        ensure!(status.success(), "Capture failed. Try Paste screenshot.");
        Ok(Some(encode(image::open(path)?)?))
    }

    #[test]
    fn repeated_denials_never_start_capture() {
        for _ in 0..3 {
            assert!(with_access::<()>(false, || panic!("capture attempted")).is_err());
        }
        assert_eq!(with_access(true, || Ok(42)).unwrap(), 42);
    }

    pub fn picker_available() -> bool {
        Picker::is_available()
    }

    // Keep the system picker active until its SCStream has stopped. A separate
    // screenshot request asks macOS for a different, app-wide grant.
    pub struct WindowSelection {
        observer: SCPickerSubscription,
        events: tokio::sync::mpsc::Receiver<SCPickerEvent>,
    }

    fn configuration() -> Result<SCContentSharingPickerConfiguration> {
        let mut config = SCContentSharingPickerConfiguration::new()?;
        config.set_allowed_picker_modes(&[SCContentSharingPickerMode::SingleWindow]);
        config.set_allows_changing_selected_content(false);
        Ok(config)
    }

    impl WindowSelection {
        // Must run in the main-thread button handler.
        pub fn present() -> Result<Self> {
            ensure!(
                picker_available(),
                "Window selection needs macOS 14 or later."
            );
            Picker::set_default_configuration(&configuration()?)?;
            let (tx, events) = tokio::sync::mpsc::channel(1);
            let observer = Picker::add_observer(move |event| {
                let _ = tx.try_send(event);
            })?;
            Picker::present_using_style(SCShareableContentStyle::Window)?;
            Ok(Self { observer, events })
        }

        pub async fn preview(mut self) -> Result<Option<Vec<u8>>> {
            let event = tokio::time::timeout(Duration::from_secs(120), self.events.recv())
                .await
                .context("Window selection timed out.")?
                .context("Window selection ended.")?;
            let picked = match event {
                SCPickerEvent::Updated {
                    result,
                    stream: None,
                } => result,
                SCPickerEvent::Cancelled { .. } => return Ok(None),
                _ => anyhow::bail!("Window selection failed. Try Paste screenshot."),
            };
            let image = tokio::task::spawn_blocking(move || capture_frame(picked)).await?;
            drop(self.observer);
            Ok(Some(encode(image?)?))
        }
    }

    fn capture_frame(picked: SCPickerResult) -> Result<DynamicImage> {
        let filter = picked.filter();
        ensure!(
            filter.style()? == SCShareableContentStyle::Window,
            "Choose one window."
        );
        let (w, h) = picked.pixel_size();
        ensure!(w > 0 && h > 0, "The selected window is unavailable.");
        let scale = (1920.0 / f64::from(w.max(h))).min(1.0);
        let config = SCStreamConfiguration::new()
            .with_width(((w as f64 * scale).round() as u32).max(1))
            .with_height(((h as f64 * scale).round() as u32).max(1))
            .with_pixel_format(PixelFormat::BGRA)
            .with_captures_audio(false)
            .with_shows_cursor(false)
            .with_queue_depth(3);
        let mut stream = SCStream::new(&filter, &config)?;
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let sent = std::sync::atomic::AtomicBool::new(false);
        stream.add_output_handler(
            move |frame: CMSampleBuffer, _| {
                if frame.frame_status() != Some(SCFrameStatus::Complete)
                    || frame.pixel_buffer().is_none()
                {
                    return;
                }
                if !sent.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    let _ = tx.try_send(frame);
                }
            },
            SCStreamOutputType::Screen,
        )?;
        stream
            .start_capture()
            .context("macOS could not share this window. Try Paste screenshot.")?;
        // Always stop on timeout or a disconnected handler, before converting pixels.
        let frame = rx.recv_timeout(Duration::from_secs(4));
        stream
            .stop_capture()
            .context("Could not finish window selection.")?;
        frame_image(frame.context("No window preview received. Try Paste screenshot.")?)
    }

    fn frame_image(frame: CMSampleBuffer) -> Result<DynamicImage> {
        let image = frame
            .cg_image()
            .map_err(|_| anyhow::anyhow!("Could not convert the selected window."))?;
        let pixels = RgbaImage::from_raw(
            image.width().try_into()?,
            image.height().try_into()?,
            image.rgba_data()?,
        )
        .context("Incomplete window preview.")?;
        Ok(DynamicImage::ImageRgba8(pixels))
    }

    #[test]
    fn only_single_window_selection_is_enabled() -> Result<()> {
        if picker_available() {
            let config = configuration()?;
            assert_eq!(
                config.allowed_picker_modes(),
                [SCContentSharingPickerMode::SingleWindow]
            );
            assert!(!config.allows_changing_selected_content());
        }
        Ok(())
    }

    #[test]
    fn preview_from_one_native_video_frame() -> Result<()> {
        use screencapturekit::cv::CVPixelBuffer;
        let buffer = CVPixelBuffer::create(98, 62, u32::from_be_bytes(*b"BGRA")).unwrap();
        let sample =
            CMSampleBuffer::create_for_image_buffer(&buffer, CMTime::ZERO, CMTime::ZERO).unwrap();
        let bytes = encode(frame_image(sample)?)?;
        let preview = image::load_from_memory(&bytes)?;
        assert_eq!((preview.width(), preview.height()), (98, 62));
        Ok(())
    }
}

#[cfg(windows)]
mod windows {
    use anyhow::{Result, bail, ensure};
    use clipboard_win::raw::seq_num;
    use std::time::{Duration, Instant};

    const WAIT: Duration = Duration::from_secs(45);

    /// Windows asks no permission to use its own snipping overlay.
    pub fn authorized() -> bool {
        true
    }

    pub fn settings() -> Result<()> {
        Ok(())
    }

    /// Where the user allows the microphone.
    pub fn microphone() -> Result<()> {
        crate::platform::explorer()
            .arg("ms-settings:privacy-microphone")
            .status()?;
        Ok(())
    }

    pub use kepler_win::locked;

    /// Opens the Windows region selector and takes the image it puts on the clipboard. The
    /// overlay reports no cancellation, so an untouched clipboard ends the wait.
    pub fn select() -> Result<Option<Vec<u8>>> {
        let before = seq_num();
        let status = crate::platform::explorer().arg("ms-screenclip:").status()?;
        // Explorer exits with status 1 even when it starts the overlay.
        ensure!(
            status.code().is_some_and(|code| code <= 1),
            "Capture failed. Try Paste screenshot."
        );
        let start = Instant::now();
        let mut seen = before;
        while start.elapsed() < WAIT {
            std::thread::sleep(Duration::from_millis(200));
            let now = seq_num();
            if now != seen {
                // The image can arrive a moment after the sequence number changes.
                if let Ok(png) = super::paste() {
                    return Ok(Some(png));
                }
                if start.elapsed() > Duration::from_secs(1) {
                    seen = now;
                }
            }
        }
        Ok(None)
    }

    /// The snipping overlay already selects a single window.
    pub fn picker_available() -> bool {
        false
    }

    pub struct WindowSelection;

    impl WindowSelection {
        pub fn present() -> Result<Self> {
            bail!("Choose Select region.")
        }

        pub async fn preview(self) -> Result<Option<Vec<u8>>> {
            bail!("Choose Select region.")
        }
    }
}

pub fn paste() -> Result<Vec<u8>> {
    let data = arboard::Clipboard::new()?.get_image().with_context(|| {
        format!(
            "Copy a screenshot with {} first.",
            crate::platform::SCREENSHOT_KEYS
        )
    })?;
    from_clipboard(data)
}

fn from_clipboard(data: arboard::ImageData<'_>) -> Result<Vec<u8>> {
    let (width, height) = (u32::try_from(data.width)?, u32::try_from(data.height)?);
    ensure!(width > 0 && height > 0, "Empty image.");
    let image = RgbaImage::from_raw(width, height, data.bytes.into_owned())
        .context("Incomplete clipboard image.")?;
    encode(DynamicImage::ImageRgba8(image))
}

pub(crate) fn encode(image: DynamicImage) -> Result<Vec<u8>> {
    let image = if image.width().max(image.height()) > 1920 {
        image.thumbnail(1920, 1920)
    } else {
        image
    };
    let mut buffer = Cursor::new(Vec::new());
    image.write_to(&mut buffer, image::ImageFormat::Png)?;
    ensure!(
        buffer.position() <= 8 * 1024 * 1024,
        "Select a smaller region."
    );
    Ok(buffer.into_inner())
}

#[test]
fn clipboard_is_validated_and_resized_for_preview() {
    use arboard::ImageData;
    let data = ImageData {
        width: 3840,
        height: 20,
        bytes: vec![255; 3840 * 20 * 4].into(),
    };
    let preview = image::load_from_memory(&from_clipboard(data).unwrap()).unwrap();
    assert_eq!((preview.width(), preview.height()), (1920, 10));
    assert!(
        from_clipboard(ImageData {
            width: 4,
            height: 2,
            bytes: vec![0; 4].into()
        })
        .is_err()
    );
}
