use crate::CoreError;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureSettings {
    pub hotkey: String,
    #[serde(default)]
    pub quick_pin_hotkey: Option<String>,
    /// Absent entries inherit their defaults. An empty value means explicitly cleared.
    /// Preserve unknown action IDs and the original quick pin binding for rollback.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub overlay_shortcuts: std::collections::BTreeMap<String, String>,
    pub hide_main_window_on_capture: bool,
}
impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            hotkey: "Ctrl+Alt+A".into(),
            quick_pin_hotkey: None,
            overlay_shortcuts: Default::default(),
            hide_main_window_on_capture: true,
        }
    }
}
impl CaptureSettings {
    pub fn validate(mut self) -> Result<Self, CoreError> {
        if !self.hotkey.is_empty() {
            self.hotkey = hotkey(&self.hotkey)?;
        }
        self.quick_pin_hotkey = self
            .quick_pin_hotkey
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_owned);
        Ok(self)
    }
}
fn hotkey(input: &str) -> Result<String, CoreError> {
    if input.trim().is_empty() {
        Err(CoreError::InvalidHotkey)
    } else {
        Ok(input.trim().into())
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SelectionTriggerMode {
    HoldModifierDrag,
    SelectThenHotkey,
    SelectionHoverIcon,
    DoubleCtrlC,
    AutoOnSelect,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HoldModifier {
    Ctrl,
    Alt,
    Shift,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionSettings {
    pub enabled: bool,
    pub mode: SelectionTriggerMode,
    pub hold_modifier: HoldModifier,
    pub hotkey: String,
    pub is_paused: bool,
    pub blacklisted_processes: Vec<String>,
}
impl Default for SelectionSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            mode: SelectionTriggerMode::HoldModifierDrag,
            hold_modifier: HoldModifier::Ctrl,
            hotkey: "Alt+Q".into(),
            is_paused: false,
            blacklisted_processes: Vec::new(),
        }
    }
}
pub fn normalize_process_name(name: &str) -> String {
    let name = name.trim().to_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).trim_end().into()
}
const ALIASES: &[&[&str]] = &[
    &["微信", "weixin", "wechat", "wechatappex"],
    &["企业微信", "wxwork"],
    &["钉钉", "dingtalk"],
    &["飞书", "feishu", "lark"],
    &["qq", "tim"],
    &["vscode", "vs code", "code"],
    &["edge", "msedge"],
    &["记事本", "notepad"],
];
impl SelectionSettings {
    pub fn is_process_blacklisted(&self, process_name: &str) -> bool {
        self.is_app_blacklisted(process_name, None, None)
    }
    pub fn is_app_blacklisted(
        &self,
        process_name: &str,
        display_name: Option<&str>,
        window_title: Option<&str>,
    ) -> bool {
        let process = normalize_process_name(process_name);
        let metadata = [display_name, window_title].map(|s| s.map(str::to_lowercase));
        self.blacklisted_processes.iter().any(|name| {
            let key = normalize_process_name(name);
            !key.is_empty()
                && (key == process
                    || ALIASES.iter().any(|group| {
                        group.contains(&key.as_str()) && group.contains(&process.as_str())
                    })
                    || metadata.iter().flatten().any(|s| s.contains(&key)))
        })
    }
    pub fn validate(mut self) -> Result<Self, CoreError> {
        self.hotkey = hotkey(&self.hotkey)?;
        let mut seen = HashSet::new();
        self.blacklisted_processes = self
            .blacklisted_processes
            .iter()
            .map(|s| normalize_process_name(s))
            .filter(|key| !key.is_empty() && seen.insert(key.clone()))
            .collect();
        Ok(self)
    }
}
