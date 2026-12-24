use super::*;
use crate::capture::{win_input, win_text};
use bs_core::apply_handle_drag;

impl Editor {
    fn active_width(&mut self) -> &mut f32 {
        match self.tool {
            Some(Tool::Brush) => &mut self.brush_width,
            Some(Tool::Mosaic) => &mut self.mosaic_width,
            Some(Tool::Text) => &mut self.text_width,
            _ => &mut self.shape_width,
        }
    }

    pub(super) fn press(&mut self, hwnd: HWND) -> Result<Flow> {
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
    pub(super) fn up(&mut self, hwnd: HWND) -> Result<Flow> {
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
    pub(super) fn release_flow(&self) -> Flow {
        match (self.mode, self.image.rect.is_empty()) {
            (Mode::SilentOcr, false) => Flow::Done(Action::SilentOcr),
            _ => Flow::Continue,
        }
    }
    pub(super) fn key_operation(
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

    pub(super) fn activate(&mut self, button: Button) -> Flow {
        match button {
            Button::Cancel => return Flow::Cancel,
            Button::Action(a) => return Flow::Done(a),
            Button::Undo => self.history(false),
            Button::Tool(t) => {
                self.selected = None;
                self.tool = if self.tool == Some(t) { None } else { Some(t) };
                self.style.stroke_width = *self.active_width();
            }
            Button::Fill => self.style.filled = !self.style.filled,
            Button::Color(i) => self.style.color = color(i),
            Button::Emoji(i) => self.emoji = i,
            Button::Stroke(i) => {
                *self.active_width() = STROKES[i];
                self.style.stroke_width = STROKES[i];
                if self.tool == Some(Tool::Text) {
                    self.style.font_size = FONT_SIZES[i];
                }
            }
        }
        Flow::Continue
    }
    pub(super) fn click(&mut self, hwnd: HWND) -> Result<Flow> {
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
                win_text::layout(self, true)?;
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
    pub(super) fn double_click(&mut self, hwnd: HWND) -> Result<Flow> {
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
            let existing = win_text::TextLayout::from_item(item, self.text_raster_scale);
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
    pub(super) fn history(&mut self, redo: bool) {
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
    pub(super) fn delete_selected(&mut self) {
        if self.edit.is_none()
            && !self.dragging()
            && !self.showing_translated
            && let Some(id) = self.selected.take()
            && self.image.document.remove_item(id)
        {
            self.changed();
        }
    }
    pub(super) fn motion(&mut self) {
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
            if !win_input::drag_started(start, p) {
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
    pub(super) fn release(&mut self) {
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

    pub(super) fn lost_capture(&mut self, hwnd: HWND) -> bool {
        (unsafe { GetCapture() } != hwnd) && self.cancel_pointer()
    }

    pub(super) fn current(&self) -> bool {
        self.session_guard.is_none_or(|guard| guard.is_current())
    }
    pub(super) fn cancel_session(&mut self, hwnd: HWND) {
        self.cancel_pointer();
        if unsafe { GetCapture() } == hwnd {
            release_press(hwnd);
        }
    }
    pub(super) fn cancel_pointer(&mut self) -> bool {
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
