use super::{PlatformBundle, objc::*};
use crate::{
    CapturedFrame, PlatformError, ScreenCapturer, ScrollInjector,
    capture_png::{self, INVALID, rgba_length},
    macos_common::desktop_union,
};
use bs_core::{IntPoint, IntRect};
use std::{
    fs::File,
    process::{Command, Stdio},
};

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGGetActiveDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(display: u32) -> Rect;
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGEventCreate(source: Id) -> Id;
    pub(super) fn CGEventGetLocation(event: Id) -> Point;
    fn CGEventCreateScrollWheelEvent2(
        source: Id,
        unit: u32,
        count: u32,
        first: i32,
        second: i32,
        third: i32,
    ) -> Id;
    fn CGEventPost(tap: u32, event: Id);
    fn CGPreflightPostEventAccess() -> bool;
}
pub(super) fn bounds(id: u32) -> IntRect {
    let r = unsafe { CGDisplayBounds(id) };
    IntRect::new(
        r.origin.x as i32,
        r.origin.y as i32,
        r.size.width as i32,
        r.size.height as i32,
    )
}
pub(super) fn displays() -> Result<Vec<IntRect>, PlatformError> {
    let mut n = 0;
    unsafe {
        if CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut n) != 0 || n == 0 {
            return Err(INVALID);
        }
        let mut ids = vec![0; n as usize];
        if CGGetActiveDisplayList(n, ids.as_mut_ptr(), &mut n) != 0 {
            return Err(INVALID);
        }
        Ok(ids
            .into_iter()
            .take(n as usize)
            .map(bounds)
            .filter(|r| !r.is_empty())
            .collect())
    }
}
pub fn cursor_position() -> Option<IntPoint> {
    unsafe {
        let event = Cf::take(CGEventCreate(NIL))?;
        let point = CGEventGetLocation(event.id());
        Some(IntPoint::new(
            point.x.floor() as i32,
            point.y.floor() as i32,
        ))
    }
}
impl ScreenCapturer for PlatformBundle {
    fn capture_primary_size(&self) -> Result<(u32, u32), PlatformError> {
        let b = bounds(unsafe { CGMainDisplayID() });
        if b.is_empty() {
            return Err(INVALID);
        }
        Ok((b.width as u32, b.height as u32))
    }
    fn virtual_desktop_bounds(&self) -> Result<IntRect, PlatformError> {
        desktop_union(&displays()?).ok_or(INVALID)
    }
    fn capture_region_rgba(&self, rect: IntRect) -> Result<CapturedFrame, PlatformError> {
        if !unsafe { CGPreflightScreenCaptureAccess() } {
            return Err(PlatformError::Unavailable(
                "请在「系统设置 → 隐私与安全性 → 屏幕与系统音频录制」中授予 BabelSnap 权限",
            ));
        }
        let screens = displays()?;
        if rect.intersect(desktop_union(&screens).ok_or(INVALID)?) != Some(rect) {
            return Err(INVALID);
        }
        let (w, h) = (rect.width as u32, rect.height as u32);
        let mut rgba = vec![0; rgba_length(w, h)?];
        for alpha in rgba.iter_mut().skip(3).step_by(4) {
            *alpha = 255
        }
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("capture.png");
        // Capture each display separately. Retina backing scales can differ on either
        // side of a seam. Return exactly one opaque pixel per desktop coordinate.
        for part in screens.into_iter().filter_map(|s| s.intersect(rect)) {
            let region = format!("{},{},{},{}", part.x, part.y, part.width, part.height);
            if !Command::new("/usr/sbin/screencapture")
                .args(["-x", "-t", "png", "-R", &region])
                .arg(&path)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?
                .success()
            {
                return Err(PlatformError::Unavailable(
                    "系统截屏失败，请检查录屏权限和显示器连接",
                ));
            }
            let frame = capture_png::decode(File::open(&path)?)?;
            crate::macos_common::copy_display(&mut rgba, rect, part, &frame);
        }
        Ok(CapturedFrame {
            width: w,
            height: h,
            rgba,
        })
    }
}
impl ScrollInjector for PlatformBundle {
    fn inject_wheel_delta(&self, delta: i32) -> Result<(), PlatformError> {
        if delta == 0 {
            return Ok(());
        }
        unsafe {
            if !CGPreflightPostEventAccess() {
                return Err(super::hotkey::PERMISSION);
            }
            let event = Cf::take(CGEventCreateScrollWheelEvent2(
                NIL,
                1,
                1,
                delta.signum(),
                0,
                0,
            ))
            .ok_or(INVALID)?;
            CGEventPost(0, event.id());
        }
        Ok(())
    }
}
