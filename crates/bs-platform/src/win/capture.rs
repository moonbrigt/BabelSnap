use crate::{CapturedFrame, DesktopSnapshot, PlatformBundle, PlatformError, ScreenCapturer};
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

impl ScreenDc {
    fn acquire(region: IntRect) -> Result<Self, PlatformError> {
        if region.is_empty()
            || region.intersect(PlatformBundle.virtual_desktop_bounds()?) != Some(region)
        {
            return Err(PlatformError::Unavailable("截图区域无效"));
        }
        let dc = unsafe { GetDC(null_mut()) };
        if dc.is_null() {
            return Err(last_gdi_error("GetDC"));
        }
        Ok(Self(dc))
    }
}

impl PlatformBundle {
    /// Reuse the destination DIB on the calling thread. Reacquire the desktop
    /// each time so display changes and loss of access still stop sampling.
    pub fn region_capturer(
        &self,
        region: IntRect,
    ) -> Result<impl FnMut() -> Result<CapturedFrame, PlatformError> + use<>, PlatformError> {
        let dc = ScreenDc::acquire(region)?;
        let mut surface = CaptureSurface::new(dc.0, region.width, region.height)?;
        Ok(move || {
            let source = ScreenDc::acquire(region)?;
            surface.read(source.0, region.x, region.y, SRCCOPY | CAPTUREBLT)
        })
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
        let source = ScreenDc::acquire(r)?;
        CaptureSurface::new(source.0, r.width, r.height)?.read(
            source.0,
            r.x,
            r.y,
            SRCCOPY | CAPTUREBLT,
        )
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

// Fields drop in declaration order: deselect before deleting the bitmap or DC.
/// Thread-bound top-down BGRA DIB. The overlay can reuse the grab destination
/// once the immutable RGBA snapshot has been copied out.
pub struct CaptureSurface {
    _selected: Selected,
    _bitmap: Bitmap,
    destination: MemoryDc,
    bits: *mut [u8; 4],
    len: usize,
    width: i32,
    height: i32,
}

impl CaptureSurface {
    pub fn desktop() -> Result<(DesktopSnapshot, Self), PlatformError> {
        let bounds = PlatformBundle.virtual_desktop_bounds()?;
        let source = ScreenDc::acquire(bounds)?;
        let mut surface = Self::new(source.0, bounds.width, bounds.height)?;
        let pixels = surface.blit(source.0, bounds.x, bounds.y, SRCCOPY | CAPTUREBLT)?;
        let rgba = desktop_rgba(pixels);
        Ok((
            DesktopSnapshot {
                bounds,
                width: bounds.width as u32,
                height: bounds.height as u32,
                rgba,
            },
            surface,
        ))
    }

    pub fn blank(width: i32, height: i32) -> Result<Self, PlatformError> {
        Self::new(null_mut(), width, height)
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }

    pub fn dc(&self) -> HDC {
        self.destination.0
    }

    pub fn pixels(&mut self) -> &mut [u8] {
        // SAFETY: the selected bitmap owns len initialized pixels. All GDI
        // transfers must be flushed before switching back to CPU access.
        unsafe { std::slice::from_raw_parts_mut(self.bits.cast(), self.len * 4) }
    }

    fn new(source: HDC, width: i32, height: i32) -> Result<Self, PlatformError> {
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
                dst.0,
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
            Ok(Self {
                _selected: Selected(dst.0, old),
                _bitmap: bitmap,
                destination: dst,
                bits: bits.cast(),
                len: len / 4,
                width,
                height,
            })
        }
    }

    fn read(
        &mut self,
        source: HDC,
        src_x: i32,
        src_y: i32,
        rop: u32,
    ) -> Result<CapturedFrame, PlatformError> {
        let pixels = self.blit(source, src_x, src_y, rop)?;
        let rgba = pixels
            .iter()
            .map(|p| [p[2], p[1], p[0], 255])
            .collect::<Vec<_>>()
            .into_flattened();
        Ok(CapturedFrame {
            width: self.width as u32,
            height: self.height as u32,
            rgba,
        })
    }

    fn blit(
        &mut self,
        source: HDC,
        src_x: i32,
        src_y: i32,
        rop: u32,
    ) -> Result<&[[u8; 4]], PlatformError> {
        // SAFETY: this DIB is selected into destination for the lifetime of self.
        // The mutable borrow excludes another blit while the pixels are read.
        let pixels = unsafe {
            if BitBlt(
                self.destination.0,
                0,
                0,
                self.width,
                self.height,
                source,
                src_x,
                src_y,
                rop,
            ) == 0
            {
                return Err(last_gdi_error("BitBlt"));
            }
            if GdiFlush() == 0 {
                return Err(last_gdi_error("GdiFlush"));
            }
            std::slice::from_raw_parts(self.bits, self.len)
        };
        Ok(pixels)
    }
}

// Split the full desktop only. The scoped worker reads flushed pixel bytes,
// never a Win32 handle. Region captures keep their single-threaded path.
fn desktop_rgba(pixels: &[[u8; 4]]) -> Vec<u8> {
    fn convert(dst: &mut [[u8; 4]], src: &[[u8; 4]]) {
        for (out, &[b, g, r, _]) in dst.iter_mut().zip(src) {
            *out = [r, g, b, 255];
        }
    }
    let mut rgba = vec![[0; 4]; pixels.len()];
    if pixels.len() >= 1_000_000 {
        let mid = pixels.len() / 2;
        let (top, bottom) = pixels.split_at(mid);
        let (a, b) = rgba.split_at_mut(mid);
        let started = std::thread::scope(|scope| {
            let worker = std::thread::Builder::new().spawn_scoped(scope, || convert(a, top));
            convert(b, bottom);
            worker.is_ok()
        });
        if !started {
            convert(a, top);
        }
    } else {
        convert(&mut rgba, pixels);
    }
    rgba.into_flattened()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_conversion_matches_opaque_rgba_across_the_split() {
        for n in [15, 1_000_003] {
            let pixels: Vec<_> = (0..n)
                .map(|i| [i as u8, (i >> 4) as u8, !(i as u8), (i >> 8) as u8])
                .collect();
            let rgba = desktop_rgba(&pixels);
            assert_eq!(rgba.len(), 4 * n);
            assert!(
                rgba.as_chunks::<4>()
                    .0
                    .iter()
                    .zip(pixels)
                    .all(|(p, [b, g, r, _])| *p == [r, g, b, 255])
            );
        }
    }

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
            let mut surface = CaptureSurface::new(src_dc.0, 12, 10).unwrap();
            let frame = surface.read(src_dc.0, 4, 3, SRCCOPY).unwrap();
            let second = surface.read(src_dc.0, 1, 2, SRCCOPY).unwrap();
            // The destination becomes writable overlay storage after the grab.
            // Neither the original nor the most recent snapshot may alias it.
            surface.pixels().fill(0);
            drop(surface);
            assert_eq!(&second.rgba[..4], &[0xAB, 18, 7, 255]);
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
