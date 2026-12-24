//! Folders typed in Talk, as in “learn this ~/Code/demo”. Only the user's own message is
//! parsed here, never a model answer, an attachment or a reference.
use crate::desktop::{cut_start, request};
use anyhow::{Result, bail};
use std::{fs, io::ErrorKind, path::PathBuf};

const VERBS: &[&str] = &[
    "learn",
    "read",
    "study",
    "analyze",
    "analyse",
    "scan",
    "index",
    "import",
    "load",
    "explore",
    "inspect",
    "examine",
    "understand",
    "access",
    "look",
    "aprenda",
    "aprende",
    "aprender",
    "leia",
    "le",
    "ler",
    "estude",
    "estuda",
    "estudar",
    "analise",
    "analisa",
    "analisar",
    "entenda",
    "entende",
    "entender",
    "explora",
    "explorar",
    "indexe",
    "indexar",
    "importe",
    "importa",
    "importar",
    "carregue",
    "carrega",
    "carregar",
    "acesse",
    "acessa",
    "acessar",
    "veja",
    "ver",
    "olhe",
    "olha",
    "olhar",
    "examina",
    "examinar",
    "inspecione",
    "inspecionar",
    "conheca",
    "conhecer",
];

// Words that can surround the verb without changing the request. Anything else, such as
// “how”, “não” or “explain”, makes it an ordinary question.
const FILLERS: &[&str] = &[
    "this",
    "that",
    "the",
    "a",
    "my",
    "your",
    "own",
    "local",
    "whole",
    "entire",
    "all",
    "about",
    "from",
    "at",
    "in",
    "inside",
    "of",
    "to",
    "folder",
    "directory",
    "dir",
    "path",
    "project",
    "repo",
    "repository",
    "codebase",
    "code",
    "source",
    "file",
    "files",
    "contents",
    "it",
    "here",
    "o",
    "os",
    "as",
    "um",
    "uma",
    "este",
    "esse",
    "esta",
    "essa",
    "isto",
    "isso",
    "aqui",
    "meu",
    "minha",
    "seu",
    "sua",
    "teu",
    "tua",
    "proprio",
    "propria",
    "todo",
    "toda",
    "todos",
    "inteiro",
    "sobre",
    "de",
    "do",
    "da",
    "dos",
    "das",
    "em",
    "no",
    "na",
    "nos",
    "nas",
    "com",
    "pasta",
    "diretorio",
    "caminho",
    "projeto",
    "repositorio",
    "codigo",
    "fonte",
    "arquivo",
    "arquivos",
    "conteudo",
];

const QUOTES: &[(char, char)] = &[('"', '"'), ('\'', '\''), ('`', '`'), ('“', '”')];

fn is_path(rest: &str) -> bool {
    let word = rest.split_whitespace().next().unwrap_or_default();
    let word = word.trim_start_matches(|c| QUOTES.iter().any(|(open, _)| *open == c));
    let bytes = word.as_bytes();
    let windows = cfg!(windows)
        && (word.starts_with("~\\")
            || (bytes.len() > 2
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && matches!(bytes[2], b'\\' | b'/')));
    !word.eq_ignore_ascii_case("/learn")
        && (windows
            || word == "~"
            || word.starts_with("~/")
            || word.starts_with("file:///")
            || word
                .strip_prefix('/')
                .is_some_and(|s| s.starts_with(|c: char| c.is_alphanumeric() || "._-".contains(c))))
}

/// Where the path begins in a request to learn a folder. This never reads the disk, so it can
/// run on every keystroke and gives the same result when a chat is replayed.
pub fn start(text: &str) -> Option<usize> {
    let mut blank = true;
    let at = text.char_indices().find_map(|(i, c)| {
        let begins = std::mem::replace(&mut blank, c.is_whitespace()) && !c.is_whitespace();
        (begins && is_path(&text[i..])).then_some(i)
    })?;
    let head = &text[..at];
    if head.trim().contains(['\n', '\r']) || head.ends_with(['\n', '\r']) {
        return None;
    }
    let head = request(head);
    let mut verb = false;
    for word in head.split_whitespace() {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric());
        verb |= VERBS.contains(&word);
        if !word.is_empty() && !VERBS.contains(&word) && !FILLERS.contains(&word) {
            return None;
        }
    }
    verb.then_some(at)
}

fn expand(name: &str) -> PathBuf {
    if name.starts_with("file://")
        && let Some(path) = url::Url::parse(name)
            .ok()
            .and_then(|url| url.to_file_path().ok())
    {
        return path;
    }
    // A path copied from a macOS Terminal escapes its spaces.
    let name = if cfg!(windows) {
        name.to_owned()
    } else {
        name.replace('\\', "")
    };
    match (name.strip_prefix('~'), dirs::home_dir()) {
        (Some(rest), Some(home)) => {
            home.join(rest.trim_start_matches(['/', std::path::MAIN_SEPARATOR]))
        }
        _ => name.into(),
    }
}

fn existing(name: &str) -> Result<Option<PathBuf>> {
    let path = expand(name);
    match fs::metadata(&path) {
        Ok(meta) if meta.is_dir() => crate::coding::folder(&path).map(Some),
        Ok(_) => bail!(
            "{name} is a file. Type the path of its folder, or copy the file in {} and paste it here.",
            if cfg!(windows) {
                "File Explorer"
            } else {
                "Finder"
            }
        ),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => bail!("{name}: {BLOCKED}"),
        Err(_) => Ok(None),
    }
}

pub const BLOCKED: &str = if cfg!(windows) {
    "I can’t open this folder. Check that your account can read it, then try again."
} else {
    "I can’t open this folder. If macOS blocked it, allow Kepler-362c in System Settings › Privacy & Security › Files & Folders, then try again."
};

/// The folder at `start`, and where its path ends in the text.
pub fn resolve(text: &str, start: usize) -> Result<(PathBuf, usize)> {
    let line = text[start..].lines().next().unwrap_or_default();
    let missing = |name: &str| {
        let name: String = name.chars().take(200).collect();
        anyhow::anyhow!("I couldn’t find the folder {name}. Check the path and try again.")
    };
    for (open, close) in QUOTES {
        if let Some(inner) = line.strip_prefix(*open)
            && let Some(len) = inner.find(*close)
        {
            let path = existing(&inner[..len])?.ok_or_else(|| missing(&inner[..len]))?;
            return Ok((path, start + open.len_utf8() + len + close.len_utf8()));
        }
    }
    // Folder names can contain spaces, so the longest existing name wins.
    let spaces = line.char_indices().rev().filter(|(_, c)| c.is_whitespace());
    for end in std::iter::once(line.len()).chain(spaces.map(|(i, _)| i)) {
        let typed = line[..end].trim_end();
        let bare = typed.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']);
        for name in [typed, bare] {
            if let Some(path) = existing(name)? {
                return Ok((path, start + name.len()));
            }
        }
    }
    Err(missing(line.trim_end()))
}

/// Split “read ~/Code/demo and explain the parser” into the folder request and the question.
pub fn split(text: &str) -> (&str, Option<&str>) {
    let Some(Ok((_, end))) = start(text).map(|at| resolve(text, at)) else {
        return (text, None);
    };
    let (head, mut rest) = text.split_at(end);
    loop {
        let next = rest.trim_start_matches(|c: char| c.is_whitespace() || ",.;:!?)-–—".contains(c));
        let next = cut_start(
            next,
            &["e ", "and ", "then ", "depois ", "então ", "entao "],
        );
        if next.len() == rest.len() {
            break;
        }
        rest = next;
    }
    let polite = matches!(
        request(rest).as_str(),
        "" | "please"
            | "por favor"
            | "for me"
            | "pra mim"
            | "para mim"
            | "now"
            | "agora"
            | "thanks"
            | "obrigado"
            | "obrigada"
            | "on my mac"
            | "no meu mac"
            | "on my computer"
            | "no meu computador"
            | "on my pc"
            | "no meu pc"
    );
    (head, (!polite).then(|| rest.trim_end()))
}

#[test]
fn finds_a_typed_folder_in_plain_requests() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let base = crate::platform::canonical(tmp.path())?;
    for name in ["kepler-362c", "My Project"] {
        fs::create_dir(base.join(name))?;
    }
    let (kepler, spaced) = (base.join("kepler-362c"), base.join("My Project"));
    let (k, s) = (kepler.display(), spaced.display());
    let escaped = if cfg!(windows) {
        s.to_string()
    } else {
        spaced.display().to_string().replace(' ', "\\ ")
    };
    let url = url::Url::from_file_path(&spaced).unwrap();
    for (text, folder, question) in [
        (format!("learn this /learn {k}"), &kepler, None),
        (format!("/learn {k}"), &kepler, None),
        (format!("/learn {k}/"), &kepler, None),
        (format!("/learn {s}"), &spaced, None),
        (format!("/learn {escaped}"), &spaced, None),
        (format!("/learn {url}"), &spaced, None),
        (format!("Learn this project: {k}."), &kepler, None),
        (
            format!("Kepler, leia o diretório {k} por favor"),
            &kepler,
            None,
        ),
        (format!("Você consegue ler a pasta “{s}”?"), &spaced, None),
        (
            format!("aprenda o seu próprio projeto em `{k}`"),
            &kepler,
            None,
        ),
        (
            format!("Leia {s} e me explique a arquitetura"),
            &spaced,
            Some("me explique a arquitetura"),
        ),
        (
            format!("read {k}, then explain src/main.rs?"),
            &kepler,
            Some("explain src/main.rs?"),
        ),
        (
            format!("leia {k}\nOnde fica o parser?"),
            &kepler,
            Some("Onde fica o parser?"),
        ),
    ] {
        let at = start(&text).unwrap_or_else(|| panic!("{text}"));
        assert_eq!(&resolve(&text, at)?.0, folder, "{text}");
        let (head, rest) = split(&text);
        assert_eq!(rest, question, "{text}");
        assert_eq!(&resolve(head, start(head).unwrap())?.0, folder, "{head}");
    }
    Ok(())
}

#[test]
fn leaves_other_messages_alone_and_explains_a_wrong_path() -> Result<()> {
    for text in [
        "How do I read /etc/hosts?",
        "Não leia /Users/demo/project",
        "Explain what /usr/bin/env does",
        "The README says: learn /Users/demo/project",
        "read this log:\n/usr/lib/demo.dylib crashed",
        "/run ls /tmp",
        "/review learn /tmp",
        "/learn local",
        "/learn https://github.com/rust-lang/rust",
        "learn and/or read",
        "/Users/demo/project",
    ] {
        assert!(start(text).is_none(), "{text}");
    }
    let tmp = tempfile::tempdir()?;
    let file = tmp.path().join("notes.md");
    fs::write(&file, "demo")?;
    for (path, message) in [
        (file.display().to_string(), "is a file"),
        (
            tmp.path().join("missing").display().to_string(),
            "find the folder",
        ),
        ("~/".into(), "not your home folder"),
    ] {
        let text = format!("learn {path}");
        let error = resolve(&text, start(&text).unwrap()).unwrap_err();
        assert!(error.to_string().contains(message), "{error}");
    }
    Ok(())
}

#[test]
fn learns_its_own_project_from_the_path() -> Result<()> {
    let text = format!("learn this /learn {}", env!("CARGO_MANIFEST_DIR"));
    let (folder, _) = resolve(&text, start(&text).unwrap())?;
    let project = crate::local::scan(&folder)?;
    let excerpt = crate::local::context(&project.document, "What does folder.rs do?")?;
    assert!(excerpt.contains("--- src/folder.rs ---"), "{excerpt}");
    Ok(())
}
