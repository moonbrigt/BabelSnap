//! Recover page reading order without guessing the contents of OCR boxes.
//! The same four boxes can be two columns or two rows of a table. Only
//! consult the source pixels when the boxes admit a stable vertical gutter.
use std::ops::Range;

use super::{OcrLine, paragraph_before, reading};

#[cfg(test)]
#[path = "ocr_layout/tests.rs"]
mod tests;

pub struct OcrPage {
    rows: Vec<OcrLine>,
    columns: Option<Columns>,
    estimated: bool,
}

impl OcrPage {
    pub fn new(lines: Vec<OcrLine>) -> Self {
        let rows = reading::rows(lines);
        let estimated = rows.iter().any(|l| l.bounds.estimated);
        let columns = if estimated {
            None
        } else {
            Columns::find(&rows)
        };
        Self {
            rows,
            columns,
            estimated,
        }
    }

    pub fn needs_pixels(&self) -> bool {
        self.columns.is_some()
    }

    /// With missing or invalid pixels retain row order. A frame is borrowed
    /// only for this call and never retained in recognition results.
    pub fn finish(mut self, rgba: Option<(u32, u32, &[u8])>) -> (Vec<OcrLine>, String) {
        if let Some(columns) = self.columns
            && let Some((width, height, data)) = rgba
            && let Some(pixels) = Pixels::new(width, height, data)
            && columns.confirmed(&pixels)
        {
            // Keep the original order within each column. Sorting by the
            // exact x coordinate would invert lines with small OCR jitter.
            self.rows[columns.body].sort_by_key(|l| l.bounds.bounding_rect().0 >= columns.right);
        }
        let mut text = String::new();
        for (i, line) in self.rows.iter().enumerate() {
            if i > 0 {
                text.push('\n');
                if !self.estimated && paragraph_before(&self.rows[i - 1], line) {
                    text.push('\n');
                }
            }
            text.push_str(&line.text);
        }
        (self.rows, text)
    }
}

struct Columns {
    body: Range<usize>,
    left: f64,
    right: f64,
    top: f64,
    bottom: f64,
    staggered: bool,
}

impl Columns {
    fn find(rows: &[OcrLine]) -> Option<Self> {
        if rows.len() < 4 {
            return None;
        }
        let mut left = f64::INFINITY;
        let mut right = f64::NEG_INFINITY;
        for line in rows {
            let (x, y, width, height) = line.bounds.bounding_rect();
            if ![x, y, width, height].into_iter().all(f64::is_finite) || width <= 0. || height <= 0.
            {
                return None;
            }
            left = left.min(x);
            right = right.max(x + width);
        }
        // A spanning heading or footer should remain above/below both
        // columns. Interior spans break the gutter and veto this layout.
        let narrow = |(i, line): (usize, &OcrLine)| {
            let (_, top, _, h) = line.bounds.bounding_rect();
            rows[i.saturating_sub(1)..(i + 2).min(rows.len())]
                .iter()
                .all(|other| {
                    let (_, y, width, height) = other.bounds.bounding_rect();
                    width < (right - left) * 0.64
                        || (top + h).min(y + height) - top.max(y) < h.min(height) * 0.7
                })
        };
        let body = rows.iter().enumerate().position(narrow)?
            ..rows.iter().enumerate().rposition(narrow)? + 1;
        if body.len() < 4 {
            return None;
        }
        let mut rects: Vec<_> = rows[body.clone()]
            .iter()
            .map(|l| l.bounds.bounding_rect())
            .collect();
        rects.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut edge = f64::NEG_INFINITY;
        let mut best = None;
        let mut gap = 0.;
        for (i, &(x, _, w, _)) in rects.iter().enumerate() {
            if i >= 2 && rects.len() - i >= 2 && x - edge > gap {
                best = Some((i, edge, x));
                gap = x - edge;
            }
            edge = edge.max(x + w);
        }
        let (i, left, right) = best?;
        let mut heights: Vec<_> = rects.iter().map(|r| r.3).collect();
        let h = *heights
            .select_nth_unstable_by(rects.len() / 2, f64::total_cmp)
            .1;
        if gap < h.max(9.) {
            return None;
        }
        let mut sides = [Vec::new(), Vec::new()];
        let mut numeric = [0_usize; 2];
        for line in &rows[body.clone()] {
            let (x, y, _, height) = line.bounds.bounding_rect();
            let side = usize::from(x >= right);
            let anchor = if side == 0 { rects[0].0 } else { right };
            if x - anchor > h * 1.6 {
                return None;
            }
            if line.text.trim().starts_with(|c: char| c.is_numeric()) {
                numeric[side] += 1;
            }
            sides[side].push((y, y + height));
        }
        for (side, n) in sides.iter().zip(numeric) {
            if n * 2 > side.len()
                || side.windows(2).any(|pair| {
                    let advance = pair[1].0 - pair[0].0;
                    advance < h * 0.48 || advance > h * 5.
                })
            {
                return None;
            }
        }
        let [a, b] = sides;
        let top = a[0].0.min(b[0].0);
        let last_a = a.last()?.1;
        let last_b = b.last()?.1;
        if last_a.min(last_b) - a[0].0.max(b[0].0) < h * 1.25 {
            return None;
        }
        // Borderless tables and menus normally share baselines. Require
        // repeated, substantial offsets before accepting an unruled gutter.
        let staggered = i.min(rects.len() - i) >= 3
            && gap >= h * 2.
            && a.iter()
                .zip(&b)
                .filter(|(l, r)| (l.0 - r.0).abs() > h * 0.7)
                .count()
                >= 2;
        Some(Self {
            body,
            left,
            right,
            top,
            bottom: last_a.max(last_b),
            staggered,
        })
    }

    fn confirmed(&self, image: &Pixels<'_>) -> bool {
        let top = (self.top.floor() as usize).max(3);
        let bottom = (self.bottom.ceil() as usize).min(image.height - 3);
        let left = (self.left.ceil() as usize).clamp(3, image.width - 3);
        let right = (self.right.floor() as usize).clamp(3, image.width - 3);
        if top >= bottom || right.saturating_sub(left) < 9 {
            return false;
        }
        let columns = left + 3..right - 3;
        let rows = top..bottom;
        let sampled = rows.clone().step_by((rows.len() / 64).max(1));
        // A vertical stroke at most a few pixels wide, present across
        // most of the text band. A crossing rule indicates a grid.
        let divider = columns.clone().find(|&x| {
            let mut misses = 0;
            for y in sampled.clone() {
                if !image.stroke(x, y, 3, 0) {
                    misses += 1;
                    if misses * 4 > sampled.len() {
                        return false;
                    }
                }
            }
            true
        });
        if divider.is_none() && !self.staggered {
            return false;
        }
        let center = divider.unwrap_or(left.midpoint(right));
        let radius = center.min(image.width - center - 1).min(12);
        // The two samples must clear both edges of a rule. Increase
        // their separation for thick grids, clipping each scan to the
        // image so a divider near a crop boundary stays safe.
        if [3, 6, 12].into_iter().any(|offset| {
            let first = top.max(offset);
            let end = bottom.min(image.height.saturating_sub(offset));
            (first..end).any(|y| {
                (center - radius..=center + radius)
                    .filter(|&x| image.stroke(x, y, 0, offset))
                    .count()
                    * 4
                    >= (2 * radius + 1) * 3
            })
        }) {
            return false;
        }
        divider.is_some()
            || sampled.clone().all(|y| {
                columns
                    .clone()
                    .step_by(3)
                    .all(|x| image.level(x, y).abs_diff(image.level(center, y)) <= 12)
            })
    }
}

struct Pixels<'a> {
    width: usize,
    height: usize,
    data: &'a [u8],
}

impl<'a> Pixels<'a> {
    fn new(width: u32, height: u32, data: &'a [u8]) -> Option<Self> {
        let (width, height) = (width as usize, height as usize);
        (width >= 9 && height >= 9 && width.checked_mul(height)?.checked_mul(4)? == data.len())
            .then_some(Self {
                width,
                height,
                data,
            })
    }

    fn level(&self, x: usize, y: usize) -> u16 {
        let p = &self.data[(y * self.width + x) * 4..];
        (u16::from(p[0]) + 2 * u16::from(p[1]) + u16::from(p[2])) / 4
    }

    fn stroke(&self, x: usize, y: usize, dx: usize, dy: usize) -> bool {
        let value = self.level(x, y);
        let before = self.level(x - dx, y - dy);
        let after = self.level(x + dx, y + dy);
        value.abs_diff(before) >= 14 && value.abs_diff(after) >= 14 && before.abs_diff(after) <= 12
    }
}
