use bs_core::IntRect;
use std::{
    mem::size_of_val,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, RECT},
    Graphics::{
        Dwm::*,
        Gdi::{EnumDisplayMonitors, HDC, HMONITOR},
    },
    UI::WindowsAndMessaging::*,
};

struct Candidates {
    desktop: IntRect,
    regions: Vec<IntRect>,
    children_left: usize,
}

impl Candidates {
    fn covered(&self) -> bool {
        self.regions.last() == Some(&IntRect::new(0, 0, self.desktop.width, self.desktop.height))
    }

    fn append(&mut self, frame: RECT) {
        let rect = IntRect::new(
            frame.left,
            frame.top,
            frame.right - frame.left,
            frame.bottom - frame.top,
        );
        if let Some(r) = rect.intersect(self.desktop)
            && r.width >= 16
            && r.height >= 16
        {
            self.regions.push(IntRect::new(
                r.x - self.desktop.x,
                r.y - self.desktop.y,
                r.width,
                r.height,
            ));
        }
    }

    // Only inspect native window geometry. Bound traversal even if a foreign
    // process rearranges its child list as we enumerate it.
    fn panels(&mut self, hwnd: HWND, parent: IntRect, depth: usize) {
        if depth == 0 || self.children_left == 0 {
            return;
        }
        let mut child = unsafe { GetWindow(hwnd, GW_CHILD) };
        while !child.is_null() && self.children_left > 0 {
            self.children_left -= 1;
            let mut bounds = RECT::default();
            let visible = unsafe {
                IsWindowVisible(child) != 0
                    && GetWindowLongW(child, GWL_STYLE) as u32 & WS_DISABLED == 0
                    && GetWindowLongW(child, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT == 0
                    && GetWindowRect(child, &mut bounds) != 0
            };
            if visible && let Some(region) = panel(parent, bounds) {
                self.panels(child, region, depth - 1);
                if region != parent {
                    self.append(RECT {
                        left: region.x,
                        top: region.y,
                        right: region.right(),
                        bottom: region.bottom(),
                    });
                }
            }
            child = unsafe { GetWindow(child, GW_HWNDNEXT) };
        }
    }
}

fn panel(parent: IntRect, rect: RECT) -> Option<IntRect> {
    let area = IntRect::new(
        rect.left,
        rect.top,
        rect.right - rect.left,
        rect.bottom - rect.top,
    );
    let clipped = area.intersect(parent)?;
    // Avoid selecting icon buttons, scroll thumbs and thin separators.
    (clipped.width >= 96 && clipped.height >= 64).then_some(clipped)
}

fn visible_on_desktop(visible: bool, minimized: bool) -> bool {
    visible && !minimized
}

fn eligible_style(style: u32, extended: u32) -> bool {
    style & WS_DISABLED == 0
        && extended & (WS_EX_LAYERED | WS_EX_TRANSPARENT) != WS_EX_LAYERED | WS_EX_TRANSPARENT
        && extended & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) != WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE
}

fn window_frame(hwnd: HWND) -> Option<RECT> {
    // Only window-manager and compositor metadata. Never message the owning UI thread.
    unsafe {
        if !visible_on_desktop(IsWindowVisible(hwnd) != 0, IsIconic(hwnd) != 0) {
            return None;
        }
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let extended = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        if !eligible_style(style, extended) {
            return None;
        }
        let mut cloak = 0u32;
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as _,
            (&raw mut cloak).cast(),
            size_of_val(&cloak) as _,
        );
        if !uncloaked(cloak) {
            return None;
        }
        let mut name = [0u16; 128];
        let count = GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as _) as usize;
        if ["Progman", "WorkerW", "BabelSnap.Capture"]
            .iter()
            .any(|class| name[..count].iter().copied().eq(class.encode_utf16()))
        {
            return None;
        }
        let mut frame = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as _,
            (&raw mut frame).cast(),
            size_of_val(&frame) as _,
        ) < 0
            && GetWindowRect(hwnd, &mut frame) == 0
        {
            return None;
        }
        Some(frame)
    }
}

fn uncloaked(cloak: u32) -> bool {
    cloak == 0
}

/// Z-ordered visible window frames, then monitor fallbacks, in capture-local pixels.
pub fn capture_window_candidates(desktop: IntRect) -> Vec<IntRect> {
    unsafe extern "system" fn window(hwnd: HWND, data: LPARAM) -> i32 {
        if let Some(frame) = window_frame(hwnd) {
            let candidates = unsafe { &mut *(data as *mut Candidates) };
            let parent = IntRect::new(
                frame.left,
                frame.top,
                frame.right - frame.left,
                frame.bottom - frame.top,
            );
            if parent.intersect(candidates.desktop).is_none() {
                return 1;
            }
            if unsafe { IsZoomed(hwnd) } != 0 {
                candidates.panels(hwnd, parent, 4);
            }
            candidates.append(frame);
            // Hover picks the first containing region in Z order. Nothing below
            // a desktop-covering frame can win, including its child panels.
            if candidates.covered() {
                return 0;
            }
        }
        1
    }
    unsafe extern "system" fn monitor(_: HMONITOR, _: HDC, rect: *mut RECT, data: LPARAM) -> i32 {
        unsafe { (&mut *(data as *mut Candidates)).append(*rect) };
        1
    }
    let mut snapshot = Candidates {
        desktop,
        regions: Vec::new(),
        children_left: 96,
    };
    let data = (&raw mut snapshot) as LPARAM;
    // Both enumerators call back synchronously while snapshot lives on this stack.
    let started = crate::diagnostics::enabled().then(std::time::Instant::now);
    unsafe { EnumWindows(Some(window), data) };
    let count = snapshot.regions.len();
    if let Some(started) = started {
        crate::diagnostics::record(|| crate::diagnostics::Event::windows(count, started.elapsed()));
    }
    unsafe { EnumDisplayMonitors(null_mut(), null(), Some(monitor), data) };
    if snapshot.regions.len() == count {
        snapshot
            .regions
            .push(IntRect::new(0, 0, desktop.width, desktop.height));
    }
    snapshot.regions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_hidden_cloaked_and_click_through_windows() {
        assert!(eligible_style(0, WS_EX_LAYERED));
        assert!(!visible_on_desktop(false, false));
        assert!(!visible_on_desktop(true, true));
        assert!(!uncloaked(2));
        assert!(!eligible_style(WS_DISABLED, 0));
        assert!(!eligible_style(0, WS_EX_LAYERED | WS_EX_TRANSPARENT));
    }

    #[test]
    fn only_a_frame_covering_the_entire_virtual_desktop_stops_enumeration() {
        let mut c = Candidates {
            desktop: IntRect::new(-1920, 0, 3840, 1080),
            regions: vec![],
            children_left: 0,
        };
        c.append(RECT {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        });
        assert!(!c.covered());
        c.append(RECT {
            left: -1922,
            top: -2,
            right: 1922,
            bottom: 1082,
        });
        assert!(c.covered());
    }

    #[test]
    fn clips_then_translates_frames_and_discards_slivers() {
        let mut c = Candidates {
            desktop: IntRect::new(-100, -20, 400, 200),
            regions: vec![],
            children_left: 0,
        };
        for right in [-90, 50] {
            c.append(RECT {
                left: -120,
                top: -30,
                right,
                bottom: 80,
            });
        }
        assert_eq!(c.regions, [IntRect::new(0, 0, 150, 100)]);
    }

    #[test]
    fn child_panels_are_clipped_before_converting_negative_desktop_coordinates() {
        let parent = IntRect::new(-1920, -520, 1920, 1080);
        let rect = RECT {
            left: -2200,
            top: -590,
            right: -400,
            bottom: 20,
        };
        assert_eq!(
            panel(parent, rect),
            Some(IntRect::new(-1920, -520, 1520, 540))
        );
        assert_eq!(
            panel(
                parent,
                RECT {
                    bottom: -490,
                    ..rect
                }
            ),
            None
        );
        assert_eq!(
            panel(
                parent,
                RECT {
                    right: -1900,
                    ..rect
                }
            ),
            None
        );
    }

    #[test]
    fn snapshots_the_current_desktop() {
        use crate::{PlatformBundle, ScreenCapturer};
        let bounds = PlatformBundle.virtual_desktop_bounds().unwrap();
        let start = std::time::Instant::now();
        let frames = capture_window_candidates(bounds);
        eprintln!(
            "window snapshot: {:?} for {} candidates",
            start.elapsed(),
            frames.len()
        );
        assert!(!frames.is_empty());
    }
}
