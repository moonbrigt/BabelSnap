use super::{native::*, win_overlay::Editor};
use bs_capture::Fonts;
use bs_core::{AnnotationDocument, AnnotationItem, AnnotationKind, IntPoint, IntRect};
use std::ptr::{null, null_mut};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{Controls::*, WindowsAndMessaging::*},
    },
    w,
};

pub(super) struct GdiObject(pub HGDIOBJ);
impl Drop for GdiObject {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.0);
        }
    }
}
pub(super) struct Surface {
    pub(super) dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *mut u8,
    len: usize,
}
impl Surface {
    pub(super) fn new(width: i32, height: i32) -> Result<Self> {
        if width <= 0 || height <= 0 {
            return Err("输入画布尺寸无效".into());
        }
        let len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .filter(|&n| n <= isize::MAX as usize)
            .ok_or("输入画布尺寸无效")?;
        let dc = unsafe { CreateCompatibleDC(null_mut()) };
        if dc.is_null() {
            return Err("无法创建输入画布".into());
        }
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
        let mut bits = null_mut();
        let bitmap =
            unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
        let previous = if bitmap.is_null() || bits.is_null() {
            null_mut()
        } else {
            unsafe { SelectObject(dc, bitmap) }
        };
        if previous.is_null() || previous as isize == -1 {
            unsafe {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                DeleteDC(dc);
            }
            return Err("无法创建输入位图".into());
        }
        Ok(Self {
            dc,
            bitmap,
            previous,
            bits: bits.cast(),
            len,
        })
    }
    pub(super) fn pixels(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.len) }
    }
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.previous);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
        }
    }
}

pub(super) fn value(hwnd: HWND) -> Vec<u16> {
    let mut buf = vec![0; unsafe { GetWindowTextLengthW(hwnd) } as usize + 1];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as _) };
    buf.truncate(n as _);
    buf
}

#[derive(Clone, Copy)]
pub(super) struct TextLayout {
    rect: IntRect,
    logical_width: i32,
    logical_height: i32,
}

impl TextLayout {
    pub(super) fn from_item(item: &AnnotationItem, raster_scale: f32) -> Option<Self> {
        let AnnotationKind::LaidOutText {
            rect, mask_size, ..
        } = item.kind
        else {
            return None;
        };
        Some(Self {
            rect,
            logical_width: (mask_size.0 as f32 / raster_scale).round().max(1.) as i32,
            logical_height: (mask_size.1 as f32 / raster_scale).round().max(1.) as i32,
        })
    }

    fn geometry(self, width: i32, height: i32) -> IntRect {
        let scale = |value, original, logical| {
            (f64::from(value) * f64::from(original) / f64::from(logical))
                .round()
                .max(1.) as i32
        };
        IntRect::new(
            self.rect.x,
            self.rect.y,
            scale(width, self.rect.width, self.logical_width),
            scale(height, self.rect.height, self.logical_height),
        )
    }
}

pub(super) fn edit_viewport(e: &Editor, viewport: IntRect, scale: f32) -> IntRect {
    if e.crop_bounds.is_none() {
        return viewport;
    }
    let [top, bottom] = e.crop_handle_bands(scale);
    viewport.clamp_to(IntRect::new(
        viewport.x,
        top.bottom(),
        viewport.width,
        bottom.y - top.bottom(),
    ))
}

pub(super) fn layout(e: &mut Editor, restyle: bool) -> Result<()> {
    let Some(child) = e.edit.as_ref().map(|w| w.0) else {
        return Ok(());
    };
    let s = e.scale();
    let g = e.gesture.as_ref().ok_or("文字标注已结束")?;
    let size = g.style.font_size.round().max(1.) as i32;
    let anchor = g.points[0];
    let x = anchor.x - e.offset_x;
    let y = anchor.y - e.offset;
    let viewport = e.local_selection().clamp_to(e.screen);
    let edit_viewport = edit_viewport(e, viewport, s);
    let (max_w, max_h) = if let Some(existing) = e.existing_text {
        let source = e.image.source.bounds();
        let logical_height = (i64::from(source.bottom() - anchor.y)
            * i64::from(existing.logical_height)
            / i64::from(existing.rect.height)) as i32;
        (
            (source.right() - anchor.x).max(existing.logical_width),
            logical_height.max(existing.logical_height),
        )
    } else {
        (
            (viewport.right() - x).max(1),
            (viewport.bottom() - y).max(1),
        )
    };
    let c = g.style.color;
    unsafe {
        SetPropW(
            child,
            w!("BS.EditColor"),
            (rgb(c.r, c.g, c.b) as usize + 1) as HANDLE,
        );
        if restyle {
            let font = CreateFontW(
                -size,
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                DEFAULT_CHARSET as _,
                0,
                0,
                ANTIALIASED_QUALITY as _,
                0,
                w!("Microsoft YaHei UI"),
            );
            if font.is_null() {
                return Err("无法创建输入字体".into());
            }
            SendMessageW(child, WM_SETFONT, font as _, 0);
            SendMessageW(
                child,
                EM_SETMARGINS,
                (EC_LEFTMARGIN | EC_RIGHTMARGIN) as _,
                0,
            );
            e.font = Some(GdiObject(font));
        }
    }
    let text = value(child);
    let dc = unsafe { GetDC(child) };
    if dc.is_null() {
        return Err("无法测量输入文字".into());
    }
    let old = unsafe { SelectObject(dc, SendMessageW(child, WM_GETFONT, 0, 0) as _) };
    let mut tm = TEXTMETRICW::default();
    let width = unsafe {
        GetTextMetricsW(dc, &mut tm);
        // Measure logical lines before wrapping. The native EDIT is responsible
        // for the actual soft breaks, including long words and CJK runs.
        let mut longest = 0;
        for line in text.split(|&unit| unit == 10) {
            let line = line.strip_suffix(&[13]).unwrap_or(line);
            let mut bounds = RECT::default();
            DrawTextW(
                dc,
                line.as_ptr(),
                line.len() as _,
                &mut bounds,
                DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX | DT_EXPANDTABS,
            );
            longest = longest.max(bounds.right);
            if longest >= max_w {
                break;
            }
        }
        SelectObject(dc, old);
        ReleaseDC(child, dc);
        (longest.saturating_add(2))
            .max((size as f32 * 1.8).ceil() as i32)
            .min(max_w)
    };
    let width = e.existing_text.map_or(width, |previous| {
        if previous.rect.width == previous.logical_width {
            width.max(previous.logical_width)
        } else {
            previous.logical_width
        }
    });
    let mut client = RECT::default();
    unsafe {
        GetClientRect(child, &mut client);
        if width != client.right || restyle {
            MoveWindow(child, x, y, width, client.bottom.max(1), 0);
            set_format_rect(child, width, client.bottom.max(1));
        }
    }
    let lines = unsafe { SendMessageW(child, EM_GETLINECOUNT, 0, 0) } as i32;
    let min_h = e
        .existing_text
        .map_or(1, |previous| previous.logical_height);
    let height = lines
        .saturating_mul(tm.tmHeight)
        .saturating_add(1)
        .clamp(min_h, max_h);
    let pad = (3. * s).round() as i32;
    let outline =
        IntRect::new(x - pad, y - pad, width + 2 * pad, height + 2 * pad).clamp_to(edit_viewport);
    let outline = (!outline.is_empty()).then_some(outline);
    if e.edit_box != outline
        || e.pattern.is_none()
        || width != client.right
        || height != client.bottom
    {
        let clip = IntRect::new(x, y, width, height).clamp_to(viewport);
        let mut surface = Surface::new(width, height)?;
        paint_backdrop(e, &e.text_backdrop(), anchor, clip, &mut surface, width)?;
        let brush = GdiObject(unsafe { CreatePatternBrush(surface.bitmap) });
        if brush.0.is_null() {
            return Err("无法创建文字背景".into());
        }
        unsafe {
            MoveWindow(child, x, y, width, height, 0);
            set_format_rect(child, width, height);
            let visible = clip.clamp_to(edit_viewport);
            let visible = IntRect::new(visible.x - x, visible.y - y, visible.width, visible.height);
            clip_edit(child, visible, width, height)?;
            if SetPropW(child, w!("BS.Pattern"), brush.0) == 0 {
                return Err("无法更新文字背景".into());
            }
            SendMessageW(child, EM_SCROLLCARET, 0, 0);
        }
        e.pattern = Some(brush);
        e.edit_box = outline;
    }
    unsafe {
        InvalidateRect(child, null(), 1);
    }
    Ok(())
}
fn clip_edit(child: HWND, visible: IntRect, width: i32, height: i32) -> Result<()> {
    let region = if visible == IntRect::new(0, 0, width, height) {
        null_mut()
    } else {
        let region =
            unsafe { CreateRectRgn(visible.x, visible.y, visible.right(), visible.bottom()) };
        if region.is_null() {
            return Err("无法裁切文字输入框".into());
        }
        region
    };
    if unsafe { SetWindowRgn(child, region, 0) } == 0 {
        if !region.is_null() {
            unsafe {
                DeleteObject(region);
            }
        }
        return Err("无法裁切文字输入框".into());
    }
    Ok(())
}

fn paint_backdrop(
    e: &Editor,
    doc: &AnnotationDocument,
    anchor: IntPoint,
    clip: IntRect,
    surface: &mut Surface,
    width: i32,
) -> Result<()> {
    if clip.is_empty() {
        return Ok(());
    }
    let requested = IntRect::new(
        clip.x + e.offset_x,
        clip.y + e.offset,
        clip.width,
        clip.height,
    );
    let (sample, pixels) =
        e.image
            .source
            .composite_region(e.image.rect, requested, doc, &mut Fonts::default())?;
    let dst = surface.pixels();
    for row in 0..requested.height {
        let start =
            ((requested.y + row - sample.y) * sample.width + requested.x - sample.x) as usize * 4;
        let offset = ((requested.y + row - anchor.y) * width + requested.x - anchor.x) as usize * 4;
        let len = requested.width as usize * 4;
        for (dst, src) in dst[offset..offset + len]
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(pixels[start..start + len].as_chunks::<4>().0)
        {
            *dst = [src[2], src[1], src[0], 255];
        }
    }
    Ok(())
}

fn set_format_rect(child: HWND, width: i32, height: i32) {
    let bounds = rect(IntRect::new(0, 0, width, height));
    unsafe {
        SendMessageW(child, EM_SETRECTNP, 0, (&bounds as *const RECT) as _);
    }
}

pub(super) fn text(hwnd: HWND) -> String {
    String::from_utf16_lossy(&value(hwnd)).replace("\r\n", "\n")
}

pub(super) fn committed(
    hwnd: HWND,
    origin: IntPoint,
    raster_scale: f32,
    existing: Option<TextLayout>,
) -> Result<Option<AnnotationKind>> {
    let text = text(hwnd);
    if text.trim().is_empty() {
        return Ok(None);
    }
    let mut r = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut r);
    }
    // The client keeps its logical dimensions even when its window region is cropped.
    // Reuse that layout before stretching the mask back into the edited geometry.
    let width = ((r.right as f32 * raster_scale).round() as i32).max(1);
    let height = ((r.bottom as f32 * raster_scale).round() as i32).max(1);
    let mut surface = Surface::new(width, height)?;
    unsafe {
        if raster_scale != 1.
            && (SetMapMode(surface.dc, MM_ANISOTROPIC) == 0
                || SetWindowExtEx(surface.dc, r.right, r.bottom, null_mut()) == 0
                || SetViewportExtEx(surface.dc, width, height, null_mut()) == 0)
        {
            return Err("无法设置文字渲染比例".into());
        }
        SetPropW(hwnd, w!("BS.PrintMask"), 1usize as HANDLE);
        SendMessageW(hwnd, EM_SETSEL, 0, 0);
        SendMessageW(hwnd, EM_SCROLLCARET, 0, 0);
        SendMessageW(hwnd, WM_PRINTCLIENT, surface.dc as _, PRF_CLIENT as isize);
        RemovePropW(hwnd, w!("BS.PrintMask"));
        GdiFlush();
    }
    let mask: Vec<u8> = surface
        .pixels()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| p[1])
        .collect();
    Ok(Some(AnnotationKind::LaidOutText {
        rect: existing.map_or_else(
            || IntRect::new(origin.x, origin.y, r.right, r.bottom),
            |layout| layout.geometry(r.right, r.bottom),
        ),
        text,
        mask_size: (width as _, height as _),
        coverage: mask.into(),
    }))
}

#[test]
fn surface_validates_layout_and_owns_the_selected_bitmap() {
    for (w, h) in [
        (0, 12),
        (12, 0),
        (-1, 2),
        (2, i32::MIN),
        (i32::MAX, i32::MAX),
    ] {
        assert!(Surface::new(w, h).is_err());
    }
    let mut surface = Surface::new(17, 23).unwrap();
    assert_eq!(surface.pixels().len(), 17 * 23 * 4);
    assert_eq!(
        unsafe { GetCurrentObject(surface.dc, OBJ_BITMAP as _) },
        surface.bitmap
    );
}
