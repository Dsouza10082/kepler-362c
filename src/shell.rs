//! Any command the user typed or approved, run in a chosen folder by zsh on macOS and by
//! Windows PowerShell on Windows.
use anyhow::{Context, Result, ensure};
use regex::Regex;
use std::{
    collections::VecDeque,
    io::Read,
    path::Path,
    process::Stdio,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[cfg(unix)]
use unix::{Group, shell, terminal};
#[cfg(unix)]
pub use unix::{known, prepare};
#[cfg(windows)]
use windows::{Group, shell, terminal};
#[cfg(windows)]
pub use windows::{known, prepare};

// Stay below the runtime's ten minute limit so a slow command still reports its output.
const LIMIT: Duration = Duration::from_secs(540);
const HEAD: usize = 8 * 1024;
const TAIL: usize = 16 * 1024;
/// Shared by the Stop button and the command it controls.
#[derive(Clone, Default)]
pub struct Stop(Arc<AtomicBool>);

impl Stop {
    pub fn request(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn requested(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shell {
    pub command: String,
    pub terminal: bool,
    /// Typed after /run. Text extracted from a sentence is shown for review first.
    pub direct: bool,
}

impl Shell {
    pub fn execute(&self, folder: Option<&Path>, stop: &Stop) -> Result<String> {
        let home = dirs::home_dir().context("No home folder.")?;
        let folder = folder.unwrap_or(&home);
        if self.terminal {
            terminal(&self.command, folder)
        } else {
            run(&self.command, folder, stop)
        }
    }
}

fn hidden(c: char) -> bool {
    (c.is_control() && !matches!(c, '\n' | '\t'))
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

/// Control and direction characters could make a proposed command look like another one.
pub fn visible(text: &str) -> bool {
    !text.contains(hidden)
}

/// Text for the review card, with characters that would not show written as codes.
pub fn reveal(text: &str) -> String {
    text.chars()
        .map(|c| {
            if hidden(c) {
                format!("⟨U+{:04X}⟩", u32::from(c))
            } else {
                c.to_string()
            }
        })
        .collect()
}

#[derive(Default)]
struct Output {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    skipped: usize,
}

impl Output {
    fn push(&mut self, bytes: &[u8]) {
        let first = bytes.len().min(HEAD - self.head.len());
        self.head.extend_from_slice(&bytes[..first]);
        self.tail.extend(&bytes[first..]);
        let extra = self.tail.len().saturating_sub(TAIL);
        self.tail.drain(..extra);
        self.skipped += extra;
    }

    fn text(&self) -> String {
        static ANSI: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])")
                .unwrap()
        });
        let tail: Vec<u8> = self.tail.iter().copied().collect();
        let raw = if self.skipped == 0 {
            String::from_utf8_lossy(&[self.head.as_slice(), &tail].concat()).into_owned()
        } else {
            format!(
                "{}\n[… {} bytes omitted …]\n{}",
                String::from_utf8_lossy(&self.head),
                self.skipped,
                String::from_utf8_lossy(&tail)
            )
        };
        ANSI.replace_all(&raw, "")
            .lines()
            .map(|line| {
                // A progress bar redraws its line. Keep only the last state.
                line.trim_end_matches('\r')
                    .rsplit('\r')
                    .next()
                    .unwrap_or_default()
                    .chars()
                    .filter(|c| !c.is_control() || *c == '\t')
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end()
            .to_owned()
    }
}

pub fn run(command: &str, folder: &Path, stop: &Stop) -> Result<String> {
    run_for(command, folder, stop, LIMIT)
}

fn run_for(command: &str, folder: &Path, stop: &Stop, limit: Duration) -> Result<String> {
    ensure!(!command.trim().is_empty(), "Enter a command.");
    ensure!(folder.is_dir(), "The working folder is unavailable.");
    let (mut reader, writer) = std::io::pipe()?;
    let mut process = shell(command);
    process
        .current_dir(folder)
        .env_remove("KEPLER_API_KEY")
        .envs([
            ("TERM", "dumb"),
            ("NO_COLOR", "1"),
            ("PAGER", "cat"),
            ("GIT_PAGER", "cat"),
            ("GIT_TERMINAL_PROMPT", "0"),
        ])
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    let mut child = process.spawn().context("Could not start the shell.")?;
    let group = Group::new(&child);
    // The command holds the writing end of the pipe.
    drop(process);
    let output = Arc::new(Mutex::new(Output::default()));
    let (done, finished) = mpsc::channel();
    let sink = output.clone();
    thread::spawn(move || {
        let mut buffer = [0; 8192];
        while let Ok(n @ 1..) = reader.read(&mut buffer) {
            sink.lock().unwrap().push(&buffer[..n]);
        }
        let _ = done.send(());
    });
    let started = Instant::now();
    let mut ended = None;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if stop.requested() {
            ended = Some("stopped");
        } else if started.elapsed() >= limit {
            ended = Some("time limit reached");
        }
        if ended.is_some() {
            break group.end(&mut child)?;
        }
        thread::sleep(Duration::from_millis(20));
    };
    // A server left in the background keeps the pipe open. Do not wait for it.
    let _ = finished.recv_timeout(Duration::from_millis(600));
    let text = output.lock().unwrap().text();
    let result = match (ended, status.code()) {
        (Some(reason), _) => reason.to_owned(),
        (None, Some(code)) => format!("exit {code}"),
        (None, None) => "ended by a signal".to_owned(),
    };
    let time = started.elapsed().as_secs_f32();
    let gap = if text.is_empty() { "" } else { "\n\n" };
    Ok(format!("{text}{gap}[{result} · {time:.1}s]"))
}

#[cfg(unix)]
mod unix {
    use super::{Stop, run};
    use anyhow::{Context, Result, ensure};
    use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
    use std::{
        ffi::{OsStr, OsString},
        io::Read,
        os::unix::{ffi::OsStrExt, process::CommandExt},
        path::Path,
        process::{Child, Command, ExitStatus, Stdio},
        sync::{OnceLock, mpsc},
        thread,
        time::{Duration, Instant},
    };

    /// Time for the processes to clean up after Stop.
    const GRACE: Duration = Duration::from_secs(2);

    pub struct Group(Pid);

    impl Group {
        pub fn new(child: &Child) -> Self {
            Self(Pid::from_child(child))
        }

        pub fn end(&self, child: &mut Child) -> Result<ExitStatus> {
            let group = self.0;
            let _ = kill_process_group(group, Signal::TERM);
            let grace = Instant::now();
            // The shell often ends first. Wait for the programs it started as well.
            loop {
                child.try_wait()?;
                if test_kill_process_group(group).is_err() || grace.elapsed() >= GRACE {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }
            let _ = kill_process_group(group, Signal::KILL);
            Ok(child.wait()?)
        }
    }

    type Environment = Vec<(OsString, OsString)>;
    static ENVIRONMENT: OnceLock<Option<Environment>> = OnceLock::new();

    /// Read the environment of a Terminal window once, away from the UI thread. An app
    /// opened from Finder has a short PATH, and a login shell alone skips .zshrc.
    pub fn prepare() {
        ENVIRONMENT.get_or_init(capture);
    }

    fn capture() -> Option<Environment> {
        const END: &[u8] = b"KEPLER-END\0";
        let (mut reader, writer) = std::io::pipe().ok()?;
        let mut child = Command::new("/bin/zsh")
            .args([
                "-l",
                "-i",
                "-c",
                r"printf '\0KEPLER-START\0'; /usr/bin/env -0; printf 'KEPLER-END\0'",
            ])
            .current_dir(dirs::home_dir()?)
            .stdin(Stdio::null())
            .stdout(writer)
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .ok()?;
        let group = Pid::from_child(&child);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let (mut data, mut buffer) = (vec![], [0; 8192]);
            // A helper started by .zshrc can hold the pipe open, so stop at the end mark.
            while !data.ends_with(END) {
                match reader.read(&mut buffer) {
                    Ok(n @ 1..) => data.extend_from_slice(&buffer[..n]),
                    _ => return,
                }
            }
            let _ = tx.send(data);
        });
        let data = rx.recv_timeout(Duration::from_secs(4)).ok();
        if data.is_none() {
            let _ = kill_process_group(group, Signal::KILL);
        }
        thread::spawn(move || child.wait());
        environment(&data?)
    }

    fn environment(data: &[u8]) -> Option<Environment> {
        let mut items = data.split(|b| *b == 0);
        items.find(|item| *item == b"KEPLER-START")?;
        let list: Environment = items
            .take_while(|item| *item != b"KEPLER-END")
            .filter_map(|item| {
                let at = item.iter().position(|b| *b == b'=')?;
                let (name, value) = (&item[..at], &item[at + 1..]);
                // These describe the capturing shell, not the command that will run.
                let skip: [&[u8]; 5] = [b"PWD", b"OLDPWD", b"SHLVL", b"_", b"KEPLER_API_KEY"];
                (!name.is_empty() && !skip.contains(&name)).then(|| {
                    (
                        OsStr::from_bytes(name).to_owned(),
                        OsStr::from_bytes(value).to_owned(),
                    )
                })
            })
            .collect();
        list.iter().any(|(name, _)| name == "PATH").then_some(list)
    }

    pub fn shell(command: &str) -> Command {
        let mut shell = Command::new("/bin/zsh");
        // A group of its own lets Stop reach every process the command started.
        shell.process_group(0);
        match ENVIRONMENT.get_or_init(capture) {
            // Another login shell would run .zprofile again and reorder PATH.
            Some(list) => shell
                .args(["-c", "--", command])
                .env_clear()
                .envs(list.iter().map(|(name, value)| (name, value))),
            None => shell.args(["-l", "-c", "--", command]),
        };
        shell
    }

    /// Tell “run cargo test” from “run the tests” without starting a shell.
    pub fn known(word: &str) -> bool {
        const BUILTINS: &[&str] = &["cd", "echo", "export", "printf", "source", "type", "ulimit"];
        if ["/", "./", "../", "~/"].iter().any(|p| word.starts_with(p)) || BUILTINS.contains(&word)
        {
            return true;
        }
        // `test` is a real utility, but in a sentence it is nearly always the noun.
        if word.is_empty() || word == "test" || word.contains('/') {
            return false;
        }
        let path = ENVIRONMENT
            .get()
            .and_then(Option::as_ref)
            .and_then(|list| list.iter().find(|(name, _)| name == "PATH"))
            .map(|(_, path)| path.clone())
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default();
        let home = dirs::home_dir().unwrap_or_default();
        std::env::split_paths(&path)
            .chain(
                [
                    "/usr/bin",
                    "/bin",
                    "/usr/sbin",
                    "/sbin",
                    "/opt/homebrew/bin",
                    "/usr/local/bin",
                ]
                .map(Into::into),
            )
            .chain([home.join(".cargo/bin"), home.join(".local/bin")])
            .any(|dir| dir.join(word).is_file())
    }

    fn quote(text: &str) -> String {
        format!("'{}'", text.replace('\'', r"'\''"))
    }

    /// One group, so nothing runs elsewhere when the folder cannot be opened, and a
    /// program that reads input never receives the next line of the command.
    fn script(command: &str, folder: &str) -> String {
        format!("cd {} && {{\n{command}\n}}", quote(folder))
    }

    pub fn terminal(command: &str, folder: &Path) -> Result<String> {
        ensure!(folder.is_dir(), "The working folder is unavailable.");
        let folder = folder.to_str().context("Unsupported folder name.")?;
        // The command is an argument of a fixed script, never part of the AppleScript source.
        let output = Command::new("/usr/bin/osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "tell application id \"com.apple.Terminal\"",
                "-e",
                "do script (item 1 of argv)",
                "-e",
                "activate",
                "-e",
                "end tell",
                "-e",
                "end run",
            ])
            .arg(script(command, folder))
            .env_remove("KEPLER_API_KEY")
            .output()?;
        ensure!(
            output.status.success(),
            "macOS could not start this command in Terminal. Check Privacy & Security → Automation, or ask for the result in Talk."
        );
        Ok(format!("Sent to a new Terminal window.\n$ {command}"))
    }

    #[test]
    fn commands_get_the_terminal_environment_without_the_key() -> Result<()> {
        let data = b"welcome\n\0KEPLER-START\0PATH=/one:/two\0NOTE=a\nb=c\0PWD=/x\0KEPLER_API_KEY=k\0KEPLER-END\0";
        let list = environment(data).unwrap();
        assert_eq!(
            list,
            [("PATH", "/one:/two"), ("NOTE", "a\nb=c")].map(|(a, b)| (a.into(), b.into()))
        );
        assert!(environment(b"no marks").is_none());
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let text = run("pwd; echo \"key=$KEPLER_API_KEY\"", &root, &Stop::default())?;
        assert!(
            text.starts_with(&format!("{}\nkey=\n", root.display())),
            "{text}"
        );
        Ok(())
    }

    #[test]
    fn terminal_commands_stay_in_the_folder() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let folder = dir.path().join("it's here");
        std::fs::create_dir(&folder)?;
        let command = "pwd # note\ntouch made";
        let good = script(command, folder.to_str().unwrap());
        let bad = script(command, "/missing/folder");
        let text = run(&good, dir.path(), &Stop::default())?;
        assert!(text.contains("it's here\n") && folder.join("made").exists());
        assert!(!run(&bad, dir.path(), &Stop::default())?.contains("[exit 0"));
        assert!(!dir.path().join("made").exists());
        assert!(terminal("true", &dir.path().join("gone")).is_err());
        Ok(())
    }
}

#[cfg(windows)]
mod windows {
    use crate::platform::{NO_WINDOW, encoded, powershell};
    use anyhow::{Context, Result, ensure};
    use std::{
        os::windows::process::CommandExt,
        path::Path,
        process::{Child, Command, ExitStatus},
    };

    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    const SCRIPT: &str = "KEPLER_SCRIPT";
    /// Plain UTF-8 text in the output, and in the files written with `>`.
    const PRELUDE: &str = "$ProgressPreference='SilentlyContinue'; \
        $PSDefaultParameterValues['Out-File:Encoding']='utf8'; \
        [Console]::OutputEncoding=[Text.Encoding]::UTF8; $OutputEncoding=[Text.Encoding]::UTF8";
    /// Report the exit status of the last program instead of PowerShell's 0 or 1.
    const EPILOGUE: &str = "if (-not $?) { if ($LASTEXITCODE) { exit $LASTEXITCODE }; exit 1 }";

    pub struct Group(Option<kepler_win::Job>);

    impl Group {
        pub fn new(child: &Child) -> Self {
            Self(kepler_win::Job::new(child).ok())
        }

        /// Windows has no signal that asks hidden console programs to end.
        pub fn end(&self, child: &mut Child) -> Result<ExitStatus> {
            match &self.0 {
                Some(job) => job.terminate(),
                None => child.kill()?,
            }
            Ok(child.wait()?)
        }
    }

    /// A Windows app already has the user's environment.
    pub fn prepare() {}

    pub fn shell(command: &str) -> Command {
        let mut shell = Command::new(powershell());
        // With -EncodedCommand, redirected errors come back as XML. A variable also
        // needs no quoting, and the script removes it before the command starts.
        let script = format!("Remove-Item Env:{SCRIPT}\n{PRELUDE}\n{command}\n{EPILOGUE}");
        shell
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!("Invoke-Expression $env:{SCRIPT}"))
            .env(SCRIPT, script)
            .creation_flags(NO_WINDOW);
        shell
    }

    /// Tell “run cargo test” from “run the tests” without starting a shell.
    pub fn known(word: &str) -> bool {
        const BUILTINS: &[&str] = &[
            "cat", "cd", "cls", "copy", "cp", "curl", "date", "del", "dir", "echo", "erase",
            "kill", "ls", "md", "mkdir", "move", "mv", "ps", "pwd", "rd", "ren", "rm", "rmdir",
            "set", "sleep", "type", "wget",
        ];
        const VERBS: &[&str] = &[
            "add", "clear", "convert", "copy", "export", "find", "format", "get", "import",
            "invoke", "measure", "move", "new", "out", "remove", "rename", "resolve", "select",
            "set", "sort", "start", "stop", "test", "where", "write",
        ];
        let bytes = word.as_bytes();
        let drive = bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        let lower = word.to_ascii_lowercase();
        if drive
            || [".\\", "..\\", "~\\", "./", "../", "~/"]
                .iter()
                .any(|p| word.starts_with(p))
            || BUILTINS.contains(&lower.as_str())
            || lower
                .split_once('-')
                .is_some_and(|(verb, noun)| VERBS.contains(&verb) && !noun.is_empty())
        {
            return true;
        }
        // `test` in a sentence is nearly always the noun.
        if word.is_empty() || lower == "test" || word.contains(['/', '\\']) {
            return false;
        }
        let path = std::env::var_os("PATH").unwrap_or_default();
        let home = dirs::home_dir().unwrap_or_default();
        std::env::split_paths(&path)
            .chain([home.join(r".cargo\bin")])
            .filter(|dir| dir.is_absolute())
            .any(|dir| {
                ["", ".exe", ".cmd", ".bat", ".com", ".ps1"]
                    .iter()
                    .filter(|end| !end.is_empty() || Path::new(word).extension().is_some())
                    .any(|end| dir.join(format!("{word}{end}")).is_file())
            })
    }

    pub fn terminal(command: &str, folder: &Path) -> Result<String> {
        ensure!(folder.is_dir(), "The working folder is unavailable.");
        Command::new(powershell())
            .args([
                "-NoProfile",
                "-NoExit",
                "-EncodedCommand",
                &encoded(command),
            ])
            .current_dir(folder)
            .env_remove("KEPLER_API_KEY")
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .context("Windows could not open a Terminal window.")?;
        Ok(format!("Sent to a new Terminal window.\n$ {command}"))
    }
}

#[cfg(unix)]
#[test]
fn runs_shell_syntax_and_reports_failures() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let stop = Stop::default();
    let text = run(
        "printf 'b\\na\\n' > list.txt && sort list.txt | tr a-z A-Z; echo problem >&2; exit 3",
        dir.path(),
        &stop,
    )?;
    assert!(text.starts_with("A\nB\nproblem\n\n[exit 3"), "{text}");
    assert!(dir.path().join("list.txt").is_file());
    let text = run(
        "printf '\\033[31mred\\033[0m 10%%\\r100%%\\n'",
        dir.path(),
        &stop,
    )?;
    assert!(text.starts_with("100%\n"), "{text}");
    assert!(run("true", dir.path(), &stop)?.starts_with("[exit 0"));
    assert!(run("echo 👩‍💻", dir.path(), &stop)?.starts_with("👩‍💻"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn stops_the_whole_group_and_bounds_time_and_output() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let stop = Stop::default();
    let button = stop.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(400));
        button.request();
    });
    let started = Instant::now();
    let text = run("(sleep 2; touch late) & sleep 30", dir.path(), &stop)?;
    assert!(text.contains("[stopped") && started.elapsed() < Duration::from_secs(10));
    thread::sleep(Duration::from_secs(2));
    assert!(!dir.path().join("late").exists());
    let idle = Stop::default();
    let text = run_for("sleep 30", dir.path(), &idle, Duration::from_millis(500))?;
    assert!(text.contains("time limit reached"), "{text}");
    let text = run("yes line | head -n 50000; echo end", dir.path(), &idle)?;
    assert!(text.len() < 32 * 1024 && text.contains("bytes omitted") && text.contains("\nend\n"));
    Ok(())
}

#[cfg(unix)]
#[test]
fn stop_lets_programs_clean_up_after_the_shell_ends() -> Result<()> {
    let dir = tempfile::tempdir()?;
    std::fs::write(
        dir.path().join("job.sh"),
        "trap 'sleep 0.3; touch clean; exit' TERM\ntouch ready\nwhile :; do sleep 0.05; done\n",
    )?;
    let stop = Stop::default();
    let (button, ready) = (stop.clone(), dir.path().join("ready"));
    thread::spawn(move || {
        while !ready.exists() {
            thread::sleep(Duration::from_millis(20));
        }
        button.request();
    });
    let limit = Duration::from_secs(20);
    let text = run_for(
        "/bin/bash job.sh | cat; echo after",
        dir.path(),
        &stop,
        limit,
    )?;
    assert!(text.contains("[stopped"), "{text}");
    assert!(dir.path().join("clean").exists());
    Ok(())
}

#[cfg(windows)]
#[test]
fn runs_powershell_and_reports_failures() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let stop = Stop::default();
    let text = run(
        "'b','a' | Sort-Object | Set-Content list.txt; Get-Content list.txt; cmd /c exit 3",
        dir.path(),
        &stop,
    )?;
    assert!(text.starts_with("a\nb\n\n[exit 3"), "{text}");
    assert!(dir.path().join("list.txt").is_file());
    assert!(run("$null", dir.path(), &stop)?.starts_with("[exit 0"));
    assert!(run("exit 7", dir.path(), &stop)?.starts_with("[exit 7"));
    let text = run("Get-Content missing.txt", dir.path(), &stop)?;
    assert!(
        text.contains("missing.txt") && text.contains("[exit 1"),
        "{text}"
    );
    assert!(!text.contains("CLIXML"), "{text}");
    let text = run(
        "echo 'résumé \"x\"' > out.txt; Get-Content -Encoding UTF8 out.txt",
        dir.path(),
        &stop,
    )?;
    assert!(
        text.starts_with("résumé x") || text.starts_with("résumé \"x\""),
        "{text}"
    );
    let text = run("\"key=$env:KEPLER_API_KEY\"", dir.path(), &stop)?;
    assert!(text.starts_with("key=\n"), "{text}");
    Ok(())
}

#[cfg(windows)]
#[test]
fn stop_ends_every_process_and_bounds_time_and_output() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let stop = Stop::default();
    let button = stop.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_secs(3));
        button.request();
    });
    let started = Instant::now();
    // The child of the shell must end with it.
    let text = run(
        "Start-Process -NoNewWindow powershell '-NoProfile -Command Start-Sleep 6; New-Item late'; Start-Sleep 30",
        dir.path(),
        &stop,
    )?;
    assert!(
        text.contains("[stopped") && started.elapsed() < Duration::from_secs(15),
        "{text}"
    );
    thread::sleep(Duration::from_secs(8));
    assert!(!dir.path().join("late").exists());
    let idle = Stop::default();
    let text = run_for(
        "Start-Sleep 30",
        dir.path(),
        &idle,
        Duration::from_millis(500),
    )?;
    assert!(text.contains("time limit reached"), "{text}");
    let text = run(
        "1..50000 | ForEach-Object { 'line' }; 'end'",
        dir.path(),
        &idle,
    )?;
    assert!(text.len() < 32 * 1024 && text.contains("bytes omitted") && text.contains("\nend\n"));
    Ok(())
}
