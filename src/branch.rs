//! Create a local ref at HEAD without checking out files or contacting a remote.
use anyhow::{Context, Result, ensure};
use std::{path::Path, process::Command};

pub fn name(text: &str) -> Result<Option<String>> {
    let line = text.trim().trim_end_matches(['.', '?', '!']);
    let mut lower = line.to_ascii_lowercase();
    for prefix in ["kepler, ", "please ", "por favor, ", "can you ", "pode "] {
        if let Some(tail) = lower.strip_prefix(prefix) {
            lower = tail.to_owned();
        }
    }
    let Some(rest) = [
        "create a git branch ",
        "create git branch ",
        "create a branch ",
        "create branch ",
        "crie uma branch ",
        "crie a branch ",
        "criar uma branch ",
        "criar branch ",
        "crie branch ",
    ]
    .iter()
    .find_map(|s| lower.strip_prefix(s)) else {
        return Ok(None);
    };
    let rest = ["named ", "called ", "chamada ", "com o nome "]
        .iter()
        .find_map(|s| rest.strip_prefix(s))
        .unwrap_or(rest);
    let name = line[line.len() - rest.len()..].trim_matches(['`', '"', '\'']);
    validate(name)?;
    Ok(Some(name.to_owned()))
}

fn validate(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 200
            && !name.starts_with('-')
            && !name.eq_ignore_ascii_case("HEAD")
            && !name.contains("..")
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_/.".contains(&c))
            && name.split('/').all(|s| !s.is_empty()
                && !s.starts_with('.')
                && !s.ends_with('.')
                && !s.ends_with(".lock")),
        "Use one branch name such as demo/review."
    );
    Ok(())
}

pub fn repository(folder: &Path) -> Result<std::path::PathBuf> {
    let root = crate::platform::canonical(folder).context("Select a repository folder.")?;
    ensure!(
        root.join(".git").try_exists()?,
        "Select the repository root containing .git."
    );
    Ok(root)
}

/// Git with no configuration or hooks from outside the repository.
#[cfg(unix)]
fn git(root: &Path) -> Result<Command> {
    let mut command = Command::new("/usr/bin/git");
    command
        .current_dir(root)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "core.hooksPath=/dev/null"]);
    Ok(command)
}

#[cfg(windows)]
fn git(root: &Path) -> Result<Command> {
    use std::os::windows::process::CommandExt;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let standard =
        std::env::var_os("ProgramFiles").map(|dir| std::path::PathBuf::from(dir).join(r"Git\cmd"));
    // Absolute folders only, so a git.exe inside the repository is never picked up.
    let folder = std::env::split_paths(&path)
        .chain(standard)
        .find(|dir| dir.is_absolute() && dir.join("git.exe").is_file())
        .context("Install Git for Windows to work with branches.")?;
    let mut command = Command::new(folder.join("git.exe"));
    command
        .current_dir(root)
        .env_clear()
        .env("PATH", &folder)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "NUL")
        .args(["-c", "core.hooksPath=NUL"])
        .creation_flags(crate::platform::NO_WINDOW);
    for name in ["SystemRoot", "TEMP", "TMP", "USERPROFILE"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    Ok(command)
}

/// Git for Windows prints the root with forward slashes.
fn is_root(shown: &str, root: &Path) -> bool {
    if cfg!(windows) {
        crate::platform::canonical(Path::new(shown)).is_ok_and(|path| path == root)
    } else {
        shown == root.to_string_lossy()
    }
}

pub fn create(folder: &Path, name: &str) -> Result<String> {
    validate(name)?;
    let root = repository(folder)?;
    let run = |args: &[&str]| -> Result<std::process::Output> {
        Ok(git(&root)?
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["--no-pager", "-c", "core.fsmonitor=false"])
            .args(args)
            .output()?)
    };
    let top = run(&["rev-parse", "--show-toplevel"])?;
    ensure!(
        top.status.success() && is_root(String::from_utf8_lossy(&top.stdout).trim_end(), &root),
        "Select the Git working tree root."
    );
    let head = run(&["rev-parse", "--verify", "HEAD"])?;
    ensure!(
        head.status.success(),
        "The repository needs a first commit."
    );
    let hash = std::str::from_utf8(&head.stdout)?.trim();
    ensure!(
        [40, 64].contains(&hash.len()) && hash.bytes().all(|c| c.is_ascii_hexdigit()),
        "Invalid Git commit."
    );
    let result = run(&["branch", "--no-track", name, hash])?;
    ensure!(
        result.status.success(),
        "Could not create the branch. Check for an existing name or a read-only repository."
    );
    Ok(format!(
        "Created local branch `{name}` at `{}`. Your checkout is unchanged.",
        &hash[..8]
    ))
}

#[test]
fn creates_only_a_new_local_branch() -> Result<()> {
    assert_eq!(
        name("Kepler, crie uma branch chamada Demo/One")?.as_deref(),
        Some("Demo/One")
    );
    for input in [
        "create branch --force",
        "create branch ../main",
        "crie branch a;date",
        "create a branch demo && push",
    ] {
        assert!(name(input).is_err());
    }
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    assert!(create(root, "demo").is_err());
    init_test_repo(root);
    let git = |args: &[&str]| test_git(root, args);
    create(root, "Demo/One")?;
    assert!(create(root, "Demo/One").is_err());
    assert_eq!(git(&["branch", "--show-current"]).stdout, b"main\n");
    assert_eq!(
        git(&["rev-parse", "Demo/One"]).stdout,
        git(&["rev-parse", "HEAD"]).stdout
    );
    Ok(())
}

#[cfg(test)]
pub fn test_git(root: &Path, args: &[&str]) -> std::process::Output {
    git(root)
        .unwrap()
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap()
}

#[cfg(test)]
pub fn init_test_repo(root: &Path) {
    let git = |args: &[&str]| test_git(root, args);
    assert!(git(&["init", "-b", "main"]).status.success());
    assert!(create(root, "demo").is_err());
    assert!(
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "fixture"
        ])
        .status
        .success()
    );
}
