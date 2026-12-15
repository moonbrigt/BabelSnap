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
    fn duplicate(
        fmt: u32,
        role: FormatRole,
        source: HGLOBAL,
        total: &mut usize,
    ) -> Result<Option<Self>> {
        // Only known markers may legitimately advertise no rendered bytes.
        if source.is_null() && role == FormatRole::Marker {
            return Ok(None);
        }
        if source.is_null() || unsafe { GlobalFlags(source) } == GMEM_INVALID_HANDLE {
            return Err(failed());
        }
        let size = unsafe { GlobalSize(source) };
        if size == 0 && role == FormatRole::Marker {
            return Ok(None);
        }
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
        Ok(Some(copy))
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

fn registered_name(fmt: u32) -> Option<String> {
    let mut name = [0; 256];
    let len = unsafe { GetClipboardFormatNameW(fmt, name.as_mut_ptr(), name.len() as i32) };
    (len > 0).then(|| String::from_utf16_lossy(&name[..len as usize]))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FormatRole {
    Payload,
    RichPayload,
    Metadata,
    Marker,
}

// None means the live owner cannot be reconstructed by copying its handles.
fn registered_role(name: &str) -> Option<FormatRole> {
    Some(match name.to_ascii_lowercase().as_str() {
        "dataobject" | "ole private data" => return None,
        "excludeclipboardcontentfrommonitorprocessing"
        | "canincludeinclipboardhistory"
        | "canuploadtocloudclipboard"
        | "clipboard viewer ignore"
        | "chromium web custom mime data format" => FormatRole::Marker,
        "preferred dropeffect"
        | "object descriptor"
        | "link source descriptor"
        | "embed source"
        | "embedded object"
        | "link source"
        | "ownerlink" => FormatRole::Metadata,
        "html format" | "rich text format" | "png" => FormatRole::RichPayload,
        _ => FormatRole::Payload,
    })
}

// Classify the complete offer without triggering delayed rendering. Every
// payload in the resulting plan must be duplicated or the copy is cancelled.
fn preflight(ids: &[u32], name: impl Fn(u32) -> Option<String>) -> Result<Vec<(u32, FormatRole)>> {
    let has_dib = ids.contains(&u32::from(CF_DIB)) || ids.contains(&u32::from(CF_DIBV5));
    let mut needs_rich_payload = false;
    let mut plan = Vec::with_capacity(ids.len());
    for &fmt in ids {
        let role = match u16::try_from(fmt).map_err(|_| failed())? {
            CF_BITMAP | CF_PALETTE if has_dib => continue,
            CF_ENHMETAFILE | CF_METAFILEPICT => {
                needs_rich_payload = true;
                continue;
            }
            CF_DIB | CF_DIBV5 => FormatRole::RichPayload,
            CF_LOCALE => FormatRole::Metadata,
            0xc000..=0xffff => {
                let Some(role) = registered_role(&name(fmt).ok_or_else(failed)?) else {
                    continue;
                };
                role
            }
            _ if is_hglobal_format(fmt) => FormatRole::Payload,
            _ => return Err(failed()),
        };
        plan.push((fmt, role));
    }
    if !ids.is_empty()
        && !plan.iter().any(|&(_, role)| {
            role == FormatRole::RichPayload || (!needs_rich_payload && role == FormatRole::Payload)
        })
    {
        return Err(failed());
    }
    Ok(plan)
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
        let start = Instant::now();
        let mut snapshot = Self::collect(offered, registered_name, |fmt| {
            if start.elapsed() >= Duration::from_millis(200) {
                return Err(failed());
            }
            Ok(unsafe { GetClipboardData(fmt) })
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
        name: impl Fn(u32) -> Option<String>,
        mut data: impl FnMut(u32) -> Result<HGLOBAL>,
    ) -> Result<Self> {
        // Count every offered ID before asking the owner to render anything.
        let mut ids = Vec::new();
        for item in offered {
            if ids.len() == FORMAT_COUNT_LIMIT {
                return Err(PlatformError::Unavailable(SELECTION_CLIPBOARD_TOO_LARGE));
            }
            ids.push(item?);
        }
        let plan = preflight(&ids, name)?;
        let mut formats = Vec::with_capacity(plan.len());
        let mut bytes = 0;
        for (fmt, role) in plan {
            if let Some(copy) = Format::duplicate(fmt, role, data(fmt)?, &mut bytes)? {
                formats.push(copy);
            }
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

    fn offered(ids: &[u16]) -> impl Iterator<Item = Result<u32>> {
        ids.iter().map(|&id| Ok(u32::from(id)))
    }

    #[test]
    fn exotic_or_metadata_only_clipboards_cannot_be_replaced() {
        let metadata = Format::allocate(0, 4).unwrap();
        for ids in [
            &[CF_ENHMETAFILE][..],
            &[CF_ENHMETAFILE, CF_METAFILEPICT],
            &[CF_BITMAP, CF_PALETTE],
            &[DATA_OBJECT, OLE_PRIVATE],
            &[CF_LOCALE],
            &[DATA_OBJECT, OLE_PRIVATE, CF_LOCALE],
            &[EXCLUDE, DROP_EFFECT, DELAYED],
            &[CF_ENHMETAFILE, HISTORY, SYNC],
            &[DELAYED],
        ] {
            let result = Snapshot::collect(offered(ids), mock_name, |fmt| match fmt as u16 {
                CF_LOCALE | EXCLUDE | DROP_EFFECT | HISTORY | SYNC => Ok(metadata.1),
                DELAYED => Ok(null_mut()),
                _ => panic!("requested an owner-dependent format"),
            });
            assert!(
                matches!(result, Err(PlatformError::Unavailable(_))),
                "{ids:?}"
            );
        }
    }

    #[test]
    fn invalid_offers_are_rejected_before_requesting_any_delayed_rendering() {
        for ids in [
            &[CF_UNICODETEXT, CF_OWNERDISPLAY][..],
            &[CF_UNICODETEXT, CF_PRIVATEFIRST],
            &[CF_UNICODETEXT, CF_BITMAP],
            &[PNG, CF_PALETTE],
            &[CF_BITMAP, HTML],
            &[CF_ENHMETAFILE, CF_UNICODETEXT],
            &[CF_UNICODETEXT, CF_METAFILEPICT],
            &[DATA_OBJECT, OLE_PRIVATE, DESCRIPTOR, CF_ENHMETAFILE],
        ] {
            let mut requests = 0;
            let result = Snapshot::collect(offered(ids), mock_name, |_| {
                requests += 1;
                Ok(null_mut())
            });
            assert!(result.is_err(), "{ids:?}");
            assert_eq!(requests, 0, "{ids:?}");
        }
        assert!(
            Snapshot::collect(offered(&[CF_TEXT, CUSTOM]), |_| None, |_| unreachable!()).is_err()
        );
    }

    #[test]
    fn ole_descriptors_are_not_standalone_payloads() {
        for name in [
            "Object Descriptor",
            "Link Source Descriptor",
            "Embed Source",
            "Embedded Object",
            "Link Source",
            "OwnerLink",
        ] {
            let result = Snapshot::collect(
                offered(&[CF_LOCALE, DESCRIPTOR]),
                |_| Some(name.into()),
                |_| panic!("no independent payload for {name}"),
            );
            assert!(result.is_err(), "{name}");
        }
    }

    #[test]
    fn registered_payloads_are_required_even_with_plain_text_available() {
        let text = Format::allocate(u32::from(CF_UNICODETEXT), 4).unwrap();
        let empty = Format::allocate(0, 0).unwrap();
        for id in [HTML, MIME_HTML, RTF, PNG, CUSTOM, DROP_EFFECT, DESCRIPTOR] {
            for missing in [null_mut(), empty.1] {
                let result = Snapshot::collect(offered(&[CF_UNICODETEXT, id]), mock_name, |fmt| {
                    Ok(if fmt == text.0 { text.1 } else { missing })
                });
                assert!(result.is_err(), "missing format {id:#x}");
            }
        }
    }

    #[test]
    fn missing_standard_data_or_enumeration_error_aborts_even_with_a_text_preview() {
        let text = Format::allocate(0, 4).unwrap();
        for id in [CF_DIB, CF_HDROP, CF_UNICODETEXT] {
            let result = Snapshot::collect(offered(&[CF_TEXT, id]), mock_name, |fmt| {
                Ok(if fmt == u32::from(CF_TEXT) {
                    text.1
                } else {
                    null_mut()
                })
            });
            assert!(result.is_err());
        }
        assert!(
            Snapshot::collect(
                [Ok(u32::from(CF_TEXT)), Err(failed())],
                mock_name,
                |_| unreachable!()
            )
            .is_err()
        );
    }

    #[test]
    fn empty_registered_markers_can_be_skipped_only_with_a_real_payload() {
        let marker = Format::allocate(u32::from(DELAYED), 0).unwrap();
        let text = Format::allocate(u32::from(CF_UNICODETEXT), 4).unwrap();
        for handle in [null_mut(), marker.1] {
            let data = |fmt| Ok(if fmt == text.0 { text.1 } else { handle });
            for id in [DELAYED, HISTORY, SYNC, EXCLUDE, CHROMIUM_MARKER] {
                for ids in [
                    [DATA_OBJECT, id, CF_UNICODETEXT],
                    [CF_UNICODETEXT, id, OLE_PRIVATE],
                ] {
                    let snapshot = Snapshot::collect(offered(&ids), mock_name, data).unwrap();
                    assert_eq!(snapshot.0.len(), 1);
                    assert_eq!(snapshot.0[0].0, text.0);
                }
                assert!(Snapshot::collect(offered(&[id]), mock_name, data).is_err());
            }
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

    // Local allocations and mock publication only. Never open the system clipboard.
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
        let mut snapshot = Snapshot::collect(offered(ids), mock_name, |fmt| {
            Ok(sources
                .iter()
                .find(|source| source.0 == fmt)
                .expect("must not request a GDI or live OLE handle")
                .1)
        })
        .unwrap();
        drop(sources);
        snapshot.exclude_history(|| u32::from(EXCLUDE)).unwrap();
        snapshot.exclude_history(|| u32::from(EXCLUDE)).unwrap();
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
    fn vector_views_require_a_preserved_rich_document_or_image() {
        for rich in [HTML, RTF, PNG, CF_DIB, CF_DIBV5] {
            round_trip(
                &[CF_ENHMETAFILE, CF_UNICODETEXT, rich, CF_METAFILEPICT],
                &[(CF_UNICODETEXT, b"A\0\0\0"), (rich, b"rich\0payload")],
            );
        }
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
                CF_ENHMETAFILE,
            ],
            &[
                (CF_UNICODETEXT, b"A\0B\0\0\0"),
                (CF_TEXT, b"AB\0"),
                (CF_OEMTEXT, b"AB\0"),
                (CF_DIB, b"\x28\0\0\0\x80\xff"),
                (RTF, b"{\\rtf1 AB}\0"),
                (PNG, b"\x89PNG\r\n\x1a\n"),
                (CUSTOM, b"\0\xff\0\xfe"),
            ],
        );
    }

    #[test]
    fn empty_clipboard_stays_empty_without_a_history_marker() {
        let empty = Cell::new(true);
        let mut snapshot = Snapshot::collect([], mock_name, |_| unreachable!()).unwrap();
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
        let many = (0..=FORMAT_COUNT_LIMIT).map(|_| Ok(u32::from(CF_BITMAP)));
        assert!(matches!(
            Snapshot::collect(many, mock_name, |_| unreachable!()),
            Err(PlatformError::Unavailable(SELECTION_CLIPBOARD_TOO_LARGE))
        ));
    }

    #[test]
    fn oversized_dib_or_aggregate_is_never_treated_as_an_optional_format() {
        let large = Format::allocate(0, FORMAT_LIMIT + 1).unwrap();
        let full = Format::allocate(0, FORMAT_LIMIT).unwrap();
        let text = Format::allocate(0, 4).unwrap();
        for (ids, image) in [
            (&[CF_TEXT, CF_BITMAP, CF_DIB][..], large.1),
            (&[CF_TEXT, 0xc103], large.1),
            (&[CF_TEXT, CF_DIB, CF_DIBV5], full.1),
        ] {
            let result = Snapshot::collect(offered(ids), mock_name, |fmt| {
                Ok(if fmt == u32::from(CF_TEXT) {
                    text.1
                } else {
                    image
                })
            });
            assert!(matches!(
                result,
                Err(PlatformError::Unavailable(SELECTION_CLIPBOARD_TOO_LARGE))
            ));
        }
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
