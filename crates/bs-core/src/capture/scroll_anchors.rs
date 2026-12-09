use super::{FrameView, ScrollMatchOutcome};
use std::{
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    hash::Hasher,
    ops::Range,
};

// Several separated edges distinguish lettering or image detail from the
// two sides of a bubble. A rounded, antialiased corner alone is not evidence.
fn detailed(row: &[u8]) -> bool {
    let pixels = row.as_chunks::<4>().0;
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
    let mut shades = HashSet::new();
    for row in rows {
        if detailed(row) {
            detailed_rows += 1;
            if detailed_rows >= 3 {
                return true;
            }
        }
        // A horizontally uniform photograph/gradient can still carry a
        // distinctive vertical profile through many different row colors.
        shades.insert(&row[..4]);
        if shades.len() >= 30 {
            return true;
        }
    }
    false
}

type Match = (ScrollMatchOutcome, Option<Range<usize>>);

struct Rows<'a> {
    pixels: Vec<&'a [u8]>,
    hashes: Vec<u64>,
}

impl<'a> Rows<'a> {
    fn new(frame: FrameView<'a>, span: &Range<usize>) -> Self {
        let bytes = span.start * 4..span.end * 4;
        let pixels: Vec<_> = frame.rows().map(|row| &row[bytes.clone()]).collect();
        let hashes = pixels
            .iter()
            .map(|row| {
                let mut hash = DefaultHasher::new();
                hash.write(row);
                hash.finish()
            })
            .collect();
        Self { pixels, hashes }
    }
}

// Equal full-width rows propose integer shifts. Common whitespace and flat bubble
// interiors cannot vote. Verify every interior pixel before using an exact seam.
pub(super) fn exact(
    previous: FrameView<'_>,
    next: FrameView<'_>,
    span: &Range<usize>,
    known: Option<&Range<usize>>,
) -> Option<Match> {
    if previous.format != next.format {
        return None;
    }
    let a = Rows::new(previous, span);
    let b = Rows::new(next, span);
    let h = a.hashes.len();
    if let Some(body) = known {
        return if a.pixels[body.clone()] == b.pixels[body.clone()] {
            Some((ScrollMatchOutcome::Stationary, None))
        } else {
            search(&a, &b, body.clone())
        };
    }
    let fixed_top = a
        .hashes
        .iter()
        .zip(&b.hashes)
        .take_while(|(p, q)| p == q)
        .count();
    if fixed_top == h {
        return Some((ScrollMatchOutcome::Stationary, None));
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
    search(&a, &b, detected)
}

fn search(a: &Rows<'_>, b: &Rows<'_>, body: Range<usize>) -> Option<Match> {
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
    let (mut best, mut runner_up) = (0usize, 0usize);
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
        if end - start < (h / 5).min(64) {
            continue;
        }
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
        if !p.pixels[start + dy..end + dy]
            .iter()
            .eq(&q.pixels[start..end])
        {
            continue;
        }
        if evidence <= best {
            runner_up = runner_up.max(evidence);
            continue;
        }
        runner_up = best;
        best = evidence;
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
    // Repeating rows offer the same set of transitions at multiple offsets.
    // A clipped rounded corner offers fewer distinct transitions than its numbered message.
    if runner_up > 0 && best < runner_up + (runner_up / 3).max(3) {
        Some((ScrollMatchOutcome::NoOverlap, None))
    } else {
        found
    }
}
