use super::*;

impl Rect {
    const MIN_WIDTH: u32 = 2;
    const MIN_HEIGHT: u32 = 4;

    pub(super) fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    pub(super) fn intersection(self, b: Self) -> Option<Self> {
        let r = Self {
            left: self.left.max(b.left),
            top: self.top.max(b.top),
            right: self.right.min(b.right),
            bottom: self.bottom.min(b.bottom),
        };
        (r.left < r.right && r.top < r.bottom).then_some(r)
    }

    pub(super) fn contains(self, x: u32, y: u32) -> bool {
        (self.left..self.right).contains(&x) && (self.top..self.bottom).contains(&y)
    }

    pub(super) fn usable(self) -> bool {
        self.width() >= Self::MIN_WIDTH && self.height() >= Self::MIN_HEIGHT
    }

    fn encloses(self, b: Self) -> bool {
        self.left <= b.left && self.top <= b.top && self.right >= b.right && self.bottom >= b.bottom
    }

    // After each cut keep every maximal free rectangle. A smaller contained
    // rectangle can never survive a later cut better than its parent.
    pub(super) fn exclude(self, obstacles: &[Self]) -> Option<Self> {
        let mut free = vec![self];
        let mut next = Vec::new();
        for cut in obstacles.iter().filter_map(|r| self.intersection(*r)) {
            for area in free.drain(..) {
                let Some(overlap) = area.intersection(cut) else {
                    next.push(area);
                    continue;
                };
                for part in [
                    Self {
                        bottom: overlap.top,
                        ..area
                    },
                    Self {
                        top: overlap.bottom,
                        ..area
                    },
                    Self {
                        right: overlap.left,
                        ..area
                    },
                    Self {
                        left: overlap.right,
                        ..area
                    },
                ] {
                    if part.usable() && !next.iter().any(|r| r.encloses(part)) {
                        next.retain(|r| !part.encloses(*r));
                        next.push(part);
                    }
                }
            }
            std::mem::swap(&mut free, &mut next);
            if free.is_empty() {
                return None;
            }
        }
        free.into_iter().max_by_key(|r| {
            (
                r.width() * r.height(),
                r.width(),
                u32::MAX - r.top,
                u32::MAX - r.left,
            )
        })
    }

    pub(super) fn split(self, other: Self) -> (Self, Self) {
        let Some(shared) = self.intersection(other) else {
            return (self, other);
        };
        let y = u32::midpoint(shared.top, shared.bottom);
        let x = u32::midpoint(shared.left, shared.right);
        let above = self.top + self.bottom <= other.top + other.bottom;
        let left = self.left + self.right <= other.left + other.right;
        let stack = |y| {
            if above {
                (Self { bottom: y, ..self }, Self { top: y, ..other })
            } else {
                (Self { top: y, ..self }, Self { bottom: y, ..other })
            }
        };
        let pair = |x| {
            if left {
                (Self { right: x, ..self }, Self { left: x, ..other })
            } else {
                (Self { left: x, ..self }, Self { right: x, ..other })
            }
        };
        let rows = shared.height() * self.width().min(other.width())
            <= shared.width() * self.height().min(other.height());
        let viable = |(a, b): (Self, Self)| a.usable() && b.usable();
        // Prefer either usable midpoint to an off-center split.
        if viable(stack(y)) && (rows || !viable(pair(x))) {
            return stack(y);
        }
        if viable(pair(x)) {
            return pair(x);
        }
        // Clamp to the closest legal edge within the overlap. If neither
        // axis fits, the caller re-reserves every unusable half.
        let (upper, lower) = if above { (self, other) } else { (other, self) };
        let (first, last) = if left { (self, other) } else { (other, self) };
        let shift = |mid: u32, start: u32, end: u32, min: u32| {
            (end >= start + 2 * min).then(|| mid.clamp(start + min, end - min))
        };
        let vertical = shift(y, upper.top, lower.bottom, Self::MIN_HEIGHT).map(stack);
        let horizontal = shift(x, first.left, last.right, Self::MIN_WIDTH).map(pair);
        if rows {
            vertical.or(horizontal).unwrap_or_else(|| stack(y))
        } else {
            horizontal.or(vertical).unwrap_or_else(|| pair(x))
        }
    }

    // Keep distinct graphic runs separate, including two on the same column.
    // Coalesce identical runs across adjacent columns to keep flat icons cheap.
    pub(super) fn paragraph_area(
        self,
        image: &RgbaImage,
        masks: &[Rect],
        paper: Rgba<u8>,
    ) -> Option<Self> {
        if masks.len() < 2 {
            return Some(self);
        }
        let mut graphics: Vec<Self> = Vec::new();
        for x in self.left..self.right {
            let mut start = self.top;
            for y in self.top..=self.bottom {
                if y < self.bottom
                    && !masks.iter().any(|m| m.contains(x, y))
                    && distance(*image.get_pixel(x, y), paper) > 32
                {
                    continue;
                }
                if y - start >= 3 {
                    if let Some(last) = graphics.last_mut()
                        && last.right == x
                        && last.top == start
                        && last.bottom == y
                    {
                        last.right += 1;
                    } else {
                        graphics.push(Self {
                            left: x,
                            right: x + 1,
                            top: start,
                            bottom: y,
                        });
                    }
                }
                start = y + 1;
            }
        }
        self.exclude(&graphics)
    }

    pub(super) fn pixels(self) -> impl Iterator<Item = (u32, u32)> {
        (self.top..self.bottom).flat_map(move |y| (self.left..self.right).map(move |x| (x, y)))
    }
}
