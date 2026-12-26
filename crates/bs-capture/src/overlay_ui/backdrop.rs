use super::{IntPoint, IntRect, Pixmap, PixmapMut};
use crate::CaptureError;

/// Read-only viewport. Borrow the desktop and dim only exposed pixels, avoiding
/// two full-size copies before the user can see the first frame.
pub struct Backdrop<P = Vec<u8>> {
    original: P,
    screen: IntRect,
    width: usize,
    height: usize,
}
impl<P: AsRef<[u8]>> Backdrop<P> {
    pub fn new(
        screen: IntRect,
        width: usize,
        height: usize,
        original: P,
    ) -> Result<Self, CaptureError> {
        if screen.is_empty()
            || width == 0
            || height == 0
            || width > screen.width as usize
            || height > screen.height as usize
            || width.checked_mul(height).and_then(|n| n.checked_mul(4))
                != Some(original.as_ref().len())
        {
            return Err(CaptureError::InvalidInput);
        }
        Ok(Self {
            original,
            screen,
            width,
            height,
        })
    }
    pub fn sample(&self, p: IntPoint) -> Option<[u8; 3]> {
        if p.x < 0 || p.y < 0 || p.x as usize >= self.width || p.y as usize >= self.height {
            return None;
        }
        let i = (p.y as usize * self.width + p.x as usize) * 4;
        self.original.as_ref()[i..i + 3].try_into().ok()
    }
    pub fn clip(&self, region: IntRect) -> Option<IntRect> {
        region.intersect(IntRect::new(0, 0, self.width as _, self.height as _))
    }
    /// `marked` covers only the visible selection. UI decorations never enter it.
    pub fn compose(
        &self,
        frame: &mut Pixmap,
        region: IntRect,
        marked: Option<&[u8]>,
    ) -> Result<(), CaptureError> {
        if frame.width() != self.screen.width as u32 || frame.height() != self.screen.height as u32
        {
            return Err(CaptureError::InvalidInput);
        }
        self.restore(
            frame,
            IntRect::new(0, 0, self.screen.width, self.screen.height),
            region,
        );
        let Some(marked) = marked else { return Ok(()) };
        let Some(clip) = self.clip(region) else {
            return Ok(());
        };
        let width = clip.width as usize * 4;
        if marked.len() != width * clip.height as usize {
            return Err(CaptureError::InvalidInput);
        }
        let stride = frame.width() as usize * 4;
        for (i, row) in frame
            .data_mut()
            .chunks_exact_mut(stride)
            .skip(clip.y as usize)
            .take(clip.height as usize)
            .enumerate()
        {
            let src = &marked[i * width..(i + 1) * width];
            row[clip.x as usize * 4..clip.right() as usize * 4].copy_from_slice(src);
        }
        Ok(())
    }

    /// Restore a rectangle of an unannotated frame before redrawing decorations.
    pub fn restore(&self, frame: &mut Pixmap, area: IntRect, region: IntRect) {
        self.restore_into(&mut frame.as_mut(), area, region);
    }

    /// Restore the covered pixels in a borrowed native surface.
    pub fn restore_into(&self, frame: &mut PixmapMut<'_>, area: IntRect, region: IntRect) {
        let stride = frame.width() as usize;
        let visible = area.intersect(region).and_then(|r| self.clip(r));
        let original = self.original.as_ref().as_chunks::<4>().0;
        let pixels = frame.data_mut().as_chunks_mut::<4>().0;
        let x = area.x as usize;
        let len = (area.right() as usize).min(self.width).saturating_sub(x);
        for y in area.y as usize..area.bottom() as usize {
            let start = y * stride + x;
            let dst = &mut pixels[start..start + area.width as usize];
            if y >= self.height || len == 0 {
                dst.fill([24, 24, 27, 255]);
                continue;
            }
            dst[len..].fill([24, 24, 27, 255]);
            let dst = &mut dst[..len];
            let start = y * self.width + x;
            let src = &original[start..start + len];
            if let Some(clip) = visible.filter(|r| (r.y..r.bottom()).contains(&(y as i32))) {
                let a = clip.x as usize - x;
                let b = clip.right() as usize - x;
                dim(&mut dst[..a], &src[..a]);
                dst[a..b].copy_from_slice(&src[a..b]);
                dim(&mut dst[b..], &src[b..]);
            } else {
                dim(dst, src);
            }
        }
    }
}

/// Dim an untouched, top-down desktop DIB in place. The mask is symmetric
/// in R and B, so the same arithmetic applies to both pixel orders.
pub fn mask_desktop_bgra(pixels: &mut [u8], width: usize, region: IntRect) {
    let pixels = pixels.as_chunks_mut::<4>().0;
    for (y, row) in pixels.chunks_exact_mut(width).enumerate() {
        let y = y as i32;
        let (left, right) = if (region.y..region.bottom()).contains(&y) {
            (
                region.x.clamp(0, width as i32) as usize,
                region.right().clamp(0, width as i32) as usize,
            )
        } else {
            (0, 0)
        };
        let (before, tail) = row.split_at_mut(left);
        let (inside, after) = tail.split_at_mut(right.saturating_sub(left));
        for span in [before, after] {
            for p in span {
                *p = masked(*p);
            }
        }
        for p in inside {
            p[3] = 255;
        }
    }
}

fn masked(p: [u8; 4]) -> [u8; 4] {
    let rgb = (u32::from_le_bytes(p) >> 1) & 0x007f_7f7f;
    (rgb | 0xff00_0000).to_le_bytes()
}

fn dim(dst: &mut [[u8; 4]], src: &[[u8; 4]]) {
    for (out, p) in dst.iter_mut().zip(src) {
        // Divide each channel by two. Mask off the bit carried from the
        // next byte and always make the desktop mask opaque.
        *out = masked(*p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dim_channels_do_not_borrow_bits_from_neighbors_or_alpha() {
        let pixels: Vec<_> = (0..=255u8)
            .flat_map(|n| [0, 1, 254, 255].map(|a| [n, !n, n.reverse_bits(), a]))
            .collect();
        let mut masked = vec![[0; 4]; pixels.len()];
        dim(&mut masked, &pixels);
        for ([r, g, b, _], actual) in pixels.into_iter().zip(masked) {
            assert_eq!(actual, [r / 2, g / 2, b / 2, 255]);
        }
    }

    #[test]
    fn borrowed_rgba_mask_matches_per_pixel_oracle_with_padding_and_negative_origin() {
        let src = (0..37 * 23)
            .flat_map(|n| [(n * 7) as u8, (n * 29) as u8, (n * 31) as u8, 255])
            .collect::<Vec<_>>();
        let bounds = IntRect::new(-2048, -720, 47, 29);
        let layer = Backdrop::new(bounds, 37, 23, &src).unwrap();
        let mut frame = Pixmap::new(47, 29).unwrap();
        let selected = IntRect::new(13, 5, 28, 11);
        layer.compose(&mut frame, selected, None).unwrap();
        for (i, px) in frame.data().as_chunks::<4>().0.iter().enumerate() {
            let p = IntPoint::new((i % 47) as i32, (i / 47) as i32);
            let expected = if let Some(rgb) = layer.sample(p) {
                let [r, g, b] = if selected.contains(p) {
                    rgb
                } else {
                    rgb.map(|v| v / 2)
                };
                [r, g, b, 255]
            } else {
                [24, 24, 27, 255]
            };
            assert_eq!(*px, expected, "pixel {p:?}");
        }
        let protected = frame.clone();
        let patch = IntRect::new(7, 9, 37, 19);
        layer.restore(&mut frame, patch, IntRect::default());
        for (i, px) in frame.data().as_chunks::<4>().0.iter().enumerate() {
            let p = IntPoint::new((i % 47) as i32, (i / 47) as i32);
            if !patch.contains(p) {
                assert_eq!(px, &protected.data().as_chunks::<4>().0[i]);
            } else if let Some(rgb) = layer.sample(p) {
                assert_eq!(px[..3], rgb.map(|v| v / 2));
            }
        }
    }
}
