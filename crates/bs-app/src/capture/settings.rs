use crate::{
    MainWindow, ToastSource,
    commands::Command,
    controller::{AppResult, AppService, AppSnapshot},
    feedback::capture_shortcut_error,
    ui_bridge::{Bridge, UiState, english, shortcut_warning},
    view_model::tr,
};
use bs_core::ModuleId;
use bs_platform::{GlobalHotkeyHost, HotkeyCallback, PlatformError};
use slint::ComponentHandle;
use std::{rc::Rc, sync::Arc};

pub enum CaptureChange {
    TriggerNow,
    Hotkey(String),
    HideOnCapture(bool),
}

impl AppService {
    pub fn update_capture(&self, change: CaptureChange) -> AppResult<()> {
        let mut settings = self.settings.capture()?;
        match change {
            CaptureChange::TriggerNow => return Ok(()),
            CaptureChange::Hotkey(key) => settings.hotkey = key,
            CaptureChange::HideOnCapture(hide) => {
                settings.hide_main_window_on_capture = hide;
                let mut general = self.settings.general()?;
                if general.hide_main_window_on_capture != hide {
                    general.hide_main_window_on_capture = hide;
                    self.settings.save_general(&general)?;
                }
            }
        }
        Ok(self.settings.save_capture(&settings)?)
    }
}
pub(crate) trait HotkeyHost {
    fn attach(&mut self, key: &str, callback: HotkeyCallback) -> Result<(), PlatformError>;
    fn clear(&mut self);
}
impl HotkeyHost for GlobalHotkeyHost {
    fn attach(&mut self, key: &str, callback: HotkeyCallback) -> Result<(), PlatformError> {
        self.register(1, key, callback)
    }
    fn clear(&mut self) {
        self.unregister_all()
    }
}
#[derive(Default)]
pub(crate) struct CaptureRegistration<H = GlobalHotkeyHost> {
    host: H,
    requested: Option<String>,
    error: Option<PlatformError>,
}
impl<H: HotkeyHost> CaptureRegistration<H> {
    fn sync(&mut self, key: Option<&str>, callback: HotkeyCallback) {
        if self.requested.as_deref() == key {
            return;
        }
        self.host.clear();
        self.requested = key.map(str::to_owned);
        self.error = key.and_then(|key| self.host.attach(key, callback).err());
    }
}
pub(crate) fn paint_settings(ui: &MainWindow, state: &mut UiState, snapshot: &AppSnapshot) {
    let capture = &snapshot.capture;
    let enabled = snapshot.labs.is_enabled(ModuleId::Capture);
    sync_hotkey(ui, &mut state.capture_hotkey, enabled, &capture.hotkey);
    ui.set_capture_hotkey(capture.hotkey.as_str().into());
    paint_hotkey_status(ui, capture);
}
fn sync_hotkey(ui: &MainWindow, registration: &mut CaptureRegistration, enabled: bool, key: &str) {
    let previous = registration.requested.clone();
    let weak = ui.as_weak();
    registration.sync(
        (enabled && !ui.get_recording_hotkey() && !key.is_empty()).then_some(key),
        Arc::new(move |_| {
            let _ = weak.upgrade_in_event_loop(|ui| {
                if !ui.get_recording_hotkey() {
                    ui.invoke_capture_now();
                }
            });
        }),
    );
    let warning = registration
        .error
        .as_ref()
        .map(|error| capture_shortcut_error(key, error, english(ui)));
    ui.set_capture_registered(registration.requested.is_some() && warning.is_none());
    ui.set_capture_warning(warning.as_deref().unwrap_or_default().into());
    match warning.as_deref() {
        Some(error) if previous != registration.requested => {
            shortcut_warning(ui, ToastSource::CaptureShortcut, Some(error));
        }
        None if !ui.get_recording_hotkey() => {
            shortcut_warning(ui, ToastSource::CaptureShortcut, None);
        }
        _ => {}
    }
}
fn paint_hotkey_status(ui: &MainWindow, capture: &bs_core::CaptureSettings) {
    let warning = ui.get_capture_warning();
    ui.set_capture_status(if !warning.is_empty() {
        warning
    } else if capture.hotkey.is_empty() {
        tr(english(ui), "未设置快捷键", "Shortcut cleared").into()
    } else {
        tr(english(ui), "快捷键已注册", "Shortcut registered").into()
    });
}
impl Bridge {
    pub(crate) fn bind_capture(self: &Rc<Self>, ui: &MainWindow) {
        ui.on_capture_now(
            self.listen0(|b, ui| b.send(ui, Command::Capture(CaptureChange::TriggerNow))),
        );
        ui.on_recording_changed(self.listen0(|b, ui| {
            let mut state = b.state.lock().expect("UI state poisoned");
            if let Some(s) = state.snapshot.as_ref() {
                let enabled = s.labs.is_enabled(ModuleId::Capture);
                let capture = s.capture.clone();
                sync_hotkey(ui, &mut state.capture_hotkey, enabled, &capture.hotkey);
                paint_hotkey_status(ui, &capture);
            }
        }));
        ui.on_record_capture_key(self.listen(|b, ui, key: slint::SharedString| {
            let result = crate::hotkey_recorder::shortcut(key.as_str());
            match result {
                Ok(k) => b.send(ui, Command::Capture(CaptureChange::Hotkey(k))),
                Err(e) => crate::ui_bridge::toast(ui, e.to_string(), true),
            }
        }));
        ui.on_capture_hide(
            self.listen(|b, ui, v| b.send(ui, Command::Capture(CaptureChange::HideOnCapture(v)))),
        );
        super::coordinator::bind(self, ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct MockHost {
        ops: Vec<String>,
    }
    impl HotkeyHost for MockHost {
        fn attach(&mut self, key: &str, _: HotkeyCallback) -> Result<(), PlatformError> {
            self.ops.push(key.into());
            Ok(())
        }
        fn clear(&mut self) {
            self.ops.push("off".into());
        }
    }
    #[test]
    fn conflict_names_the_requested_shortcut_and_clears_on_success() {
        #[derive(Default)]
        struct Host;
        impl HotkeyHost for Host {
            fn attach(&mut self, key: &str, _: HotkeyCallback) -> Result<(), PlatformError> {
                if key == "Alt+A" {
                    Err(PlatformError::HotkeyConflict)
                } else {
                    Ok(())
                }
            }
            fn clear(&mut self) {}
        }
        let mut registration = CaptureRegistration::<Host>::default();
        registration.sync(Some("Alt+A"), Arc::new(|_| {}));
        let error = registration.error.as_ref().unwrap();
        assert!(matches!(error, PlatformError::HotkeyConflict));
        for english in [false, true] {
            let message = capture_shortcut_error("Alt+A", error, english);
            assert!(message.contains("Alt+A"));
            assert!(message.contains(if english {
                "reserved"
            } else {
                "占用或被系统保留"
            }));
            assert!(!message.contains("微信"));
            assert!(!message.to_lowercase().contains("wechat"));
        }
        registration.sync(Some("Ctrl+Q"), Arc::new(|_| {}));
        assert!(registration.error.is_none());
    }
    #[test]
    fn shortcut_lifecycle() {
        let mut r = CaptureRegistration::<MockHost>::default();
        for key in [
            Some("Alt+A"),
            Some("Alt+A"),
            Some("Ctrl+Q"),
            None,
            None,
            Some("Ctrl+Q"),
        ] {
            r.sync(key, Arc::new(|_| {}));
        }
        assert_eq!(
            r.host.ops,
            ["off", "Alt+A", "off", "Ctrl+Q", "off", "off", "Ctrl+Q"]
        );
    }
}
