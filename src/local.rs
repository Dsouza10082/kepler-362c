//! Bounded, read-only project snapshots. No project binaries or scripts are run.
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path, sync::LazyLock};

const MAX_FILES: usize = 256;
const MAX_FILE: u64 = 256 * 1024;
const MAX_READ: u64 = 16 * 1024 * 1024;
const MAX_SNAPSHOT: usize = 160 * 1024;
const MAX_CONTEXT: usize = 12_000;
pub const LABEL: &str = "Local project · ";

pub struct Import {
    pub id: String,
    pub label: String,
    pub document: String,
    pub count: usize,
    pub partial: bool,
}

#[derive(Serialize, Deserialize)]
struct Section {
    path: String,
    text: String,
}

fn sensitive(name: &str) -> bool {
    [
        "secret",
        "credential",
        "password",
        "private_key",
        "private-key",
        "id_rsa",
        "id_ed25519",
        "service-account",
        "apikey",
        "api_key",
        "api-key",
        "access_token",
        "keystore",
    ]
    .iter()
    .any(|key| name.contains(key))
}

/// Files the model cannot open by itself. Source such as credentials.rs stays readable.
pub fn private(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let hidden = name.starts_with('.')
        && !matches!(
            name.as_str(),
            ".github" | ".gitignore" | ".gitlab-ci.yml" | ".cargo" | ".vscode" | ".editorconfig"
        );
    let extension = name.rsplit_once('.').map_or("", |(_, e)| e);
    let data = sensitive(&name)
        || name == "env"
        || name.starts_with("env.")
        || name.contains(".tfstate")
        || matches!(name.as_str(), "token.json" | "tokens.json")
        || matches!(extension, "env" | "pem" | "key" | "p12" | "pfx" | "tfvars");
    hidden || (data && !source(&name))
}

fn allowed(entry: &ignore::DirEntry) -> bool {
    if entry.depth() == 0 {
        return true;
    }
    let Some(kind) = entry.file_type() else {
        return false;
    };
    let Some(name) = entry.file_name().to_str() else {
        return false;
    };
    let name = name.to_ascii_lowercase();
    if name.starts_with('.') || name.chars().any(char::is_control) || sensitive(&name) {
        return false;
    }
    if kind.is_dir() {
        return !matches!(
            name.as_str(),
            "node_modules"
                | "target"
                | "build"
                | "out"
                | "vendor"
                | "dist"
                | "venv"
                | "coverage"
                | "pods"
                | "deriveddata"
                | "__pycache__"
                | "generated"
                | "bower_components"
                | "cache"
                | "keys"
                | "certs"
                | "private"
                | "logs"
        );
    }
    kind.is_file() && priority(&name).is_some()
}

// Prefer overview documents, build manifests and entry points before other source.
fn priority(name: &str) -> Option<u8> {
    match name {
        "readme" | "readme.md" | "readme.rst" | "readme.txt" | "architecture.md" => Some(0),
        "cargo.toml" | "package.json" | "go.mod" | "pyproject.toml" | "requirements.txt"
        | "pom.xml" | "build.gradle" | "build.gradle.kts" | "package.swift" | "composer.json"
        | "gemfile" | "dockerfile" | "makefile" | "cmakelists.txt" | "pubspec.yaml" | "mix.exs" => {
            Some(1)
        }
        _ if name.contains(".min.")
            || name.contains(".generated.")
            || name.ends_with(".g.dart") =>
        {
            None
        }
        _ if name.starts_with("main.")
            || name.starts_with("app.")
            || name.starts_with("lib.")
            || name.starts_with("index.")
            || name.starts_with("server.") =>
        {
            source(name).then_some(2)
        }
        _ if source(name) => Some(3),
        _ if name.ends_with(".md") || name.ends_with(".rst") || name.ends_with(".mdx") => Some(4),
        _ => None,
    }
}

fn source(name: &str) -> bool {
    matches!(
        name.rsplit_once('.').map(|(_, ext)| ext),
        Some(
            "rs" | "py"
                | "go"
                | "js"
                | "ts"
                | "tsx"
                | "jsx"
                | "mjs"
                | "cjs"
                | "java"
                | "kt"
                | "swift"
                | "rb"
                | "php"
                | "cs"
                | "fs"
                | "dart"
                | "lua"
                | "scala"
                | "sql"
                | "ex"
                | "exs"
                | "sh"
                | "zsh"
                | "bash"
                | "c"
                | "h"
                | "cpp"
                | "hpp"
                | "cc"
                | "m"
                | "mm"
                | "vue"
                | "svelte"
                | "html"
                | "css"
                | "proto"
                | "graphql"
                | "zig"
        )
    )
}

/// The selected folder, against which every read is checked again.
#[cfg(unix)]
pub type Root = File;
#[cfg(windows)]
pub type Root = std::path::PathBuf;

#[cfg(unix)]
pub fn root(path: &Path) -> std::io::Result<Root> {
    File::open(path)
}

/// `path` must be canonical, as `platform::canonical` returns it.
#[cfg(windows)]
pub fn root(path: &Path) -> std::io::Result<Root> {
    std::fs::read_dir(path)?;
    Ok(path.to_owned())
}

// Re-open each component under the selected root. A symlink swapped in during
// enumeration must not redirect a read. Reject hardlinks and non-regular files.
#[cfg(unix)]
fn open(root: &Root, relative: &Path) -> Option<File> {
    use rustix::fs::{Mode, OFlags, openat};
    let mut file = root.try_clone().ok()?;
    for part in relative.components() {
        let std::path::Component::Normal(name) = part else {
            return None;
        };
        file = openat(
            &file,
            name,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
            Mode::empty(),
        )
        .ok()?
        .into();
    }
    Some(file)
}

// Open without following a final link, then ask where the open file really is. A link or
// junction swapped into a parent folder leads somewhere else and is rejected.
#[cfg(windows)]
fn open(root: &Root, relative: &Path) -> Option<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    if !relative
        .components()
        .all(|part| matches!(part, std::path::Component::Normal(_)))
    {
        return None;
    }
    let path = root.join(relative);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(OPEN_REPARSE_POINT)
        .open(&path)
        .ok()?;
    if file.metadata().ok()?.is_symlink() {
        return None;
    }
    let spelled = |p: &Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
    let real = crate::platform::simplified(kepler_win::final_path(&file).ok()?);
    (spelled(&real) == spelled(&path)).then_some(file)
}

#[cfg(unix)]
fn one_name(_: &File, meta: &std::fs::Metadata) -> bool {
    std::os::unix::fs::MetadataExt::nlink(meta) == 1
}

#[cfg(windows)]
fn one_name(file: &File, _: &std::fs::Metadata) -> bool {
    kepler_win::link_count(file).is_ok_and(|links| links == 1)
}

/// The exact text of one file, for an edit that must match it.
pub fn raw(root: &Root, relative: &Path) -> Option<String> {
    let file = open(root, relative)?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !one_name(&file, &meta) || meta.len() > MAX_FILE {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_FILE + 1).read_to_string(&mut text).ok()?;
    let usable =
        text.len() as u64 <= MAX_FILE && !text.contains('\0') && !text.contains("PRIVATE KEY-----");
    usable.then_some(text)
}

fn read(root: &Root, relative: &Path, budget: &mut u64) -> Option<String> {
    let file = open(root, relative)?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || !one_name(&file, &meta) || meta.len() > MAX_FILE || meta.len() > *budget {
        return None;
    }
    let mut text = String::new();
    let bytes = meta.len();
    *budget -= bytes;
    file.take(bytes).read_to_string(&mut text).ok()?;
    if text.len() as u64 != bytes {
        return None;
    }
    if text.len() as u64 > MAX_FILE
        || text.trim().is_empty()
        || text.contains('\0')
        || text.contains("PRIVATE KEY-----")
    {
        return None;
    }
    static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r#"(?i)(?:api[_-]?key|token|password|passwd|secret|authorization|database[_-]?url|private[_-]?key)["']?\s*[:=]|bearer\s+\S+|://[^/\s]+:[^/\s]+@|(?:gh[pousr]_|github_pat_|sk-|AKIA)[a-zA-Z0-9_-]{12,}|[a-zA-Z0-9_+/=-]{40,}"#
    ).unwrap()
    });
    Some(
        text.lines()
            .map(|line| {
                if SENSITIVE.is_match(line) {
                    "[redacted]"
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn prefix(s: &str, bytes: usize) -> &str {
    &s[..s.floor_char_boundary(bytes.min(s.len()))]
}

fn compact(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let head = prefix(text, limit * 2 / 3);
    let mut output = format!("{head}\n[… excerpt …]\n");
    static SYMBOL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^\s*(?:(?:pub(?:\(crate\))?|async|public|private|export|default|static|abstract)\s+)*(?:fn|def|func|class|function|struct|enum|trait|impl|mod|interface|type|const|import|use|package|#)\s+"
    ).unwrap()
    });
    for line in text[head.len()..].lines().filter(|l| SYMBOL.is_match(l)) {
        if output.len() >= limit {
            break;
        }
        output.push_str(prefix(line, 140));
        output.push('\n');
    }
    output.truncate(output.floor_char_boundary(limit.min(output.len())));
    output
}

pub fn scan(path: &Path) -> Result<Import> {
    let root = crate::platform::canonical(path).context("Project folder unavailable.")?;
    ensure!(
        root.is_dir() && root.parent().is_some() && dirs::home_dir().as_deref() != Some(&root),
        "Choose a project folder."
    );
    let dir = self::root(&root).context(crate::folder::BLOCKED)?;
    let name = root
        .file_name()
        .and_then(|n| n.to_str())
        .context("Invalid project name.")?;
    ensure!(!name.chars().any(char::is_control), "Invalid project name.");
    let label = format!(
        "{LABEL}{}",
        name.replace(['`', '[', ']', '<', '>', '*', '\\'], "_")
    );
    let id = format!("{:x}", Sha256::digest(root.as_os_str().as_encoded_bytes()));
    let walk = ignore::WalkBuilder::new(&root)
        .follow_links(false)
        .parents(false)
        .git_global(false)
        .git_exclude(false)
        .require_git(false)
        .ignore(false)
        .hidden(true)
        .max_depth(Some(16))
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(allowed)
        .build();
    let mut entries = Vec::new();
    let mut partial = false;
    for (index, item) in walk.enumerate() {
        if index >= 12_000 {
            partial = true;
            break;
        }
        let Ok(item) = item else {
            partial = true;
            continue;
        };
        ensure!(
            item.error().is_none(),
            "Check the project's ignore rules before importing."
        );
        if !item.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let relative = item.path().strip_prefix(&root)?;
        if relative.as_os_str().len() > 220 {
            partial = true;
            continue;
        }
        let rank = priority(&item.file_name().to_string_lossy().to_ascii_lowercase()).unwrap_or(5);
        entries.push((rank, item.depth(), relative.to_owned()));
    }
    entries.sort();
    let mut files = vec![];
    let mut budget = MAX_READ;
    for (_, _, relative) in entries {
        if files.len() == MAX_FILES || budget == 0 {
            partial = true;
            break;
        }
        let Some(text) = read(&dir, &relative, &mut budget) else {
            partial = true;
            continue;
        };
        files.push(Section {
            path: relative
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/"),
            text,
        });
    }
    ensure!(
        !files.is_empty(),
        "No supported project documents, manifests or source files found."
    );
    // Bound the serialized revision, including JSON escapes. Keep every selected filename.
    let mut cap = (24 * 1024).min(MAX_SNAPSHOT * 2 / files.len());
    let document = loop {
        let sections: Vec<_> = files
            .iter()
            .map(|f| Section {
                path: f.path.clone(),
                text: compact(&f.text, cap),
            })
            .collect();
        let data = serde_json::to_string(&sections)?;
        if data.len() <= MAX_SNAPSHOT {
            partial |= files.iter().any(|f| f.text.len() > cap);
            break data;
        }
        cap = cap * 3 / 4;
        ensure!(cap >= 64, "Choose a smaller project subfolder.");
    };
    Ok(Import {
        id,
        label,
        document,
        count: files.len(),
        partial,
    })
}

/// Select excerpts at question time from the saved revision, never from the filesystem.
pub fn context(document: &str, question: &str) -> Result<String> {
    let files: Vec<Section> = serde_json::from_str(document)?;
    let q = question.to_lowercase();
    let mut terms: Vec<_> = q
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| {
            w.len() >= 3
                && !matches!(
                    *w,
                    "the"
                        | "how"
                        | "what"
                        | "and"
                        | "this"
                        | "project"
                        | "como"
                        | "que"
                        | "para"
                        | "projeto"
                        | "uma"
                        | "does"
                        | "file"
                        | "arquivo"
                )
        })
        .take(32)
        .collect();
    terms.sort_unstable();
    terms.dedup();
    let mut chunks = vec![];
    for (i, file) in files.iter().enumerate() {
        let path = file.path.to_lowercase();
        let name = path.rsplit('/').next().unwrap_or(&path);
        let path_score = if q.contains(name) { 80 } else { 0 }
            + terms.iter().filter(|t| path.contains(**t)).count() * 12;
        let mut rest = file.text.as_str();
        let mut block = 0;
        while !rest.is_empty() {
            let head = prefix(rest, 1450);
            let len = if head.len() == rest.len() {
                head.len()
            } else {
                head.rfind('\n').filter(|n| *n > 800).unwrap_or(head.len())
            };
            let text = &rest[..len];
            let lower = text.to_lowercase();
            let matches = terms.iter().filter(|t| lower.contains(**t)).count();
            let score = path_score + matches * 6 + usize::from(block == 0) * 3 + usize::from(i < 3);
            chunks.push((std::cmp::Reverse(score), block, i, text));
            rest = rest[len..].trim_start_matches('\n');
            block += 1;
        }
    }
    chunks.sort();
    let paths = files
        .iter()
        .map(|s| s.path.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let mut output = format!("Project files (partial list): {}\n", prefix(&paths, 1700));
    for (_, _, i, text) in chunks {
        let part = format!("\n--- {} ---\n{text}\n", files[i].path);
        if output.len() + part.len() > MAX_CONTEXT {
            continue;
        }
        output.push_str(&part);
    }
    Ok(output)
}

#[test]
fn filters_private_files_and_ranks_late_source() -> Result<()> {
    use std::fs;
    let project = tempfile::tempdir()?;
    let root = project.path();
    assert!(scan(root).is_err());
    fs::create_dir(root.join("src"))?;
    fs::create_dir(root.join("target"))?;
    fs::write(root.join(".gitignore"), "ignored.rs\n")?;
    for name in [
        ".env",
        ".hidden.rs",
        "target/main.rs",
        "ignored.rs",
        "credentials.py",
        "private_key.rs",
        "secret.md",
    ] {
        fs::write(root.join(name), "excluded-data")?;
    }
    let external = tempfile::tempdir()?;
    fs::write(external.path().join("outside.rs"), "excluded-data")?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(external.path(), root.join("linked"))?;
        std::os::unix::fs::symlink(external.path().join("outside.rs"), root.join("link.rs"))?;
    }
    #[cfg(windows)]
    crate::platform::junction(external.path(), &root.join("linked"));
    fs::hard_link(external.path().join("outside.rs"), root.join("other.rs"))?;
    fs::write(
        root.join("README.md"),
        "Overview of the application.\n".repeat(680),
    )?;
    fs::write(root.join("Cargo.toml"), "[package]\nname = 'demo'")?;
    fs::write(
        root.join("src/router.rs"),
        "const API_KEY: &str = \"excluded-data\";\nfn dispatch_widgets() {}",
    )?;
    let project = scan(root)?;
    assert_eq!(project.count, 3);
    assert!(!project.document.contains("excluded-data"));
    assert!(!project.document.contains(root.to_str().unwrap()));
    assert_eq!(project.document, scan(root)?.document);
    let excerpt = context(
        &project.document,
        "Como funciona dispatch_widgets em router.rs?",
    )?;
    assert!(excerpt.contains("fn dispatch_widgets()") && excerpt.contains("src/router.rs"));
    assert!(excerpt.len() <= MAX_CONTEXT);
    Ok(())
}

#[test]
fn bounded_project_capture_preserves_late_symbols() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for i in 0..28 {
        std::fs::write(
            dir.path().join(format!("part{i}.rs")),
            format!(
                "{}\npub fn switch_state_{i}() {{}}",
                "// résumé 🔶\n".repeat(1200)
            ),
        )?;
    }
    let project = scan(dir.path())?;
    assert!(project.partial && project.document.len() <= MAX_SNAPSHOT);
    assert!(context(&project.document, "What is in part24.rs?")?.contains("switch_state_24"));
    Ok(())
}
