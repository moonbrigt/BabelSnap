use crate::{
    MainWindow,
    commands::Command,
    controller::{AppResult, AppService, AppSnapshot},
    shortcuts::Shortcut,
    ui_bridge::{Bridge, english},
    view_model::ocr_binding_label,
};
use bs_core::ModuleId;
use slint::SharedString;
use std::rc::Rc;

pub enum CaptureChange {
    TriggerNow,
    HideOnCapture(bool),
}

impl AppService {
    pub fn update_capture(&self, change: CaptureChange) -> AppResult<()> {
        let CaptureChange::HideOnCapture(hide) = change else {
            return Ok(());
        };
        let mut settings = self.settings.capture()?;
        settings.hide_main_window_on_capture = hide;
        let mut general = self.settings.general()?;
        if general.hide_main_window_on_capture != hide {
            general.hide_main_window_on_capture = hide;
            self.settings.save_general(&general)?;
        }
        Ok(self.settings.save_capture(&settings)?)
    }
}

pub(crate) fn paint_settings(ui: &MainWindow, snapshot: &AppSnapshot) {
    ui.set_capture_hotkey(snapshot.capture.hotkey.as_str().into());
    ui.set_overlay_shortcuts(crate::shortcuts::Bindings::for_snapshot(snapshot).rows(english(ui)));
    ui.set_silent_ocr_hotkey(
        snapshot
            .general
            .silent_ocr_hotkey
            .as_deref()
            .unwrap_or_default()
            .into(),
    );
    ui.set_silent_ocr_binding(ocr_binding_label(
        snapshot,
        ModuleId::SilentOcr,
        english(ui),
    ));
}

impl Bridge {
    pub(crate) fn bind_capture(self: &Rc<Self>, ui: &MainWindow) {
        ui.on_capture_now(
            self.listen0(|b, ui| b.send(ui, Command::Capture(CaptureChange::TriggerNow))),
        );
        ui.on_shortcut_recording(self.listen(|b, ui, recording| {
            b.send(ui, Command::RecordShortcut(recording));
        }));
        ui.on_record_capture_key(self.listen(|b, ui, key: SharedString| {
            Shortcut::Capture.record(b, ui, key.as_str());
        }));
        let record = self.listen(|b, ui, (i, key): (i32, SharedString)| {
            if (i as usize) < bs_capture::overlay_ui::COMMANDS.len() {
                Shortcut::Overlay(i as usize).record(b, ui, key.as_str());
            }
        });
        ui.on_record_overlay(move |i, key| record((i, key)));
        ui.on_reset_overlay(self.listen0(|b, ui| b.send(ui, Command::ResetOverlayShortcuts)));
        ui.on_record_silent_ocr(self.listen(|b, ui, key: SharedString| {
            Shortcut::SilentOcr.record(b, ui, key.as_str());
        }));
        ui.on_capture_hide(
            self.listen(|b, ui, v| b.send(ui, Command::Capture(CaptureChange::HideOnCapture(v)))),
        );
        super::coordinator::bind(self, ui);
    }
}
