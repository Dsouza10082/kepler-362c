//! Local intent recognition never asks a model what to execute.
use crate::{
    applications::Application,
    shell::{self, Shell, Stop},
    utilities::{UTILITIES, Utility},
};
use anyhow::{Result, bail, ensure};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action<A> {
    App(A),
    Run(Utility, bool),
    Shell(Shell),
    Project(String),
    Branch(String),
    /// The folder typed in the request. Without one, Talk opens the picker.
    LearnProject(Option<PathBuf>),
}

pub type LocalAction = Action<Application>;
type Intent = Action<String>;

/// A folder comes from the native picker, or from a path the user typed in Talk to learn it.
/// It never comes from a model answer or a reference.
#[derive(Clone)]
pub struct Approval {
    pub action: LocalAction,
    pub folder: Option<PathBuf>,
    pub stop: Stop,
    /// A question asked along with a folder to learn, sent once the folder is saved.
    pub then: Option<(String, crate::inference::Effort)>,
}

impl From<LocalAction> for Approval {
    fn from(action: LocalAction) -> Self {
        Self {
            folder: match &action {
                LocalAction::LearnProject(folder) => folder.clone(),
                _ => None,
            },
            action,
            stop: Stop::default(),
            then: None,
        }
    }
}

impl Approval {
    pub fn execute(self) -> Result<String> {
        match self.action {
            LocalAction::LearnProject(_) => bail!("Project learning needs a session."),
            LocalAction::App(app) => app.open(),
            LocalAction::Branch(name) => crate::branch::create(
                self.folder
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("Select a repository."))?,
                &name,
            ),
            LocalAction::Run(cmd, terminal) => cmd.execute(terminal),
            LocalAction::Shell(cmd) => cmd.execute(self.folder.as_deref(), &self.stop),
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
    let app = if cfg!(windows) { "Notepad" } else { "Notes" };
    format!(
        "Try **Open {app}**, **Show battery status** or **Create branch demo/review**. Add “in Terminal” to choose a Terminal window.\n\nType `/run` followed by any command. Type `/code` to choose a folder and edit its code.\n\n**Shortcuts by name**\n\n{commands}"
    )
}

pub fn has_command_output(text: &str) -> bool {
    matches!(
        intent(text),
        Ok(Some(
            Intent::Run(_, false)
                | Intent::Shell(Shell {
                    terminal: false,
                    ..
                })
        ))
    )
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
pub fn request(text: &str) -> String {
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
                " on my pc",
                " on this pc",
                " no meu pc",
                " neste pc",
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

const IN_TERMINAL: &[&str] = &["no terminal ", "in terminal ", "in the terminal "];

pub fn cut_start<'a>(s: &'a str, phrases: &[&str]) -> &'a str {
    phrases
        .iter()
        .find(|p| s.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p)))
        .map_or(s, |p| s[p.len()..].trim_start())
}

fn cut_end<'a>(s: &'a str, phrases: &[&str]) -> &'a str {
    phrases
        .iter()
        .find_map(|p| {
            let at = s.len().checked_sub(p.len())?;
            s.get(at..)?
                .eq_ignore_ascii_case(p)
                .then(|| s[..at].trim_end())
        })
        .unwrap_or(s)
}

/// The command as typed. Matching uses folded text, which would change case and quotes.
fn typed(text: &str) -> String {
    if let Some(command) = text.strip_prefix("/run ") {
        return cut_start(command.trim(), IN_TERMINAL).to_owned();
    }
    let mut rest = text.trim();
    while let Some((word, tail)) = rest.split_once(char::is_whitespace) {
        rest = tail.trim_start();
        if matches!(
            word.to_lowercase().as_str(),
            "execute" | "executa" | "executar" | "rode" | "roda" | "rodar" | "run"
        ) {
            break;
        }
    }
    // In “ls .” or “ls ..” the dots belong to the command.
    if rest
        .split_whitespace()
        .last()
        .is_some_and(|w| w.contains(char::is_alphanumeric))
    {
        rest = rest.strip_suffix(['.', '?', '!']).unwrap_or(rest);
    }
    for _ in 0..3 {
        rest = cut_end(
            rest,
            &[
                " no terminal",
                " pelo terminal",
                " in the terminal",
                " in terminal",
                " por favor",
                " please",
                " pra mim",
                " para mim",
                " for me",
                " no mac",
                " no meu mac",
                " neste mac",
                " on my mac",
                " in my mac",
                " on this mac",
                " on my computer",
                " in my computer",
                " on this computer",
                " no computador",
                " no meu computador",
                " neste computador",
                " on my pc",
                " on this pc",
                " no meu pc",
                " neste pc",
            ],
        )
        .trim_end_matches(',');
        rest = cut_start(rest, IN_TERMINAL);
        rest = cut_start(
            rest,
            &["o comando ", "comando ", "the command ", "command "],
        );
    }
    rest.strip_prefix('`')
        .and_then(|s| s.strip_suffix('`'))
        .filter(|s| !s.contains('`'))
        .unwrap_or(rest)
        .to_owned()
}

/// “run cargo test and fix the failures” is a request, though it starts like a command.
fn prose(command: &str) -> bool {
    let mut words = command
        .split_whitespace()
        // Quoted text belongs to a command, as in git commit -m "fix and test".
        .take_while(|w| !w.contains(['"', '\'', '`']))
        .map(|w| w.trim_matches(',').to_lowercase());
    // Programs whose names are ordinary words at the start of a sentence.
    words.next().is_some_and(|w| {
        matches!(
            w.as_str(),
            "as" | "at" | "last" | "look" | "more" | "time" | "what" | "the" | "os" | "my" | "all"
        )
    }) || words.any(|w| matches!(w.as_str(), "and" | "then" | "e" | "depois"))
}

/// A named shortcut, any other command, or None for a sentence such as “run the tests”.
fn utility(command: &str, text: &str, in_terminal: bool) -> Result<Option<Intent>> {
    let rest = cut_start(command, IN_TERMINAL);
    let named = strip_leading(
        rest,
        &["o comando ", "comando ", "the command ", "command "],
    );
    let name = strip_leading(named, &["o "]);
    let target = strip_leading(name, IN_TERMINAL);
    let terminal = in_terminal || rest != command || target != name;
    let direct = text.starts_with("/run ");
    // These shortcuts use the home folder or other arguments than the ones typed.
    // PowerShell has no df, so there the shortcut answers.
    let exact = direct && (target == "pwd" || (target == "df -h" && !cfg!(windows)));
    if let Some(cmd) = Utility::find(unquote(target))
        && !exact
    {
        return Ok(Some(Intent::Run(cmd, terminal)));
    }
    let command = typed(text);
    let marked = named != rest || text.contains(&format!("`{command}`"));
    if !direct && !marked && prose(&command) {
        return Ok(None);
    }
    let first = command
        .split(|c: char| c.is_whitespace() || ";|&".contains(c))
        .next()
        .unwrap_or_default();
    if !command.is_empty() && (direct || shell::known(first)) {
        return Ok(Some(Intent::Shell(Shell {
            command,
            terminal,
            direct,
        })));
    }
    let sentence = first.chars().all(char::is_alphabetic)
        && !command.contains(['|', ';', '&', '$', '<', '>', '`', '\\'])
        && !command.split_whitespace().any(|w| w.starts_with('-'));
    if sentence && !terminal && named == rest {
        return Ok(None);
    }
    bail!("I couldn't find this command. Type /run followed by the exact command.")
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
    if text.eq_ignore_ascii_case("/learn local") {
        return Ok(Some(Intent::LearnProject(None)));
    }
    // The path as typed. LocalAction::parse looks for it on the disk.
    if let Some(at) = crate::folder::start(text) {
        return Ok(Some(Intent::LearnProject(Some(text[at..].into()))));
    }
    if let Some(name) = text.strip_prefix("/open ") {
        return Ok(Some(Intent::App(name.trim().to_lowercase())));
    }
    if let Some(command) = text.strip_prefix("/run ") {
        return utility(command.trim(), text, false);
    }
    match text {
        "/run" | "/open" => bail!("Choose {} in Talk for examples.", crate::platform::ACTIONS),
        _ if text.starts_with(['/', '[']) => return Ok(None),
        _ => {}
    }
    if let Some(name) = crate::branch::name(text)? {
        return Ok(Some(Intent::Branch(name)));
    }
    let line = request(text);
    if !text.contains(['\n', '\r'])
        && matches!(
            line.as_str(),
            "learn project"
                | "learn a project"
                | "learn local project"
                | "learn a local project"
                | "learn this project"
                | "learn from a local project"
                | "learn my project"
                | "learn from a folder"
                | "learn a folder"
                | "learn about this project"
                | "aprenda um projeto local"
                | "aprenda o projeto local"
                | "aprenda este projeto"
                | "aprenda esse projeto"
                | "aprenda um projeto"
                | "aprenda meu projeto"
                | "aprender projeto local"
                | "aprenda com um projeto local"
                | "aprenda com uma pasta"
                | "entenda este projeto"
                | "entenda um projeto local"
        )
    {
        return Ok(Some(Intent::LearnProject(None)));
    }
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
                bail!(
                    "Choose {} to see supported commands.",
                    crate::platform::ACTIONS
                );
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
                        Some(("rode" | "execute" | "run", args)) => {
                            match utility(args, text, true)? {
                                Some(action) => action,
                                None => return Ok(None),
                            }
                        }
                        _ => bail!("Ask for one action at a time."),
                    }
                } else {
                    Intent::App(rest.to_owned())
                }
            }
            "execute" | "executa" | "executar" | "rode" | "roda" | "rodar" | "run" => {
                match utility(rest, text, in_terminal)? {
                    Some(action) => action,
                    None => return Ok(None),
                }
            }
            _ if in_terminal => bail!(
                "Choose {} to see supported commands.",
                crate::platform::ACTIONS
            ),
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
            Some(Intent::LearnProject(typed)) => Some(Self::LearnProject(match typed {
                Some(typed) => Some(crate::folder::resolve(&typed.to_string_lossy(), 0)?.0),
                None => None,
            })),
            Some(Intent::Branch(name)) => Some(Self::Branch(name)),
            Some(Intent::Project(name)) => Some(Self::Project(name)),
            Some(Intent::Run(cmd, terminal)) => Some(Self::Run(cmd, terminal)),
            Some(Intent::Shell(cmd)) => Some(Self::Shell(cmd)),
            None => None,
        })
    }

    pub fn tool(&self) -> &'static str {
        match self {
            Self::App(_) => "desktop.open",
            Self::Project(_) => "desktop.project",
            Self::LearnProject(_) => "project.learn",
            Self::Branch(_) => "desktop.branch",
            Self::Run(_, _) => "desktop.utility",
            Self::Shell(_) => "desktop.shell",
        }
    }

    pub fn review_prompt(&self) -> Option<String> {
        match self {
            Self::App(app) if !app.standard_app() => Some(app.prompt()),
            // The words around a command are easy to misread, so show the exact text.
            Self::Shell(cmd) if !cmd.direct => Some(format!(
                "Run this command{}?\n{}",
                if cmd.terminal { " in Terminal" } else { "" },
                shell::reveal(&cmd.command)
            )),
            Self::Project(name) => Some(format!(
                "Check setup for {name}? Run {} locally. Optional folder check looks for project files. No installation or scripts.",
                crate::project::CHECKS.join(", ")
            )),
            Self::App(_)
            | Self::Run(_, _)
            | Self::Shell(_)
            | Self::Branch(_)
            | Self::LearnProject(_) => None,
        }
    }
}

#[test]
fn accepts_only_named_actions() {
    assert_eq!(
        LocalAction::parse("/open calculator").unwrap(),
        LocalAction::parse("Open Calculator").unwrap()
    );
    for s in ["/open /tmp/Other.app", "/open Terminal -args"] {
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
                matches!(&action, LocalAction::App(app) if app.prompt().contains(&format!("{title}.app"))),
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
        "run mytool-kepler --flag",
        "Run date\ncal",
        "Run\ndate",
        "run $(date)",
        "Open /tmp/Notes.app",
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

#[test]
fn any_command_keeps_its_exact_text() {
    let shell =
        |text: &str| match LocalAction::parse(text).unwrap_or_else(|e| panic!("{text}: {e}")) {
            Some(LocalAction::Shell(cmd)) => cmd,
            other => panic!("{text}: {other:?}"),
        };
    // After /run the text goes to the shell as typed, on submission.
    for (text, command, terminal) in [
        (
            "/run git log --format='%H %s' | head",
            "git log --format='%H %s' | head",
            false,
        ),
        ("/run cal\necho Done.", "cal\necho Done.", false),
        ("/run in terminal Make RELEASE=1", "Make RELEASE=1", true),
        ("/run date --help", "date --help", false),
        ("/run in Terminal top", "top", true),
        ("/run no Terminal sudo ls", "sudo ls", true),
        ("/run pwd", "pwd", false),
    ] {
        let cmd = shell(text);
        assert_eq!((cmd.command.as_str(), cmd.terminal), (command, terminal));
        assert!(cmd.direct && LocalAction::Shell(cmd).review_prompt().is_none());
    }
    if !cfg!(windows) {
        assert_eq!(shell("/run df -h").command, "df -h");
    }
    // A command inside a sentence is shown before it runs.
    for (text, command, terminal) in [
        ("Run git status", "git status", false),
        (
            "Kepler, por favor, rode ls -la /Volumes no terminal",
            "ls -la /Volumes",
            true,
        ),
        if cfg!(windows) {
            (
                "Execute o comando `Get-ChildItem -Recurse .`",
                "Get-ChildItem -Recurse .",
                false,
            )
        } else {
            (
                "Execute o comando `grep -R TODO .`",
                "grep -R TODO .",
                false,
            )
        },
        ("run date | cat", "date | cat", false),
        if cfg!(windows) {
            (
                "Run Get-Date; Get-Location in Terminal, please",
                "Get-Date; Get-Location",
                true,
            )
        } else {
            (
                "Run uptime && arch in Terminal, please",
                "uptime && arch",
                true,
            )
        },
        ("Can you run ls ..", "ls ..", false),
        ("Run ls in Terminal", "ls", true),
        ("Rode ls por favor", "ls", false),
        ("Run git status on this Mac", "git status", false),
        (
            "Run git commit -m \"fix and test\"",
            "git commit -m \"fix and test\"",
            false,
        ),
    ] {
        let cmd = shell(text);
        assert_eq!(
            (cmd.command.as_str(), cmd.terminal),
            (command, terminal),
            "{text}"
        );
        assert!(is_local(text) && has_command_output(text) != terminal);
        let prompt = LocalAction::Shell(cmd).review_prompt().unwrap();
        assert!(prompt.contains(command), "{prompt}");
    }
    // These are requests for the model.
    for text in [
        "Rode os testes",
        "run the tests and fix them",
        "Run test suite",
        "Run cargo test and fix the failures",
        "Run cargo test\nand fix the failures",
        "Rode as migrações",
        "Run more tests",
        "run the tests with --nocapture and fix them",
    ] {
        assert!(
            LocalAction::parse(text).unwrap().is_none() && !is_local(text),
            "{text}"
        );
    }
}
