use super::{IntPoint, IntRect, ResizeHandle, apply_handle_drag};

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
    pub fn resize(&mut self, handle: ResizeHandle, dx: i32, dy: i32, bounds: IntRect) {
        let old = self.bounds();
        let new = apply_handle_drag(old, handle, dx, dy, bounds);
        if old.is_empty() || new.is_empty() {
            return;
        }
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
    }
    pub fn hits(&self, p: IntPoint) -> bool {
        use AnnotationKind::*;
        let r = f64::from(self.style.stroke_width) / 2. + 2.;
        match &self.kind {
            Rectangle { rect } => {
                let a = IntPoint::new(rect.x, rect.y);
                let b = IntPoint::new(rect.right(), rect.y);
                let c = IntPoint::new(rect.right(), rect.bottom());
                let d = IntPoint::new(rect.x, rect.bottom());
                (self.style.filled && rect.contains(p)) || path_hit(&[a, b, c, d, a], p, r)
            }
            Ellipse { rect } => {
                if rect.is_empty() {
                    return false;
                }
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
                    || (start != end
                        && (sides.iter().all(|&v| v >= 0.) || sides.iter().all(|&v| v <= 0.)))
            }
            Brush { points } => path_hit(points, p, r),
            Mosaic {
                points,
                stroke_width,
                ..
            } => path_hit(points, p, f64::from(*stroke_width) / 2. + 2.),
            Text { .. } | LaidOutText { .. } | Emoji { .. } => self.kind.bounds().contains(p),
        }
    }
}
#[derive(Debug)]
enum Undo {
    Added,
    Replaced(usize, AnnotationItem),
    Removed(usize, AnnotationItem),
    Cleared(Vec<AnnotationItem>),
}
#[derive(Default, Debug)]
pub struct AnnotationDocument {
    items: Vec<AnnotationItem>,
    undo: Vec<Undo>,
}
impl AnnotationDocument {
    /// Copy committed gestures into a viewport or cropped output coordinate system.
    pub fn offset_copy(&self, dx: i32, dy: i32) -> Self {
        let mut items = self.items.clone();
        for item in &mut items {
            item.kind.map(
                |p| IntPoint::new(p.x.saturating_add(dx), p.y.saturating_add(dy)),
                1.,
            );
        }
        Self {
            items,
            undo: Vec::new(),
        }
    }
    pub fn scaled_copy(&self, factor: f32) -> Self {
        let mut result = self.offset_copy(0, 0);
        for item in &mut result.items {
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
        if self.items.iter().any(|v| v.id == item.id) {
            return false;
        }
        self.items.push(item);
        self.undo.push(Undo::Added);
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
        if self.items[i] == item {
            return false;
        }
        self.undo.push(Undo::Replaced(
            i,
            std::mem::replace(&mut self.items[i], item),
        ));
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
        self.undo
            .push(Undo::Removed(index, self.items.remove(index)));
        true
    }
    pub fn clear(&mut self) {
        if !self.items.is_empty() {
            self.undo
                .push(Undo::Cleared(std::mem::take(&mut self.items)))
        }
    }
    pub fn undo(&mut self) -> bool {
        match self.undo.pop() {
            None => return false,
            Some(Undo::Added) => {
                self.items.pop();
            }
            Some(Undo::Replaced(i, item)) => self.items[i] = item,
            Some(Undo::Removed(i, item)) => self.items.insert(i, item),
            Some(Undo::Cleared(items)) => self.items = items,
        }
        true
    }
}
