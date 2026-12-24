//! Safe wrappers for the few Win32 calls Kepler needs. Empty on other systems.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::{
    ffi::OsString,
    fs::File,
    io,
    os::windows::{
        ffi::{OsStrExt, OsStringExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path, PathBuf, Prefix},
    process::Child,
    ptr,
};
use windows_sys::Win32::{
    Foundation::{LPARAM, RECT, SYSTEMTIME},
    Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetDriveTypeW, GetFileInformationByHandle,
        GetFinalPathNameByHandleW, GetVolumeNameForVolumeMountPointW,
    },
    System::{
        Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx},
        Console::{ATTACH_PARENT_PROCESS, AttachConsole},
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_BASIC_PROCESS_ID_LIST,
            JobObjectBasicProcessIdList, QueryInformationJobObject, TerminateJobObject,
        },
        Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
        RemoteDesktop::{
            WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_UNLOCK, WTSFreeMemory,
            WTSINFOEXW, WTSQuerySessionInformationW, WTSSessionInfoEx,
        },
        SystemInformation::GetLocalTime,
    },
    UI::{
        HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
            SetProcessDpiAwarenessContext,
        },
        Shell::{
            FO_DELETE, FOF_ALLOWUNDO, FOF_NO_CONNECTED_ELEMENTS, FOF_NO_UI, FOF_NORECURSEREPARSE,
            FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW,
        },
    },
};

/// `MONITORINFOF_PRIMARY`.
const PRIMARY: u32 = 1;
/// `DRIVE_FIXED`.
const FIXED: u32 = 3;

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

    /// The processes that still run, or none when Windows does not say.
    pub fn processes(&self) -> Vec<u32> {
        // Two counts of 32 bits come first, and then one number for each process.
        let mut list = vec![0usize; 2048];
        // SAFETY: the job handle is open, and the size passed is the size of the buffer.
        let found = unsafe {
            QueryInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectBasicProcessIdList,
                list.as_mut_ptr().cast(),
                size_of_val(list.as_slice()) as u32,
                ptr::null_mut(),
            )
        };
        if found == 0 {
            return vec![];
        }
        // SAFETY: the buffer is larger than this struct, has its alignment and any bits are valid.
        let head = unsafe { ptr::read(list.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>()) };
        let start = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
        list.iter()
            .skip(start / size_of::<usize>())
            .take(head.NumberOfProcessIdsInList as usize)
            .map(|id| *id as u32)
            .collect()
    }

    pub fn terminate(&self) {
        // SAFETY: the job handle is open. A job with no processes left is not an error.
        unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
    }
}

/// Whether the screen is locked. Without a clear answer it counts as locked.
pub fn locked() -> bool {
    let (mut data, mut size) = (ptr::null_mut(), 0);
    // SAFETY: both out pointers are live for the whole call.
    let found = unsafe {
        WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            WTSSessionInfoEx,
            &mut data,
            &mut size,
        )
    };
    if found == 0 || data.is_null() {
        return true;
    }
    let open = size as usize >= size_of::<WTSINFOEXW>() && {
        // SAFETY: Windows wrote a struct of this size, and any bits are valid for its numbers.
        let info = unsafe { ptr::read_unaligned(data.cast::<WTSINFOEXW>()) };
        // SAFETY: the union has only this level.
        let flags = unsafe { info.Data.WTSInfoExLevel1.SessionFlags };
        info.Level == 1 && flags == WTS_SESSIONSTATE_UNLOCK as i32
    };
    // SAFETY: `data` comes from the call above and is not used again.
    unsafe { WTSFreeMemory(data.cast()) };
    !open
}

/// The local time as year, month, day, day of the week from Sunday, hour and minute.
pub fn now() -> [u16; 6] {
    let mut time = SYSTEMTIME::default();
    // SAFETY: `time` is live and writable.
    unsafe { GetLocalTime(&mut time) };
    [
        time.wYear,
        time.wMonth,
        time.wDay,
        time.wDayOfWeek,
        time.wHour,
        time.wMinute,
    ]
}

/// Where a file really is, when that drive has a Recycle Bin. A network drive and a USB stick have
/// none, and the letter in a path can stand for one of them or for a folder.
fn place(path: &Path) -> Option<PathBuf> {
    let folder = path.parent()?.canonicalize().ok()?;
    // The shell does not take this prefix. On a network drive no letter follows it.
    let folder = Path::new(folder.to_str()?.strip_prefix(r"\\?\")?);
    let Some(Component::Prefix(prefix)) = folder.components().next() else {
        return None;
    };
    let Prefix::Disk(letter) = prefix.kind() else {
        return None;
    };
    let root = [letter, b':', b'\\', 0].map(u16::from);
    let file = folder.join(path.file_name()?);
    // SAFETY: `root` ends with a zero and lives until the call returns.
    (unsafe { GetDriveTypeW(root.as_ptr()) } == FIXED).then_some(file)
}

/// Whether the user, or a rule of the company, turned off the Recycle Bin of the drive where this
/// file is.
fn turned_off(file: &Path) -> bool {
    let is_set = |key: &str, name: &str| {
        let key = format!(r"Software\Microsoft\Windows\CurrentVersion\{key}");
        let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
        let (key, name) = (wide(&key), wide(name));
        let (mut value, mut size) = (0u32, size_of::<u32>() as u32);
        // SAFETY: both names end with a zero, and the size passed is the size of `value`.
        let code = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_DWORD,
                ptr::null_mut(),
                (&raw mut value).cast(),
                &mut size,
            )
        };
        code == 0 && value != 0
    };
    // The start of the path, as in C:\.
    let root: Vec<u16> = file.as_os_str().encode_wide().take(3).chain([0]).collect();
    let mut volume = [0u16; 64];
    // SAFETY: `root` ends with a zero, and the length passed is the length of the buffer.
    unsafe {
        GetVolumeNameForVolumeMountPointW(root.as_ptr(), volume.as_mut_ptr(), volume.len() as u32)
    };
    // As in \\?\Volume{...}\. The settings of the drive are under the part in braces.
    let volume = String::from_utf16_lossy(&volume);
    let id = volume.find('{').zip(volume.find('}'));
    let id = id.map_or("", |(start, end)| &volume[start..=end]);
    is_set(r"Policies\Explorer", "NoRecycleFiles")
        || is_set(&format!(r"Explorer\BitBucket\Volume\{id}"), "NukeOnDelete")
}

/// Move files and folders to the Recycle Bin. When one of them is too large for it, Windows asks
/// the user before it deletes this one for good. Where there is no Recycle Bin, or where it is
/// turned off, Windows would delete at once, so nothing is deleted there.
pub fn recycle(paths: &[PathBuf]) -> io::Result<()> {
    if paths.is_empty() || !paths.iter().all(|path| path.is_absolute()) {
        return Err(io::Error::other("Give the full path of each file."));
    }
    let places = paths.iter().map(|path| {
        let file = place(path).filter(|file| !turned_off(file));
        file.ok_or_else(|| {
            io::Error::other(format!(
                "There is no Recycle Bin for {}, so no file was moved. To delete for good, use Microsoft.PowerShell.Management\\Remove-Item, which waits for a click of the user.",
                path.display()
            ))
        })
    });
    let places = places.collect::<io::Result<Vec<_>>>()?;
    // Each path ends with a zero, and one more zero ends the list.
    let names = places.iter().map(|path| path.as_os_str().encode_wide());
    let mut list: Vec<u16> = names.flat_map(|name| name.chain([0])).collect();
    list.push(0);
    let flags = FOF_ALLOWUNDO
        | FOF_NO_UI
        | FOF_NO_CONNECTED_ELEMENTS
        | FOF_NORECURSEREPARSE
        | FOF_WANTNUKEWARNING;
    let mut work = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: list.as_ptr(),
        fFlags: flags as u16,
        ..Default::default()
    };
    // SAFETY: the reserved pointer is null. The shell needs COM, and a second start is harmless.
    unsafe {
        CoInitializeEx(
            ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        )
    };
    // SAFETY: `list` ends with two zeros and lives until the call returns.
    let code = unsafe { SHFileOperationW(&mut work) };
    let left: Vec<_> = paths
        .iter()
        .filter(|path| path.symlink_metadata().is_ok())
        .map(|path| path.display().to_string())
        .collect();
    if code == 0 && work.fAnyOperationsAborted == 0 && left.is_empty() {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "Windows did not move everything to the Recycle Bin (code {code}). Still there: {}. A file can be open in another app or need administrator rights.",
        left.join(", ")
    )))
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
fn a_job_knows_its_processes_and_ends_them() {
    let mut child = std::process::Command::new("ping")
        .args(["-n", "60", "127.0.0.1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let job = Job::new(&child).unwrap();
    assert!(job.processes().contains(&child.id()));
    job.terminate();
    assert!(!child.wait().unwrap().success());
    assert!(!job.processes().contains(&child.id()));
}

#[test]
fn knows_the_local_time() {
    let [year, month, day, weekday, hour, minute] = now();
    assert!(year > 2025 && (1..13).contains(&month) && (1..32).contains(&day));
    assert!(weekday < 7 && hour < 24 && minute < 60);
}

#[test]
fn a_local_file_has_a_place_in_the_recycle_bin() {
    let file = place(&std::env::temp_dir().join("a.txt")).expect("a local drive");
    assert!(file.is_absolute() && file.ends_with("a.txt"));
    // The shell takes no name that starts with this.
    assert!(!file.to_str().unwrap().starts_with(r"\\"));
}

/// Leaves one small file in the Recycle Bin of the user, so it only runs when asked for.
#[test]
#[ignore]
fn moves_a_file_to_the_recycle_bin() {
    let file = std::env::temp_dir().join(format!("kepler-test-{}.txt", std::process::id()));
    std::fs::write(&file, "x").unwrap();
    recycle(std::slice::from_ref(&file)).unwrap();
    assert!(!file.exists());
    assert!(recycle(&[file]).is_err() && recycle(&["a.txt".into()]).is_err());
}

#[test]
fn reports_a_primary_display_with_its_work_area() {
    let all = monitors();
    let first = all.first().expect("a display");
    assert!(first.primary && first.scale >= 1.);
    assert!(first.work[2] > first.work[0] && first.work[3] <= first.bounds[3]);
}
