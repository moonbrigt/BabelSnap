use super::{AnchorConflict, FrameView, ScrollMatchOutcome};
use std::{
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    hash::Hasher,
    ops::Range,
};

// Several separated edges distinguish lettering or image detail from the
// two sides of a bubble. A rounded, antialiased corner alone is not evidence.
pub(super) fn detailed(row: &[u8]) -> bool {
    let pixels = row.as_chunks::<4>().0;
    // Four well separated sampled edges are sufficient. If the probes
    // miss thin text, keep the original exhaustive check.
    if pixels.len() >= 65
        && (0..16)
            .filter(|&i| {
                let x = 1 + i * (pixels.len() - 1) / 16;
                (0..3).any(|c| pixels[x][c].abs_diff(pixels[x - 1][c]) >= 5)
            })
            .take(4)
            .count()
            == 4
    {
        return true;
    }
    let mut edges = 0;
    let mut next = 1;
    for x in 1..pixels.len() {
        if x >= next && (0..3).any(|c| pixels[x][c].abs_diff(pixels[x - 1][c]) >= 5) {
            edges += 1;
            if edges == 4 {
                return true;
            }
            next = x + 4;
        }
    }
    false
}

pub(super) fn has_detail<'a>(rows: impl Iterator<Item = &'a [u8]>) -> bool {
    let mut detailed_rows = 0;
    let mut shades = [[0; 4]; 30];
    let mut n = 0;
    for row in rows {
        if detailed(row) {
            detailed_rows += 1;
            if detailed_rows >= 3 {
                return true;
            }
        }
        // A horizontally uniform photograph/gradient can still carry a
        // distinctive vertical profile through many different row colors.
        let shade = row.as_chunks::<4>().0[0];
        if !shades[..n].contains(&shade) {
            shades[n] = shade;
            n += 1;
            if n == shades.len() {
                return true;
            }
        }
    }
    false
}

// Six independent bands, four RGBA samples per band. Collisions only
// nominate extra candidates. No sampled equality is a placement proof.
const BANDS: usize = 6;
type Signature = [u32; BANDS];

#[derive(Debug, Default)]
pub(crate) struct Signatures {
    rows: Vec<Signature>,
}

impl Signatures {
    pub(crate) fn read(&mut self, view: FrameView<'_>) {
        let width = view.width as usize;
        let columns: [usize; BANDS * 4] = std::array::from_fn(|i| {
            let start = width * (i / 4) / BANDS;
            let end = width * (i / 4 + 1) / BANDS;
            start + (end - start) * (2 * (i % 4) + 1) / 8
        });
        self.rows.clear();
        self.rows.reserve(view.height as usize);
        for row in view.rows() {
            let pixels = row.as_chunks::<4>().0;
            let mut bands = [0; BANDS];
            for (hash, cols) in bands.iter_mut().zip(columns.as_chunks::<4>().0) {
                let [a, b, c, d] = cols.map(|x| u32::from_ne_bytes(pixels[x]));
                *hash = a.wrapping_mul(0x9e3779b1)
                    ^ b.rotate_left(7)
                    ^ c.rotate_left(15)
                    ^ d.wrapping_mul(0x85ebca77);
            }
            self.rows.push(bands);
        }
    }

    // Test both signs down to the shortest admissible overlap. A complete
    // exact band cannot fail any of these probes, even on a periodic page.
    fn shortlist(
        &self,
        next: &Self,
        previous: FrameView<'_>,
        current: FrameView<'_>,
    ) -> Result<Option<i32>, ()> {
        let h = self.rows.len();
        let mut winner = None;
        // Charge rows actually compared, since many text lines share
        // blank probes but diverge immediately. A subsequent byte check
        // can only visit rows already charged for an exact band.
        let mut budget = 4 * BANDS * h;
        for (a, b, sign) in [(&self.rows, &next.rows, 1), (&next.rows, &self.rows, -1)] {
            for dy in 1..=h.saturating_sub(super::MIN_OVERLAP) {
                let len = h - dy;
                let first = a[dy];
                let last = b[len - 1];
                let mut mask = 0u8;
                for band in 0..BANDS {
                    if first[band] == b[0][band]
                        && last[band] == a[h - 1][band]
                        && a[dy + len / 2][band] == b[len / 2][band]
                    {
                        let checked = (0..len)
                            .take_while(|&y| a[dy + y][band] == b[y][band])
                            .count();
                        budget = budget.checked_sub(checked).ok_or(())?;
                        if checked == len {
                            mask |= 1 << band;
                        }
                    }
                }
                if mask != 0 {
                    if mask.count_ones() < BANDS as u32 - 1 || winner.is_some() || len < 64 {
                        // Reject hash collisions before escalating a lone
                        // repeating sample into a full ambiguity search.
                        let (p, q) = if sign > 0 {
                            (previous, current)
                        } else {
                            (current, previous)
                        };
                        let w = p.width as usize;
                        if (0..BANDS).any(|i| {
                            let cols = w * i / BANDS * 4..w * (i + 1) / BANDS * 4;
                            mask & (1 << i) != 0
                                && (0..len)
                                    .all(|y| p.row(y + dy)[cols.clone()] == q.row(y)[cols.clone()])
                        }) {
                            return Err(());
                        }
                        continue;
                    }
                    winner = Some(sign * dy as i32);
                }
            }
        }
        Ok(winner)
    }
}

// Reverse motion puts a suffix of below at the top of above. A compact
// overlay can spoil one edge, but not both. Probe the outer bands in
// linear time, then verify at most once with the full-height matcher.
pub(super) fn reverse_overlap(above: FrameView<'_>, below: FrameView<'_>) -> bool {
    let (w, h) = (above.width as usize, above.height as usize);
    let edge = (w / BANDS).max(1) * 4;
    let possible = [0..edge, w * 4 - edge..w * 4].into_iter().any(|bytes| {
        (1..=h.saturating_sub(super::MIN_OVERLAP)).any(|dy| {
            let len = h - dy;
            [0, len - 1, len / 2]
                .into_iter()
                .all(|y| below.row(y + dy)[bytes.clone()] == above.row(y)[bytes.clone()])
        })
    });
    if !possible {
        return false;
    }
    match exact(above, below, &(0..w), Some(&(0..h))) {
        Ok(Some((
            ScrollMatchOutcome::Matched {
                seam_in_prev,
                seam_in_next,
                ..
            },
            _,
        ))) => seam_in_prev < seam_in_next,
        Err(_) | Ok(Some((ScrollMatchOutcome::NoOverlap, _))) => true,
        _ => false,
    }
}

pub(super) enum Probe {
    Found(ScrollMatchOutcome),
    Distant,
    Fallback,
}

// A stricter subset of the exact matcher. Ambiguous, sparse and short
// overlaps go through the full detail, conflict and blend checks below.
pub(super) fn probe(
    previous: FrameView<'_>,
    next: FrameView<'_>,
    a: &Signatures,
    b: &Signatures,
) -> Probe {
    if previous.format != next.format || previous.width < 144 || previous.height < 64 {
        return Probe::Fallback;
    }
    let delta = match a.shortlist(b, previous, next) {
        Ok(Some(delta)) => delta,
        Ok(None) => return Probe::Distant,
        Err(()) => return Probe::Fallback,
    };
    let dy = delta.unsigned_abs() as usize;
    let (above, below, signatures) = if delta > 0 {
        (previous, next, b)
    } else {
        (next, previous, a)
    };
    let w = above.width as usize;
    let h = above.height as usize;
    let len = h - dy;
    // A compact edge overlay can spoil one band. Each other band must
    // independently have detailed, non-repeating scanlines.
    let mut confirmed = [false; BANDS];
    for (i, _) in confirmed.iter().enumerate() {
        let cols = (w * i / BANDS) * 4..(w * (i + 1) / BANDS) * 4;
        let mut keys = [0; 12];
        let mut n = 0;
        for j in 0..64 {
            let key = signatures.rows[j * len / 64][i];
            if !keys[..n].contains(&key) {
                keys[n] = key;
                n += 1;
                if n == keys.len() {
                    break;
                }
            }
        }
        if n < keys.len() || !has_detail((0..16).map(|j| &below.row(j * len / 16)[cols.clone()])) {
            return Probe::Fallback;
        }
    }
    // Walk the overlap in address order. Split into bands only on a
    // mismatching row, to keep the common case one contiguous comparison.
    confirmed.fill(true);
    for y in 0..len {
        let (p, q) = (above.row(y + dy), below.row(y));
        if p == q {
            continue;
        }
        for (i, valid) in confirmed.iter_mut().enumerate() {
            let cols = (w * i / BANDS) * 4..(w * (i + 1) / BANDS) * 4;
            *valid &= p[cols.clone()] == q[cols];
        }
    }
    if confirmed.iter().all(|v| *v) {
        let (prev, next) = if delta > 0 { (h, len) } else { (len, h) };
        return Probe::Found(ScrollMatchOutcome::Matched {
            shift_px: dy as u32,
            seam_in_prev: prev as u32,
            seam_in_next: next as u32,
            score: 1.0,
        });
    }
    if confirmed.iter().filter(|&&v| v).count() == BANDS - 1
        && (!confirmed[0] || !confirmed[BANDS - 1])
        && let Some((outcome @ ScrollMatchOutcome::Matched { .. }, _)) =
            verify_columns(previous, next, &(0..w), &(0..h), delta, 0..h, confirmed)
    {
        return Probe::Found(outcome);
    }
    Probe::Fallback
}

pub(super) fn edge_badge(a: &[u8], b: &[u8]) -> bool {
    let Some(diff) = changed_bytes(a, b) else {
        return true;
    };
    let start = diff.start / 4;
    let end = diff.end.div_ceil(4);
    let w = a.len() / 4;
    (end * 5 <= w || (w - start) * 5 <= w)
        && end - start >= 4
        && (end - start) * 8 <= w
        && [a, b].into_iter().any(|row| {
            let pixels = row.as_chunks::<4>().0;
            pixels[start..end].iter().all(|v| *v == pixels[start])
        })
}

// A blinking caret and a separate animated edge badge may change
// together. Require unchanged texture across the rest of the viewport.
pub(super) fn idle_decorations(a: FrameView<'_>, b: FrameView<'_>) -> bool {
    let mut caret = None;
    let mut changed = 0;
    let mut detailed_rows = 0;
    for (p, q) in a.rows().zip(b.rows()) {
        if p == q {
            if detailed_rows < 32 && detailed(p) {
                detailed_rows += 1;
            }
            continue;
        }
        changed += 1;
        if changed * 8 > a.height {
            return false;
        }
        if edge_badge(p, q) {
            continue;
        }
        let Some(diff) = changed_bytes(p, q) else {
            continue;
        };
        let x = diff.start / 4;
        if diff.end > 4 * (x + 1) || caret.replace(x).is_some_and(|old| old != x) {
            return false;
        }
    }
    detailed_rows == 32
}

pub(super) fn inset_badge(p: &[u8], q: &[u8]) -> bool {
    let Some(diff) = changed_bytes(p, q) else {
        return true;
    };
    let start = diff.start / 4;
    let end = diff.end.div_ceil(4);
    if start == 0 || end == p.len() / 4 {
        return false;
    }
    [p, q].into_iter().all(|row| {
        let pixels = row.as_chunks::<4>().0;
        pixels[start..end].iter().all(|v| *v == pixels[start])
    })
}

type Match = (ScrollMatchOutcome, Option<Range<usize>>);

struct Rows<'a> {
    pixels: Vec<&'a [u8]>,
    hashes: Vec<u64>,
}

fn changed_bytes(a: &[u8], b: &[u8]) -> Option<Range<usize>> {
    let different = |(p, q): (&u8, &u8)| p != q;
    let first = a.iter().zip(b).position(different)?;
    let last = a.iter().zip(b).rposition(different)?;
    Some(first..last + 1)
}

// The hash proposes candidates only. Verify every byte of the overlapping
// rows before accepting one. Four independent accumulators avoid serializing
// the entire width of a high-resolution capture through a general-purpose hash.
fn fingerprint(row: &[u8]) -> u64 {
    let (blocks, tail) = row.as_chunks::<32>();
    let mut lanes = [0u64; 4];
    for block in blocks {
        for (lane, part) in lanes.iter_mut().zip(block.as_chunks::<8>().0) {
            *lane = (*lane ^ u64::from_ne_bytes(*part)).wrapping_mul(0x9e3779b185ebca87);
        }
    }
    let mut hash = DefaultHasher::new();
    for lane in lanes {
        hash.write_u64(lane);
    }
    hash.write(tail);
    hash.finish()
}

impl<'a> Rows<'a> {
    fn new(frame: FrameView<'a>, span: &Range<usize>) -> Self {
        let bytes = span.start * 4..span.end * 4;
        let pixels: Vec<_> = frame.rows().map(|row| &row[bytes.clone()]).collect();
        let hashes = pixels.iter().map(|row| fingerprint(row)).collect();
        Self { pixels, hashes }
    }
}

// A last resort after both direct and retained-frame matching. Require
// exact equality outside one small box and independent detail that stayed put.
pub(super) fn only_indicator_changed(previous: FrameView<'_>, next: FrameView<'_>) -> bool {
    if previous.format != next.format {
        return false;
    }
    let width = previous.width as usize * 4;
    let height = previous.height as usize;
    let (mut left, mut right) = (width, 0);
    let (mut top, mut bottom) = (height, 0);
    for (y, (a, b)) in previous.rows().zip(next.rows()).enumerate() {
        if a == b {
            continue;
        }
        top = top.min(y);
        bottom = y + 1;
        if (bottom - top) * 6 > height {
            return false;
        }
        let diff = changed_bytes(a, b).expect("different rows");
        left = left.min(diff.start);
        right = right.max(diff.end);
        if (right - left) * 6 > width {
            return false;
        }
    }
    has_detail((0..top).chain(bottom..height).map(|y| previous.row(y)))
}

// Equal full-width rows propose integer shifts. Common whitespace and flat bubble
// interiors cannot vote. Verify every interior pixel before using an exact seam.
pub(super) fn exact(
    previous: FrameView<'_>,
    next: FrameView<'_>,
    span: &Range<usize>,
    known: Option<&Range<usize>>,
) -> Result<Option<Match>, AnchorConflict> {
    if previous.format != next.format {
        return Ok(None);
    }
    // The first frame and recovery may use a different span from fast_match.
    // With neither edge fixed, a valid exact shift needs a complete matching
    // band over the full overlap, just as in Signatures::shortlist.
    let h = previous.height as usize;
    let differs = |y| {
        let cols = span.start * 4..span.end * 4;
        previous.row(y)[cols.clone()] != next.row(y)[cols]
    };
    if h >= 256
        && span.len() >= 144
        && differs(0)
        && differs(h - 1)
        && known.is_none_or(|body| *body == (0..h))
    {
        let rect = super::viewport::rect(span.clone(), 0..h);
        let (p, q) = (previous.subview(rect), next.subview(rect));
        let (mut left, mut right) = (Signatures::default(), Signatures::default());
        left.read(p);
        right.read(q);
        if matches!(left.shortlist(&right, p, q), Ok(None)) {
            return Ok(None);
        }
    }
    let a = Rows::new(previous, span);
    let b = Rows::new(next, span);
    let resolve = |result: Option<Match>, body: &Range<usize>| match result {
        Some((ScrollMatchOutcome::NoOverlap, _)) => Err(AnchorConflict::MultipleOffsets),
        Some(found) => Ok(Some(found)),
        None => Ok(stable_columns(previous, next, span, body)),
    };
    if let Some(body) = known {
        return resolve(search_region(&a, &b, body), body);
    }
    let fixed_top = a
        .hashes
        .iter()
        .zip(&b.hashes)
        .take_while(|(p, q)| p == q)
        .count();
    if fixed_top == h {
        return Ok((a.pixels == b.pixels).then_some((ScrollMatchOutcome::Stationary, None)));
    }
    let fixed_bottom = a
        .hashes
        .iter()
        .zip(&b.hashes)
        .rev()
        .take_while(|(p, q)| p == q)
        .count();
    // Limit provisional chrome so that white gaps touching either edge cannot
    // remove all the moving content from the search.
    let detected = fixed_top.min(h / 3)..h - fixed_bottom.min(h / 3);
    resolve(search(&a, &b, detected.clone(), Purpose::Place), &detected)
}

fn search_region(a: &Rows<'_>, b: &Rows<'_>, body: &Range<usize>) -> Option<Match> {
    if a.pixels[body.clone()] == b.pixels[body.clone()] {
        Some((ScrollMatchOutcome::Stationary, None))
    } else {
        search(a, b, body.clone(), Purpose::Place)
    }
}

enum Purpose {
    Place,
    CheckConflict,
}

fn search(a: &Rows<'_>, b: &Rows<'_>, body: Range<usize>, purpose: Purpose) -> Option<Match> {
    let h = a.hashes.len();
    let mut locations = HashMap::<u64, Vec<usize>>::new();
    for y in body.clone() {
        locations.entry(a.hashes[y]).or_default().push(y);
    }
    let mut votes = vec![0u32; h * 2];
    for y in body.clone() {
        if let Some(rows) = locations.get(&b.hashes[y])
            && rows.len() <= 24
        {
            for pos in rows {
                votes[h + pos - y] += 1;
            }
        }
    }
    let mut found = None;
    for (index, count) in votes.into_iter().enumerate() {
        let signed = index as i32 - h as i32;
        let dy = signed.unsigned_abs() as usize;
        if count < 4 || dy == 0 || dy + 16 > body.len() {
            continue;
        }
        let (p, q) = if signed > 0 { (a, b) } else { (b, a) };
        let start = body.start;
        let end = body.end - dy;
        if p.hashes[start + dy..end + dy] != q.hashes[start..end] {
            continue;
        }
        let mut moving = body.clone();
        while moving.start > 0 && p.hashes[moving.start - 1 + dy] == q.hashes[moving.start - 1] {
            moving.start -= 1;
        }
        while moving.end < h && p.hashes[moving.end] == q.hashes[moving.end - dy] {
            moving.end += 1;
        }
        let start = moving.start;
        let end = moving.end - dy;
        // Require distinct row transitions, including vertical contrast on pages
        // made of horizontal lines. A single flat strip is never an anchor.
        let evidence = q.hashes[start..end]
            .windows(2)
            .filter(|v| v[0] != v[1])
            .collect::<HashSet<_>>()
            .len();
        if evidence < 4 || !has_detail(q.pixels[start..end].iter().copied()) {
            continue;
        }
        // A short, narrow overlap may disprove another pane's shift. It must
        // never supply a positive placement without two independent halves.
        if matches!(purpose, Purpose::Place) && end - start < (h / 5).min(64) {
            // Fast gestures can leave only part of one line. Never lower the
            // floor for a single corner, caret, or narrow changing column.
            let rows = &q.pixels[start..end];
            let mid = rows[0].len() / 8 * 4;
            if mid < 16 * 4
                || evidence < 8
                || !has_detail(rows.iter().map(|row| &row[..mid]))
                || !has_detail(rows.iter().map(|row| &row[mid..]))
            {
                continue;
            }
        }
        if !p.pixels[start + dy..end + dy]
            .iter()
            .eq(&q.pixels[start..end])
        {
            continue;
        }
        // Both offsets passed the detail checks (including the stricter
        // short-overlap test) and agree byte for byte. More transitions in
        // the longer overlap do not disprove the second possible direction.
        if matches!(purpose, Purpose::CheckConflict) || found.is_some() {
            return Some((ScrollMatchOutcome::NoOverlap, None));
        }
        let seam = moving.end - dy;
        let (prev, next) = if signed > 0 {
            (seam + dy, seam)
        } else {
            (seam, seam + dy)
        };
        found = Some((
            ScrollMatchOutcome::Matched {
                shift_px: dy as u32,
                seam_in_prev: prev as u32,
                seam_in_next: next as u32,
                score: 1.0,
            },
            Some(moving),
        ));
    }
    found
}

/// A floating control or late tile can change a localized part of every
/// candidate seam. Require independent agreements in unaffected bands, then check
/// the entire overlap outside a single compact group of changing columns.
fn stable_columns(
    previous: FrameView<'_>,
    next: FrameView<'_>,
    span: &Range<usize>,
    body: &Range<usize>,
) -> Option<Match> {
    const COUNT: usize = BANDS;
    if previous.format != next.format || span.len() < COUNT * 24 || body.len() < 48 {
        return None;
    }
    let bands = std::array::from_fn::<_, COUNT, _>(|i| {
        span.start + i * span.len() / COUNT..span.start + (i + 1) * span.len() / COUNT
    });
    let mut shift = None;
    let mut common = 0..previous.height as usize;
    let mut confirmed = [false; COUNT];
    for (i, band) in bands.iter().enumerate() {
        if let Some((
            ScrollMatchOutcome::Matched {
                seam_in_prev,
                seam_in_next,
                ..
            },
            Some(verified),
        )) = search_region(&Rows::new(previous, band), &Rows::new(next, band), body)
        {
            let delta = seam_in_prev as i32 - seam_in_next as i32;
            if shift.replace(delta).is_some_and(|other| other != delta) {
                return Some((ScrollMatchOutcome::NoOverlap, None));
            }
            common.start = common.start.max(verified.start);
            common.end = common.end.min(verified.end);
            confirmed[i] = true;
        }
    }
    verify_columns(previous, next, span, body, shift?, common, confirmed)
}

fn verify_columns(
    previous: FrameView<'_>,
    next: FrameView<'_>,
    span: &Range<usize>,
    body: &Range<usize>,
    delta: i32,
    common: Range<usize>,
    confirmed: [bool; BANDS],
) -> Option<Match> {
    const COUNT: usize = BANDS;
    let bands = std::array::from_fn::<_, COUNT, _>(|i| {
        span.start + i * span.len() / COUNT..span.start + (i + 1) * span.len() / COUNT
    });
    let dy = delta.unsigned_abs() as usize;
    let (above, below) = if delta > 0 {
        (previous, next)
    } else {
        (next, previous)
    };
    let mut changed = 0..0;
    for (i, band) in bands.iter().enumerate() {
        if confirmed[i] {
            continue;
        }
        let cols = band.start * 4..band.end * 4;
        if (common.start..common.end - dy)
            .any(|y| above.row(y + dy)[cols.clone()] != below.row(y)[cols.clone()])
        {
            if changed.is_empty() {
                changed.start = i;
            }
            changed.end = i + 1;
        }
    }
    if changed.is_empty() || changed.len() > 2 {
        return None;
    }
    let edge = changed.start == 0 || changed.end == COUNT;
    if edge {
        // An edge toast or caret has no second flank. Require a majority
        // of all bands and bound the actual damage below.
        if confirmed.iter().filter(|&&v| v).count() <= COUNT / 2 {
            return None;
        }
    } else if !confirmed[..changed.start].contains(&true)
        || !confirmed[changed.end..].contains(&true)
    {
        return None;
    }
    let end = common.end - dy;
    // Verify the actual bounds of the moving tile. A center pane can straddle
    // bands and share periodic separators with stationary side panels.
    let cols = bands[changed.start].start * 4..bands[changed.end - 1].end * 4;
    let (mut left, mut right) = (cols.len(), 0);
    let (mut aligned, mut run) = (0usize, 0usize);
    let mut seam = None;
    for y in common.start..end {
        let a = &above.row(y + dy)[cols.clone()];
        let b = &below.row(y)[cols.clone()];
        if a == b {
            aligned += 1;
            run += 1;
            if run >= 4 {
                seam = Some(y + 1);
            }
        } else {
            run = 0;
            let diff = changed_bytes(a, b).expect("different rows");
            left = left.min(diff.start);
            right = right.max(diff.end);
        }
    }
    let interior = (cols.start + left) / 4..(cols.start + right).div_ceil(4);
    if edge && (interior.len() * 5 > span.len() || aligned * 2 < end - common.start) {
        return None;
    }
    let Some(seam) = seam.filter(|_| aligned * 5 >= end - common.start) else {
        return Some((ScrollMatchOutcome::NoOverlap, None));
    };
    // Even a narrow column can carry its own detailed vertical sequence.
    if !interior.is_empty() && possible_conflict(previous, next, &interior, body) {
        let a = Rows::new(previous, &interior);
        let b = Rows::new(next, &interior);
        if a.pixels[body.clone()] != b.pixels[body.clone()]
            && search(&a, &b, body.clone(), Purpose::CheckConflict).is_some()
        {
            // This span disagrees at delta, but agrees at a different offset.
            return Some((ScrollMatchOutcome::NoOverlap, None));
        }
    }
    // Preserve committed pixels unless the old corner contains a solid
    // obstruction and the new frame reveals the surrounding texture.
    let seam = if edge && cleared_corner(above, below, interior, seam..end, dy) {
        seam
    } else {
        end
    };
    let (prev, next) = if delta > 0 {
        (seam + dy, seam)
    } else {
        (seam, seam + dy)
    };
    Some((
        ScrollMatchOutcome::Matched {
            shift_px: dy as u32,
            seam_in_prev: prev as u32,
            seam_in_next: next as u32,
            score: 1.0,
        },
        Some(common),
    ))
}

// A competing offset must align both boundary rows. Most toast columns
// can be excluded here without allocating another pair of hash tables.
fn possible_conflict(
    a: FrameView<'_>,
    b: FrameView<'_>,
    columns: &Range<usize>,
    body: &Range<usize>,
) -> bool {
    let bytes = columns.start * 4..columns.end * 4;
    [(a, b), (b, a)].into_iter().any(|(p, q)| {
        (1..=body.len().saturating_sub(super::MIN_OVERLAP)).any(|d| {
            p.row(body.start + d)[bytes.clone()] == q.row(body.start)[bytes.clone()]
                && p.row(body.end - 1)[bytes.clone()] == q.row(body.end - 1 - d)[bytes.clone()]
        })
    })
}

fn cleared_corner(
    above: FrameView<'_>,
    below: FrameView<'_>,
    columns: Range<usize>,
    rows: Range<usize>,
    dy: usize,
) -> bool {
    if rows.len() < 4 || columns.len() < 4 {
        return false;
    }
    // The search band can stop short of the actual screen edge.
    let width = above.width as usize;
    let (patch, neighbor) = if columns.start < width - columns.end {
        (0..columns.end, columns.end)
    } else {
        (columns.start..width, columns.start - 1)
    };
    let color = above.row(rows.start + dy).as_chunks::<4>().0[patch.start];
    let mut boundary = 0;
    let mut revealed = 0;
    for y in rows.clone() {
        let old = above.row(y + dy).as_chunks::<4>().0;
        if old[patch.clone()].iter().any(|&p| p != color) {
            return false;
        }
        boundary += usize::from(old[neighbor] != color);
        let bytes = patch.start * 4..patch.end * 4;
        let new = &below.row(y)[bytes.clone()];
        revealed += usize::from(y > rows.start && new != &below.row(y - 1)[bytes] && detailed(new));
    }
    boundary * 2 >= rows.len() && revealed * 2 >= rows.len()
}

#[test]
fn blank_sample_columns_exhaust_the_budget_and_fall_back_to_real_pixels() {
    let pixels: Vec<_> = (0..1088)
        .flat_map(|y: usize| {
            (0..192).flat_map(move |x: usize| {
                if x % 8 == 4 {
                    [255; 4]
                } else {
                    [x.wrapping_mul(73) as u8, y as u8, (y >> 8) as u8, 255]
                }
            })
        })
        .collect();
    let a = FrameView::rgba(192, 1024, &pixels);
    let b = FrameView::rgba(192, 1024, &pixels[64 * 192 * 4..]);
    let mut first = Signatures::default();
    first.read(a);
    let mut second = Signatures::default();
    second.read(b);
    assert!(first.rows.iter().all(|s| *s == first.rows[0]));
    assert!(matches!(probe(a, b, &first, &second), Probe::Fallback));
    assert!(matches!(
        super::ScrollMatcher::match_frames(a, b),
        ScrollMatchOutcome::Matched { shift_px: 64, .. }
    ));
}
