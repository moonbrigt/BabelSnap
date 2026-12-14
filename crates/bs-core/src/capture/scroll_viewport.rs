use super::{FrameView, IntRect};
use std::ops::Range;

const MIN_SIDE: usize = 48;
const CHANGE: u8 = 2;

// A projection of significant luminance changes is insensitive to fixed texture.
// Ignore isolated thin column runs before deriving the vertical bounds: a
// blinking caret or a moving scrollbar thumb can otherwise span the entire page.
pub(super) fn detect(previous: FrameView<'_>, next: FrameView<'_>) -> Option<IntRect> {
    let (w, h) = (previous.width as usize, previous.height as usize);
    if w < MIN_SIDE || h < MIN_SIDE {
        return None;
    }
    let mut columns = vec![0u32; w];
    for (a, b) in previous.rows().zip(next.rows()).step_by(2) {
        for ((count, p), q) in columns
            .iter_mut()
            .zip(a.as_chunks::<4>().0)
            .zip(b.as_chunks::<4>().0)
        {
            *count += u32::from(changed(p, q, previous, next));
        }
    }
    let peak = columns.iter().copied().max()?;
    let runs = substantial_runs(&columns, |count| *count >= 2, w);
    let mut active = runs.filter(|run| {
        // A rail badge changes a short, isolated run of columns. Preserve
        // wide, sparse text and narrow columns changing down the page.
        run.len() * 5 >= w || columns[run.clone()].iter().any(|&n| n * 5 >= peak)
    });
    let first = active.next()?;
    let left = first.start;
    let right = active.last().unwrap_or(first).end;
    if right - left < MIN_SIDE {
        return None;
    }
    // A clock can change dozens of pixels but only within a small part
    // of the row. Find widely separated changes, then restore any quiet
    // margins at the verified displacement in extend().
    let moving = |&y: &usize| {
        let bytes = left * 4..right * 4;
        let mut changes = previous.row(y)[bytes.clone()]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(next.row(y)[bytes].as_chunks::<4>().0)
            .enumerate()
            .filter(|(_, (p, q))| changed(p, q, previous, next));
        let Some((first, _)) = changes.next() else {
            return false;
        };
        changes.nth(1).is_some()
            && changes
                .next_back()
                .is_some_and(|(last, _)| (last - first) * 4 >= right - left)
    };
    let mut rows = (0..h).filter(moving);
    let top = rows.next()?;
    let bottom = rows.next_back()? + 1;
    (bottom - top >= MIN_SIDE).then(|| rect(left..right, top..bottom))
}

fn substantial_runs<T>(
    columns: &[T],
    active: impl Fn(&T) -> bool,
    frame_width: usize,
) -> impl Iterator<Item = Range<usize>> {
    let minimum = minimum_columns(frame_width);
    columns
        .split(move |column| !active(column))
        .scan(0, |x, run| {
            let start = *x;
            *x += run.len() + 1;
            Some(start..start + run.len())
        })
        .filter(move |run| run.len() >= minimum)
}

fn minimum_columns(width: usize) -> usize {
    (width / 30).clamp(4, 14)
}

// Reuse the verified displacement to distinguish newly moving columns from
// fixed chrome and unrelated changes outside the established viewport.
pub(super) fn extend_motion(
    above: FrameView<'_>,
    below: FrameView<'_>,
    r: IntRect,
    dy: usize,
) -> IntRect {
    let (left, right) = (r.x as usize, r.right() as usize);
    let w = above.width as usize;
    if left == 0 && right == w {
        return r;
    }
    let rows = r.y as usize..r.bottom() as usize;
    let mut counts = vec![(0u32, 0u32); w];
    for y in rows.start..rows.end - dy {
        let same = above.row(y).as_chunks::<4>().0;
        let shifted = above.row(y + dy).as_chunks::<4>().0;
        let next = below.row(y).as_chunks::<4>().0;
        for x in (0..left).chain(right..w) {
            counts[x].0 += u32::from(changed(&same[x], &next[x], above, below));
            counts[x].1 += u32::from(changed(&shifted[x], &next[x], above, below));
        }
    }
    // Require actual motion, and allow minor pixel noise in the shifted overlap.
    let moving = |&(fixed, shifted): &(u32, u32)| fixed >= 2 && shifted * 20 <= fixed;
    let left = substantial_runs(&counts[..left], moving, w)
        .next()
        .map_or(left, |run| run.start);
    let right = substantial_runs(&counts[right..], moving, w)
        .last()
        .map_or(right, |run| right + run.end);
    // A wide image or a sparse label may first appear in the new rows.
    // Never cross a column that contradicts the verified displacement.
    let enters = |x: usize| {
        let mut first = None;
        let mut contrast = false;
        let mut fresh = false;
        for y in rows.end - dy..rows.end {
            let old = &above.row(y).as_chunks::<4>().0[x];
            let new = &below.row(y).as_chunks::<4>().0[x];
            // Unchanged paper contributes the contrast of monochrome ink.
            let value = below.gray(new);
            contrast |= first.get_or_insert(value).abs_diff(value) > CHANGE;
            fresh |= changed(old, new, above, below);
            if fresh && contrast {
                return true;
            }
        }
        false
    };
    let aligned = |&x: &usize| counts[x].1 == 0;
    let mut incoming = vec![false; w];
    for x in (0..left)
        .rev()
        .take_while(aligned)
        .chain((right..w).take_while(aligned))
    {
        incoming[x] = enters(x);
    }
    let enters = |&x: &usize| incoming[x];
    // A one-pixel animation step exposes only a single scanline, so vertical
    // contrast cannot confirm it yet. Look for several independent edges in
    // a contiguous new strip. A solid sidebar badge still fails this test.
    let old = above.row(rows.end - 1).as_chunks::<4>().0;
    let line = below.row(rows.end - 1);
    let new = line.as_chunks::<4>().0;
    let fresh = |x: usize| {
        counts[x].1 == 0
            && if above.format == below.format {
                old[x] != new[x]
            } else {
                changed(&old[x], &new[x], above, below)
            }
    };
    let widen = |n: usize, strip: Range<usize>| {
        if strip.len() > n
            && strip.len() >= minimum_columns(w)
            && super::anchors::detailed(&line[strip.start * 4..strip.end * 4])
        {
            strip.len()
        } else if n >= minimum_columns(w) {
            n
        } else {
            0
        }
    };
    // Inside a textured scanline, one pixel can equal the old canvas.
    // Bridge only a single aligned pixel between changing, textured neighbors.
    // Never cross a quiet gutter or a separate solid badge.
    let continuous = |&x: &usize| {
        fresh(x)
            || (x >= 2
                && x + 2 < w
                && counts[x].1 == 0
                && fresh(x - 1)
                && fresh(x + 1)
                && new[x - 2] != new[x - 1]
                && new[x + 1] != new[x + 2])
    };
    let a = left - (0..left).rev().take_while(continuous).count();
    let b = right + (right..w).take_while(continuous).count();
    let left = left - widen((0..left).rev().take_while(enters).count(), a..left);
    let right = right + widen((right..w).take_while(enters).count(), right..b);
    // Join nearby ink strokes for the horizontal detail check only. A
    // solid badge still lacks the independent edges needed across a gutter.
    let mut last_end = None;
    for x in 0..w {
        if incoming[x] {
            if let Some(end) = last_end
                && x - end <= 4
            {
                incoming[end..x].fill(true);
            }
            last_end = Some(x + 1);
        }
    }
    let labels = substantial_runs(&incoming, |&v| v, w).filter(|run| {
        (rows.end - dy..rows.end)
            .any(|y| super::anchors::detailed(&below.row(y)[run.start * 4..run.end * 4]))
    });
    let span = labels.fold(left..right, |span, label| {
        span.start.min(label.start)..span.end.max(label.end)
    });
    rect(span, rows)
}

fn changed(p: &[u8; 4], q: &[u8; 4], previous: FrameView<'_>, next: FrameView<'_>) -> bool {
    (previous.format != next.format || p != q) && previous.gray(p).abs_diff(next.gray(q)) > CHANGE
}

pub(super) fn rect(x: Range<usize>, y: Range<usize>) -> IntRect {
    IntRect::new(
        x.start as i32,
        y.start as i32,
        x.len() as i32,
        y.len() as i32,
    )
}

// Blank rows at the viewport edges do not register as motion. Restore them
// when they agree at the verified displacement, stopping at fixed chrome.
pub(super) fn extend(
    previous: FrameView<'_>,
    next: FrameView<'_>,
    r: IntRect,
    dy: usize,
) -> IntRect {
    let (mut top, mut bottom) = (r.y as usize, r.bottom() as usize);
    let (mut left, mut right) = (r.x as usize, r.right() as usize);
    let aligned_row = |a, b, fixed| {
        let bytes = left * 4..right * 4;
        let differences = |p, q| {
            previous.row(p)[bytes.clone()]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(next.row(q)[bytes.clone()].as_chunks::<4>().0)
                .filter(|(p, q)| changed(p, q, previous, next))
                .count()
        };
        // A narrow line can scroll even when most of its row is blank.
        // Isolated edge noise must not turn that line into permanent chrome.
        let shifted = differences(a, b);
        shifted == 0 || (shifted == 1 && differences(fixed, fixed) >= 4)
    };
    while top > 0 && aligned_row(top - 1 + dy, top - 1, top - 1) {
        top -= 1;
    }
    while bottom < previous.height as usize && aligned_row(bottom, bottom - dy, bottom) {
        bottom += 1;
    }
    // Expand through quiet canvas adjacent to the detected content. A column
    // must agree after scrolling and share the neighboring canvas color.
    let canvas = |x, neighbor| {
        let p = |frame: FrameView<'_>, y, x: usize| {
            let row = frame.row(y);
            frame.gray(&row.as_chunks::<4>().0[x])
        };
        let rows = top..bottom - dy;
        let mut adjacent = 0;
        let mut range = (u8::MAX, u8::MIN);
        for y in rows.clone() {
            let a = p(previous, y + dy, x);
            let b = p(next, y, x);
            if a.abs_diff(b) > CHANGE {
                return false;
            }
            range = (range.0.min(a), range.1.max(a));
            adjacent += usize::from(
                a.abs_diff(p(previous, y + dy, neighbor)) <= 10
                    && b.abs_diff(p(next, y, neighbor)) <= 10,
            );
        }
        // A whole-row motion leaves common leading digits ("000") and table
        // stripes unchanged at zero displacement. They are still content when
        // the entire column aligns at dy and shares the table's canvas.
        adjacent * 4 >= rows.len() * 3 || (range.1 - range.0 > CHANGE && adjacent * 4 >= rows.len())
    };
    while left > 0 && canvas(left - 1, left) {
        left -= 1;
    }
    while right < previous.width as usize && canvas(right, right - 1) {
        right += 1;
    }
    // A sparse margin may have looked like a detached badge in the first
    // projection. Check its motion before committing even the first strip.
    extend_motion(previous, next, rect(left..right, top..bottom), dy)
}
