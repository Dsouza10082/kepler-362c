use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "macos") {
        link_swift();
    }

    println!("cargo:rerun-if-env-changed=KEPLER_STORAGE_REPO");
    let repo = env::var_os("KEPLER_STORAGE_REPO")
        .map(PathBuf::from)
        .unwrap_or_else(|| "../../TACFLOW/tac-db".into())
        .canonicalize()
        .expect("Set KEPLER_STORAGE_REPO to the storage engine checkout");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("kepler-storage");
    let inputs = Command::new("go")
        .current_dir(&repo)
        .args([
            "list",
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
    build.current_dir(repo).args(["build", "-trimpath"]);
    if env::var_os("CARGO_CFG_WINDOWS").is_some() {
        // A static engine with no C toolchain, without version stamps from a parent checkout.
        build.env("CGO_ENABLED", "0").arg("-buildvcs=false");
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
