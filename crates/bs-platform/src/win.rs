use std::ffi::c_void;
use std::mem::{MaybeUninit, size_of};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, LocalFree};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
use zeroize::Zeroize;

use crate::{BlobProtector, PlatformError};

mod capture;
mod capture_windows;
mod child_job;
pub use capture_windows::capture_window_candidates;
pub use child_job::ChildJob;
mod dwm;
pub(crate) mod hotkey;
mod scroll;
pub(crate) mod selection_apps;
mod selection_clipboard;
pub use selection_clipboard::{sequence as clipboard_sequence, write_clipboard_if_unchanged};
pub(crate) mod selection_hooks;
pub(crate) mod selection_text;
pub use capture::{CaptureSurface, enable_per_monitor_dpi_awareness};
pub use dwm::{CaptureHideGuard, exclude_window_from_capture, hide_window_for_capture};
pub use scroll::{ScrollTarget, ScrollWheelError, WheelTakeover, cursor_position};
mod ocr;
pub use ocr::WindowsNativeOcr;

#[path = "win/tray.rs"]
mod tray;
pub(crate) use tray::start_tray;

#[derive(Debug, Default)]
pub struct PlatformBundle;

#[repr(C)]
struct ProcessMemoryCounters {
    size: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn K32EmptyWorkingSet(process: *mut c_void) -> i32;
    fn K32GetProcessMemoryInfo(
        process: *mut c_void,
        counters: *mut ProcessMemoryCounters,
        size: u32,
    ) -> i32;
}

pub fn trim_working_set() {
    // SAFETY: the current-process pseudohandle is always valid.
    unsafe { K32EmptyWorkingSet(GetCurrentProcess()) };
}

pub fn clamp_window_position(x: i32, y: i32, width: u32, height: u32) -> Option<(i32, i32)> {
    use windows_sys::Win32::{
        Foundation::{LPARAM, RECT},
        Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
        UI::WindowsAndMessaging::MONITORINFOF_PRIMARY,
    };

    struct Monitors {
        window: (i32, i32, u32, u32),
        visible: bool,
        primary: Option<RECT>,
    }
    unsafe extern "system" fn visit(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
        // SAFETY: EnumDisplayMonitors invokes this synchronously with our Monitors pointer.
        let monitors = unsafe { &mut *(data as *mut Monitors) };
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: monitor is valid and info is correctly sized.
        if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
            let (x, y, width, height) = monitors.window;
            let x = i64::from(x);
            let y = i64::from(y);
            let work = info.rcWork;
            let overlap_x =
                (x + i64::from(width)).min(i64::from(work.right)) - x.max(i64::from(work.left));
            let overlap_y =
                (y + i64::from(height)).min(i64::from(work.bottom)) - y.max(i64::from(work.top));
            monitors.visible |= overlap_x >= 64 && overlap_y >= 48;
            if info.dwFlags & MONITORINFOF_PRIMARY != 0 {
                monitors.primary = Some(work);
            }
        }
        i32::from(!monitors.visible)
    }

    let mut monitors = Monitors {
        window: (x, y, width, height),
        visible: false,
        primary: None,
    };
    // SAFETY: visit uses the stack context only within this synchronous call.
    unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(visit),
            (&mut monitors as *mut Monitors) as LPARAM,
        )
    };
    if monitors.visible {
        return None;
    }
    let work = monitors.primary?;
    let center = |start: i32, end: i32, length: u32| {
        let free = i64::from(end) - i64::from(start) - i64::from(length);
        // Oversized windows align with the start to keep their title bar visible.
        i32::try_from(i64::from(start) + free.max(0) / 2).ok()
    };
    Some((
        center(work.left, work.right, width)?,
        center(work.top, work.bottom, height)?,
    ))
}

pub fn current_process_rss_bytes() -> Option<u64> {
    // SAFETY: the current-process pseudohandle is always valid and needs no cleanup.
    working_set(unsafe { GetCurrentProcess() })
}

pub fn process_rss_bytes(pid: u32) -> Option<u64> {
    // SAFETY: only a process-query handle is requested. A null result indicates failure.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let rss = working_set(process);
    // SAFETY: OpenProcess returned this valid owned handle.
    unsafe { CloseHandle(process) };
    rss
}

fn working_set(process: *mut c_void) -> Option<u64> {
    let mut counters = MaybeUninit::<ProcessMemoryCounters>::uninit();
    let size = size_of::<ProcessMemoryCounters>() as u32;
    // SAFETY: callers provide a valid process handle. Win32 initializes counters on success.
    unsafe {
        if K32GetProcessMemoryInfo(process, counters.as_mut_ptr(), size) == 0 {
            return None;
        }
        Some(counters.assume_init().working_set_size as u64)
    }
}

pub(crate) struct DpapiBlobProtector;

impl BlobProtector for DpapiBlobProtector {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, PlatformError> {
        dpapi(plaintext, true)
    }

    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, PlatformError> {
        dpapi(ciphertext, false)
    }
}

fn input_blob(bytes: &[u8]) -> Result<CRYPT_INTEGER_BLOB, PlatformError> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len()).map_err(|_| PlatformError::SecretProtectionFailed)?,
        // Win32 exposes a mutable pointer in the input structure but reads its buffer.
        pbData: bytes.as_ptr().cast_mut(),
    })
}

fn dpapi(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>, PlatformError> {
    let input = input_blob(bytes)?;
    let entropy = input_blob(b"BabelSnap/model-credentials/v2")?;
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: null_mut(),
    };
    // Input and entropy borrow live slices. DPAPI allocates the output with LocalAlloc.
    unsafe {
        let status = if encrypt {
            CryptProtectData(
                &input,
                null(),
                &entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                &entropy,
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        let mut result = Vec::new();
        if !output.pbData.is_null() {
            let output_bytes =
                std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
            if status != 0 {
                result.extend_from_slice(output_bytes);
            }
            output_bytes.zeroize();
            LocalFree(output.pbData.cast());
        }
        if status == 0 {
            return Err(PlatformError::SecretProtectionFailed);
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PlatformBlobProtector;

    #[test]
    fn recenters_off_screen_window_on_primary_work_area() {
        let (x, y) = clamp_window_position(i32::MIN, i32::MAX, 800, 600)
            .expect("Windows desktop should report a primary monitor");
        assert_eq!(clamp_window_position(x, y, 800, 600), None);
    }

    #[test]
    fn dpapi_round_trip_and_corruption() {
        let protector = PlatformBlobProtector::for_data_root(std::path::Path::new("."));
        let mut blob = protector.protect(b"DPAPI test credentials").unwrap();
        assert_ne!(blob, b"DPAPI test credentials");
        assert_eq!(
            protector.unprotect(&blob).unwrap(),
            b"DPAPI test credentials"
        );
        blob[0] ^= 0xff;
        assert!(matches!(
            protector.unprotect(&blob),
            Err(PlatformError::SecretProtectionFailed)
        ));
    }
}
