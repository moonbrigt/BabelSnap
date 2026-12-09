use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::{CoreError, UiLanguage};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HistoryRetention {
    #[serde(alias = "Off")]
    Off,
    #[default]
    #[serde(alias = "Hours24")]
    Hours24,
    #[serde(alias = "Days7")]
    Days7,
    #[serde(alias = "Days30")]
    Days30,
    #[serde(alias = "Forever")]
    Forever,
}

impl HistoryRetention {
    /// Off stops recording and leaves existing history intact.
    pub fn cutoff_utc_ms(self, now_utc_ms: i64) -> Option<i64> {
        let days = match self {
            Self::Hours24 => 1,
            Self::Days7 => 7,
            Self::Days30 => 30,
            Self::Off | Self::Forever => return None,
        };
        Some(now_utc_ms.saturating_sub(days * 86_400_000))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralSettings {
    pub ui_language: UiLanguage,
    pub start_on_login: bool,
    pub close_to_tray: bool,
    pub results_directory: PathBuf,
    pub hide_main_window_on_capture: bool,
    #[serde(alias = "historyRetention")]
    pub history_retention: HistoryRetention,
    pub local_model_idle_unload_secs: u64,
    pub rapidocr_idle_unload_secs: u64,
    pub auto_check_updates: bool,
    pub ignored_update_version: Option<String>,
    #[serde(default = "default_silent_ocr_hotkey")]
    pub silent_ocr_hotkey: Option<String>,
    /// Legacy override, used when model-pool.json has no Silent OCR binding yet.
    #[serde(default)]
    pub silent_ocr_engine_id: Option<String>,
}

fn default_silent_ocr_hotkey() -> Option<String> {
    Some("Ctrl+Alt+O".into())
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self::for_results_directory(PathBuf::new())
    }
}

impl GeneralSettings {
    pub fn for_results_directory(results_directory: PathBuf) -> Self {
        Self {
            ui_language: UiLanguage::ZhHans,
            start_on_login: false,
            close_to_tray: true,
            results_directory,
            hide_main_window_on_capture: true,
            history_retention: HistoryRetention::Hours24,
            local_model_idle_unload_secs: 60,
            rapidocr_idle_unload_secs: 120,
            auto_check_updates: true,
            ignored_update_version: None,
            silent_ocr_hotkey: default_silent_ocr_hotkey(),
            silent_ocr_engine_id: None,
        }
    }

    pub fn validate(&self) -> Result<Self, CoreError> {
        if !self.results_directory.is_absolute() {
            return Err(CoreError::InvalidResultsDirectory);
        }
        if !matches!(self.local_model_idle_unload_secs, 0 | 15..=3600)
            || !matches!(self.rapidocr_idle_unload_secs, 0 | 30..=3600)
        {
            return Err(CoreError::InvalidUnloadTimeout);
        }
        Ok(self.clone())
    }
}
