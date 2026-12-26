//! Windows file identity and DACL inspection for TacDB bridge verification.
//!
//! This crate isolates every Windows `unsafe` FFI call so that the TacDB Rust
//! SDK can keep `#![forbid(unsafe_code)]`. The public API is entirely safe.
#![cfg(windows)]
#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::ptr;

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_SUCCESS, GENERIC_ALL, GENERIC_WRITE, HANDLE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    ACL, ACL_SIZE_INFORMATION, AclSizeInformation, DACL_SECURITY_INFORMATION, GetAce,
    GetAclInformation, GetTokenInformation, IsValidSid, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_APPEND_DATA, FILE_DELETE_CHILD, FILE_ID_128,
    FILE_ID_INFO, FILE_WRITE_DATA, FileIdInfo, GetFileInformationByHandleEx, WRITE_DAC,
    WRITE_OWNER,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// Volume serial number plus 128-bit file identifier.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FileId {
    pub volume: u64,
    pub id: [u8; 16],
}

/// Kind of filesystem object whose DACL is inspected.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Entry {
    File,
    Directory,
}

const TRUSTED_SIDS: [&str; 4] = [
    "S-1-5-18",
    "S-1-5-32-544",
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
    "S-1-3-4",
];

const FILE_WRITE_MASK: u32 = FILE_WRITE_DATA
    | FILE_APPEND_DATA
    | WRITE_DAC
    | WRITE_OWNER
    | DELETE
    | GENERIC_WRITE
    | GENERIC_ALL;
const DIR_WRITE_MASK: u32 = FILE_ADD_FILE
    | FILE_ADD_SUBDIRECTORY
    | FILE_DELETE_CHILD
    | WRITE_DAC
    | WRITE_OWNER
    | DELETE
    | GENERIC_WRITE
    | GENERIC_ALL;

// ACE types (winnt.h).
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_ALLOWED_COMPOUND_ACE_TYPE: u8 = 4;
const ACCESS_ALLOWED_OBJECT_ACE_TYPE: u8 = 5;
const ACCESS_ALLOWED_CALLBACK_ACE_TYPE: u8 = 9;
const ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE: u8 = 11;
/// Highest ACE type known to this crate (SYSTEM_SCOPED_POLICY_ID_ACE_TYPE).
const MAX_KNOWN_ACE_TYPE: u8 = 19;
/// ACE flag: the ACE does not apply to the object itself.
const INHERIT_ONLY_ACE: u8 = 0x08;

/// Owns a buffer allocated by the system that must be released with `LocalFree`.
struct LocalAlloc(*mut c_void);

impl Drop for LocalAlloc {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer was returned by a Win32 API documented to
            // allocate with LocalAlloc, is owned solely by this guard and is
            // freed exactly once here.
            unsafe {
                LocalFree(self.0);
            }
        }
    }
}

/// Owns a kernel handle closed on drop.
struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by OpenProcessToken, is valid, owned
        // solely by this guard and closed exactly once.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// Returns the volume serial number and 128-bit file id of an open file.
pub fn file_id(file: &File) -> io::Result<FileId> {
    let mut info = FILE_ID_INFO {
        VolumeSerialNumber: 0,
        FileId: FILE_ID_128 {
            Identifier: [0; 16],
        },
    };
    // SAFETY: the handle is valid for the lifetime of `file`; `info` is a
    // properly sized and aligned FILE_ID_INFO and the size passed matches it.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as HANDLE,
            FileIdInfo,
            ptr::from_mut(&mut info).cast::<c_void>(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(FileId {
        volume: info.VolumeSerialNumber,
        id: info.FileId.Identifier,
    })
}

/// Converts a SID pointer to its `S-1-...` string form.
///
/// # Safety
/// `sid` must point to a valid, fully readable SID.
unsafe fn sid_to_string(sid: *mut c_void) -> io::Result<String> {
    let mut wide: *mut u16 = ptr::null_mut();
    // SAFETY: caller guarantees `sid` is a valid SID; `wide` is a valid out pointer.
    let ok = unsafe { ConvertSidToStringSidW(sid, &mut wide) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let _guard = LocalAlloc(wide.cast());
    let mut len = 0usize;
    // SAFETY: on success `wide` points to a NUL-terminated UTF-16 string.
    while unsafe { *wide.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` code units were just verified readable (before the NUL).
    let slice = unsafe { std::slice::from_raw_parts(wide, len) };
    Ok(String::from_utf16_lossy(slice))
}

/// Returns the SID (`S-1-...`) of the user owning the current process token.
pub fn current_user_sid() -> io::Result<String> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: GetCurrentProcess returns a pseudo handle; `token` is a valid out pointer.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = OwnedHandle(token);

    let mut needed = 0u32;
    // SAFETY: size query with a null buffer of length 0; `needed` is a valid out pointer.
    unsafe {
        GetTokenInformation(token.0, TokenUser, ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64 elements guarantee 8-byte alignment for TOKEN_USER.
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    let mut written = 0u32;
    // SAFETY: `buf` holds at least `needed` bytes and the size passed is its byte length.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buf.as_mut_ptr().cast::<c_void>(),
            (buf.len() * 8) as u32,
            &mut written,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: on success the buffer begins with an initialized, aligned TOKEN_USER
    // whose SID pointer references memory inside `buf`, which outlives this call.
    unsafe {
        let user = &*buf.as_ptr().cast::<TOKEN_USER>();
        sid_to_string(user.User.Sid)
    }
}

/// Parses the SID embedded in an ACE at `offset`, checking it lies within `ace_size`.
///
/// # Safety
/// `ace` must point to at least `ace_size` readable bytes.
unsafe fn ace_sid(ace: *const u8, ace_size: usize, offset: usize) -> Option<*mut c_void> {
    // A SID header is 8 bytes: revision, sub-authority count, 6-byte authority.
    if offset.checked_add(8)? > ace_size {
        return None;
    }
    // SAFETY: offset + 8 <= ace_size, so the count byte is readable.
    let sub = usize::from(unsafe { *ace.add(offset + 1) });
    let sid_len = 8 + 4 * sub;
    if offset.checked_add(sid_len)? > ace_size {
        return None;
    }
    // SAFETY: the pointer stays inside the ACE.
    let sid = unsafe { ace.add(offset) }.cast_mut().cast::<c_void>();
    // SAFETY: the whole SID is within the readable ACE bytes.
    if unsafe { IsValidSid(sid) } == 0 {
        return None;
    }
    Some(sid)
}

/// Lists principals that receive write rights through an effective allow ACE.
///
/// Trusted principals (SYSTEM, Administrators, TrustedInstaller, OWNER RIGHTS
/// and the current user) are never listed. Special markers: `NULL_DACL`,
/// `OWNER:<sid>` for an untrusted owner, and `ACE_TYPE:<n>` for an allow ACE of
/// a type this crate does not understand.
pub fn untrusted_writers(handle: &File, kind: Entry) -> io::Result<Vec<String>> {
    let mut trusted: Vec<String> = TRUSTED_SIDS.iter().map(|s| (*s).to_string()).collect();
    trusted.push(current_user_sid()?);
    let mask = match kind {
        Entry::File => FILE_WRITE_MASK,
        Entry::Directory => DIR_WRITE_MASK,
    };

    let mut owner: *mut c_void = ptr::null_mut();
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
    // SAFETY: the handle is valid for the lifetime of `handle`; all out pointers are
    // valid. On success `sd` owns the buffer that `owner` and `dacl` point into.
    let status = unsafe {
        GetSecurityInfo(
            handle.as_raw_handle() as HANDLE,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            ptr::null_mut(),
            &mut dacl,
            ptr::null_mut(),
            &mut sd,
        )
    };
    let _sd_guard = LocalAlloc(sd);
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }

    let mut found: Vec<String> = Vec::new();
    let mut push = |s: String| {
        if !found.contains(&s) {
            found.push(s);
        }
    };

    if !owner.is_null() {
        // SAFETY: `owner` points to a valid SID inside the live security descriptor.
        let owner_sid = unsafe { sid_to_string(owner) }?;
        if !trusted.contains(&owner_sid) {
            push(format!("OWNER:{owner_sid}"));
        }
    }

    if dacl.is_null() {
        push("NULL_DACL".to_string());
        return Ok(found);
    }

    let mut info = ACL_SIZE_INFORMATION {
        AceCount: 0,
        AclBytesInUse: 0,
        AclBytesFree: 0,
    };
    // SAFETY: `dacl` is a valid ACL within the live descriptor and `info` is a
    // correctly sized ACL_SIZE_INFORMATION.
    let ok = unsafe {
        GetAclInformation(
            dacl,
            ptr::from_mut(&mut info).cast::<c_void>(),
            size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }

    for index in 0..info.AceCount {
        let mut ace: *mut c_void = ptr::null_mut();
        // SAFETY: `index` < AceCount of a valid ACL; `ace` is a valid out pointer.
        if unsafe { GetAce(dacl, index, &mut ace) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let ace = ace.cast::<u8>();
        // SAFETY: every ACE begins with a 4-byte ACE_HEADER (type, flags, u16 size).
        let (ace_type, flags, size) = unsafe {
            (
                *ace,
                *ace.add(1),
                usize::from(u16::from_le_bytes([*ace.add(2), *ace.add(3)])),
            )
        };
        if flags & INHERIT_ONLY_ACE != 0 {
            continue;
        }
        let is_allow_known = matches!(
            ace_type,
            ACCESS_ALLOWED_ACE_TYPE
                | ACCESS_ALLOWED_OBJECT_ACE_TYPE
                | ACCESS_ALLOWED_CALLBACK_ACE_TYPE
                | ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE
        );
        let is_allow_unknown =
            ace_type == ACCESS_ALLOWED_COMPOUND_ACE_TYPE || ace_type > MAX_KNOWN_ACE_TYPE;
        if is_allow_unknown {
            push(format!("ACE_TYPE:{ace_type}"));
            continue;
        }
        if !is_allow_known {
            // Deny, audit, alarm, label and similar ACEs never grant access.
            continue;
        }
        if size < 8 {
            push(format!("ACE_TYPE:{ace_type}"));
            continue;
        }
        // SAFETY: size >= 8 and the ACE occupies `size` bytes; the mask is at offset 4.
        let ace_mask =
            u32::from_le_bytes(unsafe { [*ace.add(4), *ace.add(5), *ace.add(6), *ace.add(7)] });
        if ace_mask & mask == 0 {
            continue;
        }
        let sid_offset = match ace_type {
            ACCESS_ALLOWED_OBJECT_ACE_TYPE | ACCESS_ALLOWED_CALLBACK_OBJECT_ACE_TYPE => {
                if size < 12 {
                    push(format!("ACE_TYPE:{ace_type}"));
                    continue;
                }
                // SAFETY: size >= 12, so the object flags at offset 8 are readable.
                let oflags = u32::from_le_bytes(unsafe {
                    [*ace.add(8), *ace.add(9), *ace.add(10), *ace.add(11)]
                });
                let mut off = 12;
                if oflags & 0x1 != 0 {
                    off += 16; // ObjectType GUID
                }
                if oflags & 0x2 != 0 {
                    off += 16; // InheritedObjectType GUID
                }
                off
            }
            _ => 8,
        };
        // SAFETY: `ace` points to `size` readable bytes inside the live ACL.
        match unsafe { ace_sid(ace, size, sid_offset) } {
            Some(sid) => {
                // SAFETY: `ace_sid` validated this SID and its bounds.
                let sid = unsafe { sid_to_string(sid) }?;
                if !trusted.contains(&sid) {
                    push(sid);
                }
            }
            None => push(format!("ACE_TYPE:{ace_type}")),
        }
    }
    Ok(found)
}
