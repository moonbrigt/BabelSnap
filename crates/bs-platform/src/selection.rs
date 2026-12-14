use crate::PlatformError;
use bs_core::{
    IntPoint, IntRect, SelectionSettings, SelectionTriggerMode, selection::SelectionInput,
};
use std::{sync::Arc, time::Instant};

#[cfg(windows)]
pub const SELECTION_COPY_MISSED: &str = "目标应用未提供新的剪贴板内容";
pub const SELECTION_CLIPBOARD_TOO_LARGE: &str = "剪贴板内容过大，已保留原内容";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionTarget {
    pub window: isize,
    pub pid: u32,
}
#[cfg(windows)]
#[derive(Clone, Copy, Debug)]
pub struct SelectionFocus {
    pub(crate) control: SelectionTarget,
    pub(crate) press: u64,
}
#[derive(Clone, Copy, Debug)]
pub struct SelectionSample {
    pub target: SelectionTarget,
    pub input: SelectionInput,
    pub point: IntPoint,
    pub time: Instant,
    pub clipboard_sequence: u32,
    /// Bound to the press generation and foreground frame sampled at mouse-up.
    #[cfg(windows)]
    pub focus: Option<SelectionFocus>,
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
use bs_core::selection::ForegroundAppInfo;
pub type SelectionCallback = Arc<dyn Fn(SelectionSample) + Send + Sync>;
pub fn clamp_to_work_area(point: IntPoint, width: u32, height: u32, work: IntRect) -> IntPoint {
    let axis = |p: i32, start: i32, length: i32, size: u32| {
        let room = (i64::from(length) - i64::from(size)).max(0);
        i64::from(p).clamp(i64::from(start), i64::from(start) + room) as i32
    };
    IntPoint::new(
        axis(point.x, work.x, work.width, width),
        axis(point.y, work.y, work.height, height),
    )
}

#[derive(Default)]
pub struct SelectionHookHost {
    #[cfg(target_os = "macos")]
    worker: Option<crate::macos::selection::Listener>,
    #[cfg(target_os = "linux")]
    worker: Option<crate::linux::selection::Listener>,
    #[cfg(windows)]
    worker: Option<crate::win::selection_hooks::Worker>,
}
impl SelectionHookHost {
    pub fn configure(
        &mut self,
        settings: Option<&SelectionSettings>,
        callback: SelectionCallback,
    ) -> Result<(), PlatformError> {
        self.disable();
        let Some(s) = settings.filter(|s| s.enabled && !s.is_paused) else {
            return Ok(());
        };
        use SelectionTriggerMode::*;
        if s.mode == SelectThenHotkey {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        {
            self.worker = Some(crate::macos::selection::Listener::start(s, callback)?);
            Ok(())
        }
        #[cfg(target_os = "linux")]
        {
            self.worker = Some(crate::linux::selection::Listener::start(s, callback)?);
            Ok(())
        }
        #[cfg(windows)]
        {
            self.worker = Some(crate::win::selection_hooks::Worker::start(s, callback)?);
            Ok(())
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            let _ = callback;
            Err(PlatformError::Unsupported("当前平台尚未支持划词监听"))
        }
    }
    pub fn disable(&mut self) {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        drop(self.worker.take());
    }
    pub fn is_mouse_hook_installed(&self) -> bool {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        {
            self.worker.as_ref().is_some_and(|w| w.mouse)
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            false
        }
    }
    pub fn is_keyboard_hook_installed(&self) -> bool {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        {
            self.worker.as_ref().is_some_and(|w| w.keyboard)
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        {
            false
        }
    }
}
#[cfg(target_os = "linux")]
pub use crate::linux::selection::{
    acquire_selected_text, app_info, clamp_popup_to_work_area, foreground_sample,
    list_running_visible_apps, popup_work_area,
};
#[cfg(target_os = "macos")]
pub use crate::macos::selection::{
    acquire_selected_text, app_info, clamp_popup_to_work_area, foreground_sample,
    list_running_visible_apps, popup_work_area,
};
#[cfg(windows)]
pub use crate::win::selection_apps::{
    app_info, clamp_popup_to_work_area, foreground_sample, list_running_visible_apps,
    popup_work_area,
};
#[cfg(windows)]
pub use crate::win::selection_text::{
    SelectionSource, acquire_selected_text, acquire_selected_text_with_progress,
};

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn popup_work_area(_: IntPoint) -> Option<IntRect> {
    None
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn clamp_popup_to_work_area(x: i32, y: i32, _width: u32, _height: u32) -> IntPoint {
    IntPoint::new(x, y)
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn app_info(_: SelectionTarget) -> Option<ForegroundAppInfo> {
    None
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn foreground_sample() -> Option<SelectionSample> {
    None
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn list_running_visible_apps() -> Result<Vec<ForegroundAppInfo>, PlatformError> {
    Err(PlatformError::Unsupported("当前平台尚未支持应用选择"))
}
#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn acquire_selected_text(
    _: SelectionSample,
    _: bool,
    _: &dyn Fn() -> bool,
) -> Result<Option<String>, PlatformError> {
    Err(PlatformError::Unsupported("当前平台尚未支持划词取词"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn popup_clamps_to_work_area_on_negative_and_positive_monitors() {
        for x in [-1920, 0, 1920] {
            let work = IntRect::new(x, -20, 1920, 1040);
            assert_eq!(
                clamp_to_work_area(IntPoint::new(x + 1918, 1060), 400, 250, work),
                IntPoint::new(x + 1520, 770)
            );
            assert_eq!(
                clamp_to_work_area(IntPoint::new(x - 600, -900), 400, 250, work),
                IntPoint::new(x, -20)
            );
            assert_eq!(
                clamp_to_work_area(IntPoint::new(x + 80, 1), 3000, 2000, work),
                IntPoint::new(x, -20)
            );
        }
    }
    #[cfg(windows)]
    #[test]
    fn real_selection_hook_lifecycle() {
        use SelectionTriggerMode::*;
        let mut host = SelectionHookHost::default();
        for (mode, mouse, key) in [
            (HoldModifierDrag, true, true),
            (DoubleCtrlC, false, true),
            (SelectionHoverIcon, true, false),
            (AutoOnSelect, true, false),
            (SelectThenHotkey, false, false),
            (HoldModifierDrag, true, true),
        ] {
            host.configure(
                Some(&SelectionSettings {
                    mode,
                    ..Default::default()
                }),
                Arc::new(|_| {}),
            )
            .unwrap();
            assert_eq!(
                (
                    host.is_mouse_hook_installed(),
                    host.is_keyboard_hook_installed()
                ),
                (mouse, key)
            );
        }
        host.disable();
        assert!(!host.is_mouse_hook_installed() && !host.is_keyboard_hook_installed());
        let callback: SelectionCallback = Arc::new(|_| {});
        let released = Arc::downgrade(&callback);
        host.configure(Some(&SelectionSettings::default()), callback)
            .unwrap();
        assert!(released.upgrade().is_some());
        drop(host);
        // The hook thread is the sole callback owner. Drop waits for it to unhook and exit.
        assert!(released.upgrade().is_none());
    }
    #[cfg(windows)]
    #[test]
    fn visible_apps_exclude_current_process() {
        assert!(
            list_running_visible_apps()
                .unwrap()
                .iter()
                .all(|a| a.pid != std::process::id() && !a.process_name.is_empty())
        );
        assert!(
            app_info(SelectionTarget {
                window: 0,
                pid: std::process::id()
            })
            .is_none()
        );
    }
}
