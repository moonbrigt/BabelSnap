use crate::{
    HoldModifier, IntPoint, SelectionSettings, SelectionTriggerMode, normalize_process_name,
};

const MODIFIER_RELEASE_GRACE_MS: u64 = 250;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ForegroundAppInfo {
    pub pid: u32,
    pub process_name: String,
    pub display_name: String,
    pub window_title: String,
}
impl ForegroundAppInfo {
    pub fn allowed(&self, settings: &SelectionSettings) -> bool {
        let name = normalize_process_name(&self.process_name);
        settings.enabled
            && (self.pid != 0 || settings.blacklisted_processes.is_empty())
            && !settings.is_paused
            && !matches!(name.as_str(), "" | "bs-app" | "babelsnap")
            && !settings.is_app_blacklisted(
                &name,
                Some(&self.display_name),
                Some(&self.window_title),
            )
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionInput {
    Down,
    OtherButtonDown,
    /// A selection owner reported a completed selection (XFixes).
    Selected {
        held: bool,
    },
    Up {
        held: bool,
    },
    Released(HoldModifier),
    Copy,
    Hotkey,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Translate,
    Hover,
    DirectCopy,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectionAction {
    pub kind: ActionKind,
    pub position: IntPoint,
}
#[derive(Clone)]
struct Gesture {
    point: IntPoint,
    time: u64,
}
impl Gesture {
    fn recent(&self, now: u64, window: u64) -> bool {
        now.checked_sub(self.time).is_some_and(|dt| dt <= window)
    }
}
fn distance(a: IntPoint, b: IntPoint) -> u64 {
    u64::from(a.x.abs_diff(b.x))
        .pow(2)
        .saturating_add(u64::from(a.y.abs_diff(b.y)).pow(2))
}
#[derive(Default)]
pub struct SelectionTriggerStateMachine {
    pid: u32,
    process: String,
    down: Option<IntPoint>,
    click: Option<Gesture>,
    copy: Option<Gesture>,
    released: Option<Gesture>,
    pending: Option<Gesture>,
}
impl SelectionTriggerStateMachine {
    pub fn handle(
        &mut self,
        settings: &SelectionSettings,
        app: &ForegroundAppInfo,
        input: SelectionInput,
        point: IntPoint,
        now: u64,
    ) -> Option<SelectionAction> {
        use SelectionTriggerMode::*;
        if !app.allowed(settings) {
            *self = Self::default();
            return None;
        }
        if self.pid != app.pid || !self.process.eq_ignore_ascii_case(&app.process_name) {
            *self = Self {
                pid: app.pid,
                process: app.process_name.clone(),
                ..Default::default()
            };
        }
        let current = Gesture { point, time: now };
        let kind = match input {
            SelectionInput::Down => {
                self.down = Some(point);
                self.pending = None;
                self.released = None;
                return None;
            }
            SelectionInput::Up { held } => {
                let drag = distance(self.down.take()?, point) >= 64;
                let double = self
                    .click
                    .take()
                    .is_some_and(|g| g.recent(now, 400) && distance(g.point, point) <= 36);
                if !drag && !double {
                    self.click = Some(current);
                    return None;
                }
                match settings.mode {
                    HoldModifierDrag
                        if !held
                            && !self
                                .released
                                .take()
                                .is_some_and(|g| g.recent(now, MODIFIER_RELEASE_GRACE_MS)) =>
                    {
                        self.pending = Some(current);
                        return None;
                    }
                    HoldModifierDrag | AutoOnSelect => ActionKind::Translate,
                    SelectionHoverIcon => ActionKind::Hover,
                    _ => return None,
                }
            }
            SelectionInput::Released(key)
                if settings.mode == HoldModifierDrag && key == settings.hold_modifier =>
            {
                if self.down.is_some() {
                    self.released = Some(current);
                }
                return self
                    .pending
                    .take()
                    .filter(|g| g.recent(now, MODIFIER_RELEASE_GRACE_MS))
                    .map(|g| SelectionAction {
                        kind: ActionKind::Translate,
                        position: g.point,
                    });
            }
            SelectionInput::Selected { held } => match settings.mode {
                HoldModifierDrag if held => ActionKind::Translate,
                AutoOnSelect => ActionKind::Translate,
                SelectionHoverIcon => ActionKind::Hover,
                _ => return None,
            },
            SelectionInput::Copy if settings.mode == DoubleCtrlC => {
                if !self.copy.take().is_some_and(|g| g.recent(now, 400)) {
                    self.copy = Some(current);
                    return None;
                }
                ActionKind::DirectCopy
            }
            SelectionInput::Hotkey if settings.mode == SelectThenHotkey => ActionKind::Translate,
            _ => return None,
        };
        Some(SelectionAction {
            kind,
            position: point,
        })
    }
}
