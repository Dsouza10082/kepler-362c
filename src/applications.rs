//! Resolve a user-supplied app name through Launch Services, never as a path or URL.
use anyhow::{Context, Result, ensure};
use objc2_app_kit::NSWorkspace;
use objc2_foundation::{NSBundle, NSString};
use std::{fs, os::unix::fs::MetadataExt, path::PathBuf, process::Command};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Application {
    path: PathBuf,
    id: String,
    executable: (u64, u64),
}

fn alias(name: &str) -> &str {
    match name {
        "calculadora" => "calculator",
        "calendario" => "calendar",
        "relogio" => "clock",
        "mapas" => "maps",
        "notas" => "notes",
        "pre-visualizacao" | "pre visualizacao" => "preview",
        "lembretes" => "reminders",
        "ajustes"
        | "ajustes do sistema"
        | "configuracoes do sistema"
        | "preferencias do sistema" => "system settings",
        "editor de texto" | "text edit" => "textedit",
        "monitor de atividade" => "activity monitor",
        "utilitario de disco" => "disk utility",
        "fotos" => "photos",
        "musica" => "music",
        "mensagens" => "messages",
        "chrome" => "google chrome",
        "vs code" | "vscode" => "visual studio code",
        "word" => "microsoft word",
        "excel" => "microsoft excel",
        "powerpoint" => "microsoft powerpoint",
        other => other,
    }
}

impl Application {
    pub fn resolve_names(names: &[&str]) -> Result<Self> {
        ensure!(
            names.iter().all(|name| !name.is_empty()
                && name.len() <= 255
                && !name.starts_with(['-', '.', '~'])
                && !name.contains(['/', ':', '\\', ';', '|', '`', '$', '<', '>'])
                && !name.chars().any(char::is_control)),
            "Use the app name as it appears in Finder, without a path or arguments."
        );
        let workspace = NSWorkspace::sharedWorkspace();
        // The newer bundle-identifier API cannot look up a display name.
        #[allow(deprecated)]
        let lookup = |s: &str| workspace.fullPathForApplication(&NSString::from_str(s));
        let result = names
            .iter()
            .find_map(|name| {
                let name = name.strip_suffix(".app").unwrap_or(name);
                lookup(name).or_else(|| {
                    let alternative = alias(name);
                    (alternative != name).then(|| lookup(alternative)).flatten()
                })
            })
            .context(
                "I couldn't find this app. Try its full name from Finder, without arguments.",
            )?;
        let path = PathBuf::from(result.to_string())
            .canonicalize()
            .context("This app is no longer installed.")?;
        ensure!(
            path.is_absolute()
                && path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("app"))
                && path.is_dir()
                && !path.to_string_lossy().chars().any(char::is_control),
            "The result is not an application bundle."
        );
        let bundle = NSBundle::bundleWithPath(&NSString::from_str(&path.to_string_lossy()))
            .context("Invalid macOS app.")?;
        let id = bundle
            .bundleIdentifier()
            .context("Missing app identifier.")?
            .to_string();
        let executable = bundle.executablePath().context("Missing app executable.")?;
        let file = fs::metadata(executable.to_string())?;
        ensure!(
            file.is_file() && file.mode() & 0o111 != 0,
            "Invalid app executable."
        );
        Ok(Self {
            path,
            id,
            executable: (file.dev(), file.ino()),
        })
    }

    fn name(&self) -> &str {
        self.path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("application")
    }

    pub fn standard_app(&self) -> bool {
        self.path.starts_with("/System/Applications")
            || self
                .path
                .starts_with("/System/Library/CoreServices/Finder.app")
            || self
                .path
                .starts_with("/System/Volumes/Preboot/Cryptexes/App/System/Applications")
            || self.path.parent() == Some(std::path::Path::new("/Applications"))
    }

    pub fn prompt(&self) -> String {
        format!("Open {} on this Mac?\n{}", self.name(), self.path.display())
    }

    pub fn open(&self) -> Result<String> {
        let result = Command::new("/usr/bin/open")
            .arg(&self.path)
            .env_remove("KEPLER_API_KEY")
            .output()?;
        ensure!(
            result.status.success(),
            "macOS could not open this application."
        );
        Ok(format!("Opened {}.", self.name()))
    }
}
