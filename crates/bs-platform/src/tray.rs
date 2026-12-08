use std::sync::Arc;

use crate::PlatformError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum TrayCommand {
    OpenWindow = 1,
    UnloadLocalModel,
    Quit,
    #[cfg(target_os = "macos")]
    Capture,
    #[cfg(target_os = "macos")]
    ToggleSelection,
}

impl TrayCommand {
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    pub(crate) const ALL: [Self; 3] = [Self::OpenWindow, Self::UnloadLocalModel, Self::Quit];

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    pub(crate) fn label(self, english: bool) -> &'static str {
        match (self, english) {
            (Self::OpenWindow, false) => "打开主窗口",
            (Self::OpenWindow, true) => "Open main window",
            (Self::UnloadLocalModel, false) => "卸载本地模型",
            (Self::UnloadLocalModel, true) => "Unload local model",
            #[cfg(target_os = "macos")]
            (Self::Capture, false) => "立即截图",
            #[cfg(target_os = "macos")]
            (Self::Capture, true) => "Capture now",
            #[cfg(target_os = "macos")]
            (Self::ToggleSelection, false) => "暂停或恢复划词",
            #[cfg(target_os = "macos")]
            (Self::ToggleSelection, true) => "Pause or resume selection",
            (Self::Quit, false) => "退出 BabelSnap",
            (Self::Quit, true) => "Quit BabelSnap",
        }
    }
}

pub struct TrayConfig {
    pub tooltip: String,
    pub icon_rgba: Vec<u8>,
    pub icon_width: u32,
    pub icon_height: u32,
    #[cfg(target_os = "macos")]
    pub icon_png: Vec<u8>,
    pub icon_ico: Vec<u8>,
    pub english: bool,
}

pub trait TrayHandle: Send {
    fn set_tooltip(&self, text: &str) -> Result<(), PlatformError>;
    fn set_language(&self, english: bool) -> Result<(), PlatformError>;
    fn is_supported(&self) -> bool;
}

pub fn start_tray(
    config: TrayConfig,
    on_command: Arc<dyn Fn(TrayCommand) + Send + Sync>,
) -> Result<Option<Box<dyn TrayHandle>>, PlatformError> {
    #[cfg(target_os = "linux")]
    use crate::linux::start_tray;
    #[cfg(target_os = "macos")]
    use crate::macos::start_tray;
    #[cfg(target_os = "windows")]
    use crate::win::start_tray;

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    return start_tray(config, on_command);
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (config, on_command);
        Ok(None)
    }
}
