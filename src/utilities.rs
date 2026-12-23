//! Only literal, read-only system commands. User text never enters a script or argv.
use anyhow::{Result, ensure};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utility {
    path: &'static str,
    args: &'static [&'static str],
    terminal: &'static str,
    phrases: &'static [&'static str],
}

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
    pub fn find(name: &str) -> Option<Self> {
        UTILITIES
            .iter()
            .copied()
            .find(|u| u.phrases.contains(&name) || (name.starts_with('/') && u.command() == name))
    }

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
