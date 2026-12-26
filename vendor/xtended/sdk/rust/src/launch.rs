//! Verified launch of a single local bridge process.
//!
//! A caller owns the returned process and its pipes. It must close stdin when
//! it is done and await the child to reap it.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

#[cfg(unix)]
use std::fs::Metadata;
#[cfg(any(unix, windows))]
use std::fs::{self, File};
#[cfg(any(unix, windows))]
use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
#[cfg(any(unix, windows))]
use std::path::{Component, Path};
#[cfg(any(unix, windows))]
use std::process::Stdio;

#[cfg(any(unix, windows))]
use sha2::Digest;
use thiserror::Error;
use tokio::process::Child;
#[cfg(any(unix, windows))]
use tokio::process::Command;

/// Do not open a console window for the bridge.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const FILE_SHARE_READ: u32 = 0x1;
#[cfg(windows)]
const FILE_SHARE_WRITE: u32 = 0x2;
#[cfg(windows)]
const FILE_SHARE_DELETE: u32 = 0x4;
#[cfg(windows)]
const FILE_READ_ATTRIBUTES: u32 = 0x80;
#[cfg(windows)]
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// A caller-pinned checksum of the bridge executable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sha256([u8; 32]);

impl Sha256 {
    /// Use the 32 raw bytes of a SHA-256 digest.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Parse exactly 64 ASCII hexadecimal digits.
    pub fn from_hex(input: &str) -> Result<Self, LaunchError> {
        if input.len() != 64 {
            return Err(LaunchError::InvalidDigest);
        }
        let mut digest = [0_u8; 32];
        let (pairs, _) = input.as_bytes().as_chunks::<2>();
        for (byte, pair) in digest.iter_mut().zip(pairs) {
            let high = hex(pair[0]).ok_or(LaunchError::InvalidDigest)?;
            let low = hex(pair[1]).ok_or(LaunchError::InvalidDigest)?;
            *byte = (high << 4) | low;
        }
        Ok(Self(digest))
    }
}

fn hex(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// How the bridge's diagnostics reach the caller.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum StderrMode {
    /// Send diagnostics to the parent's stderr.
    #[default]
    Inherit,
    /// Pipe diagnostics. The owner must drain this pipe while the child runs.
    Piped,
}

/// Explicit local inputs for launching a bridge.
pub struct LaunchOptions {
    pub database_path: PathBuf,
    pub binary_path: PathBuf,
    pub expected_sha256: Sha256,
    /// Additional bridge arguments passed as separate argv entries.
    pub bridge_args: Vec<OsString>,
    /// The complete environment to pass to the child.
    pub environment: Vec<(OsString, OsString)>,
    pub stderr: StderrMode,
}

impl LaunchOptions {
    /// Require a database path, executable path, and expected checksum.
    pub fn new(
        database_path: impl Into<PathBuf>,
        binary_path: impl Into<PathBuf>,
        expected_sha256: Sha256,
    ) -> Self {
        Self {
            database_path: database_path.into(),
            binary_path: binary_path.into(),
            expected_sha256,
            bridge_args: Vec::new(),
            environment: Vec::new(),
            stderr: StderrMode::Inherit,
        }
    }
}

/// A preflight or launch failure before handing the child to its owner.
#[derive(Debug, Error)]
pub enum LaunchError {
    #[error("the bridge launcher is unsupported on this platform")]
    UnsupportedPlatform,
    #[error("bridge checksum must be 64 hexadecimal digits")]
    InvalidDigest,
    #[error("bridge binary path must be absolute and contain no parent components")]
    InvalidBinaryPath,
    #[error("bridge binary must resolve to an executable regular file")]
    InvalidExecutable,
    #[error("bridge binary is writable by group or others")]
    WritableBinary,
    #[error("bridge binary directory is writable by group or others")]
    WritableParent,
    #[error("bridge executable or directory changed during verification")]
    ExecutableChanged,
    #[error("bridge executable does not match the expected SHA-256")]
    DigestMismatch,
    #[error("bridge verification I/O failed: {0}")]
    VerifyIo(#[from] io::Error),
    #[error("bridge launch requires a Tokio runtime with process I/O")]
    RuntimeUnavailable,
    #[error("bridge verification task failed: {0}")]
    VerificationTask(#[source] tokio::task::JoinError),
    #[error("could not spawn the bridge: {0}")]
    Spawn(#[source] io::Error),
}

/// Verify and spawn the canonical executable on Unix and Windows.
///
/// Run this on a Tokio runtime with process I/O enabled. Verification runs on
/// its blocking pool. The child uses stdin and stdout pipes. The caller owns
/// the child and any requested stderr pipe.
pub async fn launch(options: LaunchOptions) -> Result<Child, LaunchError> {
    #[cfg(not(any(unix, windows)))]
    {
        drop(options);
        Err(LaunchError::UnsupportedPlatform)
    }

    #[cfg(any(unix, windows))]
    {
        let runtime =
            tokio::runtime::Handle::try_current().map_err(|_| LaunchError::RuntimeUnavailable)?;
        let LaunchOptions {
            database_path,
            binary_path,
            expected_sha256,
            bridge_args,
            environment,
            stderr,
        } = options;
        let verified = runtime
            .spawn_blocking(move || verify_binary(&binary_path, expected_sha256))
            .await
            .map_err(LaunchError::VerificationTask)??;
        // On Windows the verified handle denies writes, renames and deletes
        // until the child has been created from the same file.
        #[cfg(unix)]
        let canonical = verified;
        #[cfg(windows)]
        let (canonical, held) = verified;
        #[cfg(windows)]
        let environment = windows_environment(environment, std::env::var_os("SystemRoot"));
        let mut command = Command::new(canonical);
        command
            .args(["bridge", "--stdio", "--path"])
            .arg(database_path)
            .args(bridge_args)
            .env_clear()
            .envs(environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(match stderr {
                StderrMode::Inherit => Stdio::inherit(),
                StderrMode::Piped => Stdio::piped(),
            });
        #[cfg(windows)]
        command.creation_flags(CREATE_NO_WINDOW);
        let child = command.spawn().map_err(LaunchError::Spawn);
        #[cfg(windows)]
        drop(held);
        child
    }
}

/// Add the process `SystemRoot` unless the caller already supplied one.
///
/// Windows needs it to load system libraries. Nothing else is inherited.
#[cfg(windows)]
fn windows_environment(
    mut given: Vec<(OsString, OsString)>,
    system_root: Option<OsString>,
) -> Vec<(OsString, OsString)> {
    let present = given.iter().any(|(key, _)| {
        key.to_str()
            .is_some_and(|key| key.eq_ignore_ascii_case("SystemRoot"))
    });
    if let (false, Some(root)) = (present, system_root) {
        given.push(("SystemRoot".into(), root));
    }
    given
}

/// Verify the binary and return the held handle, for tests of the sharing lock.
#[doc(hidden)]
#[cfg(windows)]
pub fn verify_for_test(path: &Path, expected: Sha256) -> Result<File, LaunchError> {
    verify_binary(path, expected).map(|(_, file)| file)
}

#[cfg(any(unix, windows))]
fn digest_of(file: &mut File) -> Result<Sha256, LaunchError> {
    let mut hash = sha2::Sha256::new();
    let mut buffer = [0_u8; 32 << 10];
    loop {
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => hash.update(&buffer[..read]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Sha256::from_bytes(hash.finalize().into()))
}

/// Verify the executable on Windows and return it with the handle that was
/// hashed.
///
/// The handle is opened with `FILE_SHARE_READ` only, so no writer, rename or
/// delete can succeed while it lives. The parent directory handle serves only
/// the DACL check.
#[cfg(windows)]
fn verify_binary(path: &Path, expected: Sha256) -> Result<(PathBuf, File), LaunchError> {
    // Verbatim (`\\?\`) paths keep `..` as a normal component, so test for it too.
    if !path.is_absolute()
        || path
            .components()
            .any(|part| part == Component::ParentDir || part.as_os_str() == "..")
    {
        return Err(LaunchError::InvalidBinaryPath);
    }
    let canonical = fs::canonicalize(path)?;
    let is_exe = canonical
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
    let listed = fs::symlink_metadata(&canonical)?;
    if !is_exe || !listed.is_file() || listed.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(LaunchError::InvalidExecutable);
    }
    let parent = canonical.parent().ok_or(LaunchError::InvalidExecutable)?;

    let mut file = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(&canonical)?;
    let directory = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(parent)?;
    if !file.metadata()?.is_file() {
        return Err(LaunchError::InvalidExecutable);
    }
    if !tacdb_winsec::untrusted_writers(&file, tacdb_winsec::Entry::File)?.is_empty() {
        return Err(LaunchError::WritableBinary);
    }
    if !tacdb_winsec::untrusted_writers(&directory, tacdb_winsec::Entry::Directory)?.is_empty() {
        return Err(LaunchError::WritableParent);
    }
    drop(directory);
    if digest_of(&mut file)? != expected {
        return Err(LaunchError::DigestMismatch);
    }

    // The path must still name the file that was hashed and is now held.
    let held_id = tacdb_winsec::file_id(&file)?;
    let current = fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .open(&canonical)?;
    if tacdb_winsec::file_id(&current)? != held_id {
        return Err(LaunchError::ExecutableChanged);
    }
    Ok((canonical, file))
}

#[cfg(unix)]
fn verify_binary(path: &Path, expected: Sha256) -> Result<PathBuf, LaunchError> {
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(LaunchError::InvalidBinaryPath);
    }
    let canonical = fs::canonicalize(path)?;
    let parent = canonical.parent().ok_or(LaunchError::InvalidExecutable)?;
    let listed = fs::symlink_metadata(&canonical)?;
    verify_file(&listed)?;
    let directory = fs::symlink_metadata(parent)?;
    verify_directory(&directory)?;

    let mut file = File::open(&canonical)?;
    let opened = file.metadata()?;
    verify_file(&opened)?;
    if !same_entry(&listed, &opened) {
        return Err(LaunchError::ExecutableChanged);
    }
    if digest_of(&mut file)? != expected {
        return Err(LaunchError::DigestMismatch);
    }

    let current = fs::symlink_metadata(&canonical)?;
    verify_file(&current)?;
    let current_directory = fs::symlink_metadata(parent)?;
    verify_directory(&current_directory)?;
    if !same_entry(&directory, &current_directory)
        || !same_entry(&opened, &current)
        || opened.size() != current.size()
        || (opened.mtime(), opened.mtime_nsec()) != (current.mtime(), current.mtime_nsec())
        || (opened.ctime(), opened.ctime_nsec()) != (current.ctime(), current.ctime_nsec())
    {
        return Err(LaunchError::ExecutableChanged);
    }
    Ok(canonical)
}

#[cfg(unix)]
fn verify_directory(metadata: &Metadata) -> Result<(), LaunchError> {
    if !metadata.is_dir() {
        return Err(LaunchError::ExecutableChanged);
    }
    if metadata.mode() & 0o022 != 0 {
        return Err(LaunchError::WritableParent);
    }
    Ok(())
}

#[cfg(unix)]
fn verify_file(metadata: &Metadata) -> Result<(), LaunchError> {
    if !metadata.is_file() || metadata.mode() & 0o111 == 0 {
        return Err(LaunchError::InvalidExecutable);
    }
    if metadata.mode() & 0o022 != 0 {
        return Err(LaunchError::WritableBinary);
    }
    Ok(())
}

#[cfg(unix)]
fn same_entry(left: &Metadata, right: &Metadata) -> bool {
    (left.dev(), left.ino()) == (right.dev(), right.ino())
}
