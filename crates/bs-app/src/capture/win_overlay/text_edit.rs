use super::*;
use crate::capture::{win_input, win_text};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};

unsafe extern "system" fn edit_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_SETFOCUS if !win_input::AnnotationFocus::update(hwnd, true) => {
                let owner = GetParent(hwnd);
                SetFocus(owner);
                PostMessageW(owner, EDIT_FOCUS_FAILED, 0, hwnd as isize);
                return 0;
            }
            WM_KILLFOCUS | WM_NCDESTROY => {
                win_input::AnnotationFocus::update(hwnd, false);
            }
            WM_IME_STARTCOMPOSITION => {
                SetPropW(hwnd, w!("BS.Composing"), 1usize as HANDLE);
            }
            WM_IME_ENDCOMPOSITION => {
                RemovePropW(hwnd, w!("BS.Composing"));
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, w, l)
    }
}
pub(super) fn edit_command(hwnd: HWND, key: u16) -> Option<bool> {
    if !unsafe { GetPropW(hwnd, w!("BS.Composing")) }.is_null() {
        return None;
    }
    match key {
        VK_RETURN if unsafe { GetKeyState(VK_CONTROL as i32) } < 0 => Some(true),
        VK_ESCAPE => Some(false),
        _ => None,
    }
}

impl Editor {
    pub(super) fn open_text(&mut self, hwnd: HWND) -> Result<()> {
        use windows_sys::Win32::UI::Controls::{EM_SETLIMITTEXT, EM_SETSEL};
        let content = &self
            .gesture
            .as_ref()
            .expect("text editor has a gesture")
            .content;
        let wide: Vec<_> = content
            .replace('\n', "\r\n")
            .encode_utf16()
            .chain([0])
            .collect();
        let child = unsafe {
            CreateWindowExW(
                0,
                w!("EDIT"),
                wide.as_ptr(),
                WS_CHILD | (ES_MULTILINE | ES_WANTRETURN | ES_AUTOVSCROLL) as u32,
                0,
                0,
                1,
                1,
                hwnd,
                null_mut(),
                null_mut(),
                null(),
            )
        };
        if child.is_null() {
            return Err("无法打开文字输入框".into());
        }
        self.edit = Some(NativeWindow(child));
        unsafe {
            SendMessageW(child, EM_SETLIMITTEXT, 0, 0);
            if SetWindowSubclass(child, Some(edit_proc), 1, 0) == 0 {
                return Err("无法初始化输入法".into());
            }
        }
        win_text::layout(self, true)?;
        unsafe {
            ShowWindow(child, SW_SHOW);
            SetFocus(child);
            let end = wide.len() - 1;
            SendMessageW(child, EM_SETSEL, end, end as isize);
        }
        Ok(())
    }
    fn commit_text(&mut self, child: HWND) -> Result<()> {
        // A click or Ctrl+Enter can precede the last posted EN_CHANGE.
        win_text::layout(self, false)?;
        let gesture = self.gesture.as_ref().ok_or("文字标注已结束")?;
        let text = win_text::text(child);
        if let Some(id) = self.editing_item {
            if text == gesture.content
                && self
                    .image
                    .document
                    .items()
                    .iter()
                    .any(|item| item.id == id && item.style == gesture.style)
            {
                return Ok(());
            }
            if text.trim().is_empty() {
                self.image.document.remove_item(id);
                self.selected = None;
                self.changed();
                return Ok(());
            }
        }
        if let Some(kind) = win_text::committed(
            child,
            gesture.points[0],
            self.text_raster_scale,
            self.existing_text,
        )? {
            let item = AnnotationItem {
                id: self.editing_item.unwrap_or(self.next_id),
                kind,
                style: gesture.style,
            };
            if self.editing_item.is_some() {
                if self.image.document.update_item(item) {
                    self.changed();
                }
            } else {
                if !self.image.document.push_gesture(item) {
                    return Err("无法保存文字标注".into());
                }
                self.next_id += 1;
                self.changed();
            }
        }
        Ok(())
    }
    pub(super) fn finish_text(&mut self, commit: bool) -> bool {
        let Some(child) = self.edit.as_ref().map(|edit| edit.0) else {
            return true;
        };
        if commit && let Err(error) = self.commit_text(child) {
            self.status = error;
            return false;
        }
        self.edit = None;
        self.font = None;
        self.pattern = None;
        self.edit_box = None;
        self.editing_item = None;
        self.existing_text = None;
        self.gesture = None;
        true
    }
}
