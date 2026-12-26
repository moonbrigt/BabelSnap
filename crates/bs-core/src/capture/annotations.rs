use super::{IntPoint, IntRect, ResizeHandle, apply_handle_drag};
use std::sync::Arc;

pub const MAX_ANNOTATION_SIZE: f32 = 2048.;

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct RgbaColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct AnnotationStyle {
    pub color: RgbaColor,
    pub stroke_width: f32,
    pub font_size: f32,
    #[serde(default)]
    pub filled: bool,
    pub mosaic_block_size: u32,
}
impl Default for AnnotationStyle {
    fn default() -> Self {
        Self {
            color: RgbaColor {
                r: 255,
                g: 48,
                b: 48,
                a: 255,
            },
            stroke_width: 3.,
            font_size: 20.,
            mosaic_block_size: 8,
            filled: false,
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum AnnotationKind {
    Rectangle {
        rect: IntRect,
    },
    Ellipse {
        rect: IntRect,
    },
    Arrow {
        start: IntPoint,
        end: IntPoint,
    },
    Brush {
        points: Vec<IntPoint>,
    },
    Mosaic {
        points: Vec<IntPoint>,
        stroke_width: f32,
        block_size: u32,
    },
    /// Coverage from the native text layout, including IME shaping and soft line breaks.
    LaidOutText {
        rect: IntRect,
        text: String,
        mask_size: (u32, u32),
        coverage: std::sync::Arc<[u8]>,
    },
    Text {
        origin: IntPoint,
        text: String,
        font_size: f32,
    },
    Emoji {
        center: IntPoint,
        glyph: String,
        size: f32,
    },
}
#[derive(Clone, Debug, PartialEq)]
pub struct AnnotationItem {
    pub id: u64,
    pub style: AnnotationStyle,
    pub kind: AnnotationKind,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArrowEndpoint {
    Start,
    End,
}

fn distance(p: IntPoint, a: IntPoint, b: IntPoint) -> f64 {
    let (x, y) = (
        f64::from(p.x) - f64::from(a.x),
        f64::from(p.y) - f64::from(a.y),
    );
    let (dx, dy) = (
        f64::from(b.x) - f64::from(a.x),
        f64::from(b.y) - f64::from(a.y),
    );
    let t = ((x * dx + y * dy) / (dx * dx + dy * dy).max(1.)).clamp(0., 1.);
    (x - t * dx).hypot(y - t * dy)
}
fn path_hit(points: &[IntPoint], p: IntPoint, r: f64) -> bool {
    match points {
        [a] => distance(p, *a, *a) <= r,
        _ => points.windows(2).any(|ab| distance(p, ab[0], ab[1]) <= r),
    }
}
/// End point and the two rear corners of the filled arrowhead.
pub fn arrow_head(start: IntPoint, end: IntPoint, width: f32) -> [(f32, f32); 3] {
    let (x, y) = (end.x as f32, end.y as f32);
    let (dx, dy) = (x - start.x as f32, y - start.y as f32);
    let length = dx.hypot(dy).max(f32::EPSILON);
    let head = (width * 4.).max(6.).min(length);
    let (ux, uy) = (dx / length * head, dy / length * head);
    [
        (x, y),
        (x - ux - uy * 0.5, y - uy + ux * 0.5),
        (x - ux + uy * 0.5, y - uy - ux * 0.5),
    ]
}
impl AnnotationKind {
    pub fn has_drawable_geometry(&self) -> bool {
        match self {
            Self::Rectangle { rect } | Self::Ellipse { rect } => !rect.is_empty(),
            Self::Arrow { start, end } => start != end,
            _ => true,
        }
    }
    pub fn bounds(&self) -> IntRect {
        use AnnotationKind::*;
        match self {
            Rectangle { rect } | Ellipse { rect } | LaidOutText { rect, .. } => *rect,
            Arrow { start, end } => nonempty(IntRect::from_points(*start, *end)),
            Brush { points } | Mosaic { points, .. } => {
                let Some(&a) = points.first() else {
                    return IntRect::default();
                };
                let (mut lo, mut hi) = (a, a);
                for p in points {
                    lo.x = lo.x.min(p.x);
                    lo.y = lo.y.min(p.y);
                    hi.x = hi.x.max(p.x);
                    hi.y = hi.y.max(p.y);
                }
                nonempty(IntRect::from_points(lo, hi))
            }
            Text {
                origin,
                text,
                font_size,
            } => {
                let width = text.lines().map(|s| s.chars().count()).max().unwrap_or(0);
                IntRect::new(
                    origin.x,
                    origin.y,
                    (width as f32 * font_size).ceil() as i32,
                    (text.lines().count() as f32 * font_size).ceil() as i32,
                )
            }
            Emoji { center, size, .. } => {
                let side = size.ceil() as i32;
                IntRect::new(
                    center.x.saturating_sub(side / 2),
                    center.y.saturating_sub(side / 2),
                    side,
                    side,
                )
            }
        }
    }
    fn map(&mut self, transform: impl Fn(IntPoint) -> IntPoint, scale: f32) {
        use AnnotationKind::*;
        match self {
            Rectangle { rect } | Ellipse { rect } | LaidOutText { rect, .. } => {
                *rect = IntRect::from_points(
                    transform(IntPoint::new(rect.x, rect.y)),
                    transform(IntPoint::new(rect.right(), rect.bottom())),
                )
            }
            Arrow { start, end } => {
                *start = transform(*start);
                *end = transform(*end)
            }
            Brush { points } | Mosaic { points, .. } => {
                points.iter_mut().for_each(|p| *p = transform(*p))
            }
            Text {
                origin, font_size, ..
            } => {
                *origin = transform(*origin);
                *font_size *= scale
            }
            Emoji { center, size, .. } => {
                *center = transform(*center);
                *size *= scale
            }
        }
    }
}
fn nonempty(r: IntRect) -> IntRect {
    IntRect::new(r.x, r.y, r.width.max(1), r.height.max(1))
}
impl AnnotationItem {
    /// A click with the brush or mosaic produces a disk, whose diameter is editable.
    pub fn bounds(&self) -> IntRect {
        let (points, width) = match &self.kind {
            AnnotationKind::Brush { points } => (points, self.style.stroke_width),
            AnnotationKind::Mosaic {
                points,
                stroke_width,
                ..
            } => (points, *stroke_width),
            _ => return self.kind.bounds(),
        };
        if let Some(p) = points.first()
            && points.iter().all(|q| q == p)
        {
            let side = width.ceil().max(1.) as i32;
            IntRect::new(
                p.x.saturating_sub(side / 2),
                p.y.saturating_sub(side / 2),
                side,
                side,
            )
        } else {
            self.kind.bounds()
        }
    }
    pub fn translate(&mut self, dx: i32, dy: i32) {
        self.kind.map(
            |p| IntPoint::new(p.x.saturating_add(dx), p.y.saturating_add(dy)),
            1.,
        );
    }
    pub fn adjust_endpoint(&mut self, endpoint: ArrowEndpoint, to: IntPoint, area: IntRect) {
        if area.is_empty() {
            return;
        }
        let AnnotationKind::Arrow { start, end } = &mut self.kind else {
            return;
        };
        let point = IntPoint::new(
            to.x.clamp(area.x, area.right()),
            to.y.clamp(area.y, area.bottom()),
        );
        if point
            == match endpoint {
                ArrowEndpoint::Start => *end,
                ArrowEndpoint::End => *start,
            }
        {
            return;
        }
        match endpoint {
            ArrowEndpoint::Start => *start = point,
            ArrowEndpoint::End => *end = point,
        }
    }
    pub fn limit_raster_size(&mut self, projection: f32) {
        let limit = display_size_limit(projection);
        let size = match &mut self.kind {
            AnnotationKind::Emoji { size, .. } => size,
            AnnotationKind::Text { font_size, .. } => font_size,
            AnnotationKind::Mosaic { stroke_width, .. } => stroke_width,
            _ => &mut self.style.stroke_width,
        };
        *size = size.min(limit);
    }

    pub fn resize(&mut self, handle: ResizeHandle, dx: i32, dy: i32, bounds: IntRect) {
        self.resize_projected(handle, dx, dy, bounds, 1.);
    }

    pub fn resize_projected(
        &mut self,
        handle: ResizeHandle,
        dx: i32,
        dy: i32,
        bounds: IntRect,
        projection: f32,
    ) {
        let old = self.bounds();
        if old.is_empty() || old.intersect(bounds).is_none() {
            return;
        }
        if let AnnotationKind::Emoji { center, size, .. } = &mut self.kind
            && handle != ResizeHandle::Move
        {
            let limit = display_size_limit(projection);
            let resized = resize_square(old, handle, dx, dy, bounds, limit);
            *center = IntPoint::new(
                resized.x + resized.width / 2,
                resized.y + resized.height / 2,
            );
            *size = (resized.width as f32).min(limit);
            return;
        }
        let mut new = apply_handle_drag(old, handle, dx, dy, bounds);
        new.x = new.x.min(bounds.right() - 1);
        new.y = new.y.min(bounds.bottom() - 1);
        new.width = new.width.max(1);
        new.height = new.height.max(1);
        let sx = f64::from(new.width) / f64::from(old.width);
        let sy = f64::from(new.height) / f64::from(old.height);
        let scale = if (sx - 1.).abs() > (sy - 1.).abs() {
            sx
        } else {
            sy
        } as f32;
        match &mut self.kind {
            AnnotationKind::Brush { points }
                if points
                    .first()
                    .is_some_and(|p| points.iter().all(|q| q == p)) =>
            {
                self.style.stroke_width *= scale
            }
            AnnotationKind::Mosaic {
                points,
                stroke_width,
                ..
            } if points
                .first()
                .is_some_and(|p| points.iter().all(|q| q == p)) =>
            {
                *stroke_width *= scale
            }
            _ => {}
        }
        self.kind.map(
            |p| {
                IntPoint::new(
                    (f64::from(new.x) + (f64::from(p.x) - f64::from(old.x)) * sx).round() as i32,
                    (f64::from(new.y) + (f64::from(p.y) - f64::from(old.y)) * sy).round() as i32,
                )
            },
            scale,
        );
        if let AnnotationKind::Text { font_size, .. } = &mut self.kind {
            *font_size = font_size.max(1.);
        }
        self.limit_raster_size(projection);
    }
    pub fn hits(&self, p: IntPoint) -> bool {
        self.hits_with_slop(p, 2., 0.)
    }

    pub fn hits_with_slop(&self, p: IntPoint, slop: f64, minimum: f64) -> bool {
        use AnnotationKind::*;
        if !self.kind.has_drawable_geometry() {
            return false;
        }
        let r = (f64::from(self.style.stroke_width) / 2. + slop).max(minimum);
        match &self.kind {
            Rectangle { rect } => {
                let a = IntPoint::new(rect.x, rect.y);
                let b = IntPoint::new(rect.right(), rect.y);
                let c = IntPoint::new(rect.right(), rect.bottom());
                let d = IntPoint::new(rect.x, rect.bottom());
                (self.style.filled && rect.contains(p)) || path_hit(&[a, b, c, d, a], p, r)
            }
            Ellipse { rect } => {
                let (rx, ry) = (f64::from(rect.width) / 2., f64::from(rect.height) / 2.);
                let (dx, dy) = (
                    f64::from(p.x) - f64::from(rect.x) - rx,
                    f64::from(p.y) - f64::from(rect.y) - ry,
                );
                (dx / (rx + r)).hypot(dy / (ry + r)) <= 1.
                    && (self.style.filled
                        || rx <= r
                        || ry <= r
                        || (dx / (rx - r)).hypot(dy / (ry - r)) >= 1.)
            }
            Arrow { start, end } => {
                let head = arrow_head(*start, *end, self.style.stroke_width);
                let mut sides = [0.; 3];
                for i in 0..3 {
                    let (x, y) = head[i];
                    let (nx, ny) = head[(i + 1) % 3];
                    sides[i] = (nx - x) * (p.y as f32 - y) - (ny - y) * (p.x as f32 - x);
                }
                distance(p, *start, *end) <= r
                    || sides.iter().all(|&v| v >= 0.)
                    || sides.iter().all(|&v| v <= 0.)
            }
            Brush { points } => path_hit(points, p, r),
            Mosaic {
                points,
                stroke_width,
                ..
            } => path_hit(
                points,
                p,
                (f64::from(*stroke_width) / 2. + slop).max(minimum),
            ),
            Text { .. } | LaidOutText { .. } | Emoji { .. } => self.kind.bounds().contains(p),
        }
    }
}
fn display_size_limit(projection: f32) -> f32 {
    let limit = MAX_ANNOTATION_SIZE / projection.max(1.);
    if limit * projection > MAX_ANNOTATION_SIZE {
        limit.next_down()
    } else {
        limit
    }
}

fn resize_square(
    old: IntRect,
    handle: ResizeHandle,
    dx: i32,
    dy: i32,
    bounds: IntRect,
    limit: f32,
) -> IntRect {
    use ResizeHandle::*;
    let x: i32 = match handle {
        TopLeft | Left | BottomLeft => -1,
        TopRight | Right | BottomRight => 1,
        _ => 0,
    };
    let y: i32 = match handle {
        TopLeft | Top | TopRight => -1,
        BottomLeft | Bottom | BottomRight => 1,
        _ => 0,
    };
    let axes = x.abs_diff(0) + y.abs_diff(0);
    let signed_side = f64::from(old.width)
        + (f64::from(x) * f64::from(dx) + f64::from(y) * f64::from(dy)) / f64::from(axes);
    // The active edges flip together through the opposite anchor.
    let flip = if signed_side < 0. { -1 } else { 1 };
    let axis = |direction: i32, start: i32, end: i32, lo: i32, hi: i32| {
        let center = (start + (end - start) / 2).clamp(lo, hi - 1);
        let anchor = if direction < 0 { end } else { start }.clamp(lo, hi);
        let sign = direction * flip;
        let room = match sign {
            -1 => anchor - lo,
            1 => hi - anchor,
            _ => (2 * (center - lo) + 1).min(2 * (hi - center)),
        };
        (anchor, center, sign, room)
    };
    let (ax, cx, sx, width) = axis(x, old.x, old.right(), bounds.x, bounds.right());
    let (ay, cy, sy, height) = axis(y, old.y, old.bottom(), bounds.y, bounds.bottom());
    let side =
        (signed_side.abs().round() as i32).clamp(1, width.min(height).min(limit as i32).max(1));
    let position = |anchor: i32, center: i32, direction: i32, lo: i32, hi: i32| {
        let start = match direction {
            -1 => anchor - side,
            1 => anchor,
            _ => center - side / 2,
        };
        start.clamp(lo, hi - side)
    };
    IntRect::new(
        position(ax, cx, sx, bounds.x, bounds.right()),
        position(ay, cy, sy, bounds.y, bounds.bottom()),
        side,
        side,
    )
}

#[derive(Debug)]
enum Change {
    Insert(usize, AnnotationItem),
    Remove(usize),
    Replace(usize, AnnotationItem),
    Restore(Vec<AnnotationItem>),
}
impl Change {
    fn offset(&mut self, dx: i32, dy: i32) {
        match self {
            Self::Insert(_, item) | Self::Replace(_, item) => item.translate(dx, dy),
            Self::Restore(items) => items.iter_mut().for_each(|item| item.translate(dx, dy)),
            Self::Remove(_) => {}
        }
    }

    fn apply(self, items: &mut Vec<AnnotationItem>) -> Self {
        match self {
            Self::Insert(index, item) => {
                items.insert(index, item);
                Self::Remove(index)
            }
            Self::Remove(index) => Self::Insert(index, items.remove(index)),
            Self::Replace(index, item) => {
                Self::Replace(index, std::mem::replace(&mut items[index], item))
            }
            Self::Restore(previous) => Self::Restore(std::mem::replace(items, previous)),
        }
    }
}
#[derive(Default, Debug)]
pub struct AnnotationDocument {
    items: Arc<Vec<AnnotationItem>>,
    undo: Vec<Change>,
    redo: Vec<Change>,
}
impl AnnotationDocument {
    /// An unshifted preview shares the committed geometry but owns no history.
    /// Mutating either document detaches its items, including freehand points.
    pub fn offset_copy(&self, dx: i32, dy: i32) -> Self {
        let mut result = Self {
            items: self.items.clone(),
            undo: Vec::new(),
            redo: Vec::new(),
        };
        result.offset(dx, dy);
        result
    }

    /// Move the coordinate system, including positions stored for undo and redo.
    pub fn offset(&mut self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        for item in Arc::make_mut(&mut self.items) {
            item.translate(dx, dy);
        }
        for change in self.undo.iter_mut().chain(&mut self.redo) {
            change.offset(dx, dy);
        }
    }

    pub fn scaled_copy(&self, factor: f32) -> Self {
        let mut result = self.offset_copy(0, 0);
        for item in Arc::make_mut(&mut result.items) {
            item.kind.map(
                |p| {
                    IntPoint::new(
                        (p.x as f32 * factor).round() as _,
                        (p.y as f32 * factor).round() as _,
                    )
                },
                factor,
            );
            item.style.stroke_width *= factor;
            if let AnnotationKind::Mosaic {
                stroke_width,
                block_size,
                ..
            } = &mut item.kind
            {
                *stroke_width *= factor;
                *block_size = (*block_size as f32 * factor).round().clamp(1., 1024.) as _;
            }
        }
        result
    }
    pub fn items(&self) -> &[AnnotationItem] {
        &self.items
    }
    /// Commit the finished gesture. Pointer previews stay outside the document.
    pub fn push_gesture(&mut self, item: AnnotationItem) -> bool {
        if !item.kind.has_drawable_geometry() || self.items.iter().any(|v| v.id == item.id) {
            return false;
        }
        self.commit(Change::Insert(self.items.len(), item));
        true
    }
    pub fn push(&mut self, item: AnnotationItem) -> bool {
        self.push_gesture(item)
    }
    pub fn move_item(&mut self, id: u64, dx: i32, dy: i32) -> bool {
        self.translate_item(id, dx, dy)
    }
    pub fn update_item(&mut self, item: AnnotationItem) -> bool {
        let Some(i) = self.items.iter().position(|v| v.id == item.id) else {
            return false;
        };
        if !item.kind.has_drawable_geometry() || self.items[i] == item {
            return false;
        }
        self.commit(Change::Replace(i, item));
        true
    }
    pub fn translate_item(&mut self, id: u64, dx: i32, dy: i32) -> bool {
        let Some(mut item) = self.items.iter().find(|v| v.id == id).cloned() else {
            return false;
        };
        item.translate(dx, dy);
        self.update_item(item)
    }
    pub fn move_arrow_endpoint(
        &mut self,
        id: u64,
        endpoint: ArrowEndpoint,
        to: IntPoint,
        area: IntRect,
    ) -> bool {
        if area.is_empty() {
            return false;
        }
        let Some(mut item) = self.items.iter().find(|item| item.id == id).cloned() else {
            return false;
        };
        item.adjust_endpoint(endpoint, to, area);
        self.update_item(item)
    }
    pub fn resize_item(
        &mut self,
        id: u64,
        handle: ResizeHandle,
        dx: i32,
        dy: i32,
        bounds: IntRect,
    ) -> bool {
        let Some(mut item) = self.items.iter().find(|v| v.id == id).cloned() else {
            return false;
        };
        item.resize(handle, dx, dy, bounds);
        self.update_item(item)
    }
    pub fn hit_test(&self, p: IntPoint) -> Option<u64> {
        self.items
            .iter()
            .rev()
            .find(|item| item.hits(p))
            .map(|item| item.id)
    }
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn remove_item(&mut self, id: u64) -> bool {
        let Some(index) = self.items.iter().position(|i| i.id == id) else {
            return false;
        };
        self.commit(Change::Remove(index));
        true
    }
    pub fn clear(&mut self) {
        if !self.items.is_empty() {
            self.commit(Change::Restore(Vec::new()));
        }
    }
    fn commit(&mut self, change: Change) {
        self.undo.push(change.apply(Arc::make_mut(&mut self.items)));
        self.redo.clear();
    }

    pub fn undo(&mut self) -> bool {
        let Some(change) = self.undo.pop() else {
            return false;
        };
        self.redo.push(change.apply(Arc::make_mut(&mut self.items)));
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(change) = self.redo.pop() else {
            return false;
        };
        self.undo.push(change.apply(Arc::make_mut(&mut self.items)));
        true
    }
}
