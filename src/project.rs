//! The folder picker of the system.
use anyhow::{Result, ensure};
use std::path::PathBuf;

pub fn choose_folder(message: &str) -> Result<Option<PathBuf>> {
    let Some(path) = pick(message)? else {
        return Ok(None);
    };
    ensure!(
        path.is_absolute() && !path.to_string_lossy().chars().any(char::is_control),
        "Invalid folder."
    );
    Ok(Some(path))
}

/// The Windows picker shows only a title, so the message is the title.
#[cfg(windows)]
fn pick(message: &str) -> Result<Option<PathBuf>> {
    Ok(rfd::FileDialog::new().set_title(message).pick_folder())
}

#[cfg(target_os = "macos")]
fn pick(message: &str) -> Result<Option<PathBuf>> {
    use anyhow::Context;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSString, ns_string};

    let panel =
        NSOpenPanel::openPanel(MainThreadMarker::new().context("Choose a folder from Talk.")?);
    panel.setCanChooseDirectories(true);
    panel.setCanChooseFiles(false);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(false);
    panel.setMessage(Some(&NSString::from_str(message)));
    panel.setPrompt(Some(ns_string!("Select")));
    if panel.runModal() != NSModalResponseOK {
        return Ok(None);
    }
    let url = panel.URL().context("No folder selected.")?;
    ensure!(url.isFileURL(), "Select a local folder.");
    Ok(Some(PathBuf::from(
        url.path()
            .context("Cannot read the folder path.")?
            .to_string(),
    )))
}
