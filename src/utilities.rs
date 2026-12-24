//! Only literal, read-only system commands. User text never enters a script or argv.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utility {
    #[cfg(target_os = "macos")]
    path: &'static str,
    #[cfg(target_os = "macos")]
    args: &'static [&'static str],
    #[cfg(target_os = "macos")]
    terminal: &'static str,
    #[cfg(windows)]
    script: &'static str,
    phrases: &'static [&'static str],
}

#[cfg(target_os = "macos")]
pub use mac::UTILITIES;
#[cfg(windows)]
pub use table::UTILITIES;

impl Utility {
    pub fn find(name: &str) -> Option<Self> {
        UTILITIES.iter().copied().find(|u| {
            // A literal command is accepted too; on macOS it is always an absolute path.
            u.phrases.contains(&name)
                || ((cfg!(windows) || name.starts_with('/')) && u.command() == name)
        })
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use super::Utility;
    use anyhow::{Result, ensure};
    use std::process::Command;

    macro_rules! utility {
        ($path:literal, [$($arg:literal),*], [$($phrase:literal),+ $(,)?]) => {
            Utility {
                path: $path, args: &[$($arg),*],
                terminal: concat!(
                    "tell application id \"com.apple.Terminal\"\n",
                    "do script \"", $path, $(" ", $arg,)* "\"\n",
                    "activate\nend tell"
                ),
                phrases: &[$($phrase),+],
            }
        };
    }

    pub const UTILITIES: &[Utility] = &[
        utility!(
            "/bin/date",
            [],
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
            "/bin/date",
            ["-u"],
            ["date -u", "mostre a hora utc", "show utc time"]
        ),
        utility!(
            "/usr/bin/cal",
            [],
            [
                "cal",
                "mostre o calendario",
                "mostre o calendario deste mes",
                "show the calendar",
                "show me this month's calendar",
            ]
        ),
        utility!(
            "/usr/bin/uptime",
            [],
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
            "/usr/bin/sw_vers",
            [],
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
        utility!(
            "/bin/df",
            ["-h", "/"],
            [
                "df -h /",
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
            "/usr/bin/pmset",
            ["-g", "batt"],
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
            "/bin/pwd",
            [],
            [
                "pwd",
                "mostre o diretorio atual",
                "mostre a pasta atual",
                "show current directory",
                "print working directory",
            ]
        ),
        utility!(
            "/usr/bin/uuidgen",
            [],
            [
                "uuidgen",
                "gere um uuid",
                "gerar um uuid",
                "generate a uuid",
                "create a uuid",
            ]
        ),
        utility!(
            "/usr/bin/arch",
            [],
            [
                "arch",
                "mostre a arquitetura do mac",
                "show processor architecture",
            ]
        ),
    ];

    impl Utility {
        pub fn command(&self) -> String {
            std::iter::once(self.path)
                .chain(self.args.iter().copied())
                .collect::<Vec<_>>()
                .join(" ")
        }

        pub fn execute(self, terminal: bool) -> Result<String> {
            let mut cmd = if terminal {
                let mut cmd = Command::new("/usr/bin/osascript");
                cmd.args(["-e", self.terminal]);
                cmd
            } else {
                let mut cmd = Command::new(self.path);
                cmd.args(self.args);
                if let Some(home) = dirs::home_dir() {
                    cmd.current_dir(home);
                }
                cmd
            };
            let output = cmd.env_remove("KEPLER_API_KEY").output()?;
            if terminal {
                ensure!(
                    output.status.success(),
                    "macOS could not start this command in Terminal. Check Privacy & Security → Automation, or ask for the result in Talk."
                );
                return Ok(format!("Sent {} to a new Terminal window.", self.command()));
            }
            ensure!(
                output.status.success(),
                "macOS could not complete the command."
            );
            Ok(String::from_utf8_lossy(&output.stdout)
                .trim_end()
                .to_owned())
        }
    }

    #[test]
    fn terminal_templates_compile_without_launching_terminal() {
        let dir = tempfile::tempdir().unwrap();
        for (i, cmd) in UTILITIES.iter().enumerate() {
            assert!(
                cmd.terminal
                    .contains(&format!("do script \"{}\"", cmd.command()))
            );
            let result = Command::new("/usr/bin/osacompile")
                .arg("-o")
                .arg(dir.path().join(format!("{i}.scpt")))
                .args(["-e", cmd.terminal])
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }
}

#[cfg(windows)]
mod table {
    use super::Utility;

    macro_rules! utility {
        ($script:literal, [$($phrase:literal),+ $(,)?]) => {
            Utility { script: $script, phrases: &[$($phrase),+] }
        };
    }

    /// PowerShell literals. No double quotes: the whole script is one quoted argument.
    pub const UTILITIES: &[Utility] = &[
        utility!(
            "Get-Date -Format F",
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
            "(Get-Date).ToUniversalTime().ToString('u')",
            ["date -u", "mostre a hora utc", "show utc time"]
        ),
        utility!(
            "$d=Get-Date -Day 1; $d.ToString('MMMM yyyy'); 'Su Mo Tu We Th Fr Sa'; $c=@('  ')*[int]$d.DayOfWeek + @(1..[DateTime]::DaysInMonth($d.Year,$d.Month) | ForEach-Object { '{0,2}' -f $_ }); for($i=0;$i -lt $c.Count;$i+=7){ $c[$i..($i+6)] -join ' ' }",
            [
                "cal",
                "mostre o calendario",
                "mostre o calendario deste mes",
                "show the calendar",
                "show me this month's calendar",
            ]
        ),
        utility!(
            "((Get-Date) - (Get-CimInstance Win32_OperatingSystem).LastBootUpTime).ToString('d\\.hh\\:mm\\:ss')",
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
            "Get-CimInstance Win32_OperatingSystem | Format-List Caption, Version, BuildNumber",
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
            "[IO.DriveInfo]::new($env:SystemDrive) | Format-List Name, @{n='FreeGB';e={[math]::Round($_.AvailableFreeSpace/1GB,1)}}, @{n='TotalGB';e={[math]::Round($_.TotalSize/1GB,1)}}",
            [
                "df -h /",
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
            "$b=Get-CimInstance Win32_Battery; if($b){$b | Format-List EstimatedChargeRemaining, BatteryStatus}else{'No battery detected.'}",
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
            "(Get-Location).Path",
            [
                "pwd",
                "mostre o diretorio atual",
                "mostre a pasta atual",
                "show current directory",
                "print working directory",
            ]
        ),
        utility!(
            "[guid]::NewGuid().ToString()",
            [
                "uuidgen",
                "gere um uuid",
                "gerar um uuid",
                "generate a uuid",
                "create a uuid",
            ]
        ),
        utility!(
            "$env:PROCESSOR_ARCHITECTURE",
            [
                "arch",
                "mostre a arquitetura do computador",
                "show processor architecture",
            ]
        ),
    ];
}

#[cfg(windows)]
mod windows {
    use super::Utility;
    use anyhow::{Result, ensure};
    use std::{os::windows::process::CommandExt, process::Command};

    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

    impl Utility {
        pub fn command(&self) -> String {
            self.script.into()
        }

        pub fn execute(self, terminal: bool) -> Result<String> {
            let mut cmd = Command::new(crate::platform::powershell());
            cmd.arg("-NoProfile").env_remove("KEPLER_API_KEY");
            if let Some(home) = dirs::home_dir() {
                cmd.current_dir(home);
            }
            if terminal {
                cmd.args(["-NoExit", "-Command", self.script])
                    .creation_flags(CREATE_NEW_CONSOLE)
                    .spawn()?;
                return Ok(format!("Sent {} to a new Terminal window.", self.command()));
            }
            cmd.args([
                "-NonInteractive",
                "-Command",
                &format!("{}{}", crate::platform::UTF8, self.script),
            ]);
            let output = cmd.creation_flags(crate::platform::NO_WINDOW).output()?;
            ensure!(
                output.status.success(),
                "Windows could not complete the command."
            );
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        }
    }

    #[test]
    fn every_script_is_one_argument_and_parses() {
        for utility in super::UTILITIES {
            assert!(!utility.script.contains('"'), "{}", utility.script);
            let check = "[void][scriptblock]::Create($env:KEPLER_SCRIPT)";
            let status = Command::new(crate::platform::powershell())
                .args(["-NoProfile", "-NonInteractive", "-Command", check])
                .env("KEPLER_SCRIPT", utility.script)
                .status()
                .unwrap();
            assert!(status.success(), "{}", utility.script);
        }
    }
}
