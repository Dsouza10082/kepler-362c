//! The offline tacdb CLI (daemon stopped). Every call checks the bridge's
//! SHA-256 before running it (SPEC §10.2.4, §10.3.1 and §10.8.3).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::config::BridgeConfig;
use crate::error::{ErrorKind, StorageError, kind_for_code};

/// What the CLI printed and its exit status (-1 when killed by a signal).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOutput {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Exit status of `check` with integrity problems (OPERATIONS.md §2.4).
const EXIT_CHECK_PROBLEMS: i32 = 4;
/// Exit status of `restore` and `index create` with rejected input.
const EXIT_REJECTED_INPUT: i32 = 5;

/// Hashes the bridge and compares it with the pin: `bridge_missing` or `bridge_checksum`.
pub(crate) async fn verify_bridge(bridge: &BridgeConfig) -> Result<(), StorageError> {
    let binary = bridge.binary.clone();
    let digest = tokio::task::spawn_blocking(move || std::fs::read(&binary).map(Sha256::digest))
        .await
        .map_err(|error| StorageError::new(ErrorKind::Io, format!("hash task: {error}")))?;
    match digest {
        Ok(digest) if hex::encode(digest) == bridge.sha256_hex => Ok(()),
        Ok(digest) => Err(StorageError::with_code(
            ErrorKind::Unavailable,
            "bridge_checksum",
            format!(
                "{} has sha256 {}, pinned {}",
                bridge.binary.display(),
                hex::encode(digest),
                bridge.sha256_hex
            ),
        )),
        Err(error) => Err(StorageError::with_code(
            ErrorKind::Unavailable,
            "bridge_missing",
            format!("{}: {error}", bridge.binary.display()),
        )),
    }
}

/// Runs `tacdb <args>` after checking the binary's SHA-256.
pub async fn run_tacdb(bridge: &BridgeConfig, args: &[&OsStr]) -> Result<CliOutput, StorageError> {
    verify_bridge(bridge).await?;
    let mut command = tokio::process::Command::new(&bridge.binary);
    command.args(args).env_clear();
    // A Windows process needs SystemRoot; the SDK passes it to the bridge too.
    #[cfg(windows)]
    {
        if let Some(system_root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", system_root);
        }
        // CREATE_NO_WINDOW: a desktop application must not flash a console.
        command.creation_flags(0x0800_0000);
    }
    let output = command
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .map_err(|error| {
            StorageError::new(
                ErrorKind::Io,
                format!("run {}: {error}", bridge.binary.display()),
            )
        })?;
    Ok(CliOutput {
        status: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// `tacdb check --path <db> --full`: Ok only with `"ok": true`.
pub async fn check_full(bridge: &BridgeConfig, db: &Path) -> Result<(), StorageError> {
    let output = run_tacdb(
        bridge,
        &[os("check"), os("--path"), db.as_os_str(), os("--full")],
    )
    .await?;
    if output.status == EXIT_CHECK_PROBLEMS {
        return Err(StorageError::with_code(
            ErrorKind::Data,
            "check_problems",
            format!(
                "tacdb check --full {}: {}",
                db.display(),
                output.stdout.trim()
            ),
        ));
    }
    let report = expect_json(&output, "check", db)?;
    if report["ok"] == serde_json::Value::Bool(true) {
        Ok(())
    } else {
        Err(StorageError::with_code(
            ErrorKind::Data,
            "check_problems",
            format!(
                "tacdb check --full {}: {}",
                db.display(),
                report["problems"]
            ),
        ))
    }
}

/// `tacdb restore --from <image> --to <dest>`; the sidecar `<image>.manifest.json` must sit beside the image.
pub async fn restore_image(
    bridge: &BridgeConfig,
    image: &Path,
    dest: &Path,
) -> Result<(), StorageError> {
    let output = run_tacdb(
        bridge,
        &[
            os("restore"),
            os("--from"),
            image.as_os_str(),
            os("--to"),
            dest.as_os_str(),
        ],
    )
    .await?;
    if output.status == EXIT_REJECTED_INPUT {
        return Err(StorageError::with_code(
            ErrorKind::Validation,
            "restore_rejected",
            format!(
                "tacdb restore {}: {}",
                image.display(),
                output.stderr.trim()
            ),
        ));
    }
    expect_json(&output, "restore", dest).map(|_| ())
}

/// `tacdb backup --path <db> --out <out>` (writes `<out>` and `<out>.manifest.json`).
pub async fn backup_offline(
    bridge: &BridgeConfig,
    db: &Path,
    out: &Path,
) -> Result<(), StorageError> {
    let output = run_tacdb(
        bridge,
        &[
            os("backup"),
            os("--path"),
            db.as_os_str(),
            os("--out"),
            out.as_os_str(),
        ],
    )
    .await?;
    expect_json(&output, "backup", db).map(|_| ())
}

/// Outcome of `tacdb index create`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IndexCreate {
    Online,
    /// The declaration was not understood (the property-index probe's "unsupported").
    DeclarationRefused(String),
}

/// `tacdb index create --path <db> --definition <file>` with `declaration` written to a private temp file.
pub(crate) async fn index_create(
    bridge: &BridgeConfig,
    db: &Path,
    declaration: &serde_json::Value,
) -> Result<IndexCreate, StorageError> {
    let file = TempFile::write(&serde_json::to_vec_pretty(declaration).expect("json"))?;
    let output = run_tacdb(
        bridge,
        &[
            os("index"),
            os("create"),
            os("--path"),
            db.as_os_str(),
            os("--definition"),
            file.path.as_os_str(),
        ],
    )
    .await?;
    drop(file);
    if output.status == EXIT_REJECTED_INPUT && output.stderr.contains("index definition") {
        return Ok(IndexCreate::DeclarationRefused(
            output.stderr.trim().to_owned(),
        ));
    }
    let status = expect_json(&output, "index create", db)?;
    match status["state"].as_str() {
        Some("online") => Ok(IndexCreate::Online),
        other => Err(StorageError::with_code(
            ErrorKind::Index,
            "index_not_online",
            format!(
                "index {} is {other:?} after create: {status}",
                declaration["name"]
            ),
        )),
    }
}

/// `tacdb index list`: names of the declared indexes.
pub async fn index_list(bridge: &BridgeConfig, db: &Path) -> Result<Vec<String>, StorageError> {
    let output = run_tacdb(
        bridge,
        &[os("index"), os("list"), os("--path"), db.as_os_str()],
    )
    .await?;
    let list = expect_json(&output, "index list", db)?;
    Ok(list["indexes"]
        .as_array()
        .map(|indexes| {
            indexes
                .iter()
                .filter_map(|index| index["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default())
}

/// `tacdb index status`: the state (`online`, `building`, `failed`…) or the error code.
pub(crate) async fn index_state(
    bridge: &BridgeConfig,
    db: &Path,
    name: &str,
) -> Result<String, StorageError> {
    let output = run_tacdb(
        bridge,
        &[
            os("index"),
            os("status"),
            os("--path"),
            db.as_os_str(),
            os("--name"),
            OsStr::new(name),
        ],
    )
    .await?;
    match expect_json(&output, "index status", db) {
        Ok(status) => Ok(status["state"].as_str().unwrap_or("unknown").to_owned()),
        Err(error) if error.code.as_deref() == Some("INDEX_NOT_FOUND") => Ok("missing".to_owned()),
        Err(error) => Err(error),
    }
}

fn os(text: &str) -> &OsStr {
    OsStr::new(text)
}

/// The JSON report of a successful command, or the error printed as `tacdb: CODE: message`.
fn expect_json(
    output: &CliOutput,
    command: &str,
    db: &Path,
) -> Result<serde_json::Value, StorageError> {
    if output.status == 0 {
        return serde_json::from_str(output.stdout.trim()).map_err(|error| {
            StorageError::new(
                ErrorKind::Io,
                format!("tacdb {command}: unreadable report: {error}"),
            )
        });
    }
    let code = stderr_code(&output.stderr);
    let kind = code.as_deref().map_or(ErrorKind::Io, kind_for_code);
    Err(StorageError {
        kind,
        code,
        message: format!(
            "tacdb {command} {} exited with {}: {}",
            db.display(),
            output.status,
            output.stderr.trim()
        ),
        commit_token: None,
    })
}

/// `tacdb: LOCKED: …` → `LOCKED`.
fn stderr_code(stderr: &str) -> Option<String> {
    let rest = stderr.trim().strip_prefix("tacdb: ")?;
    let code = rest.split(':').next()?;
    let valid = !code.is_empty() && code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_');
    valid.then(|| code.to_owned())
}

/// A private file in the system temp dir, removed on drop.
struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn write(bytes: &[u8]) -> Result<Self, StorageError> {
        use std::io::Write;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let name: OsString = format!("xt-index-{}-{nanos}-{seq}.json", std::process::id()).into();
        let path = std::env::temp_dir().join(name);
        let mut file =
            xt_platform::private_file(std::fs::OpenOptions::new().write(true).create_new(true))
                .open(&path)
                .map_err(|error| {
                    StorageError::new(ErrorKind::Io, format!("{}: {error}", path.display()))
                })?;
        file.write_all(bytes).map_err(|error| {
            StorageError::new(ErrorKind::Io, format!("{}: {error}", path.display()))
        })?;
        Ok(Self { path })
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
