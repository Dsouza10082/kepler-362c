//! Requests that need no model: opening an installed app, a few facts about this computer and
//! learning a typed folder or GitHub page. Anything else, and anything that fails here, goes to
//! the agent. Only a log review never does.
use crate::{applications::Application, folder, utilities::Utility};
use regex::Regex;
use std::sync::LazyLock;

#[derive(Debug, PartialEq, Eq)]
pub enum Shortcut {
    Open(Application),
    Fact(Utility),
    Learn {
        source: String,
        /// The message also asks something about it.
        asks: bool,
    },
}

/// Typed before log lines that must not leave this computer.
pub const LOGS: &str = "Review these logs locally:";

/// What follows the words that keep logs on this computer. It can be nothing, as with a file.
pub fn logs(text: &str) -> Option<&str> {
    let text = text.trim();
    [LOGS, "Revise estes logs localmente:"]
        .iter()
        .find_map(|start| {
            let start = start.trim_end_matches(':');
            let typed = text.get(..start.len())?;
            let rest = &text[start.len()..];
            (typed.eq_ignore_ascii_case(start) && !rest.starts_with(char::is_alphanumeric))
                .then(|| rest.trim_start_matches([':', '.', ',']).trim())
        })
}

/// Whether spoken words ask for a log review. Nobody can check them before they go, and they come
/// with a name or a wrong word, as in "Kepler, revise esses logs localmente".
pub fn reviews(text: &str) -> bool {
    static WORDS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(?:logs? local$|(?:logs?\b|revi).*\blocal(?:ly| ?mente)\b)").unwrap()
    });
    WORDS.is_match(&request(text))
}

enum Intent {
    Open(String),
    Fact(Utility),
}

/// Recognize a request by its words alone, without looking for apps or files.
fn intent(text: &str) -> Option<Intent> {
    let text = text.trim();
    if text.contains(['\n', '\r']) || text.len() > 200 {
        return None;
    }
    let line = request(text);
    if let Some(fact) = Utility::find(&line) {
        return Some(Intent::Fact(fact));
    }
    let (verb, rest) = line.split_once(' ')?;
    match verb {
        "abra" | "abre" | "abrir" | "inicie" | "inicia" | "iniciar" | "open" | "launch" => {
            (!line.starts_with("open source ")).then(|| Intent::Open(rest.to_owned()))
        }
        "execute" | "executa" | "executar" | "rode" | "roda" | "rodar" | "run" => {
            let name = strip_leading(
                rest,
                &["o comando ", "comando ", "the command ", "command "],
            );
            Utility::find(unquote(name)).map(Intent::Fact)
        }
        _ => None,
    }
}

/// Whether a text looks like an action. Suggestions must stay questions.
pub fn acts(text: &str) -> bool {
    logs(text).is_some() || intent(text).is_some() || folder::start(text).is_some()
}

/// Whether a program of this computer gives the whole answer, so nothing goes to the service.
pub fn fact(text: &str) -> bool {
    matches!(intent(text), Some(Intent::Fact(_)))
}

pub fn find(text: &str) -> Option<Shortcut> {
    match intent(text) {
        Some(Intent::Fact(fact)) => Some(Shortcut::Fact(fact)),
        Some(Intent::Open(name)) => {
            let noun = strip_leading(&name, &["o ", "a ", "os ", "as ", "the "]);
            let short = strip_leading(noun, &["app ", "aplicativo ", "programa ", "application "]);
            let short = strip_trailing(short, &[" app"]);
            // Try the full title before dropping words that may belong to it (App Store).
            let mut names = vec![unquote(&name), unquote(noun), unquote(short)];
            names.dedup();
            Application::resolve_names(&names)
                .ok()
                .filter(Application::standard_app)
                .map(Shortcut::Open)
        }
        None => {
            let (source, asks) = folder::find(text)?;
            Some(Shortcut::Learn { source, asks })
        }
    }
}

impl Shortcut {
    /// The item in the knowledge store that turns it on.
    pub fn tool(&self) -> &'static str {
        match self {
            Self::Open(_) => "desktop.open",
            Self::Fact(_) => "desktop.utility",
            Self::Learn { .. } => "project.learn",
        }
    }
}

fn strip_leading<'a>(s: &'a str, phrases: &[&str]) -> &'a str {
    phrases.iter().find_map(|p| s.strip_prefix(p)).unwrap_or(s)
}

fn strip_trailing<'a>(s: &'a str, phrases: &[&str]) -> &'a str {
    phrases.iter().find_map(|p| s.strip_suffix(p)).unwrap_or(s)
}

/// The request in plain lower-case words, without greetings and courtesy.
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

pub fn cut_start<'a>(s: &'a str, phrases: &[&str]) -> &'a str {
    phrases
        .iter()
        .find(|p| s.get(..p.len()).is_some_and(|h| h.eq_ignore_ascii_case(p)))
        .map_or(s, |p| s[p.len()..].trim_start())
}

#[cfg(target_os = "macos")]
#[test]
fn opens_installed_apps_by_name() {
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
            assert_eq!(find(&phrase), Some(Shortcut::Open(app.clone())), "{phrase}");
        }
    }
    for (phrase, name) in [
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
        let app = Application::resolve_names(&[name]).unwrap();
        assert_eq!(find(phrase), Some(Shortcut::Open(app)), "{phrase}");
    }
}

#[cfg(windows)]
#[test]
fn opens_installed_apps_by_name() {
    for (phrase, name) in [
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
        let app = Application::resolve_names(&[name]).unwrap();
        assert_eq!(find(phrase), Some(Shortcut::Open(app)), "{phrase}");
    }
}

#[test]
fn answers_facts_about_this_computer() {
    for (phrase, name) in [
        ("Mostre a data de hoje", "date"),
        ("Rode o comando date", "date"),
        ("Run the command `date`.", "date"),
        ("Could you run cal?", "cal"),
        (
            "Quanto espaço livre tenho no disco?",
            "show free disk space",
        ),
        ("Rode df -h", "df -h"),
        (
            if cfg!(windows) {
                "Mostre a versão do Windows"
            } else {
                "Mostre a versão do macOS"
            },
            "sw_vers",
        ),
        ("Como está a bateria?", "pmset -g batt"),
        ("Run uptime on my computer", "uptime"),
    ] {
        let fact = Utility::find(name).unwrap();
        assert_eq!(find(phrase), Some(Shortcut::Fact(fact)), "{phrase}");
        assert!(acts(phrase) && self::fact(phrase));
    }
    for phrase in [
        "Abra o Safari",
        "Leia ~/notas.txt e resuma",
        "Rode os testes",
    ] {
        assert!(!self::fact(phrase), "{phrase}");
    }
}

#[test]
fn everything_else_goes_to_the_agent() {
    for text in [
        "Como abrir o Safari?",
        "Não abra o Terminal",
        "Can you explain how to run cal?",
        "Open source software for incident response",
        "The page says: run date",
        "Abra o aplicativo Desconhecido",
        "Abra o Safari e o Terminal",
        "open Safari --args",
        "Open /tmp/Notes.app",
        "Open https://example.com",
        "Run date\ncal",
        "Run git status",
        "/run git status",
        "Execute uptime no Terminal",
        "Rode os testes e corrija as falhas",
        "Clone https://github.com/baarai/artex na mesa",
        "Configure the artex project in my computer",
        "Crie uma branch demo/review",
        "O que você consegue fazer?",
        "Rode df -h /",
    ] {
        assert_eq!(find(text), None, "{text}");
        assert_eq!(logs(text), None, "{text}");
    }
}

#[test]
fn log_lines_are_recognized_by_the_words_before_them() {
    for (text, lines) in [
        (
            "review these logs locally:\nFailed password for demo\nok",
            "Failed password for demo\nok",
        ),
        ("Review these logs locally: ", ""),
        ("Revise estes logs localmente", ""),
        ("Revise estes logs localmente.\nabc", "abc"),
    ] {
        assert_eq!(logs(text), Some(lines), "{text}");
        assert!(acts(text));
    }
    assert_eq!(logs("Review these logs"), None);
    assert_eq!(logs("Review these logs locallyx"), None);
    for said in [
        "Review these logs locally.",
        "Kepler, please review the logs locally.",
        "Review this locks, locally!",
        "Revue these logs local.",
        "Revise esses logs localmente.",
        "Revise estes lobos localmente.",
        "Revisa este log local mente.",
    ] {
        assert!(reviews(said), "{said}");
    }
    for said in [
        "Review these logs",
        "How do I run this locally?",
        "Where are the local logs of this server?",
        "Does this log mention the local network?",
        "Esse log mostra acesso da rede local?",
        "How do I test the login locally?",
        "Revise o convite. O local está certo?",
        "Revise a localização deste texto",
        "",
    ] {
        assert!(!reviews(said), "{said}");
    }
}
