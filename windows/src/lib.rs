//! Safe wrappers for the few Win32 calls Kepler needs. Empty on other systems.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::{
    ffi::OsString,
    fs::File,
    io,
    os::windows::{
        ffi::OsStringExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::PathBuf,
    process::Child,
    ptr,
};
use windows_sys::Win32::{
    Foundation::{LPARAM, RECT},
    Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle, GetFinalPathNameByHandleW,
    },
    System::{
        Console::{ATTACH_PARENT_PROCESS, AttachConsole},
        JobObjects::{AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject},
    },
    UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
        SetProcessDpiAwarenessContext,
    },
};

/// `MONITORINFOF_PRIMARY`.
const PRIMARY: u32 = 1;

/// A display in physical pixels of the virtual desktop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Monitor {
    /// Left, top, right, bottom.
    pub bounds: [i32; 4],
    /// The same without the taskbar.
    pub work: [i32; 4],
    /// Physical pixels per logical point.
    pub scale: f32,
    pub primary: bool,
}

fn edges(rect: RECT) -> [i32; 4] {
    [rect.left, rect.top, rect.right, rect.bottom]
}

unsafe extern "system" fn collect(
    handle: HMONITOR,
    _: HDC,
    _: *mut RECT,
    out: LPARAM,
) -> windows_sys::core::BOOL {
    // SAFETY: `out` is the vector passed to EnumDisplayMonitors, alive for the whole call.
    let found = unsafe { &mut *(out as *mut Vec<Monitor>) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `handle` comes from the enumeration and `info` has its size set.
    if unsafe { GetMonitorInfoW(handle, &mut info) } != 0 {
        let (mut x, mut y) = (96, 96);
        // SAFETY: `handle` is valid and both out pointers are live. On failure 96 stays.
        unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut x, &mut y) };
        found.push(Monitor {
            bounds: edges(info.rcMonitor),
            work: edges(info.rcWork),
            scale: x as f32 / 96.,
            primary: info.dwFlags & PRIMARY != 0,
        });
    }
    1
}

/// All displays, the primary one first.
pub fn monitors() -> Vec<Monitor> {
    // Without this Windows reports scaled coordinates until the window system starts.
    // SAFETY: takes a constant; it fails harmlessly when awareness is already set.
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let mut found: Vec<Monitor> = Vec::new();
    // SAFETY: the callback only uses the pointer during this call.
    unsafe {
        EnumDisplayMonitors(
            ptr::null_mut(),
            ptr::null(),
            Some(collect),
            &mut found as *mut Vec<Monitor> as LPARAM,
        )
    };
    found.sort_by_key(|monitor| !monitor.primary);
    found
}

/// Lets a windowed executable print to the terminal that started it.
pub fn attach_parent_console() {
    // SAFETY: no pointers; it fails harmlessly without a parent console.
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// A process and everything it starts, so that all of them can be ended together.
/// Dropping the job leaves them running.
pub struct Job(OwnedHandle);

impl Job {
    pub fn new(child: &Child) -> io::Result<Self> {
        // SAFETY: both arguments may be null, giving an unnamed job with default access.
        let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `job` is a new handle that nothing else owns.
        let job = unsafe { OwnedHandle::from_raw_handle(job) };
        // SAFETY: both handles are open for the whole call.
        let assigned =
            unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) };
        if assigned == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(job))
    }

    pub fn terminate(&self) {
        // SAFETY: the job handle is open. A job with no processes left is not an error.
        unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
    }
}

/// Names that lead to this file. A hard link gives it more than one.
pub fn link_count(file: &File) -> io::Result<u32> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and `info` is writable for the whole call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.nNumberOfLinks)
}

/// Where the open file really is, after every link on the way to it.
pub fn final_path(file: &File) -> io::Result<PathBuf> {
    let mut buffer = vec![0u16; 32 * 1024];
    // SAFETY: the handle is open and the length passed is the length of the buffer.
    let length = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            0,
        )
    } as usize;
    if length == 0 || length >= buffer.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(OsString::from_wide(&buffer[..length]).into())
}

#[test]
fn counts_links_and_resolves_the_open_file() {
    let dir = std::env::temp_dir().join(format!("kepler-win-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("one"), "x").unwrap();
    let open = || File::open(dir.join("one")).unwrap();
    assert_eq!(link_count(&open()).unwrap(), 1);
    std::fs::hard_link(dir.join("one"), dir.join("two")).unwrap();
    assert_eq!(link_count(&open()).unwrap(), 2);
    assert!(final_path(&open()).unwrap().ends_with("one"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reports_a_primary_display_with_its_work_area() {
    let all = monitors();
    let first = all.first().expect("a display");
    assert!(first.primary && first.scale >= 1.);
    assert!(first.work[2] > first.work[0] && first.work[3] <= first.bounds[3]);
}
