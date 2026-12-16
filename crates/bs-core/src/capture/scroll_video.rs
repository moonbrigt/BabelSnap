//! Rigid motion around a changing rectangle. Local patches nominate a shift,
//! then full scanlines bound every changed pixel at that shift.
use super::{FrameView, ScrollMatchOutcome, sample};
use std::ops::Range;

const LANES: usize = 24;
const MIN_VOTES: u16 = 6;

fn patch(width: usize, lane: usize) -> Range<usize> {
    let x = ((2 * lane + 1) * width / (2 * LANES)).clamp(8, width - 8);
    (x - 8) * 4..(x + 8) * 4
}

// Only patches unique in both frames vote. A slot collision, just like
// repeated text or a solid margin, discards evidence instead of adding it.
fn displacement(
    a: FrameView<'_>,
    b: FrameView<'_>,
    matches: &mut Vec<(i32, u16, u16)>,
) -> Option<i32> {
    let h = a.height as usize;
    let mut votes = vec![0u16; 2 * h];
    let mut winner = None;
    let mut slots = vec![[0usize; 2]; (2 * h).next_power_of_two()];
    let columns = (0..LANES).map(|i| patch(a.width as usize, i));
    for (lane, bytes) in columns.enumerate() {
        votes.fill(0);
        slots.fill([0; 2]);
        for (side, frame) in [a, b].into_iter().enumerate() {
            for (y, row) in frame.rows().enumerate() {
                let mut hash = 0u64;
                for word in row[bytes.clone()].as_chunks::<8>().0 {
                    hash = (hash ^ u64::from_ne_bytes(*word)).wrapping_mul(0x9e3779b185ebca87);
                }
                let index = (hash >> 32) as usize & (slots.len() - 1);
                let slot = &mut slots[index][side];
                *slot = if *slot == 0 { y + 1 } else { usize::MAX };
            }
        }
        for &[p, q] in &slots {
            if (1..=h).contains(&p)
                && (1..=h).contains(&q)
                && a.row(p - 1)[bytes.clone()] == b.row(q - 1)[bytes.clone()]
            {
                let d = p as i32 - q as i32;
                matches.push((d, lane as u16, (p.min(q) - 1) as u16));
                let count = &mut votes[h + p - q];
                *count += 1;
                // Even one detailed column can contradict the proposed motion.
                if *count == MIN_VOTES && winner.replace(d).is_some_and(|old| old != d) {
                    return None;
                }
            }
        }
    }
    winner
}

pub(super) fn align(a: FrameView<'_>, b: FrameView<'_>) -> Option<ScrollMatchOutcome> {
    let (w, h) = (a.width as usize, a.height as usize);
    if w < 256 || !(128..=16384).contains(&h) || a.format != b.format || !possible_surround(a, b) {
        return None;
    }
    let mut matches = Vec::new();
    let delta = displacement(a, b, &mut matches)?;
    let dy = delta.unsigned_abs() as usize;
    let len = h - dy;
    if len < 64 {
        return None;
    }
    let (above, below) = if delta > 0 { (a, b) } else { (b, a) };
    let (mut left, mut right, mut top, mut bottom) = (w, 0, len, 0);
    let mut coverage = 0;
    for y in 0..len {
        let (p, q) = (above.row(y + dy), below.row(y));
        if p == q {
            continue;
        }
        let mut pixels = p
            .as_chunks::<4>()
            .0
            .iter()
            .zip(q.as_chunks::<4>().0)
            .enumerate();
        let (start, _) = pixels.find(|(_, (a, b))| a != b)?;
        let end = pixels.rfind(|(_, (a, b))| a != b).map_or(start, |(x, _)| x);
        left = left.min(start);
        right = right.max(end + 1);
        coverage += end + 1 - start;
        top = top.min(y);
        bottom = y + 1;
        if right - left > w * 9 / 10 || bottom - top > h * 4 / 5 {
            return None;
        }
    }
    // Leave small overlays, exact frames and full-height independent
    // panes to the existing seam and conflict checks.
    if right.saturating_sub(left) < w / 4
        || bottom.saturating_sub(top) < 4
        || coverage * 4 < (right - left) * (bottom - top) * 3
    {
        return None;
    }
    // A moving object inside the player must never move the page itself.
    let mut counts = [0u16; LANES];
    for (d, lane, row) in matches {
        let lane = lane as usize;
        let bytes = patch(w, lane);
        if d == delta
            && (!(top..bottom).contains(&(row as usize))
                || bytes.end <= left * 4
                || bytes.start >= right * 4)
        {
            counts[lane] += 1;
        }
    }
    let supports = |&n: &u16| n >= MIN_VOTES;
    if counts.iter().rposition(supports)? - counts.iter().position(supports)? < LANES / 4 {
        return None;
    }
    if delta == 0 {
        return Some(ScrollMatchOutcome::Stationary);
    }
    let (prev, next) = if delta > 0 { (h, len) } else { (len, h) };
    Some(ScrollMatchOutcome::Matched {
        shift_px: dy as u32,
        seam_in_prev: prev as u32,
        seam_in_next: next as u32,
        score: 1.0,
    })
}

// A rectangle at most 90% wide must leave at least one of these columns
// intact. This rules out fully unrelated frames without building patch tables.
fn possible_surround(a: FrameView<'_>, b: FrameView<'_>) -> bool {
    let (w, h) = (a.width as usize, a.height as usize);
    [w / 32, w - 1 - w / 32].into_iter().any(|x| {
        let pixel = |f: FrameView<'_>, y| f.row(y).as_chunks::<4>().0[x];
        [(a, b), (b, a)].into_iter().any(|(upper, lower)| {
            (0..=h - 64).any(|d| {
                (0..8).all(|k| {
                    let y = sample(k, 8, h - d);
                    pixel(upper, y + d) == pixel(lower, y)
                })
            })
        })
    })
}

// Rule out unrelated locked views before searching each retained anchor.
// Every phase is checked, including short exact overlaps. The fractional
// path blends at most 1/4 of an adjacent pixel with six levels of slack.
pub(super) fn unrelated(a: FrameView<'_>, b: FrameView<'_>, span: &Range<usize>) -> bool {
    let h = a.height as usize;
    if !(256..=16384).contains(&h) || span.len() < 144 {
        return false;
    }
    let read = |frame: FrameView<'_>| {
        frame
            .rows()
            .map(|row| {
                std::array::from_fn::<_, 16, _>(|i| {
                    let x = span.start + (2 * i + 1) * span.len() / 32;
                    frame.gray(&row.as_chunks::<4>().0[x])
                })
            })
            .collect::<Vec<_>>()
    };
    let (p, q) = (read(a), read(b));
    let limit = (h - super::MIN_OVERLAP) as i32;
    let minimum = (h / 6).min(96);
    (-limit..=limit).all(|d| {
        let (i, j) = (d.max(0) as usize, (-d).max(0) as usize);
        let overlap = h - i - j;
        let mut error = 0;
        let mut peak = 0;
        let mut changed = 0u128;
        // Vary the phase within each interval so periodic line spacing
        // cannot put every probe in the blank gap between glyphs.
        for k in 0..48 {
            let phase = (k * k * 31 + k * 17) % 47;
            let y = (k * 47 + phase) * overlap / (48 * 47);
            let (left, right) = (p[i + y], q[j + y]);
            changed |= u128::from_ne_bytes(left) ^ u128::from_ne_bytes(right);
            if overlap >= minimum {
                for x in 0..16 {
                    let diff = left[x].abs_diff(right[x]);
                    error += u32::from(diff);
                    peak = peak.max(diff);
                }
                if error <= 48 * 16 * 16 || peak <= 70 {
                    continue;
                }
            }
            // At short overlaps only exact matches remain. Preserve a
            // possible two-band overlay even when its pixels differ greatly.
            let unchanged_edges = changed.leading_zeros() / 8 + changed.trailing_zeros() / 8;
            if unchanged_edges < 9 {
                return true;
            }
        }
        false
    })
}
