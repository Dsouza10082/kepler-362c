//! The operating system differences of the agent's private files.
//!
//! Unix: modes 0700 and 0600. Windows: a directory is private when only the current user,
//! SYSTEM and Administrators can write to it (the rule the tacdb bridge applies).

use std::fs::OpenOptions;
use std::io;
use std::path::Path;

#[cfg(unix)]
mod imp {
    use super::*;
    use std::fs::{DirBuilder, File, Permissions};
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

    pub fn create_private_dir(dir: &Path) -> io::Result<()> {
        DirBuilder::new().mode(0o700).create(dir)
    }

    pub fn restrict_dir(dir: &Path) -> io::Result<()> {
        std::fs::set_permissions(dir, Permissions::from_mode(0o700))
    }

    pub fn private_dir_problem(dir: &Path) -> io::Result<Option<String>> {
        let mode = std::fs::metadata(dir)?.permissions().mode() & 0o777;
        Ok((mode != 0o700).then(|| format!("has mode {mode:o}, expected 700")))
    }

    pub fn private_file(options: &mut OpenOptions) -> &mut OpenOptions {
        options.mode(0o600)
    }

    pub fn sync_file(path: &Path) -> io::Result<()> {
        File::open(path)?.sync_all()
    }

    pub fn sync_dir(dir: &Path) -> io::Result<()> {
        File::open(dir)?.sync_all()
    }

    pub type FileIdentity = (u64, u64);

    pub fn file_identity(path: &Path) -> io::Result<FileIdentity> {
        let metadata = std::fs::metadata(path)?;
        Ok((metadata.dev(), metadata.ino()))
    }
}

#[cfg(windows)]
mod imp;

pub use imp::FileIdentity;

/// Creates `dir` readable and writable by its owner only; fails when it exists.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    imp::create_private_dir(dir)
}

/// Removes access of other users from an existing directory.
pub fn restrict_dir(dir: &Path) -> io::Result<()> {
    imp::restrict_dir(dir)
}

/// Why `dir` is not private, or `None` when it is.
pub fn private_dir_problem(dir: &Path) -> io::Result<Option<String>> {
    imp::private_dir_problem(dir)
}

/// Options for a new file only its owner can read. On Windows the file takes the access list
/// of its directory.
pub fn private_file(options: &mut OpenOptions) -> &mut OpenOptions {
    imp::private_file(options)
}

/// Makes the contents of a written file durable.
pub fn sync_file(path: &Path) -> io::Result<()> {
    imp::sync_file(path)
}

/// Makes the entries of a directory durable. Windows offers no such call to user programs:
/// NTFS journals the entries itself.
pub fn sync_dir(dir: &Path) -> io::Result<()> {
    imp::sync_dir(dir)
}

/// Equal for two paths that name the same file (hard link, case or short name alias).
pub fn file_identity(path: &Path) -> io::Result<FileIdentity> {
    imp::file_identity(path)
}
