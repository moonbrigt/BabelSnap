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
    Down {
        held: bool,
    },
    OtherButtonDown,
    /// A focus switch or another button interrupted the pending drag.
    Interrupted,
    /// A selection owner reported a completed selection (XFixes).
    Selected {
        held: bool,
    },
    Up {
        held: bool,
    },
    Modifier {
        key: HoldModifier,
        pressed: bool,
    },
    Copy,
    Hotkey,
}
impl SelectionInput {
    pub fn completes_gesture(self) -> bool {
        matches!(
            self,
            Self::Up { .. } | Self::Selected { .. } | Self::Copy | Self::Hotkey
        )
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GestureMiss {
    MissingStart,
    ShortDrag,
    Modifier,
    WindowChanged,
    Blocked,
    TargetUnavailable,
    Incomplete,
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
struct DragStart {
    point: IntPoint,
    modifier_participated: bool,
    released_at: Option<u64>,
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
    down: Option<DragStart>,
    click: Option<Gesture>,
    copy: Option<Gesture>,
}
impl SelectionTriggerStateMachine {
    pub fn handle(
        &mut self,
        settings: &SelectionSettings,
        app: &ForegroundAppInfo,
        input: SelectionInput,
        point: IntPoint,
        now: u64,
    ) -> Result<Option<SelectionAction>, GestureMiss> {
        use SelectionTriggerMode::*;
        if !app.allowed(settings) {
            *self = Self::default();
            return Err(GestureMiss::Blocked);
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
            SelectionInput::Down { held } => {
                self.down = Some(DragStart {
                    point,
                    modifier_participated: held,
                    released_at: None,
                });
                return Ok(None);
            }
            SelectionInput::Up { held } => {
                let down = self.down.take().ok_or(GestureMiss::MissingStart)?;
                let drag = distance(down.point, point) >= 64;
                let double = self
                    .click
                    .take()
                    .is_some_and(|g| g.recent(now, 400) && distance(g.point, point) <= 36);
                if !drag && !double {
                    self.click = Some(current);
                    return Err(GestureMiss::ShortDrag);
                }
                match settings.mode {
                    HoldModifierDrag
                        if !held
                            && !down.modifier_participated
                            && !down
                                .released_at
                                .and_then(|time| now.checked_sub(time))
                                .is_some_and(|elapsed| elapsed <= MODIFIER_RELEASE_GRACE_MS) =>
                    {
                        return Err(GestureMiss::Modifier);
                    }
                    HoldModifierDrag | AutoOnSelect => ActionKind::Translate,
                    SelectionHoverIcon => ActionKind::Hover,
                    _ => return Err(GestureMiss::Incomplete),
                }
            }
            SelectionInput::Modifier { key, pressed }
                if settings.mode == HoldModifierDrag && key == settings.hold_modifier =>
            {
                if let Some(down) = &mut self.down {
                    if pressed {
                        down.modifier_participated = true;
                    } else {
                        down.released_at = Some(now);
                    }
                }
                return Ok(None);
            }
            SelectionInput::Selected { held } => match settings.mode {
                HoldModifierDrag if held => ActionKind::Translate,
                HoldModifierDrag => return Err(GestureMiss::Modifier),
                AutoOnSelect => ActionKind::Translate,
                SelectionHoverIcon => ActionKind::Hover,
                _ => return Err(GestureMiss::Incomplete),
            },
            SelectionInput::Copy if settings.mode == DoubleCtrlC => {
                if !self.copy.take().is_some_and(|g| g.recent(now, 400)) {
                    self.copy = Some(current);
                    return Err(GestureMiss::Incomplete);
                }
                ActionKind::DirectCopy
            }
            SelectionInput::Hotkey if settings.mode == SelectThenHotkey => ActionKind::Translate,
            _ if input.completes_gesture() => return Err(GestureMiss::Incomplete),
            _ => return Ok(None),
        };
        Ok(Some(SelectionAction {
            kind,
            position: point,
        }))
    }
}
