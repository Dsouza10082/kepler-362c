//! Safe wrappers for the few Win32 calls Kepler needs. Empty on other systems.
#![cfg(windows)]
#![allow(unsafe_code)]

use std::ptr;
use windows_sys::Win32::{
    Foundation::{LPARAM, RECT},
    Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
    System::Console::{ATTACH_PARENT_PROCESS, AttachConsole},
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

#[test]
fn reports_a_primary_display_with_its_work_area() {
    let all = monitors();
    let first = all.first().expect("a display");
    assert!(first.primary && first.scale >= 1.);
    assert!(first.work[2] > first.work[0] && first.work[3] <= first.bounds[3]);
}
