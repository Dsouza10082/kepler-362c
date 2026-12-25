//! Commands on macOS. zsh runs them, or bash when only that can read them.
use super::{assess, blank, reveal};
use anyhow::Result;
use regex::Regex;
use rustix::{
    io::Errno,
    process::{Pid, Signal, kill_process_group, test_kill_process_group},
};
use std::{
    collections::VecDeque,
    ffi::{OsStr, OsString},
    fs,
    io::Read,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::PermissionsExt,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{LazyLock, OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

/// Time for the processes to clean up after Stop.
const GRACE: Duration = Duration::from_secs(2);

/// The shell and every process that it started.
pub struct Group(Pid);

impl Group {
    pub fn new(child: &Child) -> Self {
        Self(Pid::from_child(child))
    }

    /// End all of them. The answer says whether a part that runs as administrator goes on.
    pub fn end(&self, child: &mut Child) -> Result<(ExitStatus, bool)> {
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
        let status = child.wait()?;
        // Only the administrator can end a program that sudo started. The answer is the same
        // for a moment after any program ended.
        let runs = || test_kill_process_group(group) == Err(Errno::PERM);
        let administrator = runs() && {
            thread::sleep(Duration::from_millis(200));
            runs()
        };
        Ok((status, administrator))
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
        .current_dir(crate::platform::home()?)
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

/// With `--emulate sh` and these options zsh reads most of what models write for bash. The
/// folder survives to the next command. `. .env` reads the file of this folder, also when a folder
/// in PATH has one.
///
/// In zsh only the last program of `cd app && npm install && npm start &` goes to the background.
/// That shows an install that fails, and `kill $!` ends the server. But the shell itself moves to
/// the folder, so a `cd` after such a program can also start from the folder before.
const ZSH: &str = r#"setopt no_nomatch bsd_echo bash_rematch no_sh_glob no_ignore_braces
HOSTNAME=${HOSTNAME:-$HOST} KEPLER_JOB=$! KEPLER_FROM=$PWD
trap 'print -rn -- "$PWD" > "$KEPLER_HELP/folder"' EXIT
alias .=source
cd() {
  local job=$! from=$PWD
  if [[ $# = 1 && $1 != /* && ! -d $1 && $job != "$KEPLER_JOB" && -d $KEPLER_FROM/$1 ]]; then
    from=$KEPLER_FROM
    builtin cd "$from/$1" || return
  else
    builtin cd "$@" || return
  fi
  KEPLER_JOB=$job KEPLER_FROM=$from
}
shopt() {
  local on=setopt name
  for name in "$@"; do
    case $name in
      -u) on=unsetopt ;;
      nullglob) $on null_glob ;;
      dotglob) $on glob_dots ;;
      nocaseglob) $on no_case_glob ;;
      extglob) $on ksh_glob ;;
      globstar) $on glob_star_short ;;
    esac
  done
}
"#;

/// The same for bash, where the functions below run in a zsh of their own. Their text is in a
/// variable, so a program in the background can still use them after the command ended.
const BASH: &str = r#"trap 'printf %s "$PWD" > "$KEPLER_HELP/folder"' EXIT
shopt -u sourcepath
rm() { /bin/zsh -f -c "$KEPLER_TOOLS" kepler rm "$@"; }
unlink() { rm "$@"; }
mv() { /bin/zsh -f -c "$KEPLER_TOOLS" kepler mv "$@"; }
cp() { /bin/zsh -f -c "$KEPLER_TOOLS" kepler cp "$@"; }
open() { /bin/zsh -f -c "$KEPLER_TOOLS" kepler open "$@"; }
terminal() { /bin/zsh -f -c "$KEPLER_TOOLS" kepler terminal "$@"; }
sudo() { command sudo -A "$@"; }
"#;

const RUN: &str = r#"KEPLER_RUN=$1 KEPLER_TOOLS=$2
shift 2
eval "$KEPLER_RUN"
"#;

/// `rm` uses the Trash, `mv` and `cp` keep a file that they replace, `sudo` asks for the password
/// in a macOS dialog, `terminal` opens a window, and apps start without the variables that are
/// only for commands here.
const TOOLS: &str = r#"kepler_trash() {
  if [[ -x /usr/bin/trash ]]; then /usr/bin/trash "$@"; return; fi
  /usr/bin/osascript -l JavaScript -e 'ObjC.import("Foundation"); function run(list) { for (const path of list) { const error = Ref(); if (!$.NSFileManager.defaultManager.trashItemAtURLResultingItemURLError($.NSURL.fileURLWithPath(path), null, error)) throw new Error(ObjC.unwrap(error[0].localizedDescription)); } }' "$@" > /dev/null
}
rm() {
  emulate -L zsh
  local force= deep= code=0 item place
  local -a keep gone
  while [[ $1 == -?* ]]; do
    case $1 in
      --) shift; break ;;
      --force) force=1 ;;
      --recursive) deep=1 ;;
      --*) ;;
      *) [[ $1 == *f* ]] && force=1; [[ $1 == *[rRd]* ]] && deep=1 ;;
    esac
    shift
  done
  for item in "$@"; do
    while [[ $item == ?*/ ]]; do item=${item%/}; done
    if [[ ! -e $item && ! -L $item ]]; then
      [[ -n $force ]] || { print -ru2 -- "rm: $item: No such file or directory"; code=1; }
      continue
    elif [[ -d $item && ! -L $item && -z $deep ]]; then
      print -ru2 -- "rm: $item: is a directory"; code=1
      continue
    fi
    [[ $item == -* ]] && item=./$item
    place=${item:a}; place=${place:h}; place=${place:A}/
    case $place in
      /private/tmp/*|/private/var/folders/*) gone+=("$item") ;;
      *) keep+=("$item") ;;
    esac
  done
  (( $#gone )) && { command rm -rf -- "${gone[@]}" || code=1; }
  if (( $#keep )); then
    # The caller must not take this for a permanent deletion.
    if kepler_trash "${keep[@]}"; then print -ru2 -- "rm: moved to the Trash: ${(j:, :)keep[1,5]}${keep[6]:+ and $(( $#keep - 5 )) more}"
    else code=1; fi
  fi
  return $code
}
unlink() { rm "$@"; }
kepler_keep() {
  emulate -L zsh
  zmodload zsh/datetime
  local item target place copy flags=1 at=0 stamp=${$(( EPOCHREALTIME * 1000 ))%.*}
  local -a files names
  for item in "$@"; do
    if [[ -n $flags && $item == -- ]]; then flags=
    elif [[ -n $flags && $item == -?* ]]; then [[ $item == -*n* ]] && return 0
    else
      while [[ $item == ?*/ ]]; do item=${item%/}; done
      files+=("$item") names+=("${item:t}")
    fi
  done
  (( $#files > 1 )) || return 0
  target=$files[-1] names[-1]=()
  for item in "${(@)files[1,-2]}"; do
    (( ++at ))
    place=$target
    if [[ -d $target ]]; then
      place=$target/${item:t}
      # Another file with this name follows, and it takes the same place.
      (( ${names[(Ie)${item:t}]} > at )) && place=$item
    fi
    [[ -f $place && -e $item && ( $place == $item || ! $place -ef $item ) ]] || continue
    place=${place:A}
    case $place in /private/tmp/*|/private/var/folders/*) continue ;; esac
    copy=$KEPLER_UNDO/$stamp$place
    /bin/mkdir -p -m 700 "$KEPLER_UNDO" && /bin/mkdir -p "${copy:h}" || return 1
    /bin/cp -pc "$place" "$copy" 2> /dev/null || /bin/cp -p "$place" "$copy" || return 1
  done
}
mv() { kepler_keep "$@" && command mv "$@"; }
cp() { kepler_keep "$@" && command cp "$@"; }
sudo() { command sudo -A "$@"; }
open() {
  /usr/bin/env -u TERM -u NO_COLOR -u PAGER -u GIT_PAGER -u GIT_EDITOR -u GIT_TERMINAL_PROMPT -u NONINTERACTIVE -u npm_config_yes -u SUDO_ASKPASS -u KEPLER_COMMAND -u KEPLER_HELP -u KEPLER_UNDO /usr/bin/open "$@"
}
terminal() {
  emulate -L zsh
  /usr/bin/osascript -e 'on run argv' -e 'tell application id "com.apple.Terminal"' -e 'do script (item 1 of argv)' -e 'activate' -e 'end tell' -e 'end run' "cd ${(q)PWD} && {
$*
}" > /dev/null && print -r -- "Opened in a new Terminal window. Only the user sees its output."
}
"#;

/// `sudo -A` runs this to read the password. It goes to sudo only, never to the model.
const ASKPASS: &str = r#"#!/bin/sh
exec /usr/bin/osascript \
  -e 'on run argv' \
  -e 'activate' \
  -e 'display dialog "Kepler wants to run this command as administrator. Enter the password of this Mac to allow it." & return & return & (item 1 of argv) with title "Kepler-362c" default answer "" with hidden answer buttons {"Cancel", "Allow"} default button "Allow" cancel button "Cancel"' \
  -e 'text returned of result' \
  -e 'end run' "$KEPLER_COMMAND"
"#;

/// What only bash reads, or what means something else in zsh. The bash of macOS is old, so all
/// that zsh can do stays there, as maps and `**` do.
fn needs_bash(command: &str) -> bool {
    static BASH_ONLY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"PIPESTATUS|BASH_(?:SOURCE|VERSION)|\$\{!|\b(?:mapfile|readarray|compgen)\b|\bread\s[^;&|\n]*-\w*a\b|\bjobs\s+-p|\bshopt\b[^;&|\n]*(?:\s-\w*[pq]|\b(?:nocasematch|expand_aliases)\b)").unwrap()
    });
    static MAP: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b(?:declare|typeset|local)\s+-\w*A").unwrap());
    // zsh keeps these names for itself, but the bash of macOS cannot read what NEWER finds.
    static NAMES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b(?:USERNAME|LINES|COLUMNS)=").unwrap());
    static NEWER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"&>>|\|&|\*\*/|\{0\d*\.\.|\$\([^()\n]*<<").unwrap());
    let names = NAMES.is_match(command) && !NEWER.is_match(command);
    (BASH_ONLY.is_match(command) || names) && !MAP.is_match(command)
}

pub fn shell(command: &str, help: &Path, undo: &Path) -> Result<Command> {
    let askpass = help.join("askpass");
    fs::write(&askpass, ASKPASS)?;
    fs::set_permissions(&askpass, fs::Permissions::from_mode(0o700))?;
    let environment = ENVIRONMENT.get_or_init(capture);
    let mut shell;
    if needs_bash(command) {
        // The newest bash in the PATH of the user.
        shell = Command::new("/usr/bin/env");
        shell.arg("bash");
    } else {
        shell = Command::new("/bin/zsh");
        shell.args(["--emulate", "sh"]);
    }
    match environment {
        // Another login shell would run .zprofile again and reorder PATH.
        Some(list) => shell
            .env_clear()
            .envs(list.iter().map(|(name, value)| (name, value))),
        None => shell.arg("-l"),
    };
    let (setup, tools) = if needs_bash(command) {
        ([BASH, RUN].concat(), [TOOLS, "\"$@\"\n"].concat())
    } else {
        ([ZSH, TOOLS, RUN].concat(), String::new())
    };
    let shown: String = reveal(command).chars().take(600).collect();
    shell
        .args(["-c", &setup, "kepler", command, &tools])
        .env_remove("KEPLER_API_KEY")
        .env("KEPLER_HELP", help)
        .env("KEPLER_UNDO", undo)
        .env("KEPLER_COMMAND", shown)
        .env("SUDO_ASKPASS", askpass)
        .envs([
            ("TERM", "dumb"),
            ("NO_COLOR", "1"),
            ("PAGER", "cat"),
            ("GIT_PAGER", "cat"),
            ("GIT_TERMINAL_PROMPT", "0"),
            // Nobody can type an answer or use an editor here.
            ("GIT_EDITOR", "true"),
            ("NONINTERACTIVE", "1"),
            ("npm_config_yes", "true"),
        ])
        // A group of its own lets Stop reach every process the command started.
        .process_group(0);
    Ok(shell)
}

pub const SERVER: &str = "\n\nThis program listened for connections and was quiet, as a server that never ends. Start it in the background with a log, as in: npm start > /tmp/server.log 2>&1 &\nIf it was slow work instead, such as a test, run it again in the same way and read the log.";

pub const SEARCH: &str = "\n\nA search through the whole disk or home folder takes many minutes. Spotlight answers at once: mdfind -name PART finds files by a part of the name, without *, mdfind WORD finds text in files, and mdfind 'kMDItemFSSize > 1000000000' finds files over 1 GB. When that is not enough, search a few folders, such as ~/Desktop ~/Documents ~/Downloads.";

const SUBSTITUTION: &str = "\n\nThis is zsh. Here the keys of a map are ${(k)map[@]}, lowercase is ${(L)name} and uppercase is ${(U)name}.";

pub const ADMINISTRATOR: &str =
    "\n\nThe part that runs as administrator may go on until it ends by itself.";

/// Whether a program in this group waits for network connections.
pub fn listens(group: &Group) -> bool {
    Command::new("/usr/sbin/lsof")
        .args(["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-t"])
        .arg(format!("-g{}", group.0.as_raw_nonzero()))
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|output| !output.stdout.is_empty())
}

/// A sign-in listens for the browser while the user types a password, a test can start a server
/// of its own, and a command with a program in the background already handles its server.
pub fn waits(command: &str) -> bool {
    static WAITS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\s(?:log-?in|sign-?in|auth|sso)(?:$|[\s:;&|])|\btests?(?:\b|_)|\b(?:e2e|pytest|playwright|jest|vitest|cypress)\b|(?:^|[^&>|])&(?:$|[^&>])").unwrap()
    });
    // The name of a folder says nothing about the program.
    static FOLDER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\bcd\s+(?:"[^"]*"|'[^']*'|\S+)"#).unwrap());
    WAITS.is_match(&FOLDER.replace_all(command, " "))
}

/// The part of a command that searches the whole disk or home folder. This takes many minutes, and
/// macOS asks for access to one folder after the other.
pub fn sweep(command: &str, top: bool) -> Option<&str> {
    static ALL: LazyLock<[Regex; 2]> = LazyLock::new(|| {
        ["", r"|\./?"].map(|here| {
            let all = r#"["']?(?:/|(?:~|\$HOME|\$\{HOME\}|/Users(?:/[^/\s"']+)?|/System/Volumes/Data)/?HERE)["']?(?:[\s;&|)]|$)"#;
            let all = all.replace("HERE", here);
            let find = format!(r"\bfind(?:\s+-\w+)*\s+{all}");
            Regex::new(&format!(r"{find}|\b(?:grep|rg|ag|fd)\s[^;&|\n]*\s{all}")).unwrap()
        })
    });
    ALL[usize::from(top)]
        .find(command)
        .map(|part| part.as_str())
}

/// The command without the text that it only writes, as in `cat > notes.md <<'EOF'`. The text
/// stays when something in the command could run it.
fn without_documents(command: &str) -> String {
    static START: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?:^|[^<])<<-?\s*["'\\]?([A-Za-z_]\w*)"#).unwrap());
    static RUNS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?im)(?:^|[\s;&|(])(?:\S*bin/)?(?:(?:ba|z|da|k)?sh|ssh|source|chmod|osascript|python[\d.]*|node|ruby|perl|docker|podman|kubectl|psql|mysql|mariadb|sqlite3|sqlcmd|duckdb|mongosh?|redis-cli|clickhouse-client)\s|(?:^|[;&|(])\s*(?:\.\s|(?:~|\$HOME|\.{0,2})/)").unwrap()
    });
    let (mut text, mut rest) = (String::new(), String::new());
    let mut ends = VecDeque::new();
    for line in command.split_inclusive('\n') {
        match ends.front() {
            Some(end) if line.trim() == end => {
                ends.pop_front();
                text.push_str(line);
            }
            Some(_) => text.push_str(&blank(line)),
            None => {
                ends.extend(START.captures_iter(line).map(|tag| tag[1].to_owned()));
                text.push_str(line);
                rest.push_str(line);
            }
        }
    }
    if ends.is_empty() && !RUNS.is_match(&rest) {
        text
    } else {
        command.to_owned()
    }
}

/// What in a command waits for a click, with the reasons.
pub fn risks(command: &str) -> Vec<(&'static str, &str)> {
    // A line that ends with a backslash goes on in the next one. The length stays the same.
    let joined = command.replace("\\\n", "  ");
    assess(command, &without_documents(&joined), &[])
}

/// What helps after an error that only this shell gives.
pub fn advice(text: &str) -> &'static str {
    // bash writes "x.sh: line 3: ${name^^}: bad substitution", and there the text would be wrong.
    static OURS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^\S+:\d+: bad substitution$").unwrap());
    if OURS.is_match(text) {
        SUBSTITUTION
    } else {
        ""
    }
}

/// The folder in which the shell ended.
pub fn path(name: Vec<u8>) -> Option<PathBuf> {
    Some(OsString::from_vec(name).into())
}

#[cfg(test)]
use super::{Outcome, QUIET, Stop, run, run_for, sweeps};

#[cfg(test)]
fn undo(folder: &Path) -> PathBuf {
    folder.join("kept")
}

#[cfg(test)]
fn sh(command: &str, folder: &Path) -> Result<(Outcome, PathBuf)> {
    run(command, folder, &undo(folder), &Stop::default(), false)
}

/// A place that commands do not take for a temporary folder.
#[cfg(test)]
fn lasting() -> Result<tempfile::TempDir> {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("target");
    fs::create_dir_all(&base)?;
    Ok(tempfile::tempdir_in(base)?)
}

#[test]
fn runs_shell_syntax_and_reports_failures() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (result, _) = sh(
        "printf 'b\\na\\n' > list.txt && sort list.txt | tr a-z A-Z; echo problem >&2; exit 3",
        dir.path(),
    )?;
    assert_eq!(result.text, "A\nB\nproblem");
    assert!(!result.ok && result.status.starts_with("exit 3 · "));
    assert!(dir.path().join("list.txt").is_file());
    let (result, _) = sh("printf '\\033[31mred\\033[0m 10%%\\r100%%\\n'", dir.path())?;
    assert_eq!(result.text, "100%");
    // What models write for bash also works: split words, plain patterns and heredocs.
    let (result, _) = sh(
        "for x in $(echo a b); do echo \"<$x>\"; done\nls *.none 2>/dev/null\ncat <<'EOF'\n$HOME 👩‍💻\nEOF",
        dir.path(),
    )?;
    assert!(result.ok);
    assert_eq!(result.text, "<a>\n<b>\n$HOME 👩‍💻");
    Ok(())
}

#[test]
fn keeps_the_folder_for_the_next_command() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let (result, folder) = sh("mkdir -p 'my app' && cd 'my app' && exit 4", &root)?;
    assert!(result.status.starts_with("exit 4"));
    assert_eq!(folder, root.join("my app"));
    assert_eq!(sh("pwd", &folder)?.0.text, folder.display().to_string());
    let (_, folder) = sh("cd .. && rm -r 'my app'", &folder)?;
    assert_eq!(folder, root);
    assert!(sh("true", &root.join("my app")).is_err());
    Ok(())
}

#[test]
fn moving_and_copying_keep_the_file_that_they_replace() -> Result<()> {
    let dir = lasting()?;
    let root = dir.path().canonicalize()?;
    let versions = |command: &str| -> Result<Vec<String>> {
        let _ = fs::remove_dir_all(undo(&root));
        let (result, _) = sh(command, &root)?;
        assert!(result.ok && result.text.is_empty(), "{}", result.text);
        let mut list = vec![];
        for time in fs::read_dir(undo(&root)).into_iter().flatten() {
            let place = time?.path().join(root.strip_prefix("/")?);
            let found = sh("find . -type f -exec grep -H '' {} +", &place)?.0.text;
            list.extend(found.lines().map(str::to_owned));
        }
        list.sort();
        Ok(list)
    };
    let setup = "mkdir -p in out; echo new > 'in/a b.pdf'; echo old > 'out/a b.pdf'; echo x > in/x";
    let kept = versions(&format!("{setup}; mv in/* out/"))?;
    assert_eq!(kept, ["./out/a b.pdf:old"]);
    assert_eq!(fs::read_to_string(root.join("out/a b.pdf"))?, "new\n");
    let kept = versions(&format!(
        "{setup}; cp -R in/ out/; cp in/x out/y; cp in/x out/y"
    ))?;
    assert!(kept.contains(&"./out/y:x".to_owned()), "{kept:?}");
    // Two files with one name in one command, and a change of case only.
    let kept =
        versions("mkdir -p b c; echo 1 > b/f; echo 2 > c/f; mv b/f c/f out/; mv out/f out/F")?;
    assert_eq!(kept, ["./b/f:1"]);
    assert_eq!(fs::read_to_string(root.join("out/F"))?, "2\n");
    // The same in bash.
    let kept = versions("echo 5 > p; echo 6 > 'q 1'; mv p 'q 1'; exit ${PIPESTATUS[0]}")?;
    assert_eq!(kept, ["./q 1:6"]);
    // Without a file in the way, or with -n, nothing is kept.
    assert!(versions("echo 3 > g; mv g h; echo 4 > g; mv -n g h; cp -n g h || true")?.is_empty());
    let (result, _) = sh("mv none h", &root)?;
    assert!(
        !result.ok && result.text.contains("none"),
        "{}",
        result.text
    );
    Ok(())
}

#[test]
fn reads_what_models_write_for_bash() -> Result<()> {
    let dir = tempfile::tempdir()?;
    for (command, output) in [
        (
            "list=(a b c); echo ${list[0]} ${#list[@]}; for x in \"${list[@]}\"; do printf $x; done",
            "a 3\nabc",
        ),
        (
            "IMAGE=MyApp; echo $IMAGE:latest \"$IMAGE:tag\"",
            "MyApp:latest MyApp:tag",
        ),
        (
            "touch a.txt; for path in *.txt; do wc -l < \"$path\" | tr -d ' '; done",
            "0",
        ),
        ("status=$(echo ok); echo $status", "ok"),
        (
            "v=1.25; [[ $v =~ ^([0-9]+)\\.([0-9]+)$ ]] && echo ${BASH_REMATCH[2]}",
            "25",
        ),
        (
            "echo {1..3} file{A,B}; words='x y'; for w in $words; do echo $w; done",
            "1 2 3 fileA fileB\nx\ny",
        ),
        (
            "echo no*match; echo 'a\\tb'; read -r a b <<< 'one two'; echo $b",
            "no*match\na\\tb\ntwo",
        ),
        (
            "f() { local x=1; echo $((x + 1)); }; f; echo ${HOME:+set}",
            "2\nset",
        ),
    ] {
        let (result, _) = sh(command, dir.path())?;
        assert_eq!(result.text, output, "{command}");
    }
    // Bold and underlined letters of manual pages, and a counter that goes back.
    let (result, _) = sh(
        "printf 'N\\bNA\\bA _\\bx\\n10%%\\b\\b\\b100%%\\n'",
        dir.path(),
    )?;
    assert_eq!(result.text, "NA x\n100%");
    Ok(())
}

#[test]
fn runs_in_bash_what_only_bash_reads() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    for (command, output) in [
        ("(exit 3) | tail -5; echo ${PIPESTATUS[0]}", "3"),
        (
            "list=(a b); for i in \"${!list[@]}\"; do echo \"$i ${list[$i]}\"; done; n=HOME; echo ${!n:+set}",
            "0 a\n1 b\nset",
        ),
        (
            "IFS=, read -r -a parts <<< 'a,b c,d'; echo ${#parts[@]}",
            "3",
        ),
        // zsh keeps these names for itself.
        (
            "USERNAME=joao; LINES=$(printf 'a\\nb'); echo \"$USERNAME $LINES\"",
            "joao a\nb",
        ),
        (
            "{ sleep 40 & kill $(jobs -p); wait; } 2> /dev/null; echo ${HOSTNAME:+set}",
            "set",
        ),
        (
            "shopt -s nocasematch; case YES in y|yes) echo same ;; esac; shopt -q nullglob || echo off",
            "same\noff",
        ),
        // What Kepler puts in place of some programs works there too.
        (
            "mkdir api web; touch 'a b' -- -odd; rm api; rm -rf api web 'a b' -- -odd; ls; echo ${PIPESTATUS[0]}",
            "rm: api: is a directory\n0",
        ),
    ] {
        assert!(needs_bash(command), "{command}");
        let (result, folder) = sh(command, &root)?;
        assert_eq!(
            (result.text.as_str(), &folder),
            (output, &root),
            "{command}"
        );
    }
    let (result, folder) = sh("mkdir x; cd x; false | cat; exit ${PIPESTATUS[0]}", &root)?;
    assert!(result.status.starts_with("exit 1 "), "{}", result.status);
    assert_eq!(folder, root.join("x"));
    // A program in the background can still use what Kepler puts in place of some programs.
    sh(
        "echo ${PIPESTATUS[0]}; (sleep 0.3; open /no-such-kepler-file) > late.log 2>&1 &",
        &root,
    )?;
    let (start, mut late) = (Instant::now(), String::new());
    while !late.contains("does not exist") && start.elapsed() < Duration::from_secs(20) {
        thread::sleep(Duration::from_millis(50));
        late = fs::read_to_string(root.join("late.log"))?;
    }
    assert!(late.contains("does not exist"), "{late}");
    for command in [
        "cd app && npm install && npm start > log 2>&1 &",
        "cd app && node server.js &>> log & PID=$!; sleep 2; kill $PID",
        "declare -A m; for k in \"${!m[@]}\"; do echo $k; done",
        "shopt -s nullglob",
        "MAX_LINES=5; echo ${name,,}",
        "LINES=$(wc -l < x); echo $LINES &>> log",
        "cd api && npm start &\ncd web && npm start &",
        "cd app && npm test 2>&1 | tail -5",
        "cd app && npm test &> log && echo ok",
        "npm start > /tmp/log 2>&1 &\nsleep 1",
        "a && b || c",
        "v=${x:-1}; echo ${v%.*} ${#v} ${v/a/b}",
        "read -r a b <<< 'one two'",
    ] {
        assert!(!needs_bash(command), "{command}");
    }
    Ok(())
}

#[test]
fn a_server_in_the_background_of_a_folder_can_be_stopped() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    fs::create_dir(root.join("app"))?;
    let (result, folder) = sh(
        "cd app && sh -c 'echo $$ > pid; exec sleep 40' > log 2>&1 & PID=$!; sleep 0.5; kill $PID; sleep 0.3; kill -0 $(cat \"$OLDPWD/app/pid\") 2>&1 || echo stopped",
        &root,
    )?;
    assert!(result.text.ends_with("stopped"), "{result:?}");
    assert_eq!(folder, root.join("app"));
    // Folders after it can start from the first one, and `cd ..` leaves the folder.
    let two = "mkdir api web 2> /dev/null; cd api && echo a > log 2>&1 &\ncd web && echo w > log 2>&1 &\nwait; cat ../api/log log; cd ..";
    let (result, folder) = sh(two, &root)?;
    assert_eq!((result.text.as_str(), &folder), ("a\nw", &root));
    let each = "for d in api web; do cd $d && echo $d > name & done; wait; cat ../api/name name";
    assert_eq!(sh(each, &root)?.0.text, "api\nweb");
    // Without such a program a missing folder is an error, also next to one with this name.
    for command in [
        "cd api && cd web",
        "cd api; cd web",
        "cd tmp",
        "true & cd tmp",
    ] {
        assert!(!sh(command, &root)?.0.ok, "{command}");
    }
    // An install that fails before the server starts is no success.
    let (result, _) = sh(
        "cd app && sh -c 'echo broken; exit 3' && sleep 40 > log 2>&1 &",
        &root,
    )?;
    assert_eq!((result.ok, result.text.as_str()), (false, "broken"));
    Ok(())
}

#[test]
fn zsh_does_what_the_old_bash_of_macos_cannot() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let make = "mkdir -p src/x/y other; touch src/a.ts src/x/b.ts src/x/y/c.ts src/x/y/d.log src/.e; echo WHO=here > .env; echo WHO=there > other/.env";
    sh(make, &root)?;
    for (command, output) in [
        (
            "shopt -s globstar; n=0; for f in src/**/*.ts; do n=$((n+1)); done; echo $n",
            "3",
        ),
        (
            "shopt -s nullglob; for f in *.zzz; do echo $f; done; echo end",
            "end",
        ),
        (
            "cd src; shopt -s dotglob; echo *; shopt -u dotglob; echo *",
            ".e a.ts x\na.ts x",
        ),
        ("cd src/x/y; shopt -s extglob; echo !(*.log)", "c.ts"),
        // The file of this folder, and not one that a folder in PATH has.
        (
            "PATH=\"$PWD/other:$PATH\"; . .env; echo $WHO; WHO=; source .env; echo $WHO; . ./other/.env; echo $WHO",
            "here\nhere\nthere",
        ),
        (
            "PATH=\"$PWD/other:$PATH\"; . .env; echo $WHO ${PIPESTATUS[0]}",
            "here 0",
        ),
        (
            "declare -A m=([a]=1 [b]=2); for k in \"${(k)m[@]}\"; do echo \"$k ${m[$k]}\"; done | sort; n=Ab; echo ${(L)n} ${(U)n}",
            "a 1\nb 2\nab AB",
        ),
    ] {
        let result = sh(command, &root)?.0;
        assert_eq!(result.text, output, "{command}");
    }
    // The error says how to write it here, but not in a script for bash.
    let command = "declare -A m=([a]=1); for k in \"${!m[@]}\"; do echo $k; done; echo end";
    let result = sh(command, &root)?.0;
    assert!(
        !result.ok && result.text.ends_with(SUBSTITUTION),
        "{result:?}"
    );
    let result = sh("echo 'echo ${HOME^^}' > x.sh; /bin/bash x.sh", &root)?.0;
    assert!(
        !result.ok && result.text.ends_with("bad substitution"),
        "{result:?}"
    );
    Ok(())
}

#[test]
fn a_sign_in_a_test_or_a_server_in_the_background_gets_more_time() {
    for command in [
        "npm test 2>&1 | tail -20",
        "npm run test:e2e > /tmp/log",
        "python3 test_server.py",
        "npx playwright test",
        "gh auth login --web",
        "cd ~/Desktop/test-app && npm test",
        "gcloud auth login",
        "az login --tenant x",
        "aws sso login",
        "npm start > /tmp/log 2>&1 & sleep 60; curl localhost:3000",
    ] {
        assert!(waits(command), "{command}");
    }
    for command in [
        "npm start",
        "cd app && npm start",
        "npm start 2>&1 | cat",
        "npm start &> log",
        "python3 author.py",
        "cd ~/Code/auth-service && npm start",
        "cd ~/Desktop/test && npm start",
        "cd \"$HOME/Desktop/my test\" && npm run dev",
    ] {
        assert!(!waits(command), "{command}");
    }
}

#[test]
fn deleting_uses_the_trash_except_for_temporary_files() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let (result, _) = sh(
        "mkdir -p a/b; touch a/b/c -- -odd; rm a; rm missing; rm -f missing && rm -rf a -- -odd && ls",
        temporary.path(),
    )?;
    assert_eq!(
        result.text,
        "rm: a: is a directory\nrm: missing: No such file or directory"
    );
    assert!(result.ok);
    // Outside the temporary folders the real files stay until the Trash takes them.
    let kept = lasting()?;
    let (result, _) = sh(
        "kepler_trash() { print -rl -- \"$@\"; }\nmkdir 'my app'; touch x -- -odd; ln -s 'my app' link; rm -rf 'my app/' x link/ -- -odd",
        kept.path(),
    )?;
    assert_eq!(
        result.text,
        "my app\nx\nlink\n./--\n./-odd\nrm: moved to the Trash: my app, x, link, ./--, ./-odd"
    );
    assert!(kept.path().join("my app").is_dir());
    Ok(())
}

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
    let (result, _) = run(
        "(sleep 2; touch late) & sleep 30",
        dir.path(),
        &undo(dir.path()),
        &stop,
        false,
    )?;
    assert!(!result.ok && result.status.starts_with("stopped by the user"));
    assert!(started.elapsed() < Duration::from_secs(10));
    thread::sleep(Duration::from_secs(2));
    assert!(!dir.path().join("late").exists());
    let idle = Stop::default();
    let limit = Duration::from_millis(500);
    let (result, _) = run_for(
        "sleep 30",
        dir.path(),
        &undo(dir.path()),
        &idle,
        false,
        limit,
        QUIET,
    )?;
    assert!(result.status.contains("time limit"), "{}", result.status);
    let (result, _) = sh("yes line | head -n 50000; echo end", dir.path())?;
    assert!(result.text.len() < 32 * 1024);
    assert!(result.text.contains("bytes omitted") && result.text.ends_with("\nend"));
    // Closing Kepler wins over a message that starts at the same time.
    stop.clear();
    assert!(!stop.requested());
    stop.quit();
    stop.clear();
    assert!(stop.requested());
    Ok(())
}

#[test]
fn stop_lets_programs_clean_up_after_the_shell_ends() -> Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(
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
    let command = "/bin/bash job.sh | cat; echo after";
    let (result, _) = run_for(
        command,
        dir.path(),
        &undo(dir.path()),
        &stop,
        false,
        Duration::from_secs(20),
        QUIET,
    )?;
    assert!(result.status.contains("stopped"), "{}", result.status);
    assert!(dir.path().join("clean").exists());
    Ok(())
}

#[test]
fn a_server_does_not_hold_the_agent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let quiet = Duration::from_millis(1500);
    let limit = Duration::from_secs(40);
    let server = "/usr/bin/nc -l 127.0.0.1 0";
    let (result, _) = run_for(
        server,
        dir.path(),
        &undo(dir.path()),
        &Stop::default(),
        false,
        limit,
        quiet,
    )?;
    assert!(result.status.contains("server"), "{}", result.status);
    assert!(result.text.contains("in the background"));
    // The same program in the background returns at once and keeps running.
    let started = Instant::now();
    let command = format!("{server} > log 2>&1 &\necho $!");
    let (result, _) = sh(&command, dir.path())?;
    assert!(result.ok && started.elapsed() < Duration::from_secs(5));
    let (result, _) = sh(&format!("kill {}", result.text), dir.path())?;
    assert!(result.ok, "{}", result.text);
    Ok(())
}

#[test]
fn a_search_through_everything_ends_with_a_faster_way() -> Result<()> {
    let home = crate::platform::home().unwrap();
    let code = home.join("Code");
    let sweep = |command: &str, folder: &Path| sweeps(command, folder, "Where is a.txt?", "");
    for command in [
        "find / -name a.txt 2>/dev/null",
        "find /Users -name 'a.txt'",
        "sudo find -x / -iname '*a*' | head",
        "find ~ -name a.txt",
        "cd /tmp; find \"$HOME\" -name a.txt",
        "find /Users/ana/ -name a.txt",
        "grep -rl budget ~ 2>/dev/null",
        "rg budget /",
    ] {
        assert!(sweep(command, &code), "{command}");
    }
    for command in [
        "find . -name a.txt",
        "find ~/Documents ~/Downloads -name a.txt",
        "find /Users/ana/Desktop -name a.txt",
        "grep -rn budget ~/Code",
        "mdfind -name a.txt",
        "ls / && du -sh ~",
        "cat a.txt | grep / | sort",
    ] {
        assert!(!sweep(command, &code), "{command}");
    }
    assert!(sweep("find . -name a.txt", &home) && sweep("grep -r budget .", &home));
    assert!(!sweep("find ./Code -name a.txt", &home));
    let command = "find / -name a.txt 2>/dev/null";
    assert!(!sweeps(command, &code, "run find / -name a.txt", ""));

    let dir = tempfile::tempdir()?;
    let slow = "find() { echo first; sleep 30; }; find / -name a.txt";
    let (result, _) = run_for(
        slow,
        dir.path(),
        &undo(dir.path()),
        &Stop::default(),
        true,
        Duration::from_secs(20),
        Duration::from_millis(600),
    )?;
    assert!(!result.ok && result.status.contains("searches everything"));
    assert!(result.text.starts_with("first\n") && result.text.contains("mdfind -name"));
    assert!(!sweeps(command, &code, "", &result.text));
    // Only what was found is left of this output.
    let found = "echo '2026-12-24 14:11:15.802 mdfind[90705:9479282] [UserQueryParser] Loading keywords' >&2; echo /a.txt";
    assert_eq!(sh(found, dir.path())?.0.text, "/a.txt");
    Ok(())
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
    let (result, _) = sh(
        "echo \"key=$KEPLER_API_KEY\"; tty; read x; echo end",
        dir.path(),
    )?;
    assert_eq!(result.text, "key=\nnot a tty\nend");
    Ok(())
}

#[test]
fn administrator_commands_ask_through_the_password_helper() -> Result<()> {
    // Stands in for sudo, so the test never asks for a password or changes the Mac.
    let dir = tempfile::tempdir()?;
    let bin = dir.path().join("sudo");
    fs::write(
        &bin,
        "#!/bin/sh\necho \"$1 $2 $3\"\ntest -x \"$SUDO_ASKPASS\" && cp \"$SUDO_ASKPASS\" helper\necho \"$KEPLER_COMMAND\"\n",
    )?;
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755))?;
    let command = "PATH=\"$PWD:$PATH\"\nsudo softwareupdate --list";
    let (result, _) = sh(command, dir.path())?;
    assert_eq!(result.text, format!("-A softwareupdate --list\n{command}"));
    // Compile the dialog without showing it.
    let helper = fs::read_to_string(dir.path().join("helper"))?;
    let lines = helper.lines().filter_map(|line| {
        let line = line.trim().strip_prefix("-e '")?;
        Some(line.split_once('\'')?.0.to_owned())
    });
    let mut compiler = Command::new("/usr/bin/osacompile");
    compiler.arg("-o").arg(dir.path().join("dialog.scpt"));
    for line in lines {
        compiler.arg("-e").arg(line);
    }
    let output = compiler.output()?;
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{error}");
    Ok(())
}
