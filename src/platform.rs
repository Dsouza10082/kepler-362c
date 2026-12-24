//! Words and helpers that differ between macOS and Windows.

/// The computer as it is named to the user.
pub const COMPUTER: &str = if cfg!(windows) { "PC" } else { "Mac" };
pub const SYSTEM: &str = if cfg!(windows) { "Windows" } else { "macOS" };
/// The app that shows files.
pub const FILES: &str = if cfg!(windows) {
    "File Explorer"
} else {
    "Finder"
};
pub const TRASH: &str = if cfg!(windows) {
    "Recycle Bin"
} else {
    "Trash"
};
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
pub const STOP_KEYS: &str = if cfg!(windows) { "Ctrl+." } else { "⌘." };
/// Opens the microphone from any app. macOS keeps Control+Option+Space for the keyboard layout.
pub const VOICE_KEYS: &str = if cfg!(windows) {
    "Ctrl+Alt+K"
} else {
    "Control+Option+K"
};
/// What helps when the microphone gives only silence.
pub const MICROPHONE: &str = if cfg!(windows) {
    "Windows sends no sound from the microphone. Allow desktop apps in Settings → Privacy & security → Microphone, and check that the microphone is not muted."
} else {
    "macOS sends no sound from the microphone. Allow Kepler in System Settings → Privacy & Security → Microphone, and check that the microphone is not muted."
};

/// The variable with the home folder.
pub const HOME: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

/// The home folder. The smoke test gives the agent one of its own through the environment, which
/// `dirs` reads only on macOS.
pub fn home() -> Option<std::path::PathBuf> {
    if cfg!(windows) {
        std::env::home_dir().filter(|home| home.is_absolute())
    } else {
        dirs::home_dir()
    }
}

/// The day and the time, as in "Thursday, 2026-12-24 18:05".
#[cfg(target_os = "macos")]
pub fn now() -> std::io::Result<String> {
    let now = std::process::Command::new("/bin/date")
        .arg("+%A, %Y-%m-%d %H:%M")
        .env("LC_ALL", "C")
        .output()?;
    Ok(String::from_utf8_lossy(&now.stdout).trim().to_owned())
}

#[cfg(windows)]
pub fn now() -> std::io::Result<String> {
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    let [year, month, day, weekday, hour, minute] = kepler_win::now();
    let name = DAYS[usize::from(weekday) % 7];
    Ok(format!(
        "{name}, {year}-{month:02}-{day:02} {hour:02}:{minute:02}"
    ))
}

/// Where Desktop and the others really are when they are not in the home folder. OneDrive takes
/// them along on many PCs. On a Mac they are always there.
pub fn places(home: &std::path::Path) -> String {
    // In the smoke test Windows would still name the folders of the user.
    if !cfg!(windows) || dirs::home_dir().as_deref() != Some(home) {
        return String::new();
    }
    [
        ("Desktop", dirs::desktop_dir()),
        ("Documents", dirs::document_dir()),
        ("Downloads", dirs::download_dir()),
    ]
    .into_iter()
    .filter_map(|(name, place)| Some((name, place?)))
    .filter(|(name, place)| *place != home.join(name))
    .map(|(name, place)| format!(" {name} folder: {}.", place.display()))
    .collect()
}

/// The languages of the user, as in "pt-BR", with the favorite one first.
#[cfg(target_os = "macos")]
pub fn languages() -> Vec<String> {
    use objc2_foundation::{NSUserDefaults, ns_string};
    let list =
        NSUserDefaults::standardUserDefaults().stringArrayForKey(ns_string!("AppleLanguages"));
    let names = list.iter().flat_map(|list| list.iter());
    names.map(|name| name.to_string()).collect()
}

#[cfg(windows)]
pub fn languages() -> Vec<String> {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Control Panel\International\User Profile")
        .and_then(|key| key.get_value("Languages"))
        .unwrap_or_default()
}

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

    /// A program of Windows. Absolute paths, so nothing on `PATH` or in the current folder is
    /// picked up.
    pub fn system(name: &str) -> PathBuf {
        system_root().join("System32").join(name)
    }

    pub fn powershell() -> PathBuf {
        system(r"WindowsPowerShell\v1.0\powershell.exe")
    }

    pub fn explorer() -> Command {
        Command::new(system_root().join("explorer.exe"))
    }
}
#[cfg(windows)]
pub use windows::*;

#[test]
fn another_home_folder_has_no_places() {
    assert_eq!(places(std::path::Path::new("/nowhere")), "");
}

#[test]
fn the_time_has_one_form_on_every_system() {
    let now = now().unwrap();
    let form = r"^(?:Mon|Tues|Wednes|Thurs|Fri|Satur|Sun)day, \d{4}-\d\d-\d\d \d\d:\d\d$";
    assert!(regex::Regex::new(form).unwrap().is_match(&now), "{now}");
}
