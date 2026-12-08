use crate::{CapturedFrame, PlatformBundle, PlatformError, ScreenCapturer};
use bs_core::IntRect;
use std::{mem::size_of, ptr::null_mut};
use windows_sys::Win32::{
    Graphics::Gdi::*,
    UI::{HiDpi::*, WindowsAndMessaging::*},
};

pub fn enable_per_monitor_dpi_awareness() {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

// Dropped in reverse acquisition order, including on early returns.
struct ScreenDc(HDC);
impl Drop for ScreenDc {
    fn drop(&mut self) {
        unsafe {
            ReleaseDC(null_mut(), self.0);
        }
    }
}
struct MemoryDc(HDC);
impl Drop for MemoryDc {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.0);
        }
    }
}
struct Bitmap(HBITMAP);
impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.0);
        }
    }
}
struct Selected(HDC, HGDIOBJ);
impl Drop for Selected {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.0, self.1);
        }
    }
}

impl ScreenCapturer for PlatformBundle {
    fn virtual_desktop_bounds(&self) -> Result<IntRect, PlatformError> {
        let r = unsafe {
            IntRect::new(
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        if r.is_empty() {
            Err(PlatformError::Unavailable("无法获取虚拟桌面尺寸"))
        } else {
            Ok(r)
        }
    }
    fn capture_primary_size(&self) -> Result<(u32, u32), PlatformError> {
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        if w <= 0 || h <= 0 {
            Err(PlatformError::Unavailable("无法获取主屏幕尺寸"))
        } else {
            Ok((w as u32, h as u32))
        }
    }
    fn capture_region_rgba(&self, r: IntRect) -> Result<CapturedFrame, PlatformError> {
        let invalid = || PlatformError::Unavailable("截图区域无效");
        if r.is_empty() || r.intersect(self.virtual_desktop_bounds()?) != Some(r) {
            return Err(invalid());
        }
        unsafe {
            let source = ScreenDc(GetDC(null_mut()));
            if source.0.is_null() {
                return Err(last_gdi_error("GetDC"));
            }
            bitblt_dc_to_rgba(source.0, r.x, r.y, r.width, r.height, SRCCOPY | CAPTUREBLT)
        }
    }
}

fn last_gdi_error(api: &str) -> PlatformError {
    PlatformError::Other(format!(
        "桌面采集失败（{api}，系统错误 {}）",
        std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or_default()
    ))
}

unsafe fn bitblt_dc_to_rgba(
    source: HDC,
    src_x: i32,
    src_y: i32,
    width: i32,
    height: i32,
    rop: u32,
) -> Result<CapturedFrame, PlatformError> {
    let invalid = || PlatformError::Unavailable("截图区域无效");
    if width <= 0 || height <= 0 {
        return Err(invalid());
    }
    let len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .filter(|n| *n <= isize::MAX as usize)
        .ok_or_else(invalid)?;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as _,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        let dst = MemoryDc(CreateCompatibleDC(source));
        if dst.0.is_null() {
            return Err(last_gdi_error("CreateCompatibleDC"));
        }
        let mut bits = null_mut();
        let bitmap = Bitmap(CreateDIBSection(
            source,
            &info,
            DIB_RGB_COLORS,
            &mut bits,
            null_mut(),
            0,
        ));
        if bitmap.0.is_null() || bits.is_null() {
            return Err(last_gdi_error("CreateDIBSection"));
        }
        let old = SelectObject(dst.0, bitmap.0);
        if old.is_null() || old as isize == -1 {
            return Err(last_gdi_error("SelectObject"));
        }
        let _selected = Selected(dst.0, old);
        if BitBlt(dst.0, 0, 0, width, height, source, src_x, src_y, rop) == 0 {
            return Err(last_gdi_error("BitBlt"));
        }
        if GdiFlush() == 0 {
            return Err(last_gdi_error("GdiFlush"));
        }
        let mut rgba = std::slice::from_raw_parts(bits.cast::<u8>(), len).to_vec();
        for p in rgba.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            p[3] = 255;
        }
        Ok(CapturedFrame {
            width: width as u32,
            height: height as u32,
            rgba,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitblt_converts_bgra_dib_to_opaque_rgba() {
        let (src_w, src_h) = (24, 20);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as _,
                biWidth: src_w,
                biHeight: -src_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let screen = ScreenDc(GetDC(null_mut()));
            assert!(!screen.0.is_null());
            let src_dc = MemoryDc(CreateCompatibleDC(screen.0));
            assert!(!src_dc.0.is_null());
            let mut src_bits = null_mut();
            let src_bmp = Bitmap(CreateDIBSection(
                screen.0,
                &info,
                DIB_RGB_COLORS,
                &mut src_bits,
                null_mut(),
                0,
            ));
            assert!(!src_bmp.0.is_null() && !src_bits.is_null());
            let old = SelectObject(src_dc.0, src_bmp.0);
            let _selected = Selected(src_dc.0, old);
            let pixels =
                std::slice::from_raw_parts_mut(src_bits.cast::<u8>(), (src_w * src_h * 4) as usize);
            for y in 0..src_h {
                for x in 0..src_w {
                    let i = ((y * src_w + x) * 4) as usize;
                    pixels[i] = (x * 7) as u8; // B
                    pixels[i + 1] = (y * 9) as u8; // G
                    pixels[i + 2] = 0xAB; // R
                    pixels[i + 3] = 0x00; // A (zero in source, must become 255)
                }
            }
            let frame = bitblt_dc_to_rgba(src_dc.0, 4, 3, 12, 10, SRCCOPY).unwrap();
            assert_eq!((frame.width, frame.height), (12, 10));
            assert_eq!(frame.rgba.len(), 12 * 10 * 4);
            for y in 0..10 {
                for x in 0..12 {
                    let i = ((y * 12 + x) * 4) as usize;
                    assert_eq!(
                        &frame.rgba[i..i + 4],
                        &[0xAB, ((y + 3) * 9) as u8, ((x + 4) * 7) as u8, 255]
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "requires an interactive unlocked Windows desktop (BitBlt returns ERROR_ACCESS_DENIED in headless/isolated sessions)"]
    fn reads_real_region_with_opaque_alpha() {
        let d = PlatformBundle.virtual_desktop_bounds().unwrap();
        assert!(d.width >= 32 && d.height >= 32);
        let frame = PlatformBundle
            .capture_region_rgba(IntRect::new(d.x, d.y, 32, 32))
            .unwrap();
        assert_eq!(frame.rgba.len(), 4096);
        assert!(frame.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }
}
