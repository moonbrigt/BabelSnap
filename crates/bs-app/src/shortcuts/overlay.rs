use super::{ALL, Config, Shortcut};
use crate::{
    OverlayShortcut,
    controller::AppSnapshot,
    view_model::{list, tr},
};
use bs_capture::overlay_ui::{Action, Button, COMMANDS, OverlayOp};
use bs_core::CaptureSettings;
use bs_platform::{HotkeySpec, format_hotkey, parse_hotkey};
use std::sync::Arc;

// Escape and Enter are editor-local defaults. Never extend the global parser
// with bare cancellation or confirmation keys.
pub(super) fn parse(key: &str) -> Option<HotkeySpec> {
    let (name, virtual_key) = match key {
        "Esc" => ("Esc", 0x1b),
        "Enter" => ("Enter", 0x0d),
        _ => {
            let spec = parse_hotkey(key).ok()?;
            // The native window reserves Alt+F4 for closing. Keep plain F4.
            return (!(spec.modifiers.alt && spec.key_name == "F4")).then_some(spec);
        }
    };
    Some(HotkeySpec {
        modifiers: Default::default(),
        key_name: name.into(),
        virtual_key,
    })
}

struct Row {
    primary: String,
    conflict: Option<Shortcut>,
    legacy: bool,
    invalid: bool,
}

pub(crate) struct Bindings {
    rows: Vec<Row>,
    keys: Vec<(HotkeySpec, usize)>,
    pub labels: Arc<[String]>,
}

impl Bindings {
    #[cfg(all(test, windows))]
    pub(crate) fn fixture(settings: &CaptureSettings) -> Self {
        Self::resolve(settings, |_| None)
    }
    pub(crate) fn for_snapshot(s: &AppSnapshot) -> Self {
        let config = Config {
            labs: s.labs.clone(),
            capture: s.capture.clone(),
            general: s.general.clone(),
            selection: s.selection.clone(),
        };
        let globals = ALL
            .into_iter()
            .filter_map(|shortcut| {
                Some((parse_hotkey(config.active_key(shortcut)?).ok()?, shortcut))
            })
            .collect::<Vec<_>>();
        Self::resolve(&s.capture, |key| {
            globals
                .iter()
                .find(|(spec, _)| spec == key)
                .map(|(_, owner)| *owner)
        })
    }

    /// Resolve old global quick pin as a *local* key. Explicit clears take
    /// precedence over migration and aliases, even after a restart.
    pub(super) fn resolve(
        settings: &CaptureSettings,
        global: impl Fn(&HotkeySpec) -> Option<Shortcut>,
    ) -> Self {
        let mut keys: Vec<(HotkeySpec, usize)> = Vec::new();
        let mut labels = vec![String::new(); COMMANDS.len()];
        let mut rows = Vec::with_capacity(COMMANDS.len());
        for (i, cmd) in COMMANDS.iter().enumerate() {
            let custom = settings.overlay_shortcuts.get(cmd.id);
            let legacy = (cmd.op == OverlayOp::Button(Button::Action(Action::Pin))
                && custom.is_none())
            .then_some(settings.quick_pin_hotkey.as_deref())
            .flatten();
            let primary = custom.map(String::as_str).or(legacy).unwrap_or(cmd.default);
            let mut row = Row {
                primary: primary.into(),
                conflict: None,
                legacy: legacy.is_some(),
                invalid: false,
            };
            let alias = if custom.is_some() {
                ""
            } else if legacy.is_some() {
                cmd.default
            } else {
                cmd.alias
            };
            for key in [primary, alias] {
                if key.is_empty() {
                    continue;
                }
                let Some(spec) = parse(key) else {
                    row.invalid = true;
                    continue;
                };
                // A legacy global must not shadow another tool's built-in key.
                let reserved = || {
                    COMMANDS.iter().enumerate().find_map(|(j, other)| {
                        (i != j
                            && !settings.overlay_shortcuts.contains_key(other.id)
                            && [other.default, other.alias]
                                .iter()
                                .any(|v| !v.is_empty() && parse(v).as_ref() == Some(&spec)))
                        .then_some(Shortcut::Overlay(j))
                    })
                };
                if let Some(owner) = global(&spec)
                    .or_else(|| {
                        keys.iter()
                            .find(|(other, _)| other == &spec)
                            .map(|(_, j)| Shortcut::Overlay(*j))
                    })
                    .or_else(|| {
                        (legacy.is_some() || custom.is_some())
                            .then(reserved)
                            .flatten()
                    })
                {
                    if owner != Shortcut::Overlay(i) {
                        row.conflict = Some(owner);
                    }
                    continue;
                }
                if !labels[i].is_empty() {
                    labels[i].push_str(" / ");
                }
                labels[i].push_str(&format_hotkey(&spec));
                keys.push((spec, i));
            }
            rows.push(row);
        }
        Self {
            rows,
            labels: labels.into(),
            keys,
        }
    }

    pub(super) fn owner(&self, key: &HotkeySpec, except: Shortcut) -> Option<Shortcut> {
        self.keys.iter().find_map(|(spec, i)| {
            let owner = Shortcut::Overlay(*i);
            (spec == key && owner != except).then_some(owner)
        })
    }

    #[cfg(windows)]
    pub(crate) fn lookup(
        &self,
        key: u16,
        modifiers: bs_platform::HotkeyModifiers,
    ) -> Option<OverlayOp> {
        self.keys.iter().find_map(|(spec, i)| {
            (spec.virtual_key == u32::from(key) && spec.modifiers == modifiers)
                .then_some(COMMANDS[*i].op)
        })
    }

    pub(crate) fn rows(&self, en: bool) -> slint::ModelRc<OverlayShortcut> {
        list(COMMANDS.iter().enumerate().map(|(i, cmd)| {
            let row = &self.rows[i];
            let note = if row.invalid {
                tr(
                    en,
                    "无效按键，请重新录入",
                    "Invalid key. Record another shortcut.",
                )
                .to_string()
            } else if let Some(owner) = row.conflict {
                if en {
                    format!("Conflicts with {}. Choose another key.", owner.title(en))
                } else {
                    format!("与「{}」冲突，请重新录入", owner.title(en))
                }
            } else if row.legacy {
                tr(
                    en,
                    "已迁移旧绑定，仅在截图内生效",
                    "Previous binding moved to capture only.",
                )
                .into()
            } else {
                String::new()
            };
            OverlayShortcut {
                group: cmd.group as i32,
                title: cmd.title(en).into(),
                key: if row.conflict.is_some() || row.invalid {
                    row.primary.as_str()
                } else {
                    &self.labels[i]
                }
                .into(),
                note: note.into(),
                style_option: cmd.style_option(),
            }
        }))
    }
}

impl Default for Bindings {
    fn default() -> Self {
        Self::resolve(&CaptureSettings::default(), |_| None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_capture::overlay_ui::command_index;

    #[test]
    fn native_close_cannot_be_bound_or_advertised_as_a_tool() {
        for key in ["Alt+F4", " f04 + ALT ", "Alt+Shift+F4"] {
            assert!(parse(key).is_none());
        }
        assert_eq!(parse("F4").unwrap().virtual_key, 0x73);
        let mut settings = CaptureSettings::default();
        settings
            .overlay_shortcuts
            .insert("ocr".into(), "Alt+F4".into());
        let bindings = Bindings::resolve(&settings, |_| None);
        let ocr = command_index(Button::Action(Action::Ocr)).unwrap();
        assert!(bindings.rows[ocr].invalid);
        assert!(bindings.labels[ocr].is_empty());
    }

    #[test]
    fn legacy_pin_is_only_local_and_never_steals_or_resurrects_a_cleared_key() {
        let mut settings = CaptureSettings {
            quick_pin_hotkey: Some("control+alt+p".into()),
            ..Default::default()
        };
        let pin = command_index(Button::Action(Action::Pin)).unwrap();
        let keys = Bindings::resolve(&settings, |_| None);
        assert_eq!(keys.labels[pin], "Ctrl+Alt+P / Ctrl+T");
        let conflict = Bindings::resolve(&settings, |spec| {
            (spec.key_name == "P").then_some(Shortcut::SilentOcr)
        });
        assert_eq!(conflict.labels[pin], "Ctrl+T");
        assert_eq!(conflict.rows[pin].conflict, Some(Shortcut::SilentOcr));
        settings.quick_pin_hotkey = Some("Ctrl+S".into());
        let keys = Bindings::resolve(&settings, |_| None);
        assert_eq!(keys.labels[pin], "Ctrl+T");
        assert_eq!(
            keys.labels[command_index(Button::Action(Action::Save)).unwrap()],
            "Ctrl+S"
        );
        settings
            .overlay_shortcuts
            .insert("pin".into(), String::new());
        let cleared = Bindings::resolve(&settings, |_| None);
        assert!(cleared.labels[pin].is_empty());
        assert_eq!(
            cleared.owner(&parse("Ctrl+T").unwrap(), Shortcut::Selection),
            None
        );
    }
}
