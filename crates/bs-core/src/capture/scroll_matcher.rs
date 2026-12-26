#[path = "scroll_anchors.rs"]
mod anchors;
#[path = "scroll_video.rs"]
mod video;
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
    pub(super) fn row(self, y: usize) -> &'a [u8] {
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
        // Both numerators fit u16 (65408 and 65152 at full white).
        let gray = (77 * u16::from(r) + 150 * u16::from(p[1]) + 29 * u16::from(b) + 128) >> 8;
        ((gray * u16::from(p[3]) + 127) / 255) as u8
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
    n: i64,
    a: i64,
    b: i64,
    aa: i64,
    bb: i64,
    ab: i64,
}
impl Totals {
    // Raw gradients are bounded by 255 and projected edges by 3060.
    // All products and sums in both sampling grids are exact integers.
    fn add(&mut self, p: i32, q: i32) {
        let (a, b) = (i64::from(p), i64::from(q));
        self.n += 1;
        self.a += a;
        self.b += b;
        self.aa += a * a;
        self.bb += b * b;
        self.ab += a * b;
    }
    fn centered(&self) -> [f64; 3] {
        let (n, a, b) = (self.n.max(1) as f64, self.a as f64, self.b as f64);
        [
            self.aa as f64 - a * a / n,
            self.bb as f64 - b * b / n,
            self.ab as f64 - a * b / n,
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

// Only the locked live viewport reuses these buffers. Recovery anchors
// and wider candidate viewports always have private scratch space.
type Projection = Vec<[i32; 6]>;

#[derive(Debug, Default)]
pub(super) struct LumaCache {
    pixels: [Vec<u8>; 2],
    projections: [Vec<Projection>; 2],
    exact_excluded: bool,
}

impl LumaCache {
    pub(super) fn begin(&mut self, exact_excluded: bool) {
        self.exact_excluded = exact_excluded;
        self.pixels[1].clear();
        self.projections[1].clear();
    }

    pub(super) fn next_anchor(&mut self) {
        self.pixels[0].clear();
        self.projections[0].clear();
    }

    pub(super) fn accepted(&mut self, same_viewport: bool) {
        if !same_viewport {
            self.begin(false);
        }
        self.pixels.swap(0, 1);
        self.projections.swap(0, 1);
    }

    fn pair(
        &mut self,
        previous: FrameView<'_>,
        next: FrameView<'_>,
        span: Range<usize>,
    ) -> Pair<'_> {
        for (frame, pixels) in [previous, next].into_iter().zip(&mut self.pixels) {
            if pixels.is_empty() {
                pixels.reserve(frame.width as usize * frame.height as usize);
                for row in frame.rows() {
                    pixels.extend(row.as_chunks::<4>().0.iter().map(|p| frame.gray(p)));
                }
            }
        }
        Pair {
            a: &self.pixels[0],
            b: &self.pixels[1],
            w: previous.width as usize,
            h: previous.height as usize,
            span,
            projections: &mut self.projections,
        }
    }
}

struct Pair<'a> {
    a: &'a [u8],
    b: &'a [u8],
    projections: &'a mut [Vec<Projection>; 2],
    w: usize,
    h: usize,
    span: Range<usize>,
}
impl Pair<'_> {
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

    // A playing tile can defeat exact hashes and a whole-frame comparison.
    // Demand detailed zero-shift matches around a single localized change.
    fn stationary_surround(&self, body: &Range<usize>) -> bool {
        if self.span.len() < 128 || body.len() < 96 {
            return false;
        }
        let cell = |r: &Range<usize>, i| r.start + r.len() * i / 4..r.start + r.len() * (i + 1) / 4;
        let (mut left, mut right, mut top) = (4, 0, 4);
        let mut stable = 0;
        for y in 0..4 {
            for x in 0..4 {
                let (cols, rows) = (cell(&self.span, x), cell(body, y));
                let score = self.score::<24>(&cols, &rows, 0, 0, 24);
                if score.is_some_and(|s| {
                    !s.smooth && s.correlation >= 0.985 && s.error <= 8. && s.inliers >= 0.95
                }) {
                    stable += 1;
                    continue;
                }
                // Flat cells cannot vote. A newly blank region still counts as damage.
                if score.is_none()
                    && rows.step_by(4).all(|row| {
                        cols.clone().step_by(4).all(|col| {
                            let i = row * self.w + col;
                            self.a[i].abs_diff(self.b[i]) <= 8
                        })
                    })
                {
                    continue;
                }
                left = left.min(x);
                right = right.max(x);
                top = top.min(y);
                if right - left > 1 || y - top > 1 {
                    return false;
                }
            }
        }
        stable >= 8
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
    fn project(w: usize, data: &[u8], band: &Range<usize>, body: &Range<usize>) -> Projection {
        let mut rows = vec![[0; 6]; body.len()];
        for cell in 0..3 {
            let start = band.start + band.len() * cell / 3;
            let end = band.start + band.len() * (cell + 1) / 3;
            let taps = (end - start).min(32);
            let cols: Vec<_> = (0..taps)
                .map(|j| start + sample(j, taps, end - start))
                .collect();
            for (y, row) in body.clone().zip(&mut rows) {
                let line = &data[y * w..][..w];
                let below = &data[(y + 1).min(body.end - 1) * w..][..w];
                let (mut sum, mut edges) = (0, 0);
                for &x in &cols {
                    let v = line[x];
                    sum += i32::from(v);
                    edges += 2 * i32::from(below[x].abs_diff(v))
                        + i32::from(line[(x + 1).min(end - 1)].abs_diff(v));
                }
                row[cell * 2] = sum * 4 / taps.max(1) as i32;
                row[cell * 2 + 1] = edges * 4 / taps.max(1) as i32;
            }
        }
        rows
    }
    fn score<const COLUMNS: usize>(
        &self,
        band: &Range<usize>,
        body: &Range<usize>,
        dy: i32,
        dx: i32,
        row_limit: usize,
    ) -> Option<Score> {
        let rows = body.len().checked_sub(dy.unsigned_abs() as usize + 1)?;
        let cols = band.len().checked_sub(dx.unsigned_abs() as usize)?;
        if rows == 0 || cols == 0 {
            return None;
        }
        let (nr, nc) = (rows.min(row_limit), cols.min(COLUMNS));
        // All sampled rows in this band use the same columns.
        let mut offsets = [0; COLUMNS];
        let offsets = &mut offsets[..nc];
        for (i, offset) in offsets.iter_mut().enumerate() {
            *offset = sample(i, nc, cols);
        }
        let mut vertical = Totals::default();
        let mut horizontal = Totals::default();
        let (mut textured, mut error, mut inliers) = (0, 0, 0);
        for row in 0..nr {
            let y = body.start + sample(row, nr, rows);
            let a = (y + dy.max(0) as usize) * self.w + band.start + dx.max(0) as usize;
            let b = (y + (-dy).max(0) as usize) * self.w + band.start + (-dx).max(0) as usize;
            let mut energy = 0;
            for &x in offsets.iter() {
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
        index: usize,
        band: &Range<usize>,
        body: &Range<usize>,
        max: i32,
    ) -> Option<(i32, Score)> {
        let a = &self.projections[0][index];
        let b = &self.projections[1][index];
        let correlation = |dy: i32| {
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
        };
        // Rank four-pixel intervals cheaply, retaining every phase so that
        // even isolated one-row features can nominate an integer offset.
        let mut coarse = vec![f64::NEG_INFINITY; 2 * max as usize + 1];
        if max > 256 {
            let mut candidates = Vec::with_capacity(coarse.len().div_ceil(4));
            for start in (-max..=max).step_by(4) {
                let cost = (start..=(start + 3).min(max))
                    .map(|dy| {
                        let rows = body.len() - dy.unsigned_abs() as usize - 1;
                        let (i, j) = (dy.max(0) as usize, (-dy).max(0) as usize);
                        (0..12)
                            .map(|k| {
                                let y = sample(k, 12, rows);
                                let (p, q) = (&a[i + y], &b[j + y]);
                                (0..6).map(|j| p[j].abs_diff(q[j])).sum::<u32>()
                            })
                            .sum::<u32>()
                    })
                    .min()
                    .unwrap();
                candidates.push((cost, start));
            }
            // A repeated pattern must not tie-break by scroll direction.
            let limit = candidates.select_nth_unstable(15).1.0;
            for (_, start) in candidates.into_iter().filter(|(cost, _)| *cost <= limit) {
                for dy in (start - 2).max(-max)..=(start + 5).min(max) {
                    let value = &mut coarse[(dy + max) as usize];
                    if !value.is_finite() {
                        *value = correlation(dy);
                    }
                }
            }
        } else {
            for dy in -max..=max {
                coarse[(dy + max) as usize] = correlation(dy);
            }
        }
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
                    && (max <= 256
                        || !self
                            .score::<12>(band, body, dy, 0, 16)
                            .is_some_and(|s| s.correlation < 0.3 && s.error > 16.))
                    && let Some(s) = self.score::<48>(band, body, dy, 0, 72)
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
        // A uniform brightness shift preserves all edges. Periodic pages can
        // have more tied peaks than the shortlist holds, so require a unique
        // pixel-level match before resolving such a tie.
        if max > 256 && best.correlation >= 0.9999 && best.error <= 8. {
            let mut exact = (-max..=max).filter(|&d| {
                let (i, j) = (d.max(0) as usize, (-d).max(0) as usize);
                let len = body.len() - i - j;
                if !(0..8).all(|k| {
                    let y = sample(k, 8, len - 1);
                    [1, 3, 5].into_iter().all(|x| a[i + y][x] == b[j + y][x])
                }) {
                    return false;
                }
                let delta =
                    |x| i16::from(self.a[x + i * self.w]) - i16::from(self.b[x + j * self.w]);
                let tint = delta(body.start * self.w + band.start);
                tint.abs() <= 8
                    && (body.start..body.start + len)
                        .all(|y| band.clone().all(|x| delta(y * self.w + x) == tint))
            });
            if let Some(winner) = exact.next() {
                return (winner == dy && exact.next().is_none()).then_some((dy, best));
            }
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
    fn displacement(&mut self, body: &Range<usize>) -> Option<(i32, f32)> {
        let minimum = (body.len() / 6).clamp(MIN_OVERLAP, 96);
        let max = body.len().checked_sub(minimum)? as i32;
        let bands: Vec<_> = self.bands().collect();
        for (data, projected) in [self.a, self.b].into_iter().zip(&mut *self.projections) {
            if projected.is_empty() {
                projected.extend(
                    bands
                        .iter()
                        .map(|band| Self::project(self.w, data, band, body)),
                );
            }
        }
        let bands: Vec<_> = bands
            .into_iter()
            .enumerate()
            .filter(|(_, band)| {
                let varies = |data: &[u8]| {
                    let row = |y: usize| &data[y * self.w + band.start..y * self.w + band.end];
                    body.clone().any(|y| row(y) != row(body.start))
                };
                varies(self.a) && varies(self.b)
            })
            .collect();
        let needed = votes(bands.len());
        let mut peaks = Vec::new();
        let mut remaining = bands.into_iter();
        while let Some((index, band)) = remaining.next() {
            if let Some((dy, s)) = self.band_peak(index, &band, body, max) {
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
        let (mut verified, mut shifted, mut sum) = (0, 0, 0.);
        for (other, _, band) in peaks {
            if dy.abs_diff(other) > 1 {
                continue;
            }
            if let Some(s) = self.score::<64>(&band, body, dy, 0, 96)
                && s.reliable()
            {
                verified += 1;
                sum += s.correlation;
                if s.error >= 0.75
                    && [-2, -1, 1, 2].into_iter().any(|dx| {
                        self.score::<64>(&band, body, dy, dx, 96)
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
                        .score::<96>(&band, body, dy as i32, 0, 96)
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
        matches(self.a, self.b, a, b) || matches(self.b, self.a, b, a)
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

#[derive(Debug, Default)]
pub(super) struct SignatureCache {
    rect: Option<IntRect>,
    previous: anchors::Signatures,
    current: anchors::Signatures,
}

impl SignatureCache {
    pub(super) fn accepted(&mut self, rect: IntRect, frame: FrameView<'_>) {
        if self.rect == Some(rect) && frame.format == PixelFormat::Rgba {
            std::mem::swap(&mut self.previous, &mut self.current);
        } else {
            self.rect = None;
        }
    }
}

pub(super) enum FastMatch {
    Aligned(ScrollMatchOutcome, Option<IntRect>),
    Distant,
    Fallback,
}

pub struct ScrollMatcher;
impl ScrollMatcher {
    // A sparse projection can propose the first dense pane. Inspect every
    // excluded row and rail before using it. Sparse pages fall back to the
    // original projection, including its one-pixel margin recovery.
    fn dense_viewport(a: FrameView<'_>, b: FrameView<'_>) -> Option<IntRect> {
        let (w, h) = (a.width as usize, a.height as usize);
        if w < 144 || h < 96 || a.format != b.format {
            return None;
        }
        let mut counts = vec![0u8; w];
        for j in 0..32 {
            let y = sample(j, 32, h);
            let p = a.row(y).as_chunks::<4>().0;
            let q = b.row(y).as_chunks::<4>().0;
            for ((v, l), r) in counts.iter_mut().zip(p).zip(q) {
                *v += u8::from(l != r);
            }
        }
        let active = |&v: &u8| v >= 8;
        let left = counts.iter().position(active)?;
        let right = counts.iter().rposition(active)? + 1;
        if right - left < 144 || counts[left..right].iter().any(|&v| v < 4) {
            return None;
        }
        let bytes = left * 4..right * 4;
        let changed = |&y: &usize| a.row(y)[bytes.clone()] != b.row(y)[bytes.clone()];
        let top = (0..h).find(changed)?;
        let bottom = (0..h).rfind(changed)? + 1;
        if bottom - top < 96 {
            return None;
        }
        // Do not swallow a sparse moving margin as a rail. The only
        // permitted changes here are isolated solid, inset badges.
        for range in [0..left, right..w] {
            if range.is_empty() {
                continue;
            }
            let mut damage = 0;
            let bytes = range.start * 4..range.end * 4;
            for y in top..bottom {
                let p = &a.row(y)[bytes.clone()];
                let q = &b.row(y)[bytes.clone()];
                if p == q {
                    continue;
                }
                damage += 1;
                if damage * 10 > bottom - top || !anchors::inset_badge(p, q) {
                    return None;
                }
            }
        }
        Some(viewport::rect(left..right, top..bottom))
    }

    // A column with >5% contradictory shifted pixels cannot be promoted
    // by extend_motion or extend_top. Stop once every column is excluded.
    fn fixed_rails(above: FrameView<'_>, below: FrameView<'_>, r: IntRect, dy: usize) -> bool {
        let top = r.y as usize;
        let overlap = r.height as usize - dy;
        for range in [0..r.x as usize, r.right() as usize..above.width as usize] {
            if range.is_empty() {
                continue;
            }
            let needed = overlap / 20 + 1;
            let mut counts = vec![0usize; range.len()];
            for y in top..top + (needed * 2).min(overlap) {
                let p = &above.row(y + dy).as_chunks::<4>().0[range.clone()];
                let q = &below.row(y).as_chunks::<4>().0[range.clone()];
                for ((n, a), b) in counts.iter_mut().zip(p).zip(q) {
                    *n += usize::from(above.gray(a).abs_diff(below.gray(b)) > 2);
                }
            }
            if counts.iter().any(|&n| n < needed) {
                return false;
            }
        }
        true
    }

    fn cropped_reverse(above: FrameView<'_>, below: FrameView<'_>, rect: IntRect) -> bool {
        if rect.height == above.height as i32 || above.format != below.format {
            return false;
        }
        let full = IntRect::new(rect.x, 0, rect.width, above.height as i32);
        anchors::reverse_overlap(above.subview(full), below.subview(full))
    }

    pub(super) fn fast_match(
        previous: FrameView<'_>,
        next: FrameView<'_>,
        known: Option<IntRect>,
        cache: &mut SignatureCache,
    ) -> FastMatch {
        if previous.format != next.format {
            return FastMatch::Fallback;
        }
        let Some(r) = known.or_else(|| Self::dense_viewport(previous, next)) else {
            return FastMatch::Fallback;
        };
        let (a, b) = (previous.subview(r), next.subview(r));
        if a.rows().eq(b.rows()) {
            return FastMatch::Aligned(ScrollMatchOutcome::Stationary, None);
        }
        if cache.rect != Some(r) {
            cache.previous.read(a);
            cache.rect = Some(r);
        }
        cache.current.read(b);
        let result = match anchors::probe(a, b, &cache.previous, &cache.current) {
            anchors::Probe::Found(outcome) => outcome,
            anchors::Probe::Distant if known.is_some() => {
                return if anchors::idle_decorations(a, b) {
                    FastMatch::Aligned(ScrollMatchOutcome::Stationary, None)
                } else {
                    FastMatch::Distant
                };
            }
            _ => return FastMatch::Fallback,
        };
        let ScrollMatchOutcome::Matched {
            shift_px,
            seam_in_prev,
            seam_in_next,
            ..
        } = result
        else {
            return FastMatch::Fallback;
        };
        let (above, below) = if seam_in_prev > seam_in_next {
            (previous, next)
        } else {
            (next, previous)
        };
        let dy = shift_px as usize;
        let mut rect = r;
        if known.is_none() {
            // Quiet or low-contrast margins can hide the opposite direction.
            // Use the full restoration check unless both edges contradict it.
            let cols = r.x as usize * 4..r.right() as usize * 4;
            let boundary = |y: usize| {
                let p = &above.row(y + dy)[cols.clone()];
                let q = &below.row(y)[cols.clone()];
                p.as_chunks::<4>()
                    .0
                    .iter()
                    .zip(q.as_chunks::<4>().0)
                    .filter(|(l, r)| above.gray(l).abs_diff(below.gray(r)) > 2)
                    .take(2)
                    .count()
                    >= 2
            };
            if Self::cropped_reverse(above, below, r)
                || (r.y > 0 && !boundary(r.y as usize - 1))
                || (r.bottom() < previous.height as i32 && !boundary(r.bottom() as usize - dy))
            {
                return FastMatch::Fallback;
            }
        }
        if !Self::fixed_rails(above, below, r, dy) {
            rect = if known.is_some() {
                viewport::extend_motion(above, below, r, dy)
            } else {
                viewport::extend(above, below, r, dy)
            };
            if seam_in_prev < seam_in_next {
                rect = Self::extend_top(above, below, rect, dy);
            }
            if known.is_none() && rect != r {
                return FastMatch::Fallback;
            }
        }
        let (outcome, viewport) = Self::translate(result, r.y as u32, rect);
        FastMatch::Aligned(outcome, viewport)
    }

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

    pub(super) fn edge_badge(a: &[u8], b: &[u8]) -> bool {
        anchors::edge_badge(a, b)
    }
    pub(super) fn detailed_view(frame: FrameView<'_>, r: IntRect) -> bool {
        anchors::has_detail(frame.subview(r).rows())
    }
    pub(super) fn only_indicator_changed(
        previous: FrameView<'_>,
        next: FrameView<'_>,
        viewport: IntRect,
    ) -> bool {
        anchors::only_indicator_changed(previous.subview(viewport), next.subview(viewport))
    }

    pub fn match_frames(previous: FrameView<'_>, next: FrameView<'_>) -> ScrollMatchOutcome {
        if previous.width == next.width
            && previous.height == next.height
            && previous.is_valid()
            && next.is_valid()
            && let FastMatch::Aligned(result, _) =
                Self::fast_match(previous, next, None, &mut SignatureCache::default())
        {
            return result;
        }
        Self::match_regions(previous, next, None, &mut LumaCache::default())
            .map_or(ScrollMatchOutcome::NoOverlap, |m| m.0)
    }
    pub(super) fn match_regions(
        previous: FrameView<'_>,
        next: FrameView<'_>,
        known: Option<IntRect>,
        cache: &mut LumaCache,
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
        // Before inferring chrome from motion, check the entire selection.
        // At rest the player itself can be the only "moving viewport".
        let r = known.unwrap_or(IntRect::new(0, 0, w as i32, h as i32));
        let (a, b) = (previous.subview(r), next.subview(r));
        if let Some(result) = video::align(a, b) {
            return Ok(Self::translate(result, r.y as u32, r));
        }
        if let Some(r) = known {
            let inner = if r.width as usize == w {
                span.clone()
            } else {
                0..r.width as usize
            };
            if video::unrelated(a, b, &inner) {
                return Ok((NoOverlap, None));
            }
            let result = match Self::match_viewport(previous, next, r, Some(cache)) {
                Err(AnchorConflict::DisputedColumns) if r.width as usize == w => {
                    return Self::scrollbar_match(previous, next, r);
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
                    &mut LumaCache::default(),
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
                        Some(&mut LumaCache::default()),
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
            let result = Self::match_viewport(previous, next, r, None)?;
            if matches!(result.0, Matched { .. }) {
                return Ok(result);
            }
        }
        let (result, body) =
            Self::match_band(previous, next, span, None, &mut LumaCache::default())?;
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

    fn scrollbar_match(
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
        if track != next_track || thumb != next_thumb || old.len() != new.len() {
            return Err(conflict);
        }
        // A document marker can look exactly like a thumb. Never strip
        // evidence of a competing displacement, in either direction.
        let marker = anchors::exact(a, b, &(w / 2..w), Some(&(0..h)))?;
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
        let down = seam_in_prev > seam_in_next;
        if h - dy < SHORT_OVERLAP_END
            || old.start.abs_diff(new.start) >= dy
            || (old.start != new.start && (new.start > old.start) != down)
            || matches!(marker,Some((ScrollMatchOutcome::Matched{seam_in_prev:p,seam_in_next:q,..},_))
                if p as i32-q as i32!=seam_in_prev as i32-seam_in_next as i32)
        {
            return Err(conflict);
        }
        let (upper, lower) = if down { (a, b) } else { (b, a) };
        let mut changed = 0;
        for (old, new) in upper.rows().skip(dy).zip(lower.rows()) {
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
        cache: Option<&mut LumaCache>,
    ) -> Alignment<IntRect> {
        use ScrollMatchOutcome::*;
        let locked = cache.is_some();
        let (result, _) = Self::match_band(
            previous.subview(rect),
            next.subview(rect),
            0..rect.width as usize,
            Some(0..rect.height as usize),
            cache.unwrap_or(&mut LumaCache::default()),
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
        // The full matcher can independently propose the same cropped pane.
        if !locked && Self::cropped_reverse(above, below, rect) {
            return Err(AnchorConflict::MultipleOffsets);
        }
        let mut viewport = if locked {
            viewport::extend_motion(above, below, rect, shift_px as usize)
        } else {
            viewport::extend(above, below, rect, shift_px as usize)
        };
        if seam_in_prev < seam_in_next {
            viewport = Self::extend_top(above, below, viewport, shift_px as usize);
        }
        if !locked && viewport.height > rect.height {
            // A textured fixed bar may coincide with the incoming page
            // on the very first wheel. Only restore quiet margins here.
            let bytes = rect.x as usize * 4..rect.right() as usize * 4;
            let fixed = |rows: Range<i32>| {
                rows.len() >= 4
                    && rows.into_iter().all(|y| {
                        let line = &previous.row(y as usize)[bytes.clone()];
                        line == &next.row(y as usize)[bytes.clone()] && anchors::detailed(line)
                    })
            };
            let top = if fixed(viewport.y..rect.y) {
                rect.y
            } else {
                viewport.y
            };
            let bottom = if fixed(rect.bottom()..viewport.bottom()) {
                rect.bottom()
            } else {
                viewport.bottom()
            };
            viewport = IntRect::new(viewport.x, top, viewport.width, bottom - top);
        }
        if !locked && viewport != rect {
            // A cropped search may have excluded an entire reverse overlap.
            // Require the same unique signed displacement in the restored view.
            let (verified, _) = Self::match_band(
                previous.subview(viewport),
                next.subview(viewport),
                0..viewport.width as usize,
                Some(0..viewport.height as usize),
                &mut LumaCache::default(),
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
        cache: &mut LumaCache,
    ) -> Alignment<Range<usize>> {
        use ScrollMatchOutcome::*;
        // Distant means shortlist ruled out every complete exact band on
        // this locked viewport, for both signs down to MIN_OVERLAP.
        if !cache.exact_excluded
            && let Some(result) = anchors::exact(previous, next, &span, known.as_ref())?
        {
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
                && cache
                    .pair(previous, next, span)
                    .competing_overlap(body, *seam_in_prev as i32 - *seam_in_next as i32)
            {
                return Err(AnchorConflict::MultipleOffsets);
            }
            return match result {
                (NoOverlap, _) => Err(AnchorConflict::DisputedColumns),
                _ => Ok(result),
            };
        }
        let mut pair = cache.pair(previous, next, span);
        let region = known.clone().unwrap_or(0..pair.h);
        if pair.stationary(&region) || pair.stationary_surround(&region) {
            return Ok((Stationary, None));
        }
        let mut body = known.clone().unwrap_or_else(|| pair.body());
        let Some((displacement, score)) = pair.displacement(&body) else {
            return Ok((NoOverlap, None));
        };
        if displacement == 0 {
            return Ok((
                if score >= 0.95 && pair.verifies_overlap(&body, 0) {
                    Stationary
                } else {
                    NoOverlap
                },
                None,
            ));
        }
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

#[test]
fn weighted_luma_matches_wide_precision_with_both_channel_orders_and_alpha() {
    for c in 0..=255u8 {
        for (r, g, b) in [(c, c, c), (c, 255, 0), (0, c, 255), (255, 0, c)] {
            let luma = (77 * u32::from(r) + 150 * u32::from(g) + 29 * u32::from(b) + 128) >> 8;
            for a in [0, 1, 32, 127, 128, 254, 255] {
                let expected = ((luma * u32::from(a) + 127) / 255) as u8;
                let pixel = [r, g, b, a];
                let rgba = FrameView::rgba(1, 1, &pixel);
                assert_eq!(rgba.gray(&pixel), expected);
                let bgra = FrameView {
                    format: PixelFormat::Bgra,
                    ..rgba
                };
                assert_eq!(bgra.gray(&[b, g, r, a]), expected);
            }
        }
    }
}
