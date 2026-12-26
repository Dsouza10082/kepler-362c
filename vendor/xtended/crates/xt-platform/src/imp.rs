//! Windows. The DACL code follows `integrations/tacflow/crates/store/src/private_dir.rs`.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::ptr;

use tacdb_winsec::{Entry, current_user_sid, untrusted_writers};
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSidToSidW, EXPLICIT_ACCESS_W, SE_FILE_OBJECT, SET_ACCESS, SetEntriesInAclW,
    SetNamedSecurityInfoW, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSID,
    SUB_CONTAINERS_AND_OBJECTS_INHERIT,
};
use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

const SYSTEM: &str = "S-1-5-18";
const ADMINISTRATORS: &str = "S-1-5-32-544";
const GENERIC_ALL: u32 = 0x1000_0000;

pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    std::fs::create_dir(dir)?;
    restrict_dir(dir).inspect_err(|_| {
        let _ = std::fs::remove_dir(dir);
    })
}

/// A no-op when only trusted principals can write; otherwise the DACL is replaced by a
/// protected one. A directory owned by someone else is refused, never taken over.
pub fn restrict_dir(dir: &Path) -> io::Result<()> {
    let found = writers(dir)?;
    if found.is_empty() {
        return Ok(());
    }
    if found.iter().any(|w| w.starts_with("OWNER:")) {
        return Err(denied(dir, &found));
    }
    protect(dir)?;
    let left = writers(dir)?;
    if left.is_empty() {
        Ok(())
    } else {
        Err(denied(dir, &left))
    }
}

pub fn private_dir_problem(dir: &Path) -> io::Result<Option<String>> {
    let found = writers(dir)?;
    Ok((!found.is_empty()).then(|| format!("can be written by {}", found.join(", "))))
}

pub fn private_file(options: &mut OpenOptions) -> &mut OpenOptions {
    options
}

pub fn sync_file(path: &Path) -> io::Result<()> {
    // FlushFileBuffers needs write access.
    OpenOptions::new().write(true).open(path)?.sync_all()
}

pub fn sync_dir(_dir: &Path) -> io::Result<()> {
    Ok(())
}

pub type FileIdentity = (u64, [u8; 16]);

pub fn file_identity(path: &Path) -> io::Result<FileIdentity> {
    let id = tacdb_winsec::file_id(&open_entry(path)?)?;
    Ok((id.volume, id.id))
}

fn denied(dir: &Path, writers: &[String]) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{} can be written by {}", dir.display(), writers.join(", ")),
    )
}

/// Opens a file or a directory.
fn open_entry(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

fn writers(dir: &Path) -> io::Result<Vec<String>> {
    untrusted_writers(&open_entry(dir)?, Entry::Directory)
}

/// A SID allocated by `ConvertStringSidToSidW`, freed on drop.
struct Sid(PSID);

impl Sid {
    #[allow(unsafe_code)]
    fn parse(text: &str) -> io::Result<Self> {
        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        let mut sid: PSID = ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated and `sid` is a valid out pointer.
        if unsafe { ConvertStringSidToSidW(wide.as_ptr(), &mut sid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(sid))
    }
}

impl Drop for Sid {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: the SID was allocated by ConvertStringSidToSidW with LocalAlloc.
        unsafe { LocalFree(self.0) };
    }
}

#[allow(unsafe_code)]
fn protect(dir: &Path) -> io::Result<()> {
    let sids = [
        Sid::parse(&current_user_sid()?)?,
        Sid::parse(SYSTEM)?,
        Sid::parse(ADMINISTRATORS)?,
    ];
    let entries: Vec<EXPLICIT_ACCESS_W> = sids
        .iter()
        .map(|sid| EXPLICIT_ACCESS_W {
            grfAccessPermissions: GENERIC_ALL,
            grfAccessMode: SET_ACCESS,
            grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: ptr::null_mut(),
                MultipleTrusteeOperation: 0,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_UNKNOWN,
                ptstrName: sid.0.cast(),
            },
        })
        .collect();
    let mut acl: *mut ACL = ptr::null_mut();
    // SAFETY: `entries` holds valid SIDs that outlive the call; `acl` is a valid out pointer.
    let rc = unsafe {
        SetEntriesInAclW(
            entries.len() as u32,
            entries.as_ptr(),
            ptr::null(),
            &mut acl,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    let wide: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is a NUL-terminated path and `acl` was built by SetEntriesInAclW.
    let rc = unsafe {
        SetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            acl,
            ptr::null(),
        )
    };
    // SAFETY: `acl` was allocated by SetEntriesInAclW with LocalAlloc.
    unsafe { LocalFree(acl.cast()) };
    if rc != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(rc as i32));
    }
    Ok(())
}
