#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct IntPoint {
    pub x: i32,
    pub y: i32,
}
impl IntPoint {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct IntRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}
impl IntRect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
    pub fn from_points(a: IntPoint, b: IntPoint) -> Self {
        Self::new(
            a.x.min(b.x),
            a.y.min(b.y),
            a.x.abs_diff(b.x).min(i32::MAX as u32) as i32,
            a.y.abs_diff(b.y).min(i32::MAX as u32) as i32,
        )
    }
    pub fn right(self) -> i32 {
        self.x.saturating_add(self.width)
    }
    pub fn bottom(self) -> i32 {
        self.y.saturating_add(self.height)
    }
    pub fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }
    pub fn contains(self, p: IntPoint) -> bool {
        (self.x..self.right()).contains(&p.x) && (self.y..self.bottom()).contains(&p.y)
    }
    pub fn intersect(self, other: Self) -> Option<Self> {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let r = Self::new(
            x,
            y,
            self.right().min(other.right()).saturating_sub(x),
            self.bottom().min(other.bottom()).saturating_sub(y),
        );
        (!r.is_empty()).then_some(r)
    }
    pub fn clamp_to(self, bounds: Self) -> Self {
        if bounds.is_empty() {
            return Self::new(bounds.x, bounds.y, 0, 0);
        }
        let x = self.x.clamp(bounds.x, bounds.right());
        let y = self.y.clamp(bounds.y, bounds.bottom());
        Self::new(
            x,
            y,
            self.right().clamp(x, bounds.right()) - x,
            self.bottom().clamp(y, bounds.bottom()) - y,
        )
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    Move,
}
pub fn apply_handle_drag(
    rect: IntRect,
    handle: ResizeHandle,
    dx: i32,
    dy: i32,
    bounds: IntRect,
) -> IntRect {
    use ResizeHandle::*;
    if rect.is_empty() || bounds.is_empty() {
        return rect.clamp_to(bounds);
    }
    if handle == Move {
        let r = rect.clamp_to(bounds);
        if r.is_empty() {
            return r;
        }
        return IntRect::new(
            r.x.saturating_add(dx)
                .clamp(bounds.x, bounds.right() - r.width),
            r.y.saturating_add(dy)
                .clamp(bounds.y, bounds.bottom() - r.height),
            r.width,
            r.height,
        );
    }
    let mut a = IntPoint::new(rect.x, rect.y);
    let mut b = IntPoint::new(rect.right(), rect.bottom());
    if matches!(handle, TopLeft | Left | BottomLeft) {
        a.x = a.x.saturating_add(dx).clamp(bounds.x, bounds.right())
    }
    if matches!(handle, TopRight | Right | BottomRight) {
        b.x = b.x.saturating_add(dx).clamp(bounds.x, bounds.right())
    }
    if matches!(handle, TopLeft | Top | TopRight) {
        a.y = a.y.saturating_add(dy).clamp(bounds.y, bounds.bottom())
    }
    if matches!(handle, BottomLeft | Bottom | BottomRight) {
        b.y = b.y.saturating_add(dy).clamp(bounds.y, bounds.bottom())
    }
    IntRect::from_points(a, b)
}
