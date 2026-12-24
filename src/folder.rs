//! Folders and GitHub pages typed in Talk to be learned, as in “learn this ~/Code/demo”.
use crate::desktop::{cut_start, request};
use std::path::PathBuf;

// Only words that ask to save something in the memory. “Look at” or “analyse” a folder is work for
// the agent, which can open the files and answer.
const VERBS: &[&str] = &[
    "learn", "read", "study", "index", "import", "aprenda", "aprende", "aprender", "leia", "le",
    "ler", "estude", "estuda", "estudar", "indexe", "indexa", "indexar", "importe", "importa",
    "importar",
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

/// A Windows path such as `C:\Users\ana` or `~\Desktop`.
fn drive(text: &str) -> bool {
    let bytes = text.as_bytes();
    cfg!(windows)
        && (text.starts_with("~\\")
            || bytes.len() > 2
                && bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && matches!(bytes[2], b'\\' | b'/'))
}

fn is_path(rest: &str) -> bool {
    let word = rest.split_whitespace().next().unwrap_or_default();
    let word = word.trim_start_matches(|c| QUOTES.iter().any(|(open, _)| *open == c));
    word == "~"
        || drive(word)
        || word.starts_with("~/")
        || word.starts_with("file:///")
        || word.starts_with("https://github.com/")
        || word
            .strip_prefix('/')
            .is_some_and(|s| s.starts_with(|c: char| c.is_alphanumeric() || "._-".contains(c)))
}

/// Where the path begins in a request to learn it. This never reads the disk.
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
    match (name.strip_prefix('~'), crate::platform::home()) {
        (Some(rest), Some(home)) => {
            home.join(rest.trim_start_matches(['/', std::path::MAIN_SEPARATOR]))
        }
        _ => name.into(),
    }
}

fn around(c: char) -> bool {
    "\"'`“”‘’(".contains(c)
}

fn begins(rest: &str) -> bool {
    rest.starts_with(['/', '~']) || rest.starts_with("file://") || drive(rest)
}

/// The path without the quotes and the punctuation that follow it.
fn typed(name: &str) -> PathBuf {
    expand(name.trim_end_matches(|c| around(c) || ENDS.contains(&c)))
}

/// The files that this line names by their paths, alone or in a sentence.
pub fn files(line: &str) -> Vec<PathBuf> {
    let (mut list, mut from) = (vec![], 0);
    // No sentence is that long.
    let line = if line.len() > 4096 {
        ""
    } else {
        line.trim_end()
    };
    for (at, _) in line.char_indices() {
        let before = line[..at].chars().next_back();
        let starts = begins(&line[at..]) && before.is_none_or(|c| c.is_whitespace() || around(c));
        if !starts || at < from {
            continue;
        }
        // Names can contain spaces, so the longest one that exists wins.
        let rest = &line[at..];
        let spaces = rest.char_indices().rev().filter(|(_, c)| c.is_whitespace());
        let found = std::iter::once(rest.len())
            .chain(spaces.map(|(i, _)| i))
            .map(|end| (at + end, typed(&rest[..end])))
            .find(|(_, path)| path.is_file());
        if let Some((end, path)) = found {
            from = end;
            list.push(path);
        }
    }
    list
}

/// The path in a line that begins with one, as in a list of files, and whether the line can be
/// nothing else. With a space it can also be a sentence or a line of a log. This never reads the
/// disk, which is slow below /home.
pub fn alone(line: &str) -> Option<(PathBuf, bool)> {
    let line = line.trim();
    let mark =
        |c: char| c.is_ascii_digit() || c.is_whitespace() || around(c) || "-*•.)".contains(c);
    let rest = line.trim_start_matches(mark);
    let sure = !rest.replace("\\ ", "").contains(char::is_whitespace);
    begins(rest).then(|| (typed(rest), sure))
}

fn existing(name: &str) -> Option<PathBuf> {
    let path = crate::platform::canonical(&expand(name)).ok()?;
    let personal = path.parent().is_none() || crate::platform::home().as_ref() == Some(&path);
    (path.is_dir() && !personal).then_some(path)
}

pub const BLOCKED: &str = if cfg!(windows) {
    "I can’t open this folder. Check that your account can read it, then try again."
} else {
    "I can’t open this folder. If macOS blocked it, allow Kepler-362c in System Settings › Privacy & Security › Files & Folders, then try again."
};

/// The folder at `start`, and where its path ends in the text.
fn resolve(text: &str, start: usize) -> Option<(PathBuf, usize)> {
    let line = text[start..].lines().next()?;
    for (open, close) in QUOTES {
        if let Some(inner) = line.strip_prefix(*open)
            && let Some(len) = inner.find(*close)
        {
            let end = start + open.len_utf8() + len + close.len_utf8();
            return existing(&inner[..len]).map(|path| (path, end));
        }
    }
    // Folder names can contain spaces, so the longest existing name wins.
    let spaces = line.char_indices().rev().filter(|(_, c)| c.is_whitespace());
    std::iter::once(line.len())
        .chain(spaces.map(|(i, _)| i))
        .find_map(|end| {
            let typed = line[..end].trim_end();
            [typed, typed.trim_end_matches(ENDS)]
                .into_iter()
                .find_map(|name| Some((existing(name)?, start + name.len())))
        })
}

const ENDS: &[char] = &['.', ',', ';', ':', '!', '?', ')'];

/// The folder or page to learn, and whether the message asks something else about it, as in
/// “read ~/Code/demo and explain the parser”.
pub fn find(text: &str) -> Option<(String, bool)> {
    let start = start(text)?;
    let (source, end) = if text[start..].starts_with("https://") {
        let word = text[start..].split_whitespace().next()?;
        let link = word.trim_end_matches(ENDS);
        (link.to_owned(), start + link.len())
    } else {
        let (path, end) = resolve(text, start)?;
        (path.to_str()?.to_owned(), end)
    };
    let mut rest = &text[end..];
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
    Some((source, !polite))
}

#[test]
fn finds_a_typed_folder_in_plain_requests() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let base = crate::platform::canonical(tmp.path())?;
    for name in ["kepler-362c", "My Project"] {
        std::fs::create_dir(base.join(name))?;
    }
    let (kepler, spaced) = (base.join("kepler-362c"), base.join("My Project"));
    let (k, s) = (kepler.display(), spaced.display());
    let escaped = if cfg!(windows) {
        s.to_string()
    } else {
        spaced.display().to_string().replace(' ', "\\ ")
    };
    let url = url::Url::from_file_path(&spaced).unwrap();
    let page = "https://github.com/rust-lang/rust";
    for (text, source, asks) in [
        (format!("learn {k}"), k.to_string(), false),
        (format!("Learn {k}/"), k.to_string(), false),
        (format!("Learn {s}"), s.to_string(), false),
        (format!("learn {escaped}"), s.to_string(), false),
        (format!("learn {url}"), s.to_string(), false),
        (format!("Learn this project: {k}."), k.to_string(), false),
        (
            format!("Kepler, leia o diretório {k} por favor"),
            k.to_string(),
            false,
        ),
        (
            format!("Você consegue ler a pasta “{s}”?"),
            s.to_string(),
            false,
        ),
        (
            format!("aprenda o seu próprio projeto em `{k}`"),
            k.to_string(),
            false,
        ),
        (
            format!("Leia {s} e me explique a arquitetura"),
            s.to_string(),
            true,
        ),
        (
            format!("read {k}, then explain src/main.rs?"),
            k.to_string(),
            true,
        ),
        (
            format!("leia {k}\nOnde fica o parser?"),
            k.to_string(),
            true,
        ),
        (format!("Learn {page}"), page.into(), false),
        (
            format!("Aprenda com {page}, por favor."),
            page.into(),
            false,
        ),
        (
            format!("Leia {page} e diga como instalar"),
            page.into(),
            true,
        ),
    ] {
        assert_eq!(find(&text), Some((source, asks)), "{text}");
    }
    Ok(())
}

#[test]
fn leaves_other_messages_to_the_agent() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let file = tmp.path().join("notes.md");
    std::fs::write(&file, "demo")?;
    for text in [
        "How do I read /etc/hosts?".to_owned(),
        "Não leia /Users/demo/project".into(),
        "Explain what /usr/bin/env does".into(),
        "The README says: learn /Users/demo/project".into(),
        "read this log:\n/usr/lib/demo.dylib crashed".into(),
        "Clone https://github.com/baarai/artex".into(),
        "learn and/or read".into(),
        "/Users/demo/project".into(),
        "learn ~/".into(),
        format!("learn {}", file.display()),
        format!("learn {}/missing", tmp.path().display()),
        format!("Analise o projeto {}", tmp.path().display()),
        format!(
            "Você pode ver os arquivos da pasta {}?",
            tmp.path().display()
        ),
        format!("Look at {}", tmp.path().display()),
        "Acesse https://github.com/baarai/artex".into(),
    ] {
        assert!(find(&text).is_none(), "{text}");
    }
    Ok(())
}

#[test]
fn finds_a_file_named_in_a_sentence() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("my logs (old).txt");
    std::fs::write(&path, "x")?;
    let (path, folder) = (path.display(), dir.path().display());
    // Only a Terminal of macOS escapes a space.
    let space = if cfg!(windows) { " " } else { "\\ " };
    for line in [
        format!("{path}"),
        format!("  '{path}'  "),
        format!("in {path}."),
        format!("Look at “{path}”, please, and at {folder}."),
        format!("{folder} has {path} in it"),
        format!("see {}", format!("{path}").replace(' ', space)),
        format!("see file://{}", format!("{path}").replace(' ', "%20")),
    ] {
        let found: Vec<_> = files(&line)
            .iter()
            .map(|f| f.display().to_string())
            .collect();
        assert_eq!(found, [format!("{path}")], "{line}");
    }
    assert_eq!(files(&format!("{path} and “{path}”")).len(), 2);
    for (line, is_path) in [
        (format!("{path}"), true),
        (format!("- `{path}`"), true),
        ("2. ~/logs/none.log".into(), true),
        (format!("{path} has them"), false),
        ("Subsystem sftp /usr/libexec/sftp-server".into(), false),
        ("==> /etc/hosts <==".into(), false),
    ] {
        let found = alone(&line).is_some_and(|(path, sure)| sure || path.is_file());
        assert_eq!(found, is_path, "{line}");
    }
    for line in [
        format!("{folder} and {folder}/none.txt"),
        format!("x{path}"),
        "~ / // ~/ file://".into(),
        String::new(),
    ] {
        assert!(files(&line).is_empty(), "{line}");
    }
    Ok(())
}

#[test]
fn learns_its_own_project_from_the_path() -> anyhow::Result<()> {
    let text = format!("learn this {}", env!("CARGO_MANIFEST_DIR"));
    let (folder, _) = find(&text).unwrap();
    let project = crate::local::scan(folder.as_ref())?;
    let excerpt = crate::local::context(&project.document, "What does folder.rs do?", 12_000)?;
    assert!(excerpt.contains("--- src/folder.rs ---"), "{excerpt}");
    Ok(())
}
