//! Words and helpers that differ between macOS and Windows.

/// The computer as it is named to the user.
pub const COMPUTER: &str = if cfg!(windows) { "PC" } else { "Mac" };
/// Where the API key is kept.
pub const KEY_STORE: &str = if cfg!(windows) {
    "Windows Credential Manager"
} else {
    "Keychain"
};
pub const PASTE_KEYS: &str = if cfg!(windows) { "Ctrl+V" } else { "⌘V" };
pub const SCREENSHOT_KEYS: &str = if cfg!(windows) {
    "Win + Shift + S"
} else {
    "Control + Shift + Command + 4"
};
pub const ACTIONS: &str = if cfg!(windows) {
    "PC actions"
} else {
    "Mac actions"
};

#[cfg(windows)]
mod windows {
    use std::{path::PathBuf, process::Command};

    /// `CREATE_NO_WINDOW`: a console program started by the app stays invisible.
    pub const NO_WINDOW: u32 = 0x0800_0000;
    /// Prefix of every script whose output is read back.
    pub const UTF8: &str = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; ";

    fn system_root() -> PathBuf {
        std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
    }

    /// Absolute paths, so nothing on `PATH` or in the current folder is picked up.
    pub fn powershell() -> PathBuf {
        system_root().join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
    }

    pub fn explorer() -> Command {
        Command::new(system_root().join("explorer.exe"))
    }
}
#[cfg(windows)]
pub use windows::*;
