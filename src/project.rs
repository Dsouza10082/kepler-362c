//! The macOS folder picker.
use anyhow::{Context, Result, ensure};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
use objc2_foundation::{NSString, ns_string};
use std::path::PathBuf;

pub fn choose_folder(message: &str) -> Result<Option<PathBuf>> {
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
    let path = PathBuf::from(
        url.path()
            .context("Cannot read the folder path.")?
            .to_string(),
    );
    ensure!(
        path.is_absolute() && !path.to_string_lossy().chars().any(char::is_control),
        "Invalid folder."
    );
    Ok(Some(path))
}
