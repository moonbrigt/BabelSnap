use crate::{CapturedFrame, PlatformError};
use bs_core::IntRect;

#[derive(Debug)]
pub struct DesktopSnapshot {
    pub bounds: IntRect,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub trait ScreenCapturer {
    fn virtual_desktop_bounds(&self) -> Result<IntRect, PlatformError> {
        Err(PlatformError::Unsupported("virtual desktop capture"))
    }

    fn capture_virtual_desktop_rgba(&self) -> Result<DesktopSnapshot, PlatformError> {
        let bounds = self.virtual_desktop_bounds()?;
        let frame = self.capture_region_rgba(bounds)?;
        Ok(DesktopSnapshot {
            bounds,
            width: frame.width,
            height: frame.height,
            rgba: frame.rgba,
        })
    }

    fn capture_region_rgba(&self, _rect: IntRect) -> Result<CapturedFrame, PlatformError> {
        Err(PlatformError::Unsupported("region capture"))
    }
    fn capture_primary_size(&self) -> Result<(u32, u32), PlatformError>;
}

/// Top, bottom, left, right. Empty strips are intentionally retained.
pub fn compute_dim_mask_rects(desktop: IntRect, selection: IntRect) -> [IntRect; 4] {
    let r = selection.clamp_to(desktop);
    [
        IntRect::new(desktop.x, desktop.y, desktop.width, r.y - desktop.y),
        IntRect::new(
            desktop.x,
            r.bottom(),
            desktop.width,
            desktop.bottom() - r.bottom(),
        ),
        IntRect::new(desktop.x, r.y, r.x - desktop.x, r.height),
        IntRect::new(r.right(), r.y, desktop.right() - r.right(), r.height),
    ]
}

#[cfg(not(target_os = "windows"))]
mod fallback {
    pub struct CaptureHideGuard;
    pub fn enable_per_monitor_dpi_awareness() {}
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    pub fn cursor_position() -> Option<bs_core::IntPoint> {
        None
    }
    pub fn hide_window_for_capture(_: isize) -> CaptureHideGuard {
        CaptureHideGuard
    }
    pub fn exclude_window_from_capture(_: isize) -> bool {
        false
    }
}
#[cfg(not(target_os = "windows"))]
pub use fallback::*;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn masks_partition_negative_origin_desktop() {
        let d = IntRect::new(-90, -20, 160, 80);
        for r in [
            IntRect::new(-20, 10, 30, 24),
            IntRect::new(-90, -20, 30, 80),
            d,
            IntRect::new(110, 80, 20, 20),
        ] {
            let masks = compute_dim_mask_rects(d, r);
            for y in d.y..d.bottom() {
                for x in d.x..d.right() {
                    let p = bs_core::IntPoint::new(x, y);
                    assert_eq!(
                        masks.iter().filter(|m| m.contains(p)).count(),
                        usize::from(!r.contains(p))
                    );
                }
            }
        }
    }
}
