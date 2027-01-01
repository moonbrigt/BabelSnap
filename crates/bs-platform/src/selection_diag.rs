//! The selection flow supplies only fixed, allowlisted labels.
use std::time::Instant;

use bs_core::selection::GestureMiss;

use crate::diagnostics::{self, Event, Trace};

pub(super) fn routine(stage: &str, outcome: &str) -> bool {
    matches!(
        (stage, outcome),
        ("window_blacklist", "allowed")
            | (
                "gesture",
                "target_unavailable"
                    | "no_match_target_unavailable"
                    | "no_match_missing_start"
                    | "no_match_short_drag"
                    | "no_match_modifier"
                    | "no_match_window_changed"
                    | "no_match_incomplete"
            )
    )
}

// Only synchronous helpers on the blocking worker inherit this scope. Async
// callers pass their trace explicitly so interleaved futures cannot share it.
thread_local! {
    static CURRENT: std::cell::Cell<Trace> = std::cell::Cell::default();
}

pub fn with_trace_sync<T>(trace: Trace, work: impl FnOnce() -> T) -> T {
    struct Restore(Trace);
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT.set(self.0);
        }
    }
    let _restore = Restore(CURRENT.replace(trace));
    work()
}

#[cfg(windows)]
pub(crate) fn uia_failure(stage: diagnostics::Stage) -> impl FnOnce(&windows::core::Error) {
    move |error| {
        use diagnostics::{Detail, ErrorCode};
        // windows-rs returns Error::empty() for a successful COM call with
        // a null interface. Do not present S_OK as a failing HRESULT.
        let code = error.code().0;
        let trace = CURRENT.get().or_start();
        if code == 0 {
            trace.outcome(stage, ErrorCode::Empty);
        } else {
            trace.report(stage, ErrorCode::Fallback, Detail::Hresult(code));
        }
    }
}

#[derive(Clone, Copy)]
pub struct Timer(Option<(Trace, Instant)>);

impl Timer {
    pub fn start() -> Self {
        Self::traced(CURRENT.get())
    }

    pub fn traced(trace: Trace) -> Self {
        Self(diagnostics::enabled().then(|| (trace, Instant::now())))
    }

    pub fn finish(self, stage: &'static str, outcome: &'static str) {
        self.finish_with(stage, || outcome);
    }

    pub fn finish_with(self, stage: &'static str, outcome: impl FnOnce() -> &'static str) {
        if let Some((trace, start)) = self.0 {
            diagnostics::record(|| event(trace, stage, outcome(), start));
        }
    }
}

pub fn record(stage: &'static str, outcome: &'static str, start: Instant) {
    record_traced(CURRENT.get(), stage, outcome, start);
}

pub fn record_traced(trace: Trace, stage: &'static str, outcome: &'static str, start: Instant) {
    diagnostics::record(|| event(trace, stage, outcome, start));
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
    Event::selection(Trace::default(), "gesture", outcome, start.elapsed())
}

pub(super) fn event(
    trace: Trace,
    stage: &'static str,
    outcome: &'static str,
    start: Instant,
) -> Event {
    Event::selection(
        trace,
        stage_key(stage),
        outcome_key(outcome),
        start.elapsed(),
    )
}

pub(super) fn stage_key(stage: &str) -> &str {
    match stage {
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
        | "clipboard_backup_retry"
        | "clipboard_owner"
        | "clipboard_inject"
        | "clipboard_read"
        | "clipboard_restore"
        | "uia_init"
        | "uia_initial_focus"
        | "uia_ranges"
        | "uia_document"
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
    }
}

pub(super) fn outcome_key(outcome: &str) -> &str {
    match outcome {
        "no_match_missing_start"
        | "no_match_short_drag"
        | "no_match_modifier"
        | "no_match_window_changed"
        | "no_match_blocked"
        | "no_match_target_unavailable"
        | "no_match_incomplete" => outcome,
        "acquired"
        | "allowed"
        | "already_visible"
        | "auto_on_select"
        | "blocked"
        | "cancelled"
        | "closed"
        | "copy_missed"
        | "allocation_failed"
        | "busy"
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
        | "monitor_failed"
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
    }
}
