//! Read-only setup checks. A project name is a label, never a path or a command.
use anyhow::{Context, Result, ensure};
use objc2::MainThreadMarker;
use objc2_app_kit::{NSModalResponseOK, NSOpenPanel};
use objc2_foundation::{NSString, ns_string};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq)]
pub enum Purpose<'a> {
    Learn,
    Check,
    Code,
    Branch(&'a str),
}

pub fn choose_folder(purpose: Purpose<'_>) -> Result<Option<PathBuf>> {
    let panel =
        NSOpenPanel::openPanel(MainThreadMarker::new().context("Choose a folder from Talk.")?);
    panel.setCanChooseDirectories(true);
    panel.setCanChooseFiles(false);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(false);
    let message = match purpose {
        Purpose::Learn => "Choose a project to save in my knowledge. Questions can send selected source excerpts to the remote service until you clear the reference. Exclude confidential files before importing.".to_string(),
        Purpose::Branch(name) => format!("Select the repository root to create ‘{name}’. Kepler will use it for branches in this chat."),
        Purpose::Code => "Choose the project folder to work in. Questions send file contents and approved command output from it to the remote service. You approve each edit and command.".to_string(),
        Purpose::Check => "Choose the project root to check for project files.".to_string(),
    };
    panel.setMessage(Some(&NSString::from_str(&message)));
    panel.setPrompt(Some(if purpose == Purpose::Learn {
        ns_string!("Learn project")
    } else {
        ns_string!("Select folder")
    }));
    if panel.runModal() != NSModalResponseOK {
        return Ok(None);
    }
    let url = panel.URL().context("No folder selected.")?;
    ensure!(url.isFileURL(), "Select a local folder.");
    let path = PathBuf::from(
        url.path()
            .context("Cannot read the folder path.")?
            .to_string(),
    );
    ensure!(
        path.is_absolute() && !path.to_string_lossy().chars().any(char::is_control),
        "Invalid folder."
    );
    Ok(Some(path))
}

const MANIFESTS: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "requirements.txt",
    "go.mod",
    "Gemfile",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "Package.swift",
    "CMakeLists.txt",
    "composer.json",
    "Dockerfile",
    "compose.yaml",
    "docker-compose.yml",
];

fn inspect(root: &Path) -> Result<String> {
    let meta = fs::symlink_metadata(root).context("The project folder is unavailable.")?;
    ensure!(meta.is_dir(), "Select the project folder again.");
    let mut found = Vec::new();
    for file in MANIFESTS {
        match fs::symlink_metadata(root.join(file)) {
            Ok(meta) if meta.is_file() => found.push(*file),
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e).context("Cannot check project files in this folder."),
        }
    }
    if found.is_empty() {
        Ok("No recognized project files at the top level. Check the selected root folder.".into())
    } else {
        Ok(format!("Project files found\n{}", found.join(", ")))
    }
}

pub const CHECKS: &[&str] = &["sw_vers", "arch", "df -h /"];

pub fn check(name: &str, folder: Option<&Path>) -> Result<String> {
    let files = folder.map(inspect).transpose()?;
    let mut report = format!("Local setup check · {name}\n");
    for name in CHECKS {
        let cmd = crate::utilities::Utility::find(name).context("Unknown setup check.")?;
        let output = cmd.execute(false)?;
        report.push_str(&format!("\n{}\n{output}\n", cmd.command()));
    }
    report.push('\n');
    report.push_str(
        files.as_deref().unwrap_or(
            "Mac only. To check a local copy, repeat your request and choose its folder.",
        ),
    );
    report.push_str(
        "\n\nNo files were changed. Project installation and setup scripts are not supported.",
    );
    Ok(report)
}

#[test]
fn checks_only_regular_manifest_names() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path();
    fs::write(root.join("package.json"), "private data").unwrap();
    std::os::unix::fs::symlink(root.join("package.json"), root.join("Cargo.toml")).unwrap();
    fs::create_dir(root.join("go.mod")).unwrap();
    assert_eq!(inspect(root).unwrap(), "Project files found\npackage.json");
    assert!(inspect(&root.join("missing")).is_err());
}
