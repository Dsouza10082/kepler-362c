use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn version() {
    // Track the active branch as well as HEAD, including linked worktrees.
    for file in [
        "src",
        "windows/src",
        "vendor/xtended",
        "crates/kepler-privacy/src",
        "Cargo.toml",
        "Cargo.lock",
        "packaging/Info.plist",
        "scripts/storage-revision",
    ] {
        println!("cargo:rerun-if-changed={file}");
    }
    let head = git(&["symbolic-ref", "-q", "HEAD"]);
    for name in std::iter::once("HEAD").chain(head.as_deref()) {
        if let Some(path) = git(&["rev-parse", "--git-path", name]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    let mut revision =
        git(&["rev-parse", "--short=12", "HEAD"]).unwrap_or_else(|| "unknown".into());
    if git(&[
        "status",
        "--porcelain",
        "--untracked-files=normal",
        "--",
        "src",
        "windows",
        "vendor/xtended",
        "crates",
        "build.rs",
        "Cargo.toml",
        "Cargo.lock",
        "packaging",
    ])
    .is_some_and(|s| !s.is_empty())
    {
        revision.push_str("-dirty");
    }
    let number = git(&["rev-list", "--count", "HEAD"]).unwrap_or_else(|| "1".into());
    println!("cargo:rustc-env=KEPLER_REVISION={revision}");
    println!("cargo:rustc-env=KEPLER_BUILD={number}");
}

fn main() {
    version();
    if env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos") {
        link_swift();
    }

    println!("cargo:rerun-if-env-changed=KEPLER_STORAGE_REPO");
    let repo = env::var_os("KEPLER_STORAGE_REPO")
        .map(PathBuf::from)
        .unwrap_or_else(|| "../../TACFLOW/tac-db".into())
        .canonicalize()
        .expect("Set KEPLER_STORAGE_REPO to the storage engine checkout");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") && repo.join(".git").exists() {
        let expected = include_str!("scripts/storage-revision").trim();
        let actual = Command::new("git")
            .current_dir(&repo)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("Git is required to verify the storage checkout");
        if !actual.status.success() || String::from_utf8_lossy(&actual.stdout).trim() != expected {
            if env::var_os("KEPLER_STORAGE_REPO").is_none() {
                panic!(
                    "Storage checkout differs from {expected}. Set KEPLER_STORAGE_REPO to an explicit checkout or run scripts/prepare-macos.sh."
                );
            }
            println!("cargo:warning=Using custom storage checkout instead of {expected}");
        }
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("kepler-storage");
    let inputs = Command::new("go")
        .env("GOWORK", "off")
        .current_dir(&repo)
        .args([
            "list",
            "-mod=readonly",
            "-deps",
            "-f",
            "{{if .Module}}{{if .Module.Main}}{{.Dir}}{{end}}{{end}}",
            "./cmd/tacdb",
        ])
        .output()
        .expect("Go is required to build the storage bridge");
    assert!(
        inputs.status.success(),
        "{}",
        String::from_utf8_lossy(&inputs.stderr)
    );
    for dir in String::from_utf8_lossy(&inputs.stdout)
        .lines()
        .filter(|s| !s.is_empty())
    {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|s| s == "go") {
                println!("cargo:rerun-if-changed={}", path.display());
            }
        }
    }
    for file in ["go.mod", "go.sum", ".git/HEAD", ".git/refs/heads/main"] {
        let path = repo.join(file);
        if path.is_file() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
    let mut build = Command::new("go");
    build.current_dir(repo).env("GOWORK", "off").args([
        "build",
        "-trimpath",
        "-mod=readonly",
        "-buildvcs=false",
    ]);
    if env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // A static engine with no C toolchain, without version stamps from a parent checkout.
        build.env("CGO_ENABLED", "0");
    }
    assert!(
        build
            .arg("-o")
            .arg(&out)
            .arg("./cmd/tacdb")
            .status()
            .unwrap()
            .success()
    );
    println!(
        "cargo:rustc-env=STORAGE_DIGEST={:x}",
        Sha256::digest(fs::read(out).unwrap())
    );
}

fn link_swift() {
    // The ScreenCaptureKit bridge also works with standalone Command Line Tools.
    // Ask xcrun for the actual toolchain instead of assuming an Xcode.app layout.
    println!("cargo:rerun-if-env-changed=DEVELOPER_DIR");
    let swift = Command::new("xcrun")
        .args(["--find", "swiftc"])
        .output()
        .expect("Install the macOS Command Line Tools");
    assert!(
        swift.status.success(),
        "swiftc is required for ScreenCaptureKit"
    );
    let compiler = PathBuf::from(String::from_utf8(swift.stdout).unwrap().trim());
    let libs = compiler
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("lib/swift/macosx");
    println!("cargo:rustc-link-search=native={}", libs.display());
}
