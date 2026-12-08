use crate::{
    CaptureError, TallPngEncoder,
    error::stride,
    fonts::{Fonts, Glyph},
};
use bs_core::{
    AnnotationDocument, AnnotationItem, AnnotationKind, IntPoint, RgbaColor, ScrollSession,
    arrow_head,
};
use std::io::Write;
use tiny_skia::{
    FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform,
};

pub struct CaptureRenderer;
impl CaptureRenderer {
    pub fn render_rgba(
        width: u32,
        height: u32,
        rgba: &mut [u8],
        document: &AnnotationDocument,
    ) -> Result<(), CaptureError> {
        if height == 0 || stride(width)?.checked_mul(height as usize) != Some(rgba.len()) {
            return Err(CaptureError::InvalidInput);
        }
        validate(document)?;
        let mut fonts = Fonts::default();
        for stage in stages(document) {
            let band = stride(width)?
                .checked_mul(stage.rows.min(height) as usize)
                .ok_or(CaptureError::InvalidInput)?;
            for (i, data) in rgba.chunks_mut(band).enumerate() {
                draw_band(width, i as u32 * stage.rows, data, stage.items, &mut fonts)?;
            }
        }
        Ok(())
    }
    pub fn render_scroll<W: Write>(
        out: W,
        session: &ScrollSession,
        document: &AnnotationDocument,
    ) -> Result<(), CaptureError> {
        let range = session.output_rows();
        TallPngEncoder::encode(out, session.width(), range.end - range.start, |writer| {
            Self::render_scroll_rows(session, document, range, |data| writer.write_band(data))
        })
    }

    /// Keep coordinates and mosaic cell boundaries identical for PNG, clipboard and OCR crops.
    pub fn render_scroll_rows(
        session: &ScrollSession,
        document: &AnnotationDocument,
        range: std::ops::Range<u32>,
        mut emit: impl FnMut(&[u8]) -> Result<(), CaptureError>,
    ) -> Result<(), CaptureError> {
        if range.start >= range.end || range.end > session.total_height() {
            return Err(CaptureError::InvalidInput);
        }
        validate(document)?;
        let width = session.width();
        let row = stride(width)?;
        let mut stages = stages(document);
        let mut fonts = Fonts::default();
        let mut top = 0;
        for strip in session.strips() {
            process(
                &mut stages,
                width,
                session.total_height(),
                top,
                &strip.pixels_rgba,
                &mut fonts,
                &mut |y, data| {
                    let start = range.start.saturating_sub(y) as usize;
                    let end = (range.end.saturating_sub(y) as usize).min(data.len() / row);
                    if start < end {
                        emit(&data[start * row..end * row])?;
                    }
                    Ok(())
                },
            )?;
            top += strip.height;
        }
        Ok(())
    }
}
// Use identical raster clips for in-place and streamed drawing. Each mosaic reads
// complete cells of its own grid from the already composited preceding stage.
fn stages(document: &AnnotationDocument) -> Vec<Stage<'_>> {
    let mut stages = Vec::new();
    let mut begin = 0;
    for (i, item) in document.items().iter().enumerate() {
        if let AnnotationKind::Mosaic { block_size, .. } = item.kind {
            stages.push(Stage::new(
                &document.items()[begin..=i],
                block_size * 64u32.div_ceil(block_size),
            ));
            begin = i + 1;
        }
    }
    if begin < document.items().len() {
        stages.push(Stage::new(&document.items()[begin..], 64));
    }
    stages
}
struct Stage<'a> {
    items: &'a [AnnotationItem],
    rows: u32,
    buffer: Vec<u8>,
}
impl<'a> Stage<'a> {
    fn new(items: &'a [AnnotationItem], rows: u32) -> Self {
        Self {
            items,
            rows,
            buffer: Vec::new(),
        }
    }
}
fn process(
    stages: &mut [Stage<'_>],
    width: u32,
    height: u32,
    mut top: u32,
    mut input: &[u8],
    fonts: &mut Fonts,
    emit: &mut impl FnMut(u32, &[u8]) -> Result<(), CaptureError>,
) -> Result<(), CaptureError> {
    let Some((stage, rest)) = stages.split_first_mut() else {
        return emit(top, input);
    };
    let row = stride(width)?;
    while !input.is_empty() {
        let start = top - (stage.buffer.len() / row) as u32;
        let size = stage.rows.min(height - start) as usize * row;
        let take = (size - stage.buffer.len()).min(input.len());
        stage.buffer.extend_from_slice(&input[..take]);
        input = &input[take..];
        top += (take / row) as u32;
        if stage.buffer.len() == size {
            draw_band(width, start, &mut stage.buffer, stage.items, fonts)?;
            process(rest, width, height, start, &stage.buffer, fonts, emit)?;
            stage.buffer.clear();
        }
    }
    Ok(())
}
fn validate(doc: &AnnotationDocument) -> Result<(), CaptureError> {
    let valid = |size: f32| size > 0. && size <= 2048.;
    for item in doc.items() {
        let ok = match &item.kind {
            AnnotationKind::Mosaic {
                stroke_width,
                block_size,
                ..
            } => valid(*stroke_width) && (1..=1024).contains(block_size),
            AnnotationKind::LaidOutText {
                rect,
                mask_size: (w, h),
                coverage,
                ..
            } => {
                !rect.is_empty()
                    && *w > 0
                    && *h > 0
                    && (*w as usize).checked_mul(*h as usize) == Some(coverage.len())
            }
            AnnotationKind::Text { font_size, .. } => valid(*font_size),
            AnnotationKind::Emoji { size, .. } => valid(*size),
            _ => valid(item.style.stroke_width),
        };
        if !ok {
            return Err(CaptureError::InvalidInput);
        }
    }
    Ok(())
}
fn blend(pixel: &mut [u8], color: RgbaColor, coverage: u8) {
    if coverage == 0 || color.a == 0 {
        return;
    }
    let alpha = u32::from(color.a) * u32::from(coverage) / 255;
    let src = alpha * 255;
    let dst = u32::from(pixel[3]) * (255 - alpha);
    let sum = src + dst;
    if sum == 0 {
        return;
    }
    for (p, v) in pixel[..3].iter_mut().zip([color.r, color.g, color.b]) {
        *p = ((u32::from(v) * src + u32::from(*p) * dst + sum / 2) / sum) as u8
    }
    pixel[3] = ((sum + 127) / 255) as u8;
}
fn draw_band(
    width: u32,
    top: u32,
    rgba: &mut [u8],
    items: &[AnnotationItem],
    fonts: &mut Fonts,
) -> Result<(), CaptureError> {
    use AnnotationKind::*;
    let height = (rgba.len() / stride(width)?) as u32;
    for item in items {
        let color = item.style.color;
        match &item.kind {
            LaidOutText {
                rect,
                mask_size: (w, h),
                coverage,
                ..
            } => {
                if let Some(clip) =
                    rect.intersect(bs_core::IntRect::new(0, top as _, width as _, height as _))
                {
                    for y in clip.y..clip.bottom() {
                        let row = ((y - rect.y) as u64 * u64::from(*h) / rect.height as u64)
                            * u64::from(*w);
                        for x in clip.x..clip.right() {
                            let column = (x - rect.x) as u64 * u64::from(*w) / rect.width as u64;
                            let index =
                                ((y as usize - top as usize) * width as usize + x as usize) * 4;
                            blend(
                                &mut rgba[index..index + 4],
                                color,
                                coverage[(row + column) as usize],
                            );
                        }
                    }
                }
            }
            Text {
                origin,
                text,
                font_size,
            } => {
                let (mut x, mut y) = (origin.x as f32, origin.y as f32 - top as f32);
                for ch in text.chars() {
                    if ch == '\n' {
                        x = origin.x as f32;
                        y += font_size;
                        continue;
                    }
                    let glyph = fonts.text(ch, *font_size);
                    paint_glyph(
                        rgba,
                        width,
                        glyph,
                        x as i64 + i64::from(glyph.left),
                        y as i64 + i64::from(glyph.top),
                        color,
                    );
                    x += glyph.advance;
                }
            }
            Emoji {
                center,
                glyph,
                size,
            } => {
                if glyph.is_empty() {
                    continue;
                }
                let image = fonts.emoji(glyph, *size);
                paint_glyph(
                    rgba,
                    width,
                    image,
                    i64::from(center.x) - i64::from(image.width) / 2,
                    i64::from(center.y) - i64::from(top) - i64::from(image.height) / 2,
                    color,
                );
            }
            _ => {
                let mut mask = Pixmap::new(width, height).ok_or(CaptureError::InvalidInput)?;
                let trans = Transform::from_translate(0., -(top as f32));
                draw_mask(item, &mut mask, trans);
                if let Mosaic { block_size, .. } = item.kind {
                    pixelate(width, height, rgba, mask.data(), block_size);
                } else {
                    for (dst, src) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(mask.pixels()) {
                        blend(dst, color, src.alpha())
                    }
                }
            }
        }
    }
    Ok(())
}
fn paint_glyph(rgba: &mut [u8], width: u32, glyph: &Glyph, left: i64, top: i64, ink: RgbaColor) {
    let height = (rgba.len() / 4 / width as usize) as i64;
    for y in (-top).max(0)..i64::from(glyph.height).min(height - top) {
        for x in (-left).max(0)..i64::from(glyph.width).min(i64::from(width) - left) {
            let dst = ((top + y) * i64::from(width) + left + x) as usize * 4;
            let i = (y * i64::from(glyph.width) + x) as usize;
            if glyph.color {
                let c = &glyph.pixels[i * 4..i * 4 + 4];
                blend(
                    &mut rgba[dst..dst + 4],
                    RgbaColor {
                        r: c[0],
                        g: c[1],
                        b: c[2],
                        a: c[3],
                    },
                    ink.a,
                )
            } else {
                blend(&mut rgba[dst..dst + 4], ink, glyph.pixels[i]);
            }
        }
    }
}
fn draw_mask(item: &AnnotationItem, mask: &mut Pixmap, transform: Transform) {
    use AnnotationKind::*;
    let mut paint = Paint::default();
    paint.set_color_rgba8(255, 255, 255, 255);
    let mut stroke = Stroke {
        width: item.style.stroke_width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    let path = match &item.kind {
        Rectangle { rect } | Ellipse { rect } => {
            let Some(r) = Rect::from_xywh(
                rect.x as f32,
                rect.y as f32,
                rect.width as f32,
                rect.height as f32,
            ) else {
                return;
            };
            if matches!(item.kind, Rectangle { .. }) {
                Some(PathBuilder::from_rect(r))
            } else {
                PathBuilder::from_oval(r)
            }
        }
        Arrow { start, end } => {
            let [a, b, c] = arrow_head(*start, *end, stroke.width);
            let mut head = PathBuilder::new();
            head.move_to(a.0, a.1);
            head.line_to(b.0, b.1);
            head.line_to(c.0, c.1);
            head.close();
            if let Some(p) = head.finish() {
                mask.fill_path(&p, &paint, FillRule::Winding, transform, None)
            }
            polyline(&[*start, *end])
        }
        Brush { points } | Mosaic { points, .. } => {
            if let Mosaic { stroke_width, .. } = item.kind {
                stroke.width = stroke_width;
            }
            if let Some(p) = points.first()
                && points.iter().all(|v| v == p)
            {
                if let Some(dot) =
                    PathBuilder::from_circle(p.x as f32, p.y as f32, stroke.width / 2.)
                {
                    mask.fill_path(&dot, &paint, FillRule::Winding, transform, None)
                }
                return;
            }
            polyline(points)
        }
        _ => None,
    };
    if let Some(path) = path {
        if item.style.filled && matches!(item.kind, Rectangle { .. } | Ellipse { .. }) {
            mask.fill_path(&path, &paint, FillRule::Winding, transform, None);
        }
        mask.stroke_path(&path, &paint, &stroke, transform, None)
    }
}
fn polyline(points: &[IntPoint]) -> Option<Path> {
    let (first, rest) = points.split_first()?;
    let mut p = PathBuilder::new();
    p.move_to(first.x as f32, first.y as f32);
    for pt in rest {
        p.line_to(pt.x as f32, pt.y as f32)
    }
    p.finish()
}
fn pixelate(width: u32, height: u32, rgba: &mut [u8], mask: &[u8], block: u32) {
    let (width, height, block) = (width as usize, height as usize, block as usize);
    for y in (0..height).step_by(block) {
        for x in (0..width).step_by(block) {
            let (right, bottom) = ((x + block).min(width), (y + block).min(height));
            let indices = || (y..bottom).flat_map(|j| (x..right).map(move |i| (j * width + i) * 4));
            if !indices().any(|i| mask[i + 3] != 0) {
                continue;
            }
            let mut sums = [0u64; 4];
            for i in indices() {
                let a = u64::from(rgba[i + 3]);
                for c in 0..3 {
                    sums[c] += u64::from(rgba[i + c]) * a
                }
                sums[3] += a;
            }
            let count = ((bottom - y) * (right - x)) as u64;
            let alpha = sums[3];
            let mut avg = [0; 4];
            for c in 0..3 {
                avg[c] = ((sums[c] + alpha / 2) / alpha.max(1)) as u8
            }
            avg[3] = ((alpha + count / 2) / count) as u8;
            for i in indices() {
                if mask[i + 3] != 0 {
                    rgba[i..i + 4].copy_from_slice(&avg)
                }
            }
        }
    }
}
