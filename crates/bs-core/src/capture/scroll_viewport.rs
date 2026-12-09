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
    let mut runs = substantial_runs(&columns, |count| *count >= 2, w);
    let first = runs.next()?;
    let left = first.start;
    let right = runs.last().unwrap_or(first).end;
    if right - left < MIN_SIDE {
        return None;
    }
    let mut rows = previous
        .rows()
        .zip(next.rows())
        .enumerate()
        .filter_map(|(y, (a, b))| {
            let pixels = a[left * 4..right * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(b[left * 4..right * 4].as_chunks::<4>().0);
            (pixels
                .filter(|(p, q)| changed(p, q, previous, next))
                .nth(3)
                .is_some())
            .then_some(y)
        });
    let top = rows.next()?;
    let bottom = rows.last().unwrap_or(top) + 1;
    (bottom - top >= MIN_SIDE).then(|| rect(left..right, top..bottom))
}

fn substantial_runs<T>(
    columns: &[T],
    active: impl Fn(&T) -> bool,
    frame_width: usize,
) -> impl Iterator<Item = Range<usize>> {
    let minimum = (frame_width / 30).clamp(4, 14);
    columns
        .split(move |column| !active(column))
        .scan(0, |x, run| {
            let start = *x;
            *x += run.len() + 1;
            Some(start..start + run.len())
        })
        .filter(move |run| run.len() >= minimum)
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
    rect(left..right, rows)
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
    let aligned_row = |a, b| {
        let bytes = left * 4..right * 4;
        previous.row(a)[bytes.clone()]
            .as_chunks::<4>()
            .0
            .iter()
            .zip(next.row(b)[bytes].as_chunks::<4>().0)
            .all(|(p, q)| !changed(p, q, previous, next))
    };
    while top > 0 && aligned_row(top - 1 + dy, top - 1) {
        top -= 1;
    }
    while bottom < previous.height as usize && aligned_row(bottom, bottom - dy) {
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
        for y in rows.clone() {
            let a = p(previous, y + dy, x);
            let b = p(next, y, x);
            if a.abs_diff(b) > CHANGE {
                return false;
            }
            adjacent += usize::from(
                a.abs_diff(p(previous, y + dy, neighbor)) <= 10
                    && b.abs_diff(p(next, y, neighbor)) <= 10,
            );
        }
        adjacent * 4 >= rows.len() * 3
    };
    while left > 0 && canvas(left - 1, left) {
        left -= 1;
    }
    while right < previous.width as usize && canvas(right, right - 1) {
        right += 1;
    }
    rect(left..right, top..bottom)
}
