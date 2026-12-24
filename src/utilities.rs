//! Questions about this Mac that a read-only system program answers at once.
use anyhow::{Result, ensure};
use std::{path::PathBuf, process::Command};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Utility {
    path: &'static str,
    args: &'static [&'static str],
    phrases: &'static [&'static str],
}

macro_rules! utility {
    ($path:literal, [$($arg:literal),*], [$($phrase:literal),+ $(,)?]) => {
        Utility {
            path: $path,
            args: &[$($arg),*],
            phrases: &[$($phrase),+],
        }
    };
}

const UTILITIES: &[Utility] = &[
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
    utility!("/bin/df", ["-h"], ["df -h"]),
    // The system volume alone would show a full disk as half empty.
    utility!(
        "/bin/df",
        ["-h", "/System/Volumes/Data"],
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
            .find(|u| u.phrases.contains(&name))
    }

    /// The output as a code block, which keeps its columns. None is the home folder.
    pub fn answer(self, folder: Option<PathBuf>) -> Result<String> {
        let mut program = Command::new(self.path);
        program.args(self.args).env_remove("KEPLER_API_KEY");
        if let Some(folder) = folder.or_else(dirs::home_dir) {
            program.env_remove("PWD").current_dir(folder);
        }
        let output = program.output()?;
        ensure!(
            output.status.success(),
            "macOS could not complete the command."
        );
        let text = String::from_utf8_lossy(&output.stdout);
        Ok(format!("```text\n{}\n```", text.trim_end()))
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
    let place = folder.path().canonicalize().unwrap();
    let text = Utility::find("pwd").unwrap().answer(Some(place.clone()));
    assert!(text.unwrap().contains(place.to_str().unwrap()));
    assert!(
        Utility::find("pwd")
            .unwrap()
            .answer(Some(place.join("none")))
            .is_err()
    );
}
