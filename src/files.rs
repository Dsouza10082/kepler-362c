//! Files the agent edits or writes. The previous version of each one is kept.
use crate::shell::{Outcome, REDACTED, redact};
use anyhow::{Context, Result, bail, ensure};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::{
    fs::{self, DirBuilder, Permissions},
    io::{ErrorKind, Write},
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MAX_FILE: u64 = 4 * 1024 * 1024;
const MAX_ROWS: usize = 200;
const KEEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The path with the changed lines, for the row in Talk, and the result.
type Change = (String, Outcome);

/// The real file behind a path as the agent wrote it, which may not exist yet.
fn locate(folder: &Path, name: &str) -> Result<PathBuf> {
    let name = name.trim();
    ensure!(
        !name.is_empty() && !name.contains(['\0', '\n']),
        "Give the path of one file."
    );
    let home = crate::platform::home().context("No home folder.")?;
    let homes: &[&str] = if cfg!(windows) {
        &["~/", "~\\", "$HOME/", "$HOME\\", "$env:USERPROFILE\\"]
    } else {
        &["~/", "$HOME/"]
    };
    let path = match homes.iter().find_map(|start| name.strip_prefix(start)) {
        Some(rest) => home.join(rest),
        None => variable(name).unwrap_or_else(|| folder.join(name)),
    };
    // Models guess the name of the home folder.
    let parts: Vec<_> = path.components().collect();
    if let [root @ .., Component::Normal(users), Component::Normal(user)] =
        &parts[..parts.len().min(if cfg!(windows) { 4 } else { 3 })]
        && users.eq_ignore_ascii_case("Users")
        && root
            .iter()
            .all(|part| !matches!(part, Component::Normal(_)))
    {
        let users = root.iter().collect::<PathBuf>().join(users);
        ensure!(
            users.join(user).exists(),
            "There is no folder {}. The home folder is {}.",
            users.join(user).display(),
            home.display()
        );
    }
    // Follow links in the part that exists, so the edit changes the file and not a link.
    let (mut base, mut rest) = (path.as_path(), vec![]);
    let real = loop {
        match crate::platform::canonical(base) {
            Ok(real) => break real,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                rest.push(base.file_name().context("This path does not exist.")?);
                base = base.parent().context("This path does not exist.")?;
            }
            Err(e) => return Err(e).with_context(|| format!("Cannot use {name}")),
        }
    };
    let path = rest.iter().rev().fold(real, |path, part| path.join(part));
    ensure!(
        !path
            .components()
            .any(|part| part.as_os_str().eq_ignore_ascii_case(".git")),
        "Use git commands to change files inside .git."
    );
    // Windows drops the dots and spaces at the end of a name, reads ":" as a part of another
    // file and keeps the names of devices.
    #[cfg(windows)]
    ensure!(
        path.components().all(|part| match part {
            Component::Normal(name) => {
                let name = name.to_string_lossy().to_ascii_lowercase();
                let stem = name.split('.').next().unwrap_or_default().trim_end();
                !name.contains(':')
                    && !name.ends_with(['.', ' '])
                    && !matches!(stem, "con" | "prn" | "aux" | "nul")
                    && !(stem.len() == 4
                        && (stem.starts_with("com") || stem.starts_with("lpt"))
                        && stem.ends_with(|c: char| c.is_ascii_digit()))
            }
            _ => true,
        }),
        "Windows cannot use this file name."
    );
    Ok(path)
}

/// A path such as $env:TEMP\a.txt, because Windows has no short name for this folder.
fn variable(name: &str) -> Option<PathBuf> {
    let (variable, rest) = name.strip_prefix("$env:")?.split_once(['\\', '/'])?;
    let start = PathBuf::from(std::env::var_os(variable).filter(|_| cfg!(windows))?);
    // Only a folder, because an error would show a key.
    start.is_absolute().then(|| start.join(rest))
}

/// The place of a previous version, as in undo/1766600000000/Users/ana/a.txt. On Windows the
/// letter of the drive is the first folder.
fn kept(undo: &Path, time: u128, path: &Path) -> PathBuf {
    let parts = path.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
        Component::Prefix(drive) => {
            let name = drive.as_os_str().to_string_lossy();
            Some(name.replace([':', '?', '\\'], ""))
        }
        _ => None,
    });
    undo.join(time.to_string()).join(parts.collect::<PathBuf>())
}

/// None for a file that does not exist.
fn read(path: &Path) -> Result<Option<String>> {
    let meta = match fs::metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        meta => meta?,
    };
    ensure!(
        meta.is_file() && meta.len() <= MAX_FILE,
        "This is not a file up to 4 MiB."
    );
    let bytes = fs::read(path)?;
    // As a CSV file of Excel. In UTF-8 its accents would be lost.
    let old = cfg!(windows) && !bytes.contains(&0);
    let text = String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.contains('\0'))
        .context(if old {
            "This text is in the old encoding of Windows. Change it with run, and use -Encoding Default to read and to write it, as in (Get-Content FILE -Encoding Default) -replace 'old', 'new' | Set-Content FILE -Encoding Default"
        } else {
            "This is not a text file."
        })?;
    Ok(Some(text))
}

fn line(text: &str, at: usize) -> usize {
    text[..at].matches('\n').count() + 1
}

fn replace(text: &str, old: &str, new: &str) -> Result<String> {
    let (old, new) = (old.replace("\r\n", "\n"), new.replace("\r\n", "\n"));
    ensure!(!old.trim().is_empty(), "`old` is empty.");
    ensure!(old != new, "`old` and `new` are the same.");
    // Some files have both kinds of line endings, and the passage can be there in both.
    let wide = old.replace('\n', "\r\n");
    let mut places = vec![];
    for old in [&old, &wide].into_iter().take(1 + usize::from(wide != old)) {
        let mut from = 0;
        // Repeated text can also match in places that overlap.
        while places.len() < 18
            && let Some(found) = text[from..].find(old.as_str())
        {
            let at = from + found;
            // A line break that belongs to \r\n is not one of the other kind.
            if !(old.starts_with('\n') && text[..at].ends_with('\r')) {
                places.push((at, at + old.len()));
            }
            from = at + text[at..].chars().next().map_or(1, char::len_utf8);
        }
    }
    places.sort();
    places.truncate(9);
    match places.as_slice() {
        &[(at, end)] => {
            // Keep the line endings of the place that changes.
            let near = text[at..].find('\n').map(|n| at + n);
            let near = near.or_else(|| text[..at].rfind('\n'));
            let new = match near.is_some_and(|near| text[..near].ends_with('\r')) {
                true => new.replace('\n', "\r\n"),
                false => new,
            };
            Ok(format!("{}{new}{}", &text[..at], &text[end..]))
        }
        [] => bail!("`old` is not in this file.{}", closest(text, &old)),
        places => {
            let lines: Vec<_> = places
                .iter()
                .map(|(at, _)| line(text, *at).to_string())
                .collect();
            bail!(
                "`old` is in more than one place, at lines {}. Add the lines around it.",
                lines.join(", ")
            )
        }
    }
}

/// Show the real text when only the spaces differ, the usual mistake in an edit.
fn closest(text: &str, old: &str) -> String {
    let wanted: Vec<_> = old.lines().map(str::trim).collect();
    let first = wanted.iter().find(|line| line.len() > 3);
    let lines: Vec<_> = text.lines().collect();
    let place = first.and_then(|first| {
        lines
            .iter()
            .position(|line| line.trim() == *first)
            .or_else(|| lines.iter().position(|line| line.contains(first)))
    });
    match place {
        Some(at) => format!(
            " The file has this from line {}:\n{}",
            at + 1,
            redact(&lines[at..lines.len().min(at + wanted.len().clamp(3, 20))].join("\n"))
        ),
        None => " Read it again before the next edit.".into(),
    }
}

/// The changed lines. The first character of each one is ' ', '-' or '+'.
fn diff(before: &str, after: &str) -> String {
    // Filter complete documents before comparing lines, including multiline keys.
    // The file on disk and the recovery copy must retain their exact bytes.
    let (before, after) = (redact(before), redact(after));
    if before == after && before.contains(REDACTED) {
        return "  Changed sensitive content [redacted]".into();
    }
    let (a, b): (Vec<_>, Vec<_>) = (before.lines().collect(), after.lines().collect());
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let end = a[start..]
        .iter()
        .rev()
        .zip(b[start..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let gone = a[start..a.len() - end]
        .iter()
        .map(|text| format!("- {text}"));
    let new = b[start..b.len() - end]
        .iter()
        .map(|text| format!("+ {text}"));
    let mut rows: Vec<_> = gone.chain(new).collect();
    if rows.len() > MAX_ROWS {
        let more = rows.len() - MAX_ROWS;
        rows.truncate(MAX_ROWS);
        rows.push(format!("  … {more} more lines"));
    }
    rows.insert(0, format!("  line {}", start + 1));
    rows.join("\n")
}

/// Windows PowerShell 5.1 reads a script without this mark in the old encoding of the PC. Its
/// accents are wrong then, and a dash or an Ó even ends a text in quotes.
fn mark(path: &Path, text: &str) -> &'static str {
    let script = path.extension().is_some_and(|end| {
        let end = end.to_ascii_lowercase();
        end == "ps1" || end == "psm1" || end == "psd1"
    });
    if cfg!(windows) && script && !text.is_ascii() && !text.starts_with('\u{feff}') {
        "\u{feff}"
    } else {
        ""
    }
}

/// Replace the file in one step, so an interruption never leaves half of it.
fn save(path: &Path, text: &str, undo: &Path) -> Result<()> {
    let parent = path.parent().context("Invalid path.")?;
    fs::create_dir_all(parent)?;
    let mode = match fs::metadata(path) {
        Ok(meta) => {
            let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
            let copy = kept(undo, time, path);
            let mut folder = DirBuilder::new();
            #[cfg(unix)]
            folder.mode(0o700);
            folder.recursive(true).create(undo)?;
            fs::create_dir_all(copy.parent().context("Invalid path.")?)?;
            fs::copy(path, copy).context("Could not keep the previous version")?;
            Some(meta.permissions())
        }
        Err(_) => new_file(text),
    };
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(mark(path, text).as_bytes())?;
    file.write_all(text.as_bytes())?;
    if let Some(mode) = mode {
        file.as_file().set_permissions(mode)?;
    }
    file.as_file().sync_all()?;
    persist(file, path)
}

#[cfg(unix)]
fn persist(file: tempfile::NamedTempFile, path: &Path) -> Result<()> {
    file.persist(path)?;
    Ok(())
}

/// Windows does not replace a file that is read-only, and the new one has no attributes.
#[cfg(windows)]
fn persist(file: tempfile::NamedTempFile, path: &Path) -> Result<()> {
    let old = fs::metadata(path).ok().map(|meta| meta.permissions());
    if let Some(mut mode) = old.clone().filter(Permissions::readonly) {
        #[allow(clippy::permissions_set_readonly_false)]
        mode.set_readonly(false);
        fs::set_permissions(path, mode)?;
    }
    let saved = file.persist(path);
    if let Some(mode) = old {
        let _ = fs::set_permissions(path, mode);
    }
    saved.context("Could not replace this file. It can be open in another app")?;
    Ok(())
}

/// A script can run at once.
#[cfg(unix)]
fn new_file(text: &str) -> Option<Permissions> {
    let mode = if text.starts_with("#!") { 0o755 } else { 0o644 };
    Some(Permissions::from_mode(mode))
}

#[cfg(windows)]
fn new_file(_: &str) -> Option<Permissions> {
    None
}

fn done(path: &Path, before: &str, after: &str, status: String) -> Change {
    let outcome = Outcome {
        ok: true,
        status,
        text: String::new(),
    };
    (
        format!("{}\n{}", path.display(), diff(before, after)),
        outcome,
    )
}

pub fn edit(folder: &Path, name: &str, old: &str, new: &str, undo: &Path) -> Result<Change> {
    let path = locate(folder, name)?;
    let before = read(&path)?.context("This file does not exist. Use write to create it.")?;
    ensure!(
        !new.contains(REDACTED) || before.contains(REDACTED),
        "[redacted] hides a secret of the user. Leave those lines out of the edit."
    );
    ensure!(
        !old.contains(REDACTED) || before.contains(REDACTED),
        "[redacted] hides the real text of this line. Change the line by its name with run, as in {}",
        if cfg!(windows) {
            r"$f = Resolve-Path FILE; [IO.File]::WriteAllText($f, ([IO.File]::ReadAllText($f) -replace '(?m)^API_KEY=[^\r\n]*', 'API_KEY=new'))"
        } else {
            "sed -i '' 's/^API_KEY=.*/API_KEY=new/' FILE."
        }
    );
    let after = replace(&before, old, new)?;
    save(&path, &after, undo)?;
    let at = before
        .bytes()
        .zip(after.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let at = line(&before, before.floor_char_boundary(at));
    Ok(done(&path, &before, &after, format!("edited at line {at}")))
}

pub fn write(folder: &Path, name: &str, content: &str, undo: &Path) -> Result<Change> {
    let path = locate(folder, name)?;
    ensure!(!path.is_dir(), "This is a folder.");
    // Any file can be replaced, even one that cannot be shown as text.
    let before = read(&path).unwrap_or_default();
    ensure!(
        !content.contains(REDACTED) || before.as_deref().is_some_and(|b| b.contains(REDACTED)),
        "[redacted] hides a secret of the user. Use edit for the other lines."
    );
    let mut after = content.to_owned();
    if !after.is_empty() && !after.ends_with('\n') {
        after.push('\n');
    }
    let verb = if path.exists() { "replaced" } else { "created" };
    save(&path, &after, undo)?;
    let count = after.lines().count();
    let status = format!("{verb} · {count} lines");
    Ok(done(&path, &before.unwrap_or_default(), &after, status))
}

/// Remove kept versions after a month.
pub fn clean(undo: &Path) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    for entry in fs::read_dir(undo).into_iter().flatten().flatten() {
        let time = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok());
        if time.is_some_and(|time| Duration::from_millis(time) + KEEP < now) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

#[test]
fn edits_one_exact_place_and_keeps_the_previous_version() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = crate::platform::canonical(dir.path())?;
    let undo = root.join("undo");
    fs::write(
        root.join("a.py"),
        "def f(a):\r\n    return a\r\n\r\nx = f(1)\r\n",
    )?;
    // Windows gives links only to administrators.
    let name = if cfg!(unix) { "link.py" } else { "a.py" };
    #[cfg(unix)]
    {
        fs::set_permissions(root.join("a.py"), Permissions::from_mode(0o750))?;
        std::os::unix::fs::symlink(root.join("a.py"), root.join(name))?;
    }
    let (rows, result) = edit(
        &root,
        name,
        "def f(a):\n    return a",
        "def f(a):\n    return a + 1",
        &undo,
    )?;
    assert_eq!(result.status, "edited at line 2");
    let path = root.join("a.py");
    assert_eq!(
        rows,
        format!(
            "{}\n  line 2\n-     return a\n+     return a + 1",
            path.display()
        )
    );
    let text = fs::read_to_string(&path)?;
    assert_eq!(text, "def f(a):\r\n    return a + 1\r\n\r\nx = f(1)\r\n");
    #[cfg(unix)]
    {
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o750);
        assert!(fs::symlink_metadata(root.join(name))?.is_symlink());
    }
    let time = fs::read_dir(&undo)?.next().unwrap()?.file_name();
    let previous = kept(&undo, time.to_str().unwrap().parse()?, &path);
    assert!(fs::read_to_string(previous)?.contains("return a\r\n"));
    for (old, new, message) in [
        ("missing", "x", "not in this file"),
        ("  return a + 1\n  x", "y", "not in this file"),
        ("a", "b", "more than one place, at lines 1, 2"),
        ("", "b", "empty"),
        ("f(1)", "f(1)", "the same"),
        ("f(1)", "f(\"[redacted]\")", "hides a secret"),
    ] {
        let error = edit(&root, "a.py", old, new, &undo).unwrap_err();
        assert!(error.to_string().contains(message), "{old}: {error}");
    }
    let error = edit(&root, "a.py", "x  = f(1)\nx = f(1)", "y", &undo).unwrap_err();
    assert!(error.to_string().contains("not in this file"));
    let error = edit(&root, "a.py", "return a + 1\nx = f(1)", "y", &undo).unwrap_err();
    assert!(error.to_string().contains("from line 2:\n    return a + 1"));
    // An error never shows a secret, and it says how to change one.
    fs::write(root.join(".env"), "PORT=1\nAPI_KEY=abcdef123456\nHOST=x\n")?;
    let error = edit(&root, ".env", "PORT=1\nHOST=x", "PORT=2", &undo).unwrap_err();
    let error = error.to_string();
    assert!(error.contains("API_KEY=[redacted]\nHOST=x"), "{error}");
    let error = edit(&root, ".env", "API_KEY=[redacted]", "API_KEY=x", &undo).unwrap_err();
    let with = if cfg!(unix) { "sed -i" } else { "$f = " };
    let words = format!("with run, as in {with}");
    assert!(error.to_string().contains(&words), "{error}");
    assert!(edit(&root, "none.py", "a", "b", &undo).is_err());
    for (bytes, windows) in [
        (&b"Jo\xe3o;1\n"[..], "-Encoding Default"),
        (b"\xe3\0", "text file"),
    ] {
        fs::write(root.join("a.csv"), bytes)?;
        let error = edit(&root, "a.csv", "1", "2", &undo).unwrap_err();
        let words = if cfg!(windows) {
            windows
        } else {
            "not a text file"
        };
        assert!(error.to_string().contains(words), "{error}");
        assert_eq!(fs::read(root.join("a.csv"))?, bytes);
    }
    Ok(())
}

#[test]
fn powershell_can_read_the_accents_of_a_script() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = crate::platform::canonical(dir.path())?;
    let undo = root.join("undo");
    for (name, text, marked) in [
        ("a.ps1", "\"Relatório – Ó\"\n", cfg!(windows)),
        ("b.ps1", "'plain'\n", false),
        ("c.py", "'é'\n", false),
    ] {
        write(&root, name, text, &undo)?;
        edit(&root, name, text.trim_end(), &format!("{text}2"), &undo)?;
        let text = format!("{}{text}2\n", if marked { "\u{feff}" } else { "" });
        assert_eq!(fs::read_to_string(root.join(name))?, text, "{name}");
    }
    Ok(())
}

#[test]
fn an_edit_keeps_the_line_endings_around_it() {
    for (text, old, new, result) in [
        ("a\nb\nc\r\nd\n", "a\nb", "a\nB", "a\nB\nc\r\nd\n"),
        ("a\nb\nc\r\nd\n", "d", "d1\nd2", "a\nb\nc\r\nd1\nd2\n"),
        ("a\nb\nc\r\nd\n", "c", "c1\nc2", "a\nb\nc1\r\nc2\r\nd\n"),
        ("a\r\nb\r\nc", "c", "c1\nc2", "a\r\nb\r\nc1\r\nc2"),
        ("a\r\nb\r\n", "\nb", "\nB\nc", "a\r\nB\r\nc\r\n"),
        ("a\nb", "a\r\nb", "a\r\nc", "a\nc"),
    ] {
        assert_eq!(replace(text, old, new).unwrap(), result, "{text:?} {old:?}");
    }
    // The same passage can be there with both.
    let error = replace("x\ny\n--\nx\r\ny\r\n", "x\ny", "z").unwrap_err();
    assert!(error.to_string().contains("at lines 1, 4"), "{error}");
}

#[test]
fn writes_new_files_anywhere_except_inside_git() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = crate::platform::canonical(dir.path())?;
    let undo = root.join("undo");
    let (rows, result) = write(&root, "src/new/run.sh", "#!/bin/sh\necho hi", &undo)?;
    assert_eq!(result.status, "created · 2 lines");
    assert!(rows.ends_with("  line 1\n+ #!/bin/sh\n+ echo hi"));
    let path = root.join("src/new/run.sh");
    assert_eq!(fs::read_to_string(&path)?, "#!/bin/sh\necho hi\n");
    #[cfg(unix)]
    assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o755);
    assert!(!undo.exists());
    fs::write(root.join("data.bin"), [0, 159, 146])?;
    let mut mode = fs::metadata(root.join("data.bin"))?.permissions();
    mode.set_readonly(true);
    fs::set_permissions(root.join("data.bin"), mode)?;
    let (_, result) = write(&root, "data.bin", "text", &undo)?;
    assert_eq!(result.status, "replaced · 1 lines");
    assert!(
        fs::metadata(root.join("data.bin"))?
            .permissions()
            .readonly()
    );
    assert!(undo.exists());
    let long = "line\n".repeat(900);
    let (rows, _) = write(&root, path.to_str().unwrap(), &long, &undo)?;
    assert!(rows.lines().count() < 210 && rows.ends_with("more lines"));
    fs::create_dir(root.join(".git"))?;
    for (name, content) in [
        (".git/config", "x"),
        ("src/../.GIT/hooks/pre-commit", "x"),
        ("src", "x"),
        ("", "x"),
        ("data.bin/x", "x"),
        ("a.env", "KEY=[redacted]"),
    ] {
        assert!(write(&root, name, content, &undo).is_err(), "{name}");
    }
    let home = crate::platform::canonical(&crate::platform::home().unwrap())?;
    assert_eq!(
        locate(&root, "~/no such/x.txt")?,
        home.join("no such/x.txt")
    );
    let users = home.parent().unwrap().join("nobody here");
    let error = locate(&root, users.join("Desktop/x.txt").to_str().unwrap()).unwrap_err();
    let words = format!("There is no folder {}.", users.display());
    assert!(error.to_string().contains(&words), "{error}");
    let error = error.to_string();
    assert!(error.contains("The home folder is "), "{error}");
    #[cfg(windows)]
    for name in ["nul", "a.txt:b", "COM1.log", "a.", "x /y", "$env:NONE\\x"] {
        assert!(write(&root, name, "x", &undo).is_err(), "{name}");
    }
    #[cfg(windows)]
    assert_eq!(
        locate(&root, "$env:TEMP\\no such\\x.txt")?,
        crate::platform::canonical(&std::env::temp_dir())?.join("no such\\x.txt")
    );
    Ok(())
}

#[test]
fn old_versions_expire() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
    for name in ["1000", &now.to_string(), "notes"] {
        fs::create_dir(dir.path().join(name))?;
    }
    clean(dir.path());
    assert!(!dir.path().join("1000").exists());
    assert_eq!(fs::read_dir(dir.path())?.count(), 2);
    Ok(())
}

#[test]
fn both_sides_of_the_diff_are_filtered_before_comparison() {
    let rows = diff(
        "API_KEY=oldSyntheticMarker123\ncount=1",
        "API_KEY=newSyntheticMarker456\ncount=2",
    );
    assert!(!rows.contains("SyntheticMarker"));
    assert!(rows.contains("- count=1") && rows.contains("+ count=2"));
    assert!(
        diff(
            "API_KEY=oldSyntheticMarker123",
            "API_KEY=newSyntheticMarker456"
        )
        .contains(REDACTED)
    );
}
