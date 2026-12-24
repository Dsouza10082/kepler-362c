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

/// `canonicalize` without the `\\?\` prefix that Windows adds, which shells and Git reject.
pub fn canonical(path: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let full = path.canonicalize()?;
    #[cfg(windows)]
    let full = simplified(full);
    Ok(full)
}

/// Removes the verbatim prefix from a drive path. Other verbatim paths need it.
#[cfg(windows)]
pub fn simplified(path: std::path::PathBuf) -> std::path::PathBuf {
    match path.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.into(),
        _ => path,
    }
}

/// A directory junction, which unlike a symbolic link needs no privilege.
#[cfg(all(windows, test))]
pub fn junction(target: &std::path::Path, link: &std::path::Path) {
    let status = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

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

    /// A script as `-EncodedCommand` takes it, so no quoting can change what runs.
    pub fn encoded(script: &str) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut text = String::new();
        for chunk in bytes.chunks(3) {
            let mut group = [0; 3];
            group[..chunk.len()].copy_from_slice(chunk);
            let value = u32::from_be_bytes([0, group[0], group[1], group[2]]);
            for i in 0..4 {
                text.push(if i <= chunk.len() {
                    TABLE[(value >> (18 - 6 * i)) as usize & 63] as char
                } else {
                    '='
                });
            }
        }
        text
    }

    #[test]
    fn scripts_are_encoded_as_utf16_base64() {
        assert_eq!(encoded("dir"), "ZABpAHIA");
        assert_eq!(encoded("a"), "YQA=");
        assert_eq!(encoded("ab"), "YQBiAA==");
    }

    pub fn explorer() -> Command {
        Command::new(system_root().join("explorer.exe"))
    }
}
#[cfg(windows)]
pub use windows::*;
