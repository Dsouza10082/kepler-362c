//! Resolve a user-supplied app name through the system's app list, never as a path or URL.
#[cfg(target_os = "macos")]
pub use mac::Application;
#[cfg(windows)]
pub use windows::Application;

#[cfg(target_os = "macos")]
mod mac {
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
            Ok(format!("Requested {} from macOS.", self.name()))
        }
    }
}

#[cfg(windows)]
mod windows {
    use anyhow::{Context, Result, ensure};
    use std::{os::windows::process::CommandExt, process::Command};
    use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

    /// Names that mean the same app. Windows lists apps under their localized names.
    const ALIASES: &[&[&str]] = &[
        &["calculator", "calculadora"],
        &[
            "notepad",
            "bloco de notas",
            "notes",
            "notas",
            "editor de texto",
        ],
        &["paint"],
        &[
            "file explorer",
            "explorador de arquivos",
            "explorer",
            "finder",
        ],
        &[
            "settings",
            "configuracoes",
            "ajustes",
            "configuracoes do sistema",
            "system settings",
        ],
        &[
            "task manager",
            "gerenciador de tarefas",
            "activity monitor",
            "monitor de atividade",
        ],
        &["terminal", "windows terminal"],
        &["clock", "relogio"],
        &["calendar", "calendario"],
        &["photos", "fotos"],
        &["maps", "mapas"],
        &["google chrome", "chrome"],
        &["visual studio code", "vs code", "vscode"],
        &["microsoft edge", "edge"],
        &["word", "microsoft word"],
        &["excel", "microsoft excel"],
        &["powerpoint", "microsoft powerpoint"],
        &["snipping tool", "ferramenta de captura"],
    ];

    /// Start menu entries that open a document or a web page rather than a program.
    const NOT_PROGRAMS: &[&str] = &[
        ".url", ".txt", ".htm", ".html", ".chm", ".pdf", ".ini", ".md", ".rtf",
    ];

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Application {
        name: String,
        /// `AppUserModelID` of the Start menu entry.
        id: String,
    }

    fn fold(name: &str) -> String {
        name.to_lowercase()
            .nfd()
            .filter(|c| !is_combining_mark(*c))
            .collect()
    }

    fn launchable(id: &str) -> bool {
        let lower = id.to_ascii_lowercase();
        !id.is_empty()
            && !id.contains('"')
            && !id.chars().any(char::is_control)
            && !lower.starts_with("http")
            && !NOT_PROGRAMS.iter().any(|end| lower.ends_with(end))
    }

    /// The first requested name, or one of its aliases, that the catalog lists exactly.
    fn pick(names: &[&str], catalog: &[(String, String)]) -> Option<Application> {
        names.iter().find_map(|name| {
            let name = fold(name.strip_suffix(".exe").unwrap_or(name));
            let aliases = ALIASES
                .iter()
                .find(|group| group.contains(&name.as_str()))
                .copied()
                .unwrap_or_default();
            std::iter::once(name.as_str())
                .chain(aliases.iter().copied())
                .find_map(|wanted| {
                    catalog
                        .iter()
                        .find(|(title, id)| fold(title) == wanted && launchable(id))
                        .map(|(title, id)| Application {
                            name: title.clone(),
                            id: id.clone(),
                        })
                })
        })
    }

    /// What the Start menu offers, read with a fixed script.
    fn catalog() -> Result<Vec<(String, String)>> {
        let script = format!(
            "{}Get-StartApps | ForEach-Object {{ $_.Name + [char]9 + $_.AppID }}",
            crate::platform::UTF8
        );
        let output = Command::new(crate::platform::powershell())
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .env_remove("KEPLER_API_KEY")
            .creation_flags(crate::platform::NO_WINDOW)
            .output()?;
        ensure!(output.status.success(), "Windows could not list the apps.");
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.trim().split_once('\t'))
            .map(|(name, id)| (name.to_owned(), id.to_owned()))
            .collect())
    }

    impl Application {
        pub fn resolve_names(names: &[&str]) -> Result<Self> {
            ensure!(
                names.iter().all(|name| !name.is_empty()
                    && name.len() <= 255
                    && !name.starts_with(['-', '.', '~'])
                    && !name.contains(['/', ':', '\\', ';', '|', '`', '$', '<', '>'])
                    && !name.chars().any(char::is_control)),
                "Use the app name as it appears in the Start menu, without a path or arguments."
            );
            pick(names, &catalog()?).context(
                "I couldn't find this app. Try its full name from the Start menu, without arguments.",
            )
        }

        pub fn prompt(&self) -> String {
            format!("Open {} on this PC?\n{}", self.name, self.id)
        }

        pub fn open(&self) -> Result<String> {
            // Explorer exits with status 1 even when it starts the app.
            crate::platform::explorer()
                .arg(format!("shell:AppsFolder\\{}", self.id))
                .env_remove("KEPLER_API_KEY")
                .status()?;
            Ok(format!("Requested {} from Windows.", self.name))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn entries() -> Vec<(String, String)> {
            [
                ("Calculadora", "calc!App"),
                ("Notepad++", "npp.exe"),
                ("Bloco de Notas", "notepad!App"),
                ("Google Chrome", "Chrome"),
                ("Manual", "C:\\docs\\manual.pdf"),
                ("Site", "https://example.com"),
            ]
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
            .to_vec()
        }

        #[test]
        fn exact_names_and_aliases_resolve() {
            let id = |name: &str| pick(&[name], &entries()).map(|app| app.id);
            assert_eq!(id("calculator").as_deref(), Some("calc!App"));
            assert_eq!(id("notepad").as_deref(), Some("notepad!App"));
            assert_eq!(id("notepad++").as_deref(), Some("npp.exe"));
            assert_eq!(id("chrome").as_deref(), Some("Chrome"));
            assert_eq!(id("chrom"), None);
        }

        #[test]
        fn documents_and_links_are_not_apps() {
            for name in ["manual", "site"] {
                assert_eq!(pick(&[name], &entries()), None, "{name}");
            }
        }

        #[test]
        fn paths_and_arguments_are_refused_before_any_lookup() {
            for name in ["C:\\tool.exe", "../x", "a;b", "-x", ""] {
                assert!(Application::resolve_names(&[name]).is_err(), "{name}");
            }
        }
    }
}
