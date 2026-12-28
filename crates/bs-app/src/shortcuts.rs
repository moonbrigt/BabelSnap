use std::sync::Arc;
mod overlay;
use bs_capture::overlay_ui::COMMANDS;
pub(crate) use overlay::Bindings;

use bs_core::{
    CaptureSettings, GeneralSettings, LabsState, ModuleId, SelectionSettings, SelectionTriggerMode,
};
use bs_platform::{GlobalHotkeyHost, HotkeyCallback, PlatformError, parse_hotkey};
use bs_storage::JsonSettingsStore;
use tokio::sync::mpsc::UnboundedSender;

use crate::{
    MainWindow,
    capture::Mode,
    commands::Command,
    controller::AppResult,
    feedback::capture_shortcut_error,
    ui_bridge::{Bridge, english},
    view_model::tr,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shortcut {
    Capture,
    Overlay(usize),
    SilentOcr,
    Selection,
}

const CAPTURE_SHORTCUTS: [(Shortcut, Mode); 2] = [
    (Shortcut::Capture, Mode::Normal),
    (Shortcut::SilentOcr, Mode::SilentOcr),
];
const ALL: [Shortcut; 3] = [Shortcut::Capture, Shortcut::SilentOcr, Shortcut::Selection];

impl Shortcut {
    pub(crate) fn diagnose(self, error: &PlatformError) {
        use bs_platform::diagnostics::{ErrorCode, Stage, Trace};
        let stage = match self {
            Self::Capture => Stage::CaptureShortcut,
            Self::SilentOcr => Stage::SilentShortcut,
            Self::Selection => Stage::SelectionShortcut,
            Self::Overlay(_) => Stage::ShortcutProbe,
        };
        Trace::start().outcome(
            stage,
            if matches!(error, PlatformError::HotkeyConflict) {
                ErrorCode::Conflict
            } else {
                ErrorCode::Unavailable
            },
        );
    }

    fn optional(self) -> bool {
        matches!(self, Self::Overlay(_) | Self::SilentOcr)
    }

    fn title(self, en: bool) -> &'static str {
        match self {
            Self::Capture => tr(en, "截图", "Capture"),
            Self::Overlay(i) => COMMANDS[i].title(en),
            Self::SilentOcr => tr(en, "静默截图 OCR", "Silent Screenshot OCR"),
            Self::Selection => tr(en, "划词翻译", "Selection translation"),
        }
    }

    pub(crate) fn record(self, bridge: &Bridge, ui: &MainWindow, text: &str) {
        let key = if matches!(self, Self::Overlay(_)) && matches!(text, "\r" | "\n") {
            Ok("Enter".to_owned())
        } else {
            crate::hotkey_recorder::shortcut(text)
        };
        match key {
            Ok(key) if !key.is_empty() || self.optional() => {
                bridge.send(ui, Command::SetShortcut(self, key));
            }
            _ => bridge.send(ui, Command::InvalidShortcut(self)),
        }
    }

    fn paint_warning(self, ui: &MainWindow, text: &str) {
        let value = text.into();
        match self {
            Self::Capture => ui.set_capture_warning(value),
            Self::Overlay(i) => {
                ui.set_overlay_warning_index(i as i32);
                ui.set_overlay_warning(value);
            }
            Self::SilentOcr => ui.set_silent_ocr_warning(value),
            Self::Selection => ui.set_selection_warning(value),
        }
    }
}

pub(crate) enum Warning {
    Invalid,
    Duplicate(Shortcut),
    Registration(String, PlatformError),
}

impl Warning {
    fn message(&self, en: bool) -> String {
        match self {
            Self::Invalid => tr(en, "无效的快捷键", "Invalid shortcut").into(),
            Self::Duplicate(other) if en => format!("Shortcut conflicts with {}.", other.title(en)),
            Self::Duplicate(other) => format!("快捷键与「{}」冲突", other.title(en)),
            Self::Registration(key, error) => capture_shortcut_error(key, error, en),
        }
    }
}

pub(crate) fn paint_status(
    ui: &MainWindow,
    shortcut: Shortcut,
    registered: Option<bool>,
    warning: Option<&Warning>,
) {
    if let Some(registered) = registered {
        match shortcut {
            Shortcut::Capture => ui.set_capture_registered(registered),
            Shortcut::Overlay(_) => {}
            Shortcut::SilentOcr => ui.set_silent_ocr_registered(registered),
            Shortcut::Selection => ui.set_selection_registered(registered),
        }
    }
    shortcut.paint_warning(
        ui,
        &warning.map_or_else(String::new, |warning| warning.message(english(ui))),
    );
}

pub(crate) struct Config {
    pub labs: LabsState,
    pub capture: CaptureSettings,
    pub general: GeneralSettings,
    pub selection: SelectionSettings,
}

impl Config {
    pub fn load(store: &JsonSettingsStore) -> AppResult<Self> {
        Ok(Self {
            labs: store.labs()?,
            capture: store.capture()?,
            general: store.general()?,
            selection: store.selection()?,
        })
    }

    fn key(&self, shortcut: Shortcut) -> Option<&str> {
        match shortcut {
            Shortcut::Capture => Some(self.capture.hotkey.as_str()),
            Shortcut::Overlay(_) => None,
            Shortcut::SilentOcr => self.general.silent_ocr_hotkey.as_deref(),
            Shortcut::Selection => Some(self.selection.hotkey.as_str()),
        }
        .filter(|key| !key.is_empty())
    }

    pub fn selection_active(&self) -> bool {
        self.labs.is_enabled(ModuleId::SelectionTranslate)
            && self.selection.enabled
            && !self.selection.is_paused
            && self.selection.mode == SelectionTriggerMode::SelectThenHotkey
    }

    fn active_key(&self, shortcut: Shortcut) -> Option<&str> {
        let enabled = match shortcut {
            Shortcut::Capture => self.labs.is_enabled(ModuleId::Capture),
            Shortcut::Overlay(_) => false,
            Shortcut::SilentOcr => self.labs.is_enabled(ModuleId::SilentOcr),
            Shortcut::Selection => self.selection_active(),
        };
        enabled.then(|| self.key(shortcut)).flatten()
    }

    pub fn conflict(&self, shortcut: Shortcut, key: &str) -> Option<Shortcut> {
        let key = match shortcut {
            Shortcut::Overlay(_) => overlay::parse(key)?,
            _ => parse_hotkey(key).ok()?,
        };
        let global = ALL.into_iter().find(|other| {
            *other != shortcut
                && self
                    .active_key(*other)
                    .and_then(|key| parse_hotkey(key).ok())
                    .as_ref()
                    == Some(&key)
        });
        if global.is_some() || !self.labs.is_enabled(ModuleId::Capture) {
            return global;
        }
        let bindings = Bindings::resolve(&self.capture, |_| None);
        bindings.owner(&key, shortcut)
    }
}

pub(crate) trait Host: Default {
    const EARLY_INPUT: bool = false;
    fn register(&mut self, key: &str, callback: HotkeyCallback) -> Result<(), PlatformError>;
}

impl Host for GlobalHotkeyHost {
    const EARLY_INPUT: bool = true;
    fn register(&mut self, key: &str, callback: HotkeyCallback) -> Result<(), PlatformError> {
        self.register(1, key, callback)
    }
}

struct Registration<H> {
    host: Option<H>,
    key: Option<String>,
}

impl<H: Host> Registration<H> {
    fn sync(&mut self, key: Option<&str>, callback: HotkeyCallback) -> Result<(), PlatformError> {
        if self.key.as_deref() == key {
            return Ok(());
        }
        let host = key
            .map(|key| {
                let mut host = H::default();
                host.register(key, callback)?;
                Ok::<_, PlatformError>(host)
            })
            .transpose()?;
        self.host = host;
        self.key = key.map(str::to_owned);
        Ok(())
    }
}

pub(crate) enum InputFocus {
    Recorder(bool),
    #[cfg(windows)]
    Annotation(bool),
}

pub(crate) struct Registrations<H = GlobalHotkeyHost> {
    slots: [Registration<H>; CAPTURE_SHORTCUTS.len()],
    listen: bool,
    registered_before_recording: [bool; CAPTURE_SHORTCUTS.len()],
    recording: bool,
    typing: bool,
    pub selection_suspended: bool,
}

impl<H: Host> Registrations<H> {
    pub fn new(listen: bool) -> Self {
        Self {
            slots: std::array::from_fn(|_| Registration {
                host: None,
                key: None,
            }),
            listen,
            registered_before_recording: [false; CAPTURE_SHORTCUTS.len()],
            recording: false,
            typing: false,
            selection_suspended: false,
        }
    }

    pub fn suspended(&self) -> bool {
        self.recording || self.typing
    }

    /// A focus transition from the recorder to an annotation (or back)
    /// must not briefly restore keys still owned by the other input.
    pub fn set_focus(&mut self, focus: InputFocus) -> bool {
        let was_suspended = self.suspended();
        match focus {
            InputFocus::Recorder(active) => self.recording = active,
            #[cfg(windows)]
            InputFocus::Annotation(active) => self.typing = active,
        }
        if !was_suspended && self.suspended() {
            self.registered_before_recording = std::array::from_fn(|i| self.slots[i].key.is_some());
        }
        was_suspended != self.suspended()
    }

    pub fn restore_registered(&mut self, config: &Config, sender: &UnboundedSender<Command>) {
        let registered = std::mem::take(&mut self.registered_before_recording);
        for (((shortcut, mode), slot), was_registered) in CAPTURE_SHORTCUTS
            .into_iter()
            .zip(&mut self.slots)
            .zip(registered)
        {
            if was_registered {
                let _ = slot
                    .sync(
                        config.active_key(shortcut),
                        launch_callback::<H>(sender, mode),
                    )
                    .inspect_err(|e| shortcut.diagnose(e));
            }
        }
    }

    pub fn sync(
        &mut self,
        config: &Config,
        sender: &UnboundedSender<Command>,
        mut publish: impl FnMut(Shortcut, bool, Option<Warning>),
    ) {
        let listening = self.listen && !self.suspended();
        for ((shortcut, mode), slot) in CAPTURE_SHORTCUTS.into_iter().zip(&mut self.slots) {
            let key = if listening {
                config.active_key(shortcut)
            } else {
                None
            };
            let warning = slot
                .sync(key, launch_callback::<H>(sender, mode))
                .err()
                .map(|error| {
                    shortcut.diagnose(&error);
                    let key = key.unwrap_or_default();
                    config.conflict(shortcut, key).map_or_else(
                        || Warning::Registration(key.into(), error),
                        Warning::Duplicate,
                    )
                });
            publish(shortcut, slot.key.is_some(), warning);
        }
    }

    pub fn probe(&self, config: &Config, shortcut: Shortcut, key: &str) -> Result<(), Warning> {
        if let Shortcut::Overlay(i) = shortcut {
            if i >= COMMANDS.len() || (!key.is_empty() && overlay::parse(key).is_none()) {
                return Err(Warning::Invalid);
            }
            return match config.conflict(shortcut, key) {
                Some(other) => Err(Warning::Duplicate(other)),
                None => Ok(()),
            };
        }
        let candidate = if key.is_empty() && shortcut.optional() {
            return Ok(());
        } else {
            parse_hotkey(key).map_err(|_| Warning::Invalid)?
        };
        if let Some(other) = config.conflict(shortcut, key) {
            return Err(Warning::Duplicate(other));
        }
        if !self.listen
            || config
                .active_key(shortcut)
                .and_then(|old| parse_hotkey(old).ok())
                .as_ref()
                == Some(&candidate)
                && !self.suspended()
        {
            return Ok(());
        }
        H::default()
            .register(key, Arc::new(|_| {}))
            .inspect_err(|e| shortcut.diagnose(e))
            .map_err(|error| Warning::Registration(key.into(), error))
    }
}

fn launch_callback<H: Host>(sender: &UnboundedSender<Command>, mode: Mode) -> HotkeyCallback {
    let sender = sender.clone();
    Arc::new(move |_| {
        if let Some(launch) = crate::capture::Launch::start(H::EARLY_INPUT.then_some(mode)) {
            let _ = sender.send(Command::LaunchCapture(mode, launch));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::HashMap};

    thread_local! {
        static REGISTERED: RefCell<HashMap<String, HotkeyCallback>> = RefCell::default();
    }

    #[derive(Default)]
    struct MockHost(Option<String>);

    impl Host for MockHost {
        fn register(&mut self, key: &str, callback: HotkeyCallback) -> Result<(), PlatformError> {
            REGISTERED.with_borrow_mut(|registered| {
                let std::collections::hash_map::Entry::Vacant(entry) = registered.entry(key.into())
                else {
                    return Err(PlatformError::HotkeyConflict);
                };
                entry.insert(callback);
                self.0 = Some(key.into());
                Ok(())
            })
        }
    }

    impl Drop for MockHost {
        fn drop(&mut self) {
            if let Some(key) = &self.0 {
                REGISTERED.with_borrow_mut(|registered| registered.remove(key));
            }
        }
    }

    fn config() -> Config {
        Config {
            labs: LabsState::default().with_toggle(ModuleId::SilentOcr, true),
            capture: CaptureSettings {
                quick_pin_hotkey: Some("Ctrl+Alt+P".into()),
                ..Default::default()
            },
            general: GeneralSettings::default(),
            selection: SelectionSettings {
                mode: SelectionTriggerMode::SelectThenHotkey,
                hotkey: "Ctrl+Alt+U".into(),
                ..Default::default()
            },
        }
    }

    #[test]
    fn enabled_hotkeys_conflict_in_both_directions_and_ignore_disabled_bindings() {
        let mut config = config();
        assert!(config.selection_active());
        for current in ALL {
            for other in ALL {
                let key = config
                    .key(other)
                    .unwrap()
                    .to_ascii_lowercase()
                    .replace("ctrl+alt", "alt+control");
                assert_eq!(
                    config.conflict(current, &key),
                    (other != current).then_some(other)
                );
            }
        }
        config.labs = config.labs.with_toggle(ModuleId::Capture, false);
        assert_eq!(config.conflict(Shortcut::SilentOcr, "Ctrl+Alt+A"), None);
        assert_eq!(config.conflict(Shortcut::SilentOcr, "Ctrl+Alt+P"), None);
        config.selection.is_paused = true;
        assert_eq!(config.conflict(Shortcut::SilentOcr, "Ctrl+Alt+U"), None);
    }

    #[test]
    fn internal_recording_never_probes_global_ownership_and_checks_conflicts_by_scope() {
        let mut config = config();
        let registrations = Registrations::<MockHost>::new(true);
        let local =
            |name| Shortcut::Overlay(COMMANDS.iter().position(|cmd| cmd.id == name).unwrap());
        let ocr = local("ocr");
        for (key, conflicting) in [
            ("alt+control+a", Shortcut::Capture),
            ("control+alt+o", Shortcut::SilentOcr),
            ("ctrl+alt+u", Shortcut::Selection),
            ("Ctrl+S", local("save")),
            ("Enter", local("copy")),
            ("Ctrl+Shift+Z", local("redo")),
        ] {
            assert!(matches!(registrations.probe(&config,ocr,key),
                Err(Warning::Duplicate(owner)) if owner == conflicting));
        }
        // A key owned outside BabelSnap must not be temporarily registered by a
        // local assignment (the mock would reject a second global owner).
        let mut os = MockHost::default();
        os.register("F6", Arc::new(|_| {})).unwrap();
        assert!(registrations.probe(&config, ocr, "F6").is_ok());
        assert!(matches!(
            registrations.probe(&config, Shortcut::Capture, "F6"),
            Err(Warning::Registration(..))
        ));
        config.labs = config.labs.with_toggle(ModuleId::SilentOcr, false);
        assert!(registrations.probe(&config, ocr, "Ctrl+Alt+O").is_ok());
        config
            .capture
            .overlay_shortcuts
            .insert("save".into(), String::new());
        assert!(registrations.probe(&config, ocr, "Ctrl+S").is_ok());
        assert!(registrations.probe(&config, ocr, "").is_ok());
    }

    #[test]
    #[cfg(windows)]
    fn annotation_focus_yields_typing_and_copy_keys_without_resuming_an_active_recorder() {
        let mut config = config();
        config.capture.hotkey = "A".into();
        config
            .capture
            .overlay_shortcuts
            .insert("copy".into(), String::new());
        config.general.silent_ocr_hotkey = Some("Ctrl+C".into());
        let (sender, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut registrations = Registrations::<MockHost>::new(true);
        registrations.sync(&config, &sender, |_, active, _| assert!(active));
        assert!(registrations.set_focus(InputFocus::Annotation(true)));
        registrations.sync(&config, &sender, |_, active, _| assert!(!active));
        REGISTERED.with_borrow(|r| assert!(r.is_empty()));
        assert!(!registrations.set_focus(InputFocus::Recorder(true)));
        assert!(!registrations.set_focus(InputFocus::Annotation(false)));
        registrations.sync(&config, &sender, |_, active, _| assert!(!active));
        assert!(registrations.set_focus(InputFocus::Recorder(false)));
        registrations.restore_registered(&config, &sender);
        registrations.sync(&config, &sender, |_, active, _| assert!(active));
        REGISTERED.with_borrow(|r| assert!(r.contains_key("A") && r.contains_key("Ctrl+C")));
    }

    #[cfg(windows)]
    #[test]
    fn native_global_hotkey_is_released_during_text_focus_and_reclaimed_afterwards() {
        let mut config = config();
        let key = "Ctrl+Alt+Shift+F21";
        config.capture.hotkey = key.into();
        config.general.silent_ocr_hotkey = None;
        let (sender, _rx) = tokio::sync::mpsc::unbounded_channel();
        let claimed = || {
            GlobalHotkeyHost::default()
                .register(19, key, Arc::new(|_| {}))
                .is_err()
        };
        let mut registrations = Registrations::<GlobalHotkeyHost>::new(true);
        registrations.sync(&config, &sender, |_, _, warning| assert!(warning.is_none()));
        assert!(claimed());
        assert!(registrations.set_focus(InputFocus::Annotation(true)));
        registrations.sync(&config, &sender, |_, active, _| assert!(!active));
        assert!(!claimed());
        assert!(registrations.set_focus(InputFocus::Annotation(false)));
        registrations.restore_registered(&config, &sender);
        registrations.sync(&config, &sender, |_, _, warning| assert!(warning.is_none()));
        assert!(claimed());
        drop(registrations);
        assert!(!claimed());
    }

    #[test]
    fn cancelling_recording_preserves_silent_ocr_hotkey_ownership() {
        let mut config = config();
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut registrations = Registrations::<MockHost>::new(true);

        config.labs = config.labs.with_toggle(ModuleId::Capture, false);
        config.general.silent_ocr_hotkey = Some(config.capture.hotkey.clone());
        registrations.sync(&config, &sender, |_, _, warning| assert!(warning.is_none()));
        config.labs = config.labs.with_toggle(ModuleId::Capture, true);
        let check_owners = |shortcut, active: bool, warning: Option<Warning>| match shortcut {
            Shortcut::Capture => {
                assert!(!active);
                assert!(matches!(
                    warning,
                    Some(Warning::Duplicate(Shortcut::SilentOcr))
                ));
            }
            _ => {
                assert!(active);
                assert!(warning.is_none());
            }
        };
        registrations.sync(&config, &sender, check_owners);
        assert!(registrations.set_focus(InputFocus::Recorder(true)));
        registrations.sync(&config, &sender, |_, active, _| assert!(!active));

        // Esc ends recording without changing the stored shortcuts.
        assert!(registrations.set_focus(InputFocus::Recorder(false)));
        registrations.restore_registered(&config, &sender);
        registrations.sync(&config, &sender, check_owners);

        REGISTERED.with_borrow(|r| r[&config.capture.hotkey](1));
        assert!(matches!(
            receiver.try_recv(),
            Ok(Command::LaunchCapture(Mode::SilentOcr, _))
        ));
    }

    #[test]
    fn capture_and_silent_ocr_register_independently_and_clear_optional_keys() {
        let mut config = config();
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut registrations = Registrations::<MockHost>::new(true);
        let mut sync = |config: &Config| {
            registrations.sync(config, &sender, |_, _, warning| assert!(warning.is_none()));
        };
        let keys = || {
            REGISTERED.with_borrow(|r| {
                let mut keys = r.keys().cloned().collect::<Vec<_>>();
                keys.sort();
                keys
            })
        };
        config.labs = config.labs.with_toggle(ModuleId::Capture, false);
        sync(&config);
        assert_eq!(keys(), ["Ctrl+Alt+O"]);
        REGISTERED.with_borrow(|r| r["Ctrl+Alt+O"](1));
        assert!(matches!(
            receiver.try_recv(),
            Ok(Command::LaunchCapture(Mode::SilentOcr, _))
        ));
        config.labs = config.labs.with_toggle(ModuleId::Capture, true);
        sync(&config);
        assert_eq!(keys(), ["Ctrl+Alt+A", "Ctrl+Alt+O"]);
        assert_eq!(
            config.conflict(Shortcut::Capture, "Ctrl+Alt+P"),
            Some(Shortcut::Overlay(
                bs_capture::overlay_ui::command_index(bs_capture::overlay_ui::Button::Action(
                    bs_capture::overlay_ui::Action::Pin
                ))
                .unwrap()
            ))
        );
        config.labs = config.labs.with_toggle(ModuleId::SilentOcr, false);
        sync(&config);
        assert_eq!(keys(), ["Ctrl+Alt+A"]);
        config.labs = config
            .labs
            .with_toggle(ModuleId::SilentOcr, true)
            .with_toggle(ModuleId::Capture, false);
        sync(&config);
        assert_eq!(keys(), ["Ctrl+Alt+O"]);
        config.labs = config.labs.with_toggle(ModuleId::Capture, true);
        config.general.silent_ocr_hotkey = None;
        config.capture.quick_pin_hotkey = None;
        sync(&config);
        assert_eq!(keys(), ["Ctrl+Alt+A"]);
    }
}
