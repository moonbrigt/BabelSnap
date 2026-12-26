use super::{
    Mode,
    annotations::*,
    image::{SelectionImage, Source},
    native::*,
    overlay_jobs::ReadyText,
    painting::Canvas,
};
use bs_core::{AnnotationStyle, IntPoint, IntRect, ResizeHandle};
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

mod interaction;
mod messages;
mod session;
mod text_edit;

use messages::message_loop;
pub use session::{edit_pinned, edit_scroll, run};
use text_edit::edit_command;

#[cfg(test)]
use messages::{pointer_button, receive_message};
#[cfg(test)]
use session::{editor_viewport, project_image, session, validate_projected_image};

const EDIT_FOCUS_FAILED: u32 = WM_APP + 47;

struct ItemDrag {
    start: IntPoint,
    original: AnnotationItem,
    handle: EditHandle,
    preview: AnnotationItem,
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
struct CachedTranslation {
    revision: u64,
    frame: CapturedFrame,
    review: ReadyText,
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
    translated_cache: Option<CachedTranslation>,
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
    brush_width: f32,
    mosaic_width: f32,
    shape_width: f32,
    text_width: f32,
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
                stroke_width: STROKES[2],
                font_size: FONT_SIZES[2],
                ..Default::default()
            },
            brush_width: STROKES[2],
            mosaic_width: STROKES[2],
            shape_width: STROKES[2],
            text_width: STROKES[2],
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
    /// The toolbar is hidden while dragging. Keep the color-picker shortcut
    /// for the magnifier, without constructing all of its invisible cells.
    pub(super) fn paint_layout(&self) -> Layout {
        if self.dragging()
            && self.mode == Mode::Normal
            && !self.editing_image()
            && self.status.is_empty()
        {
            let mut layout = Layout::empty(self.english);
            layout.shortcut_labels = Some(self.bindings.labels.clone());
            layout
        } else {
            self.toolbar()
        }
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
        // The OCR cache checks Arc identity. Reuse only within an unchanged session revision,
        // including retries after cancellation. Any edit or selection change drops this Arc.
        if let Some(frame) = &self.action_source {
            return Ok(frame.clone());
        }
        let frame = Arc::new(self.image.materialize()?);
        self.action_source = Some(frame.clone());
        Ok(frame)
    }
    fn current_translation(&self) -> Option<&CachedTranslation> {
        self.translated_cache
            .as_ref()
            .filter(|cache| cache.revision == self.revision)
    }
    fn cached_translation(&self) -> Option<&CapturedFrame> {
        self.current_translation().map(|cache| &cache.frame)
    }
    fn cached_review(&self) -> Option<&ReadyText> {
        self.current_translation()
            .filter(|_| {
                self.drag_origin
                    .is_none_or(|origin| origin == self.image.rect)
            })
            .map(|cache| &cache.review)
    }
    pub fn visible_translation(&self) -> Option<&CapturedFrame> {
        self.cached_translation().filter(|_| {
            self.showing_translated
                && self
                    .drag_origin
                    .is_none_or(|origin| origin == self.image.rect)
        })
    }
    fn cache_translation(&mut self, frame: CapturedFrame, review: ReadyText) {
        self.translated_cache = Some(CachedTranslation {
            revision: self.revision,
            frame,
            review,
        });
        self.set_translation_visible(true);
        self.translating = false;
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
        self.status = self
            .cached_review()
            .filter(|_| visible)
            .map_or("", |review| review.hint(self.english))
            .into();
    }
    fn export_visible(
        &mut self,
        action: Action,
        text: Option<ReadyText>,
        export: &mut impl FnMut(Action, &mut SelectionImage, Option<ReadyText>) -> Result<Export>,
    ) -> Result<Export> {
        let visible = self.visible_translation().is_some();
        // OCR coordinates always refer to the original selection. Only pixel
        // exports use the visible rendition; pins inherit both versions.
        let mut review = None;
        if action != Action::Ocr
            && (visible || (action == Action::Pin && self.cached_review().is_some()))
            && let Some(cache) = self.translated_cache.take()
        {
            self.image.translated = Some((cache.frame, visible));
            review = Some(cache.review);
        }
        let text = if action == Action::Pin {
            review.clone()
        } else {
            text
        };
        let result = export(action, &mut self.image, text);
        if !matches!(result, Ok(Export::Done))
            && let (Some((frame, _)), Some(review)) = (self.image.translated.take(), review)
        {
            self.translated_cache = Some(CachedTranslation {
                revision: self.revision,
                frame,
                review,
            });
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
        let region = self.image.rect;
        // Repeated strokes must start on top of old ink, even near a crop handle.
        if region.contains(point)
            && matches!(self.tool, Some(Tool::Brush | Tool::Mosaic))
            && !self.showing_translated
        {
            return Hit::Canvas;
        }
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
        if let Some((item, handle)) = annotation_target(items, point, region, scale) {
            return Hit::Annotation(item, handle);
        }
        // Prefer visible strokes. Only use hollow interiors when not drawing.
        if self.tool.is_none()
            && region.contains(point)
            && let Some(item) = items.iter().rev().find(|item| match item.kind {
                AnnotationKind::Rectangle { rect } => rect.contains(point),
                AnnotationKind::Ellipse { rect } if rect.contains(point) => {
                    let x = 2. * f64::from(point.x - rect.x) / f64::from(rect.width) - 1.;
                    let y = 2. * f64::from(point.y - rect.y) / f64::from(rect.height) - 1.;
                    x * x + y * y <= 1.
                }
                _ => false,
            })
        {
            return Hit::Annotation(item, EditHandle::Box(ResizeHandle::Move));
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
    closest_annotation_handle(item, p, px(6., scale), false).map(|handle| (item, handle))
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
            && let Some(handle) = closest_annotation_handle(item, p, px(7., scale), true)
        {
            return Some((item, handle));
        }
        item.hits_with_slop(p, 3. * f64::from(scale), 5. * f64::from(scale))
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

#[cfg(test)]
#[path = "win_review.rs"]
mod review;

#[cfg(test)]
#[path = "win_annotation_tests.rs"]
mod annotation_tests;
#[cfg(test)]
#[path = "win_frame_tests.rs"]
pub(super) mod frame_tests;

#[cfg(test)]
#[path = "win_input_tests.rs"]
mod input_tests;

#[cfg(test)]
mod tests;
