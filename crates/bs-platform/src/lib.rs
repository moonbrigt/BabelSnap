use thiserror::Error;

use bs_core::OcrLine;

mod autostart;
mod blob;
mod capture;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod capture_png;
pub use capture::*;
mod selection;
pub use selection::*;
pub mod diagnostics;
mod hotkey;
pub mod selection_diag;
pub use hotkey::*;
mod listener_owner;
mod single_instance;
mod tray;
pub use autostart::OsAutoStart;
pub use blob::{BlobProtector, MemoryBlobProtector, PlatformBlobProtector};
pub use listener_owner::owns_loopback_listener;
pub use single_instance::{SingleInstanceGuard, SingleInstanceOutcome, acquire_single_instance};
pub use tray::{TrayCommand, TrayConfig, TrayHandle, start_tray};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(test, target_os = "macos"))]
mod macos_common;
#[cfg(target_os = "windows")]
mod win;

#[cfg(windows)]
#[path = "win/dxgi_capture.rs"]
mod dxgi_capture;
#[cfg(windows)]
pub use dxgi_capture::{StreamCaptureFrame, StreamRegionCapturer};

#[cfg(windows)]
#[path = "win/native_text.rs"]
mod gdi_text;

/// Short-lived, thread-local text strikes for offscreen image translation.
pub mod native_text {
    #[cfg(windows)]
    pub use super::gdi_text::Strike;

    pub struct LineMetrics {
        pub width: u32,
        pub height: u32,
        /// Pixel advances indexed by Unicode scalar, including zero-width marks.
        pub advances: Vec<f32>,
    }

    /// Tightly cropped, one-channel ink. Baseline is relative to the crop.
    pub struct Mask {
        pub width: u32,
        pub height: u32,
        pub baseline: i32,
        pub alpha: Vec<u8>,
    }

    #[cfg(not(windows))]
    pub struct Strike;

    #[cfg(not(windows))]
    impl Strike {
        pub fn new(_size: f32, _bold: bool) -> Option<Self> {
            None
        }

        pub fn measure_line(&self, _text: &str) -> Option<LineMetrics> {
            None
        }

        pub fn rasterize(&self, _text: &str, _light_ink: bool) -> Option<Mask> {
            None
        }
    }
}

#[cfg(target_os = "linux")]
pub use linux::selection::write_wayland_clipboard;
#[cfg(target_os = "linux")]
pub use linux::{PlatformBundle, current_process_rss_bytes, cursor_position, process_rss_bytes};
#[cfg(target_os = "macos")]
pub use macos::{PlatformBundle, current_process_rss_bytes, cursor_position, process_rss_bytes};
#[cfg(target_os = "windows")]
pub use win::{
    CaptureHideGuard, CaptureSurface, ChildJob, PlatformBundle, ScrollTarget, ScrollWheelError,
    WheelTakeover, WindowsNativeOcr, capture_window_candidates, clamp_window_position,
    clipboard_sequence, current_process_rss_bytes, cursor_position,
    enable_per_monitor_dpi_awareness, exclude_window_from_capture, hide_window_for_capture,
    process_rss_bytes, trim_working_set, write_clipboard_if_unchanged,
};

#[cfg(not(target_os = "windows"))]
pub fn trim_working_set() {}

#[cfg(not(target_os = "windows"))]
pub fn clamp_window_position(_x: i32, _y: i32, _width: u32, _height: u32) -> Option<(i32, i32)> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
#[derive(Debug, Default)]
pub struct PlatformBundle;

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub fn current_process_rss_bytes() -> Option<u64> {
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub fn process_rss_bytes(_pid: u32) -> Option<u64> {
    None
}

#[derive(Debug, Error)]
pub enum PlatformError {
    #[error("{0} is not supported")]
    Unsupported(&'static str),
    #[error("{0}")]
    Unavailable(&'static str),
    #[error("请松开修饰键后重新划选")]
    SelectionKeysHeld,
    #[error("快捷键已被占用或被系统保留，请录制其他组合")]
    HotkeyConflict,
    #[error("系统凭据加密或解密失败")]
    SecretProtectionFailed,
    #[error("保存通用设置失败，且无法恢复系统开机启动项")]
    AutoStartRollbackFailed,
    #[error("platform I/O error: {0}")]
    Io(String),
    #[error("platform error: {0}")]
    Other(String),
}

impl From<std::io::Error> for PlatformError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformId {
    Windows,
    Linux,
    MacOs,
    Other,
}

pub const fn current_platform() -> PlatformId {
    if cfg!(target_os = "windows") {
        PlatformId::Windows
    } else if cfg!(target_os = "linux") {
        PlatformId::Linux
    } else if cfg!(target_os = "macos") {
        PlatformId::MacOs
    } else {
        PlatformId::Other
    }
}

pub const fn platform_label() -> &'static str {
    match current_platform() {
        PlatformId::Windows => "Windows",
        PlatformId::Linux => "Linux",
        PlatformId::MacOs => "macOS",
        PlatformId::Other => "Other",
    }
}

pub trait SecretVault {
    fn get(&self, key: &str) -> Result<Option<Vec<u8>>, PlatformError>;
    fn set(&self, key: &str, value: &[u8]) -> Result<(), PlatformError>;
    fn delete(&self, key: &str) -> Result<(), PlatformError>;
}

pub use TrayHandle as TrayHost;

impl TrayHandle for PlatformBundle {
    fn set_tooltip(&self, _text: &str) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("system tray"))
    }

    fn set_language(&self, _english: bool) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("system tray"))
    }

    fn is_supported(&self) -> bool {
        false
    }
}

pub trait HotkeyManager {
    fn register(&self, shortcut: &str) -> Result<(), PlatformError>;
    fn unregister_all(&self) -> Result<(), PlatformError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl CapturedFrame {
    pub fn validate_ocr_pixels(&self) -> Result<(), bs_core::CoreError> {
        bs_core::validate_image_dimensions(self.width, self.height)?;
        let bytes = u64::from(self.width) * u64::from(self.height) * 4;
        if u64::try_from(self.rgba.len()).ok() != Some(bytes) {
            return Err(bs_core::CoreError::InvalidImageSize);
        }
        Ok(())
    }
}

pub trait ScrollInjector {
    fn inject_wheel_delta(&self, delta: i32) -> Result<(), PlatformError>;
}

pub trait SelectionHook {
    fn set_enabled(&self, enabled: bool) -> Result<(), PlatformError>;
    fn is_enabled(&self) -> Result<bool, PlatformError>;
}

pub trait NativeOcr {
    fn available_languages(&self) -> Result<Vec<String>, PlatformError>;
    fn recognize_image(
        &self,
        image_bytes: &[u8],
        language: &str,
    ) -> Result<Vec<OcrLine>, PlatformError>;
    #[cfg(windows)]
    fn recognize_frame(
        &self,
        frame: &CapturedFrame,
        language: &str,
    ) -> Result<Vec<OcrLine>, PlatformError>;
}

pub trait AutoStart {
    fn is_enabled(&self) -> Result<bool, PlatformError>;
    fn set_enabled(&self, enabled: bool) -> Result<(), PlatformError>;
}

impl SecretVault for PlatformBundle {
    fn get(&self, _key: &str) -> Result<Option<Vec<u8>>, PlatformError> {
        Err(PlatformError::Unsupported("secret vault"))
    }

    fn set(&self, _key: &str, _value: &[u8]) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("secret vault"))
    }

    fn delete(&self, _key: &str) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("secret vault"))
    }
}

impl HotkeyManager for PlatformBundle {
    fn register(&self, _shortcut: &str) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("global hotkeys"))
    }

    fn unregister_all(&self) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("global hotkeys"))
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
impl ScreenCapturer for PlatformBundle {
    fn capture_primary_size(&self) -> Result<(u32, u32), PlatformError> {
        Err(PlatformError::Unsupported("screen capture"))
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
impl ScrollInjector for PlatformBundle {
    fn inject_wheel_delta(&self, _delta: i32) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("scroll injection"))
    }
}

impl SelectionHook for PlatformBundle {
    fn set_enabled(&self, _enabled: bool) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("selection hook"))
    }

    fn is_enabled(&self) -> Result<bool, PlatformError> {
        Err(PlatformError::Unsupported("selection hook"))
    }
}

#[cfg(not(target_os = "macos"))]
impl NativeOcr for PlatformBundle {
    fn available_languages(&self) -> Result<Vec<String>, PlatformError> {
        #[cfg(target_os = "windows")]
        return WindowsNativeOcr.available_languages();
        #[cfg(target_os = "linux")]
        return Ok(Vec::new());
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        return Err(PlatformError::Unsupported(NATIVE_OCR_UNAVAILABLE));
    }

    #[cfg(windows)]
    fn recognize_frame(
        &self,
        frame: &CapturedFrame,
        language: &str,
    ) -> Result<Vec<OcrLine>, PlatformError> {
        WindowsNativeOcr.recognize_frame(frame, language)
    }

    fn recognize_image(
        &self,
        _image_bytes: &[u8],
        _language: &str,
    ) -> Result<Vec<OcrLine>, PlatformError> {
        #[cfg(target_os = "windows")]
        return WindowsNativeOcr.recognize_image(_image_bytes, _language);
        #[cfg(not(target_os = "windows"))]
        return Err(PlatformError::Unsupported(NATIVE_OCR_UNAVAILABLE));
    }
}

#[cfg(target_os = "linux")]
const NATIVE_OCR_UNAVAILABLE: &str = "Linux 无系统原生 OCR，请使用 RapidOCR";
#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
const NATIVE_OCR_UNAVAILABLE: &str = "当前系统无原生 OCR，请使用 RapidOCR";

impl AutoStart for PlatformBundle {
    fn is_enabled(&self) -> Result<bool, PlatformError> {
        Err(PlatformError::Unsupported("autostart"))
    }

    fn set_enabled(&self, _enabled: bool) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported("autostart"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_target_platform() {
        let expected = match std::env::consts::OS {
            "windows" => (PlatformId::Windows, "Windows"),
            "linux" => (PlatformId::Linux, "Linux"),
            "macos" => (PlatformId::MacOs, "macOS"),
            _ => (PlatformId::Other, "Other"),
        };
        assert_eq!((current_platform(), platform_label()), expected);
    }

    #[test]
    fn platform_stubs_report_unsupported() {
        fn assert_unsupported<T>(result: Result<T, PlatformError>) {
            assert!(matches!(result, Err(PlatformError::Unsupported(_))));
        }

        let platform = PlatformBundle;
        assert_unsupported(platform.get("test"));
        assert_unsupported(platform.set("test", b"value"));
        assert_unsupported(platform.delete("test"));
        assert!(!platform.is_supported());
        assert_unsupported(platform.set_tooltip("BabelSnap"));
        assert_unsupported(platform.register("Ctrl+T"));
        assert_unsupported(platform.unregister_all());
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        assert_unsupported(platform.capture_primary_size());
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        assert_unsupported(platform.inject_wheel_delta(120));
        assert_unsupported(SelectionHook::set_enabled(&platform, true));
        assert_unsupported(SelectionHook::is_enabled(&platform));
        #[cfg(not(any(windows, target_os = "macos")))]
        assert_unsupported(platform.recognize_image(&[], "auto"));
        #[cfg(target_os = "linux")]
        assert!(platform.available_languages().unwrap().is_empty());
        assert_unsupported(AutoStart::is_enabled(&platform));
        assert_unsupported(AutoStart::set_enabled(&platform, true));
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn measures_current_process_rss() {
        assert!(current_process_rss_bytes().is_some_and(|bytes| bytes > 0));
    }
}
#[cfg(windows)]
pub mod update;
