use super::{
    Mode,
    annotations::*,
    image::{SelectionImage, Source},
    native::*,
    overlay_jobs::ReadyText,
    painting::Canvas,
};
use crate::view_model::tr;
use bs_core::{AnnotationStyle, IntPoint, IntRect, ResizeHandle, apply_handle_drag};
use bs_platform::{
    CapturedFrame,
    diagnostics::{Stage, Trace},
};
use std::{
    ptr::{null, null_mut},
    sync::Arc,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    w,
};

pub use bs_capture::overlay_ui::Action;
use bs_capture::overlay_ui::{
    Button, EditHandle, Layout, Options, OverlayOp, SourceKind, handles, item_handles, px,
};
use bs_core::{AnnotationDocument, AnnotationItem, AnnotationKind, ArrowEndpoint};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
struct ItemDrag {
    start: IntPoint,
    original: AnnotationItem,
    handle: EditHandle,
    preview: AnnotationItem,
}
const EDIT_FOCUS_FAILED: u32 = WM_APP + 47;
const VERIFY_EXPOSURE: u32 = WM_APP + 48;
const RECHECK_EXPOSURE_TIMER: usize = 2;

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
            WM_SETFOCUS if !super::win_input::AnnotationFocus::update(hwnd, true) => {
                let owner = GetParent(hwnd);
                SetFocus(owner);
                PostMessageW(owner, EDIT_FOCUS_FAILED, 0, hwnd as isize);
                return 0;
            }
            WM_KILLFOCUS | WM_NCDESTROY => {
                super::win_input::AnnotationFocus::update(hwnd, false);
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
fn edit_command(hwnd: HWND, key: u16) -> Option<bool> {
    if !unsafe { GetPropW(hwnd, w!("BS.Composing")) }.is_null() {
        return None;
    }
    match key {
        VK_RETURN if unsafe { GetKeyState(VK_CONTROL as i32) } < 0 => Some(true),
        VK_ESCAPE => Some(false),
        _ => None,
    }
}
enum Hit<'a> {
    Toolbar(Option<Button>),
    Selection(ResizeHandle),
    Annotation(&'a AnnotationItem, EditHandle),
    Canvas,
}

enum Drag {
    Pending(IntPoint, Option<IntRect>),
    New(IntPoint),
    Resize(IntPoint, IntRect, ResizeHandle),
}
pub struct Editor {
    first_frame: Option<Trace>,
    early: Option<super::win_input::EarlyInput>,
    session_guard: Option<super::coordinator::SessionGuard>,
    bindings: crate::shortcuts::Bindings,
    mode: Mode,
    pub(super) english: bool,
    pressed: Option<Button>,
    revision: u64,
    action_source: Option<Arc<CapturedFrame>>,
    translated_cache: Option<(u64, CapturedFrame)>,
    showing_translated: bool,
    waiting: bool,
    translating: bool,
    pub status: String,
    pub offset_x: i32,
    pub image: SelectionImage,
    pub screen: IntRect,
    pub offset: i32,
    pub pointer: IntPoint,
    pub tool: Option<Tool>,
    pub style: AnnotationStyle,
    pub gesture: Option<Gesture>,
    pub next_id: u64,
    pub emoji: usize,
    pub selected: Option<u64>,
    item_drag: Option<ItemDrag>,
    pub edit_box: Option<IntRect>,
    editing_item: Option<u64>,
    notice_until: Option<std::time::Instant>,
    desktop: IntRect,
    candidates: Vec<IntRect>,
    pub crop_bounds: Option<IntRect>,
    drag: Option<Drag>,
    drag_origin: Option<IntRect>,
    pub(super) edit: Option<NativeWindow>,
    pub(super) existing_text: Option<super::win_text::TextLayout>,
    text_raster_scale: f32,
    pub(super) font: Option<super::win_text::GdiObject>,
    pub(super) pattern: Option<super::win_text::GdiObject>,
}
impl Editor {
    fn new(source: Source, desktop: IntRect, status: String) -> Self {
        let screen = IntRect::new(0, 0, desktop.width, desktop.height);
        let selected = if !matches!(source, Source::Desktop(_)) {
            source.bounds()
        } else {
            IntRect::default()
        };
        Self {
            first_frame: None,
            early: None,
            session_guard: None,
            bindings: Default::default(),
            mode: Mode::Normal,
            english: false,
            pressed: None,
            revision: 0,
            action_source: None,
            translated_cache: None,
            showing_translated: false,
            waiting: false,
            translating: false,
            image: SelectionImage {
                translated: None,
                source,
                rect: selected,
                document: Default::default(),
            },
            screen,
            desktop,
            candidates: Vec::new(),
            crop_bounds: None,
            offset: 0,
            pointer: bs_platform::cursor_position().map_or(IntPoint::default(), |p| {
                IntPoint::new(p.x - desktop.x, p.y - desktop.y)
            }),
            tool: None,
            style: AnnotationStyle {
                color: color(0),
                stroke_width: STROKES[1],
                font_size: 22.,
                ..Default::default()
            },
            gesture: None,
            drag: None,
            drag_origin: None,
            next_id: 1,
            emoji: 0,
            status,
            offset_x: 0,
            selected: None,
            item_drag: None,
            text_raster_scale: 1.,
            font: None,
            pattern: None,
            edit_box: None,
            editing_item: None,
            notice_until: None,
            edit: None,
            existing_text: None,
        }
    }

    pub fn local_selection(&self) -> IntRect {
        let r = self.image.rect;
        IntRect::new(r.x - self.offset_x, r.y - self.offset, r.width, r.height)
    }
    fn hover_region(&self) -> Option<IntRect> {
        if !self.image.rect.is_empty() {
            return None;
        }
        match self.drag {
            Some(Drag::Pending(_, candidate)) => candidate,
            None => self
                .candidates
                .iter()
                .copied()
                .find(|r| r.contains(self.pointer)),
            _ => None,
        }
    }
    pub fn preview_region(&self) -> IntRect {
        self.hover_region()
            .unwrap_or_else(|| self.local_selection())
    }
    pub fn screen_pointer(&self) -> IntPoint {
        IntPoint::new(
            self.pointer.x + self.desktop.x,
            self.pointer.y + self.desktop.y,
        )
    }
    pub fn dragging_selection(&self) -> bool {
        self.drag.is_some()
    }
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
            || (self.gesture.is_some() && self.edit.is_none())
            || self.item_drag.is_some()
    }
    pub fn pinned(&self) -> bool {
        matches!(self.image.source, Source::Pinned(_))
    }
    fn editing_image(&self) -> bool {
        !matches!(self.image.source, Source::Desktop(_))
    }
    fn point(&self) -> IntPoint {
        let b = self.image.source.bounds();
        IntPoint::new(
            (self.pointer.x + self.offset_x).clamp(0, b.width),
            (self.pointer.y + self.offset).clamp(0, b.height),
        )
    }
    fn anchor(&self) -> POINT {
        let r = self.local_selection();
        let p = if r.is_empty() || self.dragging_selection() {
            self.pointer
        } else {
            IntPoint::new(
                r.x + r.width / 2,
                (r.bottom() - 1).clamp(0, self.screen.height - 1),
            )
        };
        POINT {
            x: self.desktop.x + p.x,
            y: self.desktop.y + p.y,
        }
    }
    pub fn scale(&self) -> f32 {
        monitor_scale(self.anchor())
    }
    pub fn monitor(&self) -> IntRect {
        if self.pinned() {
            return self.screen;
        }
        let p = self.anchor();
        let r = monitor_bounds(IntRect::new(p.x, p.y, 1, 1), self.desktop);
        IntRect::new(
            r.x - self.desktop.x,
            r.y - self.desktop.y,
            r.width,
            r.height,
        )
    }
    pub fn toolbar(&self) -> Layout {
        if self.mode != Mode::Normal {
            return Layout::empty(self.english);
        }
        let mut layout = Layout::localized(
            self.local_selection(),
            self.monitor(),
            self.scale(),
            Options {
                source: match self.image.source {
                    Source::Desktop(_) => SourceKind::Desktop,
                    Source::Scroll(_) => SourceKind::Scroll,
                    Source::Pinned(_) => SourceKind::Pinned,
                },
                tool: self.tool,
                can_undo: self.image.document.can_undo(),
                marked: !self.image.document.items().is_empty(),
                filled: self.style.filled,
            },
            self.english,
        );
        layout.translation_state(
            self.translating,
            self.showing_translated,
            self.cached_translation().is_some(),
            self.waiting,
        );
        layout.shortcut_labels = Some(self.bindings.labels.clone());
        layout
    }
    fn changed(&mut self) {
        self.revision += 1;
        self.action_source = None;
        self.translated_cache = None;
        self.showing_translated = false;
        self.translating = false;
        self.waiting = false;
        self.status.clear();
    }
    fn action_frame(&mut self) -> Result<Arc<CapturedFrame>> {
        if let Some(translation) = self.visible_translation() {
            return Ok(Arc::new(translation.clone()));
        }
        // The OCR cache checks Arc identity. Reuse only within an unchanged session revision,
        // including retries after cancellation. Any edit or selection change drops this Arc.
        if let Some(frame) = &self.action_source {
            return Ok(frame.clone());
        }
        let frame = Arc::new(self.image.materialize()?);
        self.action_source = Some(frame.clone());
        Ok(frame)
    }
    fn cached_translation(&self) -> Option<&CapturedFrame> {
        self.translated_cache
            .as_ref()
            .filter(|(revision, _)| *revision == self.revision)
            .map(|(_, frame)| frame)
    }
    pub fn visible_translation(&self) -> Option<&CapturedFrame> {
        self.cached_translation().filter(|_| {
            self.showing_translated
                && self
                    .drag_origin
                    .is_none_or(|origin| origin == self.image.rect)
        })
    }
    fn cache_translation(&mut self, frame: CapturedFrame) {
        self.translated_cache = Some((self.revision, frame));
        self.set_translation_visible(true);
        self.translating = false;
        self.status.clear();
    }
    fn toggle_cached_translation(&mut self) -> bool {
        if self.cached_translation().is_none() {
            return false;
        }
        self.set_translation_visible(!self.showing_translated);
        true
    }
    fn set_translation_visible(&mut self, visible: bool) {
        self.showing_translated = visible;
        self.tool = None;
        self.selected = None;
    }
    fn export_visible(
        &mut self,
        action: Action,
        text: Option<ReadyText>,
        export: &mut impl FnMut(Action, &mut SelectionImage, Option<ReadyText>) -> Result<Export>,
    ) -> Result<Export> {
        let visible = self.visible_translation().is_some();
        if visible || (action == Action::Pin && self.cached_translation().is_some()) {
            self.image.translated = self
                .translated_cache
                .take()
                .map(|(_, frame)| (frame, visible));
        }
        let result = export(action, &mut self.image, text);
        if !matches!(result, Ok(Export::Done))
            && let Some((frame, _)) = self.image.translated.take()
        {
            self.translated_cache = Some((self.revision, frame));
        }
        result
    }
    pub fn preview_doc(&self) -> AnnotationDocument {
        let (dx, dy) = self.selection_move_offset();
        let mut doc = if dx == 0 && dy == 0 {
            self.text_backdrop()
        } else {
            self.image.document.offset_copy(dx, dy)
        };
        if let Some(g) = &self.gesture
            && self.edit.is_none()
        {
            doc.push_gesture(self.gesture_item(g));
        }
        if let Some(d) = &self.item_drag {
            doc.update_item(d.preview.clone());
        }
        doc
    }
    fn selection_move_offset(&self) -> (i32, i32) {
        if let Some(Drag::Resize(_, origin, ResizeHandle::Move)) = self.drag {
            return (self.image.rect.x - origin.x, self.image.rect.y - origin.y);
        }
        (0, 0)
    }

    fn gesture_item(&self, gesture: &Gesture) -> AnnotationItem {
        let mut item = gesture.item(self.next_id);
        item.limit_raster_size(self.text_raster_scale);
        item
    }

    pub(super) fn text_backdrop(&self) -> AnnotationDocument {
        let mut doc = self.image.document.offset_copy(0, 0);
        if let Some(id) = self.editing_item {
            doc.remove_item(id);
        }
        doc
    }
    fn editable_items(&self) -> &[AnnotationItem] {
        if self.showing_translated || self.translating || self.waiting {
            return &[];
        }
        self.image.document.items()
    }
    pub(super) fn crop_handle_bands(&self, scale: f32) -> [IntRect; 2] {
        let r = self.local_selection();
        let radius = px(6., scale);
        [r.y, r.bottom()].map(|y| IntRect::new(r.x, y - radius, r.width, 2 * radius + 1))
    }
    fn selection_handle(&self, p: IntPoint) -> Option<ResizeHandle> {
        let r = self.image.rect;
        if self.crop_bounds.is_some() {
            let scale = self.scale();
            let radius = px(6., scale);
            let local = IntPoint::new(p.x - self.offset_x, p.y - self.offset);
            return self
                .crop_handle_bands(scale)
                .into_iter()
                .zip([ResizeHandle::Top, ResizeHandle::Bottom])
                .filter(|(band, _)| band.contains(local))
                .min_by_key(|(band, _)| local.y.abs_diff(band.y + radius))
                .map(|(_, handle)| handle);
        }
        if !self.pinned() && !r.is_empty() {
            let radius = px(6., self.scale()) as u32;
            return handles(r)
                .into_iter()
                .find(|(pt, _)| pt.x.abs_diff(p.x) <= radius && pt.y.abs_diff(p.y) <= radius)
                .map(|(_, h)| h);
        }
        None
    }
    fn hit(&self) -> Hit<'_> {
        let layout = self.toolbar();
        if !self.dragging() && layout.contains(self.pointer) {
            return Hit::Toolbar(layout.hit(self.pointer).map(|cell| cell.button));
        }
        let point = self.point();
        let selection = self.selection_handle(point);
        if self.crop_bounds.is_some()
            && let Some(handle) = selection
        {
            return Hit::Selection(handle);
        }
        let items = self.editable_items();
        let scale = self.scale();
        if let Some((item, handle)) = selected_annotation_handle(items, self.selected, point, scale)
        {
            return Hit::Annotation(item, handle);
        }
        if let Some(handle) = selection {
            return Hit::Selection(handle);
        }
        let region = self.image.rect;
        if let Some((item, handle)) = annotation_target(items, point, region, scale) {
            return Hit::Annotation(item, handle);
        }
        if !self.editing_image()
            && on_selection_border(region, point, super::win_input::border_tolerance(scale))
        {
            return Hit::Selection(ResizeHandle::Move);
        }
        Hit::Canvas
    }

    fn cursor(&self) -> *const u16 {
        use ResizeHandle::*;
        if self.image.rect.is_empty() && !self.editing_image() {
            return IDC_CROSS;
        }
        let p = self.point();
        let handle = if let Some(drag) = &self.item_drag {
            Some(drag.handle)
        } else if let Some(Drag::Resize(_, _, handle)) = self.drag {
            Some(EditHandle::Box(handle))
        } else if self.dragging() {
            None
        } else {
            match self.hit() {
                Hit::Toolbar(Some(_)) => return IDC_HAND,
                Hit::Toolbar(None) => return IDC_ARROW,
                Hit::Selection(handle) => Some(EditHandle::Box(handle)),
                Hit::Annotation(_, handle) => Some(handle),
                Hit::Canvas => None,
            }
        };
        match handle {
            Some(EditHandle::Endpoint(_)) => IDC_CROSS,
            Some(EditHandle::Box(TopLeft | BottomRight)) => IDC_SIZENWSE,
            Some(EditHandle::Box(TopRight | BottomLeft)) => IDC_SIZENESW,
            Some(EditHandle::Box(Top | Bottom)) => IDC_SIZENS,
            Some(EditHandle::Box(Left | Right)) => IDC_SIZEWE,
            Some(EditHandle::Box(Move)) => IDC_SIZEALL,
            None if self.image.rect.contains(p) && self.tool == Some(Tool::Text) => IDC_IBEAM,
            None if self.image.rect.contains(p) && self.tool.is_none() && !self.editing_image() => {
                IDC_SIZEALL
            }
            None if self.editing_image() && self.tool.is_none() => IDC_ARROW,
            _ => IDC_CROSS,
        }
    }
    fn refresh_cursor(&self, hwnd: HWND) {
        super::native::set_overlay_cursor(hwnd, self.cursor());
    }

    fn commit_text(&mut self, child: HWND) -> Result<()> {
        // A click or Ctrl+Enter can precede the last posted EN_CHANGE.
        super::win_text::layout(self, false)?;
        let gesture = self.gesture.as_ref().ok_or("文字标注已结束")?;
        let text = super::win_text::text(child);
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
        if let Some(kind) = super::win_text::committed(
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
    fn finish_text(&mut self, commit: bool) -> bool {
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
    fn press(&mut self, hwnd: HWND) -> Result<Flow> {
        self.pressed = match self.hit() {
            Hit::Toolbar(button) => button,
            _ => None,
        };
        if self.pressed.is_some() {
            capture_press(hwnd);
            return Ok(Flow::Continue);
        }
        self.click(hwnd)
    }
    fn up(&mut self, hwnd: HWND) -> Result<Flow> {
        if let Some(button) = self.pressed.take() {
            if release_press(hwnd)
                && self
                    .toolbar()
                    .hit(self.pointer)
                    .is_some_and(|cell| cell.button == button)
            {
                return self.click(hwnd);
            }
        } else if self.dragging() && !self.lost_capture(hwnd) {
            self.release();
            return Ok(self.release_flow());
        }
        Ok(Flow::Continue)
    }
    fn release_flow(&self) -> Flow {
        match (self.mode, self.image.rect.is_empty()) {
            (Mode::SilentOcr, false) => Flow::Done(Action::SilentOcr),
            _ => Flow::Continue,
        }
    }
    fn key_operation(
        &self,
        key: u16,
        modifiers: bs_platform::HotkeyModifiers,
    ) -> Option<OverlayOp> {
        if self.edit.is_some() {
            return None;
        }
        if self.mode != Mode::Normal {
            return (key == VK_ESCAPE).then_some(OverlayOp::Button(Button::Cancel));
        }
        let op = self.bindings.lookup(key, modifiers)?;
        match op {
            OverlayOp::Button(Button::Cancel) => Some(op),
            _ if self.translating || self.waiting || self.pressed.is_some() => None,
            OverlayOp::PickColor => {
                (self.image.rect.is_empty() || self.dragging_selection()).then_some(op)
            }
            _ if self.image.rect.is_empty() || self.dragging() => None,
            OverlayOp::Redo | OverlayOp::Delete => (!self.showing_translated).then_some(op),
            OverlayOp::Button(button) => self
                .toolbar()
                .cells
                .iter()
                .any(|c| c.enabled && c.button == button)
                .then_some(op),
        }
    }

    fn activate(&mut self, button: Button) -> Flow {
        match button {
            Button::Cancel => return Flow::Cancel,
            Button::Action(a) => return Flow::Done(a),
            Button::Undo => self.history(false),
            Button::Tool(t) => {
                self.selected = None;
                self.tool = if self.tool == Some(t) { None } else { Some(t) }
            }
            Button::Fill => self.style.filled = !self.style.filled,
            Button::Color(i) => self.style.color = color(i),
            Button::Emoji(i) => self.emoji = i,
            Button::Stroke(i) => {
                self.style.stroke_width = STROKES[i];
                self.style.font_size = 14. + STROKES[i] * 2.;
            }
        }
        Flow::Continue
    }
    fn click(&mut self, hwnd: HWND) -> Result<Flow> {
        let style_click = self
            .toolbar()
            .hit(self.pointer)
            .is_some_and(|c| matches!(c.button, Button::Color(_) | Button::Stroke(_)));
        if !style_click && !self.finish_text(true) {
            return Ok(Flow::Continue);
        }
        let p = self.point();
        let r = self.image.rect;
        let layout = self.toolbar();
        if let Some(cell) = layout.hit(self.pointer) {
            if !cell.enabled {
                return Ok(Flow::Continue);
            }
            let flow = self.activate(cell.button);
            if style_click && self.edit.is_some() {
                let font_size = (self.style.font_size * self.scale()).round().max(1.);
                let gesture = self.gesture.as_mut().expect("text editor has a gesture");
                match cell.button {
                    Button::Color(_) => gesture.style.color = self.style.color,
                    Button::Stroke(_) => gesture.style.font_size = font_size,
                    _ => {}
                }
                super::win_text::layout(self, true)?;
                unsafe {
                    SetFocus(self.edit.as_ref().unwrap().0);
                }
            }
            return Ok(flow);
        }
        if layout.contains(self.pointer) {
            return Ok(Flow::Continue);
        }
        if self.translating || self.waiting {
            return Ok(Flow::Continue);
        }
        let hit = self.hit();
        if let Hit::Annotation(item, handle) = hit {
            let item = item.clone();
            self.selected = Some(item.id);
            self.item_drag = Some(ItemDrag {
                start: p,
                preview: item.clone(),
                original: item,
                handle,
            });
            unsafe {
                SetCapture(hwnd);
            }
            return Ok(Flow::Continue);
        }
        let selection_handle = match hit {
            Hit::Selection(handle) => Some(handle),
            _ => None,
        };
        self.selected = None;
        if self.pinned() && selection_handle.is_none() && (!r.contains(p) || self.tool.is_none()) {
            return Ok(Flow::Continue);
        }
        if let Some(h) = selection_handle {
            self.drag = Some(Drag::Resize(p, r, h))
        } else if r.contains(p)
            && !self.showing_translated
            && let Some(tool) = self.tool
        {
            self.gesture = Some(Gesture {
                tool,
                points: vec![p],
                style: AnnotationStyle {
                    font_size: (self.style.font_size * self.scale()).round().max(1.),
                    stroke_width: self.style.stroke_width * self.scale(),
                    ..self.style
                },
                content: if tool == Tool::Emoji {
                    EMOJI[self.emoji].into()
                } else {
                    String::new()
                },
            });
            if tool == Tool::Text {
                self.open_text(hwnd)?;
                return Ok(Flow::Continue);
            }
        } else if r.contains(p) && !self.editing_image() {
            self.drag = Some(Drag::Resize(p, r, ResizeHandle::Move))
        } else {
            self.drag = Some(if r.is_empty() && !self.editing_image() {
                Drag::Pending(p, self.hover_region())
            } else {
                Drag::New(p)
            });
        }
        self.drag_origin = self.drag.as_ref().map(|_| r);
        unsafe {
            SetCapture(hwnd);
        }
        Ok(Flow::Continue)
    }
    fn open_text(&mut self, hwnd: HWND) -> Result<()> {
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
        super::win_text::layout(self, true)?;
        unsafe {
            ShowWindow(child, SW_SHOW);
            SetFocus(child);
            let end = wide.len() - 1;
            SendMessageW(child, EM_SETSEL, end, end as isize);
        }
        Ok(())
    }
    fn double_click(&mut self, hwnd: HWND) -> Result<Flow> {
        if self.toolbar().contains(self.pointer) {
            return self.press(hwnd);
        }
        let p = self.point();
        if !self.finish_text(true) {
            return Ok(Flow::Continue);
        }
        let hit = self.hit();
        if matches!(hit, Hit::Selection(_)) {
            return self.press(hwnd);
        }
        if let Hit::Annotation(item, _) = hit {
            let (text, style) = match &item.kind {
                AnnotationKind::Text {
                    text, font_size, ..
                } => (
                    text,
                    AnnotationStyle {
                        font_size: *font_size,
                        ..item.style
                    },
                ),
                AnnotationKind::LaidOutText { text, .. } => (text, item.style),
                _ => return self.click(hwnd),
            };
            let bounds = item.bounds();
            let anchor = IntPoint::new(bounds.x, bounds.y);
            let existing = super::win_text::TextLayout::from_item(item, self.text_raster_scale);
            let (id, content) = (item.id, text.clone());
            self.existing_text = existing;
            self.editing_item = Some(id);
            self.selected = Some(id);
            self.gesture = Some(Gesture {
                tool: Tool::Text,
                points: vec![anchor],
                style,
                content,
            });
            self.open_text(hwnd)?;
            return Ok(Flow::Continue);
        }
        if self.tool.is_none() && self.image.rect.contains(p) {
            return Ok(Flow::Done(Action::Copy));
        }
        self.click(hwnd)
    }
    fn history(&mut self, redo: bool) {
        if self.edit.is_none()
            && !self.dragging()
            && !self.showing_translated
            && if redo {
                self.image.document.redo()
            } else {
                self.image.document.undo()
            }
        {
            if self
                .selected
                .is_some_and(|id| !self.image.document.items().iter().any(|i| i.id == id))
            {
                self.selected = None;
            }
            self.changed();
        }
    }
    fn delete_selected(&mut self) {
        if self.edit.is_none()
            && !self.dragging()
            && !self.showing_translated
            && let Some(id) = self.selected.take()
            && self.image.document.remove_item(id)
        {
            self.changed();
        }
    }
    fn motion(&mut self) {
        let p = self.point();
        let threshold = if self.item_drag.is_some() {
            px(3., self.scale())
        } else {
            0
        };
        let bounds = self
            .crop_bounds
            .unwrap_or_else(|| self.image.source.bounds());
        if let Some(d) = &mut self.item_drag {
            d.preview.clone_from(&d.original);
            let (dx, dy) = (p.x - d.start.x, p.y - d.start.y);
            if dx.abs().max(dy.abs()) <= threshold {
                return;
            }
            match d.handle {
                EditHandle::Endpoint(endpoint) => {
                    if let AnnotationKind::Arrow { start, end } = d.original.kind {
                        let point = match endpoint {
                            ArrowEndpoint::Start => start,
                            ArrowEndpoint::End => end,
                        };
                        d.preview.adjust_endpoint(
                            endpoint,
                            IntPoint::new(point.x + dx, point.y + dy),
                            self.image.rect,
                        );
                    }
                }
                EditHandle::Box(ResizeHandle::Move) => {
                    let b = d.original.bounds();
                    let limit = |n: i32, min: i32, max: i32| n.clamp(min.min(0), max.max(0));
                    d.preview.translate(
                        limit(
                            dx,
                            self.image.rect.x - b.x,
                            self.image.rect.right() - b.right(),
                        ),
                        limit(
                            dy,
                            self.image.rect.y - b.y,
                            self.image.rect.bottom() - b.bottom(),
                        ),
                    );
                }
                EditHandle::Box(h) => {
                    d.preview
                        .resize_projected(h, dx, dy, self.image.rect, self.text_raster_scale);
                }
            }
            return;
        }
        if let Some(Drag::Pending(start, _)) = self.drag {
            if !super::win_input::drag_started(start, p) {
                return;
            }
            self.drag = Some(Drag::New(start));
        }
        if let Some(drag) = &self.drag {
            let mut r = match *drag {
                Drag::Pending(_, _) => return,
                Drag::New(start) => IntRect::from_points(start, p),
                Drag::Resize(start, r, ResizeHandle::Top) if self.crop_bounds.is_some() => {
                    let top = (r.y + p.y - start.y).clamp(bounds.y, r.bottom() - 1);
                    IntRect::new(r.x, top, r.width, r.bottom() - top)
                }
                Drag::Resize(start, r, ResizeHandle::Bottom) if self.crop_bounds.is_some() => {
                    let bottom = (r.bottom() + p.y - start.y).clamp(r.y + 1, bounds.bottom());
                    IntRect::new(r.x, r.y, r.width, bottom - r.y)
                }
                Drag::Resize(start, r, h) => {
                    apply_handle_drag(r, h, p.x - start.x, p.y - start.y, bounds)
                }
            };
            if self.editing_image() && !self.pinned() {
                r.x = 0;
                r.width = bounds.width
            }
            self.image.rect = r;
        }
        if self.edit.is_none()
            && let Some(g) = &mut self.gesture
            && matches!(
                g.tool,
                Tool::Rectangle | Tool::Ellipse | Tool::Arrow | Tool::Brush | Tool::Mosaic
            )
        {
            let p = IntPoint::new(
                p.x.clamp(self.image.rect.x, self.image.rect.right() - 1),
                p.y.clamp(self.image.rect.y, self.image.rect.bottom() - 1),
            );
            if g.points.last() != Some(&p) {
                g.points.push(p)
            }
        }
    }
    fn release(&mut self) {
        self.motion();
        if let Some(d) = self.item_drag.take()
            && self.image.document.update_item(d.preview)
        {
            self.changed();
        }
        let (dx, dy) = self.selection_move_offset();
        self.image.document.offset(dx, dy);
        if let Some(Drag::Pending(_, Some(candidate))) = self.drag.take() {
            self.image.rect = candidate;
        }
        if self
            .drag_origin
            .take()
            .is_some_and(|origin| origin != self.image.rect)
        {
            self.changed();
        }
        if self.edit.is_none()
            && let Some(g) = self.gesture.take()
        {
            let item = self.gesture_item(&g);
            if self.image.document.push_gesture(item) {
                self.next_id += 1;
                self.changed();
            }
        }
        unsafe {
            ReleaseCapture();
        }
    }

    fn lost_capture(&mut self, hwnd: HWND) -> bool {
        (unsafe { GetCapture() } != hwnd) && self.cancel_pointer()
    }

    fn current(&self) -> bool {
        self.session_guard.is_none_or(|guard| guard.is_current())
    }
    fn cancel_session(&mut self, hwnd: HWND) {
        self.cancel_pointer();
        if unsafe { GetCapture() } == hwnd {
            release_press(hwnd);
        }
    }
    fn cancel_pointer(&mut self) -> bool {
        let active = self.dragging() || self.pressed.is_some();
        self.pressed = None;
        self.item_drag = None;
        self.drag = None;
        if let Some(original) = self.drag_origin.take() {
            self.image.rect = original;
        }
        if self.edit.is_none() {
            self.gesture = None;
        }
        active
    }
}
fn on_selection_border(region: IntRect, p: IntPoint, tolerance: i32) -> bool {
    if region.is_empty() {
        return false;
    }
    let between = |value, start, end| (start..=end).contains(&value);
    let near_edge = |value: i32, first, second| {
        value.abs_diff(first).min(value.abs_diff(second)) <= tolerance as u32
    };
    (between(p.x, region.x, region.right()) && near_edge(p.y, region.y, region.bottom()))
        || (between(p.y, region.y, region.bottom()) && near_edge(p.x, region.x, region.right()))
}

fn closest_annotation_handle(
    item: &AnnotationItem,
    p: IntPoint,
    radius: i32,
    endpoints_only: bool,
) -> Option<EditHandle> {
    if !item.kind.has_drawable_geometry() {
        return None;
    }
    item_handles(item)
        .into_iter()
        .filter(|(_, handle)| !endpoints_only || matches!(handle, EditHandle::Endpoint(_)))
        .filter_map(|(point, handle)| {
            let distance =
                (f64::from(p.x) - f64::from(point.x)).hypot(f64::from(p.y) - f64::from(point.y));
            (distance <= f64::from(radius)).then_some((distance, handle))
        })
        .min_by(|(a, _), (b, _)| a.total_cmp(b))
        .map(|(_, handle)| handle)
}

fn selected_annotation_handle(
    items: &[AnnotationItem],
    selected: Option<u64>,
    p: IntPoint,
    scale: f32,
) -> Option<(&AnnotationItem, EditHandle)> {
    let id = selected?;
    let item = items.iter().find(|item| item.id == id)?;
    closest_annotation_handle(item, p, px(8., scale), false).map(|handle| (item, handle))
}

fn annotation_target(
    items: &[AnnotationItem],
    p: IntPoint,
    region: IntRect,
    scale: f32,
) -> Option<(&AnnotationItem, EditHandle)> {
    if !region.contains(p) {
        return None;
    }
    items.iter().rev().find_map(|item| {
        if matches!(item.kind, AnnotationKind::Arrow { .. })
            && let Some(handle) = closest_annotation_handle(item, p, px(9., scale), true)
        {
            return Some((item, handle));
        }
        item.hits_with_slop(p, 6. * f64::from(scale), 8. * f64::from(scale))
            .then_some((item, EditHandle::Box(ResizeHandle::Move)))
    })
}

enum Flow {
    Continue,
    Cancel,
    Done(Action),
    Recognized(ReadyText),
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Export {
    Done,
    Cancelled,
}

pub fn run(
    (snapshot, surface): (bs_platform::DesktopSnapshot, bs_platform::CaptureSurface),
    launch: super::Launch,
    mode: Mode,
    english: bool,
    bindings: crate::shortcuts::Bindings,
    service: tokio::sync::mpsc::UnboundedSender<crate::commands::Command>,
    export: impl FnMut(Action, &mut SelectionImage, Option<ReadyText>) -> Result<Export>,
) -> Result<Option<(Action, SelectionImage)>> {
    let guard = launch.guard(mode);
    if !guard.is_current() {
        return Ok(None);
    }
    let desktop = snapshot.bounds;
    let mut editor = Editor::new(Source::Desktop(snapshot), desktop, String::new());
    editor.session_guard = Some(guard);
    editor.mode = mode;
    editor.bindings = bindings;
    editor.english = english;
    editor.candidates = bs_platform::capture_window_candidates(desktop);
    launch.trace.step(Stage::WindowCandidates);
    editor.first_frame = Some(launch.trace);
    editor.early = launch.early;
    let window = NativeWindow::popup(desktop, 0)?;
    session(
        editor,
        window,
        Canvas::with_surface(desktop, surface)?,
        (mode == Mode::Normal).then_some(service),
        export,
    )
}
fn session(
    mut s: Editor,
    window: NativeWindow,
    canvas: Canvas,
    service: Option<tokio::sync::mpsc::UnboundedSender<crate::commands::Command>>,
    export: impl FnMut(Action, &mut SelectionImage, Option<ReadyText>) -> Result<Export>,
) -> Result<Option<(Action, SelectionImage)>> {
    let hwnd = window.0;
    let restore_focus = s.mode != Mode::Normal;
    let previous = unsafe { GetForegroundWindow() };
    if !s.current() {
        return Ok(None);
    }
    if !s.editing_image() {
        // Refresh once after allocation. Subsequent frames derive all geometry
        // and samples from the same queued mouse coordinate.
        if let Some(p) = bs_platform::cursor_position() {
            s.pointer = IntPoint::new(p.x - s.desktop.x, p.y - s.desktop.y);
        }
        unsafe {
            SetPropW(hwnd, w!("BS.DesktopOverlay"), 1usize as HANDLE);
        }
    }
    if let Some(input) = &s.early
        && !input.prepare(hwnd)?
    {
        return Ok(None);
    }
    window.show(true);
    if let Some(input) = &s.early {
        input.shown();
    }
    unsafe {
        SetFocus(hwnd);
        InvalidateRect(hwnd, null(), 0);
    }
    let result = message_loop(s, &window, canvas, service, export);
    if restore_focus && !previous.is_null() && unsafe { GetForegroundWindow() } == hwnd {
        unsafe {
            SetForegroundWindow(previous);
        }
    }
    result
}

fn message_loop(
    mut s: Editor,
    window: &NativeWindow,
    mut canvas: Canvas,
    service: Option<tokio::sync::mpsc::UnboundedSender<crate::commands::Command>>,
    mut export: impl FnMut(Action, &mut SelectionImage, Option<ReadyText>) -> Result<Export>,
) -> Result<Option<(Action, SelectionImage)>> {
    let hwnd = window.0;
    unsafe {
        SetPropW(hwnd, w!("BS.OverlayInput"), 1usize as HANDLE);
    }
    let mut jobs = service.map(super::overlay_jobs::Jobs::new);
    let mut frame_stats = super::frame_stats::FrameStats::start(s.first_frame.unwrap_or_default());
    let (early, mut activation) = match s.early.take() {
        Some(input) => {
            let Some(events) = input.finish(hwnd)? else {
                return Ok(None);
            };
            events
        }
        None => Default::default(),
    };
    let mut pending = early.into_iter();
    let mut first_pointer = s.first_frame;
    let mut pointer_paint = None;
    let mut checking_exposure = false;
    if let Some(trace) = s.first_frame {
        trace.step(Stage::OverlayInputReady);
    }
    s.refresh_cursor(hwnd);
    loop {
        let mut msg = MSG::default();
        let queued = pending.next();
        if let Some(event) = queued {
            if !s.current() || !activation.valid(hwnd) || deactivation_pending(hwnd) {
                s.cancel_session(hwnd);
                return Ok(None);
            }
            // Local dispatch only. Never post/replay clicks to other windows.
            msg.hwnd = hwnd;
            msg.message = event.message;
        } else if !receive_message(&mut msg, s.session_guard.is_some(), || {
            s.current() && activation.valid(hwnd)
        })? {
            s.cancel_session(hwnd);
            return Ok(None);
        }
        let revision = s.revision;
        let mut flow = Flow::Continue;
        let is_main = msg.hwnd == hwnd;
        let old_pointer = s.pointer;
        if is_main
            && matches!(
                msg.message,
                WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP | WM_LBUTTONDBLCLK
            )
        {
            if let Some(trace) = first_pointer.take() {
                trace.step(Stage::OverlayFirstPointer);
                pointer_paint = Some(trace);
            }
            s.pointer = if let Some(event) = queued {
                IntPoint::new(event.point.x - s.desktop.x, event.point.y - s.desktop.y)
            } else {
                IntPoint::new(msg.lParam as i16 as i32, (msg.lParam >> 16) as i16 as i32)
            };
        }
        match msg.message {
            super::overlay_jobs::READY if is_main => {
                if let Some(result) = jobs.as_mut().and_then(|j| j.take()) {
                    match result {
                        Ok(super::overlay_jobs::Outcome::Image(frame, trace)) => {
                            s.cache_translation(frame);
                            trace.step(Stage::ImageDelivered);
                        }
                        Ok(super::overlay_jobs::Outcome::Text(text)) => {
                            flow = Flow::Recognized(text);
                        }
                        Err(error) => {
                            s.status = error;
                            s.translating = false;
                            s.waiting = false;
                        }
                    }
                }
            }
            TEXT_CHANGED
                if is_main && s.edit.as_ref().is_some_and(|e| e.0 == msg.lParam as HWND) =>
            {
                super::win_text::layout(&mut s, false)?;
            }
            EDIT_FOCUS_FAILED
                if is_main && s.edit.as_ref().is_some_and(|e| e.0 == msg.lParam as HWND) =>
            {
                s.status = tr(
                    s.english,
                    "无法暂停全局快捷键，请重新点击输入框",
                    "Could not pause global shortcuts. Click the text box to retry.",
                )
                .into();
            }
            WM_TIMER if is_main && msg.wParam == RECHECK_EXPOSURE_TIMER => {
                unsafe {
                    KillTimer(hwnd, RECHECK_EXPOSURE_TIMER);
                }
                canvas.verify_exposure(hwnd)?;
                continue;
            }
            VERIFY_EXPOSURE if is_main => {
                if std::mem::take(&mut checking_exposure) {
                    canvas.verify_exposure(hwnd)?;
                }
                continue;
            }
            WM_PAINT if is_main => {
                #[cfg(test)]
                let paint_start = std::time::Instant::now();
                let exposed = if let Some(stats) = &mut frame_stats {
                    stats.measure(|| canvas.paint(hwnd, &s))?
                } else {
                    canvas.paint(hwnd, &s)?
                };
                if let Some(trace) = s.first_frame.take() {
                    trace.step(Stage::OverlayFirstPaint);
                    // A new popup can lose its initial pixels even after an
                    // immediate DC check. Recheck once after presentation,
                    // without blocking input or redrawing an intact surface.
                    unsafe {
                        SetTimer(hwnd, RECHECK_EXPOSURE_TIMER, 16, None);
                    }
                }
                if exposed && !checking_exposure {
                    checking_exposure = unsafe { PostMessageW(hwnd, VERIFY_EXPOSURE, 0, 0) != 0 };
                    if !checking_exposure {
                        canvas.verify_exposure(hwnd)?;
                    }
                }
                if let Some(trace) = pointer_paint.take() {
                    trace.step(Stage::OverlayPointerPaint);
                }
                #[cfg(test)]
                frame_tests::after_paint(hwnd, &s, paint_start);
                continue;
            }
            WM_CLOSE | REQUEST_CLOSE if is_main => return Ok(None),
            CAPTURE_DEACTIVATED if is_main && !s.editing_image() => {
                s.cancel_session(hwnd);
                return Ok(None);
            }
            WM_KEYDOWN
                if s.edit.as_ref().is_some_and(|e| {
                    e.0 == msg.hwnd
                        && msg.lParam & (1 << 30) == 0
                        && edit_command(e.0, msg.wParam as u16).is_some()
                }) =>
            {
                if s.finish_text(msg.wParam as u16 == VK_RETURN) {
                    unsafe {
                        SetFocus(hwnd);
                    }
                }
            }
            WM_KEYDOWN | WM_SYSKEYDOWN
                if is_main && (msg.message == WM_KEYDOWN || msg.wParam != VK_F4 as usize) =>
            {
                if msg.lParam & (1 << 30) != 0 || s.edit.is_some() {
                    continue;
                }
                let key = msg.wParam as u16;
                let held = |key: u16| unsafe { GetKeyState(key as i32) < 0 };
                let modifiers = bs_platform::HotkeyModifiers {
                    ctrl: held(VK_CONTROL),
                    shift: held(VK_SHIFT),
                    alt: held(VK_MENU),
                    win: held(VK_LWIN) || held(VK_RWIN),
                };
                match s.key_operation(key, modifiers) {
                    Some(OverlayOp::Button(button)) => flow = s.activate(button),
                    Some(OverlayOp::Delete) => s.delete_selected(),
                    Some(OverlayOp::Redo) => s.history(true),
                    None => continue,
                    Some(OverlayOp::PickColor) => {
                        let Some([r, g, b]) = canvas.sample(&s) else {
                            continue;
                        };
                        let value = format!("#{r:02X}{g:02X}{b:02X}");
                        s.status = match crate::ui_bridge::with_clipboard(|c| {
                            c.set_text(value.clone())
                        }) {
                            Ok(()) => {
                                format!("{} {value}", tr(s.english, "已复制色值", "Copied color"))
                            }
                            Err(_) => tr(
                                s.english,
                                "色值复制失败，请重试",
                                "Could not copy the color. Try again.",
                            )
                            .into(),
                        };
                        s.notice_until =
                            Some(std::time::Instant::now() + std::time::Duration::from_secs(2));
                        unsafe {
                            SetTimer(hwnd, 1, 2000, None);
                        }
                    }
                }
            }
            WM_MOUSEWHEEL if is_main && s.editing_image() && !s.pinned() => {
                if !s.finish_text(true) {
                    continue;
                }
                let delta = (msg.wParam >> 16) as i16 as i32;
                if unsafe { GetKeyState(VK_SHIFT as i32) } < 0 {
                    s.offset_x = (s.offset_x - delta)
                        .clamp(0, (s.image.source.bounds().width - s.screen.width).max(0));
                } else {
                    s.offset = (s.offset - delta)
                        .clamp(0, (s.image.source.bounds().height - s.screen.height).max(0));
                }
                if s.dragging_selection() {
                    s.motion();
                }
            }
            WM_TIMER if is_main && msg.wParam == 1 => {
                if s.notice_until
                    .is_some_and(|t| std::time::Instant::now() >= t)
                {
                    if !s.waiting && !s.translating {
                        s.status.clear();
                    }
                    s.notice_until = None;
                    unsafe {
                        KillTimer(hwnd, 1);
                    }
                }
            }
            WM_RBUTTONDOWN if is_main || s.edit.as_ref().is_some_and(|e| e.0 == msg.hwnd) => {
                if s.mode != Mode::Normal {
                    return Ok(None);
                } else if s.translating || s.waiting {
                    flow = Flow::Cancel;
                } else if s.edit.is_some() {
                    s.finish_text(false);
                    unsafe {
                        SetFocus(hwnd);
                    }
                } else if s.cancel_pointer() {
                    unsafe {
                        ReleaseCapture();
                    }
                } else if s.tool.take().is_some() {
                    s.selected = None;
                } else if !s.pinned() && !s.image.rect.is_empty() {
                    s.changed();
                    s.image.rect = IntRect::default();
                    s.image.document = Default::default();
                    s.selected = None;
                } else {
                    flow = Flow::Cancel;
                }
            }
            POINTER_CANCELLED | WM_CAPTURECHANGED if is_main => {
                if !s.lost_capture(hwnd) {
                    continue;
                }
            }
            WM_MOUSEMOVE if is_main => {
                s.motion();
                // Process every state transition, including threshold crossings
                // and brush points. Defer cursor/layout work only for superseded
                // motion, never across a click, release, key or cancellation.
                if (s.dragging() || s.image.rect.is_empty()) && more_motion(hwnd) {
                    continue;
                }
                if !s.dragging() && !s.image.rect.is_empty() {
                    let l = s.toolbar();
                    if l.hit(s.pointer).map(|c| c.button) == l.hit(old_pointer).map(|c| c.button) {
                        s.refresh_cursor(hwnd);
                        continue;
                    }
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP if is_main => {
                flow = pointer_button(&mut s, &canvas, hwnd, msg.message)?;
            }
            _ => {
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                continue;
            }
        }
        if !s.current() {
            s.cancel_session(hwnd);
            return Ok(None);
        }
        if s.revision != revision
            && let Some(j) = &mut jobs
        {
            j.cancel();
        }
        match flow {
            Flow::Cancel if s.translating || s.waiting => {
                if let Some(j) = &mut jobs {
                    j.cancel();
                }
                s.translating = false;
                s.waiting = false;
                s.status.clear();
            }
            Flow::Cancel => return Ok(None),
            Flow::Recognized(text) => {
                s.export_visible(Action::Ocr, Some(text), &mut export)?;
                return Ok(Some((Action::Ocr, s.image)));
            }
            Flow::Done(Action::Translate) if s.toggle_cached_translation() => {}
            Flow::Done(Action::Translate | Action::Ocr) if jobs.is_some() => {
                let translate = matches!(flow, Flow::Done(Action::Translate));
                s.tool = None;
                s.selected = None;
                let submitted = super::work::Submission::default();
                let j = jobs.as_mut().expect("service available");
                match s
                    .action_frame()
                    .and_then(|f| j.start(hwnd, f, translate, s.english, submitted))
                {
                    Ok(()) => {
                        s.translating = translate;
                        s.waiting = !translate;
                        s.status = if translate {
                            tr(s.english, "正在翻译…", "Translating…")
                        } else {
                            tr(s.english, "正在识别文字…", "Recognizing text…")
                        }
                        .into();
                    }
                    Err(e) => s.status = e,
                }
            }
            Flow::Done(Action::SilentOcr)
                if deactivation_pending(hwnd)
                    || s.session_guard.is_some() && unsafe { GetForegroundWindow() } != hwnd =>
            {
                s.cancel_session(hwnd);
                return Ok(None);
            }
            Flow::Done(a) => match s.export_visible(a, None, &mut export) {
                Ok(Export::Cancelled) => {}
                Ok(Export::Done) if s.pinned() && s.crop_bounds.is_none() && a == Action::Save => {}
                Ok(Export::Done) => return Ok(Some((a, s.image))),
                Err(e) => s.status = e,
            },
            Flow::Continue => {}
        }
        s.refresh_cursor(hwnd);
        unsafe {
            // Win32 coalesces internal paint requests while input is queued.
            // Canvas adds the actual changed areas before BeginPaint.
            RedrawWindow(hwnd, null(), null_mut(), RDW_INTERNALPAINT);
        }
    }
}

// Mouse events buffered by the startup hook are processed before the window
// queue. Do not let them overtake a pending desktop deactivation.
fn deactivation_pending(hwnd: HWND) -> bool {
    let mut msg = MSG::default();
    unsafe {
        PeekMessageW(
            &mut msg,
            hwnd,
            CAPTURE_DEACTIVATED,
            CAPTURE_DEACTIVATED,
            PM_NOREMOVE,
        ) != 0
    }
}

/// Wake immediately for input, and re-check the controller lease even when
/// the user has stopped moving the mouse. Timeouts never trigger a repaint.
fn receive_message(
    msg: &mut MSG,
    guarded: bool,
    mut current: impl FnMut() -> bool,
) -> Result<bool> {
    if !guarded {
        return match unsafe { GetMessageW(msg, null_mut(), 0, 0) } {
            -1 => Err("截图消息循环已中断".into()),
            n => Ok(n != 0),
        };
    }
    while current() {
        if unsafe { PeekMessageW(msg, null_mut(), 0, 0, PM_REMOVE) } != 0 {
            return Ok(msg.message != WM_QUIT && current());
        }
        if unsafe { MsgWaitForMultipleObjectsEx(0, null(), 50, QS_ALLINPUT, MWMO_INPUTAVAILABLE) }
            == WAIT_FAILED
        {
            return Err("截图消息循环已中断".into());
        }
    }
    Ok(false)
}

/// Button events can overtake WM_PAINT after any new selection, move or tool
/// change. Only the last presented layout may authorize a toolbar action.
fn pointer_button(s: &mut Editor, canvas: &Canvas, hwnd: HWND, message: u32) -> Result<Flow> {
    if message == WM_LBUTTONUP && s.pressed.is_none() {
        return s.up(hwnd);
    }
    let presented = canvas
        .toolbar
        .as_ref()
        .filter(|(rect, _)| *rect == s.local_selection());
    let current = s.toolbar();
    if current.contains(s.pointer) || message == WM_LBUTTONUP {
        let visible = presented
            .and_then(|(_, layout)| layout.hit(s.pointer))
            .zip(current.hit(s.pointer))
            .is_some_and(|(old, new)| {
                old.button == new.button
                    && old.area == new.area
                    && old.label == new.label
                    && old.enabled
                    && new.enabled
            });
        if !visible {
            if s.pressed.take().is_some() {
                release_press(hwnd);
            }
            return Ok(Flow::Continue);
        }
    }
    match message {
        WM_LBUTTONUP => s.up(hwnd),
        WM_LBUTTONDBLCLK if presented.is_some() => s.double_click(hwnd),
        _ => s.press(hwnd),
    }
}

fn more_motion(hwnd: HWND) -> bool {
    let mut next = MSG::default();
    unsafe {
        PeekMessageW(&mut next, null_mut(), 0, 0, PM_NOREMOVE) != 0
            && next.hwnd == hwnd
            && next.message == WM_MOUSEMOVE
    }
}

/// The standalone editor works in display coordinates. Only committed gestures are
/// projected back onto the original resolution, so opening it never resamples an export.
pub fn edit_pinned(
    source: Source,
    area: IntRect,
    directory: &std::path::Path,
    english: bool,
) -> Result<Option<(Action, SelectionImage)>> {
    let Source::Pinned(original) = source else {
        return Err("缺少待编辑图像".into());
    };
    edit_image(original, area, directory, false, english, None, |_| Ok(()))
}

pub fn edit_scroll(
    frame: CapturedFrame,
    area: IntRect,
    directory: &std::path::Path,
    english: bool,
    guard: super::coordinator::SessionGuard,
    copy: impl FnMut(&CapturedFrame) -> Result<()>,
) -> Result<Option<(Action, SelectionImage)>> {
    if !guard.is_current() {
        return Ok(None);
    }
    edit_image(
        std::sync::Arc::new(frame),
        area,
        directory,
        true,
        english,
        Some(guard),
        copy,
    )
}

fn editor_viewport(
    area: IntRect,
    source_width: u32,
    source_height: u32,
    dpi: f32,
    crop: bool,
) -> (IntRect, IntRect, f64) {
    let max_w = (area.width - px(32., dpi)).max(1);
    let max_h = (area.height - px(68., dpi)).max(1);
    let toolbar = px(if crop { 144. } else { 108. }, dpi).min(max_h - 1);
    let zoom = (f64::from((max_w - px(24., dpi)).max(1)) / f64::from(source_width))
        .min(f64::from((max_h - toolbar - px(24., dpi)).max(1)) / f64::from(source_height))
        .min(1.);
    let w = (f64::from(source_width) * zoom).round().max(1.) as i32;
    let h = (f64::from(source_height) * zoom).round().max(1.) as i32;
    let width = (w + px(24., dpi)).max(px(680., dpi)).min(max_w);
    let height = (h + toolbar + px(24., dpi)).max(px(360., dpi)).min(max_h);
    let area = IntRect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let image_rect = IntRect::new((width - w) / 2, toolbar + (height - toolbar - h) / 2, w, h);
    (area, image_rect, zoom)
}

fn edit_image(
    original: std::sync::Arc<CapturedFrame>,
    area: IntRect,
    directory: &std::path::Path,
    crop: bool,
    english: bool,
    session_guard: Option<super::coordinator::SessionGuard>,
    mut copy_scroll: impl FnMut(&CapturedFrame) -> Result<()>,
) -> Result<Option<(Action, SelectionImage)>> {
    let dpi = monitor_scale(POINT {
        x: area.x + area.width / 2,
        y: area.y + area.height / 2,
    });
    let (area, image_rect, zoom) =
        editor_viewport(area, original.width, original.height, dpi, crop);
    let (width, height) = (area.width, area.height);
    let (w, h) = (image_rect.width, image_rect.height);
    let mut pixels =
        bs_capture::overlay_ui::palette::SHELL.repeat(width as usize * height as usize);
    for y in 0..h {
        let sy = y as usize * original.height as usize / h as usize;
        for x in 0..w {
            let src = (sy * original.width as usize
                + x as usize * original.width as usize / w as usize)
                * 4;
            let dst =
                ((image_rect.y + y) as usize * width as usize + (image_rect.x + x) as usize) * 4;
            pixels[dst..dst + 4].copy_from_slice(&original.rgba[src..src + 4]);
        }
    }
    let display = bs_platform::CapturedFrame {
        width: width as _,
        height: height as _,
        rgba: pixels,
    };
    let mut editor = Editor::new(
        Source::Pinned(std::sync::Arc::new(display)),
        area,
        String::new(),
    );
    editor.image.rect = image_rect;
    editor.session_guard = session_guard;
    editor.english = english;
    editor.text_raster_scale = 1. / zoom as f32;
    editor.tool = Some(Tool::Rectangle);
    if crop {
        editor.crop_bounds = Some(image_rect);
    }
    let project =
        |image: &SelectionImage| project_image(image, &original, image_rect, 1. / zoom as f32);
    let result = session(
        editor,
        NativeWindow::editor(area)?,
        Canvas::new(area)?,
        None,
        |action, image, _| {
            let mut projected = project(image);
            validate_projected_image(&projected)?;
            let check_session = || {
                if session_guard.is_some_and(|guard| !guard.is_current()) {
                    return Err("截图已关闭".to_string());
                }
                Ok(())
            };
            if action == Action::Save
                && save_png_as(directory, |out| {
                    check_session()?;
                    projected.write(out)?;
                    check_session()
                })?
                .is_none()
            {
                return Ok(Export::Cancelled);
            }
            // Commit before closing the editor. A clipboard failure leaves
            // the annotations and crop open, so the user can retry or save.
            if session_guard.is_some() && action == Action::Copy {
                let frame = projected.materialize()?;
                check_session()?;
                copy_scroll(&frame)?;
            }
            Ok(Export::Done)
        },
    )?;
    Ok(result.map(|(a, image)| (a, project(&image))))
}

fn project_image(
    image: &SelectionImage,
    original: &std::sync::Arc<CapturedFrame>,
    viewport: IntRect,
    scale: f32,
) -> SelectionImage {
    let row = |y: i32| {
        (i64::from(y - viewport.y) * i64::from(original.height) / i64::from(viewport.height)) as i32
    };
    let top = row(image.rect.y);
    let bottom = row(image.rect.bottom()).max(top + 1);
    SelectionImage {
        rect: IntRect::new(0, top, original.width as _, bottom - top),
        source: Source::Pinned(original.clone()),
        translated: None,
        document: image
            .document
            .offset_copy(-viewport.x, -viewport.y)
            .scaled_copy(scale),
    }
}

fn validate_projected_image(image: &SelectionImage) -> Result<()> {
    bs_capture::CaptureRenderer::validate_annotations(&image.document).map_err(|e| e.to_string())
}

#[cfg(test)]
#[path = "win_review.rs"]
mod review;

#[cfg(test)]
#[path = "win_annotation_tests.rs"]
mod annotation_tests;
#[cfg(test)]
#[path = "win_frame_tests.rs"]
mod frame_tests;

#[cfg(test)]
#[path = "win_input_tests.rs"]
mod input_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{capture::CaptureWork, commands::Command};
    use std::{sync::mpsc, thread, time::Duration};

    #[test]
    fn hover_and_click_use_z_order_and_drag_uses_the_original_press() {
        let screen = IntRect::new(0, 0, 900, 600);
        let back = IntRect::new(40, 40, 400, 300);
        let front = IntRect::new(100, 100, 150, 180);
        let mut e = Editor::new(
            Source::Desktop(bs_platform::DesktopSnapshot {
                bounds: screen,
                width: 900,
                height: 600,
                rgba: vec![],
            }),
            screen,
            String::new(),
        );
        e.candidates = vec![front, back, screen];
        let window = NativeWindow::popup(screen, 0).unwrap();
        for (x, y, expected) in [(20, 20, screen), (50, 50, back), (101, 110, front)] {
            e.pointer = IntPoint::new(x, y);
            e.motion();
            assert_eq!(e.preview_region(), expected);
            assert!(e.toolbar().main.is_empty());
        }
        e.press(window.0).unwrap();
        e.pointer.x -= 4; // Jitter into the window behind; the pressed candidate stays fixed.
        e.motion();
        assert_eq!(e.preview_region(), front);
        assert!(e.image.rect.is_empty());
        e.up(window.0).unwrap();
        assert_eq!(e.image.rect, front);
        assert!(!e.toolbar().main.is_empty());

        e.image.rect = IntRect::default();
        e.pointer = IntPoint::new(101, 110);
        e.press(window.0).unwrap();
        e.pointer = IntPoint::new(104, 112);
        e.motion();
        assert_eq!(e.image.rect, IntRect::new(101, 110, 3, 2));
        assert!(e.dragging_selection());
        e.pointer = IntPoint::new(103, 111);
        e.up(window.0).unwrap();
        assert_eq!(e.image.rect, IntRect::new(101, 110, 2, 1));
        assert!(!e.dragging_selection());
    }

    #[test]
    fn selection_stays_idle_and_explicit_ocr_can_cancel_and_retry() {
        const WAIT: Duration = Duration::from_secs(5);
        struct CloseOnExit(HWND);
        impl Drop for CloseOnExit {
            fn drop(&mut self) {
                unsafe { PostMessageW(self.0, WM_CLOSE, 0, 0) };
            }
        }

        let area = IntRect::new(0, 0, 900, 600);
        let selection = IntRect::new(100, 80, 520, 340);
        let mut editor = Editor::new(
            Source::Desktop(bs_platform::DesktopSnapshot {
                bounds: area,
                width: area.width as u32,
                height: area.height as u32,
                rgba: vec![255; (area.width * area.height * 4) as usize],
            }),
            area,
            String::new(),
        );
        editor.image.rect = selection;
        let button = editor
            .toolbar()
            .cells
            .into_iter()
            .find(|cell| cell.button == Button::Action(Action::Ocr))
            .unwrap()
            .area;
        editor.image.rect = IntRect::default();

        // Feed the real Win32 message loop without showing or focusing the window.
        let window = NativeWindow::popup(area, 0).unwrap();
        let handle = window.0 as usize;
        let canvas = Canvas::new(area).unwrap();
        let (service, mut commands) = tokio::sync::mpsc::unbounded_channel();
        let (finished, completion) = mpsc::channel();
        let mut recognized = None;
        let result = thread::scope(|scope| {
            let driver = scope.spawn(move || {
                let hwnd = handle as HWND;
                let _close = CloseOnExit(hwnd);
                let post = |msg, key, x, y| {
                    assert_ne!(unsafe { PostMessageW(hwnd, msg, key, (y << 16) | x) }, 0);
                };
                let (x, y) = (selection.x as isize, selection.y as isize);
                let (right, bottom) = (selection.right() as isize, selection.bottom() as isize);
                post(WM_LBUTTONDOWN, 1, x, y);
                post(WM_MOUSEMOVE, 1, right, bottom);
                post(WM_LBUTTONUP, 0, right, bottom);

                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_time()
                    .build()
                    .unwrap();
                rt.block_on(async {
                    // The command receiver stands in for the service. With no work
                    // submitted here, the service cannot load an OCR engine.
                    assert!(
                        tokio::time::timeout(Duration::from_millis(400), commands.recv())
                            .await
                            .is_err(),
                        "the idle selection submitted capture work"
                    );
                    let x = (button.x + button.width / 2) as isize;
                    let y = (button.y + button.height / 2) as isize;
                    let mut previous = None;
                    for cancel in [true, false] {
                        // Explicitly present the ready button, including after
                        // cancellation of the previous recognition.
                        post(WM_PAINT, 0, 0, 0);
                        post(WM_LBUTTONDOWN, 1, x, y);
                        post(WM_LBUTTONUP, 0, x, y);
                        let command = tokio::time::timeout(WAIT, commands.recv()).await.unwrap();
                        let Some(Command::CaptureWork(CaptureWork::Recognize(
                            bs_core::ModuleId::Capture,
                            frame,
                            mut reply,
                            trace,
                        ))) = command
                        else {
                            panic!("提取文字 did not submit a recognition request");
                        };
                        frame.validate_ocr_pixels().unwrap();
                        assert_eq!((frame.width, frame.height), (520, 340));
                        if cancel {
                            previous = Some(frame);
                            post(WM_KEYDOWN, VK_ESCAPE as usize, 0, 0);
                            tokio::time::timeout(WAIT, reply.closed()).await.unwrap();
                        } else {
                            assert!(Arc::ptr_eq(&frame, previous.as_ref().unwrap()));
                            assert!(
                                reply
                                    .send(Ok(crate::capture::RecognizedText {
                                        #[cfg(windows)]
                                        partial: None,
                                        translation: None,
                                        trace: trace.trace,
                                        text: "识别结果".into(),
                                        lines: Vec::new(),
                                        engine: "测试 OCR".into(),
                                    }))
                                    .is_ok()
                            );
                        }
                    }
                });
                completion.recv_timeout(WAIT).unwrap();
            });
            let result = message_loop(editor, &window, canvas, Some(service), |action, _, text| {
                assert_eq!(action, Action::Ocr);
                recognized = text;
                Ok(Export::Done)
            });
            let _ = finished.send(());
            driver.join().unwrap();
            result
        });
        let (action, image) = result.unwrap().unwrap();
        assert_eq!(action, Action::Ocr);
        assert_eq!(image.rect, selection);
        assert_eq!(recognized.unwrap().text.text, "识别结果");
    }

    #[test]
    fn editor_preview_stays_in_the_buffer_on_short_high_dpi_displays() {
        for available in [
            IntRect::new(0, 0, 1280, 800),
            IntRect::new(-300, 0, 300, 240),
        ] {
            for crop in [true, false] {
                let (window, image, _) = editor_viewport(available, 800, 32000, 4., crop);
                assert!(!image.is_empty());
                let client = IntRect::new(0, 0, window.width, window.height);
                assert_eq!(client.intersect(image), Some(image));
            }
        }
    }

    #[test]
    fn translation_clicks_reuse_the_image_until_the_selection_or_annotations_change() {
        let area = IntRect::new(0, 0, 900, 500);
        let mut editor = Editor::new(
            Source::Desktop(bs_platform::DesktopSnapshot {
                bounds: area,
                width: area.width as u32,
                height: area.height as u32,
                rgba: vec![255; (area.width * area.height * 4) as usize],
            }),
            area,
            String::new(),
        );
        editor.image.rect = IntRect::new(100, 80, 300, 180);
        let source = editor.action_frame().unwrap();
        let translate = |editor: &mut Editor, requests: &mut u32| {
            if !editor.toggle_cached_translation() {
                *requests += 1;
                editor.cache_translation(CapturedFrame {
                    width: editor.image.rect.width as u32,
                    height: editor.image.rect.height as u32,
                    rgba: [24, 41, 66, 255]
                        .repeat((editor.image.rect.width * editor.image.rect.height) as usize),
                });
            }
        };
        let label = |editor: &Editor| {
            editor
                .toolbar()
                .cells
                .into_iter()
                .find(|cell| cell.button == Button::Action(Action::Translate))
                .unwrap()
                .label
        };
        let mut requests = 0;
        translate(&mut editor, &mut requests);
        assert!(!Arc::ptr_eq(&source, &editor.action_frame().unwrap()));
        assert_eq!(label(&editor), "查看原图");
        assert!(
            editor
                .toolbar()
                .cells
                .iter()
                .filter(|c| matches!(c.button, Button::Tool(_) | Button::Undo))
                .all(|c| !c.enabled)
        );
        let pixels = editor.visible_translation().unwrap().rgba.as_ptr();
        translate(&mut editor, &mut requests);
        assert_eq!(label(&editor), "查看译图");
        assert!(Arc::ptr_eq(&source, &editor.action_frame().unwrap()));
        assert!(editor.visible_translation().is_none());
        assert!(
            editor
                .toolbar()
                .cells
                .iter()
                .any(|c| matches!(c.button, Button::Tool(_)) && c.enabled)
        );
        translate(&mut editor, &mut requests);
        assert_eq!(editor.visible_translation().unwrap().rgba.as_ptr(), pixels);
        assert_eq!(editor.revision, 0);
        assert_eq!(requests, 1);

        let origin = IntPoint::new(100, 80);
        editor.drag = Some(Drag::Resize(origin, editor.image.rect, ResizeHandle::Move));
        editor.drag_origin = Some(editor.image.rect);
        editor.pointer = IntPoint::new(116, 83);
        editor.motion();
        assert!(editor.visible_translation().is_none());
        assert!(editor.cached_translation().is_some());
        editor.release();
        assert!(editor.cached_translation().is_none());
        assert!(!Arc::ptr_eq(&source, &editor.action_frame().unwrap()));
        translate(&mut editor, &mut requests);
        translate(&mut editor, &mut requests);
        editor.gesture = Some(Gesture {
            tool: Tool::Rectangle,
            points: vec![IntPoint::new(138, 106), IntPoint::new(170, 152)],
            style: editor.style,
            content: String::new(),
        });
        editor.pointer = IntPoint::new(170, 152);
        editor.release();
        assert_eq!(label(&editor), "翻译图片");
        assert_eq!(editor.revision, 2);
        translate(&mut editor, &mut requests);
        assert_eq!(requests, 3);
    }

    #[test]
    fn long_editor_crop_handles_keep_full_width_and_cannot_cross() {
        let area = IntRect::new(0, 0, 800, 500);
        let mut editor = Editor::new(
            Source::Pinned(std::sync::Arc::new(CapturedFrame {
                width: 800,
                height: 500,
                rgba: vec![255; 800 * 500 * 4],
            })),
            area,
            String::new(),
        );
        let bounds = IntRect::new(350, 100, 100, 300);
        editor.crop_bounds = Some(bounds);
        editor.image.rect = bounds;
        let top = IntPoint::new(375, 100);
        assert_eq!(editor.selection_handle(top), Some(ResizeHandle::Top));
        editor.drag = Some(Drag::Resize(top, bounds, ResizeHandle::Top));
        editor.pointer = IntPoint::new(405, 130);
        editor.motion();
        assert_eq!(editor.image.rect, IntRect::new(350, 130, 100, 270));
        editor.pointer = IntPoint::new(405, 450);
        editor.motion();
        assert_eq!(editor.image.rect, IntRect::new(350, 399, 100, 1));
    }

    #[test]
    fn overlay_and_editor_remain_visible_and_capturable_after_focus_loss() {
        let area = IntRect::new(0, 0, 800, 500);
        let window = NativeWindow::popup(area, 0).unwrap();
        let editor = NativeWindow::editor(area).unwrap();
        for hwnd in [window.0, editor.0] {
            // Show outside the virtual desktop without activation to exercise visibility.
            unsafe {
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    -30000,
                    -30000,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
            }
            let mut affinity = u32::MAX;
            assert_ne!(unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }, 0);
            assert_eq!(affinity, WDA_NONE);
            unsafe {
                SendMessageW(hwnd, WM_ACTIVATE, WA_INACTIVE as _, 0);
                SendMessageW(hwnd, WM_KILLFOCUS, 0, 0);
                assert_ne!(IsWindowVisible(hwnd), 0);
            }
        }
    }

    /// Runs on a private Win32 desktop, so focus/capture never reaches the user's session.
    #[test]
    fn isolated_native_overlay() {
        if std::env::var("BABELSNAP_PRIVATE_DESKTOP_TEST").as_deref() != Ok("1") {
            return;
        }
        let area = IntRect::new(0, 0, 1024, 680);
        let window = NativeWindow::popup(area, 0).unwrap();
        let frame = bs_platform::DesktopSnapshot {
            bounds: area,
            width: 1024,
            height: 680,
            rgba: vec![255; 1024 * 680 * 4],
        };
        let mut e = Editor::new(Source::Desktop(frame), area, String::new());
        window.show(true);
        e.image.rect = IntRect::new(40, 40, 800, 380);
        e.tool = Some(Tool::Rectangle);
        e.style.filled = true;
        e.pointer = IntPoint::new(100, 100);
        e.click(window.0).unwrap();
        e.pointer = IntPoint::new(200, 180);
        e.release();
        e.tool = None;
        e.pointer = IntPoint::new(134, 145);
        e.click(window.0).unwrap();
        e.pointer = IntPoint::new(143, 152);
        e.motion();
        assert_eq!(e.image.document.items()[0].bounds().x, 100);
        assert_eq!(e.preview_doc().items()[0].bounds().x, 109);
        e.release();
        let mut canvas = Canvas::new(area).unwrap();
        canvas.paint(window.0, &e).unwrap();
        assert_eq!(canvas.sample(&e), Some([255; 3]));
        assert!(e.image.document.undo());
        assert_eq!(
            e.image.document.items()[0].bounds(),
            IntRect::new(100, 100, 100, 80)
        );
        e.pointer = IntPoint::new(200, 180);
        e.click(window.0).unwrap();
        e.pointer = IntPoint::new(212, 190);
        e.motion();
        e.release();
        assert_eq!(e.image.document.items()[0].bounds().width, 112);
        assert!(e.image.document.undo());
        assert!(e.image.document.remove_item(e.selected.unwrap()));
        assert!(e.image.document.undo());
        e.tool = Some(Tool::Text);
        e.pointer = IntPoint::new(350, 160);
        e.click(window.0).unwrap();
        let child = e.edit.as_ref().unwrap().0;
        unsafe {
            SendMessageW(child, WM_IME_STARTCOMPOSITION, 0, 0);
            assert_eq!(edit_command(child, VK_RETURN), None);
            SendMessageW(child, WM_IME_ENDCOMPOSITION, 0, 0);
            assert_eq!(edit_command(child, VK_RETURN), None);
            assert_eq!(edit_command(child, VK_ESCAPE), Some(false));
            SetWindowTextW(child, w!("中文选词"));
        }
        e.finish_text(true);
        assert!(
            matches!(&e.image.document.items()[1].kind,bs_core::AnnotationKind::LaidOutText{text,..} if text=="中文选词")
        );
        e.click(window.0).unwrap();
        e.finish_text(false);
        assert_eq!(e.image.document.items().len(), 2);
        super::super::win_scroll_host::test_native_layer(area);
    }

    #[test]
    fn cancelling_ctrl_s_preserves_the_exact_selection_for_ctrl_t() {
        struct LocalKeys([u8; 256]);
        impl Drop for LocalKeys {
            fn drop(&mut self) {
                // SetKeyboardState targets only the calling thread's keyboard input state.
                unsafe { SetKeyboardState(self.0.as_ptr()) };
            }
        }
        let bounds = IntRect::new(0, 0, 900, 600);
        let selection = IntRect::new(101, 92, 413, 261);
        let mut editor = Editor::new(
            Source::Desktop(bs_platform::DesktopSnapshot {
                bounds,
                width: 900,
                height: 600,
                rgba: vec![255; 900 * 600 * 4],
            }),
            bounds,
            String::new(),
        );
        editor.image.rect = selection;
        let window = NativeWindow::popup(bounds, WS_EX_NOACTIVATE).unwrap();
        let mut original = [0; 256];
        assert_ne!(unsafe { GetKeyboardState(original.as_mut_ptr()) }, 0);
        let _restore = LocalKeys(original);
        let mut keys = original;
        keys[VK_CONTROL as usize] = 0x80;
        keys[VK_LCONTROL as usize] = 0x80;
        assert_ne!(unsafe { SetKeyboardState(keys.as_ptr()) }, 0);
        for key in [VK_S, VK_T, VK_ESCAPE] {
            assert_ne!(
                unsafe { PostMessageW(window.0, WM_KEYDOWN, key as usize, 0) },
                0
            );
        }
        let mut actions = Vec::new();
        let result = message_loop(
            editor,
            &window,
            Canvas::new(bounds).unwrap(),
            None,
            |action, image, _| {
                assert_eq!(image.rect, selection);
                actions.push(action);
                Ok(if action == Action::Save {
                    Export::Cancelled
                } else {
                    Export::Done
                })
            },
        )
        .unwrap();
        assert_eq!(actions, [Action::Save, Action::Pin]);
        assert_eq!(result.unwrap().0, Action::Pin);
    }

    #[test]
    fn one_step_overlay_returns_on_drag_or_snap_and_cancels_on_escape_or_right_click() {
        let bounds = IntRect::new(0, 0, 96, 96);
        let start = IntPoint::new(12, 12);
        let snapped = IntRect::new(4, 5, 60, 65);
        let editor = |mode| {
            let mut editor = Editor::new(
                Source::Desktop(bs_platform::DesktopSnapshot {
                    bounds,
                    width: 96,
                    height: 96,
                    rgba: vec![255; 96 * 96 * 4],
                }),
                bounds,
                String::new(),
            );
            editor.mode = mode;
            editor
        };
        {
            let (mode, action) = (Mode::SilentOcr, Action::SilentOcr);
            for (end, expected) in [
                (start, snapped),
                (IntPoint::new(50, 60), IntRect::new(12, 12, 38, 48)),
            ] {
                let mut s = editor(mode);
                assert!(matches!(s.release_flow(), Flow::Continue));
                s.drag = Some(Drag::Pending(start, Some(snapped)));
                s.pointer = end;
                s.release();
                assert_eq!(s.image.rect, expected);
                assert!(matches!(s.release_flow(), Flow::Done(found) if found == action));
                assert!(s.toolbar().cells.is_empty());
            }
            for (msg, key) in [(WM_KEYDOWN, VK_ESCAPE as usize), (WM_RBUTTONDOWN, 0)] {
                let s = editor(mode);
                let window = NativeWindow::popup(bounds, WS_EX_NOACTIVATE).unwrap();
                assert_ne!(unsafe { PostMessageW(window.0, msg, key, 0) }, 0);
                let result =
                    message_loop(s, &window, Canvas::new(bounds).unwrap(), None, |_, _, _| {
                        panic!("cancel must never export a capture")
                    })
                    .unwrap();
                assert!(result.is_none());
            }
        }
        let mut normal = editor(Mode::Normal);
        let pin = |s: &Editor, ctrl| {
            s.key_operation(
                VK_T,
                bs_platform::HotkeyModifiers {
                    ctrl,
                    ..Default::default()
                },
            ) == Some(OverlayOp::Button(Button::Action(Action::Pin)))
        };
        assert!(!pin(&normal, true));
        normal.image.rect = snapped;
        assert!(pin(&normal, true));
        assert!(!pin(&normal, false));
        normal.edit = Some(NativeWindow::popup(bounds, WS_EX_NOACTIVATE).unwrap());
        assert!(!pin(&normal, true));
    }
}
