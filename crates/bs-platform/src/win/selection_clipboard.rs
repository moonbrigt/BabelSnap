use super::selection_apps::{still_foreground, target};
use crate::{
    PlatformError, SELECTION_CLIPBOARD_TOO_LARGE, SelectionSample, SelectionTarget, selection_diag,
};
use std::{
    ptr::{null, null_mut},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{DataExchange::*, Memory::*, Ole::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
type Result<T> = std::result::Result<T, PlatformError>;
const FORMAT_LIMIT: usize = 16 * 1024 * 1024;
const FORMAT_COUNT_LIMIT: usize = 128;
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
        Self::retry(hwnd, Duration::from_millis(200))
    }
    fn retry(hwnd: HWND, budget: Duration) -> Result<Self> {
        let deadline = Instant::now() + budget;
        while Instant::now() < deadline {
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
impl Format {
    fn allocate(fmt: u32, bytes: usize) -> Result<Self> {
        let data = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes) };
        if data.is_null() {
            Err(failed())
        } else {
            Ok(Self(fmt, data))
        }
    }

    // Only borrow the source handle while the clipboard is open. Duplicate all
    // bytes (including embedded NULs) before disturbing the original owner.
    fn duplicate(fmt: u32, source: HGLOBAL, total: &mut usize) -> Result<Self> {
        if source.is_null() || unsafe { GlobalFlags(source) } == GMEM_INVALID_HANDLE {
            return Err(failed());
        }
        let size = unsafe { GlobalSize(source) };
        reserve_bytes(total, size)?;
        let copy = Self::allocate(fmt, size)?;
        unsafe {
            let src = GlobalLock(source);
            if src.is_null() {
                return Err(failed());
            }
            let dst = GlobalLock(copy.1);
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(src.cast::<u8>(), dst.cast::<u8>(), size);
                GlobalUnlock(copy.1);
            }
            GlobalUnlock(source);
            if dst.is_null() {
                return Err(failed());
            }
        }
        Ok(copy)
    }
}

fn reserve_bytes(total: &mut usize, size: usize) -> Result<()> {
    if size == 0 {
        return Err(failed());
    }
    if size > FORMAT_LIMIT || size > SNAPSHOT_LIMIT.saturating_sub(*total) {
        return Err(PlatformError::Unavailable(SELECTION_CLIPBOARD_TOO_LARGE));
    }
    *total += size;
    Ok(())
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
fn is_hglobal_format(fmt: u32) -> bool {
    matches!(
        u16::try_from(fmt).ok(),
        Some(
            CF_TEXT
                | CF_OEMTEXT
                | CF_DIB
                | CF_UNICODETEXT
                | CF_HDROP
                | CF_LOCALE
                | CF_DIBV5
                | CF_SYLK
                | CF_DIF
                | CF_TIFF
                | CF_PENDATA
                | CF_RIFF
                | CF_WAVE
                | CF_DSPTEXT
                | CF_GDIOBJFIRST..=CF_GDIOBJLAST
        ) | Some(0xC000..=0xFFFF)
    )
}

fn requires_live_owner(fmt: u32) -> bool {
    if fmt < 0xC000 {
        return false;
    }
    let mut name = [0; 256];
    let len = unsafe { GetClipboardFormatNameW(fmt, name.as_mut_ptr(), name.len() as i32) };
    // A byte copy cannot recreate the source's OLE object or its private handles.
    // If the registered format cannot be identified, leave it untouched as well.
    len <= 0
        || matches!(
            String::from_utf16_lossy(&name[..len as usize])
                .to_ascii_lowercase()
                .as_str(),
            "dataobject" | "ole private data"
        )
}

struct Snapshot(Vec<Format>);
impl Snapshot {
    fn capture(_open: &Open) -> Result<Self> {
        let mut fmt = 0;
        let offered = std::iter::from_fn(|| unsafe {
            SetLastError(0);
            fmt = EnumClipboardFormats(fmt);
            if fmt != 0 {
                Some(Ok(fmt))
            } else {
                (GetLastError() != 0).then(|| Err(failed()))
            }
        });
        let mut bytes = 0usize;
        let start = Instant::now();
        let mut snapshot = Self::collect(offered, |fmt| unsafe {
            if start.elapsed() >= Duration::from_millis(200) || requires_live_owner(fmt) {
                return Ok(None);
            }
            Format::duplicate(fmt, GetClipboardData(fmt), &mut bytes).map(Some)
        })?;
        if start.elapsed() >= Duration::from_millis(200) {
            return Err(failed());
        }
        snapshot.exclude_history(|| unsafe {
            RegisterClipboardFormatW(windows_sys::core::w!(
                "ExcludeClipboardContentFromMonitorProcessing"
            ))
        })?;
        Ok(snapshot)
    }

    // Only mark our own restore, never a direct user copy or an OCR write.
    // Preallocate before SendInput and keep an originally empty clipboard empty.
    fn exclude_history(&mut self, register: impl FnOnce() -> u32) -> Result<()> {
        if !self.0.is_empty() {
            let marker = register();
            if marker == 0 {
                return Err(failed());
            }
            if !self.0.iter().any(|f| f.0 == marker) {
                self.0.push(Format::allocate(marker, size_of::<u32>())?);
            }
        }
        Ok(())
    }
    fn collect(
        offered: impl IntoIterator<Item = Result<u32>>,
        mut duplicate: impl FnMut(u32) -> Result<Option<Format>>,
    ) -> Result<Self> {
        let mut ids = Vec::new();
        let mut dib = false;
        for (index, item) in offered.into_iter().enumerate() {
            if index >= FORMAT_COUNT_LIMIT {
                return Err(PlatformError::Unavailable(SELECTION_CLIPBOARD_TOO_LARGE));
            }
            let fmt = item?;
            // USER32 lists synthesized bitmap views after the source DIB.
            // Never request a GDI conversion, or accept a bitmap-first payload.
            if dib && fmt == u32::from(CF_BITMAP) {
                continue;
            }
            dib |= fmt == u32::from(CF_DIB) || fmt == u32::from(CF_DIBV5);
            // A text preview does not make a mixed payload restorable. Refuse the
            // entire transaction before injecting Ctrl+C if any format is lost.
            if !is_hglobal_format(fmt) {
                return Err(failed());
            }
            ids.push(fmt);
        }
        // Restoring an empty snapshot clears the clipboard. Only do this if it
        // really was empty. CF_LOCALE alone cannot reconstruct the payload.
        if !ids.is_empty() && ids.iter().all(|&id| id == u32::from(CF_LOCALE)) {
            return Err(failed());
        }
        // Preflight the whole list before requesting any delayed rendering.
        let mut formats = Vec::with_capacity(ids.len());
        for fmt in ids {
            formats.push(duplicate(fmt)?.ok_or_else(failed)?);
        }
        Ok(Self(formats))
    }
    fn restore(self, _open: &Open) -> Result<()> {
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
    ) -> Result<()> {
        if !empty() {
            return Err(failed());
        }
        // SetClipboardData isn't transactional. Still publish every remaining
        // format on failure. Drop frees only the handles we didn't transfer.
        let mut ok = true;
        for format in &mut self.0 {
            ok &= set(format);
        }
        if ok { Ok(()) } else { Err(failed()) }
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

fn owner_matches(_open: &Open, source: SelectionTarget) -> bool {
    let owner = unsafe { GetClipboardOwner() };
    let frame = unsafe { GetAncestor(owner, GA_ROOT) };
    let visible = !frame.is_null() && unsafe { IsWindowVisible(frame) } != 0;
    owned_by_source(source, target(owner).pid, visible.then_some(frame as isize))
}

fn owned_by_source(source: SelectionTarget, pid: u32, visible_frame: Option<isize>) -> bool {
    // Hidden clipboard helpers are common. A visible sibling document, even
    // within the same process, is never a valid source for this gesture.
    source.pid != 0
        && source.pid == pid
        && visible_frame.is_none_or(|window| window == source.window)
}

// Observe competing physical copy shortcuts when the keyboard hook is active.
// Do not install a hook in modes which do not use one.
static USER_COPY: AtomicU64 = AtomicU64::new(0);
pub(super) fn user_copy() {
    USER_COPY.fetch_add(1, Ordering::SeqCst);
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
    if sequence() != seq || !owner_matches(&open, target) {
        return Ok(None);
    }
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
// Opening may have retried for long enough to outlive the request. Check
// eligibility under the lock before even enumerating a delayed format.
fn prepare_copy<L>(
    open: impl FnOnce() -> Result<L>,
    safe: impl FnOnce() -> Result<bool>,
    sequence: impl FnOnce() -> u32,
    capture: impl FnOnce(&L) -> Result<Snapshot>,
) -> Result<Option<(Snapshot, u32)>> {
    let lock = open()?;
    if !safe()? {
        return Ok(None);
    }
    let before = sequence();
    if before == 0 {
        return Ok(None);
    }
    Ok(Some((capture(&lock)?, before)))
}

fn complete_copy(
    before: u32,
    expected: u32,
    current: impl Fn() -> (u32, bool),
    foreground: impl Fn() -> bool,
    read: impl FnOnce() -> Result<Option<String>>,
    restore: impl FnOnce() -> Result<()>,
) -> Result<Option<String>> {
    if before == 0 || expected == 0 || expected == before || current() != (expected, true) {
        return Ok(None);
    }
    // Losing focus revokes permission to read, not responsibility for
    // restoring the clipboard while this exact copy is still current.
    let text = if foreground() { read() } else { Ok(None) };
    // A delayed renderer can change the sequence even under OpenClipboard.
    // Recheck immediately before EmptyClipboard, including on cancellation.
    if current() != (expected, true) {
        return Ok(None);
    }
    restore()?;
    text
}

pub(super) fn copy(t: SelectionTarget, safe: &dyn Fn() -> Result<bool>) -> Result<Option<String>> {
    let owner = Owner::new()?;
    let Some((snapshot, before)) =
        prepare_copy(|| Open::new(owner.0), safe, sequence, Snapshot::capture)?
    else {
        return Ok(None);
    };
    let user_copy = USER_COPY.load(Ordering::SeqCst);
    if !safe()? || super::selection_text::conflicting_keys() || before != sequence() {
        selection_diag::Timer::start().finish(
            "clipboard_copy_skip",
            "unsafe_or_sequence_changed_or_keys_down",
        );
        return Ok(None);
    }
    let complete = inject_copy(|keys| unsafe {
        SendInput(keys.len() as u32, keys.as_ptr(), size_of::<INPUT>() as _)
    })?;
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
            return Err(PlatformError::Unavailable(crate::SELECTION_COPY_MISSED));
        }
        // Give a busy clipboard time to unlock while keeping the observed sequence.
        wait.finish("clipboard_copy_sequence", "changed_while_busy");
        (seq, Open::retry(owner.0, Duration::from_millis(1500))?)
    };
    if USER_COPY.load(Ordering::SeqCst) != user_copy {
        return Err(PlatformError::Unavailable(crate::SELECTION_COPY_MISSED));
    }
    let text = complete_copy(
        before,
        seq,
        || (sequence(), owner_matches(&open, t)),
        || still_foreground(t),
        || {
            if complete && safe()? {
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
    fn a_vector_only_clipboard_cannot_be_replaced_by_a_selection_copy() {
        let offered = [CF_ENHMETAFILE, CF_METAFILEPICT].map(|fmt| Ok(u32::from(fmt)));
        let snapshot = Snapshot::collect(offered, |_| panic!("not an HGLOBAL"));
        assert!(snapshot.is_err());
        assert!(
            Snapshot::collect([], |_| panic!("empty"))
                .unwrap()
                .0
                .is_empty()
        );
        // A format can also be advertised by a delayed renderer but never materialize.
        let text = [Ok(u32::from(CF_UNICODETEXT))];
        assert!(Snapshot::collect(text, |_| Ok(None)).is_err());
        let fake = |fmt| Ok(Some(Format(fmt, null_mut())));
        assert!(Snapshot::collect([Ok(u32::from(CF_LOCALE))], fake).is_err());
        let text = [Ok(u32::from(CF_UNICODETEXT))];
        assert_eq!(Snapshot::collect(text, fake).unwrap().0.len(), 1);
    }

    #[test]
    fn a_text_preview_cannot_replace_an_incomplete_clipboard_snapshot() {
        for extra in [CF_ENHMETAFILE, CF_BITMAP, 0xC123] {
            let offered = [CF_UNICODETEXT, extra].map(|fmt| Ok(u32::from(fmt)));
            let snapshot = Snapshot::collect(offered, |fmt| {
                Ok((fmt == u32::from(CF_UNICODETEXT)).then_some(Format(fmt, null_mut())))
            });
            assert!(snapshot.is_err(), "missing clipboard format {extra:#x}");
        }
    }

    #[test]
    fn cancelled_while_opening_never_inspects_the_clipboard() {
        let active = Cell::new(true);
        let result = prepare_copy(
            || {
                active.set(false);
                Ok(())
            },
            || Ok(active.get()),
            || panic!("queried clipboard after cancellation"),
            |_| panic!("triggered delayed rendering after cancellation"),
        );
        assert!(result.unwrap().is_none());
        assert!(matches!(
            prepare_copy(
                || Ok(()),
                || Err(PlatformError::SelectionProtected),
                || panic!("queried protected clipboard"),
                |_| panic!("read protected clipboard"),
            ),
            Err(PlatformError::SelectionProtected)
        ));
    }

    #[test]
    fn foreground_switch_after_copy_restores_snapshot_without_reading_text() {
        let clipboard = Cell::new("original");
        let snapshot = clipboard.replace("temporary selection");
        let result = complete_copy(
            41,
            42,
            || (42, true),
            || false,
            || panic!("read from a background selection"),
            || {
                clipboard.set(snapshot);
                Ok(())
            },
        )
        .unwrap();
        assert!(result.is_none());
        assert_eq!(clipboard.get(), "original");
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
                41,
                42,
                || (42, true),
                || true,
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
                41,
                42,
                || (43, true),
                || true,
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
                41,
                42,
                || (42, false),
                || true,
                || panic!("read another process's clipboard text"),
                || panic!("overwrote another process's clipboard text")
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    fn snapshot_round_trips_ordered_binary_payloads_without_the_system_clipboard() {
        // Real local allocations, mock enumeration and publication. No OpenClipboard.
        let entries: &[(u16, &[u8])] = &[
            (CF_UNICODETEXT, b"A\0B\0\0\0"),
            (CF_TEXT, b"AB\0"),
            (CF_DIB, b"\x28\0\0\0\x80\xff"),
            (CF_BITMAP, b"synthetic"),
            (CF_DIBV5, b"\x7c\0\0\0\xfe"),
            (0xc101, b"<b>AB</b>\0"),
            (0xc102, b"{\\rtf1 AB}\0"),
            (0xc103, b"\x89PNG\r\n\x1a\n"),
            (CF_HDROP, b"\x14\0\0\0a\0\0\0b\0\0\0\0\0"),
            (0xc104, b"\0\xff\0\xfe"),
        ];
        let mut total = 0;
        let mut snapshot =
            Snapshot::collect(entries.iter().map(|(fmt, _)| Ok(u32::from(*fmt))), |fmt| {
                assert_ne!(fmt, u32::from(CF_BITMAP));
                let bytes = entries
                    .iter()
                    .find(|(id, _)| u32::from(*id) == fmt)
                    .unwrap()
                    .1;
                let source = Format::allocate(fmt, bytes.len())?;
                unsafe {
                    let dst = GlobalLock(source.1);
                    assert!(!dst.is_null());
                    std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast(), bytes.len());
                    GlobalUnlock(source.1);
                }
                Format::duplicate(fmt, source.1, &mut total).map(Some)
            })
            .unwrap();
        snapshot.exclude_history(|| 0xc105).unwrap();
        snapshot.exclude_history(|| 0xc105).unwrap();
        let empty = Cell::new(false);
        let mut expected = entries
            .iter()
            .copied()
            .filter(|(id, _)| *id != CF_BITMAP)
            .chain([(0xc105, &[0u8; 4][..])]);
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
        let mut snapshot = Snapshot::collect([], |_| unreachable!()).unwrap();
        snapshot
            .exclude_history(|| panic!("empty must stay empty"))
            .unwrap();
        assert!(
            snapshot
                .publish(|| empty.replace(false), |_| unreachable!())
                .is_ok()
        );
        assert!(!empty.get());
    }

    #[test]
    fn snapshot_limits_are_checked_before_allocating_or_injecting() {
        let mut total = 0;
        for size in [0, FORMAT_LIMIT + 1, usize::MAX] {
            assert!(reserve_bytes(&mut total, size).is_err());
            assert_eq!(total, 0);
        }
        reserve_bytes(&mut total, FORMAT_LIMIT).unwrap();
        reserve_bytes(&mut total, SNAPSHOT_LIMIT - FORMAT_LIMIT).unwrap();
        assert!(reserve_bytes(&mut total, 1).is_err());
        let many = (0..=FORMAT_COUNT_LIMIT).map(|n| Ok(0xc000 + n as u32));
        assert!(Snapshot::collect(many, |fmt| Ok(Some(Format(fmt, null_mut())))).is_err());
        let bitmap_first = [CF_BITMAP, CF_DIB].map(|id| Ok(u32::from(id)));
        assert!(Snapshot::collect(bitmap_first, |_| unreachable!()).is_err());
    }

    #[test]
    fn blocked_copy_and_late_render_never_publish_stale_text_or_overwrite_a_new_copy() {
        for (before, expected) in [(42, 42), (0, 42), (42, 0)] {
            assert!(
                complete_copy(
                    before,
                    expected,
                    || (expected, true),
                    || true,
                    || panic!("read pre-existing text"),
                    || panic!("restored without a copy")
                )
                .unwrap()
                .is_none()
            );
        }
        for replacement in [(43, true), (42, false)] {
            let current = Cell::new((42, true));
            assert!(
                complete_copy(
                    41,
                    42,
                    || current.get(),
                    || true,
                    || {
                        current.set(replacement);
                        Ok(Some("stale".into()))
                    },
                    || panic!("lost concurrent edit")
                )
                .unwrap()
                .is_none()
            );
        }
    }

    #[test]
    fn uipi_and_ctrl_only_injection_never_claim_a_later_copy() {
        for sent in 0..=4 {
            let mut batches = Vec::new();
            let result = inject_copy(|keys| {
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
        let source = SelectionTarget {
            window: 12,
            pid: 56,
        };
        assert!(owned_by_source(source, 56, Some(12)));
        assert!(owned_by_source(source, 56, None));
        assert!(!owned_by_source(source, 56, Some(13)));
        assert!(!owned_by_source(source, 57, None));
    }
}
