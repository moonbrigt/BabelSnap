use super::{
    selection_apps::{focused_hwnd, foreground_target, still_foreground, target},
    selection_clipboard as clipboard,
};
use crate::{
    PlatformError, SELECTION_CLIPBOARD_TOO_LARGE, SelectionSample, SelectionTarget, selection_diag,
};
use bs_core::{SelectionTriggerMode, selection::SelectionInput};
use std::{
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{System::Com::*, UI::Accessibility::*};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

mod edit;

#[derive(Debug, PartialEq, Eq)]
enum SelectionRead {
    Text(String),
    Empty,
    Stale,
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
            Self::Empty | Self::Stale => "empty_or_stale",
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
fn password_property(element: &IUIAutomationElement) -> Option<bool> {
    let value = unsafe { element.GetCurrentPropertyValue(UIA_IsPasswordPropertyId) }.ok()?;
    use windows::Win32::System::Variant::VT_BOOL;
    if unsafe { value.Anonymous.Anonymous.vt } != VT_BOOL {
        return None;
    }
    bool::try_from(&value).ok()
}
fn is_focus_password_safe(uia: Option<bool>, native: Option<bool>) -> bool {
    uia != Some(true) && native != Some(true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusIssue {
    ForegroundChanged,
    NativeFocusChanged,
    UiaFocusMissing,
    UiaElementChanged,
    UiaCompareError,
    Cancelled,
    Protected,
}

impl FocusIssue {
    fn token(self) -> &'static str {
        match self {
            Self::ForegroundChanged => "foreground_changed",
            Self::NativeFocusChanged => "native_focus_changed",
            Self::UiaFocusMissing => "uia_focus_missing",
            Self::UiaElementChanged => "uia_element_changed",
            Self::UiaCompareError => "uia_compare_error",
            Self::Cancelled => "cancelled",
            Self::Protected => "protected",
        }
    }
}

fn focus_check<T>(
    check: impl FnOnce() -> Result<T, FocusIssue>,
) -> Result<Option<T>, PlatformError> {
    let timer = selection_diag::Timer::start();
    let result = check();
    timer.finish_with("focus_check", || {
        result
            .as_ref()
            .map_or_else(|issue| issue.token(), |_| "allowed")
    });
    match result {
        Ok(value) => Ok(Some(value)),
        Err(FocusIssue::Protected) => Err(PlatformError::SelectionProtected),
        Err(_) => Ok(None),
    }
}

fn check_target(
    expected: SelectionTarget,
    cancelled: &dyn Fn() -> bool,
    foreground: impl FnOnce() -> SelectionTarget,
    native_matches: impl FnOnce() -> bool,
) -> Result<(), FocusIssue> {
    if cancelled() {
        Err(FocusIssue::Cancelled)
    } else if expected.pid == 0 || foreground() != expected {
        Err(FocusIssue::ForegroundChanged)
    } else if !native_matches() {
        Err(FocusIssue::NativeFocusChanged)
    } else if cancelled() {
        Err(FocusIssue::Cancelled)
    } else {
        Ok(())
    }
}

fn compare_focus<E>(
    initial: Option<&E>,
    current: Option<&E>,
    compare: impl FnOnce(&E, &E) -> Option<bool>,
) -> Result<(), FocusIssue> {
    let Some(initial) = initial else {
        return Ok(());
    };
    let current = current.ok_or(FocusIssue::UiaFocusMissing)?;
    match compare(initial, current) {
        Some(true) => Ok(()),
        Some(false) => Err(FocusIssue::UiaElementChanged),
        None => Err(FocusIssue::UiaCompareError),
    }
}

fn refresh_focus_after_release<E>(
    check_target: impl Fn() -> Result<(), FocusIssue>,
    native_password: impl Fn() -> Option<bool>,
    focused_element: impl Fn() -> Option<(E, Option<bool>)>,
    verify: impl Fn(&E) -> Result<(), FocusIssue>,
    wait_to_retry: impl Fn() -> bool,
) -> Result<E, FocusIssue> {
    for attempt in 0..3 {
        if attempt > 0 && !wait_to_retry() {
            break;
        }
        check_target()?;
        let current = focused_element();
        let native = native_password();
        check_target()?;
        let uia = current.as_ref().and_then(|(_, password)| *password);
        if !is_focus_password_safe(uia, native) {
            return Err(FocusIssue::Protected);
        }
        if let Some((element, password)) = current {
            return if password == Some(false) {
                verify(&element)?;
                check_target()?;
                Ok(element)
            } else {
                Err(FocusIssue::UiaFocusMissing)
            };
        }
    }
    Err(FocusIssue::UiaFocusMissing)
}

// Use provider timeouts even on the blocking acquisition worker. A stalled
// provider must not indefinitely hold the serial clipboard permit.
fn automation() -> Option<IUIAutomation> {
    unsafe {
        let client: IUIAutomation2 =
            CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
        client.SetConnectionTimeout(300).ok()?;
        client.SetTransactionTimeout(300).ok()?;
        Some(client.into())
    }
}

struct Focus {
    automation: Option<IUIAutomation>,
    target: SelectionTarget,
    initial: Option<IUIAutomationElement>,
    native_focus: HWND,
}
impl Focus {
    fn element(&self) -> Option<IUIAutomationElement> {
        unsafe { self.automation.as_ref()?.GetFocusedElement().ok() }
    }
    fn class_name(hwnd: HWND) -> String {
        let mut name = [0u16; 128];
        let n = unsafe { GetClassNameW(hwnd, name.as_mut_ptr(), 128) };
        String::from_utf16_lossy(&name[..n as usize]).to_ascii_lowercase()
    }
    fn editable_password(hwnd: HWND) -> Option<bool> {
        unsafe {
            let class = Self::class_name(hwnd);
            if class != "edit" && !class.starts_with("richedit") {
                return None;
            }
            if GetWindowLongW(hwnd, GWL_STYLE) & ES_PASSWORD != 0 {
                return Some(true);
            }
            let mut password = 0;
            // EM_GETPASSWORDCHAR on a known Edit or RichEdit control.
            (SendMessageTimeoutW(hwnd, 0x00d2, 0, 0, SMTO_ABORTIFHUNG, 60, &mut password) != 0)
                .then_some(password != 0)
        }
    }
    fn owns_element(&self, element: &IUIAutomationElement) -> bool {
        let pid = unsafe { element.CurrentProcessId() }.unwrap_or(0) as u32;
        if pid == 0 || (pid != self.target.pid && pid != target(self.native_focus).pid) {
            return false;
        }
        // Virtual elements often have no HWND. When a handle is provided,
        // a matching process alone cannot distinguish two documents.
        let hwnd = unsafe { element.CurrentNativeWindowHandle() }
            .unwrap_or_default()
            .0;
        hwnd.is_null() || unsafe { GetAncestor(hwnd, GA_ROOT) } == self.target.window as HWND
    }
    fn check_target(
        &self,
        cancelled: &dyn Fn() -> bool,
        require_native_focus: bool,
    ) -> Result<(), FocusIssue> {
        check_target(self.target, cancelled, foreground_target, || {
            (!require_native_focus || !self.native_focus.is_null())
                && focused_hwnd(self.target) == self.native_focus
        })
    }

    fn verify_element(&self, current: Option<&IUIAutomationElement>) -> Result<(), FocusIssue> {
        if current.is_some_and(|element| !self.owns_element(element)) {
            return Err(FocusIssue::UiaElementChanged);
        }
        compare_focus(self.initial.as_ref(), current, |initial, current| {
            unsafe { self.automation.as_ref()?.CompareElements(initial, current) }
                .ok()
                .map(|same| same.as_bool())
        })
    }

    fn safe(&self, cancelled: &dyn Fn() -> bool) -> Result<bool, PlatformError> {
        Ok(focus_check(|| {
            self.check_target(cancelled, false)?;
            let current = self.element();
            self.verify_element(current.as_ref())?;
            let uia = current.as_ref().and_then(password_property);
            let native = Self::editable_password(self.native_focus);
            if !is_focus_password_safe(uia, native) {
                return Err(FocusIssue::Protected);
            }
            self.check_target(cancelled, false)
        })?
        .is_some())
    }

    fn refresh_after_release(
        &mut self,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool, PlatformError> {
        // Chromium may briefly lose its UIA element. Retry a missing element,
        // but never replace a known selection owner with a different control.
        let refreshed = focus_check(|| {
            let deadline = Instant::now() + Duration::from_millis(40);
            refresh_focus_after_release(
                || self.check_target(cancelled, true),
                || Self::editable_password(self.native_focus),
                || {
                    self.element().map(|element| {
                        let password = password_property(&element);
                        (element, password)
                    })
                },
                |element| self.verify_element(Some(element)),
                || {
                    let delay = Duration::from_millis(12);
                    if self.automation.is_none() || Instant::now() + delay >= deadline {
                        return false;
                    }
                    thread::sleep(delay);
                    Instant::now() < deadline
                },
            )
        })?;
        let Some(element) = refreshed else {
            return Ok(false);
        };
        self.initial = Some(element);
        Ok(true)
    }
    fn selection(
        &self,
        cancelled: &dyn Fn() -> bool,
        uia_stage: &'static str,
    ) -> Result<SelectionRead, PlatformError> {
        if self.check_target(cancelled, false).is_err() {
            return Ok(SelectionRead::Stale);
        }
        if let Some(element) = self.initial.as_ref() {
            if !self.owns_element(element) {
                return Ok(SelectionRead::Stale);
            }
            if password_property(element) == Some(true) {
                return Err(PlatformError::SelectionProtected);
            }
        }
        if Self::class_name(self.native_focus) == "edit"
            && target(self.native_focus).pid == self.target.pid
            && unsafe { IsWindowUnicode(self.native_focus) } != 0
        {
            let timer = selection_diag::Timer::start();
            let selected = edit::read(self.native_focus, &|| {
                self.check_target(cancelled, true).is_ok()
            });
            timer.finish("edit_selection", selected.status());
            if selected != SelectionRead::Unavailable {
                return Ok(selected);
            }
        }
        let Some(element) = self.initial.as_ref() else {
            return Ok(SelectionRead::Unavailable);
        };
        if self.check_target(cancelled, false).is_err() {
            return Ok(SelectionRead::Stale);
        }
        let timer = selection_diag::Timer::start();
        let selected =
            Self::selected_ranges(element, &|| self.check_target(cancelled, false).is_ok())
                .unwrap_or(SelectionRead::Unavailable);
        timer.finish(uia_stage, selected.status());
        Ok(selected)
    }
    fn selected_ranges(
        element: &IUIAutomationElement,
        current: &dyn Fn() -> bool,
    ) -> Option<SelectionRead> {
        unsafe {
            let pattern = element
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .ok()?;
            let ranges = pattern.GetSelection().ok()?;
            let mut texts = Vec::new();
            let count = ranges.Length().ok()?;
            let deadline = Instant::now() + Duration::from_millis(750);
            for i in 0..count {
                if !current() || Instant::now() >= deadline {
                    return Some(SelectionRead::Stale);
                }
                let range = ranges.GetElement(i).ok()?;
                if range
                    .CompareEndpoints(
                        TextPatternRangeEndpoint_Start,
                        &range,
                        TextPatternRangeEndpoint_End,
                    )
                    .ok()?
                    < 0
                {
                    if !current() {
                        return Some(SelectionRead::Stale);
                    }
                    texts.push(range.GetText(-1).ok()?.to_string());
                }
            }
            if texts.is_empty() {
                return Some(SelectionRead::Empty);
            }
            // Focus can remain on the same document while a second drag changes
            // the selection. Verify the ranges again before publishing any text.
            let confirmed = pattern.GetSelection().ok()?;
            if confirmed.Length().ok()? != count {
                return Some(SelectionRead::Stale);
            }
            for i in 0..count {
                if !current() || Instant::now() >= deadline {
                    return Some(SelectionRead::Stale);
                }
                if !ranges
                    .GetElement(i)
                    .ok()?
                    .Compare(&confirmed.GetElement(i).ok()?)
                    .ok()?
                    .as_bool()
                {
                    return Some(SelectionRead::Stale);
                }
            }
            Some(SelectionRead::from_text(texts.join("\n")))
        }
    }
}

pub(super) fn conflicting_keys() -> bool {
    [VK_SHIFT, VK_MENU, VK_CONTROL, VK_LWIN, VK_RWIN, VK_C]
        .into_iter()
        .any(|k| unsafe { GetAsyncKeyState(i32::from(k)) < 0 })
}
fn outcome(result: &Result<Option<String>, PlatformError>) -> &'static str {
    match result {
        Ok(Some(_)) => "acquired",
        Ok(None) => "empty_or_stale",
        Err(PlatformError::SelectionProtected) => "protected",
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
    if cancelled() {
        selection_diag::record("acquire", "cancelled", sample.time);
        return Ok(None);
    }
    if !still_foreground(sample.target) || sample.target.pid == std::process::id() {
        selection_diag::record("acquire", "target_changed_or_self", sample.time);
        return Ok(None);
    }
    if !sample.selection_focus_current(mode) {
        selection_diag::record("acquire", "native_focus_changed", sample.time);
        return Ok(None);
    }
    let release = sample
        .focus
        .filter(|_| sample.requires_immediate_focus(mode));
    let cancelled = &|| cancelled() || release.is_some_and(crate::SelectionFocus::superseded);
    // Capture the sequence within the gesture deadline, before a slow UIA provider can delay us.
    let copied = if source == SelectionSource::DirectCopy {
        let Some(seq) = clipboard::direct_sequence(sample, cancelled) else {
            return Ok(None);
        };
        Some(seq)
    } else {
        None
    };
    let native_focus = release.map_or_else(
        || focused_hwnd(sample.target),
        |focus| focus.control.window as HWND,
    );
    let init = selection_diag::Timer::start();
    init.finish("uia_init", "started");
    let _apartment = unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .ok()
            .map(|_| Apartment)
    };
    let automation = automation();
    init.finish(
        "uia_init",
        if automation.is_some() {
            "ready"
        } else {
            "unavailable"
        },
    );
    let mut focus = Focus {
        automation,
        target: sample.target,
        initial: None,
        native_focus,
    };
    if focus.check_target(cancelled, false).is_err() {
        return Ok(None);
    }
    let initial = selection_diag::Timer::start();
    initial.finish("uia_initial_focus", "started");
    focus.initial = focus.element();
    initial.finish(
        "uia_initial_focus",
        if focus.initial.is_some() {
            "found"
        } else {
            "unavailable"
        },
    );
    if focus.native_focus.is_null() && focus.initial.is_none() {
        return Ok(None);
    }
    if let Some(seq) = copied {
        let timer = selection_diag::Timer::start();
        let result = clipboard::direct(sample.target, seq, &|| focus.safe(cancelled));
        timer.finish("clipboard_direct", outcome(&result));
        return result;
    }
    if !focus.safe(cancelled)? {
        return Ok(None);
    }
    let modifier_drag = mode == SelectionTriggerMode::HoldModifierDrag
        && matches!(sample.input, SelectionInput::Up { .. });
    match focus.selection(cancelled, "uia_selection")? {
        SelectionRead::Text(text) => return Ok(focus.safe(cancelled)?.then_some(text)),
        SelectionRead::Stale => return Ok(None),
        SelectionRead::Empty if !modifier_drag || Focus::class_name(native_focus) == "edit" => {
            return Ok(None);
        }
        _ => {}
    }
    let start = Instant::now();
    let release_timeout = if modifier_drag {
        Duration::from_secs(4)
    } else {
        Duration::from_millis(1200)
    };
    let mut showing_hint = false;
    while conflicting_keys() {
        let skip = if cancelled() {
            Some("cancelled")
        } else if focus.check_target(cancelled, false).is_err() {
            Some("target_changed")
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
            return Ok(None);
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
    if modifier_drag {
        if !focus.refresh_after_release(cancelled)? {
            return Ok(None);
        }
        // The low-level mouse hook runs before the app commits the selection.
        // Some controls only expose the selected ranges once Ctrl is released.
        match focus.selection(cancelled, "uia_selection_after_release")? {
            SelectionRead::Text(text) => return Ok(focus.safe(cancelled)?.then_some(text)),
            SelectionRead::Stale | SelectionRead::Empty => return Ok(None),
            SelectionRead::Unavailable => {}
        }
    }
    if source == SelectionSource::UiaOnly || !focus.safe(cancelled)? {
        return Ok(None);
    }
    let timer = selection_diag::Timer::start();
    let result = clipboard::copy(sample.target, &|| focus.safe(cancelled));
    timer.finish("clipboard_copy", outcome(&result));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, ptr::null_mut};

    const TARGET: SelectionTarget = SelectionTarget { window: 1, pid: 2 };

    #[test]
    fn release_prompt_only_for_a_real_sustained_ctrl_wait() {
        assert!(!pending_release(true, Duration::from_millis(199), true));
        assert!(pending_release(true, Duration::from_millis(200), true));
        assert!(pending_release(true, Duration::from_secs(3), true));
        assert!(!pending_release(true, Duration::from_secs(3), false));
        assert!(!pending_release(false, Duration::from_secs(3), true));
    }

    #[test]
    fn focus_check_distinguishes_target_and_uia_failures() {
        let changed = SelectionTarget {
            window: 3,
            ..TARGET
        };
        let compare = |result| compare_focus(Some(&1), Some(&2), |_, _| result);
        for (result, expected) in [
            (
                check_target(TARGET, &|| false, || changed, || true),
                "foreground_changed",
            ),
            (
                check_target(TARGET, &|| false, || TARGET, || false),
                "native_focus_changed",
            ),
            (
                check_target(TARGET, &|| true, || TARGET, || true),
                "cancelled",
            ),
            (
                compare_focus(Some(&1), None, |_, _| unreachable!()),
                "uia_focus_missing",
            ),
            (compare(Some(false)), "uia_element_changed"),
            (compare(None), "uia_compare_error"),
            (Err(FocusIssue::Protected), "protected"),
        ] {
            assert_eq!(result.unwrap_err().token(), expected);
        }
        assert!(matches!(
            focus_check(|| Err::<(), _>(FocusIssue::Protected)),
            Err(PlatformError::SelectionProtected)
        ));
    }

    #[test]
    fn hold_drag_refresh_accepts_new_non_password_element_and_uses_it_for_comparison() {
        let compare = |a: &i32, b: &i32| Some(a == b);
        assert_eq!(
            compare_focus(Some(&1), Some(&2), compare),
            Err(FocusIssue::UiaElementChanged)
        );
        let calls = Cell::new(0);
        let refreshed = refresh_focus_after_release(
            || check_target(TARGET, &|| false, || TARGET, || true),
            || None,
            || {
                calls.set(calls.get() + 1);
                (calls.get() == 2).then_some((2, Some(false)))
            },
            |element| compare_focus(None, Some(element), compare),
            || true,
        )
        .unwrap();
        assert_eq!(calls.get(), 2);
        assert_eq!(compare_focus(Some(&refreshed), Some(&2), compare), Ok(()));
        assert_eq!(
            compare_focus(Some(&refreshed), Some(&3), compare),
            Err(FocusIssue::UiaElementChanged)
        );
    }

    #[test]
    fn hold_drag_release_never_rebinds_a_known_uia_element_in_the_same_hwnd() {
        for (same, expected) in [
            (Some(true), Ok(2)),
            (Some(false), Err(FocusIssue::UiaElementChanged)),
            (None, Err(FocusIssue::UiaCompareError)),
        ] {
            let result = refresh_focus_after_release(
                || check_target(TARGET, &|| false, || TARGET, || true),
                || Some(false),
                || Some((2, Some(false))),
                |element| compare_focus(Some(&1), Some(element), |_, _| same),
                || panic!("unexpected retry after comparing a known element"),
            );
            assert_eq!(result, expected);
        }
    }

    #[test]
    fn hold_drag_refresh_rejects_target_changes_and_cancellation_during_uia() {
        for (foreground, native_matches, cancelled, expected) in [
            (
                SelectionTarget {
                    window: 3,
                    ..TARGET
                },
                true,
                false,
                FocusIssue::ForegroundChanged,
            ),
            (
                SelectionTarget { pid: 3, ..TARGET },
                true,
                false,
                FocusIssue::ForegroundChanged,
            ),
            (TARGET, false, false, FocusIssue::NativeFocusChanged),
            (TARGET, true, true, FocusIssue::Cancelled),
        ] {
            let after_uia = Cell::new(false);
            let result = refresh_focus_after_release(
                || {
                    check_target(
                        TARGET,
                        &|| after_uia.get() && cancelled,
                        || if after_uia.get() { foreground } else { TARGET },
                        || !after_uia.get() || native_matches,
                    )
                },
                || None,
                || {
                    assert!(!after_uia.replace(true), "retried after a guard failed");
                    None::<(i32, Option<bool>)>
                },
                |_| panic!("lost target must not be verified"),
                || panic!("waited after a guard failed"),
            );
            assert!(after_uia.get());
            assert_eq!(result, Err(expected));
        }
    }

    #[test]
    fn hold_drag_refresh_rejects_passwords_and_unverified_uia() {
        for (uia, native, expected) in [
            (Some((2, Some(true))), None, FocusIssue::Protected),
            (Some((2, Some(false))), Some(true), FocusIssue::Protected),
            (None, Some(true), FocusIssue::Protected),
            (Some((2, None)), None, FocusIssue::UiaFocusMissing),
        ] {
            assert_eq!(
                refresh_focus_after_release(
                    || Ok(()),
                    || native,
                    || uia,
                    |_| panic!("protected element must not be accepted"),
                    || panic!("retried without a transient UIA focus failure"),
                ),
                Err(expected)
            );
        }
        for (within_deadline, expected_calls) in [(false, 1), (true, 3)] {
            let count = Cell::new(0);
            assert_eq!(
                refresh_focus_after_release(
                    || Ok(()),
                    || None,
                    || {
                        count.set(count.get() + 1);
                        None::<(i32, Option<bool>)>
                    },
                    |_| panic!("missing element must not be accepted"),
                    || within_deadline,
                ),
                Err(FocusIssue::UiaFocusMissing)
            );
            assert_eq!(count.get(), expected_calls);
        }
    }

    #[test]
    fn only_positive_password_evidence_blocks_selection() {
        for other in [None, Some(false), Some(true)] {
            assert!(!is_focus_password_safe(Some(true), other));
            assert!(!is_focus_password_safe(other, Some(true)));
        }
        for (uia, native) in [(Some(false), None), (None, None), (None, Some(false))] {
            assert!(is_focus_password_safe(uia, native));
        }
    }

    #[test]
    fn native_password_guard_recognizes_masked_edit_controls() {
        for password in [false, true] {
            // Message-only test controls never focus a user's window or access the desktop clipboard.
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    windows_sys::core::w!("EDIT"),
                    std::ptr::null(),
                    if password { ES_PASSWORD as u32 } else { 0 },
                    0,
                    0,
                    10,
                    10,
                    HWND_MESSAGE,
                    null_mut(),
                    null_mut(),
                    std::ptr::null(),
                )
            };
            assert!(!hwnd.is_null());
            let result = Focus::editable_password(hwnd);
            unsafe {
                DestroyWindow(hwnd);
            }
            assert_eq!(result, Some(password));
        }
        assert_eq!(Focus::editable_password(null_mut()), None);
    }
}
