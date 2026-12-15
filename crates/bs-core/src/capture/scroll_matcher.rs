#[path = "scroll_anchors.rs"]
mod anchors;
#[path = "scroll_viewport.rs"]
mod viewport;
use super::IntRect;
use serde::Serialize;
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Rgba,
    Bgra,
}
#[derive(Clone, Copy, Debug)]
pub struct FrameView<'a> {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub pixels: &'a [u8],
    pub format: PixelFormat,
}
impl<'a> FrameView<'a> {
    pub fn rgba(width: u32, height: u32, pixels: &'a [u8]) -> Self {
        Self {
            width,
            height,
            stride: (width as usize).saturating_mul(4),
            pixels,
            format: PixelFormat::Rgba,
        }
    }
    pub fn is_valid(self) -> bool {
        self.width > 0
            && self.height > 0
            && u64::from(self.width) * u64::from(self.height) <= 32_000_000
            && (self.width as usize).checked_mul(4).is_some_and(|row| {
                self.stride >= row
                    && (self.height as usize - 1)
                        .checked_mul(self.stride)
                        .and_then(|n| n.checked_add(row))
                        .is_some_and(|n| n <= self.pixels.len())
            })
    }
    pub(super) fn rows(self) -> impl Iterator<Item = &'a [u8]> {
        (0..self.height as usize).map(move |y| self.row(y))
    }
    fn row(self, y: usize) -> &'a [u8] {
        &self.pixels[y * self.stride..y * self.stride + self.width as usize * 4]
    }
    fn subview(self, rect: IntRect) -> Self {
        let offset = rect.y as usize * self.stride + rect.x as usize * 4;
        Self {
            width: rect.width as u32,
            height: rect.height as u32,
            pixels: &self.pixels[offset..],
            ..self
        }
    }
    fn gray(self, p: &[u8; 4]) -> u8 {
        let (r, b) = if self.format == PixelFormat::Rgba {
            (p[0], p[2])
        } else {
            (p[2], p[0])
        };
        let gray = (77 * u32::from(r) + 150 * u32::from(p[1]) + 29 * u32::from(b) + 128) >> 8;
        ((gray * u32::from(p[3]) + 127) / 255) as u8
    }
    fn luminance(self) -> Vec<u8> {
        self.rows()
            .flat_map(|row| row.as_chunks::<4>().0)
            .map(|p| self.gray(p))
            .collect()
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum ScrollMatchOutcome {
    Matched {
        shift_px: u32,
        seam_in_prev: u32,
        seam_in_next: u32,
        score: f32,
    },
    Stationary,
    NoOverlap,
}

fn sample(i: usize, n: usize, len: usize) -> usize {
    if n < 2 { 0 } else { i * (len - 1) / (n - 1) }
}
fn votes(active: usize) -> usize {
    (active * 3).div_ceil(5)
}
#[derive(Default)]
struct Totals {
    n: f64,
    a: f64,
    b: f64,
    aa: f64,
    bb: f64,
    ab: f64,
}
impl Totals {
    fn add(&mut self, p: i32, q: i32) {
        let (a, b) = (f64::from(p), f64::from(q));
        self.n += 1.;
        self.a += a;
        self.b += b;
        self.aa += a * a;
        self.bb += b * b;
        self.ab += a * b;
    }
    fn centered(&self) -> [f64; 3] {
        let n = self.n.max(1.);
        [
            self.aa - self.a * self.a / n,
            self.bb - self.b * self.b / n,
            self.ab - self.a * self.b / n,
        ]
    }
    fn correlation(&self) -> f64 {
        let [a, b, c] = self.centered();
        if a * b > 0. { c / (a * b).sqrt() } else { 0. }
    }
}
#[derive(Clone, Copy)]
struct Score {
    correlation: f64,
    error: f64,
    inliers: f64,
    smooth: bool,
}
impl Score {
    fn reliable(self) -> bool {
        if self.smooth {
            self.correlation >= 0.55 && self.error <= 6. && self.inliers >= 0.90
        } else {
            self.correlation >= 0.72
        }
    }
    fn quality(self) -> f64 {
        self.correlation + self.inliers * 0.18 - self.error.min(64.) / 320.
    }
}
const MIN_OVERLAP: usize = 16;
const SHORT_OVERLAP_END: usize = 24;

struct Pair {
    a: Vec<u8>,
    b: Vec<u8>,
    w: usize,
    h: usize,
    span: Range<usize>,
}
impl Pair {
    fn bands(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        let w = self.span.len();
        let count = match w {
            0..60 => 1,
            60..150 => 3,
            150..900 => 5,
            _ => 7,
        };
        (0..count)
            .map(move |i| self.span.start + w * i / count..self.span.start + w * (i + 1) / count)
    }
    fn stationary(&self, body: &Range<usize>) -> bool {
        let tolerance = (body.len() * self.span.len() / 30_000).max(4);
        let mut changed = 0;
        let mut min_x = self.w;
        let mut max_x = 0;
        for y in body.clone() {
            let row = y * self.w;
            for x in self.span.clone() {
                if self.a[row + x].abs_diff(self.b[row + x]) <= 2 {
                    continue;
                }
                changed += 1;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                if changed > tolerance && max_x - min_x >= 4 {
                    return false;
                }
            }
        }
        true
    }

    fn verifies_overlap(&self, body: &Range<usize>, dy: i32) -> bool {
        let shift = dy.unsigned_abs() as usize;
        if shift >= body.len() {
            return false;
        }
        let overlap = body.len() - shift;
        let pixels = (overlap * self.span.len()) as u64;
        let mut error = 0u64;
        let mut edge_error = 0u64;
        let mut energy = 0u64;
        let mut conflicting_rows = 0;
        for y in body.start..body.end - shift {
            let a = (y + dy.max(0) as usize) * self.w;
            let b = (y + (-dy).max(0) as usize) * self.w;
            let mut conflict = 0;
            for x in self.span.clone() {
                let (p, q) = (self.a[a + x], self.b[b + x]);
                let diff = p.abs_diff(q);
                error += u64::from(diff);
                conflict += usize::from(diff > 40);
                if x > self.span.start {
                    let ga = i32::from(p) - i32::from(self.a[a + x - 1]);
                    let gb = i32::from(q) - i32::from(self.b[b + x - 1]);
                    energy += u64::from(ga.unsigned_abs().max(gb.unsigned_abs()));
                    edge_error += u64::from(ga.abs_diff(gb));
                }
            }
            if error > pixels * 8 {
                return false;
            }
            conflicting_rows += usize::from(conflict > 1);
        }
        // Sparse text: even a handful of conflicting glyph rows disqualifies
        // the offset. A dense feed can have an independently animated sidebar.
        edge_error <= energy / 3 + pixels / 3 && (energy > pixels * 6 || conflicting_rows <= 2)
    }
    // Luminance error, horizontal edge error, horizontal edge energy and strongest edge.
    fn row_difference(&self, ay: usize, by: usize) -> [f64; 4] {
        let mut sums = [0u64; 3];
        let mut max_edge = 0;
        for x in self.span.clone() {
            let (i, j) = (ay * self.w + x, by * self.w + x);
            sums[0] += u64::from(self.a[i].abs_diff(self.b[j]));
            if x > self.span.start {
                let a = i32::from(self.a[i]) - i32::from(self.a[i - 1]);
                let b = i32::from(self.b[j]) - i32::from(self.b[j - 1]);
                let e = a.abs().max(b.abs());
                sums[1] += u64::from(a.abs_diff(b));
                sums[2] += e as u64;
                max_edge = max_edge.max(e);
            }
        }
        let [a, b, c] = sums.map(|n| n as f64 / self.span.len() as f64);
        [a, b, c, f64::from(max_edge)]
    }
    fn fixed(&self, y: usize) -> bool {
        let [error, edge, energy, max] = self.row_difference(y, y);
        error <= 6. && edge <= 4. && (max < 24. || edge <= 1.5 + energy * 0.20)
    }
    fn body(&self) -> Range<usize> {
        let min = self.h.min(64.max((self.h * 6).div_ceil(10)));
        let mut range = 0..self.h;
        while range.len() > min {
            let top = self.fixed(range.start);
            let bottom = self.fixed(range.end - 1);
            if !top && !bottom {
                break;
            }
            if top {
                range.start += 1
            }
            if bottom && range.len() > min {
                range.end -= 1
            }
        }
        range
    }
    fn project(&self, data: &[u8], band: &Range<usize>, body: &Range<usize>) -> Vec<[i32; 6]> {
        body.clone()
            .map(|y| {
                let mut row = [0; 6];
                for cell in 0..3 {
                    let start = band.start + band.len() * cell / 3;
                    let end = band.start + band.len() * (cell + 1) / 3;
                    let taps = (end - start).min(48);
                    for j in 0..taps {
                        let x = start + sample(j, taps, end - start);
                        let v = i32::from(data[y * self.w + x]);
                        row[cell * 2] += v;
                        row[cell * 2 + 1] += 2
                            * (i32::from(data[(y + 1).min(body.end - 1) * self.w + x]) - v).abs()
                            + (i32::from(data[y * self.w + (x + 1).min(end - 1)]) - v).abs();
                    }
                    for value in &mut row[cell * 2..cell * 2 + 2] {
                        *value = *value * 4 / taps.max(1) as i32;
                    }
                }
                row
            })
            .collect()
    }
    fn score(
        &self,
        band: &Range<usize>,
        body: &Range<usize>,
        dy: i32,
        dx: i32,
        limits: (usize, usize),
    ) -> Option<Score> {
        let rows = body.len().checked_sub(dy.unsigned_abs() as usize + 1)?;
        let cols = band.len().checked_sub(dx.unsigned_abs() as usize)?;
        if rows == 0 || cols == 0 {
            return None;
        }
        let (nr, nc) = (rows.min(limits.0), cols.min(limits.1));
        let mut vertical = Totals::default();
        let mut horizontal = Totals::default();
        let (mut textured, mut error, mut inliers) = (0, 0, 0);
        for row in 0..nr {
            let y = body.start + sample(row, nr, rows);
            let a = (y + dy.max(0) as usize) * self.w + band.start + dx.max(0) as usize;
            let b = (y + (-dy).max(0) as usize) * self.w + band.start + (-dx).max(0) as usize;
            let mut energy = 0;
            for col in 0..nc {
                let x = sample(col, nc, cols);
                let (p, q) = (i32::from(self.a[a + x]), i32::from(self.b[b + x]));
                let (v, w) = (
                    i32::from(self.a[a + x + self.w]) - p,
                    i32::from(self.b[b + x + self.w]) - q,
                );
                vertical.add(v, w);
                energy += v.abs().min(w.abs());
                if x + 1 < cols {
                    horizontal.add(
                        i32::from(self.a[a + x + 1]) - p,
                        i32::from(self.b[b + x + 1]) - q,
                    )
                }
                error += (p - q).abs();
                inliers += i32::from((p - q).abs() <= 12);
            }
            textured += usize::from(energy >= 1.max(nc as i32 / 6));
        }
        let n = (nr * nc) as f64;
        let [va, vb, vc] = vertical.centered();
        let [ha, hb, hc] = horizontal.centered();
        if textured < 4 || va.min(vb) < n * 0.05 {
            return None;
        }
        Some(Score {
            correlation: ((vc + hc) / ((va + ha) * (vb + hb)).sqrt()).clamp(-1., 1.),
            error: f64::from(error) / n,
            inliers: f64::from(inliers) / n,
            smooth: (va + ha).min(vb + hb) < n * 4. || va.min(vb) < n,
        })
    }
    fn band_peak(
        &self,
        band: &Range<usize>,
        body: &Range<usize>,
        max: i32,
    ) -> Option<(i32, Score)> {
        let a = self.project(&self.a, band, body);
        let b = self.project(&self.b, band, body);
        let mut coarse: Vec<_> = (-max..=max)
            .map(|dy| {
                let rows = body.len() - dy.unsigned_abs() as usize - 1;
                let samples = rows.min(48);
                let (mut intensity, mut edges) = (Totals::default(), Totals::default());
                let (start_a, start_b) = (dy.max(0) as usize, (-dy).max(0) as usize);
                let (mut varied_a, mut varied_b) = (false, false);
                for i in 0..samples {
                    let y = sample(i, samples, rows);
                    let p = a[y + start_a];
                    let q = b[y + start_b];
                    varied_a |= p != a[start_a];
                    varied_b |= q != b[start_b];
                    for j in (0..6).step_by(2) {
                        intensity.add(p[j], q[j]);
                        edges.add(p[j + 1], q[j + 1]);
                    }
                }
                // Vertical stripes can score 1 at every offset that excludes
                // the moving rows, exhausting all refinement slots.
                if !varied_a || !varied_b {
                    return f64::NEG_INFINITY;
                }
                0.7 * edges.correlation() + 0.3 * intensity.correlation()
            })
            .collect();
        let mut refined = Vec::new();
        for _ in 0..8 {
            let (peak, &v) = coarse
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))?;
            if !v.is_finite() {
                break;
            }
            let last = (peak + 1).min(coarse.len() - 1);
            for (j, score) in coarse
                .iter_mut()
                .enumerate()
                .take(last + 1)
                .skip(peak.saturating_sub(1))
            {
                let dy = j as i32 - max;
                if score.is_finite()
                    && let Some(s) = self.score(band, body, dy, 0, (72, 48))
                {
                    refined.push((dy, s))
                }
                *score = f64::NEG_INFINITY;
            }
        }
        refined.sort_by(|a, b| b.1.quality().total_cmp(&a.1.quality()));
        let &(dy, best) = refined.first()?;
        if !best.reliable() {
            return None;
        }
        if let Some((_, r)) = refined.iter().find(|(other, _)| dy.abs_diff(*other) > 1)
            && r.reliable()
            && best.quality() - r.quality() < 0.04
            && best.error + 2. >= r.error * 0.75
        {
            return None;
        }
        Some((dy, best))
    }
    fn displacement(&self, body: &Range<usize>) -> Option<(i32, f32)> {
        let minimum = (body.len() / 6).clamp(MIN_OVERLAP, 96);
        let max = body.len().checked_sub(minimum)? as i32;
        let bands: Vec<_> = self
            .bands()
            .filter(|band| {
                let varies = |data: &[u8]| {
                    let row = |y: usize| &data[y * self.w + band.start..y * self.w + band.end];
                    body.clone().any(|y| row(y) != row(body.start))
                };
                varies(&self.a) && varies(&self.b)
            })
            .collect();
        let needed = votes(bands.len());
        let mut peaks = Vec::new();
        let mut remaining = bands.into_iter();
        while let Some(band) = remaining.next() {
            if let Some((dy, s)) = self.band_peak(&band, body, max) {
                peaks.push((dy, s, band))
            }
            if peaks.len() + remaining.len() < needed {
                return None;
            }
        }
        let &(dy, _, _) = peaks.iter().max_by(|a, b| {
            let rank = |(dy, s, _): &(i32, Score, Range<usize>)| {
                let mut n = 0;
                let mut sum = s.quality() * 0.01;
                for (other, v, _) in &peaks {
                    if dy.abs_diff(*other) <= 1 {
                        n += 1;
                        sum += v.quality()
                    }
                }
                (n, sum)
            };
            let (na, sa) = rank(a);
            let (nb, sb) = rank(b);
            na.cmp(&nb).then_with(|| sa.total_cmp(&sb))
        })?;
        if dy == 0 {
            return None;
        }
        let (mut verified, mut shifted, mut sum) = (0, 0, 0.);
        for (other, _, band) in peaks {
            if dy.abs_diff(other) > 1 {
                continue;
            }
            if let Some(s) = self.score(&band, body, dy, 0, (96, 64))
                && s.reliable()
            {
                verified += 1;
                sum += s.correlation;
                if s.error >= 0.75
                    && [-2, -1, 1, 2].into_iter().any(|dx| {
                        self.score(&band, body, dy, dx, (96, 64))
                            .is_some_and(|v| v.reliable() && v.error + 0.65 < s.error * 0.63)
                    })
                {
                    shifted += 1
                }
            }
        }
        (verified >= needed && shifted < needed).then_some((dy, (sum / verified as f64) as f32))
    }
    // A short overlap leaves less support for the band vote. Require dense,
    // independently aligned detail on both sides, including vertical variation.
    fn strong_halves(&self, body: &Range<usize>, dy: usize) -> bool {
        let mid = self.span.start + self.span.len() / 2;
        [self.span.start..mid, mid..self.span.end]
            .into_iter()
            .all(|band| {
                band.len() >= 16
                    && self
                        .score(&band, body, dy as i32, 0, (96, 96))
                        .is_some_and(|s| !s.smooth && s.correlation >= 0.92 && s.error <= 16.)
                    && (body.start..body.end - dy - 1)
                        .filter(|&y| {
                            let row = y * self.w;
                            band.clone()
                                .filter(|&x| {
                                    self.b[row + x].abs_diff(self.b[row + x + self.w]) >= 12
                                })
                                .take(4)
                                .count()
                                == 4
                        })
                        .take(8)
                        .count()
                        == 8
            })
    }

    // At a fractional scroll position a renderer may blend two adjacent
    // scanlines. A single shared blend must explain the entire overlap, not
    // just a few matching edges. Never interpolate pixels into the output.
    fn fractional_overlap(&self, body: &Range<usize>, dy: i32) -> bool {
        let start = body.start;
        let end = body.end - dy.unsigned_abs() as usize;
        let matches = |a: &[u8], b: &[u8], offset_a: usize, offset_b: usize| {
            [-1isize, 1].into_iter().any(|step| {
                (0..=8).any(|weight| {
                    (start..end).all(|y| {
                        let row = (y + offset_a) * self.w;
                        let other = (y + offset_b) * self.w;
                        let adjacent = (y + offset_a)
                            .checked_add_signed(step)
                            .filter(|&n| n < self.h)
                            .map(|n| n * self.w);
                        self.span.clone().all(|x| {
                            let p = i32::from(a[row + x]);
                            let q = i32::from(b[other + x]);
                            let residual = q * 32 - (32 - weight) * p;
                            // Even at the boundary an unseen neighbour is
                            // limited to a luminance in 0..=255.
                            let contribution = adjacent.map_or_else(
                                || residual.clamp(0, 255 * weight),
                                |i| i32::from(a[i + x]) * weight,
                            );
                            (residual - contribution).abs() <= 32 * 6
                        })
                    })
                })
            })
        };
        let (a, b) = (dy.max(0) as usize, (-dy).max(0) as usize);
        matches(&self.a, &self.b, a, b) || matches(&self.b, &self.a, b, a)
    }

    // A sharper 16–23 row peak cannot rule out a longer, softer rollback.
    // Check both signs independently of the band ranking, including zero.
    fn competing_overlap(&self, body: &Range<usize>, chosen: i32) -> bool {
        let limit = (body.len() - MIN_OVERLAP) as i32;
        (-limit..=limit).any(|dy| {
            dy != chosen && (self.verifies_overlap(body, dy) || self.fractional_overlap(body, dy))
        })
    }

    fn seam(&self, body: Range<usize>, dy: usize) -> usize {
        let end = body.end - dy;
        let start = (body.start + 1).max(end.saturating_sub(36));
        (start..=end - 2)
            .rev()
            .min_by(|&a, &b| {
                let cost = |y| {
                    let [e, _, g, _] = self.row_difference(y + dy, y);
                    let [p, _, h, _] = self.row_difference(y + dy - 1, y - 1);
                    e + p + 0.35 * (g + h)
                };
                cost(a).total_cmp(&cost(b))
            })
            .unwrap_or(start)
    }
}
// A missing correspondence can be retried against a retained frame. Multiple
// verified offsets or incompatible columns must instead end this attempt.
pub(super) enum AnchorConflict {
    MultipleOffsets,
    DisputedColumns,
}
type Alignment<T> = Result<(ScrollMatchOutcome, Option<T>), AnchorConflict>;

pub struct ScrollMatcher;
impl ScrollMatcher {
    // Mirror the downward clear-corner check at the committed top. Require a
    // solid old rectangle, matching borders and newly revealed texture.
    pub(super) fn cleared_top_corner(
        old: FrameView<'_>,
        new: FrameView<'_>,
        r: IntRect,
        prepend: u32,
    ) -> Option<IntRect> {
        let top = r.y as usize;
        let dy = prepend as usize;
        let end = (old.height as usize).min(r.bottom() as usize - dy);
        if top + 4 >= end {
            return None;
        }
        let left = r.x as usize;
        let right = r.right() as usize;
        let first = old.row(top).as_chunks::<4>().0;
        for edge in [left, right - 1] {
            let color = first[edge];
            let solid = |&x: &usize| first[x] == color;
            let (cols, neighbor) = if edge == left {
                let n = (left..right).take_while(solid).count();
                (left..left + n, left + n)
            } else {
                let n = (left..right).rev().take_while(solid).count();
                (right - n..right, (right - n).saturating_sub(1))
            };
            if cols.len() < 4 || cols.len() * 5 > right - left {
                continue;
            }
            let bytes = cols.start * 4..cols.end * 4;
            let bottom = (top..end)
                .find(|&y| old.row(y)[bytes.clone()] != old.row(top)[bytes.clone()])
                .unwrap_or(end);
            if bottom < top + 4
                || bottom == end
                || old.row(bottom)[bytes.clone()] != new.row(bottom + dy)[bytes.clone()]
            {
                continue;
            }
            let mut boundary = 0;
            let mut revealed = 0;
            for y in top..bottom {
                let adjacent = old.row(y).as_chunks::<4>().0[neighbor];
                let line = new.row(y + dy);
                boundary +=
                    usize::from(adjacent != color && line.as_chunks::<4>().0[neighbor] == adjacent);
                let patch = &line[bytes.clone()];
                revealed += usize::from(
                    patch != &new.row(y + dy - 1)[bytes.clone()] && anchors::detailed(patch),
                );
            }
            if boundary * 2 >= bottom - top && revealed * 2 >= bottom - top {
                return Some(viewport::rect(cols, top..bottom));
            }
        }
        None
    }

    pub(super) fn only_indicator_changed(
        previous: FrameView<'_>,
        next: FrameView<'_>,
        viewport: IntRect,
    ) -> bool {
        anchors::only_indicator_changed(previous.subview(viewport), next.subview(viewport))
    }

    pub fn match_frames(previous: FrameView<'_>, next: FrameView<'_>) -> ScrollMatchOutcome {
        Self::match_regions(previous, next, None).map_or(ScrollMatchOutcome::NoOverlap, |m| m.0)
    }
    pub(super) fn match_regions(
        previous: FrameView<'_>,
        next: FrameView<'_>,
        known: Option<IntRect>,
    ) -> Alignment<IntRect> {
        use ScrollMatchOutcome::*;
        if previous.width != next.width
            || previous.height != next.height
            || !previous.is_valid()
            || !next.is_valid()
        {
            return Ok((NoOverlap, None));
        }
        if previous.format == next.format && previous.rows().eq(next.rows()) {
            return Ok((Stationary, None));
        }
        let w = previous.width as usize;
        let h = previous.height as usize;
        let span = if w < 120 {
            0..w
        } else {
            (w / 25).clamp(4, 8)..w - (w / 8).clamp(16, 26)
        };
        if let Some(r) = known {
            let result = match Self::match_viewport(previous, next, r, true) {
                Err(AnchorConflict::DisputedColumns) if r.width as usize == w => {
                    return Self::upward_scrollbar_match(previous, next, r);
                }
                other => other?,
            };
            if result.0 != NoOverlap {
                return Ok(result);
            }
            if r.width as usize == w {
                // Retain the established page gutters for full-width feeds
                // with independently changing controls in those gutters.
                let (result, _) = Self::match_band(
                    previous.subview(r),
                    next.subview(r),
                    span,
                    Some(0..r.height as usize),
                )?;
                return Ok(Self::translate(result, r.y as u32, r));
            }
            if let Some(evidence) = viewport::detect(previous, next) {
                // Keep established vertical boundaries and only grow the
                // horizontal span if the entire wider overlap verifies.
                let left = r.x.min(evidence.x);
                let right = r.right().max(evidence.right());
                if right - left > r.width {
                    return Self::match_viewport(
                        previous,
                        next,
                        IntRect::new(left, r.y, right - left, r.height),
                        true,
                    );
                }
            }
            return Ok(result);
        }
        if let Some(r) = viewport::detect(previous, next)
            && (r.x as usize > span.start
                || (r.right() as usize) < span.end
                || (r.height as usize) < h)
        {
            let result = Self::match_viewport(previous, next, r, false)?;
            if matches!(result.0, Matched { .. }) {
                return Ok(result);
            }
        }
        let (result, body) = Self::match_band(previous, next, span, None)?;
        Ok((result, body.map(|body| viewport::rect(0..w, body))))
    }

    // A scrollbar has a fixed track and a single solid thumb. Low detail
    // alone cannot distinguish a moving document column from that track.
    fn scrollbar(rows: FrameView<'_>, right: usize) -> Option<(&[u8], &[u8], Range<usize>)> {
        let h = rows.height as usize;
        let gutter = |y| &rows.row(y)[right * 4..];
        let track = if gutter(0) == gutter(h / 2) {
            gutter(0)
        } else {
            gutter(h - 1)
        };
        let start = (0..h).find(|&y| gutter(y) != track)?;
        let thumb = gutter(start);
        let end = (start..h).find(|&y| gutter(y) != thumb).unwrap_or(h);
        if end - start < 4 || (end - start) * 4 > h || (end..h).any(|y| gutter(y) != track) {
            return None;
        }
        let track_pixels = track.as_chunks::<4>().0;
        let thumb_pixels = thumb.as_chunks::<4>().0;
        let mut changed = (0..track_pixels.len()).filter(|&x| track_pixels[x] != thumb_pixels[x]);
        let first = changed.next()?;
        let last = changed.next_back().unwrap_or(first);
        if thumb_pixels[first..=last]
            .iter()
            .any(|p| *p != thumb_pixels[first])
        {
            return None;
        }
        Some((track, thumb, start..end))
    }

    fn upward_scrollbar_match(
        previous: FrameView<'_>,
        next: FrameView<'_>,
        r: IntRect,
    ) -> Alignment<IntRect> {
        let a = previous.subview(r);
        let b = next.subview(r);
        let w = r.width as usize;
        let h = r.height as usize;
        let right = w - (w / 20).min(16);
        let conflict = AnchorConflict::DisputedColumns;
        let Some((track, thumb, old)) = Self::scrollbar(a, right) else {
            return Err(conflict);
        };
        let Some((next_track, next_thumb, new)) = Self::scrollbar(b, right) else {
            return Err(conflict);
        };
        if track != next_track
            || thumb != next_thumb
            || old.len() != new.len()
            || new.start > old.start
        {
            return Err(conflict);
        }
        // A document marker can look exactly like a thumb. If the adjacent
        // body and marker together support downward motion, do not strip it.
        if let Some((
            ScrollMatchOutcome::Matched {
                seam_in_prev,
                seam_in_next,
                ..
            },
            _,
        )) = anchors::exact(a, b, &(w / 2..w), Some(&(0..h)))?
            && seam_in_prev > seam_in_next
        {
            return Err(conflict);
        }
        let Some((
            outcome @ ScrollMatchOutcome::Matched {
                seam_in_prev,
                seam_in_next,
                shift_px,
                ..
            },
            _,
        )) = anchors::exact(a, b, &(0..right), Some(&(0..h)))?
        else {
            return Err(conflict);
        };
        let dy = shift_px as usize;
        if seam_in_prev >= seam_in_next || h - dy < SHORT_OVERLAP_END || old.start - new.start >= dy
        {
            return Err(conflict);
        }
        let mut changed = 0;
        for (old, new) in a.rows().zip(b.rows().skip(dy)) {
            if old != new {
                changed += 1;
                if changed * 4 > h - dy || old[..right * 4] != new[..right * 4] {
                    return Err(conflict);
                }
            }
        }
        Ok(Self::translate(outcome, r.y as u32, r))
    }

    // extend_motion checks the lower frame's incoming lines. When moving up,
    // also inspect the upper frame's new lines before the rails are filled.
    fn extend_top(above: FrameView<'_>, below: FrameView<'_>, r: IntRect, dy: usize) -> IntRect {
        let w = above.width as usize;
        let (left, right) = (r.x as usize, r.right() as usize);
        if left == 0 && right == w {
            return r;
        }
        let top = r.y as usize;
        let incoming = top..top + dy;
        let overlap = top..r.bottom() as usize - dy;
        let minimum = (w / 30).clamp(4, 14);
        let mut fresh = vec![false; w];
        let mut contrast = vec![false; w];
        // Include the inside neighbor on each side so a one-pixel gap
        // at the former viewport boundary can be checked from both sides.
        for x in (0..=left).chain(right - 1..w) {
            let value = |frame: FrameView<'_>, y| frame.gray(&frame.row(y).as_chunks::<4>().0[x]);
            let first = value(above, top);
            for y in incoming.clone() {
                let new = value(above, y);
                fresh[x] |= if above.format == below.format {
                    above.row(y).as_chunks::<4>().0[x] != below.row(y).as_chunks::<4>().0[x]
                } else {
                    new.abs_diff(value(below, y)) > 2
                };
                contrast[x] |= new.abs_diff(first) > 2;
                if fresh[x] && contrast[x] {
                    break;
                }
            }
        }
        let extends = |&x: &usize| {
            // Allow a single canvas-coloured pixel inside a textured scanline.
            (fresh[x] || (x > 0 && x + 1 < w && fresh[x - 1] && fresh[x + 1]))
                && overlap.clone().all(|y| {
                    let a = above.row(y + dy).as_chunks::<4>().0[x];
                    let b = below.row(y).as_chunks::<4>().0[x];
                    above.gray(&a).abs_diff(below.gray(&b)) <= 2
                })
        };
        let width = |cols: Range<usize>| {
            if cols.len() >= minimum
                && (contrast[cols.clone()].iter().all(|&v| v)
                    || incoming
                        .clone()
                        .any(|y| anchors::detailed(&above.row(y)[cols.start * 4..cols.end * 4])))
            {
                cols.len()
            } else {
                0
            }
        };
        let a = left - (0..left).rev().take_while(extends).count();
        let b = right + (right..w).take_while(extends).count();
        viewport::rect(
            left - width(a..left)..right + width(right..b),
            top..r.bottom() as usize,
        )
    }

    fn match_viewport(
        previous: FrameView<'_>,
        next: FrameView<'_>,
        rect: IntRect,
        locked: bool,
    ) -> Alignment<IntRect> {
        use ScrollMatchOutcome::*;
        let (result, _) = Self::match_band(
            previous.subview(rect),
            next.subview(rect),
            0..rect.width as usize,
            Some(0..rect.height as usize),
        )?;
        let Matched {
            shift_px,
            seam_in_prev,
            seam_in_next,
            ..
        } = result
        else {
            return Ok((result, None));
        };
        let (above, below) = if seam_in_prev > seam_in_next {
            (previous, next)
        } else {
            (next, previous)
        };
        let mut viewport = if locked {
            viewport::extend_motion(above, below, rect, shift_px as usize)
        } else {
            viewport::extend(above, below, rect, shift_px as usize)
        };
        if seam_in_prev < seam_in_next {
            viewport = Self::extend_top(above, below, viewport, shift_px as usize);
        }
        if !locked && viewport != rect {
            // A cropped search may have excluded an entire reverse overlap.
            // Require the same unique signed displacement in the restored view.
            let (verified, _) = Self::match_band(
                previous.subview(viewport),
                next.subview(viewport),
                0..viewport.width as usize,
                Some(0..viewport.height as usize),
            )?;
            if !matches!(verified, Matched { seam_in_prev: a, seam_in_next: b, .. }
                if a as i64 - b as i64 == seam_in_prev as i64 - seam_in_next as i64)
            {
                return Ok((NoOverlap, None));
            }
            return Ok(Self::translate(verified, viewport.y as u32, viewport));
        }
        Ok(Self::translate(result, rect.y as u32, viewport))
    }

    fn translate(
        result: ScrollMatchOutcome,
        top: u32,
        rect: IntRect,
    ) -> (ScrollMatchOutcome, Option<IntRect>) {
        if let ScrollMatchOutcome::Matched {
            shift_px,
            seam_in_prev,
            seam_in_next,
            score,
        } = result
        {
            (
                ScrollMatchOutcome::Matched {
                    shift_px,
                    seam_in_prev: seam_in_prev + top,
                    seam_in_next: seam_in_next + top,
                    score,
                },
                Some(rect),
            )
        } else {
            (result, None)
        }
    }

    fn match_band(
        previous: FrameView<'_>,
        next: FrameView<'_>,
        span: Range<usize>,
        known: Option<Range<usize>>,
    ) -> Alignment<Range<usize>> {
        use ScrollMatchOutcome::*;
        let luminance_pair = || Pair {
            a: previous.luminance(),
            b: next.luminance(),
            w: previous.width as usize,
            h: previous.height as usize,
            span: span.clone(),
        };
        if let Some(result) = anchors::exact(previous, next, &span, known.as_ref())? {
            // Exact row hashes cannot disprove a longer, antialiased match.
            // Keep the normal exact path free of luminance allocations.
            if let (
                Matched {
                    shift_px,
                    seam_in_prev,
                    seam_in_next,
                    ..
                },
                Some(body),
            ) = &result
                && body.len() - (*shift_px as usize) < SHORT_OVERLAP_END
                && luminance_pair()
                    .competing_overlap(body, *seam_in_prev as i32 - *seam_in_next as i32)
            {
                return Err(AnchorConflict::MultipleOffsets);
            }
            return match result {
                (NoOverlap, _) => Err(AnchorConflict::DisputedColumns),
                _ => Ok(result),
            };
        }
        let mut pair = luminance_pair();
        if pair.stationary(known.as_ref().unwrap_or(&(0..pair.h))) {
            return Ok((Stationary, None));
        }
        let mut body = known.clone().unwrap_or_else(|| pair.body());
        let Some((displacement, score)) = pair.displacement(&body) else {
            return Ok((NoOverlap, None));
        };
        let dy = displacement.unsigned_abs() as usize;
        if displacement < 0 {
            std::mem::swap(&mut pair.a, &mut pair.b);
        }
        // A coincidentally blank page margin also compares equal at zero shift.
        // Keep it in the moving body if its displaced pixels agree at least as well.
        if known.is_none() {
            let aligned = |y, fixed| {
                let [e, g, energy, max] = pair.row_difference(y + dy, y);
                let [fe, fg, _, _] = pair.row_difference(fixed, fixed);
                e <= 6. && g <= 4. && (max < 24. || g <= 1.5 + energy * 0.2) && e <= fe && g <= fg
            };
            while body.start > 0 && aligned(body.start - 1, body.start - 1) {
                body.start -= 1;
            }
            while body.end < pair.h && aligned(body.end - dy, body.end) {
                body.end += 1;
            }
        }
        // The frames have been ordered above, so the winning shift is positive.
        // Short overlaps must explain every row, even if the mean error is low.
        let short = body.len() - dy < SHORT_OVERLAP_END;
        if (short || !pair.verifies_overlap(&body, dy as i32))
            && (!pair.strong_halves(&body, dy) || !pair.fractional_overlap(&body, dy as i32))
        {
            return Ok((NoOverlap, None));
        }
        if short && pair.competing_overlap(&body, dy as i32) {
            return Err(AnchorConflict::MultipleOffsets);
        }
        let aligned = if displacement > 0 { next } else { previous };
        let columns = pair.span.start * 4..pair.span.end * 4;
        if !anchors::has_detail(
            aligned
                .rows()
                .skip(body.start)
                .take(body.len() - dy)
                .map(|row| &row[columns.clone()]),
        ) {
            return Ok((NoOverlap, None));
        }
        let seam = pair.seam(body.clone(), dy) as u32;
        let shift_px = displacement.unsigned_abs();
        let (seam_in_prev, seam_in_next) = if displacement > 0 {
            (seam + shift_px, seam)
        } else {
            (seam, seam + shift_px)
        };
        Ok((
            Matched {
                shift_px,
                seam_in_prev,
                seam_in_next,
                score,
            },
            Some(body),
        ))
    }
}
