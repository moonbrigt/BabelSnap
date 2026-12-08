use super::Result;
use bs_capture::{CaptureRenderer, TallPngEncoder};
use bs_core::{AnnotationDocument, IntRect};
use bs_platform::{CapturedFrame, DesktopSnapshot};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

pub enum Source {
    Desktop(DesktopSnapshot),
    Pinned(std::sync::Arc<CapturedFrame>),
    #[cfg(any(windows, test))]
    Scroll(bs_core::ScrollSession),
}
impl Source {
    pub fn bounds(&self) -> IntRect {
        let (w, h) = match self {
            Self::Desktop(s) => (s.width, s.height),
            Self::Pinned(s) => (s.width, s.height),
            #[cfg(any(windows, test))]
            Self::Scroll(s) => (s.width(), s.total_height()),
        };
        IntRect::new(0, 0, w as _, h as _)
    }
    /// A viewport through a mosaic must include every source pixel in its edge cells.
    pub fn preview(&self, r: IntRect, document: &AnnotationDocument) -> Result<Vec<u8>> {
        #[cfg(any(windows, test))]
        let bounds = self.bounds();
        #[cfg(any(windows, test))]
        let mut padded = r;
        #[cfg(not(any(windows, test)))]
        let padded = r;
        #[cfg(any(windows, test))]
        if matches!(self, Self::Scroll(_)) {
            let mut grid = None;
            for item in document.items() {
                if let bs_core::AnnotationKind::Mosaic { block_size, .. } = item.kind {
                    if grid.is_some_and(|prior| prior != block_size) {
                        padded = bounds;
                        break;
                    }
                    grid = Some(block_size);
                    let n = block_size.max(1) as i32;
                    let x = r.x / n * n;
                    let y = r.y / n * n;
                    let right = ((r.right() + n - 1) / n * n).min(bounds.right());
                    let bottom = ((r.bottom() + n - 1) / n * n).min(bounds.bottom());
                    padded = IntRect::new(x, y, right - x, bottom - y);
                }
            }
        }
        let mut pixels = self.pixels(padded);
        CaptureRenderer::render_rgba(
            padded.width as _,
            padded.height as _,
            &mut pixels,
            &document.offset_copy(-padded.x, -padded.y),
        )
        .map_err(|e| e.to_string())?;
        if padded == r {
            return Ok(pixels);
        }
        let skip = (r.x - padded.x) as usize * 4;
        Ok(pixels
            .chunks_exact(padded.width as usize * 4)
            .skip((r.y - padded.y) as usize)
            .take(r.height as usize)
            .flat_map(|row| row[skip..skip + r.width as usize * 4].iter().copied())
            .collect())
    }
    /// Read only requested rows, including across a scroll-strip seam.
    pub fn pixels(&self, r: IntRect) -> Vec<u8> {
        let mut out = Vec::with_capacity(r.width as usize * r.height as usize * 4);
        let stride = self.bounds().width as usize * 4;
        let mut visit = |top: i32, data: &[u8]| {
            let first = (r.y - top).max(0) as usize;
            let last = ((r.bottom() - top).max(0) as usize).min(data.len() / stride);
            for y in first..last {
                let x = y * stride + r.x as usize * 4;
                out.extend_from_slice(&data[x..x + r.width as usize * 4]);
            }
        };
        match self {
            Self::Desktop(s) => visit(0, &s.rgba),
            Self::Pinned(s) => visit(0, &s.rgba),
            #[cfg(any(windows, test))]
            Self::Scroll(s) => {
                let mut y = 0;
                for strip in s.strips() {
                    if y >= r.bottom() {
                        break;
                    }
                    visit(y, &strip.pixels_rgba);
                    y += strip.height as i32;
                }
            }
        }
        out
    }
}
pub struct SelectionImage {
    pub source: Source,
    #[cfg(windows)]
    pub translated: Option<CapturedFrame>,
    pub rect: IntRect,
    pub document: AnnotationDocument,
}
impl SelectionImage {
    pub fn materialize(&self) -> Result<CapturedFrame> {
        #[cfg(windows)]
        if let Some(frame) = &self.translated {
            return Ok(frame.clone());
        }
        let r = self.rect;
        #[cfg(any(windows, test))]
        if let Source::Scroll(s) = &self.source {
            let mut pixels = Vec::with_capacity(r.width as usize * r.height as usize * 4);
            CaptureRenderer::render_scroll_rows(
                s,
                &self.document,
                r.y as u32..r.bottom() as u32,
                |band| {
                    pixels.extend_from_slice(band);
                    Ok(())
                },
            )
            .map_err(|e| e.to_string())?;
            return Ok(CapturedFrame {
                width: r.width as _,
                height: r.height as _,
                rgba: pixels,
            });
        }
        let rgba = self.source.preview(r, &self.document)?;
        Ok(CapturedFrame {
            width: r.width as _,
            height: r.height as _,
            rgba,
        })
    }
    pub fn write(&mut self, out: impl Write) -> Result<()> {
        #[cfg(windows)]
        if let Some(frame) = &self.translated {
            return encode(out, frame);
        }
        #[cfg(any(windows, test))]
        if let Source::Scroll(s) = &mut self.source {
            s.crop_vertical(self.rect.y as _, self.rect.bottom() as _)
                .map_err(|e| e.to_string())?;
            return CaptureRenderer::render_scroll(out, s, &self.document)
                .map_err(|e| e.to_string());
        }
        encode(out, &self.materialize()?)
    }
}
pub fn encode(out: impl Write, frame: &CapturedFrame) -> Result<()> {
    TallPngEncoder::encode(out, frame.width, frame.height, |rows| {
        rows.write_band(&frame.rgba)
    })
    .map_err(|e| e.to_string())
}
pub fn save(directory: &Path, write: impl FnOnce(&mut dyn Write) -> Result<()>) -> Result<PathBuf> {
    bs_storage::ResultExportService::save_png(directory, "截图", |w| {
        write(w).map_err(std::io::Error::other)
    })
    .map_err(|e| e.to_string())
}
pub fn copy(frame: &CapturedFrame) -> Result<()> {
    let result = crate::ui_bridge::with_clipboard(|c| {
        c.set_image(arboard::ImageData {
            width: frame.width as _,
            height: frame.height as _,
            bytes: (&frame.rgba[..]).into(),
        })
    });
    #[cfg(target_os = "linux")]
    if result.is_err() && std::env::var_os("WAYLAND_DISPLAY").is_some() {
        let mut png = Vec::new();
        encode(&mut png, frame)?;
        return bs_platform::write_wayland_clipboard("image/png", &png).map_err(|e| e.to_string());
    }
    result.map_err(|_| "无法写入系统剪贴板".into())
}
pub fn display(frame: &CapturedFrame) -> slint::Image {
    slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(
        &frame.rgba,
        frame.width,
        frame.height,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_core::{AnnotationItem, AnnotationKind, IntPoint};
    #[test]
    fn scroll_preview_uses_same_mosaic_cells_as_export_after_crop() {
        let mut rgba = Vec::new();
        for y in 0..48u8 {
            for x in 0..64u8 {
                rgba.extend([x * 3, y * 5, 99, 255])
            }
        }
        let session =
            bs_core::ScrollSession::new(bs_core::FrameView::rgba(64, 48, &rgba), 200, false)
                .unwrap();
        let mut image = SelectionImage {
            #[cfg(windows)]
            translated: None,
            source: Source::Scroll(session),
            document: Default::default(),
            rect: IntRect::new(0, 3, 64, 30),
        };
        image.document.push_gesture(AnnotationItem {
            id: 1,
            kind: AnnotationKind::Mosaic {
                points: vec![IntPoint::new(12, 10)],
                stroke_width: 20.,
                block_size: 8,
            },
            style: Default::default(),
        });
        let displayed = image
            .source
            .preview(IntRect::new(3, 7, 20, 14), &image.document)
            .unwrap();
        let output = image.materialize().unwrap();
        for (y, row) in displayed.as_chunks::<80>().0.iter().enumerate() {
            let offset = ((y + 4) * 64 + 3) * 4;
            assert_eq!(row, &output.rgba[offset..offset + row.len()]);
        }
    }
    #[test]
    fn selection_crop_rebases_gestures_and_preserves_physical_pixels() {
        let mut pixels = vec![];
        for y in 0..24 {
            for x in 0..32 {
                pixels.extend([x, y, 99, 255]);
            }
        }
        let mut selected = SelectionImage {
            #[cfg(windows)]
            translated: None,
            source: Source::Desktop(DesktopSnapshot {
                bounds: IntRect::new(-32, -5, 32, 24),
                width: 32,
                height: 24,
                rgba: pixels,
            }),
            rect: IntRect::new(12, 8, 10, 12),
            document: Default::default(),
        };
        let base = selected.materialize().unwrap();
        assert_eq!(&base.rgba[..4], &[12, 8, 99, 255]);
        assert_eq!(base.rgba.len(), 10 * 12 * 4);
        selected.document.push_gesture(AnnotationItem {
            id: 1,
            kind: AnnotationKind::Brush {
                points: vec![IntPoint::new(16, 12)],
            },
            style: Default::default(),
        });
        let marked = selected.materialize().unwrap();
        let center = (4 * 10 + 4) * 4;
        assert_ne!(
            base.rgba[center..center + 4],
            marked.rgba[center..center + 4]
        );
        selected.document.undo();
        assert_eq!(selected.materialize().unwrap().rgba, base.rgba);
    }
}
