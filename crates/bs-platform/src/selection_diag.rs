//! The selection flow supplies only the fixed, allowlisted Task 067 labels.
use std::time::Instant;

use crate::diagnostics::{self, Event};

#[derive(Clone, Copy)]
pub struct Timer(Option<Instant>);

impl Timer {
    pub fn start() -> Self {
        Self(diagnostics::enabled().then(Instant::now))
    }

    pub fn finish(self, stage: &'static str, outcome: &'static str) {
        self.finish_with(stage, || outcome);
    }

    pub fn finish_with(self, stage: &'static str, outcome: impl FnOnce() -> &'static str) {
        if let Some(start) = self.0 {
            diagnostics::record(|| event(stage, outcome(), start));
        }
    }
}

pub fn record(stage: &'static str, outcome: &'static str, start: Instant) {
    diagnostics::record(|| event(stage, outcome, start));
}

fn event(stage: &'static str, outcome: &'static str, start: Instant) -> Event {
    let stage = match stage {
        "gesture"
        | "window_blacklist"
        | "worker_queue"
        | "acquire"
        | "acquire_target"
        | "uia_init"
        | "uia_initial_focus"
        | "focus_check"
        | "uia_selection"
        | "conflicting_keys"
        | "clipboard_direct_sequence"
        | "clipboard_direct_skip"
        | "clipboard_direct"
        | "clipboard_copy_skip"
        | "clipboard_copy_sequence"
        | "clipboard_copy"
        | "hover_first_show"
        | "popup_show"
        | "popup_dismiss"
        | "translation" => stage,
        _ => "unknown",
    };
    let outcome = match outcome {
        "acquired"
        | "allowed"
        | "already_visible"
        | "auto_on_select"
        | "blocked"
        | "cancelled"
        | "changed"
        | "changed_while_busy"
        | "double_ctrl_c"
        | "empty_or_stale"
        | "failed"
        | "focus_lost"
        | "found"
        | "hold_modifier_drag"
        | "missing_sequence"
        | "no_match"
        | "ok"
        | "paused_or_blocked"
        | "protected"
        | "ready"
        | "released"
        | "select_then_hotkey"
        | "selection_hover_icon"
        | "shown"
        | "snapshot_too_large"
        | "stale_or_unowned_or_unsafe"
        | "started"
        | "target_changed"
        | "target_changed_or_cancelled"
        | "target_changed_or_self"
        | "target_unavailable"
        | "timeout"
        | "unavailable"
        | "unsafe_or_sequence_changed_or_keys_down" => outcome,
        _ => "unknown",
    };
    Event::selection(stage, outcome, start.elapsed())
}
