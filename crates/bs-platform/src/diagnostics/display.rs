//! Export-only display context. No device names, handles or identifiers.
use std::fmt::Write;

struct Monitor {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    dpi: u32,
    primary: bool,
}

pub fn display_summary() -> String {
    #[cfg(windows)]
    let monitors = enumerate();
    #[cfg(not(windows))]
    let monitors = Vec::new();
    summary(&monitors)
}

fn summary(monitors: &[Monitor]) -> String {
    let mut text = format!("Displays: count={}\n", monitors.len());
    for m in monitors {
        let _ = writeln!(
            text,
            "monitor x={} y={} width={} height={} dpi={} primary={}",
            m.x, m.y, m.width, m.height, m.dpi, m.primary
        );
    }
    text
}

#[cfg(windows)]
fn enumerate() -> Vec<Monitor> {
    use windows_sys::Win32::{
        Foundation::{LPARAM, RECT},
        Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            WindowsAndMessaging::MONITORINFOF_PRIMARY,
        },
    };

    unsafe extern "system" fn visit(monitor: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> i32 {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: the callback supplies a live monitor, and info has the declared size.
        if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
            return 0;
        }
        let rect = info.rcMonitor;
        let (mut dpi, mut y) = (0, 0);
        // SAFETY: both outputs are writable. Zero denotes an unavailable effective DPI.
        if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut y) } != 0 {
            dpi = 0;
        }
        // SAFETY: enumeration is synchronous and data points to the local vector.
        let monitors = unsafe { &mut *(data as *mut Vec<Monitor>) };
        monitors.push(Monitor {
            x: rect.left,
            y: rect.top,
            width: rect.right.abs_diff(rect.left),
            height: rect.bottom.abs_diff(rect.top),
            dpi,
            primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
        1
    }

    let mut monitors = Vec::new();
    // SAFETY: the callback borrows monitors only during this call.
    let ok = unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(visit),
            (&mut monitors as *mut Vec<Monitor>) as LPARAM,
        )
    };
    if ok == 0 {
        monitors.clear();
    }
    monitors
}

#[test]
fn display_header_is_numeric_and_preserves_negative_origins_and_missing_dpi() {
    assert_eq!(summary(&[]), "Displays: count=0\n");
    let monitors = [
        Monitor {
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
            dpi: 144,
            primary: true,
        },
        Monitor {
            x: -1920,
            y: -100,
            width: 1920,
            height: 1080,
            dpi: 0,
            primary: false,
        },
    ];
    assert_eq!(
        summary(&monitors),
        concat!(
            "Displays: count=2\n",
            "monitor x=0 y=0 width=2560 height=1440 dpi=144 primary=true\n",
            "monitor x=-1920 y=-100 width=1920 height=1080 dpi=0 primary=false\n",
        )
    );
}
