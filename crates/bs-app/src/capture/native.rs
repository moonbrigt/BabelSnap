use bs_core::IntRect;
use std::{
    cell::RefCell,
    ptr::{null, null_mut},
    sync::OnceLock,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::{
        LibraryLoader::GetModuleHandleW,
        Threading::{AttachThreadInput, GetCurrentThreadId},
    },
    UI::{Input::KeyboardAndMouse::IsWindowEnabled, WindowsAndMessaging::*},
};
use windows_sys::w;

pub type Result<T> = std::result::Result<T, String>;
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
pub fn rgb(r: u8, g: u8, b: u8) -> u32 {
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}
pub fn rect(r: IntRect) -> RECT {
    RECT {
        left: r.x,
        top: r.y,
        right: r.right(),
        bottom: r.bottom(),
    }
}
pub fn monitor_bounds(selection: IntRect, fallback: IntRect) -> IntRect {
    monitor_rect(selection, fallback, false)
}
pub fn work_area(selection: IntRect, fallback: IntRect) -> IntRect {
    monitor_rect(selection, fallback, true)
}
fn monitor_rect(selection: IntRect, fallback: IntRect, work: bool) -> IntRect {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as _,
        ..Default::default()
    };
    if unsafe {
        GetMonitorInfoW(
            MonitorFromRect(&rect(selection), MONITOR_DEFAULTTONEAREST),
            &mut info,
        )
    } == 0
    {
        return fallback;
    }
    let r = if work { info.rcWork } else { info.rcMonitor };
    IntRect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
}
pub fn capture_press(hwnd: HWND) {
    unsafe {
        windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd);
        SetPropW(hwnd, w!("BS.PointerHeld"), 1usize as HANDLE);
    }
}
pub fn release_press(hwnd: HWND) -> bool {
    unsafe {
        let held = !RemovePropW(hwnd, w!("BS.PointerHeld")).is_null()
            && windows_sys::Win32::UI::Input::KeyboardAndMouse::GetCapture() == hwnd;
        if windows_sys::Win32::UI::Input::KeyboardAndMouse::GetCapture() == hwnd {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
        }
        held
    }
}
#[path = "crosshair.rs"]
mod crosshair;
pub(super) use crosshair::capture_cursor;

pub fn set_cursor(hwnd: HWND, kind: *const u16) {
    unsafe {
        SetCursor(cache_cursor(hwnd, kind));
    }
}

fn cache_cursor(hwnd: HWND, kind: *const u16) -> HCURSOR {
    unsafe {
        let cursor = if kind == IDC_CROSS {
            capture_cursor()
        } else {
            LoadCursorW(null_mut(), kind)
        };
        SetPropW(hwnd, w!("BS.Cursor"), cursor);
        cursor
    }
}

pub fn set_overlay_cursor(hwnd: HWND, kind: *const u16) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetCapture;
    let cursor = cache_cursor(hwnd, kind);
    unsafe {
        let mut screen = POINT::default();
        let capture = GetCapture();
        if capture == hwnd
            || capture.is_null()
                && GetCursorPos(&mut screen) != 0
                && WindowFromPoint(screen) == hwnd
        {
            SetCursor(cursor);
        }
    }
}

pub fn monitor_scale(point: POINT) -> f32 {
    use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
    let mut x = 96;
    let mut y = 96;
    unsafe {
        GetDpiForMonitor(
            MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST),
            MDT_EFFECTIVE_DPI,
            &mut x,
            &mut y,
        );
    }
    x.max(96) as f32 / 96.
}
pub struct NativeWindow(pub HWND);
impl Drop for NativeWindow {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}
pub const POINTER_CANCELLED: u32 = WM_APP + 45;
pub const CAPTURE_DEACTIVATED: u32 = WM_APP + 46;
pub const TEXT_CHANGED: u32 = WM_APP + 44;
pub const REQUEST_CLOSE: u32 = WM_APP + 33;
const CARD_PIXELS: *const u16 = w!("BS.CardPixels");
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_ACTIVATEAPP && w == 0 {
        unsafe {
            // Native save dialogs temporarily disable their owner. They retain
            // the exact selection on cancellation, including across Alt+Tab.
            if IsWindowEnabled(hwnd) != 0 && !GetPropW(hwnd, w!("BS.DesktopOverlay")).is_null() {
                PostMessageW(hwnd, CAPTURE_DEACTIVATED, 0, 0);
            }
        }
    }
    if msg == WM_CAPTURECHANGED || msg == WM_CANCELMODE {
        unsafe {
            RemovePropW(hwnd, w!("BS.PointerHeld"));
            if !GetPropW(hwnd, w!("BS.OverlayInput")).is_null() {
                PostMessageW(hwnd, POINTER_CANCELLED, 0, 0);
            }
        }
    }
    if msg == WM_PAINT {
        let data = unsafe {
            GetPropW(hwnd, CARD_PIXELS)
                .cast::<RefCell<CardPixels>>()
                .as_ref()
        };
        if let Some(data) = data {
            let data = data.borrow();
            let mut ps = PAINTSTRUCT::default();
            unsafe {
                let dc = BeginPaint(hwnd, &mut ps);
                if let Some(bounds) = data.bounds {
                    dib(dc, bounds.width, bounds.height, &data.bgra);
                }
                EndPaint(hwnd, &ps);
            }
            return 0;
        }
    }
    if msg == WM_CTLCOLOREDIT {
        let dc = w as HDC;
        let color = unsafe { GetPropW(l as HWND, w!("BS.EditColor")) } as usize;
        unsafe {
            SetTextColor(dc, color.saturating_sub(1) as _);
            SetBkMode(dc, TRANSPARENT as _);
            SetBrushOrgEx(dc, 0, 0, null_mut());
            if !GetPropW(l as HWND, w!("BS.PrintMask")).is_null() {
                SetTextColor(dc, 0xffffff);
                SetBkColor(dc, 0);
                GetStockObject(BLACK_BRUSH) as LRESULT
            } else {
                GetPropW(l as HWND, w!("BS.Pattern")) as LRESULT
            }
        }
    } else if msg == WM_COMMAND && (w >> 16) as u32 == EN_CHANGE {
        unsafe {
            PostMessageW(hwnd, TEXT_CHANGED, w, l);
        }
        0
    } else if msg == WM_SETCURSOR && w == hwnd as usize && u32::from(l as u16) == HTCLIENT {
        let cursor = unsafe { GetPropW(hwnd, w!("BS.Cursor")) };
        if !cursor.is_null() {
            unsafe { SetCursor(cursor) };
            return 1;
        }
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    } else if msg == WM_CLOSE {
        unsafe {
            PostMessageW(hwnd, REQUEST_CLOSE, 0, 0);
        }
        0
    } else if msg == WM_ERASEBKGND {
        1
    } else {
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }
}

#[derive(Default)]
struct CardPixels {
    bounds: Option<IntRect>,
    bgra: Vec<u8>,
}

pub struct CardWindow {
    // Destroy the HWND before dropping the pixel buffer referenced by its property.
    pub window: NativeWindow,
    pixels: Box<RefCell<CardPixels>>,
    excluded: std::cell::Cell<bool>,
}

impl CardWindow {
    pub fn new(bounds: IntRect, click_through: bool) -> Result<Self> {
        Self::with_style(
            bounds,
            if click_through {
                WS_EX_LAYERED | WS_EX_TRANSPARENT
            } else {
                0
            },
        )
    }

    pub fn toolbar(bounds: IntRect) -> Result<Self> {
        Self::with_style(bounds, WS_EX_LAYERED)
    }

    fn with_style(bounds: IntRect, extra: u32) -> Result<Self> {
        use windows_sys::Win32::Graphics::Dwm::*;
        let window = NativeWindow::popup(bounds, WS_EX_NOACTIVATE | extra)?;
        let pixels = Box::new(RefCell::new(CardPixels::default()));
        let corner = DWMWCP_DONOTROUND;
        let policy = DWMNCRP_DISABLED;
        unsafe {
            if extra & WS_EX_TRANSPARENT != 0
                && SetLayeredWindowAttributes(window.0, 0, 255, LWA_ALPHA) == 0
            {
                return Err("无法设置长截图卡片点击穿透".into());
            }
            // DWM shadows extend beyond the HWND. A card just outside the crop
            // must not darken the pixels being stitched.
            if DwmSetWindowAttribute(
                window.0,
                DWMWA_NCRENDERING_POLICY as _,
                (&policy as *const i32).cast(),
                size_of_val(&policy) as _,
            ) < 0
            {
                return Err("无法关闭长截图卡片的系统阴影".into());
            }
            DwmSetWindowAttribute(
                window.0,
                DWMWA_WINDOW_CORNER_PREFERENCE as _,
                (&corner as *const i32).cast(),
                size_of_val(&corner) as _,
            );
            if extra != WS_EX_LAYERED
                && SetPropW(
                    window.0,
                    CARD_PIXELS,
                    std::ptr::from_ref(pixels.as_ref()).cast_mut().cast(),
                ) == 0
            {
                return Err("无法关联长截图卡片位图".into());
            }
        }
        Ok(Self {
            window,
            pixels,
            excluded: Default::default(),
        })
    }

    /// Present the raster shadow with per-pixel alpha. Position and capture
    /// exclusion are still managed together by place_on_top.
    pub fn update_toolbar(&self, bounds: IntRect, rgba: &[u8]) -> Result<bool> {
        let mut surface = super::win_text::Surface::new(bounds.width, bounds.height)?;
        if surface.pixels().len() != rgba.len() {
            return Err("长截图工具栏位图尺寸无效".into());
        }
        for (dst, src) in surface
            .pixels()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(rgba.as_chunks::<4>().0)
        {
            *dst = [src[2], src[1], src[0], src[3]];
        }
        let size = SIZE {
            cx: bounds.width,
            cy: bounds.height,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        if unsafe {
            UpdateLayeredWindow(
                self.window.0,
                null_mut(),
                null(),
                &size,
                surface.dc,
                &POINT::default(),
                0,
                &blend,
                ULW_ALPHA,
            )
        } == 0
        {
            return Err("无法显示长截图工具栏".into());
        }
        let moved = self.pixels.borrow_mut().bounds.replace(bounds) != Some(bounds);
        Ok(moved || unsafe { IsWindowVisible(self.window.0) } == 0)
    }

    pub fn update(&self, bounds: IntRect, rgba: &[u8], corner_diameter: i32) -> Result<bool> {
        let moved = {
            let mut pixels = self.pixels.borrow_mut();
            let moved = pixels.bounds != Some(bounds);
            pixels.bounds = Some(bounds);
            pixels.bgra.clear();
            pixels.bgra.extend(
                rgba.as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|p| [p[2], p[1], p[0], 255]),
            );
            moved
        };
        unsafe {
            if moved {
                let corner = corner_diameter.min(bounds.width).min(bounds.height);
                let region =
                    CreateRoundRectRgn(0, 0, bounds.width + 1, bounds.height + 1, corner, corner);
                if region.is_null() || SetWindowRgn(self.window.0, region, 0) == 0 {
                    DeleteObject(region);
                    return Err("无法设置长截图卡片圆角".into());
                }
            }
            InvalidateRect(self.window.0, null(), 0);
        }
        Ok(moved || unsafe { IsWindowVisible(self.window.0) } == 0)
    }

    fn set_excluded(&self, exclude: bool) -> Result<()> {
        if self.excluded.get() != exclude {
            let affinity = if exclude {
                WDA_EXCLUDEFROMCAPTURE
            } else {
                WDA_NONE
            };
            if unsafe { SetWindowDisplayAffinity(self.window.0, affinity) } == 0 {
                return Err("无法更新长截图卡片的截取范围".into());
            }
            self.excluded.set(exclude);
        }
        Ok(())
    }

    pub fn place_on_top(&self, capture_region: IntRect) -> Result<()> {
        let Some(r) = self.pixels.borrow().bounds else {
            return Ok(());
        };
        let overlaps = r.intersect(capture_region).is_some();
        // A sampler may be reading the desktop concurrently. Exclude before
        // moving into the region, and restore visibility only after moving out.
        if overlaps {
            self.set_excluded(true)?;
        }
        if unsafe {
            SetWindowPos(
                self.window.0,
                HWND_TOPMOST,
                r.x,
                r.y,
                r.width,
                r.height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        } == 0
        {
            return Err("无法显示长截图卡片".into());
        }
        if !overlaps {
            self.set_excluded(false)?;
        }
        unsafe {
            InvalidateRect(self.window.0, null(), 0);
        }
        Ok(())
    }

    pub fn hide(&self) {
        self.pixels.borrow_mut().bounds = None;
        unsafe {
            ShowWindow(self.window.0, SW_HIDE);
        }
    }

    pub fn refresh(&self) {
        unsafe {
            // UpdateWindow may defer WS_EX_TRANSPARENT siblings. Dispatch their
            // pending paint synchronously after all topmost positions are final.
            if GetUpdateRect(self.window.0, null_mut(), 0) != 0 {
                SendMessageW(self.window.0, WM_PAINT, 0, 0);
            }
        }
    }
}

pub fn bring_to_foreground(hwnd: HWND) {
    unsafe {
        let foreground = GetForegroundWindow();
        let foreground_thread = GetWindowThreadProcessId(foreground, null_mut());
        let current = GetCurrentThreadId();
        let attached = foreground_thread != 0
            && foreground_thread != current
            && AttachThreadInput(current, foreground_thread, 1) != 0;
        ShowWindow(hwnd, SW_RESTORE);
        let flags = SWP_NOMOVE | SWP_NOSIZE;
        SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags);
        SetForegroundWindow(hwnd);
        BringWindowToTop(hwnd);
        windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(hwnd);
        SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, flags | SWP_NOACTIVATE);
        if attached {
            AttachThreadInput(current, foreground_thread, 0);
        }
    }
}

pub fn hwnd(window: &slint::Window) -> Option<HWND> {
    use slint::winit_030::{
        WinitWindowAccessor,
        winit::raw_window_handle::{HasWindowHandle, RawWindowHandle},
    };
    window
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get() as HWND),
            _ => None,
        })
        .flatten()
}
/// The executable owns these shared resource handles for the lifetime of its windows.
pub(crate) fn set_brand_icon(hwnd: HWND) {
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    // MAKEINTRESOURCEW for the icon group in assets/window.rc.
    const BRAND_ICON: *const u16 = std::ptr::without_provenance(1);
    unsafe {
        let instance = GetModuleHandleW(null());
        let dpi = GetDpiForWindow(hwnd);
        for (kind, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
            let size = GetSystemMetricsForDpi(metric, dpi);
            let icon = LoadImageW(instance, BRAND_ICON, IMAGE_ICON, size, size, LR_SHARED);
            if !icon.is_null() {
                SendMessageW(hwnd, WM_SETICON, kind as usize, icon as isize);
            }
        }
    }
}

impl NativeWindow {
    pub fn popup(r: IntRect, extra: u32) -> Result<Self> {
        Self::create(r, extra, false)
    }
    pub fn editor(r: IntRect) -> Result<Self> {
        Self::create(r, 0, true)
    }
    fn create(r: IntRect, extra: u32, editor: bool) -> Result<Self> {
        static CLASS: OnceLock<bool> = OnceLock::new();
        let instance = unsafe { GetModuleHandleW(null()) };
        if !CLASS.get_or_init(|| unsafe {
            RegisterClassW(&WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(proc),
                hInstance: instance,
                hCursor: capture_cursor(),
                lpszClassName: w!("BabelSnap.Capture"),
                ..Default::default()
            }) != 0
        }) {
            return Err("无法创建截图窗口类".into());
        }
        let style = if editor {
            WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN
        } else {
            WS_POPUP | WS_CLIPCHILDREN
        };
        let ex_style = if editor {
            WS_EX_TOOLWINDOW
        } else {
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST | extra
        };
        let mut outer = rect(r);
        if editor {
            unsafe {
                AdjustWindowRectEx(&mut outer, style, 0, ex_style);
            }
        }
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                w!("BabelSnap.Capture"),
                if editor {
                    w!("编辑图片 · BabelSnap")
                } else {
                    w!("BabelSnap")
                },
                style,
                outer.left,
                outer.top,
                outer.right - outer.left,
                outer.bottom - outer.top,
                null_mut(),
                null_mut(),
                instance,
                null(),
            )
        };
        if hwnd.is_null() {
            return Err("无法创建截图窗口".into());
        }
        if editor {
            set_brand_icon(hwnd);
        }
        Ok(Self(hwnd))
    }
    pub fn show(&self, activate: bool) {
        unsafe {
            ShowWindow(self.0, if activate { SW_SHOW } else { SW_SHOWNOACTIVATE });
            if activate {
                SetForegroundWindow(self.0);
            }
        }
    }
}
pub fn fill(dc: HDC, r: IntRect, color: u32) {
    let area = rect(r);
    unsafe {
        let brush = GetStockObject(DC_BRUSH);
        SetDCBrushColor(dc, color);
        FillRect(dc, &area, brush);
    }
}
pub fn dib(dc: HDC, width: i32, height: i32, bgra: &[u8]) {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as _,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        SetDIBitsToDevice(
            dc,
            0,
            0,
            width as _,
            height as _,
            0,
            0,
            0,
            height as _,
            bgra.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
        );
    }
}

/// Do not let DWM blend the closing pin into the next desktop capture.
pub fn prepare_pin_close(hwnd: HWND) {
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_TRANSITIONS_FORCEDISABLED, DwmSetWindowAttribute,
    };
    let disable = 1i32;
    unsafe {
        // Best effort, as with pin_shadow. Closing must still work without DWM.
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED as _,
            (&raw const disable).cast(),
            size_of_val(&disable) as _,
        );
    }
}

pub fn pin_shadow(hwnd: HWND) {
    use windows_sys::Win32::{Graphics::Dwm::*, UI::Controls::MARGINS};
    let corner = DWMWCP_ROUNDSMALL;
    let margins = MARGINS {
        cxLeftWidth: 1,
        cxRightWidth: 1,
        cyTopHeight: 1,
        cyBottomHeight: 1,
    };
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as _,
            (&corner as *const i32).cast(),
            size_of_val(&corner) as _,
        );
        DwmExtendFrameIntoClientArea(hwnd, &margins);
    }
}
pub fn save_png_dialog(
    directory: &std::path::Path,
    frame: &bs_platform::CapturedFrame,
) -> Result<String> {
    Ok(save_png_as(directory, |out| super::image::encode(out, frame))?.unwrap_or_default())
}

pub fn save_png_as(
    directory: &std::path::Path,
    write: impl FnOnce(&mut dyn std::io::Write) -> Result<()>,
) -> Result<Option<String>> {
    let owner = unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow() };
    let Some(path) = choose_png_path(owner, directory)? else {
        return Ok(None);
    };
    write_png(&path, write).map(Some)
}

pub fn write_png(
    path: &std::path::Path,
    write: impl FnOnce(&mut dyn std::io::Write) -> Result<()>,
) -> Result<String> {
    bs_storage::ResultExportService::save_png_as(path, |out| {
        write(out).map_err(std::io::Error::other)
    })
    .map_err(|_| "无法写入 PNG，请检查目录权限和磁盘空间")?;
    Ok(format!("已保存到 {}", path.display()))
}

pub fn choose_png_path(
    hwnd: HWND,
    directory: &std::path::Path,
) -> Result<Option<std::path::PathBuf>> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let directory: Vec<u16> = directory.as_os_str().encode_wide().chain([0]).collect();
    let mut path = vec![0u16; 32768];
    let name = wide("截图.png");
    path[..name.len()].copy_from_slice(&name);
    let mut dialog = OPENFILENAMEW {
        hwndOwner: hwnd,
        lStructSize: size_of::<OPENFILENAMEW>() as _,
        lpstrFile: path.as_mut_ptr(),
        nMaxFile: path.len() as _,
        lpstrFilter: w!("PNG 图片\0*.png\0"),
        lpstrDefExt: w!("png"),
        lpstrInitialDir: directory.as_ptr(),
        Flags: OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if unsafe { GetSaveFileNameW(&mut dialog) } == 0 {
        return if unsafe { CommDlgExtendedError() } == 0 {
            Ok(None)
        } else {
            Err("无法打开保存窗口".into())
        };
    }
    let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(
        &path[..path.iter().position(|&v| v == 0).unwrap_or(path.len())],
    ));
    Ok(Some(path))
}
