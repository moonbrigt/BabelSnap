use super::{native::*, win_overlay::Editor};
use bs_core::{AnnotationKind, IntRect};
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
        let len = usize::try_from(width)
            .ok()
            .and_then(|w| w.checked_mul(height as usize))
            .and_then(|n| n.checked_mul(4))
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
        if bitmap.is_null() {
            unsafe {
                DeleteDC(dc);
            }
            return Err("无法创建输入位图".into());
        }
        let previous = unsafe { SelectObject(dc, bitmap) };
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

pub(super) fn layout(e: &mut Editor, restyle: bool) -> Result<()> {
    let Some(child) = e.edit.as_ref().map(|w| w.0) else {
        return Ok(());
    };
    let s = e.scale();
    let size = (e.style.font_size * s).round().max(1.) as i32;
    let g = e.gesture.as_mut().ok_or("文字标注已结束")?;
    g.style = e.style;
    g.style.font_size = size as f32;
    let anchor = g.points[0];
    let x = anchor.x - e.offset_x;
    let y = anchor.y - e.offset;
    let r = e.local_selection();
    let max_w = (r.right() - x).min(e.screen.right() - x).max(1);
    let max_h = (r.bottom() - y).min(e.screen.bottom() - y).max(1);
    let c = e.style.color;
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
    let mut client = RECT::default();
    unsafe {
        GetClientRect(child, &mut client);
        if width != client.right || restyle {
            MoveWindow(child, x, y, width, client.bottom.max(1), 0);
            set_format_rect(child, width, client.bottom.max(1));
        }
    }
    let lines = unsafe { SendMessageW(child, EM_GETLINECOUNT, 0, 0) } as i32;
    let height = lines
        .saturating_mul(tm.tmHeight)
        .saturating_add(1)
        .clamp(1, max_h);
    let pad = (3. * s).round() as i32;
    let outline = IntRect::new(x - pad, y - pad, width + 2 * pad, height + 2 * pad)
        .clamp_to(r)
        .clamp_to(e.screen);
    if e.edit_box != Some(outline)
        || e.pattern.is_none()
        || width != client.right
        || height != client.bottom
    {
        let pixels = e.image.source.preview(
            IntRect::new(anchor.x, anchor.y, width, height),
            &e.image.document,
        )?;
        let mut surface = Surface::new(width, height)?;
        for (dst, src) in surface
            .pixels()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(pixels.as_chunks::<4>().0)
        {
            dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
        }
        let brush = unsafe { CreatePatternBrush(surface.bitmap) };
        if brush.is_null() {
            return Err("无法创建文字背景".into());
        }
        unsafe {
            SetPropW(child, w!("BS.Pattern"), brush);
            MoveWindow(child, x, y, width, height, 0);
            set_format_rect(child, width, height);
            SendMessageW(child, EM_SCROLLCARET, 0, 0);
        }
        e.pattern = Some(GdiObject(brush));
        e.edit_box = Some(outline);
    }
    unsafe {
        InvalidateRect(child, null(), 1);
    }
    Ok(())
}
fn set_format_rect(child: HWND, width: i32, height: i32) {
    let bounds = rect(IntRect::new(0, 0, width, height));
    unsafe {
        SendMessageW(child, EM_SETRECTNP, 0, (&bounds as *const RECT) as _);
    }
}

pub(super) fn committed(
    hwnd: HWND,
    origin: bs_core::IntPoint,
    raster_scale: f32,
) -> Result<Option<AnnotationKind>> {
    let text = String::from_utf16_lossy(&value(hwnd)).replace("\r\n", "\n");
    if text.trim().is_empty() {
        return Ok(None);
    }
    let mut r = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut r);
    }
    // The edit client is already clipped to the image. Keep the complete logical
    // text, but allocate coverage only for pixels the image can display.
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
        rect: IntRect::new(origin.x, origin.y, r.right, r.bottom),
        text,
        mask_size: (width as _, height as _),
        coverage: mask.into(),
    }))
}
