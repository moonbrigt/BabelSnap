use super::{
    selection_apps::{foreground_target, still_foreground, target},
    selection_clipboard as clipboard,
};
use crate::{
    PlatformError, SELECTION_CLIPBOARD_TOO_LARGE, SelectionSample, SelectionTarget, selection_diag,
};
use bs_core::{SelectionTriggerMode, selection::SelectionInput};
use std::{
    ptr::null_mut,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{System::Com::*, UI::Accessibility::*};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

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
                Ok(element)
            } else {
                Err(FocusIssue::UiaFocusMissing)
            };
        }
    }
    Err(FocusIssue::UiaFocusMissing)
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
    fn focused_hwnd(target: SelectionTarget) -> HWND {
        unsafe {
            let mut info = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as _,
                ..Default::default()
            };
            // A hosted control can receive focus on a different thread from its frame.
            if GetGUIThreadInfo(0, &mut info) == 0
                || GetAncestor(info.hwndFocus, GA_ROOT) != target.window as HWND
            {
                return null_mut();
            }
            info.hwndFocus
        }
    }
    fn editable_password(hwnd: HWND) -> Option<bool> {
        unsafe {
            let mut name = [0u16; 128];
            let n = GetClassNameW(hwnd, name.as_mut_ptr(), 128);
            let class = String::from_utf16_lossy(&name[..n as usize]).to_ascii_lowercase();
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
    fn check_target(
        &self,
        cancelled: &dyn Fn() -> bool,
        require_native_focus: bool,
    ) -> Result<(), FocusIssue> {
        check_target(self.target, cancelled, foreground_target, || {
            (!require_native_focus || !self.native_focus.is_null())
                && Self::focused_hwnd(self.target) == self.native_focus
        })
    }

    fn safe(&self, cancelled: &dyn Fn() -> bool) -> Result<bool, PlatformError> {
        Ok(focus_check(|| {
            self.check_target(cancelled, false)?;
            let current = self.element();
            compare_focus(
                self.initial.as_ref(),
                current.as_ref(),
                |initial, current| {
                    unsafe { self.automation.as_ref()?.CompareElements(initial, current) }
                        .ok()
                        .map(|same| same.as_bool())
                },
            )?;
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
        // Chromium can change its UIA element on key release without moving native focus.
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
    fn selection(&self) -> Result<Option<String>, PlatformError> {
        let Some(element) = self.initial.as_ref() else {
            return Ok(None);
        };
        if password_property(element) == Some(true) {
            return Err(PlatformError::SelectionProtected);
        }
        let pid = unsafe { element.CurrentProcessId() }.unwrap_or(0) as u32;
        if pid == 0 || (pid != self.target.pid && pid != target(self.native_focus).pid) {
            return Ok(None);
        }
        Ok(Self::selected_ranges(element))
    }
    fn selected_ranges(element: &IUIAutomationElement) -> Option<String> {
        unsafe {
            let pattern = element
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .ok()?;
            let ranges = pattern.GetSelection().ok()?;
            let mut texts = Vec::new();
            for i in 0..ranges.Length().ok()? {
                texts.push(ranges.GetElement(i).ok()?.GetText(-1).ok()?.to_string());
            }
            let text = texts.join("\n");
            (!text.trim().is_empty()).then_some(text)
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

pub fn acquire_selected_text(
    sample: SelectionSample,
    direct: bool,
    mode: SelectionTriggerMode,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<String>, PlatformError> {
    if cancelled() {
        selection_diag::record("acquire", "cancelled", sample.time);
        return Ok(None);
    }
    if !still_foreground(sample.target) || sample.target.pid == std::process::id() {
        selection_diag::record("acquire", "target_changed_or_self", sample.time);
        return Ok(None);
    }
    // Capture the sequence within the gesture deadline, before a slow UIA provider can delay us.
    let copied = if direct {
        let Some(seq) = clipboard::direct_sequence(sample, cancelled) else {
            return Ok(None);
        };
        Some(seq)
    } else {
        None
    };
    let init = selection_diag::Timer::start();
    init.finish("uia_init", "started");
    let _apartment = unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED)
            .ok()
            .ok()
            .map(|_| Apartment)
    };
    let automation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.ok();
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
        native_focus: Focus::focused_hwnd(sample.target),
    };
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
    if let Some(seq) = copied {
        let timer = selection_diag::Timer::start();
        let result = clipboard::direct(sample.target, seq, &|| focus.safe(cancelled));
        timer.finish("clipboard_direct", outcome(&result));
        return result;
    }
    if !focus.safe(cancelled)? {
        return Ok(None);
    }
    let timer = selection_diag::Timer::start();
    let selected = focus.selection();
    timer.finish("uia_selection", outcome(&selected));
    if let Some(text) = selected? {
        return Ok(focus.safe(cancelled)?.then_some(text));
    }
    let modifier_drag = mode == SelectionTriggerMode::HoldModifierDrag
        && matches!(sample.input, SelectionInput::Up { .. });
    let start = Instant::now();
    let release_timeout = if modifier_drag {
        Duration::from_secs(4)
    } else {
        Duration::from_millis(1200)
    };
    while conflicting_keys() {
        let skip = if cancelled() {
            Some("cancelled")
        } else if !still_foreground(sample.target) {
            Some("target_changed")
        } else if start.elapsed() >= release_timeout {
            Some("timeout")
        } else {
            None
        };
        if let Some(skip) = skip {
            selection_diag::record("conflicting_keys", skip, start);
            if modifier_drag && skip == "timeout" {
                return Err(PlatformError::SelectionKeysHeld);
            }
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(2));
    }
    selection_diag::record("conflicting_keys", "released", start);
    if modifier_drag {
        if !focus.refresh_after_release(cancelled)? {
            return Ok(None);
        }
        // The low-level mouse hook runs before the app commits the selection.
        // Some controls only expose the selected ranges once Ctrl is released.
        let timer = selection_diag::Timer::start();
        let selected = focus.selection();
        timer.finish("uia_selection_after_release", outcome(&selected));
        if let Some(text) = selected? {
            return Ok(focus.safe(cancelled)?.then_some(text));
        }
    }
    if !focus.safe(cancelled)? {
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
    use std::cell::Cell;

    const TARGET: SelectionTarget = SelectionTarget { window: 1, pid: 2 };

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
