use super::{
    selection_apps::{app_info, class_name, focused_hwnd, foreground_target, target},
    selection_clipboard as clipboard,
};
use crate::{
    PlatformError, SELECTION_CLIPBOARD_TOO_LARGE, SelectionSample, SelectionTarget,
    diagnostics::Stage,
    selection_diag::{self, uia_failure},
};
use bs_core::{SelectionTriggerMode, selection::SelectionInput};
use std::{
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{Foundation::E_UNEXPECTED, System::Com::*, UI::Accessibility::*};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

#[cfg(test)]
mod cold_start;
mod document;
mod edit;

#[derive(Debug, PartialEq, Eq)]
enum SelectionRead {
    Text(String),
    Empty,
    Stale,
    RangeChanged,
    Unavailable,
}

impl SelectionRead {
    fn from_text(text: String) -> Self {
        if text.trim().is_empty() {
            Self::Empty
        } else {
            Self::Text(text)
        }
    }

    fn status(&self) -> &'static str {
        match self {
            Self::Text(_) => "acquired",
            Self::Empty => "empty",
            Self::Stale => "stale",
            Self::RangeChanged => "range_changed",
            Self::Unavailable => "unavailable",
        }
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}
// Use provider timeouts even on the blocking acquisition worker. A stalled
// provider must not indefinitely hold the serial clipboard permit.
fn automation() -> windows::core::Result<IUIAutomation2> {
    unsafe {
        let client: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        client.SetConnectionTimeout(180)?;
        client.SetTransactionTimeout(240)?;
        Ok(client)
    }
}

fn terminal_process(process: &str) -> bool {
    matches!(
        process,
        "cmd"
            | "powershell"
            | "powershell_ise"
            | "pwsh"
            | "conhost"
            | "openconsole"
            | "wt"
            | "wsl"
            | "bash"
            | "mintty"
            | "putty"
            | "kitty"
            | "alacritty"
            | "wezterm"
            | "wezterm-gui"
            | "conemu"
            | "conemu64"
            | "tabby"
            | "hyper"
            | "mobaxterm"
            | "xshell"
            | "securecrt"
    ) || process.contains("terminal")
}

pub(super) fn terminal_class(class: &str) -> bool {
    class.contains("terminal")
        || class.starts_with("conemu")
        || matches!(
            class,
            "consolewindowclass" | "cascadia_hosting_window_class" | "mintty" | "putty"
        )
}

fn copy_from_window(
    process: &str,
    root: &str,
    child: &str,
    copy: impl FnOnce() -> Result<Option<String>, PlatformError>,
) -> Result<Option<String>, PlatformError> {
    if terminal_process(process) || terminal_class(root) || terminal_class(child) {
        selection_diag::Timer::start().finish("clipboard_copy_skip", "terminal");
        return Ok(None);
    }
    copy()
}

fn target_issue(
    expected: SelectionTarget,
    foreground: SelectionTarget,
    cancelled: bool,
) -> Option<&'static str> {
    if cancelled {
        Some("cancelled")
    } else if expected.pid == std::process::id() {
        Some("self_window")
    } else if expected.pid == 0 || expected.window == 0 || expected != foreground {
        Some("foreground_changed")
    } else {
        None
    }
}

fn compare_endpoints(range: &IUIAutomationTextRange) -> windows::core::Result<i32> {
    unsafe {
        range.CompareEndpoints(
            TextPatternRangeEndpoint_Start,
            range,
            TextPatternRangeEndpoint_End,
        )
    }
}

// UIA supplies text, never permission to copy. A provider failure at any
// point (including initialization) leaves the clipboard path available.
fn uia_selection(current: &dyn Fn() -> bool) -> windows::core::Result<SelectionRead> {
    let timer = selection_diag::Timer::start();
    let _apartment = unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .ok()
            .map(|_| Apartment)
    };
    let client = automation().inspect_err(|_| timer.finish("uia_init", "unavailable"))?;
    timer.finish("uia_init", "ready");
    unsafe {
        let timer = selection_diag::Timer::start();
        let element = client
            .GetFocusedElement()
            .inspect_err(|_| timer.finish("uia_initial_focus", "unavailable"))?;
        if !current() {
            return Ok(SelectionRead::Stale);
        }
        if element.CurrentProcessId().ok() == Some(std::process::id() as i32) {
            // A stale UIA snapshot can still point at the hidden icon. Ignore
            // its text and let the foreground check decide where to copy.
            timer.finish("uia_initial_focus", "self_window");
            return Ok(SelectionRead::Unavailable);
        }
        timer.finish("uia_initial_focus", "found");
        match element
            .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
            .inspect_err(uia_failure(Stage::UiaTextPattern))
        {
            Ok(pattern) => read_pattern(&pattern, current, |_| Ok(RangeOwner::Focus)),
            // Only a missing interface qualifies. A provider error (including
            // access denied) must not be worked around via an ancestor.
            Err(error) if error.code().0 == 0 && current() => {
                let timer = selection_diag::Timer::start();
                let result = document::read(&client, &element, current)
                    .inspect_err(uia_failure(Stage::UiaDocument));
                timer.finish(
                    "uia_document",
                    result.as_ref().map_or("unavailable", SelectionRead::status),
                );
                result
            }
            Err(error) => Err(error),
        }
    }
}

#[derive(Clone, Copy)]
enum RangeOwner {
    Focus,
    Unverified,
    FocusLost,
}

fn read_pattern(
    pattern: &IUIAutomationTextPattern,
    current: &dyn Fn() -> bool,
    owner: impl Fn(&IUIAutomationTextRange) -> windows::core::Result<RangeOwner>,
) -> windows::core::Result<SelectionRead> {
    unsafe {
        read_ranges(
            current,
            || {
                let ranges = pattern
                    .GetSelection()
                    .inspect_err(uia_failure(Stage::UiaSelection))?;
                let count = ranges
                    .Length()
                    .inspect_err(uia_failure(Stage::UiaRangeCount))?;
                if count < 0 {
                    return Err(E_UNEXPECTED.into()).inspect_err(uia_failure(Stage::UiaRangeCount));
                }
                Ok((count, ranges))
            },
            |ranges, i| {
                ranges
                    .GetElement(i)
                    .inspect_err(uia_failure(Stage::UiaRangeElement))
            },
            compare_endpoints,
            owner,
            |range| {
                Ok(range
                    .GetText(-1)
                    .inspect_err(uia_failure(Stage::UiaText))?
                    .to_string())
            },
        )
    }
}

const UIA_RANGE_TIMEOUT: Duration = Duration::from_millis(750);

fn read_ranges<R, E>(
    current: &dyn Fn() -> bool,
    selection: impl Fn() -> windows::core::Result<(i32, R)>,
    element: impl Fn(&R, i32) -> windows::core::Result<E>,
    endpoints: impl Fn(&E) -> windows::core::Result<i32>,
    owner: impl Fn(&E) -> windows::core::Result<RangeOwner>,
    text: impl Fn(&E) -> windows::core::Result<String>,
) -> windows::core::Result<SelectionRead> {
    let start = Instant::now();
    // A mismatch is final even when the provider returns late. Treating it
    // as a timeout would allow retrying or copying a different selection.
    let interrupted = |changed: bool| {
        if !current() {
            Some(SelectionRead::Stale)
        } else if changed {
            Some(SelectionRead::RangeChanged)
        } else if start.elapsed() >= UIA_RANGE_TIMEOUT {
            selection_diag::record("uia_ranges", "timeout", start);
            Some(SelectionRead::Unavailable)
        } else {
            None
        }
    };
    // UIA Compare only checks endpoints. Rerendering can move the same text,
    // and editing in place can change the text without moving the endpoints.
    let mut texts: Vec<Option<String>> = Vec::new();
    for confirming in [false, true] {
        let (count, ranges) = selection()?;
        if let Some(reason) = interrupted(confirming && count as usize != texts.len()) {
            return Ok(reason);
        }
        for i in 0..count {
            let range = element(&ranges, i)?;
            if let Some(reason) = interrupted(false) {
                return Ok(reason);
            }
            let span = endpoints(&range).inspect_err(uia_failure(Stage::UiaEndpoints))?;
            let expected = texts.get(i as usize);
            let changed = expected.is_some_and(|old| match old {
                Some(_) => span >= 0,
                None => span != 0,
            });
            if let Some(reason) = interrupted(changed) {
                return Ok(reason);
            }
            if span > 0 {
                return Err(E_UNEXPECTED.into()).inspect_err(uia_failure(Stage::UiaEndpoints));
            }
            let value = if span == 0 {
                None
            } else {
                let ownership = owner(&range)?;
                if matches!(ownership, RangeOwner::FocusLost) {
                    return Ok(SelectionRead::Stale);
                }
                let unverified = matches!(ownership, RangeOwner::Unverified);
                if let Some(reason) = interrupted(confirming && unverified) {
                    return Ok(reason);
                }
                if unverified {
                    return Ok(SelectionRead::Unavailable);
                }
                Some(text(&range)?)
            };
            if let Some(reason) = interrupted(expected.is_some_and(|old| *old != value)) {
                return Ok(reason);
            }
            if !confirming {
                texts.push(value);
            }
        }
        if texts.iter().all(Option::is_none) {
            return Ok(SelectionRead::Empty);
        }
    }
    Ok(SelectionRead::from_text(
        texts.into_iter().flatten().collect::<Vec<_>>().join("\n"),
    ))
}

pub(super) fn conflicting_keys() -> bool {
    [VK_SHIFT, VK_MENU, VK_CONTROL, VK_LWIN, VK_RWIN, VK_C]
        .into_iter()
        .any(|k| unsafe { GetAsyncKeyState(i32::from(k)) < 0 })
}
fn outcome(result: &Result<Option<String>, PlatformError>) -> &'static str {
    match result {
        Ok(Some(_)) => "acquired",
        Ok(None) => "unavailable",
        Err(PlatformError::Unavailable(crate::SELECTION_COPY_MISSED)) => "copy_missed",
        Err(PlatformError::Unavailable(SELECTION_CLIPBOARD_TOO_LARGE)) => "snapshot_too_large",
        Err(_) => "failed",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionSource {
    /// Read the copy that the user explicitly initiated.
    DirectCopy,
    /// Try native selection APIs first, then a guarded copy and restore.
    UiaOrCopy,
    /// Use only native selection APIs. Never inspect or modify the system clipboard.
    UiaOnly,
}

impl SelectionSource {
    pub fn for_gesture(direct: bool) -> Self {
        if direct {
            Self::DirectCopy
        } else {
            Self::UiaOrCopy
        }
    }
}

pub fn acquire_selected_text(
    sample: SelectionSample,
    direct: bool,
    mode: SelectionTriggerMode,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<String>, PlatformError> {
    acquire_selected_text_with_progress(
        sample,
        SelectionSource::for_gesture(direct),
        mode,
        cancelled,
        crate::diagnostics::Trace::default(),
        |_| {},
    )
}

const RELEASE_PROMPT: Duration = Duration::from_millis(200);

fn pending_release(drag: bool, elapsed: Duration, ctrl_down: bool) -> bool {
    drag && ctrl_down && elapsed >= RELEASE_PROMPT
}

pub fn acquire_selected_text_with_progress(
    sample: SelectionSample,
    source: SelectionSource,
    mode: SelectionTriggerMode,
    cancelled: &dyn Fn() -> bool,
    trace: crate::diagnostics::Trace,
    waiting_for_ctrl: impl Fn(bool),
) -> Result<Option<String>, PlatformError> {
    source.acquire_with_progress(sample, mode, cancelled, trace, waiting_for_ctrl, |_| {})
}

impl SelectionSource {
    pub fn acquire_with_progress(
        self,
        sample: SelectionSample,
        mode: SelectionTriggerMode,
        cancelled: &dyn Fn() -> bool,
        trace: crate::diagnostics::Trace,
        waiting_for_ctrl: impl Fn(bool),
        copy_started: impl FnOnce(Instant),
    ) -> Result<Option<String>, PlatformError> {
        selection_diag::with_trace_sync(trace, || {
            let current = || {
                let issue = target_issue(sample.target, foreground_target(), cancelled())
                    .or_else(|| sample.focus_issue(mode));
                if let Some(reason) = issue {
                    selection_diag::record("acquire_target", reason, sample.time);
                    return false;
                }
                true
            };
            if !current() {
                return Ok(None);
            }
            if self == Self::DirectCopy {
                let timer = selection_diag::Timer::start();
                let result = clipboard::direct(sample, &current);
                timer.finish("clipboard_direct", outcome(&result));
                return result;
            }

            let modifier_drag = mode == SelectionTriggerMode::HoldModifierDrag
                && matches!(sample.input, SelectionInput::Up { .. });
            let hwnd = focused_hwnd(sample.target);
            if class_name(hwnd) == "edit"
                && target(hwnd).pid == sample.target.pid
                && unsafe { IsWindowUnicode(hwnd) } != 0
            {
                let timer = selection_diag::Timer::start();
                let selected = edit::read(hwnd, &current);
                timer.finish("edit_selection", selected.status());
                match selected {
                    SelectionRead::Text(text) if current() => return Ok(Some(text)),
                    SelectionRead::Unavailable => (),
                    _ => return Ok(None),
                }
            }
            acquire_with_fallback(
                self,
                mode,
                &current,
                || uia_selection(&current),
                || wait_for_release(modifier_drag, &current, trace, waiting_for_ctrl),
                || {
                    let Some(info) = app_info(sample.target) else {
                        selection_diag::record(
                            "clipboard_copy_skip",
                            "target_unavailable",
                            sample.time,
                        );
                        return Ok(None);
                    };
                    let process = info.process_name.to_ascii_lowercase();
                    let root = class_name(sample.target.window as HWND);
                    let child = class_name(focused_hwnd(sample.target));
                    copy_from_window(&process, &root, &child, || {
                        clipboard::copy(sample.target, current, copy_started)
                    })
                },
            )
        })
    }
}

fn acquire_with_fallback(
    source: SelectionSource,
    mode: SelectionTriggerMode,
    current: &dyn Fn() -> bool,
    read: impl Fn() -> windows::core::Result<SelectionRead>,
    wait: impl FnOnce() -> Result<bool, PlatformError>,
    copy: impl FnOnce() -> Result<Option<String>, PlatformError>,
) -> Result<Option<String>, PlatformError> {
    let read = |stage| {
        let timer = selection_diag::Timer::start();
        let result = read().unwrap_or(SelectionRead::Unavailable);
        timer.finish(stage, result.status());
        result
    };
    let drag = mode == SelectionTriggerMode::HoldModifierDrag;
    let mut selected = read("uia_selection");
    if !current() {
        return Ok(None);
    }
    match selected {
        SelectionRead::Text(text) => return Ok(Some(text)),
        SelectionRead::Stale | SelectionRead::RangeChanged => return Ok(None),
        SelectionRead::Empty if !drag && mode != SelectionTriggerMode::SelectionHoverIcon => {
            return Ok(None);
        }
        _ => {}
    }
    if !wait()? || !current() {
        return Ok(None);
    }
    // The hook can precede mouse-up in the application.
    if drag {
        selected = read("uia_selection_after_release");
        if !current() {
            return Ok(None);
        }
        match selected {
            SelectionRead::Text(text) => return Ok(Some(text)),
            SelectionRead::Stale | SelectionRead::RangeChanged => return Ok(None),
            SelectionRead::Empty | SelectionRead::Unavailable => {}
        }
    }
    if source != SelectionSource::UiaOrCopy {
        selection_diag::Timer::start().finish("clipboard_copy_skip", "uia_only");
        return Ok(None);
    }
    let timer = selection_diag::Timer::start();
    let result = copy();
    timer.finish("clipboard_copy", outcome(&result));
    result
}

fn wait_for_release(
    modifier_drag: bool,
    current: &dyn Fn() -> bool,
    trace: crate::diagnostics::Trace,
    waiting_for_ctrl: impl Fn(bool),
) -> Result<bool, PlatformError> {
    let start = Instant::now();
    let release_timeout = if modifier_drag {
        Duration::from_secs(4)
    } else {
        Duration::from_millis(1200)
    };
    let mut showing_hint = false;
    while conflicting_keys() {
        let skip = if !current() {
            Some("stale")
        } else if start.elapsed() >= release_timeout {
            Some("timeout")
        } else {
            None
        };
        if let Some(skip) = skip {
            if showing_hint {
                waiting_for_ctrl(false);
            }
            trace.duration(
                crate::diagnostics::Stage::SelectionKeysHeld,
                start.elapsed(),
            );
            selection_diag::record("conflicting_keys", skip, start);
            if modifier_drag && skip == "timeout" {
                return Err(PlatformError::SelectionKeysHeld);
            }
            return Ok(false);
        }
        let show = pending_release(modifier_drag, start.elapsed(), unsafe {
            GetAsyncKeyState(i32::from(VK_CONTROL)) < 0
        });
        if showing_hint != show {
            showing_hint = show;
            waiting_for_ctrl(show);
        }
        thread::sleep(Duration::from_millis(2));
    }
    if showing_hint {
        waiting_for_ctrl(false);
    }
    trace.duration(
        crate::diagnostics::Stage::SelectionKeysHeld,
        start.elapsed(),
    );
    selection_diag::record("conflicting_keys", "released", start);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_prompt_only_for_a_real_sustained_ctrl_wait() {
        assert!(!pending_release(true, Duration::from_millis(199), true));
        assert!(pending_release(true, Duration::from_millis(200), true));
        assert!(pending_release(true, Duration::from_secs(3), true));
        assert!(!pending_release(true, Duration::from_secs(3), false));
        assert!(!pending_release(false, Duration::from_secs(3), true));
    }
}
