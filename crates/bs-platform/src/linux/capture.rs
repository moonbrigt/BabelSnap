use super::{
    PlatformBundle, portal,
    x11::{Desktop, Result, xerr},
};
use crate::capture_png::{INVALID, MAX_BYTES, rgba_length};
use crate::{CapturedFrame, DesktopSnapshot, PlatformError, ScreenCapturer, ScrollInjector};
use bs_core::{IntPoint, IntRect};
use std::{
    ffi::OsString,
    fs::OpenOptions,
    os::unix::{ffi::OsStringExt, fs::OpenOptionsExt},
    path::PathBuf,
};
use x11rb::{
    connection::Connection,
    protocol::{randr::ConnectionExt as _, xproto::*, xtest::ConnectionExt as _},
};
fn capture_x11(x: &Desktop, r: IntRect) -> Result<CapturedFrame> {
    if r.intersect(x.bounds()?) != Some(r) {
        return Err(INVALID);
    }
    let size = rgba_length(r.width as _, r.height as _)?;
    let conn = &x.conn;
    let image = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            x.root(),
            r.x.try_into().map_err(|_| INVALID)?,
            r.y.try_into().map_err(|_| INVALID)?,
            r.width.try_into().map_err(|_| INVALID)?,
            r.height.try_into().map_err(|_| INVALID)?,
            u32::MAX,
        )
        .map_err(xerr)?
        .reply()
        .map_err(xerr)?;
    let f = conn
        .setup()
        .pixmap_formats
        .iter()
        .find(|f| f.depth == image.depth)
        .ok_or(INVALID)?;
    let visual = x
        .screen()
        .allowed_depths
        .iter()
        .flat_map(|d| &d.visuals)
        .find(|v| v.visual_id == image.visual && v.class == VisualClass::TRUE_COLOR)
        .ok_or(INVALID)?;
    if ![24, 32].contains(&f.bits_per_pixel) || ![8, 16, 32].contains(&f.scanline_pad) {
        return Err(INVALID);
    }
    let bpp = usize::from(f.bits_per_pixel / 8);
    let pad = usize::from(f.scanline_pad / 8);
    let stride = (r.width as usize * bpp).next_multiple_of(pad);
    if image.data.len() < stride * r.height as usize {
        return Err(INVALID);
    }
    let little = conn.setup().image_byte_order == ImageOrder::LSB_FIRST;
    let masks = [visual.red_mask, visual.green_mask, visual.blue_mask];
    if masks.contains(&0) {
        return Err(INVALID);
    }
    let channels = masks.map(|m| (m, m.trailing_zeros(), m >> m.trailing_zeros()));
    let mut rgba = Vec::with_capacity(size);
    for row in image.data.chunks_exact(stride).take(r.height as usize) {
        for bytes in row[..r.width as usize * bpp].chunks_exact(bpp) {
            let mut word = [0; 4];
            let pixel = if little {
                word[..bpp].copy_from_slice(bytes);
                u32::from_le_bytes(word)
            } else {
                word[4 - bpp..].copy_from_slice(bytes);
                u32::from_be_bytes(word)
            };
            rgba.extend(channels.map(|(mask, shift, max)| {
                ((u64::from((pixel & mask) >> shift) * 255 + u64::from(max) / 2) / u64::from(max))
                    as u8
            }));
            rgba.push(255);
        }
    }
    Ok(CapturedFrame {
        width: r.width as _,
        height: r.height as _,
        rgba,
    })
}
const BAD_URI: PlatformError = PlatformError::Unavailable("截图 Portal 返回了无效的本地文件地址");
fn local_path(uri: &str) -> Result<PathBuf> {
    let rest = uri.strip_prefix("file://").ok_or(BAD_URI)?;
    let path = rest
        .strip_prefix("localhost/")
        .map_or(rest, |_| &rest["localhost".len()..]);
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.contains(['?', '#'])
        || path.bytes().any(|c| c <= 32 || c == 127)
    {
        return Err(BAD_URI);
    }
    let mut out = Vec::new();
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        let b = if b == b'%' {
            let mut digit = || {
                bytes
                    .next()
                    .and_then(|b| char::from(b).to_digit(16))
                    .ok_or(BAD_URI)
            };
            (digit()? * 16 + digit()?) as u8
        } else {
            b
        };
        if b == 0 {
            return Err(BAD_URI);
        }
        out.push(b);
    }
    Ok(PathBuf::from(OsString::from_vec(out)))
}
fn portal_frame() -> Result<CapturedFrame> {
    let path = local_path(&portal::screenshot_uri()?)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| BAD_URI)?;
    let meta = file.metadata().map_err(|_| BAD_URI)?;
    if !meta.is_file() || meta.len() > MAX_BYTES as u64 {
        return Err(BAD_URI);
    }
    crate::capture_png::decode(file)
}
impl ScreenCapturer for PlatformBundle {
    fn capture_primary_size(&self) -> Result<(u32, u32)> {
        let Ok(x) = Desktop::connect() else {
            let f = portal_frame()?;
            return Ok((f.width, f.height));
        };
        let monitor = x
            .conn
            .randr_get_monitors(x.root(), true)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| {
                r.monitors
                    .into_iter()
                    .find(|m| m.primary && m.width > 0 && m.height > 0)
            });
        if let Some(m) = monitor {
            return Ok((m.width.into(), m.height.into()));
        }
        let r = x.bounds()?;
        Ok((r.width as _, r.height as _))
    }
    fn virtual_desktop_bounds(&self) -> Result<IntRect> {
        if let Ok(x) = Desktop::connect() {
            return x.bounds();
        }
        let f = portal_frame()?;
        Ok(IntRect::new(0, 0, f.width as _, f.height as _))
    }
    fn capture_virtual_desktop_rgba(&self) -> Result<DesktopSnapshot> {
        let frame = match Desktop::connect() {
            Ok(x) => capture_x11(&x, x.bounds()?),
            Err(e) => Err(e),
        }
        .or_else(|_| portal_frame())?;
        Ok(DesktopSnapshot {
            bounds: IntRect::new(0, 0, frame.width as _, frame.height as _),
            width: frame.width,
            height: frame.height,
            rgba: frame.rgba,
        })
    }
    fn capture_region_rgba(&self, r: IntRect) -> Result<CapturedFrame> {
        if let Ok(x) = Desktop::connect() {
            return capture_x11(&x, r);
        }
        let f = portal_frame()?;
        if r.intersect(IntRect::new(0, 0, f.width as _, f.height as _)) != Some(r) {
            return Err(INVALID);
        }
        let mut rgba = Vec::with_capacity(rgba_length(r.width as _, r.height as _)?);
        for row in f
            .rgba
            .chunks_exact(f.width as usize * 4)
            .skip(r.y as usize)
            .take(r.height as usize)
        {
            rgba.extend_from_slice(&row[r.x as usize * 4..r.right() as usize * 4]);
        }
        Ok(CapturedFrame {
            width: r.width as _,
            height: r.height as _,
            rgba,
        })
    }
}
pub fn cursor_position() -> Option<IntPoint> {
    let p = Desktop::connect().ok()?.pointer().ok()?;
    Some(IntPoint::new(p.root_x.into(), p.root_y.into()))
}
impl ScrollInjector for PlatformBundle {
    fn inject_wheel_delta(&self, delta: i32) -> Result<()> {
        if delta == 0 {
            return Ok(());
        }
        let err = || PlatformError::Unsupported("当前桌面不支持 XTest 自动滚轮，请手动滚动");
        let x = Desktop::connect().map_err(|_| err())?;
        x.conn
            .xtest_get_version(2, 2)
            .map_err(|_| err())?
            .reply()
            .map_err(|_| err())?;
        let button = if delta > 0 { 4 } else { 5 };
        for event in [BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT] {
            x.conn
                .xtest_fake_input(event, button, 0, 0, 0, 0, 0)
                .map_err(|_| err())?
                .check()
                .map_err(|_| err())?;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portal_uri_only_accepts_local_files() {
        assert_eq!(
            local_path("file:///tmp/a%20b%2B.png").unwrap(),
            PathBuf::from("/tmp/a b+.png")
        );
        for uri in [
            "https://host/a",
            "file://remote/a",
            "file:relative",
            "file:////remote/a",
            "file:///a%",
            "file:///a%2G",
            "file:///a%00",
            "file:///a?x",
            "file:///a#y",
        ] {
            assert!(local_path(uri).is_err());
        }
    }
}
