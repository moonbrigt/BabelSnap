//! The selection flow supplies only fixed, allowlisted labels.
use std::time::Instant;

use bs_core::selection::GestureMiss;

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

pub fn gesture_miss(reason: GestureMiss, start: Instant) {
    diagnostics::record(|| gesture_miss_event(reason, start));
}

pub(super) fn gesture_miss_event(reason: GestureMiss, start: Instant) -> Event {
    let outcome = match reason {
        GestureMiss::MissingStart => "no_match_missing_start",
        GestureMiss::ShortDrag => "no_match_short_drag",
        GestureMiss::Modifier => "no_match_modifier",
        GestureMiss::WindowChanged => "no_match_window_changed",
        GestureMiss::Blocked => "no_match_blocked",
        GestureMiss::TargetUnavailable => "no_match_target_unavailable",
        GestureMiss::Incomplete => "no_match_incomplete",
    };
    Event::selection("gesture", outcome, start.elapsed())
}

pub(super) fn event(stage: &'static str, outcome: &'static str, start: Instant) -> Event {
    let stage = match stage {
        "gesture"
        | "window_blacklist"
        | "worker_queue"
        | "acquire"
        | "acquire_target"
        | "acquire_result"
        | "hover_click"
        | "clipboard_deadline"
        | "clipboard_open"
        | "clipboard_backup"
        | "clipboard_owner"
        | "clipboard_inject"
        | "clipboard_read"
        | "clipboard_restore"
        | "uia_init"
        | "uia_initial_focus"
        | "edit_selection"
        | "uia_selection"
        | "uia_selection_after_release"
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
        | "client_init"
        | "client_ready"
        | "provider"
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
        | "closed"
        | "copy_missed"
        | "allocation_failed"
        | "busy_timeout"
        | "create_failed"
        | "data_unavailable"
        | "empty_failed"
        | "empty_format"
        | "enumeration_failed"
        | "interrupted"
        | "invalid_or_empty"
        | "keys_down"
        | "lock_failed"
        | "marker_registration_failed"
        | "partial"
        | "paused"
        | "set_data_failed"
        | "text_too_large"
        | "range_changed"
        | "self_window"
        | "sequence_changed"
        | "settings_failed"
        | "superseded"
        | "terminal"
        | "uia_only"
        | "worker_failed"
        | "changed"
        | "double_ctrl_c"
        | "empty"
        | "failed"
        | "focus_lost"
        | "found"
        | "foreground_changed"
        | "hold_modifier_drag"
        | "missing_sequence"
        | "native_focus_changed"
        | "no_payload"
        | "ok"
        | "paused_or_blocked"
        | "ready"
        | "released"
        | "select_then_hotkey"
        | "selection_hover_icon"
        | "shown"
        | "snapshot_too_large"
        | "stale"
        | "started"
        | "target_changed"
        | "target_unavailable"
        | "timeout"
        | "unavailable" => outcome,
        _ => "unknown",
    };
    Event::selection(stage, outcome, start.elapsed())
}
