//! Commands on Windows, where the PowerShell of the system runs them.
use super::powershell;
use crate::platform::{NO_WINDOW, system};
use anyhow::Result;
use std::{
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
};

pub use powershell::{SEARCH, SERVER, advice, risks, sweep, waits};

/// Windows does not say whether a program with other rights goes on.
pub const ADMINISTRATOR: &str = "";

/// The shell and every process that it started.
pub struct Group(Option<kepler_win::Job>);

impl Group {
    pub fn new(child: &Child) -> Self {
        Self(kepler_win::Job::new(child).ok())
    }

    /// End all of them. Windows has no signal that asks a hidden program to end.
    pub fn end(&self, child: &mut Child) -> Result<(ExitStatus, bool)> {
        match &self.0 {
            Some(job) => job.terminate(),
            None => child.kill()?,
        }
        Ok((child.wait()?, false))
    }
}

/// A Windows app already has the environment of the user.
pub fn prepare() {}

pub fn shell(command: &str, help: &Path, undo: &Path) -> Result<Command> {
    let mut shell = powershell::shell(&crate::platform::powershell(), command, help, undo)?;
    shell.creation_flags(NO_WINDOW);
    Ok(shell)
}

/// Whether a program in this group waits for network connections.
pub fn listens(group: &Group) -> bool {
    let processes = group.0.as_ref().map(kepler_win::Job::processes);
    let output = Command::new(system("netstat.exe"))
        .arg("-ano")
        .creation_flags(NO_WINDOW)
        .output();
    output.is_ok_and(|output| {
        let text = String::from_utf8_lossy(&output.stdout);
        powershell::listens(&text, &processes.unwrap_or_default())
    })
}

/// The folder in which the shell ended.
pub fn path(name: Vec<u8>) -> Option<PathBuf> {
    String::from_utf8(name).ok().map(PathBuf::from)
}

#[cfg(test)]
use super::{Outcome, QUIET, Stop, run, run_for};
#[cfg(test)]
use std::{
    thread,
    time::{Duration, Instant},
};

#[cfg(test)]
fn ps(command: &str, folder: &Path) -> Result<(Outcome, PathBuf)> {
    let undo = folder.join("kept");
    run(command, folder, &undo, &Stop::default(), false)
}

#[test]
fn runs_powershell_and_reports_failures() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = crate::platform::canonical(dir.path())?;
    let (result, folder) = ps(
        "'b','a' | Sort-Object | Set-Content list.txt; Get-Content list.txt; New-Item -ItemType Directory 'my app' | Out-Null; cd 'my app'; cmd /c exit 3",
        &root,
    )?;
    assert_eq!(result.text, "a\nb");
    assert!(!result.ok && result.status.starts_with("exit 3 · "));
    assert_eq!(folder, root.join("my app"));
    assert!(ps("$null", &folder)?.0.ok);
    let (result, _) = ps("Get-Content missing.txt", &root)?;
    assert!(result.status.starts_with("exit 1 "), "{result:?}");
    assert!(result.text.contains("missing.txt"), "{result:?}");
    assert!(!result.text.contains("CLIXML"), "{result:?}");
    let command = "echo 'ação \"x\"' > out.txt; Get-Content out.txt; \"key=$env:KEPLER_API_KEY\"";
    assert_eq!(ps(command, &root)?.0.text, "ação \"x\"\nkey=");
    // Nobody can answer, so a question ends at once.
    let (result, _) = ps("Read-Host 'Name'", &root)?;
    assert!(!result.ok, "{result:?}");
    // A script that came from the internet, which Windows does not run.
    // Windows writes these lines as plain text, without the mark that UTF8 puts first in 5.1.
    let command = "Set-Content x.ps1 1; Set-Content x.ps1 -Stream Zone.Identifier -Encoding ASCII \"[ZoneTransfer]`nZoneId=3\"; .\\x.ps1";
    let (result, _) = ps(command, &root)?;
    assert!(
        !result.ok && result.text.contains("Windows does not run this .ps1 file"),
        "{result:?}"
    );
    Ok(())
}

#[test]
fn stop_ends_every_process_and_bounds_time_and_output() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let undo = dir.path().join("kept");
    let stop = Stop::default();
    let (button, ready) = (stop.clone(), dir.path().join("ready"));
    thread::spawn(move || {
        while !ready.exists() {
            thread::sleep(Duration::from_millis(20));
        }
        button.request();
    });
    // The child of the shell must end with it.
    let (result, _) = run(
        "Start-Process -NoNewWindow powershell '-NoProfile -Command Set-Content ready 1; Start-Sleep 6; Set-Content late 1'; Start-Sleep 120",
        dir.path(),
        &undo,
        &stop,
        false,
    )?;
    assert!(
        !result.ok && result.status.starts_with("stopped by the user"),
        "{result:?}"
    );
    thread::sleep(Duration::from_secs(8));
    assert!(!dir.path().join("late").exists());
    let (result, _) = run_for(
        "Start-Sleep 30",
        dir.path(),
        &undo,
        &Stop::default(),
        false,
        Duration::from_millis(500),
        QUIET,
    )?;
    assert!(result.status.contains("time limit"), "{result:?}");
    let (result, _) = ps("1..50000 | ForEach-Object { 'line' }; 'end'", dir.path())?;
    assert!(result.text.len() < 32 * 1024 && result.text.contains("bytes omitted"));
    assert!(result.text.ends_with("\nend"));
    Ok(())
}

#[test]
fn a_server_or_a_search_does_not_hold_the_agent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let quiet = |command: &str, sweeps: bool| {
        run_for(
            command,
            dir.path(),
            &dir.path().join("kept"),
            &Stop::default(),
            sweeps,
            Duration::from_secs(90),
            // PowerShell can need some seconds to start.
            Duration::from_secs(10),
        )
    };
    let server = "$l = New-Object Net.Sockets.TcpListener ([Net.IPAddress]::Loopback, 0); $l.Start(); 'ready'; Start-Sleep 120";
    let (result, _) = quiet(server, false)?;
    assert!(result.status.contains("server"), "{result:?}");
    assert!(result.text.starts_with("ready\n") && result.text.contains("in the background"));
    // The name gci always means Get-ChildItem, also when there is a function gci.
    let search = "function Get-ChildItem { 'first'; Start-Sleep 120 }; gci C:\\ -Recurse -Filter none-such.txt";
    let (result, _) = quiet(search, true)?;
    assert!(result.status.contains("searches everything"), "{result:?}");
    assert!(result.text.starts_with("first\n") && result.text.contains("ADODB"));
    // The same program in the background returns at once and keeps running.
    let started = Instant::now();
    let command = "(Start-Process powershell '-NoProfile -Command Start-Sleep 60' -WindowStyle Hidden -PassThru).Id";
    let (result, _) = ps(command, dir.path())?;
    assert!(
        result.ok && started.elapsed() < Duration::from_secs(30),
        "{result:?}"
    );
    let command = format!("Stop-Process {} -ErrorAction Stop; 'ended'", result.text);
    assert_eq!(ps(&command, dir.path())?.0.text, "ended");
    Ok(())
}
