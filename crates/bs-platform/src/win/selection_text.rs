use super::{
    selection_apps::{app_info, focused_hwnd, foreground_target, still_foreground, target},
    selection_clipboard as clipboard,
};
use crate::{
    PlatformError, SELECTION_CLIPBOARD_TOO_LARGE, SelectionSample, SelectionTarget, selection_diag,
};
use bs_core::{SelectionTriggerMode, selection::SelectionInput};
use std::{
    cell::OnceCell,
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{E_UNEXPECTED, ERROR_TIMEOUT, S_OK},
        System::{
            Com::*,
            Variant::{VARIANT, VT_BOOL},
        },
        UI::Accessibility::*,
    },
    core::{HRESULT, IUnknown},
};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

#[cfg(test)]
mod cold_start;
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
    // An unsupported property must not become UIA's default false.
    let value =
        unsafe { element.GetCurrentPropertyValueEx(UIA_IsPasswordPropertyId, true) }.ok()?;
    variant_bool(&value)
}
fn variant_bool(value: &VARIANT) -> Option<bool> {
    if unsafe { value.Anonymous.Anonymous.vt } != VT_BOOL {
        return None;
    }
    bool::try_from(value).ok()
}
fn is_focus_password_safe(uia: Option<bool>, native: Option<bool>) -> bool {
    uia != Some(true) && native != Some(true)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusIssue {
    ForegroundChanged,
    NativeFocusChanged,
    UiaFocusMissing,
    UiaQueryFailed(HRESULT),
    UiaPasswordUnknown,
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
            Self::UiaFocusMissing | Self::UiaPasswordUnknown => "uia_focus_missing",
            Self::UiaQueryFailed(_) => "unavailable",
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
        Err(FocusIssue::Protected | FocusIssue::UiaPasswordUnknown) => {
            Err(PlatformError::SelectionProtected)
        }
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

// windows-rs maps a successful null COM interface to Error::empty() (S_OK).
// Only null, transient element loss and timeouts may be retried.
fn focused_result<E>(result: windows::core::Result<E>) -> Result<Option<E>, FocusIssue> {
    match result {
        Ok(element) => Ok(Some(element)),
        Err(error) => {
            let code = error.code();
            if code == S_OK
                || matches!(code.0 as u32, UIA_E_ELEMENTNOTAVAILABLE | UIA_E_TIMEOUT)
                || code == HRESULT::from_win32(ERROR_TIMEOUT.0)
            {
                Ok(None)
            } else {
                Err(FocusIssue::UiaQueryFailed(code))
            }
        }
    }
}

fn refresh_focus_after_release<E>(
    check_target: impl Fn() -> Result<(), FocusIssue>,
    native_password: impl Fn() -> Option<bool>,
    focused_element: impl Fn() -> Result<Option<(E, Option<bool>)>, FocusIssue>,
    verify: impl Fn(&E) -> Result<(), FocusIssue>,
    wait_to_retry: impl Fn() -> bool,
) -> Result<E, FocusIssue> {
    for attempt in 0..3 {
        if attempt > 0 && !wait_to_retry() {
            break;
        }
        check_target()?;
        let current = focused_element()?;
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
                Err(FocusIssue::UiaPasswordUnknown)
            };
        }
    }
    Err(FocusIssue::UiaFocusMissing)
}

// Only absence is recoverable. Never turn an unverified property, a comparison
// failure or a different element into permission to simulate a copy.
fn guarded_focus<E>(
    result: Result<E, FocusIssue>,
    check_missing: impl FnOnce() -> Result<Option<bool>, FocusIssue>,
) -> Result<Option<E>, FocusIssue> {
    match result {
        Err(FocusIssue::UiaFocusMissing) => match check_missing()? {
            Some(false) => Ok(None),
            Some(true) => Err(FocusIssue::Protected),
            None => Err(FocusIssue::UiaPasswordUnknown),
        },
        other => other.map(Some),
    }
}

// A document can host multiple virtual inputs under one HWND. Once an owner
// was observed, a missing GetFocusedElement must not erase that identity.
fn check_previous_owner(password: Option<bool>, has_focus: Option<bool>) -> Result<(), FocusIssue> {
    match (password, has_focus) {
        (Some(true), _) => Err(FocusIssue::Protected),
        (None, _) => Err(FocusIssue::UiaPasswordUnknown),
        (_, Some(false)) => Err(FocusIssue::UiaElementChanged),
        (_, None) => Err(FocusIssue::UiaFocusMissing),
        (Some(false), Some(true)) => Ok(()),
    }
}

const FOCUS_RETRY_WINDOW: Duration = Duration::from_millis(250);
const FOCUS_RETRY_DELAY: Duration = Duration::from_millis(100);

// Use provider timeouts even on the blocking acquisition worker. A stalled
// provider must not indefinitely hold the serial clipboard permit.
fn automation() -> windows::core::Result<IUIAutomation2> {
    unsafe {
        let client: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        client.SetConnectionTimeout(80)?;
        client.SetTransactionTimeout(80)?;
        Ok(client)
    }
}

// Chromium classes alone also match Electron editors and terminal hosts.
fn browser_content_window(process: &str, class: &str) -> bool {
    matches!(
        (process, class),
        (
            "chrome" | "msedge" | "chromium" | "brave" | "opera" | "vivaldi",
            "chrome_renderwidgethosthwnd" | "intermediate d3d window"
        ) | ("firefox", "mozillawindowclass")
    )
}

fn browser_content_control(
    control: UIA_CONTROLTYPE_ID,
    value: Option<bool>,
    text: Option<bool>,
    text_edit: Option<bool>,
) -> bool {
    // Any writable pattern vetoes copying, including on contenteditable groups.
    if [value, text, text_edit].contains(&Some(false)) {
        return false;
    }
    // A page with a search box can report Mixed for the entire document.
    // Only an explicit read-only ValuePattern authorizes a focused input.
    (control != UIA_EditControlTypeId && control != UIA_ComboBoxControlTypeId)
        || value == Some(true)
}

fn read_only_attribute(
    automation: &IUIAutomation2,
    value: &VARIANT,
    text_range: bool,
) -> windows::core::Result<Option<bool>> {
    if let Some(read_only) = variant_bool(value) {
        return Ok(Some(read_only));
    }
    // Only UIA's actual reserved values denote unsupported or mixed attributes.
    // A disconnected provider or malformed VARIANT is not evidence of either.
    if unsafe { automation.CheckNotSupported(value)? }.as_bool()
        || (text_range
            && IUnknown::try_from(value)? == unsafe { automation.ReservedMixedAttributeValue()? })
    {
        return Ok(None);
    }
    Err(E_UNEXPECTED.into())
}

fn browser_properties_safe(
    automation: &IUIAutomation2,
    element: &IUIAutomationElement,
) -> windows::core::Result<bool> {
    let available = |property| {
        let value = unsafe { element.GetCurrentPropertyValue(property)? };
        variant_bool(&value).ok_or_else(|| windows::core::Error::from_hresult(E_UNEXPECTED))
    };
    let range_read_only = |pattern: &IUIAutomationTextPattern| {
        let value = unsafe {
            pattern
                .DocumentRange()?
                .GetAttributeValue(UIA_IsReadOnlyAttributeId)?
        };
        read_only_attribute(automation, &value, true)
    };
    unsafe {
        let control = element.CurrentControlType()?;
        let value = element.GetCurrentPropertyValueEx(UIA_ValueIsReadOnlyPropertyId, true)?;
        let value = read_only_attribute(automation, &value, false)?;
        // Query availability separately so a failed pattern lookup is never
        // confused with a control that does not implement the pattern.
        let text = if available(UIA_IsTextPatternAvailablePropertyId)? {
            let pattern =
                element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)?;
            range_read_only(&pattern)?
        } else {
            None
        };
        let text_edit = if available(UIA_IsTextEditPatternAvailablePropertyId)? {
            let pattern = element
                .GetCurrentPatternAs::<IUIAutomationTextEditPattern>(UIA_TextEditPatternId)?;
            range_read_only(&pattern)?
        } else {
            None
        };
        Ok(browser_content_control(control, value, text, text_edit))
    }
}

fn safe_selection<E>(
    empty: bool,
    probe: impl Fn() -> Result<Option<E>, FocusIssue>,
    browser_safe: impl FnOnce(&E) -> windows::core::Result<bool>,
) -> Result<bool, PlatformError> {
    let Some(current) = focus_check(&probe)? else {
        return Ok(false);
    };
    if !empty {
        return Ok(true);
    }
    let Some(element) = current else {
        return Ok(false);
    };
    if !matches!(browser_safe(&element), Ok(true)) {
        return Ok(false);
    }
    // Script can move virtual focus under the same HWND during any UIA call.
    // Require a live element verified against the original owner again.
    Ok(matches!(focus_check(probe)?, Some(Some(_))))
}

fn native_password_from_char(class: &str, password: usize) -> Option<bool> {
    // A custom RichEdit-prefixed class can ignore EM_GETPASSWORDCHAR and
    // return zero. Only known controls can establish a negative result.
    if password != 0 {
        Some(true)
    } else if matches!(
        class,
        "edit" | "richedit" | "richedit20a" | "richedit20w" | "richedit50w"
    ) {
        Some(false)
    } else {
        None
    }
}

struct Focus {
    automation: IUIAutomation2,
    target: SelectionTarget,
    initial: OnceCell<IUIAutomationElement>,
    native_focus: HWND,
    source: SelectionSource,
}
impl Focus {
    fn element(&self) -> Result<Option<IUIAutomationElement>, FocusIssue> {
        focused_result(unsafe { self.automation.GetFocusedElement() })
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
            if SendMessageTimeoutW(
                hwnd,
                0x00d2,
                0,
                0,
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                60,
                &mut password,
            ) == 0
            {
                return None;
            }
            native_password_from_char(&class, password)
        }
    }
    fn owns_element(&self, element: &IUIAutomationElement) -> bool {
        let pid = unsafe { element.CurrentProcessId() }.unwrap_or(0) as u32;
        if pid == 0 || (pid != self.target.pid && pid != target(self.native_focus).pid) {
            return false;
        }
        // Virtual elements often have no HWND. When a handle is provided,
        // a matching process alone cannot distinguish two documents.
        let Ok(handle) = (unsafe { element.CurrentNativeWindowHandle() }) else {
            return false;
        };
        let hwnd = handle.0;
        hwnd.is_null()
            || (unsafe { GetAncestor(hwnd, GA_ROOT) } == self.target.window as HWND
                && (self.native_focus.is_null()
                    || hwnd == self.native_focus
                    || unsafe { IsChild(hwnd, self.native_focus) } != 0))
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

    fn verify_element(&self, current: &IUIAutomationElement) -> Result<(), FocusIssue> {
        if !self.owns_element(current) {
            return Err(FocusIssue::UiaElementChanged);
        }
        compare_focus(self.initial.get(), Some(current), |initial, current| {
            unsafe { self.automation.CompareElements(initial, current) }
                .ok()
                .map(|same| same.as_bool())
        })?;
        // Bind the first observable owner, even if it appears during copy.
        self.initial.get_or_init(|| current.clone());
        Ok(())
    }

    fn safe(&self, cancelled: &dyn Fn() -> bool, empty: bool) -> Result<bool, PlatformError> {
        let safe = safe_selection(
            empty,
            || self.probe(cancelled, false),
            |element| {
                let Some(app) = app_info(self.target) else {
                    return Ok(false);
                };
                if !browser_content_window(
                    &app.process_name.to_ascii_lowercase(),
                    &Self::class_name(self.native_focus),
                ) {
                    return Ok(false);
                }
                browser_properties_safe(&self.automation, element)
            },
        )?;
        Ok(safe && (!empty || self.check_target(cancelled, true).is_ok()))
    }

    fn probe(
        &self,
        cancelled: &dyn Fn() -> bool,
        after_release: bool,
    ) -> Result<Option<IUIAutomationElement>, FocusIssue> {
        self.check_target(cancelled, after_release)?;
        let native = Self::editable_password(self.native_focus);
        if native == Some(true) {
            return Err(FocusIssue::Protected);
        }
        let cold = self.initial.get().is_none() && native.is_none();
        let deadline = Instant::now() + FOCUS_RETRY_WINDOW;
        let result = refresh_focus_after_release(
            || self.check_target(cancelled, after_release),
            || Self::editable_password(self.native_focus),
            || {
                Ok(self.element()?.map(|element| {
                    let password = password_property(&element);
                    (element, password)
                }))
            },
            |element| self.verify_element(element),
            || {
                if !(cold || after_release) || Instant::now() + FOCUS_RETRY_DELAY >= deadline {
                    return false;
                }
                thread::sleep(FOCUS_RETRY_DELAY);
                Instant::now() < deadline
            },
        );
        guarded_focus(result, || {
            let password = if let Some(owner) = self.initial.get() {
                if self.source != SelectionSource::UiaOrCopy || !self.owns_element(owner) {
                    return Err(FocusIssue::UiaFocusMissing);
                }
                let password = password_property(owner);
                check_previous_owner(
                    password,
                    unsafe { owner.CurrentHasKeyboardFocus() }
                        .ok()
                        .map(|v| v.as_bool()),
                )?;
                password
            } else {
                Self::editable_password(self.native_focus)
            };
            self.check_target(cancelled, true)?;
            Ok(password)
        })
    }
    fn selection(
        &self,
        cancelled: &dyn Fn() -> bool,
        after_release: bool,
    ) -> Result<SelectionRead, PlatformError> {
        let Some(current) = focus_check(|| self.probe(cancelled, after_release))? else {
            return Ok(SelectionRead::Stale);
        };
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
        let Some(element) = current.as_ref() else {
            return Ok(SelectionRead::Unavailable);
        };
        if self.check_target(cancelled, false).is_err() {
            return Ok(SelectionRead::Stale);
        }
        let timer = selection_diag::Timer::start();
        let selected =
            Self::selected_ranges(element, &|| self.check_target(cancelled, false).is_ok())
                .unwrap_or(SelectionRead::Unavailable);
        timer.finish(
            if after_release {
                "uia_selection_after_release"
            } else {
                "uia_selection"
            },
            selected.status(),
        );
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
    let Ok(automation) = automation() else {
        init.finish("uia_init", "unavailable");
        return Ok(None);
    };
    init.finish("uia_init", "ready");
    let focus = Focus {
        automation,
        target: sample.target,
        initial: OnceCell::new(),
        native_focus,
        source,
    };
    let initial = selection_diag::Timer::start();
    initial.finish("uia_initial_focus", "started");
    let Some(element) = focus_check(|| focus.probe(cancelled, false))? else {
        return Ok(None);
    };
    initial.finish(
        "uia_initial_focus",
        if element.is_some() {
            "found"
        } else {
            "unavailable"
        },
    );
    if let Some(seq) = copied {
        let timer = selection_diag::Timer::start();
        let result = clipboard::direct(sample.target, seq, &|| focus.safe(cancelled, false));
        timer.finish("clipboard_direct", outcome(&result));
        return result;
    }
    let modifier_drag = mode == SelectionTriggerMode::HoldModifierDrag
        && matches!(sample.input, SelectionInput::Up { .. });
    acquire_with_fallback(
        source,
        modifier_drag,
        Focus::class_name(native_focus) == "edit",
        |after_release| focus.selection(cancelled, after_release),
        || wait_for_release(&focus, modifier_drag, cancelled, trace, waiting_for_ctrl),
        |empty| focus.safe(cancelled, empty),
        |safe| {
            if focus.check_target(cancelled, true).is_err() {
                return Ok(None);
            }
            let timer = selection_diag::Timer::start();
            let result = clipboard::copy(sample.target, safe);
            timer.finish("clipboard_copy", outcome(&result));
            result
        },
    )
}

fn acquire_with_fallback(
    source: SelectionSource,
    modifier_drag: bool,
    native_edit: bool,
    read: impl Fn(bool) -> Result<SelectionRead, PlatformError>,
    wait_for_release: impl FnOnce() -> Result<bool, PlatformError>,
    safe: impl Fn(bool) -> Result<bool, PlatformError>,
    copy: impl FnOnce(&dyn Fn() -> Result<bool, PlatformError>) -> Result<Option<String>, PlatformError>,
) -> Result<Option<String>, PlatformError> {
    let mut selected = read(false)?;
    let first_empty = selected == SelectionRead::Empty;
    if matches!(selected, SelectionRead::Unavailable)
        || (first_empty && modifier_drag && !native_edit)
    {
        if !wait_for_release()? {
            return Ok(None);
        }
        // The hook precedes the target's mouse-up. Retry after release, but
        // an empty browser TextPattern can still mean a cold accessibility tree.
        if modifier_drag {
            selected = read(true)?;
        }
    }
    match selected {
        SelectionRead::Text(text) => Ok(safe(false)?.then_some(text)),
        SelectionRead::Stale => Ok(None),
        SelectionRead::Empty if native_edit || !modifier_drag => Ok(None),
        _ if source != SelectionSource::UiaOrCopy => Ok(None),
        _ => {
            // A failed second lookup must not erase an earlier empty selection.
            let empty = first_empty || selected == SelectionRead::Empty;
            let check = || safe(empty);
            if !check()? {
                return Ok(None);
            }
            copy(&check)
        }
    }
}

fn wait_for_release(
    focus: &Focus,
    modifier_drag: bool,
    cancelled: &dyn Fn() -> bool,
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
                Ok((calls.get() == 2).then_some((2, Some(false))))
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
                || Ok(Some((2, Some(false)))),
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
                    Ok(None::<(i32, Option<bool>)>)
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
            (Some((2, None)), None, FocusIssue::UiaPasswordUnknown),
        ] {
            assert_eq!(
                refresh_focus_after_release(
                    || Ok(()),
                    || native,
                    || Ok(uia),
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
                        Ok(None::<(i32, Option<bool>)>)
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
