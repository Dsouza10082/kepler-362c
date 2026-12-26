//! Simulated tools `sim.read`, `sim.write`, `sim.verify` over `--sim-workspace` (spec-mãe §11.5).

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use sha2::{Digest, Sha256};
use xt_domain::event::ToolResult;
use xt_domain::ids::CallId;
use xt_domain::plan::ABSENT;

/// Append-only effect ledger in the workspace root: lines `call_id␟path␟sha256\n`, fsync'd. A last
/// line without its `\n` is an append cut short (crash, short write): it is not an entry, and the
/// next append drops it first.
pub const LEDGER_FILE: &str = ".sim-effects.log";
/// Maximum size of `ToolResult::Read::preview`, in bytes.
pub const PREVIEW_BYTES: usize = 4096;
const SEP: char = '\u{1f}';

pub struct SimWorkspace {
    root: PathBuf,
    /// Serialises ledger lookup + file write + ledger append (up to 4 tools run in parallel).
    write_lock: Mutex<()>,
}

impl SimWorkspace {
    /// `root` must be an existing directory. Creates the ledger when absent, so that it always
    /// exists and every alias of it (another case or Unicode folding of its name on a
    /// case-insensitive filesystem, a hard link) resolves to that same file, which `resolve` refuses.
    pub fn open(root: &Path) -> io::Result<Self> {
        let root = fs::canonicalize(root)?;
        if !root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "sim workspace is not a directory",
            ));
        }
        ensure_ledger(&root)?;
        Ok(Self {
            root,
            write_lock: Mutex::new(()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn read(&self, path: &str) -> ToolResult {
        let full = match self.resolve(path) {
            Ok(full) => full,
            Err(error) => return ToolResult::Failed { error },
        };
        match fs::read(&full) {
            Ok(bytes) => ToolResult::Read {
                sha256: Some(sha_hex(&bytes)),
                bytes: bytes.len() as u64,
                preview: preview(&bytes),
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => ToolResult::Read {
                sha256: None,
                bytes: 0,
                preview: String::new(),
            },
            Err(e) => ToolResult::Failed {
                error: format!("read {path}: {e}"),
            },
        }
    }

    /// sha256 hex of the current content, or `ABSENT` (also for paths that are not valid workspace paths).
    pub fn preimage(&self, path: &str) -> String {
        self.resolve(path)
            .ok()
            .and_then(|full| current_sha(&full).ok().flatten())
            .unwrap_or_else(|| ABSENT.to_string())
    }

    /// Ledger-first idempotence: a `call_id` already in the ledger returns its recorded result
    /// without touching the file. Otherwise checks the preimage, opens the ledger for the append
    /// (a ledger that cannot be opened is `Failed`, with the file untouched), writes the file
    /// (atomically, fsync'd), appends to the ledger with `sync_all`, and returns `Written`.
    pub fn write(
        &self,
        call_id: CallId,
        path: &str,
        content: &str,
        expected_preimage: Option<&str>,
    ) -> ToolResult {
        let _guard = self
            .write_lock
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let call = call_id.to_string();
        match self.ledger_lookup(&call) {
            Ok(Some(sha256)) => return ToolResult::Written { sha256 },
            Ok(None) => {}
            Err(e) => {
                return ToolResult::Failed {
                    error: format!("ledger: {e}"),
                };
            }
        }
        let full = match self.resolve(path) {
            Ok(full) => full,
            Err(error) => return ToolResult::Failed { error },
        };
        let target = sha_hex(content.as_bytes());
        let actual = match current_sha(&full) {
            Ok(sha) => sha.unwrap_or_else(|| ABSENT.to_string()),
            Err(e) => {
                return ToolResult::Failed {
                    error: format!("read {path}: {e}"),
                };
            }
        };
        // A crash between the file write and the ledger append leaves the target content in place:
        // that is the effect already done, not a changed preimage.
        if actual != target
            && let Some(expected) = expected_preimage
            && expected != actual
        {
            return ToolResult::PreimageChanged {
                expected: expected.to_string(),
                actual,
            };
        }
        // Opened before the file is touched: a ledger that cannot take the append at all
        // (permissions, a persistent error) fails the call with no effect, instead of every write
        // going through unrecorded.
        let mut ledger = match self.open_ledger() {
            Ok(ledger) => ledger,
            Err(e) => {
                return ToolResult::Failed {
                    error: format!("ledger: {e}"),
                };
            }
        };
        if actual != target
            && let Err(e) = write_file(&self.root, &full, content)
        {
            return ToolResult::Failed {
                error: format!("write {path}: {e}"),
            };
        }
        // The file is written and fsync'd: that is the effect, and `Failed` would hide it. If the
        // append itself fails (full disk, I/O error), the call is still `Written`; a retry of the
        // same call_id finds the content in place and records it then (decision 9), exactly as
        // after a crash between the file write and the append. The failure is logged.
        if let Err(e) = append_entry(&mut ledger, &call, path, &target) {
            tracing::error!(call_id = %call, %path, error = %e, "sim.write: ledger append failed after the file was written; the call is still Written");
        }
        ToolResult::Written { sha256: target }
    }

    pub fn verify(&self, path: &str, contains: &str) -> ToolResult {
        let full = match self.resolve(path) {
            Ok(full) => full,
            Err(error) => return ToolResult::Failed { error },
        };
        match fs::read(&full) {
            Ok(bytes) => {
                let ok = String::from_utf8_lossy(&bytes).contains(contains);
                let detail = if ok {
                    format!("{path} contains {contains:?}")
                } else {
                    format!("{path} does not contain {contains:?}")
                };
                ToolResult::Verified { ok, detail }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => ToolResult::Verified {
                ok: false,
                detail: format!("{path} is absent"),
            },
            Err(e) => ToolResult::Failed {
                error: format!("read {path}: {e}"),
            },
        }
    }

    /// Every complete ledger line as (call_id, path, sha256), in append order. An unterminated
    /// last line is ignored; a malformed complete line is `InvalidData`.
    pub fn ledger_entries(&self) -> io::Result<Vec<(String, String, String)>> {
        let bytes = match fs::read(self.root.join(LEDGER_FILE)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let text = std::str::from_utf8(&bytes[..complete_len(&bytes)])
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        text.lines().map(parse_entry).collect()
    }

    fn ledger_lookup(&self, call: &str) -> io::Result<Option<String>> {
        Ok(self
            .ledger_entries()?
            .into_iter()
            .find(|(c, _, _)| c == call)
            .map(|(_, _, sha)| sha))
    }

    /// Called under `write_lock`: the ledger, open for the next append. Drops an unterminated tail
    /// first, so a cut append can never glue onto the next line nor become an entry.
    fn open_ledger(&self) -> io::Result<fs::File> {
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(self.root.join(LEDGER_FILE))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let complete = complete_len(&bytes);
        if complete < bytes.len() {
            // Windows grants no truncation through an append handle.
            OpenOptions::new()
                .write(true)
                .open(self.root.join(LEDGER_FILE))?
                .set_len(complete as u64)?;
        }
        Ok(file)
    }

    /// Relative, non-empty, normalized (`a/b`, never `a/./b`, `a//b` or `a/`), only normal
    /// components, no symlink anywhere along the existing part of the path, and never the ledger:
    /// neither by name (any case) nor by identity (same `dev`/`ino`, which also catches the
    /// aliases a case-insensitive filesystem folds to the ledger's name, and hard links).
    ///
    /// The checks are a snapshot: a process outside the runtime with write access to the
    /// workspace can swap a component for a symlink between `resolve` and the open or rename that
    /// follows (TOCTOU); closing that would take `openat` with `O_NOFOLLOW` along the whole path.
    /// `write_lock` only serialises writes through this instance: two `SimWorkspace`s opened on
    /// the same root do not share it.
    fn resolve(&self, path: &str) -> Result<PathBuf, String> {
        if path.is_empty() {
            return Err("empty path".to_string());
        }
        if path.contains(SEP) || path.contains('\n') {
            return Err(format!("invalid character in path {path:?}"));
        }
        let rel = Path::new(path);
        let mut names = Vec::new();
        for component in rel.components() {
            match component {
                Component::Normal(name) => names.push(name.to_string_lossy()),
                Component::ParentDir => return Err(format!("`..` is not allowed: {path}")),
                _ => return Err(format!("path must be relative: {path}")),
            }
        }
        // `Path::components` silently drops inner `.`, repeated and trailing separators.
        if names.join("/") != path {
            return Err(format!("path is not normalized: {path:?}"));
        }
        if names.first().is_some_and(|first| is_ledger_name(first)) {
            return Err("the effect ledger is not a workspace file".to_string());
        }
        // `name:stream` reaches the data of another file on NTFS.
        if cfg!(windows) && path.contains(':') {
            return Err(format!("invalid character in path {path:?}"));
        }
        let ledger = xt_platform::file_identity(&self.root.join(LEDGER_FILE)).ok();
        let mut current = self.root.clone();
        for name in &names {
            current.push(name.as_ref());
            match fs::symlink_metadata(&current) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(format!("symlinks are not allowed: {path}"));
                }
                Ok(_)
                    if ledger.is_some() && xt_platform::file_identity(&current).ok() == ledger =>
                {
                    return Err("the effect ledger is not a workspace file".to_string());
                }
                Ok(_) => {}
                // Nothing below an absent component exists either.
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return Err(format!("{path}: {e}")),
            }
        }
        Ok(self.root.join(rel))
    }
}

/// One ledger line on a ledger from `open_ledger`, with `sync_all`.
fn append_entry(ledger: &mut fs::File, call: &str, path: &str, sha256: &str) -> io::Result<()> {
    ledger.write_all(format!("{call}{SEP}{path}{SEP}{sha256}\n").as_bytes())?;
    ledger.sync_all()
}

/// Length of the ledger up to and including its last `\n`.
fn complete_len(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |last| last + 1)
}

/// `call_id␟path␟sha256`, with a non-empty call_id and path and a 64-char lowercase hex sha256.
fn parse_entry(line: &str) -> io::Result<(String, String, String)> {
    let mut parts = line.split(SEP);
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(call), Some(path), Some(sha), None)
            if !call.is_empty() && !path.is_empty() && is_sha256_hex(sha) =>
        {
            Ok((call.to_string(), path.to_string(), sha.to_string()))
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "malformed ledger line",
        )),
    }
}

fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The ledger's name in any case, including the Unicode foldings that `to_lowercase` alone misses
/// (`ſ` upper-cases to `S`).
fn is_ledger_name(name: &str) -> bool {
    name.to_lowercase() == LEDGER_FILE || name.to_uppercase().to_lowercase() == LEDGER_FILE
}

/// Creates an empty ledger (fsync'd, with its directory entry) when absent; an existing one must
/// be a regular file.
fn ensure_ledger(root: &Path) -> io::Result<()> {
    let ledger = root.join(LEDGER_FILE);
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&ledger)
    {
        Ok(file) => {
            file.sync_all()?;
            sync_dir(root)
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if fs::symlink_metadata(&ledger)?.file_type().is_file() {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the effect ledger is not a regular file",
                ))
            }
        }
        Err(e) => Err(e),
    }
}

/// Makes the directory's entries (created, renamed) durable.
fn sync_dir(dir: &Path) -> io::Result<()> {
    xt_platform::sync_dir(dir)
}

fn sha_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn current_sha(full: &Path) -> io::Result<Option<String>> {
    match fs::read(full) {
        Ok(bytes) => Ok(Some(sha_hex(&bytes))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Atomic replace, so a crash or a full disk never leaves the target truncated and concurrent
/// readers see either the old or the new content: the content goes to a temporary in the target's
/// directory, is fsync'd and renamed over the target, then the directory is fsync'd (best effort:
/// after the rename the effect is done, see `replace_with`). Directories created on the way are
/// fsync'd into their parents. An existing target keeps its permissions. On error the temporary
/// is removed.
fn write_file(root: &Path, full: &Path, content: &str) -> io::Result<()> {
    let parent = full.parent().unwrap_or(root);
    create_dirs(root, parent)?;
    let (tmp, file) = create_temporary(parent)?;
    let result = replace_with(file, &tmp, full, parent, content);
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn replace_with(
    mut file: fs::File,
    tmp: &Path,
    full: &Path,
    parent: &Path,
    content: &str,
) -> io::Result<()> {
    file.write_all(content.as_bytes())?;
    match fs::metadata(full) {
        Ok(meta) => file.set_permissions(meta.permissions())?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    file.sync_all()?;
    drop(file);
    fs::rename(tmp, full)?;
    // The rename happened: the target already has the new content, which is the effect. An error
    // here only means the new directory entry may not survive a crash, so, as with a failed ledger
    // append, the write still goes on to the ledger and reports `Written`; returning `Err` would
    // report `Failed` for a file that was in fact replaced.
    let _ = sync_dir(parent);
    Ok(())
}

/// A new temporary in `dir`. Its name carries `SEP`, which `resolve` never accepts, so no tool
/// can read, write or verify it.
fn create_temporary(dir: &Path) -> io::Result<(PathBuf, fs::File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        // SEP keeps the name outside what a tool may ask for; NTFS refuses control characters,
        // and there `create_new` alone keeps an existing file safe.
        let mark = if cfg!(windows) { '~' } else { SEP };
        let tmp = dir.join(format!(".sim-tmp{mark}{}-{n}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            // Left behind by a crashed process that had the same pid: take the next name.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

/// `create_dir_all` from the workspace root, fsync'ing each new directory into its parent.
fn create_dirs(root: &Path, dir: &Path) -> io::Result<()> {
    let rel = dir
        .strip_prefix(root)
        .map_err(|_| io::Error::other("directory outside the sim workspace"))?;
    let mut current = root.to_path_buf();
    for component in rel.components() {
        let parent = current.clone();
        current.push(component);
        match fs::create_dir(&current) {
            Ok(()) => sync_dir(&parent)?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// First 4 KiB, decoded as lossy UTF-8, never longer than `PREVIEW_BYTES` bytes.
fn preview(bytes: &[u8]) -> String {
    let head = &bytes[..bytes.len().min(PREVIEW_BYTES)];
    let mut text = String::from_utf8_lossy(head).into_owned();
    while text.len() > PREVIEW_BYTES {
        text.pop();
    }
    text
}
