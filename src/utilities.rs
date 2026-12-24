//! Questions about this computer that a read-only system program answers at once.
use anyhow::{Result, ensure};
use std::{path::PathBuf, process::Command};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utility {
    /// A program with its arguments. On Windows it is a script for PowerShell.
    command: &'static [&'static str],
    phrases: &'static [&'static str],
}

macro_rules! utility {
    ([$($command:literal),+], [$($phrase:literal),+ $(,)?]) => {
        Utility {
            command: &[$($command),+],
            phrases: &[$($phrase),+],
        }
    };
}

#[cfg(target_os = "macos")]
const UTILITIES: &[Utility] = &[
    utility!(
        ["/bin/date"],
        [
            "date",
            "mostre a data",
            "mostre a data de hoje",
            "me mostre a data de hoje",
            "show today's date",
            "show me today's date",
            "que horas sao",
            "what time is it",
        ]
    ),
    utility!(
        ["/bin/date", "-u"],
        ["date -u", "mostre a hora utc", "show utc time"]
    ),
    utility!(
        ["/usr/bin/cal"],
        [
            "cal",
            "mostre o calendario",
            "mostre o calendario deste mes",
            "show the calendar",
            "show me this month's calendar",
        ]
    ),
    utility!(
        ["/usr/bin/uptime"],
        [
            "uptime",
            "mostre o uptime",
            "ha quanto tempo o mac esta ligado",
            "ha quanto tempo meu mac esta ligado",
            "show uptime",
            "how long has my mac been running",
        ]
    ),
    utility!(
        ["/usr/bin/sw_vers"],
        [
            "sw_vers",
            "mostre a versao do macos",
            "qual a versao do macos",
            "qual e a versao do macos",
            "qual versao do macos estou usando",
            "show macos version",
            "what version of macos am i running",
        ]
    ),
    utility!(["/bin/df", "-h"], ["df -h"]),
    // The system volume alone would show a full disk as half empty.
    utility!(
        ["/bin/df", "-h", "/System/Volumes/Data"],
        [
            "mostre o espaco em disco",
            "mostre o espaco livre em disco",
            "quanto espaco livre tenho no disco",
            "quanto espaco tenho em disco",
            "show disk usage",
            "show free disk space",
            "how much disk space is free",
        ]
    ),
    utility!(
        ["/usr/bin/pmset", "-g", "batt"],
        [
            "pmset -g batt",
            "mostre a bateria",
            "como esta a bateria",
            "qual a carga da bateria",
            "mostre o nivel da bateria",
            "mostre o status da bateria",
            "show battery status",
            "check my battery",
        ]
    ),
    utility!(
        ["/bin/pwd"],
        [
            "pwd",
            "mostre o diretorio atual",
            "mostre a pasta atual",
            "show current directory",
            "print working directory",
        ]
    ),
    utility!(
        ["/usr/bin/uuidgen"],
        [
            "uuidgen",
            "gere um uuid",
            "gerar um uuid",
            "generate a uuid",
            "create a uuid",
        ]
    ),
    utility!(
        ["/usr/bin/arch"],
        [
            "arch",
            "mostre a arquitetura do mac",
            "show processor architecture",
        ]
    ),
];

/// PowerShell literals. No double quotes: the whole script is one quoted argument.
#[cfg(windows)]
const UTILITIES: &[Utility] = &[
    utility!(
        ["Get-Date -Format F"],
        [
            "date",
            "mostre a data",
            "mostre a data de hoje",
            "me mostre a data de hoje",
            "show today's date",
            "show me today's date",
            "que horas sao",
            "what time is it",
        ]
    ),
    utility!(
        ["(Get-Date).ToUniversalTime().ToString('u')"],
        ["date -u", "mostre a hora utc", "show utc time"]
    ),
    utility!(
        [
            "$d=Get-Date -Day 1; $d.ToString('MMMM yyyy'); 'Su Mo Tu We Th Fr Sa'; $c=@('  ')*[int]$d.DayOfWeek + @(1..[DateTime]::DaysInMonth($d.Year,$d.Month) | ForEach-Object { '{0,2}' -f $_ }); for($i=0;$i -lt $c.Count;$i+=7){ $c[$i..($i+6)] -join ' ' }"
        ],
        [
            "cal",
            "mostre o calendario",
            "mostre o calendario deste mes",
            "show the calendar",
            "show me this month's calendar",
        ]
    ),
    utility!(
        [
            "((Get-Date) - (Get-CimInstance Win32_OperatingSystem).LastBootUpTime).ToString('d\\.hh\\:mm\\:ss')"
        ],
        [
            "uptime",
            "mostre o uptime",
            "ha quanto tempo o computador esta ligado",
            "ha quanto tempo o pc esta ligado",
            "ha quanto tempo meu computador esta ligado",
            "show uptime",
            "how long has my pc been running",
        ]
    ),
    utility!(
        ["Get-CimInstance Win32_OperatingSystem | Format-List Caption, Version, BuildNumber"],
        [
            "sw_vers",
            "ver",
            "winver",
            "mostre a versao do windows",
            "qual a versao do windows",
            "qual e a versao do windows",
            "qual versao do windows estou usando",
            "show windows version",
            "what version of windows am i running",
        ]
    ),
    utility!(
        [
            "[IO.DriveInfo]::new($env:SystemDrive) | Format-List Name, @{n='FreeGB';e={[math]::Round($_.AvailableFreeSpace/1GB,1)}}, @{n='TotalGB';e={[math]::Round($_.TotalSize/1GB,1)}}"
        ],
        [
            "df -h",
            "mostre o espaco em disco",
            "mostre o espaco livre em disco",
            "quanto espaco livre tenho no disco",
            "quanto espaco tenho em disco",
            "show disk usage",
            "show free disk space",
            "how much disk space is free",
        ]
    ),
    utility!(
        [
            "$b=Get-CimInstance Win32_Battery; if($b){$b | Format-List EstimatedChargeRemaining, BatteryStatus}else{'No battery detected.'}"
        ],
        [
            "pmset -g batt",
            "mostre a bateria",
            "como esta a bateria",
            "qual a carga da bateria",
            "mostre o nivel da bateria",
            "mostre o status da bateria",
            "show battery status",
            "check my battery",
        ]
    ),
    utility!(
        ["(Get-Location).Path"],
        [
            "pwd",
            "mostre o diretorio atual",
            "mostre a pasta atual",
            "show current directory",
            "print working directory",
        ]
    ),
    utility!(
        ["[guid]::NewGuid().ToString()"],
        [
            "uuidgen",
            "gere um uuid",
            "gerar um uuid",
            "generate a uuid",
            "create a uuid",
        ]
    ),
    utility!(
        ["$env:PROCESSOR_ARCHITECTURE"],
        [
            "arch",
            "mostre a arquitetura do computador",
            "show processor architecture",
        ]
    ),
];

impl Utility {
    pub fn find(name: &str) -> Option<Self> {
        UTILITIES
            .iter()
            .copied()
            .find(|u| u.phrases.contains(&name))
    }

    #[cfg(target_os = "macos")]
    fn program(self) -> Command {
        let mut program = Command::new(self.command[0]);
        program.args(&self.command[1..]);
        program
    }

    #[cfg(windows)]
    fn program(self) -> Command {
        use crate::platform::{NO_WINDOW, UTF8, powershell};
        use std::os::windows::process::CommandExt;
        let script = format!("{UTF8}{}", self.command[0]);
        let mut program = Command::new(powershell());
        program
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .creation_flags(NO_WINDOW);
        program
    }

    /// The output as a code block, which keeps its columns. None is the home folder.
    pub fn answer(self, folder: Option<PathBuf>) -> Result<String> {
        let mut program = self.program();
        program.env_remove("KEPLER_API_KEY");
        if let Some(folder) = folder.or_else(crate::platform::home) {
            program.env_remove("PWD").current_dir(folder);
        }
        let output = program.output()?;
        ensure!(
            output.status.success(),
            "{} could not complete the command.",
            crate::platform::SYSTEM
        );
        let text = String::from_utf8_lossy(&output.stdout);
        Ok(format!(
            "```text\n{}\n```",
            text.trim_start_matches(['\r', '\n']).trim_end()
        ))
    }
}

#[test]
fn every_utility_answers() {
    for utility in UTILITIES {
        let text = utility.answer(None).unwrap();
        assert!(text.len() > 15 && text.ends_with("\n```"), "{text}");
        assert_eq!(Utility::find(utility.phrases[0]), Some(*utility));
    }
    let folder = tempfile::tempdir().unwrap();
    let place = crate::platform::canonical(folder.path()).unwrap();
    let text = Utility::find("pwd").unwrap().answer(Some(place.clone()));
    assert!(text.unwrap().contains(place.to_str().unwrap()));
    assert!(
        Utility::find("pwd")
            .unwrap()
            .answer(Some(place.join("none")))
            .is_err()
    );
}
