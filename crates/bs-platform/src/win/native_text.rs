//! Each strike owns a private memory DC. No screen DC, shared selections or
//! thread-local cache survive a paint. A negative height requests the font em.
use std::{cell::Cell, ptr::null_mut, rc::Rc};

use windows_sys::{
    Win32::{Foundation::SIZE, Graphics::Gdi::*},
    core::w,
};

use crate::native_text::{LineMetrics, Mask};

const EM: i32 = 64;

struct Dc(Cell<HDC>);

impl Dc {
    fn close(&self) {
        let dc = self.0.replace(null_mut());
        if !dc.is_null() {
            let released = unsafe { DeleteDC(dc) };
            debug_assert_ne!(released, 0, "DeleteDC failed");
        }
    }
}

impl Drop for Dc {
    fn drop(&mut self) {
        self.close();
    }
}

// A failed restore invalidates the whole private DC, including other
// selections. Clear its handle once before retrying any object deletion.
struct Selection {
    dc: Rc<Dc>,
    object: HGDIOBJ,
    old: HGDIOBJ,
}

impl Selection {
    fn new(dc: &Rc<Dc>, object: HGDIOBJ) -> Option<Self> {
        if object.is_null() {
            return None;
        }
        let old = unsafe { SelectObject(dc.0.get(), object) };
        if old.is_null() || old as isize == -1 {
            let deleted = unsafe { DeleteObject(object) };
            debug_assert_ne!(deleted, 0, "unselected GDI object could not be deleted");
            return None;
        }
        Some(Self {
            dc: Rc::clone(dc),
            object,
            old,
        })
    }
}

impl Drop for Selection {
    fn drop(&mut self) {
        let dc = self.dc.0.get();
        let restored = dc.is_null() || unsafe { SelectObject(dc, self.old) } == self.object;
        if !restored || unsafe { DeleteObject(self.object) } == 0 {
            self.dc.close();
            let deleted = unsafe { DeleteObject(self.object) };
            debug_assert_ne!(deleted, 0, "DeleteObject failed after releasing DC");
            debug_assert!(restored, "failed to restore GDI selection");
        }
    }
}

pub struct Strike {
    font: Selection,
    scale: f32,
    pad: i32,
}

impl Strike {
    pub fn new(size: f32, bold: bool) -> Option<Self> {
        if !(1.0..=256.0).contains(&size) {
            return None;
        }
        // A logical em with enough precision for half pixels. GDI hints the
        // transformed outlines at the final device resolution, without resizing.
        let scale = size / EM as f32;
        let pad = size.ceil() as i32 + 2;
        let dc = unsafe { CreateCompatibleDC(null_mut()) };
        if dc.is_null() {
            return None;
        }
        let owner = Rc::new(Dc(Cell::new(dc)));
        let transform = XFORM {
            eM11: scale,
            eM22: scale,
            eDx: pad as f32,
            eDy: (2 * pad) as f32,
            ..Default::default()
        };
        unsafe {
            if SetGraphicsMode(dc, GM_ADVANCED) == 0
                || SetWorldTransform(dc, &transform) == 0
                || SetTextAlign(dc, TA_BASELINE) == GDI_ERROR as u32
                || SetBkMode(dc, TRANSPARENT as i32) == 0
                // The smallest hinted CJK cells occupy the entire em. Keep
                // one device pixel between adjacent cells in measure and draw.
                || size < 9. && SetTextCharacterExtra(dc, (1. / scale).round() as i32) == i32::MIN
            {
                return None;
            }
            let font = CreateFontW(
                -EM,
                0,
                0,
                0,
                if bold { FW_BOLD } else { FW_NORMAL } as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.into(),
                OUT_TT_PRECIS.into(),
                CLIP_DEFAULT_PRECIS.into(),
                ANTIALIASED_QUALITY.into(),
                DEFAULT_PITCH.into(),
                w!("Microsoft YaHei UI"),
            );
            Some(Self {
                font: Selection::new(&owner, font)?,
                scale,
                pad,
            })
        }
    }

    /// Measure a full shaped run, retaining cumulative advances for wrapping.
    pub fn measure_line(&self, text: &str) -> Option<LineMetrics> {
        let wide: Vec<_> = text.encode_utf16().collect();
        // TextOut can return success for a run containing .notdef. Only
        // trust a complete mapping in the selected font; let fontdb resolve
        // linked fonts and non-BMP scalars in the portable backend.
        let dc = self.font.dc.0.get();
        if dc.is_null() || wide.is_empty() || wide.iter().any(|c| (0xd800..=0xdfff).contains(c)) {
            return None;
        }
        let mut ids = vec![0; wide.len()];
        let count = unsafe {
            GetGlyphIndicesW(
                dc,
                wide.as_ptr(),
                wide.len().try_into().ok()?,
                ids.as_mut_ptr(),
                GGI_MARK_NONEXISTING_GLYPHS,
            )
        };
        if count as usize != wide.len() || ids.iter().any(|&id| id == 0 || id == u16::MAX) {
            return None;
        }
        let mut size = SIZE::default();
        let mut ends = vec![0; wide.len()];
        if unsafe {
            GetTextExtentExPointW(
                dc,
                wide.as_ptr(),
                wide.len().try_into().ok()?,
                i32::MAX,
                null_mut(),
                ends.as_mut_ptr(),
                &mut size,
            )
        } == 0
        {
            return None;
        }
        let pixels = |n: i32| (n as f32 * self.scale).round();
        let (mut cursor, mut previous) = (0, 0.);
        let advances = text
            .chars()
            .map(|ch| {
                cursor += ch.len_utf16();
                // GDI can round the final incremental extent one device
                // pixel differently after character spacing. The run's SIZE
                // is authoritative for both the last advance and DIB width.
                let edge = pixels(if cursor == wide.len() {
                    size.cx
                } else {
                    ends[cursor - 1]
                });
                let advance = edge - previous;
                previous = edge;
                advance
            })
            .collect();
        Some(LineMetrics {
            width: pixels(size.cx) as u32,
            height: pixels(size.cy) as u32,
            advances,
        })
    }

    pub fn rasterize(&self, text: &str, light_ink: bool) -> Option<Mask> {
        let metrics = self.measure_line(text)?;
        let width = i32::try_from(metrics.width)
            .ok()?
            .checked_add(2 * self.pad)?;
        let height = 3 * self.pad;
        let count = (width as usize).checked_mul(height as usize)?;
        // Bound temporary DIB memory even for a malformed, very long OCR line.
        if count > 16 * 1024 * 1024 {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = self.font.dc.0.get();
        let mut bits = null_mut();
        let bitmap =
            unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
        let _bitmap = Selection::new(&self.font.dc, bitmap)?;
        if bits.is_null() {
            return None;
        }
        let wide: Vec<_> = text.encode_utf16().collect();
        // Always request luminous ink. GDI gamma-corrects dark-on-white in
        // the opposite direction, losing thin stems below 9px. Convert the
        // gamma-encoded grayscale signal to a symmetric contrast ramp, with
        // a lower saturation point for the smallest (fractional-stem) strikes.
        let peak = if self.scale * (EM as f32) < 9. {
            209
        } else {
            250
        };
        let toe = if light_ink { 109 } else { 101 };
        let alpha = |p: u32| {
            let v = (p >> 8) as u8;
            ((i32::from(v) - toe) * 255 / (peak - toe)).clamp(0, 255) as u8
        };
        unsafe {
            // Top-down 32bpp BI_RGB rows have no extra alignment bytes.
            bits.write_bytes(0, count * 4);
            if SetTextColor(dc, 0xffffff) == CLR_INVALID
                || TextOutW(dc, 0, 0, wide.as_ptr(), wide.len().try_into().ok()?) == 0
                || GdiFlush() == 0
            {
                return None;
            }
        }
        // Read only after the GDI batch has finished, while the DIB is alive.
        let data = unsafe { std::slice::from_raw_parts(bits.cast::<u32>(), count) };
        let (mut left, mut top, mut right, mut bottom) = (width, height, 0, 0);
        for (i, &p) in data.iter().enumerate() {
            if alpha(p) != 0 {
                let (x, y) = (i as i32 % width, i as i32 / width);
                left = left.min(x);
                top = top.min(y);
                right = right.max(x + 1);
                bottom = bottom.max(y + 1);
            }
        }
        if right <= left {
            return None;
        }
        let mut ink = Vec::with_capacity(((right - left) * (bottom - top)) as usize);
        for y in top..bottom {
            let start = (y * width + left) as usize;
            ink.extend(
                data[start..start + (right - left) as usize]
                    .iter()
                    .copied()
                    .map(alpha),
            );
        }
        Some(Mask {
            width: (right - left) as u32,
            height: (bottom - top) as u32,
            baseline: 2 * self.pad - top,
            alpha: ink,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Threading::{
        GR_GDIOBJECTS, GetCurrentProcess, GetGuiResources,
    };

    #[test]
    fn hinted_cjk_and_latin_have_solid_stems_on_both_polarities() {
        for px in [5.5, 6., 7., 8., 9., 10., 12.] {
            let font = Strike::new(px, false).unwrap();
            for text in ["中文翻译", "Codex 60", "日本語 設定"] {
                let metrics = font.measure_line(text).unwrap();
                assert_eq!(metrics.advances.len(), text.chars().count());
                assert_eq!(metrics.advances.iter().sum::<f32>(), metrics.width as f32);
                for (paper, ink) in [(26i32, 232i32), (255, 26)] {
                    let mask = font.rasterize(text, ink > paper).unwrap();
                    let strong = mask.alpha.iter().filter(|&&a| a >= 192).count();
                    assert!(mask.width <= metrics.width + 2 && mask.height <= metrics.height + 2);
                    assert_eq!(mask.alpha.len(), (mask.width * mask.height) as usize);
                    assert!(strong >= text.chars().count());
                    assert!(mask.alpha.contains(&0));
                    assert!(mask.alpha.iter().any(|&a| a >= 240));
                    for alpha in mask.alpha {
                        let value = paper + (ink - paper) * i32::from(alpha) / 255;
                        assert!((paper.min(ink)..=paper.max(ink)).contains(&value));
                    }
                }
            }
        }
    }

    #[test]
    fn missing_glyph_inside_a_visible_run_requests_fallback() {
        let strike = Strike::new(12., false).unwrap();
        for text in ["A\u{ffff}B", "A\u{10ffff}B"] {
            assert!(strike.measure_line(text).is_none());
            assert!(strike.rasterize(text, false).is_none());
        }
        assert!(strike.rasterize("AB", false).is_some());
    }

    #[test]
    fn concurrent_strikes_release_gdi_objects() {
        let count = || unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) };
        let before = count();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for i in 0..64 {
                        let font = Strike::new(8.5, i % 2 == 0).unwrap();
                        assert!(font.rasterize("粘贴到 Codex", true).is_some());
                        assert!(font.rasterize(" ", false).is_none());
                    }
                });
            }
        });
        // Other parallel platform tests can briefly hold their own DCs.
        assert!(count() <= before + 8);
    }
}
