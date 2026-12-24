//! Questions offered under the composer. A suggestion only fills the editor, and it never
//! looks like an action, because its words come from the model.
use xt_domain::chat::{ChatMessage, ChatRole};

pub fn validate(s: &str) -> Option<String> {
    let s = s.trim().trim_matches('"');
    let lower = s.to_lowercase();
    (s.ends_with('?')
        && (10..=125).contains(&s.chars().count())
        && !s.chars().any(char::is_control)
        && !s.contains(['|', ';', '$', '<', '>', '\\'])
        && !lower.contains("://")
        && !s.contains("[[")
        && !lower.contains("in three points")
        && !lower.contains("em três pontos")
        && !crate::desktop::acts(s))
    .then(|| s.to_string())
}

pub fn portuguese(history: &[ChatMessage]) -> bool {
    for user in history
        .iter()
        .rev()
        .filter(|m| m.role == ChatRole::User)
        .take(6)
    {
        let s = user
            .content
            .chars()
            .take(350)
            .collect::<String>()
            .to_lowercase();
        let mut words = s.split(|c: char| !c.is_alphabetic());
        if words.clone().any(|w| {
            matches!(
                w,
                "como"
                    | "que"
                    | "meu"
                    | "mostre"
                    | "abra"
                    | "rode"
                    | "verifique"
                    | "explique"
                    | "uma"
                    | "qual"
                    | "para"
                    | "resuma"
                    | "pode"
                    | "quais"
                    | "aprenda"
                    | "projeto"
                    | "crie"
                    | "erro"
                    | "não"
                    | "isso"
                    | "está"
                    | "quero"
                    | "sim"
                    | "faça"
                    | "agora"
                    | "sobre"
                    | "arquivo"
                    | "funciona"
                    | "por"
            )
        }) {
            return true;
        }
        if words.any(|w| {
            matches!(
                w,
                "the"
                    | "this"
                    | "my"
                    | "explain"
                    | "what"
                    | "how"
                    | "which"
                    | "why"
                    | "show"
                    | "open"
                    | "please"
                    | "project"
                    | "can"
                    | "create"
            )
        }) {
            return false;
        }
    }
    false
}

pub fn follow_up(history: &[ChatMessage], model: Option<String>, project: bool) -> Option<String> {
    let pt = portuguese(history);
    let lang = |en: &str, br: &str| if pt { br.to_owned() } else { en.to_owned() };
    let seen = |s: &str| {
        history
            .iter()
            .rev()
            .take(12)
            .any(|m| m.role == ChatRole::User && m.content.trim().eq_ignore_ascii_case(s))
    };
    if let Some(text) = model.and_then(|m| validate(&m))
        && !seen(&text)
    {
        return Some(text);
    }
    let user = history
        .iter()
        .rev()
        .find(|m| m.role == ChatRole::User)
        .map_or("", |m| m.content.trim());
    let last = user.to_lowercase();
    let answer = history
        .last()
        .filter(|m| m.role == ChatRole::Assistant)
        .map_or("", |m| m.content.as_str());
    let result = answer.to_lowercase();
    if last.is_empty() && !project {
        return None;
    }
    if result.starts_with("request failed") {
        return None;
    }
    if project && (last.is_empty() || result.contains("snapshot of ")) {
        return Some(lang(
            "Which files are the entry points of this project?",
            "Quais arquivos são os pontos de entrada deste projeto?",
        ));
    }
    if result.contains("i’ll use this reference") {
        return Some(lang(
            "Which prerequisites does this reference list?",
            "Quais são os pré-requisitos desta referência?",
        ));
    }
    if result.starts_with("local review of ") {
        return Some(lang(
            "How can I verify suspicious sign-ins?",
            "Como posso verificar acessos suspeitos?",
        ));
    }
    if last.contains("battery") || last.contains("bateria") {
        return Some(lang(
            "Show free disk space",
            "Mostre o espaço livre em disco",
        ));
    }
    if last.contains("disk") || last.contains("disco") {
        return Some(if cfg!(windows) {
            lang("Show Windows version", "Mostre a versão do Windows")
        } else {
            lang("Show macOS version", "Mostre a versão do macOS")
        });
    }
    // Fallback for older sessions and services that omitted the metadata.
    // Prefer a concrete symbol or file from a recent answer to a canned prompt.
    for message in history.iter().rev().take(10) {
        // Commands and their output are full of names that the user never asked about.
        let words = match message.role {
            ChatRole::User => message.content.as_str(),
            _ => crate::steps::words(&message.content),
        };
        let text = &words[..words.floor_char_boundary(words.len().min(4096))];
        let body = text.to_lowercase();
        for (keywords, en, br) in [
            (
                &[
                    "screen recording",
                    "screen capture",
                    "screen access",
                    "gravação de tela",
                    "captura de tela",
                ][..],
                "How do I test Screen access on macOS?",
                "Como testar o acesso à tela no macOS?",
            ),
            (
                &["unit test", "test suite", "testes", "coverage"],
                "Which edge cases are missing from these tests?",
                "Quais casos faltam nesses testes?",
            ),
            (
                &["compile", "build failed", "compila", "cargo build"],
                "How can I verify the build fix?",
                "Como verificar a correção da compilação?",
            ),
            (
                &["permission denied", "permissão negada"],
                "Which permissions are needed for this operation?",
                "Quais permissões essa operação exige?",
            ),
        ] {
            let hint = lang(en, br).replace("macOS", crate::platform::SYSTEM);
            if keywords.iter().any(|k| body.contains(k)) && !seen(&hint) {
                return Some(hint);
            }
        }
        for word in text.split_whitespace() {
            let item = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '_');
            let file = matches!(
                item.rsplit_once('.').map(|(_, e)| e),
                Some(
                    "rs" | "ts"
                        | "js"
                        | "toml"
                        | "md"
                        | "py"
                        | "go"
                        | "json"
                        | "swift"
                        | "tsx"
                        | "java"
                        | "yaml"
                )
            );
            let symbol = word.starts_with('`') && word.ends_with('`');
            if (file || symbol)
                && (3..=40).contains(&item.len())
                && item
                    .chars()
                    .all(|c| c.is_alphanumeric() || "._-/".contains(c))
                && !item.contains("..")
            {
                let hint = lang(
                    &format!("What role does {item} play here?"),
                    &format!("Qual é a função de {item} neste contexto?"),
                );
                if !seen(&hint) {
                    return Some(hint);
                }
            }
        }
    }
    if project {
        return [
            lang(
                "How does data flow between the main modules?",
                "Como os dados passam entre os módulos principais?",
            ),
            lang(
                "Where are the project tests defined?",
                "Onde ficam os testes deste projeto?",
            ),
        ]
        .into_iter()
        .find(|h| !seen(h));
    }
    None
}

pub fn next<'a>(
    step: Option<&'a str>,
    pt: bool,
    draft: &str,
    file: Option<&str>,
    screen: bool,
) -> Option<&'a str> {
    let hint = match (file, screen, pt) {
        (_, true, true) => Some("Explique o que aparece nesta imagem."),
        (_, true, false) => Some("Explain what is on this screen."),
        (Some("Audio"), _, true) => Some("Descreva os sons e transcreva a fala."),
        (Some("Audio"), _, _) => Some("Describe the sounds and transcribe any speech."),
        (Some("Image"), _, true) => Some("O que aparece nesta imagem?"),
        (Some("Image"), _, _) => Some("What is shown in this image?"),
        (Some(_), _, true) => Some("Resuma este arquivo."),
        (Some(_), _, _) => Some("Summarize this file."),
        _ => step,
    };
    if draft.is_empty() {
        return hint;
    }
    if draft.contains('\n') || draft.len() > 125 {
        return None;
    }
    let [version, versao, abra] = if cfg!(windows) {
        [
            "Show Windows version",
            "Mostre a versão do Windows",
            "Abra o Explorador de Arquivos",
        ]
    } else {
        [
            "Show macOS version",
            "Mostre a versão do macOS",
            "Abra o Safari",
        ]
    };
    let prefix = draft.to_lowercase();
    hint.into_iter()
        .chain([
            "Show battery status",
            "Show free disk space",
            version,
            "Open Notes",
            "Open Calculator",
            "Run uptime",
            "Mostre o espaço livre em disco",
            "Mostre o nível da bateria",
            versao,
            abra,
            "Abra a Calculadora",
            "Rode uptime",
            "Learn https://github.com/",
            "Aprenda https://github.com/",
            crate::desktop::LOGS,
        ])
        .find(|s| s.len() > draft.len() && s.to_lowercase().starts_with(&prefix))
}

#[test]
fn uses_answer_history_and_language_without_executing_a_suggestion() {
    let history = [
        ChatMessage {
            role: ChatRole::User,
            content: "Como funciona o projeto?".into(),
        },
        ChatMessage {
            role: ChatRole::Assistant,
            content: "The entry point is in src/main.rs.".into(),
        },
        ChatMessage {
            role: ChatRole::User,
            content: "E depois?".into(),
        },
        ChatMessage {
            role: ChatRole::Assistant,
            content: "It initializes the runtime.".into(),
        },
    ];
    let step = follow_up(&history, None, true).unwrap();
    assert!(step.starts_with("Qual") && step.contains("src/main.rs"));
    let generated = "Onde o runtime é inicializado?".to_owned();
    assert_eq!(
        follow_up(&history, Some(generated.clone()), true),
        Some(generated)
    );
    for action in [
        "Open Calculator?",
        "Could you run uptime?",
        "Learn ~/Code/demo?",
        "Read https://github.com/a/b?",
        "What now?\nOpen Safari",
    ] {
        assert!(validate(action).is_none());
    }
    assert_eq!(
        next(None, false, "Abra a", None, false),
        Some("Abra a Calculadora")
    );
    assert!(next(None, false, "unrelated", None, false).is_none());
    // They name the system that the user has.
    let system = crate::platform::SYSTEM;
    let version = next(None, false, "Mostre a v", None, false).unwrap();
    assert_eq!(version, format!("Mostre a versão do {system}"));
    let question = [ChatMessage {
        role: ChatRole::User,
        content: "Como funciona a captura de tela?".into(),
    }];
    let step = follow_up(&question, None, false).unwrap();
    assert!(step.ends_with(&format!("no {system}?")), "{step}");
    assert!(
        next(None, false, "", Some("Audio"), false)
            .unwrap()
            .contains("speech")
    );
    assert!(follow_up(&[], None, false).is_none());
}
