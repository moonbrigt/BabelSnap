use super::{Detection, OcrQuad, ProviderError, RgbImage, detector_padding, detector_size};

const SCALE: f64 = 2.25;
const TILE_HEIGHT: u32 = 704;
const OVERLAP: u32 = 64;
const MAX_TILES: u32 = 3;
const PIXEL_BUDGET: u32 = 3_200_000;
// Bound downstream recognition as well as DBNet. Fragmented texture can
// otherwise turn a few tiles into thousands of extra recognition crops.
const MAX_FRAGMENTS: usize = 2048;
const MAX_LINES: usize = 96;
const MAX_TOTAL_WIDTH: f64 = 30_000.;

fn scaled(side: u32) -> u32 {
    (f64::from(side) * SCALE / 32.).round().max(1.) as u32 * 32
}

#[derive(Debug, PartialEq)]
pub(super) struct Tile {
    top: u32,
    bottom: u32,
}

impl Tile {
    fn translate(&self, det: &mut Detection, width: u32, height: u32) {
        for point in det.raw.points.iter_mut().chain(&mut det.bounds.points) {
            point.x = point.x.clamp(0., f64::from(width));
            point.y = (point.y + f64::from(self.top)).clamp(0., f64::from(height));
        }
    }
}

// Keep whole lines intact. Decline pages too wide for a full-width pass,
// or too tall for the aggregate CPU budget, rather than returning part of a page.
pub(super) fn tiles(w: u32, h: u32, fixed: (i64, i64)) -> Vec<Tile> {
    if fixed.0 > 0 || fixed.1 > 0 || scaled(w) > 2048 || detector_padding(w, h) != (0, 0) {
        return Vec::new();
    }
    let (_, first_h) = detector_size(w, h, fixed);
    let count = h
        .saturating_sub(OVERLAP)
        .div_ceil(TILE_HEIGHT - OVERLAP)
        .max(1);
    if count > MAX_TILES || f64::from(first_h) >= 2.2 * f64::from(h) {
        return Vec::new();
    }
    let stride = h.saturating_sub(OVERLAP).div_ceil(count);
    if count * scaled(w) * scaled(stride + OVERLAP) > PIXEL_BUDGET {
        return Vec::new();
    }
    (0..count)
        .map(|i| Tile {
            top: i * stride,
            bottom: ((i + 1) * stride + OVERLAP).min(h),
        })
        .collect()
}

const COLUMN: usize = 8;

struct Band {
    top: f64,
    bottom: f64,
    left: f64,
    right: f64,
}

impl Band {
    fn centre(&self) -> f64 {
        (self.top + self.bottom) / 2.
    }
}

fn horizontal(det: &Detection) -> bool {
    let (_, _, w, h) = det.raw.bounding_rect();
    h <= 1.5 * w && (det.raw.points[1].y - det.raw.points[0].y).abs() <= 2.
}

// Subtract each column's local floor so continuous sidebar texture cannot
// fill the gaps between lines. Keep the strongest contiguous span per row.
fn bands(image: &RgbImage, first: &[Detection]) -> Vec<Band> {
    let mut columns: Vec<Vec<u8>> = image
        .rows()
        .map(|row| {
            let mut counts = vec![0; (image.width() as usize).div_ceil(COLUMN)];
            for (x, (a, b)) in row.clone().zip(row.skip(1)).enumerate() {
                counts[x / COLUMN] += u8::from(super::contrast(&a.0, &b.0) >= 32);
            }
            counts
        })
        .collect();
    for det in first {
        let (x, y, w, h) = det.raw.bounding_rect();
        if h > 1.5 * w {
            let left = x as usize / COLUMN;
            let right = ((x + w).ceil() as usize)
                .div_ceil(COLUMN)
                .min(columns[0].len());
            let bottom = ((y + h).ceil() as usize).min(columns.len());
            for row in &mut columns[y as usize..bottom] {
                row[left..right].fill(0);
            }
        }
    }
    let mut profiles = Vec::with_capacity(columns.len());
    for (y, row) in columns.iter().enumerate() {
        let nearby = &columns[y.saturating_sub(16)..(y + 17).min(columns.len())];
        let (mut score, mut start, mut best) = (0, 0, (0, 0, 0));
        for (i, &value) in row.iter().enumerate() {
            let floor = nearby.iter().map(|r| r[i]).min().unwrap();
            if value == floor {
                score = 0;
                start = i + 1;
            } else {
                score += usize::from(value - floor);
                if score > best.0 {
                    best = (score, start, i + 1);
                }
            }
        }
        profiles.push(best);
    }
    let mut bands = Vec::new();
    let mut start = 0;
    for y in 0..=profiles.len() {
        if y < profiles.len()
            && profiles[y].0 >= 12
            && profiles[y.saturating_sub(3)..(y + 4).min(profiles.len())]
                .iter()
                .all(|p| profiles[y].0 * 4 >= p.0)
        {
            continue;
        }
        if (3..=7).contains(&(y - start)) {
            let &(peak, left, right) = profiles[start..y].iter().max().unwrap();
            if peak >= 16 && right - left >= 8 {
                bands.push(Band {
                    top: start as f64,
                    bottom: y as f64,
                    left: (left * COLUMN) as f64,
                    right: (right * COLUMN) as f64,
                });
            }
        }
        start = y + 1;
    }
    bands
}

struct Row {
    centre: f64,
    top: f64,
    bottom: f64,
}

fn dense_rows(image: &RgbImage, first: &[Detection]) -> Vec<Row> {
    let bands = bands(image, first);
    let mut rows = Vec::new();
    let direct = |gap: f64| (7.0..=10.5).contains(&gap);
    let mut start = 0;
    while start + 1 < bands.len() {
        let initial = bands[start + 1].centre() - bands[start].centre();
        if !direct(initial) {
            start += 1;
            continue;
        }
        // Only a direct pair can seed a run. Allow isolated one- or two-row
        // gaps, never a chain of ordinary double-spaced labels.
        let mut pitches = vec![initial];
        let mut end = start + 2;
        let mut skipped = false;
        while end < bands.len() {
            let gap = bands[end].centre() - bands[end - 1].centre();
            if direct(gap) {
                pitches.push(gap);
                skipped = false;
            } else if !skipped && (14.0..=31.5).contains(&gap) {
                skipped = true;
            } else {
                break;
            }
            end += 1;
        }
        let run = &bands[start..end];
        start = end;
        if run.len() < 4 || (run.len() < 6 && !small_text(run, first)) {
            continue;
        }
        let mid = pitches.len() / 2;
        let pitch = pitches
            .select_nth_unstable_by(mid, f64::total_cmp)
            .1
            .round();
        append_rows(&mut rows, run, pitch, image.height());
    }
    rows
}

fn small_text(run: &[Band], first: &[Detection]) -> bool {
    first
        .iter()
        .filter(|d| {
            let (x, y, w, h) = d.raw.bounding_rect();
            horizontal(d)
                && d.bounds.bounding_rect().3 <= 16.
                && run.iter().any(|band| {
                    (band.centre() - y - h / 2.).abs() <= (h / 2.).max(3.)
                        && x < band.right
                        && x + w > band.left
                })
        })
        .nth(2)
        .is_some()
}

// Place a shared boundary midway between adjacent baselines, clamped to
// the gap between the last stroke of one line and the first of the next.
fn append_rows(rows: &mut Vec<Row>, run: &[Band], pitch: f64, height: u32) {
    let mut top = (run[0].centre() - pitch / 2.).round().max(0.);
    for (i, band) in run.iter().enumerate() {
        let centre = band.centre();
        let Some(next) = run.get(i + 1) else {
            let bottom = (centre + pitch / 2.).round().min(f64::from(height));
            rows.push(Row {
                centre,
                top,
                bottom,
            });
            break;
        };
        let gap = next.centre() - centre;
        let steps = if gap <= 10.5 {
            1
        } else {
            (gap / pitch).round().clamp(2., 3.) as u32
        };
        let step = gap / f64::from(steps);
        for n in 0..steps {
            let centre = centre + f64::from(n) * step;
            let bottom = (centre + step / 2.).round().clamp(band.bottom, next.top);
            rows.push(Row {
                centre,
                top,
                bottom,
            });
            top = bottom;
        }
    }
}

fn align(det: &mut Detection, rows: &[Row]) -> Option<f64> {
    let (_, y, _, h) = det.raw.bounding_rect();
    let centre = y + h / 2.;
    if h > 8. || !horizontal(det) {
        return None;
    }
    let row = rows.iter().find(|row| (centre - row.centre).abs() <= 3.)?;
    let (x, _, w, _) = det.bounds.bounding_rect();
    det.bounds = OcrQuad::from_rect(x, row.top, w, row.bottom - row.top);
    Some(row.centre)
}

fn overlap(a: &Detection, b: &Detection) -> f64 {
    let (x, _, w, _) = a.raw.bounding_rect();
    let (u, _, v, _) = b.raw.bounding_rect();
    (x + w).min(u + v) - x.max(u)
}

struct Candidate {
    det: Detection,
    context: f64,
}

fn same_row(a: &Detection, b: &Detection) -> bool {
    a.bounds.points[0].y == b.bounds.points[0].y
}

// Sort by available context before suppressing overlapping seam duplicates.
// Unpaired fragments survive regardless of which tile reported them.
fn select_lines(mut candidates: Vec<Candidate>, image: &RgbImage) -> Vec<Detection> {
    candidates.sort_by(|a, b| {
        a.det.bounds.points[0]
            .y
            .total_cmp(&b.det.bounds.points[0].y)
            .then_with(|| b.context.total_cmp(&a.context))
            .then_with(|| {
                b.det
                    .raw
                    .bounding_rect()
                    .2
                    .total_cmp(&a.det.raw.bounding_rect().2)
            })
    });
    let mut selected = Vec::new();
    let (mut count, mut width) = (0, 0.);
    for row in candidates.chunk_by(|a, b| same_row(&a.det, &b.det)) {
        let mut parts: Vec<Detection> = Vec::new();
        for c in row {
            if !parts.iter().any(|a| {
                overlap(a, &c.det) >= 0.5 * a.raw.bounding_rect().2.min(c.det.raw.bounding_rect().2)
            }) {
                parts.push(c.det);
            }
        }
        parts.sort_by(|a, b| a.raw.points[0].x.total_cmp(&b.raw.points[0].x));
        for line in super::word_groups(&parts, image) {
            width += super::joined_bounds(line).bounding_rect().2;
            if count == MAX_LINES || width > MAX_TOTAL_WIDTH {
                return selected;
            }
            count += 1;
            // Keep raw intervals for coverage. The final join may also
            // include surviving Pass-1 words on this baseline.
            selected.extend_from_slice(line);
        }
    }
    selected
}

fn baseline_match(old: &Detection, rows: &[Row]) -> impl Fn(&Detection) -> bool {
    let (_, y, _, h) = old.raw.bounding_rect();
    let mut aligned = *old;
    let single = align(&mut aligned, rows).is_some();
    move |d| {
        if single {
            return same_row(&aligned, d);
        }
        let (_, top, _, height) = d.bounds.bounding_rect();
        (y..=y + h).contains(&(top + height / 2.))
    }
}

// A level first-pass line needs a union of raw spans on its own baseline.
// A taller blob also needs separate baselines spanning its vertical extent.
fn covered(old: &Detection, refined: &[Detection], rows: &[Row]) -> bool {
    if !horizontal(old) {
        return false;
    }
    let (x, y, w, h) = old.raw.bounding_rect();
    let matches = baseline_match(old, rows);
    let mut spans = Vec::new();
    let (mut top, mut bottom) = (y + h, y);
    let mut baselines = 0;
    for line in refined.chunk_by(same_row) {
        let (_, v, _, height) = line[0].bounds.bounding_rect();
        if !matches(&line[0]) {
            continue;
        }
        let before = spans.len();
        for d in line {
            let (u, _, width, _) = d.raw.bounding_rect();
            let span = (x.max(u), (x + w).min(u + width));
            if span.0 < span.1 {
                spans.push(span);
            }
        }
        if spans.len() != before {
            baselines += 1;
            top = top.min(v);
            bottom = bottom.max(v + height);
        }
    }
    if h > 8. && (baselines < 2 || bottom - top < h * 0.75) {
        return false;
    }
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut right = x;
    let mut width = 0.;
    for (start, end) in spans {
        width += (end - start.max(right)).max(0.);
        right = right.max(end);
    }
    width >= w * 0.6
}

fn merge(first: &mut Vec<Detection>, mut refined: Vec<Detection>, rows: &[Row]) {
    // Discard partial duplicates before committing replacements. A fragment
    // rejected here must not serve as evidence for dropping another box.
    for old in first.iter() {
        if covered(old, &refined, rows) {
            continue;
        }
        let matches = baseline_match(old, rows);
        refined.retain(|d| !matches(d) || overlap(old, d) < 0.5 * d.raw.bounding_rect().2);
    }
    first.retain(|old| !covered(old, &refined, rows));
    first.extend(refined);
}

pub(super) fn refine(
    image: &RgbImage,
    first: &mut Vec<Detection>,
    fixed: (i64, i64),
    mut detect: impl FnMut(&RgbImage, (u32, u32)) -> Result<Vec<Detection>, ProviderError>,
) -> Result<(), ProviderError> {
    let (w, h) = image.dimensions();
    let plan = tiles(w, h, fixed);
    if plan.is_empty() {
        return Ok(());
    }
    let rows = dense_rows(image, first);
    let mut candidates = Vec::new();
    'tiles: for tile in plan {
        if !rows
            .iter()
            .any(|r| r.top < f64::from(tile.bottom) && r.bottom > f64::from(tile.top))
        {
            continue;
        }
        let height = tile.bottom - tile.top;
        let band;
        let source = if height == h {
            image
        } else {
            band = image::imageops::crop_imm(image, 0, tile.top, w, height).to_image();
            &band
        };
        let detections = match detect(source, (scaled(w), scaled(height))) {
            Ok(boxes) => boxes,
            Err(err) if first.is_empty() => return Err(err),
            Err(_) => {
                eprintln!("RapidOCR 密集文字细化失败，保留首轮检测结果");
                return Ok(());
            }
        };
        for mut det in detections {
            tile.translate(&mut det, w, h);
            if let Some(centre) = align(&mut det, &rows) {
                let context = (centre - f64::from(tile.top)).min(f64::from(tile.bottom) - centre);
                candidates.push(Candidate { det, context });
                if candidates.len() == MAX_FRAGMENTS {
                    break 'tiles;
                }
            }
        }
    }
    if !candidates.is_empty() {
        merge(first, select_lines(candidates, image), &rows);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::onnx::join_word_fragments;

    fn detection(x: f64, y: f64, w: f64, h: f64) -> Detection {
        let raw = OcrQuad::from_rect(x, y, w, h);
        Detection { raw, bounds: raw }
    }

    fn strokes(pitch: u32, ink: u32, count: u32) -> RgbImage {
        RgbImage::from_fn(480, 400, |x, y| {
            let on = (20..360).contains(&x) && x % 4 < 2 && y / pitch < count && y % pitch < ink;
            image::Rgb([if on { 196 } else { 24 }; 3])
        })
    }

    #[test]
    fn requires_fine_repeated_rows_even_when_first_pass_misses_them() {
        assert!(!tiles(480, 400, (-1, -1)).is_empty());
        let small = [detection(20., 10., 120., 12.); 3];
        for pitch in 8..=10 {
            let image = strokes(pitch, 6, 12);
            for first in [&[][..], &small] {
                let rows = dense_rows(&image, first);
                assert_eq!(rows.len(), 12);
                for (i, row) in rows.iter().enumerate() {
                    let start = (i as u32 * pitch) as f64;
                    assert_eq!(row.centre, start + 3.);
                    assert!(row.top <= start && row.bottom >= start + 6.);
                }
            }
        }
        let short = strokes(9, 5, 4);
        assert!(dense_rows(&short, &[]).is_empty());
        assert_eq!(dense_rows(&short, &small).len(), 4);
        for pitch in [12, 14, 18, 24] {
            assert!(dense_rows(&strokes(pitch, pitch - 3, 12), &small).is_empty());
            assert!(dense_rows(&strokes(pitch, 6, 12), &small).is_empty());
        }
        assert!(dense_rows(&RgbImage::new(480, 400), &[]).is_empty());
        assert!(dense_rows(&strokes(8, 8, 50), &[]).is_empty());
    }

    #[test]
    fn bounds_total_work_and_skips_fixed_or_already_enlarged_inputs() {
        for (w, h) in [
            (124, 14),
            (550, 126),
            (320, 240),
            (1920, 1080),
            (16384, 16384),
            (880, 1600),
        ] {
            assert!(tiles(w, h, (-1, -1)).is_empty());
        }
        assert!(tiles(480, 400, (640, -1)).is_empty());
        assert_eq!(
            tiles(571, 527, (-1, -1)),
            [Tile {
                top: 0,
                bottom: 527
            }]
        );
        for (width, height, count) in [(480, 1060, 2), (360, 1345, 3)] {
            let plan = tiles(width, height, (-1, -1));
            assert_eq!(plan.len(), count);
            assert_eq!(plan[0].top, 0);
            assert_eq!(plan[count - 1].bottom, height);
            assert!(plan.windows(2).all(|t| t[0].bottom - t[1].top == OVERLAP));
            let pixels: u32 = plan
                .iter()
                .map(|tile| scaled(width) * scaled(tile.bottom - tile.top))
                .sum();
            assert!(pixels <= PIXEL_BUDGET);
            for y in 0..height {
                assert!(plan.iter().any(|tile| (tile.top..tile.bottom).contains(&y)));
            }
        }
    }

    fn row(centre: f64) -> Row {
        Row {
            centre,
            top: centre - 4.,
            bottom: centre + 4.,
        }
    }

    #[test]
    fn maps_both_quads_and_discards_clipped_seams_and_merged_blobs() {
        let plan = tiles(480, 1060, (-1, -1));
        let second = &plan[1];
        assert_eq!(second.top, 498);
        let mut edge = detection(-1., 559., 483., 6.);
        second.translate(&mut edge, 480, 1060);
        assert_eq!(edge.bounds, OcrQuad::from_rect(0., 1057., 480., 3.));
        assert_eq!(edge.raw, edge.bounds);
        let rows = [row(530.), row(562.)];
        let mut candidates = Vec::new();
        for tile in plan {
            for y in [528., 560.] {
                let mut det = detection(20., y - f64::from(tile.top), 120., 4.);
                tile.translate(&mut det, 480, 1060);
                let centre = align(&mut det, &rows).unwrap();
                candidates.push(Candidate {
                    det,
                    context: (centre - tile.top as f64).min(tile.bottom as f64 - centre),
                });
            }
        }
        let refined = select_lines(candidates, &RgbImage::new(480, 1060));
        let title = detection(12., 5., 80., 20.);
        let mut first = vec![
            title,
            detection(20., 526., 120., 40.),
            detection(25., 528., 115., 5.),
        ];
        merge(&mut first, refined, &rows);
        assert_eq!(first.len(), 3);
        assert_eq!(first[0].bounds, title.bounds);
        assert_eq!(first[1].bounds, OcrQuad::from_rect(20., 526., 120., 8.));
        assert_eq!(first[2].bounds, OcrQuad::from_rect(20., 558., 120., 8.));
    }

    #[test]
    fn joins_a_short_prefix_without_crossing_the_next_baseline() {
        let mut number = detection(2., 10.5, 5., 3.);
        let mut text = detection(11., 10., 120., 4.);
        let mut next = detection(133., 18., 24., 4.);
        let rows = [row(12.), row(20.)];
        for d in [&mut number, &mut text, &mut next] {
            align(d, &rows).unwrap();
        }
        assert_eq!(
            join_word_fragments(vec![number, text, next], &RgbImage::new(180, 40)),
            [OcrQuad::from_rect(2., 8., 129., 8.), next.bounds]
        );
    }

    #[test]
    fn partial_refinement_preserves_lines_titles_vertical_and_tilted_text() {
        let rows = [row(38.), row(100.)];
        let mut tilted = detection(20., 98., 300., 4.);
        tilted.raw.points[1].y += 4.;
        for (old, mut part) in [
            (detection(20., 98., 300., 4.), detection(20., 98., 10., 4.)),
            (detection(40., 10., 8., 120.), detection(41., 36., 6., 4.)),
            (
                detection(20., 90., 300., 20.),
                detection(20., 98., 300., 4.),
            ),
            (tilted, detection(20., 98., 300., 4.)),
        ] {
            align(&mut part, &rows).unwrap();
            let mut first = vec![old];
            merge(&mut first, vec![part], &rows);
            assert_eq!(first[0].raw, old.raw);
            assert_eq!(first[0].bounds, old.bounds);
            assert_eq!(first.len(), 1);
        }
    }

    #[test]
    fn measures_union_on_the_aligned_baseline_only() {
        let rows = [row(100.), row(108.)];
        let old = detection(20., 96., 200., 4.);
        let aligned = |x, y, w| {
            let mut d = detection(x, y, w, 4.);
            align(&mut d, &rows).unwrap();
            d
        };
        let left = aligned(20., 100., 80.);
        let title = detection(20., 89., 200., 22.);
        assert!(!covered(&title, &[left, aligned(115., 100., 100.)], &rows));
        assert!(!covered(&old, &[left, left], &rows));
        assert!(!covered(&old, &[left, aligned(140., 106., 80.)], &rows));
        assert!(covered(&old, &[left, aligned(140., 100., 80.)], &rows));
        let shifted = aligned(20., 100., 200.);
        let mut first = vec![old];
        merge(&mut first, vec![shifted], &rows);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].bounds, shifted.bounds);
    }

    fn page(count: u32) -> RgbImage {
        RgbImage::from_fn(480, 1060, |x, y| {
            let ink = (24..400).contains(&x) && x % 4 < 2 && y / 8 < count && y % 8 < 4;
            image::Rgb([if ink { 196 } else { 24 }; 3])
        })
    }

    #[test]
    fn keeps_single_sided_seam_and_prefers_more_context_for_pairs() {
        let image = page(100);
        for paired in [false, true] {
            let mut first = vec![];
            let mut calls = 0;
            refine(&image, &mut first, (-1, -1), |_, _| {
                calls += 1;
                Ok(if calls == 1 {
                    vec![
                        detection(20., 528., 120., 4.),
                        detection(20., 544., 120., 4.),
                    ]
                } else if paired {
                    vec![detection(21., 30., 120., 4.), detection(21., 46., 120., 4.)]
                } else {
                    vec![]
                })
            })
            .unwrap();
            assert_eq!(calls, 2);
            assert_eq!(first.len(), 2);
            assert_eq!(first[0].bounds, OcrQuad::from_rect(20., 526., 120., 8.));
            let x = if paired { 21. } else { 20. };
            assert_eq!(first[1].bounds, OcrQuad::from_rect(x, 542., 120., 8.));
        }
    }

    #[test]
    fn optional_tile_failure_is_atomic_and_empty_first_pass_propagates_failure() {
        let image = page(100);
        let old = detection(20., 80., 200., 4.);
        for mut first in [vec![old], vec![]] {
            let mut calls = 0;
            let expected = first.len();
            let result = refine(&image, &mut first, (-1, -1), |_, _| {
                calls += 1;
                if calls == 1 {
                    Ok(vec![detection(20., 64., 200., 4.)])
                } else {
                    Err(crate::onnx::inference_error())
                }
            });
            assert_eq!(calls, 2);
            assert_eq!(result.is_ok(), expected == 1);
            assert_eq!(first.len(), expected);
            if let Some(d) = first.first() {
                assert_eq!(d.bounds, old.bounds);
            }
        }
    }

    #[test]
    fn budgets_joined_lines_skips_empty_tile_and_keeps_complete_prefix() {
        let mut calls = 0;
        let image = page(60);
        let mut first = vec![];
        refine(&image, &mut first, (-1, -1), |_, _| {
            calls += 1;
            Ok((0..60)
                .flat_map(|i| {
                    let y = f64::from(8 * i);
                    [detection(2., y, 6., 4.), detection(12., y, 246., 4.)]
                })
                .collect())
        })
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(first.len(), 120);
        let lines = join_word_fragments(first, &image);
        assert_eq!(lines.len(), 60);
        assert!(lines.iter().all(|line| line.bounding_rect().2 == 256.));
        for (width, expected) in [(200., MAX_LINES), (400., 75)] {
            let parts = (0..120)
                .map(|i| Candidate {
                    det: detection(20., f64::from(i * 8), width, 4.),
                    context: 20.,
                })
                .collect();
            assert_eq!(select_lines(parts, &image).len(), expected);
        }
    }

    #[test]
    fn detects_coloured_text_despite_sidebar_short_lines_and_blank_gaps() {
        for ink in [[0, 255, 0], [230, 85, 15]] {
            let image = RgbImage::from_fn(480, 1060, |x, y| {
                let length = match (y / 8) % 12 {
                    5 => 12,
                    9 | 10 => 0,
                    _ => 240,
                };
                let on = (x < 96 && x % 2 == 0)
                    || ((128..128 + length).contains(&x) && x % 4 < 2 && y < 480 && y % 8 < 6);
                image::Rgb(if on { ink } else { [85; 3] })
            });
            for first in [&[][..], &[detection(125., 0., 270., 190.)]] {
                let rows = dense_rows(&image, first);
                assert_eq!(rows.len(), 60);
                assert!(rows.iter().any(|r| r.centre == 43.));
            }
        }
    }

    #[test]
    fn rejects_bars_icons_vertical_columns_and_normal_mixed_text() {
        assert_eq!(tiles(480, 1060, (-1, -1)).len(), 2);
        for kind in 0..4 {
            let image = RgbImage::from_fn(480, 1060, |x, y| {
                let on = match kind {
                    0 => (32..56).contains(&x) && x % 4 < 2 && y < 48 && y % 8 < 4,
                    1 => x % 32 < 13 && x % 3 == 0 && y % 16 < 13 && y % 8 < 5,
                    2 => x % 24 < 7 && (x % 3 == 0 || y % 8 == 2) && y % 8 < 6,
                    _ => {
                        (x < 300 && x % 4 < 2 && y % 16 < 12)
                            || (x > 350 && x % 3 == 0 && y % 18 < 6)
                    }
                };
                image::Rgb([if on { 238 } else { 24 }; 3])
            });
            assert!(dense_rows(&image, &[]).is_empty(), "pattern {kind}");
        }
        let run = strokes(8, 6, 4);
        for unrelated in [
            detection(8., 250., 120., 6.),
            detection(400., 10., 30., 6.),
            detection(36., 8., 4., 12.),
        ] {
            assert!(dense_rows(&run, &[unrelated; 3]).is_empty());
        }
        let vertical: Vec<_> = (0..48)
            .map(|i| detection(f64::from(8 * i), 0., 8., 100.))
            .collect();
        assert!(dense_rows(&strokes(8, 6, 12), &vertical).is_empty());
    }

    #[test]
    fn shifted_centre_keeps_first_stroke_and_excludes_tight_neighbour() {
        let image = RgbImage::from_fn(480, 400, |x, y| {
            let ink = (60..180).contains(&y) && (y - 60) % 8 < 7 && x % 4 < 2;
            image::Rgb([if ink { 238 } else { 24 }; 3])
        });
        let rows = dense_rows(&image, &[]);
        let mut det = detection(20., 102.5, 300., 4.);
        assert_eq!(align(&mut det, &rows), Some(103.5));
        assert_eq!(det.bounds, OcrQuad::from_rect(20., 100., 300., 8.));
    }
}
