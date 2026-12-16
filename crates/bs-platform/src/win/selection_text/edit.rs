//! Classic EDIT does not always expose a UIA TextPattern. Its indices count
//! UTF-16 units. Never retrieve an entire document to translate a short range.
use super::{HWND, SelectionRead};
use std::{
    ops::Range,
    time::{Duration, Instant},
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use zeroize::Zeroizing;

// System messages below WM_USER are marshalled by USER32 across processes.
const EM_GETSEL: u32 = 0x00b0;
const EM_LINEINDEX: u32 = 0x00bb;
const EM_GETLINE: u32 = 0x00c4;
const EM_LINEFROMCHAR: u32 = 0x00c9;

fn message(hwnd: HWND, msg: u32, w: usize, l: isize) -> Option<usize> {
    let mut result = 0;
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            msg,
            w,
            l,
            SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
            60,
            &mut result,
        )
    };
    (ok != 0).then_some(result)
}

fn range(hwnd: HWND) -> Option<Range<usize>> {
    // The packed return value is truncated for offsets above 65535.
    let (mut start, mut end) = (u32::MAX, u32::MAX);
    message(
        hwnd,
        EM_GETSEL,
        (&raw mut start) as usize,
        (&raw mut end) as isize,
    )?;
    (start <= end && end != u32::MAX).then_some(start as usize..end as usize)
}

fn text(hwnd: HWND, selection: Range<usize>, current: &dyn Fn() -> bool) -> Option<String> {
    let start = Instant::now();
    let mut line = message(hwnd, EM_LINEFROMCHAR, selection.start, 0)?;
    let mut offset = message(hwnd, EM_LINEINDEX, line, 0)?;
    let mut units = Vec::new();
    let mut from = selection.start;
    while from < selection.end {
        // EM_GETLINE takes a WORD capacity and includes the line's prefix.
        // Limit the last read to the selected endpoint and erase the scratch
        // buffer on every exit, including a focus change or invalid reply.
        let cap = u16::try_from(selection.end.checked_sub(offset)?).ok()?;
        let mut buffer = Zeroizing::new(vec![0u16; usize::from(cap)]);
        *buffer.first_mut()? = cap;
        if start.elapsed() >= Duration::from_millis(80) || !current() {
            return None;
        }
        let n = message(hwnd, EM_GETLINE, line, buffer.as_mut_ptr() as isize)?;
        units.extend_from_slice(buffer.get(from.checked_sub(offset)?..n)?);
        let end = offset + n;
        if end == selection.end {
            break;
        }
        line = line.checked_add(1)?;
        let next = message(hwnd, EM_LINEINDEX, line, 0)?;
        if next <= offset || next > selection.end {
            return None;
        }
        match next.checked_sub(end)? {
            0 => {}                      // visual line wrap
            2 => units.extend([13, 10]), // EDIT hard line break
            _ => return None,            // ambiguous offset, never invent characters
        }
        offset = next;
        from = next;
    }
    String::from_utf16(&units).ok()
}

pub(super) fn read(hwnd: HWND, current: &dyn Fn() -> bool) -> SelectionRead {
    if !current() {
        return SelectionRead::Stale;
    }
    let Some(selected) = range(hwnd) else {
        return SelectionRead::Unavailable;
    };
    if selected.is_empty() {
        return SelectionRead::Empty;
    }
    let result = text(hwnd, selected.clone(), current);
    if !current() {
        return SelectionRead::Stale;
    }
    if range(hwnd).as_ref() != Some(&selected) {
        return SelectionRead::RangeChanged;
    }
    result.map_or(SelectionRead::Unavailable, SelectionRead::from_text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::core::w;

    #[test]
    fn native_edit_uses_only_the_selected_utf16_range_and_rechecks_focus() {
        let value = "prefix 你好🌐\r\nnext suffix";
        let source: Vec<u16> = value.encode_utf16().chain([0]).collect();
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                w!("EDIT"),
                source.as_ptr(),
                ES_MULTILINE as u32,
                0,
                0,
                600,
                120,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        assert!(!hwnd.is_null());
        let select = |start, end| message(hwnd, 0x00b1, start, end).unwrap();
        select(7, 11);
        assert_eq!(read(hwnd, &|| true), SelectionRead::Text("你好🌐".into()));
        select(7, 17);
        assert_eq!(
            read(hwnd, &|| true),
            SelectionRead::Text("你好🌐\r\nnext".into())
        );
        select(13, 17);
        assert_eq!(read(hwnd, &|| true), SelectionRead::Text("next".into()));
        select(7, 7);
        assert_eq!(read(hwnd, &|| true), SelectionRead::Empty);
        select(0, 6);
        assert_eq!(read(hwnd, &|| false), SelectionRead::Stale);
        let checks = std::cell::Cell::new(0);
        let changed = read(hwnd, &|| {
            checks.set(checks.get() + 1);
            if checks.get() == 3 {
                select(7, 11);
            }
            true
        });
        assert_eq!(changed, SelectionRead::RangeChanged);
        unsafe {
            DestroyWindow(hwnd);
        }
    }
}
