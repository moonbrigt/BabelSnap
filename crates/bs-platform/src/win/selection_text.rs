use super::{
    selection_apps::{still_foreground, target},
    selection_clipboard as clipboard,
};
use crate::{
    PlatformError, SELECTION_CLIPBOARD_TOO_LARGE, SelectionSample, SelectionTarget, selection_diag,
};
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
    fn safe(&self) -> Result<bool, PlatformError> {
        if !still_foreground(self.target) || Self::focused_hwnd(self.target) != self.native_focus {
            return Ok(false);
        }
        let current = self.element();
        if let Some(initial) = &self.initial
            && !current.as_ref().is_some_and(|e| {
                self.automation.as_ref().is_some_and(|uia| {
                    unsafe { uia.CompareElements(initial, e) }.is_ok_and(|v| v.as_bool())
                })
            })
        {
            return Ok(false);
        }
        let uia = current.as_ref().and_then(password_property);
        let native = Self::editable_password(self.native_focus);
        if !is_focus_password_safe(uia, native) {
            return Err(PlatformError::SelectionProtected);
        }
        Ok(still_foreground(self.target) && Self::focused_hwnd(self.target) == self.native_focus)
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
    let safe = || {
        let check = selection_diag::Timer::start();
        if cancelled() {
            check.finish("focus_check", "cancelled");
            return Ok(false);
        }
        let result = focus.safe().map(|safe| safe && !cancelled());
        check.finish(
            "focus_check",
            match &result {
                Ok(true) => "allowed",
                Ok(false) => "target_changed_or_cancelled",
                Err(_) => "protected",
            },
        );
        result
    };
    if let Some(seq) = copied {
        let timer = selection_diag::Timer::start();
        let result = clipboard::direct(sample.target, seq, &safe);
        timer.finish("clipboard_direct", outcome(&result));
        return result;
    }
    if !safe()? {
        return Ok(None);
    }
    let timer = selection_diag::Timer::start();
    let selected = focus.selection();
    timer.finish("uia_selection", outcome(&selected));
    if let Some(text) = selected? {
        return Ok(safe()?.then_some(text));
    }
    let start = Instant::now();
    while conflicting_keys() {
        let skip = if start.elapsed() >= Duration::from_millis(1200) {
            Some("timeout")
        } else if cancelled() {
            Some("cancelled")
        } else if !still_foreground(sample.target) {
            Some("target_changed")
        } else {
            None
        };
        if let Some(skip) = skip {
            selection_diag::record("conflicting_keys", skip, start);
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(8));
    }
    selection_diag::record("conflicting_keys", "released", start);
    if !safe()? {
        return Ok(None);
    }
    let timer = selection_diag::Timer::start();
    let result = clipboard::copy(sample.target, &safe);
    timer.finish("clipboard_copy", outcome(&result));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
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
