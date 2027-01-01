use super::selection_apps::{class_name, focused_hwnd};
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
type Attempt<T> = std::result::Result<T, &'static str>;

const SNAPSHOT_LIMIT: usize = 256 * 1024 * 1024;
const BACKUP_BUDGET: Duration = Duration::from_millis(500);
const COPY_WAIT: Duration = Duration::from_millis(320);
const POLL: Duration = Duration::from_millis(4);

fn failed() -> PlatformError {
    PlatformError::Unavailable("无法安全读取或恢复剪贴板")
}
struct Open;
impl Open {
    fn try_once(hwnd: HWND) -> Option<Self> {
        (unsafe { OpenClipboard(hwnd) } != 0).then(|| Self)
    }
    fn new(hwnd: HWND, current: &dyn Fn() -> bool) -> Result<Option<Self>> {
        let timer = selection_diag::Timer::start();
        let deadline = Instant::now() + COPY_WAIT;
        while current() {
            if let Some(open) = Self::try_once(hwnd) {
                return Ok(Some(open));
            }
            if Instant::now() >= deadline {
                timer.finish("clipboard_open", "busy_timeout");
                return Err(failed());
            }
            thread::sleep(POLL);
        }
        timer.finish("clipboard_open", "stale");
        Ok(None)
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
struct Format(u32, HGLOBAL, BackupFormat);
impl Format {
    fn allocate(fmt: u32, bytes: usize) -> Result<Self> {
        let data = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes) };
        if data.is_null() {
            Err(failed())
        } else {
            Ok(Self(fmt, data, BackupFormat::Data))
        }
    }

    // Only borrow the source handle while the clipboard is open. Duplicate all
    // bytes (including embedded NULs) before disturbing the original owner.
    fn duplicate(fmt: u32, source: HGLOBAL, remaining: &mut usize) -> Attempt<Self> {
        if source.is_null() {
            return Err("data_unavailable");
        }
        let size = unsafe { GlobalSize(source) };
        if size == 0 {
            return Err("empty_format");
        }
        if size > *remaining {
            return Err("snapshot_too_large");
        }
        let copy = Self::allocate(fmt, size).map_err(|_| "allocation_failed")?;
        unsafe {
            let src = GlobalLock(source);
            if src.is_null() {
                return Err("lock_failed");
            }
            let dst = GlobalLock(copy.1);
            if dst.is_null() {
                GlobalUnlock(source);
                return Err("lock_failed");
            }
            std::ptr::copy_nonoverlapping(src.cast::<u8>(), dst.cast::<u8>(), size);
            GlobalUnlock(copy.1);
            GlobalUnlock(source);
        }
        *remaining -= size;
        Ok(copy)
    }
}
impl Drop for Format {
    fn drop(&mut self) {
        if !self.1.is_null() {
            unsafe {
                GlobalFree(self.1);
            }
        }
    }
}

fn registered_name(fmt: u32) -> Option<String> {
    let mut name = [0; 256];
    let len = unsafe { GetClipboardFormatNameW(fmt, name.as_mut_ptr(), name.len() as i32) };
    (len > 0).then(|| String::from_utf16_lossy(&name[..len as usize]))
}

// Request only known byte buffers. In particular, don't ask OLE owners to
// render private objects, or try to treat bitmap and metafile handles as bytes.
enum BackupFormat {
    Data,
    Metadata,
}

fn backup_format(fmt: u32, name: &impl Fn(u32) -> Option<String>) -> Option<BackupFormat> {
    use BackupFormat::{Data, Metadata};
    match u16::try_from(fmt).ok()? {
        CF_LOCALE => Some(Metadata),
        CF_UNICODETEXT | CF_TEXT | CF_OEMTEXT | CF_HDROP | CF_DIB | CF_DIBV5 | CF_TIFF
        | CF_SYLK | CF_DIF | CF_RIFF | CF_WAVE | CF_DSPTEXT => Some(Data),
        0xc000..=0xffff => match name(fmt)?.to_ascii_lowercase().as_str() {
            "preferred dropeffect" => Some(Metadata),
            "html format"
            | "text/html"
            | "rich text format"
            | "rtf"
            | "text/rtf"
            | "png"
            | "image/png"
            | "jfif"
            | "uniformresourcelocatorw" => Some(Data),
            _ => None,
        },
        _ => None,
    }
}

struct Snapshot(Vec<Format>);
impl Snapshot {
    fn capture(_open: &Open, start: Instant) -> Attempt<Self> {
        let mut fmt = 0;
        let offered = std::iter::from_fn(|| unsafe {
            SetLastError(0);
            fmt = EnumClipboardFormats(fmt);
            if fmt != 0 {
                Some(Ok(fmt))
            } else {
                (GetLastError() != 0).then_some(Err("enumeration_failed"))
            }
        });
        Self::collect(
            offered,
            registered_name,
            |id| unsafe { GetClipboardData(id) },
            || start.elapsed(),
            || unsafe {
                RegisterClipboardFormatW(windows_sys::core::w!(
                    "ExcludeClipboardContentFromMonitorProcessing"
                ))
            },
        )
    }

    fn collect(
        offered: impl IntoIterator<Item = Attempt<u32>>,
        name: impl Fn(u32) -> Option<String>,
        mut data: impl FnMut(u32) -> HGLOBAL,
        elapsed: impl Fn() -> Duration,
        marker: impl FnOnce() -> u32,
    ) -> Attempt<Self> {
        let mut formats = Vec::new();
        let mut remaining = SNAPSHOT_LIMIT;
        let mut has_data = false;
        let mut missing = None;
        for item in offered {
            let fmt = item?;
            missing.get_or_insert("no_payload");
            let Some(kind) = backup_format(fmt, &name) else {
                continue;
            };
            // A slow delayed renderer must not invalidate an existing backup.
            if has_data && elapsed() >= BACKUP_BUDGET {
                break;
            }
            match Format::duplicate(fmt, data(fmt), &mut remaining) {
                Ok(mut copy) => {
                    has_data |= matches!(kind, BackupFormat::Data);
                    copy.2 = kind;
                    formats.push(copy);
                }
                Err(reason @ ("snapshot_too_large" | "allocation_failed")) => return Err(reason),
                Err(reason) => missing = Some(reason),
            }
        }
        // Don't restore a nonempty clipboard as empty or metadata alone.
        if has_data {
            let id = marker();
            if id == 0 {
                return Err("marker_registration_failed");
            }
            let mut marker =
                Format::allocate(id, size_of::<u32>()).map_err(|_| "allocation_failed")?;
            marker.2 = BackupFormat::Metadata;
            formats.push(marker);
        } else if let Some(reason) = missing {
            return Err(reason);
        }
        Ok(Self(formats))
    }

    fn restore(self, open: &Open) -> Result<()> {
        self.write(open).map_err(|_| failed())
    }

    fn write(self, _open: &Open) -> Attempt<()> {
        self.publish(
            || unsafe { EmptyClipboard() != 0 },
            |f| unsafe {
                if SetClipboardData(f.0, f.1).is_null() {
                    return false;
                }
                f.1 = null_mut(); // USER32 owns this allocation now.
                true
            },
        )
    }

    fn publish(
        mut self,
        empty: impl FnOnce() -> bool,
        mut set: impl FnMut(&mut Format) -> bool,
    ) -> Attempt<()> {
        if !empty() {
            return Err("empty_failed");
        }
        // SetClipboardData isn't transactional. Still publish every remaining
        // format on failure. Drop frees only the handles we didn't transfer.
        let mut restored = false;
        let mut failed = false;
        for format in &mut self.0 {
            if set(format) {
                restored |= matches!(format.2, BackupFormat::Data);
            } else {
                failed = true;
            }
        }
        match (failed, restored) {
            (false, _) => Ok(()),
            (true, true) => Err("partial"),
            (true, false) => Err("set_data_failed"),
        }
    }
}
pub fn sequence() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// For asynchronous OCR only. Check the sequence under the clipboard lock so another
/// application's copy cannot land between the comparison and EmptyClipboard.
/// Ok(false) means the user's clipboard has since changed and was left untouched.
pub fn write_clipboard_if_unchanged(expected: u32, text: &str) -> Result<bool> {
    if expected != sequence() {
        return Ok(false);
    }
    let owner = Owner::new()?;
    let words: Vec<_> = text.encode_utf16().chain([0]).collect();
    let bytes = std::mem::size_of_val(words.as_slice());
    let data = Format::allocate(u32::from(CF_UNICODETEXT), bytes)?;
    // Format owns this allocation until SetClipboardData transfers ownership to USER32.
    unsafe {
        let dst = GlobalLock(data.1);
        if dst.is_null() {
            return Err(failed());
        }
        std::ptr::copy_nonoverlapping(words.as_ptr(), dst.cast::<u16>(), words.len());
        GlobalUnlock(data.1);
    }
    let open = Open::try_once(owner.0).ok_or_else(failed)?;
    if expected != sequence() {
        return Ok(false);
    }
    Snapshot(vec![data]).restore(&open)?;
    Ok(true)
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

fn inject_copy(mut send: impl FnMut(&[INPUT]) -> u32) -> Result<bool> {
    let keys = [
        key(VK_CONTROL, false),
        key(VK_C, false),
        key(VK_C, true),
        key(VK_CONTROL, true),
    ];
    let sent = send(&keys);
    match sent {
        1 | 3 => {
            send(&keys[3..]);
        }
        2 => {
            send(&keys[2..]);
        }
        _ => {}
    }
    // A partial batch may have delivered C-down. Restore in that case, but
    // never translate. With only Ctrl-down, no copy can belong to this batch.
    match sent {
        4 => Ok(true),
        2 | 3 => Ok(false),
        _ => Err(PlatformError::Unavailable(crate::SELECTION_COPY_MISSED)),
    }
}

fn copy_words(_open: &Open) -> Attempt<Vec<u16>> {
    unsafe {
        let data = GetClipboardData(u32::from(CF_UNICODETEXT));
        if data.is_null() {
            return Err("data_unavailable");
        }
        let n = GlobalSize(data) / 2;
        if n == 0 {
            return Err("empty_format");
        }
        if n > 8 * 1024 * 1024 {
            return Err("text_too_large");
        }
        let ptr = GlobalLock(data);
        if ptr.is_null() {
            return Err("lock_failed");
        }
        let words = std::slice::from_raw_parts(ptr.cast::<u16>(), n).to_vec();
        GlobalUnlock(data);
        Ok(words)
    }
}

fn decode_text(words: Vec<u16>) -> Option<String> {
    let end = words.iter().position(|&c| c == 0)?;
    String::from_utf16(&words[..end])
        .ok()
        .filter(|s| !s.trim().is_empty())
}

struct Copied<L> {
    sequence: u32,
    open: L,
    words: Vec<u16>,
}

enum CopyMode<'a> {
    Direct,
    Injected(&'a dyn Fn() -> bool),
}

// Don't hold the clipboard while waiting. A browser may first publish
// other formats, or still have the clipboard open when the sequence moves.
fn wait_text<L>(
    before: u32,
    deadline: Instant,
    current: &dyn Fn() -> bool,
    sequence: impl Fn() -> u32,
    mut open: impl FnMut() -> Option<L>,
    mut read: impl FnMut(&L) -> Attempt<Vec<u16>>,
    mode: CopyMode<'_>,
) -> Result<Option<Copied<L>>> {
    let stage = match mode {
        CopyMode::Direct => "clipboard_direct_sequence",
        CopyMode::Injected(_) => "clipboard_copy_sequence",
    };
    let timer = selection_diag::Timer::start();
    let mut reason = "timeout";
    let mut active = true;
    let mut first_open = None;
    loop {
        // Cancellation is sticky. Only an injected copy needs cleanup, and
        // only for the remainder of its original COPY_WAIT.
        active = active && current();
        if !active && (matches!(mode, CopyMode::Direct) || Instant::now() >= deadline) {
            break;
        }
        let seq = sequence();
        if seq != 0 && seq != before {
            reason = "busy_timeout";
            if let Some(lock) = open() {
                // A busy writer can still be publishing several formats.
                let expected = *first_open.get_or_insert(seq);
                let committed = sequence();
                if !active || !current() {
                    let CopyMode::Injected(from_target) = mode else {
                        break;
                    };
                    // Under the lock, reject another application's copy or
                    // a newer write that arrived while we were waiting.
                    if committed != expected || !from_target() {
                        break;
                    }
                    timer.finish(stage, "stale");
                    return Ok(Some(Copied {
                        sequence: committed,
                        open: lock,
                        words: Vec::new(),
                    }));
                }
                if committed != 0 && committed != before {
                    match read(&lock) {
                        Ok(words) if words.first() == Some(&0) => reason = "empty_format",
                        Ok(words) => {
                            timer.finish(stage, "changed");
                            return Ok(Some(Copied {
                                sequence: committed,
                                open: lock,
                                words,
                            }));
                        }
                        Err(error) => reason = error,
                    }
                }
            }
        }
        let now = Instant::now();
        if now >= deadline {
            if !active || !current() {
                break;
            }
            let failure = match reason {
                "timeout" => stage,
                "busy_timeout" => "clipboard_open",
                _ => "clipboard_read",
            };
            timer.finish(failure, reason);
            return Err(PlatformError::Unavailable(crate::SELECTION_COPY_MISSED));
        }
        thread::sleep(POLL.min(deadline - now));
    }
    timer.finish(stage, "stale");
    Ok(None)
}

fn skip<T>(stage: &'static str, reason: &'static str) -> Result<Option<T>> {
    selection_diag::Timer::start().finish(stage, reason);
    Ok(None)
}

pub(super) fn direct(
    sample: SelectionSample,
    current: &dyn Fn() -> bool,
) -> Result<Option<String>> {
    let deadline = sample.time + Duration::from_millis(350);
    if sample.clipboard_sequence == 0 {
        return skip("clipboard_direct_sequence", "missing_sequence");
    }
    if Instant::now() > deadline {
        return skip("clipboard_direct_sequence", "timeout");
    }
    let Some(copy) = wait_text(
        sample.clipboard_sequence,
        deadline,
        current,
        sequence,
        || Open::try_once(null_mut()),
        copy_words,
        CopyMode::Direct,
    )?
    else {
        return Ok(None);
    };
    if !current() {
        return skip("clipboard_direct_skip", "stale");
    }
    drop(copy.open);
    decode_selection(copy.words)
}

fn decode_selection(words: Vec<u16>) -> Result<Option<String>> {
    let timer = selection_diag::Timer::start();
    let text = decode_text(words);
    if text.is_none() {
        timer.finish("clipboard_read", "invalid_or_empty");
    }
    Ok(text)
}

fn complete_copy<L>(
    copy: Copied<L>,
    sequence: impl FnOnce() -> u32,
    restore: impl FnOnce(&L) -> Attempt<()>,
    current: impl FnOnce() -> bool,
) -> Result<Option<String>> {
    // Keep the same lock from GetClipboardData through EmptyClipboard.
    // Delayed rendering can advance the sequence even under this lock.
    let timer = selection_diag::Timer::start();
    if sequence() == copy.sequence {
        let result = restore(&copy.open);
        timer.finish("clipboard_restore", result.err().unwrap_or("ok"));
        if !matches!(result, Ok(()) | Err("partial")) {
            return Err(failed());
        }
    } else {
        timer.finish("clipboard_restore", "sequence_changed");
    }
    drop(copy.open);
    if !current() {
        return skip("clipboard_read", "stale");
    }
    decode_selection(copy.words)
}

fn backup(
    open: Open,
    current: &dyn Fn() -> bool,
    start: Instant,
) -> Result<Option<(Snapshot, u32)>> {
    if !current() {
        return skip("clipboard_backup", "stale");
    }
    let timer = selection_diag::Timer::start();
    let snapshot = Snapshot::capture(&open, start).map_err(|reason| {
        timer.finish("clipboard_backup", reason);
        if reason == "snapshot_too_large" {
            PlatformError::Unavailable(SELECTION_CLIPBOARD_TOO_LARGE)
        } else {
            failed()
        }
    })?;
    // Rendering the previous clipboard can itself advance its sequence.
    let before = sequence();
    drop(open);
    timer.finish("clipboard_backup", "ok");
    Ok(Some((snapshot, before)))
}

fn prepare_copy<S>(
    mut capture: impl FnMut() -> Result<Option<(S, u32)>>,
    blocked: impl Fn() -> Option<&'static str>,
    sequence: impl Fn() -> u32,
    elapsed: impl Fn() -> Duration,
) -> Result<Option<(S, u32)>> {
    // A writer can publish between CloseClipboard and SendInput. Retry only
    // the backup, never a key injection, and never reuse the old snapshot.
    let mut retried = false;
    loop {
        let Some((snapshot, before)) = capture()? else {
            return Ok(None);
        };
        if let Some(reason) = blocked() {
            return skip("clipboard_copy_skip", reason);
        }
        let now = sequence();
        let reason = if before == 0 || now == 0 {
            "missing_sequence"
        } else if now != before {
            "sequence_changed"
        } else {
            return Ok(Some((snapshot, before)));
        };
        drop(snapshot);
        if retried || elapsed() >= BACKUP_BUDGET - POLL {
            return skip("clipboard_copy_skip", reason);
        }
        thread::sleep(POLL);
        if elapsed() >= BACKUP_BUDGET {
            return skip("clipboard_copy_skip", reason);
        }
        if let Some(reason) = blocked() {
            return skip("clipboard_copy_skip", reason);
        }
        selection_diag::Timer::start().finish("clipboard_backup_retry", reason);
        retried = true;
    }
}

pub(super) fn copy(
    t: SelectionTarget,
    current: impl Fn() -> bool,
    started: impl FnOnce(Instant),
) -> Result<Option<String>> {
    let timer = selection_diag::Timer::start();
    let owner = Owner::new().inspect_err(|_| timer.finish("clipboard_owner", "create_failed"))?;
    let mut first_open = Open::new(owner.0, &current)?;
    if first_open.is_none() {
        return Ok(None);
    }
    let start = Instant::now();
    let capture = || {
        // The retry shares the backup budget and cannot start a new lock wait.
        let Some(open) = first_open.take().or_else(|| Open::try_once(owner.0)) else {
            return skip("clipboard_open", "busy");
        };
        backup(open, &current, start)
    };
    let blocked = || {
        if super::selection_text::conflicting_keys() {
            Some("keys_down")
        } else if super::selection_text::terminal_class(&class_name(focused_hwnd(t))) {
            Some("terminal")
        } else if !current() {
            Some("stale")
        } else {
            None
        }
    };
    let Some((snapshot, before)) = prepare_copy(capture, blocked, sequence, || start.elapsed())?
    else {
        return Ok(None);
    };

    let timer = selection_diag::Timer::start();
    let complete = inject_copy(|keys| unsafe {
        SendInput(keys.len() as u32, keys.as_ptr(), size_of::<INPUT>() as _)
    })
    .inspect_err(|_| timer.finish("clipboard_inject", "copy_missed"))?;
    timer.finish("clipboard_inject", if complete { "ok" } else { "partial" });
    let deadline = Instant::now() + COPY_WAIT;
    started(deadline);
    let Some(copy) = wait_text(
        before,
        deadline,
        &current,
        sequence,
        || Open::try_once(owner.0),
        copy_words,
        CopyMode::Injected(&|| {
            super::selection_apps::target(unsafe { GetClipboardOwner() }).pid == t.pid
        }),
    )?
    else {
        return Ok(None);
    };
    complete_copy(
        copy,
        sequence,
        |open| snapshot.write(open),
        || complete && current(),
    )
}

// Exercise the same key batch, sequence polling, read and restore without
// sending keyboard events or opening the system clipboard.
#[cfg(test)]
pub(super) fn simulated_copy() -> Result<Option<String>> {
    use std::cell::Cell;
    let content = Cell::new("original");
    let seq = Cell::new(41);
    let Some((snapshot, before)) = prepare_copy(
        || {
            let saved = (content.get(), seq.get());
            if seq.get() == 41 {
                content.set("newer");
                seq.set(42);
            }
            Ok(Some(saved))
        },
        || None,
        || seq.get(),
        || Duration::ZERO,
    )?
    else {
        return Ok(None);
    };
    assert!(inject_copy(|keys| {
        assert_eq!(keys.len(), 4);
        assert_eq!(unsafe { keys[1].Anonymous.ki.wVk }, VK_C);
        seq.set(43);
        4
    })?);
    let copy = wait_text(
        before,
        Instant::now() + COPY_WAIT,
        &|| true,
        || seq.get(),
        || Some(()),
        |_| {
            if seq.get() == 43 {
                seq.set(45);
                content.set("tweet");
                return Err("data_unavailable");
            }
            Ok(content.get().encode_utf16().chain([0]).collect())
        },
        CopyMode::Injected(&|| true),
    )?
    .unwrap();
    let result = complete_copy(
        copy,
        || seq.get(),
        |_| {
            content.set(snapshot);
            Ok(())
        },
        || true,
    )?;
    assert_eq!(content.get(), "newer");
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn stable_sequence_does_not_repeat_backup() {
        let mut attempts = 0;
        let saved = prepare_copy(
            || {
                attempts += 1;
                Ok(Some(("original", 41)))
            },
            || None,
            || 41,
            || Duration::ZERO,
        )
        .unwrap();
        assert_eq!(saved, Some(("original", 41)));
        assert_eq!(attempts, 1);
    }

    #[test]
    fn changed_before_injection_requires_a_fresh_snapshot_and_sequence() {
        for original in [0, 41] {
            let mut snapshots = [("old", original), ("latest", 42)].into_iter();
            let prepared =
                prepare_copy(|| Ok(snapshots.next()), || None, || 42, || Duration::ZERO).unwrap();
            assert_eq!(prepared, Some(("latest", 42)));
        }
    }

    #[test]
    fn failed_recapture_never_reuses_the_original_backup() {
        for failure in [Ok(None), Err(failed())] {
            let mut captures = [Ok(Some(("original", 1))), failure].into_iter();
            let saved = prepare_copy(
                || captures.next().unwrap(),
                || None,
                || 2,
                || Duration::ZERO,
            );
            assert!(!matches!(saved, Ok(Some(_))));
            assert_eq!(captures.len(), 0);
        }
    }

    #[test]
    fn exhausted_backup_budget_never_reopens_the_clipboard() {
        for initial in [BACKUP_BUDGET - POLL, Duration::ZERO] {
            let elapsed = Cell::new(initial);
            let mut captures = 0;
            let saved = prepare_copy(
                || {
                    captures += 1;
                    Ok(Some(((), 1)))
                },
                || None,
                || 2,
                || elapsed.replace(BACKUP_BUDGET),
            )
            .unwrap();
            assert!(saved.is_none());
            assert_eq!(captures, 1);
        }
    }

    #[test]
    fn unstable_or_missing_sequence_stops_after_one_retry() {
        for (before, after) in [(41, 42), (0, 0), (41, 0)] {
            let mut captures = 0;
            let prepared = prepare_copy(
                || {
                    captures += 1;
                    assert!(captures <= 2);
                    Ok(Some(((), before)))
                },
                || None,
                || after,
                || Duration::ZERO,
            )
            .unwrap();
            assert_eq!(captures, 2);
            assert!(prepared.is_none());
        }
    }

    #[test]
    fn backup_retry_rechecks_target_keys_and_cancellation() {
        for reason in ["stale", "keys_down", "terminal"] {
            let captures = Cell::new(0);
            let prepared = prepare_copy(
                || {
                    captures.set(captures.get() + 1);
                    Ok(Some(((), captures.get())))
                },
                || (captures.get() == 2).then_some(reason),
                || 2,
                || Duration::ZERO,
            )
            .unwrap();
            assert_eq!(captures.get(), 2);
            assert!(prepared.is_none());
        }
    }

    #[test]
    fn decode_only_terminated_nonempty_utf16_after_unlocking() {
        assert_eq!(decode_text(vec![65, 0, 66]).as_deref(), Some("A"));
        for words in [vec![65], vec![32, 0], vec![0xd800, 0], vec![0]] {
            assert_eq!(decode_text(words), None);
        }
    }

    #[test]
    fn busy_writer_can_finish_several_updates_before_read() {
        let seq = Cell::new(11);
        let mut opens = 0;
        let copy = wait_text(
            10,
            Instant::now() + COPY_WAIT,
            &|| true,
            || seq.get(),
            || {
                opens += 1;
                seq.set(seq.get() + 1);
                (opens == 2).then_some(())
            },
            |_| Ok(vec![65, 0]),
            CopyMode::Injected(&|| true),
        )
        .unwrap()
        .unwrap();
        assert_eq!(copy.sequence, 13);
        assert_eq!(
            complete_copy(copy, || 13, |_| Ok(()), || true)
                .unwrap()
                .as_deref(),
            Some("A")
        );
    }

    #[test]
    fn unchanged_or_cancelled_request_does_not_open_clipboard() {
        for (current, seq) in [(true, 10), (false, 11)] {
            let result = wait_text(
                10,
                Instant::now(),
                &|| current,
                || seq,
                || -> Option<()> { panic!("unexpected open") },
                |_| unreachable!(),
                CopyMode::Direct,
            );
            if current {
                assert!(matches!(
                    result,
                    Err(PlatformError::Unavailable(crate::SELECTION_COPY_MISSED))
                ));
            } else {
                assert!(result.unwrap().is_none());
            }
        }
    }

    #[test]
    fn cancelled_injected_copy_restores_pending_write_without_returning_text() {
        let content = Cell::new("original");
        let snapshot = content.get();
        let current = Cell::new(true);
        let seq = Cell::new(10);
        assert!(inject_copy(|_| 4).unwrap());
        let copy = wait_text(
            10,
            Instant::now() + COPY_WAIT,
            &|| current.get(),
            || {
                if !current.replace(false) && seq.get() == 10 {
                    content.set("selection");
                    seq.set(11);
                }
                seq.get()
            },
            || {
                // The target still holds the clipboard for a second format.
                if seq.get() == 11 {
                    seq.set(12);
                    return None;
                }
                Some(())
            },
            |_| panic!("cancelled selection must not be read"),
            CopyMode::Injected(&|| true),
        )
        .unwrap()
        .expect("pending copy must still be restored");
        let result = complete_copy(
            copy,
            || seq.get(),
            |_| {
                assert_eq!(content.replace(snapshot), "selection");
                Ok(())
            },
            || current.get(),
        );
        assert!(matches!(result, Ok(None)));
        assert_eq!(content.get(), "original");
    }

    #[test]
    fn cancelled_injected_copy_leaves_unrelated_or_superseding_writes_alone() {
        for (from_target, committed) in [(false, 11), (true, 12)] {
            let seq = Cell::new(11);
            let copy = wait_text(
                10,
                Instant::now() + COPY_WAIT,
                &|| false,
                || seq.get(),
                || {
                    seq.set(committed);
                    Some(())
                },
                |_| unreachable!(),
                CopyMode::Injected(&|| from_target),
            )
            .unwrap();
            assert!(copy.is_none());
        }
    }

    #[test]
    fn restore_only_the_sequence_read_even_if_request_has_since_been_cancelled() {
        for (seq, current, restore) in [
            (3, true, true),
            (3, false, true),
            (4, true, false),
            (4, false, false),
        ] {
            let restored = Cell::new(false);
            let copy = Copied {
                sequence: 3,
                open: (),
                words: vec![65, 0],
            };
            let result = complete_copy(
                copy,
                || seq,
                |_| {
                    restored.set(true);
                    Ok(())
                },
                || current,
            )
            .unwrap();
            assert_eq!(restored.get(), restore);
            assert_eq!(result.as_deref(), current.then_some("A"));
        }
    }

    const DATA_OBJECT: u16 = 0xc001;
    const OLE_PRIVATE: u16 = 0xc002;
    const HTML: u16 = 0xc003;
    const DROP_EFFECT: u16 = 0xc004;
    const EXCLUDE: u16 = 0xc005;
    const DELAYED: u16 = 0xc006;
    const HISTORY: u16 = 0xc007;
    const SYNC: u16 = 0xc008;
    const DESCRIPTOR: u16 = 0xc009;
    const MIME_HTML: u16 = 0xc00a;
    const CHROMIUM_MARKER: u16 = 0xc00b;
    const RTF: u16 = 0xc102;
    const PNG: u16 = 0xc103;
    const CUSTOM: u16 = 0xc104;

    fn mock_name(fmt: u32) -> Option<String> {
        Some(
            match fmt as u16 {
                DATA_OBJECT => "DataObject",
                OLE_PRIVATE => "Ole Private Data",
                HTML => "HTML Format",
                MIME_HTML => "text/html",
                DESCRIPTOR => "Object Descriptor",
                DELAYED => "Clipboard Viewer Ignore",
                CHROMIUM_MARKER => "Chromium Web Custom MIME Data Format",
                RTF => "Rich Text Format",
                PNG => "PNG",
                DROP_EFFECT => "Preferred DropEffect",
                HISTORY => "CanIncludeInClipboardHistory",
                SYNC => "CanUploadToCloudClipboard",
                EXCLUDE => "ExcludeClipboardContentFromMonitorProcessing",
                _ => "Other registered data",
            }
            .into(),
        )
    }

    fn offered(ids: &[u16]) -> impl Iterator<Item = Attempt<u32>> {
        ids.iter().map(|&id| Ok(u32::from(id)))
    }

    fn round_trip(ids: &[u16], entries: &[(u16, &[u8])]) {
        let sources: Vec<_> = entries
            .iter()
            .map(|&(id, bytes)| {
                let source = Format::allocate(u32::from(id), bytes.len()).unwrap();
                unsafe {
                    let dst = GlobalLock(source.1);
                    assert!(!dst.is_null());
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast(), bytes.len());
                    GlobalUnlock(source.1);
                }
                source
            })
            .collect();
        let snapshot = Snapshot::collect(
            offered(ids),
            mock_name,
            |fmt| {
                if fmt == u32::from(MIME_HTML) {
                    return null_mut(); // unreadable auxiliary representation
                }
                sources
                    .iter()
                    .find(|source| source.0 == fmt)
                    .expect("must not request a GDI, OLE or unknown format")
                    .1
            },
            || Duration::from_millis(222),
            || u32::from(EXCLUDE),
        )
        .unwrap();
        drop(sources);
        let empty = Cell::new(false);
        let mut expected = entries.iter().copied().chain([(EXCLUDE, &[0u8; 4][..])]);
        snapshot
            .publish(
                || {
                    empty.set(true);
                    true
                },
                |format| {
                    assert!(empty.get());
                    let (id, bytes) = expected.next().unwrap();
                    assert_eq!(format.0, u32::from(id));
                    unsafe {
                        assert!(GlobalSize(format.1) >= bytes.len());
                        let src = GlobalLock(format.1);
                        assert!(!src.is_null());
                        assert_eq!(
                            std::slice::from_raw_parts(src.cast::<u8>(), bytes.len()),
                            bytes
                        );
                        GlobalUnlock(format.1);
                    }
                    true
                },
            )
            .unwrap();
        assert!(expected.next().is_none());
    }

    #[test]
    fn web_copy_restores_unicode_locale_and_html_without_live_ole_handles() {
        round_trip(
            &[DATA_OBJECT, CF_UNICODETEXT, CF_LOCALE, HTML, OLE_PRIVATE],
            &[
                (CF_UNICODETEXT, b"A\0B\0\0\0"),
                (CF_LOCALE, b"\x09\x04\0\0"),
                (HTML, b"<b>AB</b>\0"),
            ],
        );
    }

    #[test]
    fn screenshots_restore_both_dibs_in_either_bitmap_order() {
        let entries: &[(u16, &[u8])] = &[
            (CF_DIB, b"\x28\0\0\0\x80\xff"),
            (CF_DIBV5, b"\x7c\0\0\0\xfe"),
        ];
        round_trip(
            &[CF_BITMAP, CF_DIB, CF_DIBV5, DATA_OBJECT, OLE_PRIVATE],
            entries,
        );
        round_trip(
            &[
                CF_PALETTE,
                CF_DIB,
                CF_BITMAP,
                CF_DIBV5,
                CF_METAFILEPICT,
                CF_ENHMETAFILE,
            ],
            entries,
        );
        round_trip(&[CF_DIBV5, CF_BITMAP, CF_PALETTE], &entries[1..]);
    }

    #[test]
    fn explorer_copy_restores_paths_and_drop_effect() {
        round_trip(
            &[DATA_OBJECT, CF_HDROP, DROP_EFFECT, OLE_PRIVATE],
            &[
                (CF_HDROP, b"\x14\0\0\0a\0\0\0b\0\0\0\0\0"),
                (DROP_EFFECT, b"\x01\0\0\0"),
            ],
        );
    }

    #[test]
    fn explorer_cut_restores_move_intent_with_the_file_list() {
        round_trip(
            &[CF_HDROP, DROP_EFFECT],
            &[
                (CF_HDROP, b"\x14\0\0\0a\0\0\0\0\0"),
                (DROP_EFFECT, &2u32.to_le_bytes()),
            ],
        );
    }

    #[test]
    fn snapshot_round_trips_ordered_binary_payloads_without_the_system_clipboard() {
        round_trip(
            &[
                CF_UNICODETEXT,
                CF_TEXT,
                CF_OEMTEXT,
                CF_BITMAP,
                CF_DIB,
                RTF,
                PNG,
                CUSTOM,
                MIME_HTML,
                CHROMIUM_MARKER,
                EXCLUDE,
                CF_ENHMETAFILE,
            ],
            &[
                (CF_UNICODETEXT, b"A\0B\0\0\0"),
                (CF_TEXT, b"AB\0"),
                (CF_OEMTEXT, b"AB\0"),
                (CF_DIB, b"\x28\0\0\0\x80\xff"),
                (RTF, b"{\\rtf1 AB}\0"),
                (PNG, b"\x89PNG\r\n\x1a\n"),
            ],
        );
    }

    #[test]
    fn soft_budget_keeps_slow_first_image_and_stops_further_rendering() {
        let source = Format::allocate(CF_DIB.into(), 8).unwrap();
        let saved = Snapshot::collect(
            offered(&[CF_DIB, PNG]),
            mock_name,
            |fmt| {
                assert_eq!(fmt, u32::from(CF_DIB));
                source.1
            },
            || BACKUP_BUDGET,
            || u32::from(EXCLUDE),
        )
        .unwrap();
        assert_eq!(saved.0.len(), 2);
    }

    #[test]
    fn empty_clipboard_needs_no_history_marker() {
        let saved = Snapshot::collect(
            offered(&[]),
            mock_name,
            |_| unreachable!(),
            || Duration::ZERO,
            || unreachable!(),
        )
        .unwrap();
        assert!(saved.0.is_empty());
    }

    #[test]
    fn metadata_alone_cannot_replace_an_unreadable_payload() {
        let metadata = Format::allocate(CF_LOCALE.into(), 4).unwrap();
        let saved = Snapshot::collect(
            offered(&[CF_LOCALE, CF_UNICODETEXT, OLE_PRIVATE]),
            mock_name,
            |id| {
                if id == u32::from(CF_LOCALE) {
                    metadata.1
                } else {
                    null_mut()
                }
            },
            || BACKUP_BUDGET,
            || unreachable!(),
        );
        assert!(matches!(saved, Err("data_unavailable")));
    }

    #[test]
    fn huge_buffers_are_rejected_before_allocation() {
        const { assert!(SNAPSHOT_LIMIT >= 2 * 3840 * 2160 * 4 + 32 * 1024 * 1024) };
        let source = Format::allocate(CF_DIB.into(), 16).unwrap();
        let mut left = 8;
        assert!(matches!(
            Format::duplicate(CF_DIB.into(), source.1, &mut left),
            Err("snapshot_too_large")
        ));
        assert_eq!(left, 8);
    }

    #[test]
    fn auxiliary_restore_failure_does_not_discard_text_or_skip_the_marker() {
        for text_restored in [true, false] {
            let mut marker = Format::allocate(EXCLUDE.into(), 4).unwrap();
            marker.2 = BackupFormat::Metadata;
            let snapshot = Snapshot(vec![
                Format::allocate(CF_UNICODETEXT.into(), 4).unwrap(),
                Format::allocate(HTML.into(), 4).unwrap(),
                marker,
            ]);
            let mut attempted = Vec::new();
            let result = complete_copy(
                Copied {
                    sequence: 42,
                    open: (),
                    words: vec![65, 0],
                },
                || 42,
                |_| {
                    snapshot.publish(
                        || true,
                        |f| {
                            attempted.push(f.0 as u16);
                            match f.0 as u16 {
                                CF_UNICODETEXT => text_restored,
                                EXCLUDE => true,
                                _ => false,
                            }
                        },
                    )
                },
                || true,
            );
            assert_eq!(attempted, [CF_UNICODETEXT, HTML, EXCLUDE]);
            if text_restored {
                assert_eq!(result.unwrap().as_deref(), Some("A"));
            } else {
                assert!(result.is_err());
            }
        }
    }

    #[test]
    fn uipi_and_ctrl_only_injection_never_claim_a_later_copy() {
        for sent in 0..=4 {
            let mut batches = Vec::new();
            let result = inject_copy(|keys| {
                assert!(keys.iter().all(|key| unsafe { key.Anonymous.ki.time == 0 }));
                batches.push(keys.len());
                if batches.len() == 1 {
                    sent
                } else {
                    keys.len() as u32
                }
            });
            assert_eq!(
                batches,
                match sent {
                    1 | 3 => vec![4, 1],
                    2 => vec![4, 2],
                    _ => vec![4],
                }
            );
            match sent {
                0 | 1 => assert!(matches!(
                    result,
                    Err(PlatformError::Unavailable(crate::SELECTION_COPY_MISSED))
                )),
                2 | 3 => assert!(!result.unwrap()),
                _ => assert!(result.unwrap()),
            }
        }
    }
}
