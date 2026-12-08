use super::{IntPoint, IntRect, Pixmap};
use crate::CaptureError;

/// Read-only viewport of an opaque desktop or pinned image, with a cached 50% mask.
pub struct Backdrop {
    original: Vec<u8>,
    dim: Pixmap,
    width: usize,
    height: usize,
}
impl Backdrop {
    pub fn new(
        screen: IntRect,
        width: usize,
        height: usize,
        original: Vec<u8>,
    ) -> Result<Self, CaptureError> {
        if screen.is_empty()
            || width == 0
            || height == 0
            || width > screen.width as usize
            || height > screen.height as usize
            || width.checked_mul(height).and_then(|n| n.checked_mul(4)) != Some(original.len())
        {
            return Err(CaptureError::InvalidInput);
        }
        let mut dim =
            Pixmap::new(screen.width as _, screen.height as _).ok_or(CaptureError::InvalidInput)?;
        dim.fill(tiny_skia::Color::from_rgba8(24, 24, 27, 255));
        let pitch = dim.width() as usize * 4;
        for (row, src) in dim
            .data_mut()
            .chunks_exact_mut(pitch)
            .zip(original.chunks_exact(width * 4))
        {
            for (dst, src) in row
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0)
            {
                *dst = [src[0] / 2, src[1] / 2, src[2] / 2, 255];
            }
        }
        Ok(Self {
            original,
            dim,
            width,
            height,
        })
    }
    pub fn sample(&self, p: IntPoint) -> Option<[u8; 3]> {
        if p.x < 0 || p.y < 0 || p.x as usize >= self.width || p.y as usize >= self.height {
            return None;
        }
        let i = (p.y as usize * self.width + p.x as usize) * 4;
        self.original[i..i + 3].try_into().ok()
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
        if frame.width() != self.dim.width() || frame.height() != self.dim.height() {
            return Err(CaptureError::InvalidInput);
        }
        frame.data_mut().copy_from_slice(self.dim.data());
        let Some(clip) = self.clip(region) else {
            return Ok(());
        };
        let width = clip.width as usize * 4;
        if marked.is_some_and(|data| data.len() != width * clip.height as usize) {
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
            let start = ((clip.y as usize + i) * self.width + clip.x as usize) * 4;
            let src = marked.map_or_else(
                || &self.original[start..start + width],
                |p| &p[i * width..(i + 1) * width],
            );
            row[clip.x as usize * 4..clip.right() as usize * 4].copy_from_slice(src);
        }
        Ok(())
    }

    /// Restore a rectangle of an unannotated frame before redrawing decorations.
    pub fn restore(&self, frame: &mut Pixmap, area: IntRect, region: IntRect) {
        let stride = self.dim.width() as usize * 4;
        for y in area.y as usize..area.bottom() as usize {
            let start = y * stride + area.x as usize * 4;
            let end = start + area.width as usize * 4;
            frame.data_mut()[start..end].copy_from_slice(&self.dim.data()[start..end]);
        }
        if let Some(clip) = area.intersect(region).and_then(|r| self.clip(r)) {
            let len = clip.width as usize * 4;
            for y in clip.y as usize..clip.bottom() as usize {
                let src = (y * self.width + clip.x as usize) * 4;
                let dst = y * stride + clip.x as usize * 4;
                frame.data_mut()[dst..dst + len].copy_from_slice(&self.original[src..src + len]);
            }
        }
    }
}
