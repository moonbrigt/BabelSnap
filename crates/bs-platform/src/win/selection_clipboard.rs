use super::selection_apps::{still_foreground, target};
use crate::{
    PlatformError, SELECTION_CLIPBOARD_TOO_LARGE, SelectionSample, SelectionTarget, selection_diag,
};
use std::{
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{DataExchange::*, Memory::*, Ole::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
type Result<T> = std::result::Result<T, PlatformError>;
const SNAPSHOT_LIMIT: usize = 32 * 1024 * 1024;
const GMEM_INVALID_HANDLE: u32 = 0x8000;

fn failed() -> PlatformError {
    PlatformError::Unavailable("无法安全读取或恢复剪贴板")
}
struct Open;
impl Open {
    fn try_once(hwnd: HWND) -> Option<Self> {
        (unsafe { OpenClipboard(hwnd) } != 0).then(|| Self)
    }
    fn new(hwnd: HWND) -> Result<Self> {
        Self::retry(hwnd, 40)
    }
    fn retry(hwnd: HWND, attempts: usize) -> Result<Self> {
        for _ in 0..attempts {
            if let Some(open) = Self::try_once(hwnd) {
                return Ok(open);
            }
            thread::sleep(Duration::from_millis(5));
        }
        Err(failed())
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}
struct Owner(HWND);
impl Owner {
    fn new() -> Result<Self> {
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                windows_sys::core::w!("STATIC"),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        if hwnd.is_null() {
            Err(failed())
        } else {
            Ok(Self(hwnd))
        }
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}
struct Format(u32, HGLOBAL);
impl Drop for Format {
    fn drop(&mut self) {
        if !self.1.is_null() {
            unsafe {
                GlobalFree(self.1);
            }
        }
    }
}
fn is_hglobal_format(fmt: u32) -> bool {
    matches!(
        u16::try_from(fmt).ok(),
        Some(CF_TEXT | CF_OEMTEXT | CF_DIB | CF_UNICODETEXT | CF_HDROP | CF_LOCALE | CF_DIBV5)
            | Some(0xC000..=0xFFFF)
    )
}

fn is_ole_bookkeeping(fmt: u32) -> bool {
    if fmt < 0xC000 {
        return false;
    }
    let mut name = [0; 256];
    let len = unsafe { GetClipboardFormatNameW(fmt, name.as_mut_ptr(), name.len() as i32) };
    // These formats describe the live OLE data object and its formats, including handles
    // owned by the source. The rendered payloads have independent format IDs.
    matches!(
        String::from_utf16_lossy(&name[..len as usize])
            .to_ascii_lowercase()
            .as_str(),
        "dataobject" | "ole private data"
    )
}

struct Snapshot(Vec<Format>);
impl Snapshot {
    fn capture(_open: &Open) -> Result<Self> {
        unsafe {
            let mut formats = Vec::new();
            let mut bytes = 0usize;
            let mut fmt = 0;
            loop {
                SetLastError(0);
                fmt = EnumClipboardFormats(fmt);
                if fmt == 0 {
                    return if GetLastError() == 0 {
                        Ok(Self(formats))
                    } else {
                        Err(failed())
                    };
                }
                if !is_hglobal_format(fmt) || is_ole_bookkeeping(fmt) {
                    continue;
                }
                let data = GetClipboardData(fmt);
                if data.is_null() || GlobalFlags(data) == GMEM_INVALID_HANDLE {
                    continue;
                }
                let size = GlobalSize(data);
                if size == 0 {
                    continue;
                }
                bytes = bytes.saturating_add(size);
                if bytes > SNAPSHOT_LIMIT {
                    return Err(PlatformError::Unavailable(SELECTION_CLIPBOARD_TOO_LARGE));
                }
                let duplicate = OleDuplicateData(data, fmt as u16, GMEM_MOVEABLE);
                if duplicate.is_null() {
                    return Err(failed());
                }
                formats.push(Format(fmt, duplicate));
            }
        }
    }
    fn restore(mut self, _open: &Open) -> Result<()> {
        unsafe {
            if EmptyClipboard() == 0 {
                return Err(failed());
            }
            let mut ok = true;
            for f in &mut self.0 {
                if SetClipboardData(f.0, f.1).is_null() {
                    ok = false
                } else {
                    f.1 = null_mut()
                }
            }
            if ok { Ok(()) } else { Err(failed()) }
        }
    }
}
fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}
fn owner_matches(_open: &Open, source: SelectionTarget) -> bool {
    source.pid != 0 && target(unsafe { GetClipboardOwner() }).pid == source.pid
}
fn read_text(_open: &Open) -> Option<String> {
    unsafe {
        let data = GetClipboardData(u32::from(CF_UNICODETEXT));
        if data.is_null() {
            return None;
        }
        let n = GlobalSize(data) / 2;
        if n == 0 || n > 8 * 1024 * 1024 {
            return None;
        }
        let ptr = GlobalLock(data);
        if ptr.is_null() {
            return None;
        }
        let wide = std::slice::from_raw_parts(ptr.cast::<u16>(), n);
        let text = wide
            .iter()
            .position(|&c| c == 0)
            .and_then(|end| String::from_utf16(&wide[..end]).ok());
        GlobalUnlock(data);
        text.filter(|s| !s.trim().is_empty())
    }
}
fn wait_change(
    owner: HWND,
    before: u32,
    deadline: Instant,
    stopped: impl Fn() -> Option<&'static str>,
) -> std::result::Result<(u32, Open), &'static str> {
    while Instant::now() < deadline {
        if let Some(reason) = stopped() {
            return Err(reason);
        }
        if let Some(open) = Open::try_once(owner) {
            // Observe the committed sequence. A writer can advance it several times
            // while publishing its text, HTML and other formats under one lock.
            let seq = sequence();
            if seq != 0 && seq != before {
                return Ok((seq, open));
            }
        }
        thread::sleep(Duration::from_millis(2));
    }
    Err("timeout")
}
pub(super) fn direct_sequence(
    sample: SelectionSample,
    cancelled: &dyn Fn() -> bool,
) -> Option<u32> {
    let timer = selection_diag::Timer::start();
    if sample.clipboard_sequence == 0 {
        timer.finish("clipboard_direct_sequence", "missing_sequence");
        return None;
    }
    let change = wait_change(
        null_mut(),
        sample.clipboard_sequence,
        sample.time + Duration::from_millis(350),
        || {
            if cancelled() {
                Some("cancelled")
            } else if !still_foreground(sample.target) {
                Some("target_changed")
            } else {
                None
            }
        },
    )
    .map(|(seq, _)| seq);
    timer.finish(
        "clipboard_direct_sequence",
        change.as_ref().map_or_else(|reason| *reason, |_| "changed"),
    );
    change.ok()
}
pub(super) fn direct(
    target: SelectionTarget,
    seq: u32,
    safe: &dyn Fn() -> Result<bool>,
) -> Result<Option<String>> {
    if !safe()? {
        return Ok(None);
    }
    let open = Open::new(null_mut())?;
    if sequence() != seq || !owner_matches(&open, target) || !safe()? {
        selection_diag::Timer::start()
            .finish("clipboard_direct_skip", "stale_or_unowned_or_unsafe");
        return Ok(None);
    }
    let text = read_text(&open);
    drop(open);
    if text.is_some() && !safe()? {
        return Ok(None);
    }
    Ok(text)
}
fn key(vk: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                ..Default::default()
            },
        },
    }
}
fn complete_copy(
    expected: u32,
    current: u32,
    source_owns_clipboard: bool,
    read: impl FnOnce() -> Result<Option<String>>,
    restore: impl FnOnce() -> Result<()>,
) -> Result<Option<String>> {
    if current != expected || !source_owns_clipboard {
        return Ok(None);
    }
    let text = read();
    restore()?;
    text
}

pub(super) fn copy(t: SelectionTarget, safe: &dyn Fn() -> Result<bool>) -> Result<Option<String>> {
    let owner = Owner::new()?;
    let (snapshot, before) = {
        let open = Open::new(owner.0)?;
        if !safe()? {
            return Ok(None);
        }
        (Snapshot::capture(&open)?, sequence())
    };
    if !safe()? || before == 0 || before != sequence() || super::selection_text::conflicting_keys()
    {
        selection_diag::Timer::start().finish(
            "clipboard_copy_skip",
            "unsafe_or_sequence_changed_or_keys_down",
        );
        return Ok(None);
    }
    let keys = [
        key(VK_CONTROL, false),
        key(VK_C, false),
        key(VK_C, true),
        key(VK_CONTROL, true),
    ];
    let sent = unsafe { SendInput(4, keys.as_ptr(), size_of::<INPUT>() as _) };
    if sent == 0 {
        return Err(failed());
    }
    if sent < 4 {
        let release = if sent == 2 { &keys[2..] } else { &keys[3..] };
        unsafe {
            SendInput(
                release.len() as _,
                release.as_ptr(),
                size_of::<INPUT>() as _,
            );
        }
    }
    // After injection, finish the transaction even if this request has been superseded.
    let wait = selection_diag::Timer::start();
    let (seq, open) = if let Ok(copy) = wait_change(
        owner.0,
        before,
        Instant::now() + Duration::from_millis(500),
        || None,
    ) {
        wait.finish("clipboard_copy_sequence", "changed");
        copy
    } else {
        let seq = sequence();
        if seq == 0 || seq == before {
            wait.finish("clipboard_copy_sequence", "timeout");
            return Ok(None);
        }
        // Give a busy clipboard time to unlock while keeping the observed sequence.
        wait.finish("clipboard_copy_sequence", "changed_while_busy");
        (seq, Open::retry(owner.0, 300)?)
    };
    let text = complete_copy(
        seq,
        sequence(),
        owner_matches(&open, t),
        || {
            if sent == 4 && safe()? {
                Ok(read_text(&open))
            } else {
                Ok(None)
            }
        },
        || snapshot.restore(&open),
    )?;
    drop(open);
    if text.is_some() && !safe()? {
        return Ok(None);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn snapshot_formats_include_rich_text_and_skip_non_hglobal_formats() {
        for fmt in [CF_UNICODETEXT, CF_HDROP, CF_DIBV5, 0xC000, 0xFFFF] {
            assert!(is_hglobal_format(u32::from(fmt)), "{fmt:#x}");
        }
        for fmt in [
            CF_BITMAP,
            CF_METAFILEPICT,
            CF_PALETTE,
            CF_ENHMETAFILE,
            0x0080,
            0xBFFF,
        ] {
            assert!(!is_hglobal_format(u32::from(fmt)), "{fmt:#x}");
        }
    }

    #[test]
    fn clipboard_restores_the_same_copy_even_when_reading_is_blocked() {
        for read in [
            Ok(Some("selection".into())),
            Ok(None),
            Err(PlatformError::SelectionProtected),
        ] {
            let restored = Cell::new(false);
            let expected = read.is_ok();
            let result = complete_copy(
                42,
                42,
                true,
                || read,
                || {
                    restored.set(true);
                    Ok(())
                },
            );
            assert!(restored.get());
            assert_eq!(result.is_ok(), expected);
        }
    }

    #[test]
    fn clipboard_preserves_newer_sequence_without_reading_or_restoring() {
        assert!(
            complete_copy(
                42,
                43,
                true,
                || panic!("read another copy"),
                || panic!("overwrote another copy")
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn clipboard_leaves_a_different_owners_copy_unread_and_untouched() {
        assert!(
            complete_copy(
                42,
                42,
                false,
                || panic!("read another process's clipboard text"),
                || panic!("overwrote another process's clipboard text")
            )
            .unwrap()
            .is_none()
        );
    }
}
