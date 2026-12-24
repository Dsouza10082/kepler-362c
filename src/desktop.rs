//! Local intent recognition never asks a model what to execute.
use crate::{
    applications::Application,
    utilities::{UTILITIES, Utility},
};
use anyhow::{Result, bail, ensure};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action<A> {
    App(A),
    Run(Utility, bool),
    Project(String),
}

pub type LocalAction = Action<Application>;
type Intent = Action<String>;

/// A folder comes only from the native picker, never from chat or a reference.
#[derive(Clone)]
pub struct Approval {
    pub action: LocalAction,
    pub folder: Option<std::path::PathBuf>,
}

impl From<LocalAction> for Approval {
    fn from(action: LocalAction) -> Self {
        Self {
            action,
            folder: None,
        }
    }
}

impl Approval {
    pub fn execute(self) -> Result<String> {
        match self.action {
            LocalAction::App(app) => app.open(),
            LocalAction::Run(cmd, terminal) => cmd.execute(terminal),
            LocalAction::Project(name) => crate::project::check(&name, self.folder.as_deref()),
        }
    }
}

pub fn wants_help(text: &str) -> bool {
    if text == "/mac" {
        return true;
    }
    if !text.contains('/') && text.len() <= 150 {
        return matches!(
            strip_trailing(
                &request(text),
                &[" in terminal", " in the terminal", " no terminal"]
            ),
            "run commands"
                | "execute commands"
                | "what commands can you run"
                | "what commands are available"
                | "quais comandos voce consegue executar"
                | "quais comandos estao disponiveis"
                | "what commands can you execute"
                | "quais comandos voce pode executar"
                | "executar comandos"
                | "rodar comandos"
                | "mac actions"
                | "pc actions"
                | "windows actions"
        );
    }
    false
}

pub fn help() -> String {
    let commands = UTILITIES
        .iter()
        .map(Utility::command)
        .collect::<Vec<_>>()
        .join(", ");
    let computer = crate::platform::COMPUTER;
    let (app, monitor) = if cfg!(windows) {
        ("path or app ID", "Abra o Gerenciador de Tarefas")
    } else {
        ("path", "Abra o Monitor de Atividade")
    };
    format!(
        "Ask for an installed app by name, like “Open Visual Studio Code” or “{monitor}”. Check its {app} before confirming.\n\nTry “Show battery status” or “Quanto espaço livre tenho no disco?” for results here. Add “in Terminal” or “no Terminal” for a new Terminal window.\n\nFor a read-only setup check, ask “Configure the sample project”. Choose a folder or check the {computer} alone. Project installation is unavailable.\n\nAvailable commands\n{commands}"
    )
}

pub fn has_command_output(text: &str) -> bool {
    matches!(intent(text), Ok(Some(Intent::Run(_, false))))
}

/// Recognize local requests without looking up apps on every keystroke or history replay.
pub fn is_local(text: &str) -> bool {
    text.trim_start().starts_with('/') || wants_help(text) || !matches!(intent(text), Ok(None))
}
fn strip_leading<'a>(s: &'a str, phrases: &[&str]) -> &'a str {
    phrases.iter().find_map(|p| s.strip_prefix(p)).unwrap_or(s)
}

fn strip_trailing<'a>(s: &'a str, phrases: &[&str]) -> &'a str {
    phrases.iter().find_map(|p| s.strip_suffix(p)).unwrap_or(s)
}

// Only match a complete request. Never extract commands from quoted instructions,
// screen questions, explanations or a sequence of shell operations.
fn request(text: &str) -> String {
    use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};
    let folded: String = text
        .to_lowercase()
        .nfd()
        .filter(|c| !is_combining_mark(*c))
        .collect();
    let line = folded
        .trim_end_matches(['.', '?', '!'])
        .replace(',', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut s = line.as_str();
    for _ in 0..4 {
        let next = strip_leading(
            s,
            &[
                "kepler ",
                "kepler-362c ",
                "please ",
                "could you ",
                "can you ",
                "would you ",
                "i want you to ",
                "por favor ",
                "voce pode ",
                "voce poderia ",
                "voce consegue ",
                "consegue ",
                "tem como ",
                "pode ",
                "poderia ",
                "quero que voce ",
                "preciso que voce ",
                "quero ",
            ],
        );
        if next == s {
            break;
        }
        s = next;
    }
    for _ in 0..3 {
        s = strip_trailing(
            s,
            &[
                " por favor",
                " please",
                " pra mim",
                " para mim",
                " for me",
                " no mac",
                " no meu mac",
                " on my mac",
                " in my computer",
                " on my computer",
                " on this computer",
                " on this mac",
                " in my mac",
                " no meu computador",
                " no computador",
                " neste computador",
                " neste mac",
            ],
        );
    }
    s.to_owned()
}

fn unquote(s: &str) -> &str {
    for (open, close) in [('"', '"'), ('\'', '\''), ('`', '`'), ('“', '”')] {
        if let Some(inner) = s.strip_prefix(open).and_then(|v| v.strip_suffix(close)) {
            return inner;
        }
    }
    s
}

fn utility(command: &str, in_terminal: bool) -> Result<Intent> {
    let terminal = &["no terminal ", "in terminal ", "in the terminal "];
    let rest = strip_leading(command, terminal);
    let name = strip_leading(
        rest,
        &["o comando ", "comando ", "the command ", "command ", "o "],
    );
    let target = strip_leading(name, terminal);
    let Some(cmd) = Utility::find(unquote(target)) else {
        bail!(
            "That command or its arguments are unavailable. Choose Mac actions to see supported commands."
        );
    };
    Ok(Intent::Run(
        cmd,
        in_terminal || rest != command || target != name,
    ))
}

fn project_request(line: &str) -> Result<Option<String>> {
    let Some(rest) = [
        "configure ",
        "set up ",
        "setup ",
        "install ",
        "prepare ",
        "check ",
        "configurar ",
        "configura ",
        "instale ",
        "instalar ",
        "preparar ",
        "verifique ",
    ]
    .iter()
    .find_map(|verb| line.strip_prefix(verb)) else {
        return Ok(None);
    };
    let rest = strip_leading(rest, &["the ", "this ", "my ", "o ", "este ", "meu "]);
    let name = match rest {
        "project" | "projeto" => "project",
        _ => {
            let Some(name) = rest
                .strip_prefix("project ")
                .or_else(|| rest.strip_prefix("projeto "))
                .or_else(|| rest.strip_suffix(" project"))
                .or_else(|| rest.strip_suffix(" projeto"))
            else {
                return Ok(None);
            };
            unquote(name)
        }
    };
    ensure!(
        !name.is_empty()
            && name.len() <= 96
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || " ._-".contains(c)),
        "Use just the project name, then select its folder in Talk."
    );
    Ok(Some(name.to_owned()))
}

fn intent(text: &str) -> Result<Option<Intent>> {
    let text = text.trim();
    if let Some(name) = text.strip_prefix("/open ") {
        return Ok(Some(Intent::App(name.trim().to_lowercase())));
    }
    if let Some(command) = text.strip_prefix("/run ") {
        return utility(command.trim(), false).map(Some);
    }
    match text {
        "/run" | "/open" => bail!("Choose Mac actions in Talk for examples."),
        _ if text.starts_with(['/', '[']) => return Ok(None),
        _ => {}
    }
    let line = request(text);
    let prefix = strip_leading(&line, &["no terminal ", "in terminal ", "in the terminal "]);
    let body = strip_trailing(
        prefix,
        &[
            " no terminal",
            " pelo terminal",
            " in the terminal",
            " in terminal",
        ],
    );
    let in_terminal = body != line;
    let action = if let Some(name) = project_request(body)? {
        Intent::Project(name)
    } else if let Some(cmd) = Utility::find(body) {
        Intent::Run(cmd, in_terminal)
    } else {
        let Some((verb, rest)) = body.split_once(' ') else {
            if in_terminal {
                bail!("Choose Mac actions to see supported commands.");
            }
            return Ok(None);
        };
        match verb {
            "abra" | "abre" | "abrir" | "inicie" | "inicia" | "iniciar" | "open" | "launch" => {
                if body.starts_with("open source ") {
                    return Ok(None);
                }
                let name = strip_leading(rest, &["o ", "a ", "the "]);
                if let Some(command) = name
                    .strip_prefix("terminal e ")
                    .or_else(|| name.strip_prefix("terminal and "))
                {
                    match command.split_once(' ') {
                        Some(("rode" | "execute" | "run", args)) => utility(args, true)?,
                        _ => bail!("Ask for one action at a time."),
                    }
                } else {
                    Intent::App(rest.to_owned())
                }
            }
            "execute" | "executa" | "executar" | "rode" | "roda" | "rodar" | "run" => {
                utility(rest, in_terminal)?
            }
            _ if in_terminal => bail!("Choose Mac actions to see supported commands."),
            _ => return Ok(None),
        }
    };
    ensure!(
        !text.contains(['\n', '\r']),
        "Use a single line for a local action."
    );
    Ok(Some(action))
}

impl LocalAction {
    pub fn parse(text: &str) -> Result<Option<Self>> {
        if wants_help(text.trim()) {
            return Ok(None);
        }
        Ok(match intent(text)? {
            Some(Intent::App(name)) => {
                let noun = strip_leading(&name, &["o ", "a ", "os ", "as ", "the "]);
                let short =
                    strip_leading(noun, &["app ", "aplicativo ", "programa ", "application "]);
                let short = strip_trailing(short, &[" app"]);
                // Try the full title before dropping words that may belong to it (App Store).
                let mut candidates = vec![unquote(&name), unquote(noun), unquote(short)];
                candidates.dedup();
                Some(Self::App(Application::resolve_names(&candidates)?))
            }
            Some(Intent::Project(name)) => Some(Self::Project(name)),
            Some(Intent::Run(cmd, terminal)) => Some(Self::Run(cmd, terminal)),
            None => None,
        })
    }

    pub fn tool(&self) -> &'static str {
        match self {
            Self::App(_) => "desktop.open",
            Self::Project(_) => "desktop.project",
            Self::Run(_, _) => "desktop.utility",
        }
    }

    pub fn prompt(&self) -> String {
        match self {
            Self::App(app) => app.prompt(),
            Self::Project(name) => format!(
                "Check setup for {name}? Run {} locally. Optional folder check looks for project files. No installation or scripts.",
                crate::project::CHECKS.join(", ")
            ),

            Self::Run(cmd, terminal) => {
                let destination = if *terminal {
                    "in a new Terminal window"
                } else {
                    "and show output here"
                };
                format!("Run {} {destination}?", cmd.command())
            }
        }
    }
}

#[test]
fn accepts_only_named_actions() {
    assert_eq!(
        LocalAction::parse("/open calculator").unwrap(),
        LocalAction::parse("Open Calculator").unwrap()
    );
    for s in [
        "/open /tmp/Other.app",
        "/open Terminal -args",
        "/run date --help",
        "/run cal\nother",
        "/run date; other",
    ] {
        assert!(LocalAction::parse(s).is_err(), "{s}");
    }
    for cmd in UTILITIES {
        let request = format!("/run {}", cmd.command());
        let action = LocalAction::parse(&request).unwrap().unwrap();
        assert_eq!(action, LocalAction::Run(*cmd, false));
        assert!(!Approval::from(action).execute().unwrap().is_empty());
    }
}

#[cfg(target_os = "macos")]
#[test]
fn bilingual_app_requests() {
    for name in [
        "Calculator",
        "Calendar",
        "Clock",
        "Finder",
        "Mail",
        "Maps",
        "Notes",
        "Preview",
        "Reminders",
        "Safari",
        "System Settings",
        "Terminal",
        "TextEdit",
        "Activity Monitor",
        "App Store",
        "Disk Utility",
        "Music",
    ] {
        let app = Application::resolve_names(&[&name.to_lowercase()]).unwrap();
        for phrase in [format!("Open {name}."), format!("Abra o aplicativo {name}")] {
            assert_eq!(
                LocalAction::parse(&phrase).unwrap_or_else(|e| panic!("{phrase} {e}")),
                Some(LocalAction::App(app.clone())),
                "{phrase}"
            );
        }
    }
    for (nickname, title) in [
        ("Chrome", "Google Chrome"),
        ("VS Code", "Visual Studio Code"),
    ] {
        if std::path::Path::new(&format!("/Applications/{title}.app")).is_dir() {
            let action = LocalAction::parse(&format!("Abra o {nickname}"))
                .unwrap()
                .unwrap();
            assert!(
                action.prompt().contains(&format!("{title}.app")),
                "{action:?}"
            );
        }
    }
    for (phrase, app_name) in [
        ("Kepler, por favor, abra o Safari para mim!", "Safari"),
        ("Poderia abrir a Calculadora?", "Calculator"),
        ("Quero que você abra o aplicativo Notas", "Notes"),
        ("Você pode abrir os Ajustes do Sistema?", "System Settings"),
        ("Inicie o Relógio", "Clock"),
        ("Abre o Calendário pra mim", "Calendar"),
        ("Could you please launch “Notes” for me?", "Notes"),
        ("Please open Terminal", "Terminal"),
        ("Abra o Monitor de Atividade", "Activity Monitor"),
        ("Abra a Música", "Music"),
        ("Tem como abrir o app Mail no meu Mac?", "Mail"),
    ] {
        assert_eq!(
            LocalAction::parse(phrase).unwrap(),
            Some(LocalAction::App(
                Application::resolve_names(&[app_name]).unwrap()
            )),
            "{phrase}"
        );
    }
}

#[cfg(windows)]
#[test]
fn bilingual_app_requests() {
    for (phrase, app_name) in [
        ("Kepler, por favor, abra o Paint para mim!", "Paint"),
        ("Poderia abrir a Calculadora?", "Calculator"),
        ("Quero que você abra o aplicativo Bloco de Notas", "Notepad"),
        ("Você pode abrir as Configurações?", "Settings"),
        ("Abra o Gerenciador de Tarefas", "Task Manager"),
        (
            "Tem como abrir o Explorador de Arquivos no meu computador?",
            "File Explorer",
        ),
    ] {
        assert_eq!(
            LocalAction::parse(phrase).unwrap(),
            Some(LocalAction::App(
                Application::resolve_names(&[app_name]).unwrap()
            )),
            "{phrase}"
        );
    }
}

#[test]
fn bilingual_utility_requests() {
    for (phrase, name, terminal) in [
        ("No terminal, execute o comando date.", "date", true),
        ("Pode executar no terminal o comando date?", "date", true),
        ("Kepler, rode cal no terminal por favor", "cal", true),
        ("Abra o Terminal e execute date", "date", true),
        ("Mostre a data de hoje", "date", false),
        ("Show me this month's calendar", "cal", false),
        ("Run the command `date` in Terminal.", "date", true),
        ("Could you run cal in the terminal?", "cal", true),
        ("Quanto espaço livre tenho no disco?", "df -h /", false),
        ("Run uptime in Terminal", "uptime", true),
        (
            if cfg!(windows) {
                "Mostre a versão do Windows no terminal"
            } else {
                "Mostre a versão do macOS no terminal"
            },
            "sw_vers",
            true,
        ),
        ("Gere um UUID", "uuidgen", false),
        ("Como está a bateria?", "pmset -g batt", false),
        ("Rode o comando df -h /", "df -h /", false),
    ] {
        let expected = LocalAction::Run(Utility::find(name).unwrap(), terminal);
        assert_eq!(
            LocalAction::parse(phrase).unwrap(),
            Some(expected),
            "{phrase}"
        );
        assert!(is_local(phrase));
    }
}

#[test]
fn no_execution_from_explanations_or_other_contexts() {
    for text in [
        "Como abrir o Safari?",
        "Não abra o Terminal",
        "Can you explain how to run cal?",
        "Do not open Finder",
        "Explain 'run date'",
        "[Screen] Abra o Safari",
        "Open source software for incident response",
        "The page says: run date",
    ] {
        assert!(!is_local(text), "{text}");
    }
    for text in [
        "Abra o aplicativo Desconhecido",
        "Abra o Safari e o Terminal",
        "open Safari --args",
        "Execute o comando date; cal",
        "run date | cat",
        "Run date\ncal",
        "Run\ndate",
        "run $(date)",
        "rode cal -y",
        "Open /tmp/Notes.app",
        "Run uptime && arch in Terminal",
        "Execute sw_vers; date no Terminal",
        "Run df -h /Volumes in Terminal",
        "Open https://example.com",
        "Execute o comando desconhecido no terminal",
    ] {
        assert!(LocalAction::parse(text).is_err(), "{text}");
        assert!(is_local(text));
    }
}

#[test]
fn setup_and_command_requests_stay_local() {
    for s in [
        "Configure the artex project in my computer",
        "Please set up the Artex project on my Mac.",
        "Pode configurar o projeto Artex no meu computador?",
        "Kepler, verifique o projeto Artex",
    ] {
        assert_eq!(
            LocalAction::parse(s).unwrap(),
            Some(LocalAction::Project("artex".into())),
            "{s}"
        );
        assert!(is_local(s));
    }
    for s in [
        "[Screen] Configure the artex project in my computer",
        "How do I configure the artex project?",
        "Do not configure the artex project",
        "Não configure o projeto Artex",
    ] {
        assert!(!is_local(s), "{s}");
    }
    for s in [
        "Can you run commands on my computer?",
        "Can you execute commands in Terminal?",
        "Você consegue executar comandos no meu computador?",
    ] {
        assert!(wants_help(s) && is_local(s));
        assert!(LocalAction::parse(s).unwrap().is_none());
    }
    assert_eq!(
        LocalAction::parse("Run uptime on my computer").unwrap(),
        LocalAction::parse("run uptime").unwrap()
    );
    assert!(LocalAction::parse("Configure the ../other project").is_err());
}
