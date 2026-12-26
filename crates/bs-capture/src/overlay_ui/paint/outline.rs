//! A straight selection outline repeats the same coverage along each edge.
//! Rasterize the two strokes on a small square, preserving all four corners.
use super::{ACCENT, PAPER, Pixmap, PixmapMut, border};
use bs_core::IntRect;

fn strokes(pm: &mut PixmapMut<'_>, r: IntRect, scale: f32) {
    border(pm, r, 0., PAPER, 3.6 * scale, false);
    border(pm, r, 0., ACCENT, 1.8 * scale, false);
}

pub(super) fn draw(pm: &mut PixmapMut<'_>, r: IntRect, scale: f32) {
    let pad = (1.8 * scale).ceil() as i32;
    // Leave clipping, overlapping corners and extreme scales to the rasterizer.
    if !(1.0..=4.0).contains(&scale)
        || r.width <= 2 * pad
        || r.height <= 2 * pad
        || r.x < pad
        || r.y < pad
        || r.right() > pm.width() as i32 - pad
        || r.bottom() > pm.height() as i32 - pad
    {
        return strokes(pm, r, scale);
    }
    let band = 2 * pad;
    let side = (2 * band + 1) as u32;
    let Some(mut tile) = Pixmap::new(side, side) else {
        return strokes(pm, r, scale);
    };
    strokes(
        &mut tile.as_mut(),
        IntRect::new(pad, pad, band + 1, band + 1),
        scale,
    );
    let pattern = tile.data().as_chunks::<4>().0;
    let stride = pm.width() as usize;
    let target = pm.data_mut().as_chunks_mut::<4>().0;
    let left = (r.x - pad) as usize;
    let top = (r.y - pad) as usize;
    let edge = band as usize;
    let height = r.height as usize + edge;
    for y in 0..height {
        // Only the center row and column are stretched. The transparent
        // interior is skipped, so work is proportional to the perimeter.
        let row = y.min(edge) + (y + edge).saturating_sub(height - 1);
        let colors = &pattern[row * side as usize..][..side as usize];
        let offset = (top + y) * stride + left;
        let line = &mut target[offset..][..r.width as usize + edge];
        let (start, right) = line.split_at_mut(r.width as usize);
        let (left, middle) = start.split_at_mut(edge);
        for (pixel, color) in left.iter_mut().zip(colors) {
            blend(pixel, color);
        }
        for (pixel, color) in right.iter_mut().zip(&colors[edge + 1..]) {
            blend(pixel, color);
        }
        if colors[edge][3] != 0 {
            for pixel in middle {
                blend(pixel, &colors[edge]);
            }
        }
    }
}

fn blend(pixel: &mut [u8; 4], color: &[u8; 4]) {
    match color[3] {
        0 => {}
        255 => *pixel = *color,
        alpha => {
            // Match tiny-skia's low precision coverage rounding. The tile
            // is premultiplied so each sum is at most 255² + 255.
            let rest = 255 - u16::from(alpha);
            for (dest, src) in pixel.iter_mut().zip(color) {
                *dest = ((u16::from(*src) * 255 + u16::from(*dest) * rest + 255) >> 8) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stretched_edges_match_the_full_strokes_including_corners_and_clipping() {
        let mut background = Pixmap::new(253, 139).unwrap();
        for (index, pixel) in background
            .data_mut()
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .enumerate()
        {
            pixel.copy_from_slice(&[index as u8, (index >> 1) as u8, (index * 73) as u8, 255]);
        }
        for scale in [1., 1.25, 1.5, 1.75, 2., 2.25, 2.5, 3., 4.] {
            for r in [
                IntRect::new(12, 14, 217, 103),
                IntRect::new(9, 9, 235, 121),
                IntRect::new(2, 2, 249, 135),
                IntRect::new(32, 32, 5, 90),
                IntRect::new(42, 16, 100, 2),
                IntRect::new(-8, 1, 58, 170),
            ] {
                let mut expected = background.clone();
                let mut actual = background.clone();
                strokes(&mut expected.as_mut(), r, scale);
                draw(&mut actual.as_mut(), r, scale);
                assert!(
                    expected.data() == actual.data(),
                    "selection {r:?}, scale {scale}"
                );
            }
        }
    }
}
