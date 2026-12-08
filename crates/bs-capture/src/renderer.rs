use crate::{
    CaptureError, TallPngEncoder,
    error::stride,
    fonts::{Fonts, Glyph},
};
use bs_core::{
    AnnotationDocument, AnnotationItem, AnnotationKind, IntPoint, IntRect, MAX_ANNOTATION_SIZE,
    RgbaColor, ScrollSession, arrow_head,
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
        Self::render_rgba_region(
            IntRect::new(0, 0, width as _, height as _),
            rgba,
            document,
            &mut Fonts::default(),
        )
    }

    /// Rasterize a subregion in the same coordinates as the full annotation document.
    /// The caller includes the mosaic sampling cells returned by `sample_bounds`.
    /// Keep the same font cache when compositing multiple regions of an editor.
    pub fn render_rgba_region(
        region: IntRect,
        rgba: &mut [u8],
        document: &AnnotationDocument,
        fonts: &mut Fonts,
    ) -> Result<(), CaptureError> {
        if region.is_empty() || region.x < 0 || region.y < 0 {
            return Err(CaptureError::InvalidInput);
        }
        let width = region.width as u32;
        let row = stride(width)?;
        if row.checked_mul(region.height as usize) != Some(rgba.len()) {
            return Err(CaptureError::InvalidInput);
        }
        Self::validate_annotations(document)?;
        for stage in stages(document) {
            let mut top = region.y as u32;
            let mut rest = &mut *rgba;
            while !rest.is_empty() {
                let rows = (stage.rows - top % stage.rows).min((rest.len() / row) as u32);
                let (band, tail) = rest.split_at_mut(rows as usize * row);
                draw_band(
                    width,
                    IntPoint::new(region.x, top as _),
                    band,
                    stage.items,
                    fonts,
                )?;
                top += rows;
                rest = tail;
            }
        }
        Ok(())
    }

    /// Walk mosaic stages backwards so each requested pixel has its complete input cells.
    pub fn sample_bounds(
        mut region: IntRect,
        bounds: IntRect,
        document: &AnnotationDocument,
    ) -> IntRect {
        for item in document.items().iter().rev() {
            region = Self::mosaic_damage(region, bounds, item);
        }
        region
    }

    /// A changed pixel can affect its whole cell when a later mosaic samples it.
    pub fn mosaic_damage(region: IntRect, bounds: IntRect, item: &AnnotationItem) -> IntRect {
        let AnnotationKind::Mosaic {
            ref points,
            block_size,
            stroke_width,
        } = item.kind
        else {
            return region;
        };
        let Some(&first) = points.first() else {
            return region;
        };
        let (min, max) = points.iter().fold((first, first), |(min, max), point| {
            (
                IntPoint::new(min.x.min(point.x), min.y.min(point.y)),
                IntPoint::new(max.x.max(point.x), max.y.max(point.y)),
            )
        });
        let block = i64::from(block_size.clamp(1, 1024));
        let pad = i64::from((stroke_width / 2.).ceil() as i32) + 2;
        let align_down = |edge: i64| edge.div_euclid(block) * block;
        let align_up = |edge: i64| align_down(edge + block - 1);
        let end = |start, size| (i64::from(start) + i64::from(size)).min(i64::from(i32::MAX));
        let axis = |start: i32, size, base: i32, limit, min: i32, max: i32| {
            let (right, hi) = (end(start, size), end(base, limit));
            let (start, lo, min, max) = (
                i64::from(start),
                i64::from(base),
                i64::from(min),
                i64::from(max),
            );
            let left = align_down(start).max(align_down(min - pad)).max(lo);
            let last = align_up(right)
                .min(align_up(max.max(min + 1) + pad))
                .min(hi);
            (left < last).then(|| (start.min(left).max(lo), right.max(last).min(hi)))
        };
        if region.is_empty() || bounds.is_empty() {
            return region;
        }
        let Some((x, right)) = axis(region.x, region.width, bounds.x, bounds.width, min.x, max.x)
        else {
            return region;
        };
        let Some((y, bottom)) = axis(
            region.y,
            region.height,
            bounds.y,
            bounds.height,
            min.y,
            max.y,
        ) else {
            return region;
        };
        IntRect::new(x as i32, y as i32, (right - x) as i32, (bottom - y) as i32)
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
        Self::validate_annotations(document)?;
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
    pub fn validate_annotations(doc: &AnnotationDocument) -> Result<(), CaptureError> {
        let valid = |size: f32| size > 0. && size <= MAX_ANNOTATION_SIZE;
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
            draw_band(
                width,
                IntPoint::new(0, start as _),
                &mut stage.buffer,
                stage.items,
                fonts,
            )?;
            process(rest, width, height, start, &stage.buffer, fonts, emit)?;
            stage.buffer.clear();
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
    origin: IntPoint,
    rgba: &mut [u8],
    items: &[AnnotationItem],
    fonts: &mut Fonts,
) -> Result<(), CaptureError> {
    use AnnotationKind::*;
    let height = (rgba.len() / stride(width)?) as u32;
    let clip = IntRect::new(origin.x, origin.y, width as _, height as _);
    for item in items {
        if !item.kind.has_drawable_geometry() {
            continue;
        }
        let color = item.style.color;
        match &item.kind {
            LaidOutText {
                rect,
                mask_size: (w, h),
                coverage,
                ..
            } => {
                if let Some(clip) = rect.intersect(clip) {
                    for y in clip.y..clip.bottom() {
                        let row = ((y - rect.y) as u64 * u64::from(*h) / rect.height as u64)
                            * u64::from(*w);
                        for x in clip.x..clip.right() {
                            let column = (x - rect.x) as u64 * u64::from(*w) / rect.width as u64;
                            let index = ((y - origin.y) as usize * width as usize
                                + (x - origin.x) as usize)
                                * 4;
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
                origin: anchor,
                text,
                font_size,
            } => {
                let (mut x, mut y) = (anchor.x as f32, anchor.y as f32);
                for ch in text.chars() {
                    if ch == '\n' {
                        x = anchor.x as f32;
                        y += font_size;
                        continue;
                    }
                    let glyph = fonts.text(ch, *font_size);
                    paint_glyph(
                        rgba,
                        width,
                        glyph,
                        x as i64 - i64::from(origin.x) + i64::from(glyph.left),
                        y as i64 - i64::from(origin.y) + i64::from(glyph.top),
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
                let bounds = item.bounds();
                // Allow twice the nominal sticker size plus rounding room for glyph overhang.
                let pad = bounds.width / 2 + 2;
                let paint_bounds = IntRect::new(
                    bounds.x.saturating_sub(pad),
                    bounds.y.saturating_sub(pad),
                    bounds.width + 2 * pad,
                    bounds.height + 2 * pad,
                );
                if paint_bounds.intersect(clip).is_none() {
                    continue;
                }
                let image = fonts.emoji(glyph, *size);
                paint_glyph(
                    rgba,
                    width,
                    &image,
                    i64::from(center.x) - i64::from(origin.x) - i64::from(image.width) / 2,
                    i64::from(center.y) - i64::from(origin.y) - i64::from(image.height) / 2,
                    color,
                );
            }
            _ => {
                let mut mask = Pixmap::new(width, height).ok_or(CaptureError::InvalidInput)?;
                let trans = Transform::from_translate(-(origin.x as f32), -(origin.y as f32));
                draw_mask(item, &mut mask, trans);
                if let Mosaic { block_size, .. } = item.kind {
                    pixelate(width, height, rgba, mask.data(), block_size, origin);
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
fn pixelate(width: u32, height: u32, rgba: &mut [u8], mask: &[u8], block: u32, origin: IntPoint) {
    let (width, height, block) = (width as usize, height as usize, block as usize);
    let cells = |start: i32, len: usize| {
        let phase = start as usize % block;
        (0..len + phase)
            .step_by(block)
            .map(move |i| i.saturating_sub(phase)..(i + block - phase).min(len))
    };
    for rows in cells(origin.y, height) {
        for columns in cells(origin.x, width) {
            let (x, right, y, bottom) = (columns.start, columns.end, rows.start, rows.end);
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
#[cfg(test)]
mod tests {
    use super::*;
    use bs_core::AnnotationStyle;

    #[test]
    fn dirty_4k_annotation_drag_skips_offscreen_sticker_rasterization_and_reuses_cache() {
        let selection = IntRect::new(0, 0, 3840, 2160);
        let sticker = AnnotationItem {
            id: 1,
            style: AnnotationStyle::default(),
            kind: AnnotationKind::Emoji {
                center: IntPoint::new(1100, 1090),
                glyph: "\u{10ffff}\u{10ffff}".into(),
                size: 2048.,
            },
        };
        let mut small = AnnotationItem {
            id: 2,
            style: AnnotationStyle {
                filled: true,
                ..Default::default()
            },
            kind: AnnotationKind::Rectangle {
                rect: IntRect::new(3270, 800, 28, 24),
            },
        };
        let visible = IntRect::new(1090, 1080, 24, 24);
        let mut doc = AnnotationDocument::default();
        assert!(doc.push_gesture(sticker));
        assert!(doc.push_gesture(small.clone()));
        let mut fonts = Fonts::default();
        let sample_frame = |region: IntRect, doc: &AnnotationDocument, fonts: &mut Fonts| {
            assert_eq!(region.intersect(selection), Some(region));
            let mut pixels = vec![0; (region.width * region.height * 4) as usize];
            CaptureRenderer::render_rgba_region(region, &mut pixels, doc, fonts).unwrap();
            assert!(pixels.iter().any(|&byte| byte != 0));
        };

        for expected in [0, 1] {
            for _ in 0..3 {
                small.translate(12, 4);
                assert!(doc.update_item(small.clone()));
                sample_frame(small.bounds(), &doc, &mut fonts);
                assert_eq!(fonts.emoji_rasterizations, expected);
            }
            // The first visit paints the fallback; subsequent regions reuse it.
            sample_frame(visible, &doc, &mut fonts);
            assert_eq!(fonts.emoji_rasterizations, 1);
        }
    }

    #[test]
    fn emoji_sticker_overhang_is_identical_in_full_and_dirty_regions() {
        let size = 128.;
        let center = IntPoint::new(128, 128);
        let name = "\u{1f600}";
        let color = AnnotationStyle::default().color;
        let mut fonts = Fonts::default();
        let glyph = fonts.emoji(name, size);
        let mut full = vec![0; 256 * 256 * 4];
        paint_glyph(
            &mut full,
            256,
            &glyph,
            i64::from(center.x) - i64::from(glyph.width) / 2,
            i64::from(center.y) - i64::from(glyph.height) / 2,
            color,
        );
        assert!(full.iter().any(|&byte| byte != 0));
        let mut doc = AnnotationDocument::default();
        assert!(doc.push_gesture(AnnotationItem {
            id: 1,
            style: AnnotationStyle::default(),
            kind: AnnotationKind::Emoji {
                center,
                glyph: name.into(),
                size
            },
        }));
        for region in [
            IntRect::new(0, 0, 256, 256),
            IntRect::new(0, 0, 64, 256),
            IntRect::new(0, 0, 256, 64),
            IntRect::new(192, 0, 64, 256),
            IntRect::new(0, 192, 256, 64),
        ] {
            let stride = region.width as usize * 4;
            let mut actual = vec![0; stride * region.height as usize];
            CaptureRenderer::render_rgba_region(region, &mut actual, &doc, &mut Fonts::default())
                .unwrap();
            for (y, line) in (region.y..region.bottom()).zip(actual.chunks_exact(stride)) {
                let start = (y as usize * 256 + region.x as usize) * 4;
                assert_eq!(line, &full[start..start + stride], "row {y} of {region:?}");
            }
        }
    }

    #[test]
    fn sample_bounds_handles_extreme_mosaic_coordinates() {
        let bounds = IntRect::new(0, 0, 37, 33);
        let region = IntRect::new(13, 18, 2, 3);
        let mosaic = |points| AnnotationItem {
            id: 1,
            style: AnnotationStyle::default(),
            kind: AnnotationKind::Mosaic {
                points,
                stroke_width: 8.,
                block_size: 8,
            },
        };
        for point in [
            IntPoint::new(i32::MIN, 19),
            IntPoint::new(i32::MAX, 19),
            IntPoint::new(14, i32::MIN),
            IntPoint::new(14, i32::MAX),
        ] {
            let mut doc = AnnotationDocument::default();
            assert!(doc.push_gesture(mosaic(vec![point])));
            assert_eq!(CaptureRenderer::sample_bounds(region, bounds, &doc), region);
        }
        let mut doc = AnnotationDocument::default();
        assert!(doc.push_gesture(mosaic(vec![
            IntPoint::new(i32::MIN, 19),
            IntPoint::new(i32::MAX, 19),
        ])));
        assert_eq!(
            CaptureRenderer::sample_bounds(region, bounds, &doc),
            IntRect::new(8, 16, 8, 8)
        );
        let mut doc = AnnotationDocument::default();
        let end = i32::MAX;
        assert!(doc.push_gesture(mosaic(vec![IntPoint::new(end - 2, 19)])));
        assert_eq!(
            CaptureRenderer::sample_bounds(
                IntRect::new(end - 3, 18, 2, 3),
                IntRect::new(end - 31, 0, 31, 33),
                &doc,
            ),
            IntRect::new(end - 7, 16, 7, 8)
        );
    }
}
