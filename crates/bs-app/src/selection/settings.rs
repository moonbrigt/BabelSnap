use super::Operation;
use crate::{
    MainWindow,
    commands::Command,
    controller::{AppResult, AppService},
    ui_bridge::Bridge,
    view_model::list,
};
use bs_core::{HoldModifier, SelectionSettings, SelectionTriggerMode, normalize_process_name};
use slint::SharedString;
use std::rc::Rc;
const MODES: [SelectionTriggerMode; 5] = [
    SelectionTriggerMode::HoldModifierDrag,
    SelectionTriggerMode::SelectThenHotkey,
    SelectionTriggerMode::SelectionHoverIcon,
    SelectionTriggerMode::DoubleCtrlC,
    SelectionTriggerMode::AutoOnSelect,
];
const MODIFIERS: [HoldModifier; 3] = [HoldModifier::Ctrl, HoldModifier::Alt, HoldModifier::Shift];
pub(crate) enum Change {
    Pause(bool),
    Mode(SelectionTriggerMode),
    Modifier(HoldModifier),
    Hotkey(String),
    Add(String),
    Remove(String),
}
impl Change {
    pub fn save(self, service: &AppService) -> AppResult<()> {
        let mut s = service.settings.selection()?;
        match self {
            Self::Pause(v) => {
                // Older settings have a separate enabled flag. Only explicit resume
                // may re-enable listening. Editing a shortcut or blacklist must not.
                if !v {
                    s.enabled = true;
                }
                s.is_paused = v;
            }
            Self::Mode(v) => s.mode = v,
            Self::Modifier(v) => s.hold_modifier = v,
            Self::Hotkey(v) => s.hotkey = v,
            Self::Add(v) => s.blacklisted_processes.push(v),
            Self::Remove(v) => s
                .blacklisted_processes
                .retain(|b| normalize_process_name(b) != normalize_process_name(&v)),
        }
        Ok(service.settings.save_selection(&s)?)
    }
}
pub(crate) fn paint_settings(ui: &MainWindow, s: &SelectionSettings) {
    ui.set_selection_mode(MODES.iter().position(|v| *v == s.mode).unwrap_or_default() as i32);
    ui.set_selection_modifier(
        MODIFIERS
            .iter()
            .position(|v| *v == s.hold_modifier)
            .unwrap_or_default() as i32,
    );
    ui.set_selection_paused(!listening(s));
    ui.set_selection_hotkey(s.hotkey.as_str().into());
    ui.set_selection_blacklist(list(
        s.blacklisted_processes
            .iter()
            .map(|v| SharedString::from(v.as_str())),
    ));
}
pub(super) fn listening(settings: &SelectionSettings) -> bool {
    settings.enabled && !settings.is_paused
}
impl Bridge {
    fn selection_change(&self, ui: &MainWindow, c: Change) {
        self.send(ui, Command::Selection(Operation::Change(c)));
    }
    pub(crate) fn bind_selection(self: &Rc<Self>, ui: &MainWindow) {
        ui.on_selection_pause(self.listen(|b, u, v| b.selection_change(u, Change::Pause(v))));
        ui.on_selection_choose(self.listen(|b, u, i: i32| {
            if let Some(v) = MODES.get(i as usize) {
                b.selection_change(u, Change::Mode(*v))
            }
        }));
        ui.on_selection_hold(self.listen(|b, u, i: i32| {
            if let Some(v) = MODIFIERS.get(i as usize) {
                b.selection_change(u, Change::Modifier(*v))
            }
        }));
        ui.on_selection_add(
            self.listen(|b, u, v: SharedString| b.selection_change(u, Change::Add(v.to_string()))),
        );
        ui.on_selection_remove(
            self.listen(|b, u, v: SharedString| {
                b.selection_change(u, Change::Remove(v.to_string()))
            }),
        );
        ui.on_selection_record(self.listen(|b, u, v: SharedString| {
            crate::shortcuts::Shortcut::Selection.record(b, u, v.as_str());
        }));
        ui.on_selection_refresh(
            self.listen0(|b, u| b.send(u, Command::Selection(Operation::RefreshApps))),
        );
        ui.on_selection_pick(self.listen(|b, u, i: i32| {
            let name = super::Floating::with(|f| f.apps.get(i as usize).cloned()).flatten();
            if let Some(name) = name {
                b.selection_change(u, Change::Add(name));
            }
        }));
    }
}
