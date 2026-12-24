use anyhow::{Context, Result, ensure};
use image::{DynamicImage, RgbaImage};
use std::io::Cursor;

#[cfg(target_os = "macos")]
pub use mac::{authorized, select, settings};
#[cfg(windows)]
pub use windows::{authorized, select, settings};

#[cfg(target_os = "macos")]
mod mac {
    use anyhow::{Result, ensure};
    use core_graphics::access::ScreenCaptureAccess;
    use std::process::Command;

    pub fn authorized() -> bool {
        ScreenCaptureAccess.preflight()
    }

    pub fn settings() -> Result<()> {
        let status = Command::new("/usr/bin/open")
            .arg("x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture")
            .status()?;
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
            "Screen Recording is off. Paste a screenshot or enable access in Settings."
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
        Ok(Some(super::encode(image::open(path)?)?))
    }

    #[test]
    fn repeated_denials_never_start_capture() {
        for _ in 0..3 {
            assert!(with_access::<()>(false, || panic!("capture attempted")).is_err());
        }
        assert_eq!(with_access(true, || Ok(42)).unwrap(), 42);
    }
}

#[cfg(windows)]
mod windows {
    use anyhow::{Result, ensure};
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
