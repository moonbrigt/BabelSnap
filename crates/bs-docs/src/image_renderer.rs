use std::{collections::HashMap, sync::OnceLock};

use ab_glyph::{Font, FontArc, GlyphId, ScaleFont, point};
use bs_core::{OcrLine, validate_image_payload};
use font8x8::{BASIC_FONTS, UnicodeFonts};
use image::{ImageEncoder, Rgba, RgbaImage};
use tokio_util::sync::CancellationToken;

use crate::{DocsError, error::check_cancel};

pub struct RenderedImage {
    pub png_bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub rgba_bytes: Vec<u8>,
}

pub struct InPlaceImageRenderer;

impl InPlaceImageRenderer {
    pub fn encode_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Vec<u8>, DocsError> {
        if width == 0
            || height == 0
            || width > 16384
            || height > 16384
            || u64::from(width) * u64::from(height) > 100_000_000
            || u64::from(width) * u64::from(height) * 4 != rgba.len() as u64
        {
            return Err(bs_core::CoreError::InvalidImageSize.into());
        }
        let image =
            RgbaImage::from_raw(width, height, rgba).ok_or(bs_core::CoreError::InvalidImageSize)?;
        Ok(encode(image)?.png_bytes)
    }

    pub fn resize_preview_rgba(
        rgba: &[u8],
        width: u32,
        height: u32,
        preview_width: u32,
        preview_height: u32,
    ) -> Option<Vec<u8>> {
        let source = image::ImageBuffer::<Rgba<u8>, _>::from_raw(width, height, rgba)?;
        Some(
            image::imageops::resize(
                &source,
                preview_width,
                preview_height,
                image::imageops::FilterType::Lanczos3,
            )
            .into_raw(),
        )
    }

    pub fn render(bytes: &[u8], lines: &[(OcrLine, String)]) -> Result<RenderedImage, DocsError> {
        let original = decode(bytes)?;
        Self::overlay(original, lines, &CancellationToken::new())
    }

    fn overlay(
        image: RgbaImage,
        lines: &[(OcrLine, String)],
        stop: &CancellationToken,
    ) -> Result<RenderedImage, DocsError> {
        let blocks: Vec<_> = lines
            .iter()
            .map(|(line, text)| reflow::Block {
                lines: std::slice::from_ref(line),
                text: (!bs_core::image_literal(&line.text)).then_some(text.as_str()),
            })
            .collect();
        reflow::paint(image, &blocks, stop).and_then(|(pixels, _)| encode(pixels))
    }

    /// Reconstruct a locally translated page using the exact same paragraph
    /// boundaries and collision checks as the live translation pipeline.
    pub fn render_paragraphs(
        bytes: &[u8],
        lines: &[OcrLine],
        translations: &[String],
    ) -> Result<(RenderedImage, usize), DocsError> {
        Self::overlay_paragraphs(
            decode(bytes)?,
            lines,
            &bs_core::image_paragraphs(lines),
            translations,
            &CancellationToken::new(),
        )
        .map(|(image, omitted)| (image, omitted.len()))
    }

    pub(crate) fn overlay_paragraphs(
        image: RgbaImage,
        lines: &[OcrLine],
        paragraphs: &[bs_core::OcrParagraph],
        translations: &[String],
        stop: &CancellationToken,
    ) -> Result<(RenderedImage, Vec<String>), DocsError> {
        let (pixels, omitted) =
            Self::overlay_pixels(image, lines, paragraphs, translations, &[], stop)?;
        Ok((encode(pixels)?, omitted))
    }

    pub(crate) fn overlay_pixels(
        image: RgbaImage,
        lines: &[OcrLine],
        paragraphs: &[bs_core::OcrParagraph],
        translations: &[String],
        protected: &[OcrLine],
        stop: &CancellationToken,
    ) -> Result<(RgbaImage, Vec<String>), DocsError> {
        if translations.len() != paragraphs.len() {
            return Err(bs_core::CoreError::InvalidBinding.into());
        }
        let blocks: Vec<_> = paragraphs
            .iter()
            .zip(translations)
            .map(|(block, text)| reflow::Block {
                lines: &lines[block.lines.clone()],
                text: (!block.verbatim).then_some(text.as_str()),
            })
            // Keep excluded symbols in the same collision checks as verbatim
            // blocks, including when neighboring translations need more room.
            .chain(protected.iter().map(|mark| reflow::Block {
                lines: std::slice::from_ref(mark),
                text: None,
            }))
            .collect();
        reflow::paint(image, &blocks, stop)
    }
}

mod reflow;

pub(crate) fn decode(bytes: &[u8]) -> Result<RgbaImage, DocsError> {
    let meta = validate_image_payload(bytes)?;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(meta.width);
    limits.max_image_height = Some(meta.height);
    limits.max_alloc = Some(512 * 1024 * 1024);
    reader.limits(limits);
    Ok(reader.decode()?.into_rgba8())
}

pub(crate) fn encode(image: RgbaImage) -> Result<RenderedImage, DocsError> {
    let (width, height) = image.dimensions();
    let mut png_bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png_bytes).write_image(
        image.as_raw(),
        width,
        height,
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(RenderedImage {
        png_bytes,
        width,
        height,
        rgba_bytes: image.into_raw(),
    })
}

#[derive(Clone, Copy)]
struct Rect {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

#[derive(Clone, Copy)]
struct SourceInk {
    rect: Rect,
    background: Rgba<u8>,
    height: f32,
    emphasized: bool,
    line_count: usize,
}

impl SourceInk {
    fn body_height(self, neighbors: &[Option<Self>]) -> f32 {
        // Descenders can make two lines of the same font appear several
        // pixels apart in size. Only borrow from a nearby aligned peer.
        let own = self.rect;
        let h = own.bottom - own.top;
        let mut preferred = self.height;
        for neighbor in neighbors.iter().flatten() {
            let other = neighbor.rect;
            let other_h = other.bottom - other.top;
            let shorter = h.min(other_h);
            let gap = own
                .top
                .max(other.top)
                .checked_sub(own.bottom.min(other.bottom));
            if self.background == neighbor.background
                && self.emphasized == neighbor.emphasized
                && self.line_count == neighbor.line_count
                && h.abs_diff(other_h) <= shorter / 4
                && own.left.abs_diff(other.left) <= shorter / 4
                && gap.is_some_and(|gap| gap <= h.max(other_h))
            {
                preferred = preferred.max(neighbor.height.min(h as f32));
            }
        }
        preferred
    }
}

impl Rect {
    fn for_line(line: &OcrLine, image: &RgbaImage) -> Option<Self> {
        let (x, y, w, h) = line.bounds.bounding_rect();
        if !line
            .bounds
            .points
            .iter()
            .all(|p| p.x.is_finite() && p.y.is_finite())
            || w <= 0.0
            || h <= 0.0
        {
            return None;
        }
        let rect = Self {
            left: (x.floor() as u32).min(image.width()),
            top: (y.floor() as u32).min(image.height()),
            right: ((x + w).ceil() as u32).min(image.width()),
            bottom: ((y + h).ceil() as u32).min(image.height()),
        };
        (rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
    }

    fn source_ink_height(self, image: &RgbaImage, background: Rgba<u8>) -> f32 {
        let ink_row = |y| {
            (self.left..self.right).any(|x| {
                let p = image.get_pixel(x, y);
                p[3] > 32 && (0..3).any(|c| p[c].abs_diff(background[c]) > 40)
            })
        };
        let rows = self.top..self.bottom;
        let height = (self.bottom - self.top) as f32;
        match (
            rows.clone().find(|&y| ink_row(y)),
            rows.rev().find(|&y| ink_row(y)),
        ) {
            (Some(first), Some(last)) => ((last - first + 1) as f32).max(height * 0.65),
            _ => height,
        }
    }

    fn extend_right(
        self,
        image: &RgbaImage,
        bg: Rgba<u8>,
        needed: u32,
        boxes: &[Option<Self>],
        index: usize,
    ) -> Self {
        let width = self.right - self.left;
        if needed <= width {
            return self;
        }
        // Keep the source line's column. Borrow at most four character widths
        // and stop before any other OCR region, including untranslated ones.
        let extra = (needed - width).min(4 * (self.bottom - self.top));
        let gutter = self.left.min((self.bottom - self.top) / 2);
        let mut limit = (self.right + extra).min(image.width().saturating_sub(gutter));
        for (i, other) in boxes.iter().enumerate() {
            if let Some(other) = other
                && i != index
                && other.top < self.bottom
                && self.top < other.bottom
                && other.right > self.right
            {
                limit = limit.min(other.left.saturating_sub(1));
            }
        }
        let right = (self.right..limit)
            .find(|&x| {
                (self.top..self.bottom).any(|y| {
                    let p = image.get_pixel(x, y);
                    (0..4).any(|c| p[c].abs_diff(bg[c]) > 8)
                })
            })
            .unwrap_or(limit);
        Self {
            right: right.max(self.right),
            ..self
        }
    }

    fn extend_down(
        self,
        image: &RgbaImage,
        bg: Rgba<u8>,
        ink_height: f32,
        rows: usize,
        boxes: &[Option<Self>],
        index: usize,
    ) -> Self {
        let required = self.top
            + (ink_height.ceil() + (rows.saturating_sub(1) as f32 * (1.2 * ink_height).ceil()))
                as u32;
        let mut limit = required.min(image.height());
        for (i, other) in boxes.iter().enumerate() {
            if let Some(other) = other
                && i != index
                && other.left < self.right
                && self.left < other.right
                && other.bottom > self.bottom
            {
                limit = limit.min(other.top.saturating_sub(1));
            }
        }
        let bottom = (self.bottom..limit)
            .find(|&y| {
                (self.left..self.right).any(|x| {
                    let p = image.get_pixel(x, y);
                    (0..4).any(|c| p[c].abs_diff(bg[c]) > 8)
                })
            })
            .unwrap_or(limit);
        // A partial strip of margin must not move single-line ink. It is
        // usable only when it admits at least one additional complete row.
        let step = (1.2 * ink_height).ceil() as u32;
        let first = self.top + ink_height.ceil() as u32;
        let available = |end: u32| end.checked_sub(first).map_or(0, |extra| 1 + extra / step);
        if available(bottom) > available(self.bottom) {
            Self { bottom, ..self }
        } else {
            self
        }
    }

    fn background(self, image: &RgbaImage) -> Rgba<u8> {
        let mut counts = [[0u32; 256]; 3];
        let mut total = 0;
        let mut sample = |x, y| {
            let pixel: &Rgba<u8> = image.get_pixel(x, y);
            if pixel[3] != 0 {
                total += 1;
                for (histogram, value) in counts.iter_mut().zip(pixel.0) {
                    histogram[usize::from(value)] += 1;
                }
            }
        };
        let x_range = self.left.saturating_sub(2)..self.right.saturating_add(2).min(image.width());
        for y in (self.top.saturating_sub(2)..self.top)
            .chain(self.bottom..self.bottom.saturating_add(2).min(image.height()))
        {
            for x in x_range.clone() {
                sample(x, y);
            }
        }
        for y in self.top..self.bottom {
            for x in (x_range.start..self.left).chain(self.right..x_range.end) {
                sample(x, y);
            }
        }
        if total == 0 {
            for (x, y) in [
                (self.left, self.top),
                (self.right - 1, self.top),
                (self.left, self.bottom - 1),
                (self.right - 1, self.bottom - 1),
            ] {
                let pixel = image.get_pixel(x, y);
                if pixel[3] != 0 {
                    total += 1;
                    for (histogram, value) in counts.iter_mut().zip(pixel.0) {
                        histogram[usize::from(value)] += 1;
                    }
                }
            }
        }
        let rgb = counts.map(|histogram| {
            let mut sum = 0;
            histogram
                .iter()
                .position(|count| {
                    sum += count;
                    sum > total / 2
                })
                .unwrap_or(255) as u8
        });
        Rgba([rgb[0], rgb[1], rgb[2], 255])
    }

    fn contains(self, x: i32, y: i32) -> bool {
        (self.left as i32..self.right as i32).contains(&x)
            && (self.top as i32..self.bottom as i32).contains(&y)
    }
}

fn luminance(color: Rgba<u8>) -> f32 {
    let linear = |ch| {
        let value = f32::from(ch) / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    linear(color[0]) * 0.2126 + linear(color[1]) * 0.7152 + linear(color[2]) * 0.0722
}

#[derive(Default)]
struct Fonts {
    chars: HashMap<char, Option<(FontArc, GlyphId)>>,
    loaded: HashMap<fontdb::ID, FontArc>,
    emphasized: bool,
}

struct Character {
    ch: char,
    outline: Option<(FontArc, GlyphId)>,
    ink: ab_glyph::Rect,
}

impl Character {
    fn new(ch: char, outline: Option<(FontArc, GlyphId)>) -> Self {
        // Reference-scale pixel bounds include bearings and ascenders/descenders.
        let ink = outline
            .as_ref()
            .and_then(|(font, id)| font.outline_glyph(id.with_scale(128.)))
            .map(|glyph| {
                let b = glyph.px_bounds();
                ab_glyph::Rect {
                    min: point(b.min.x / 128., b.min.y / 128.),
                    max: point(b.max.x / 128., b.max.y / 128.),
                }
            })
            .unwrap_or_else(|| {
                let side = if ch.is_whitespace() { 0. } else { 0.75 };
                ab_glyph::Rect {
                    min: point(0., -side),
                    max: point(side, 0.),
                }
            });
        Self { ch, outline, ink }
    }

    fn advance(&self, size: f32) -> f32 {
        self.outline
            .as_ref()
            .map_or(size * 0.8, |(font, id)| font.as_scaled(size).h_advance(*id))
            .max(if self.ch.is_whitespace() {
                size / 4.0
            } else {
                1.0
            })
    }
}

impl Fonts {
    fn glyph(&mut self, ch: char) -> Character {
        let outline = if ch.is_control() {
            None
        } else if let Some(cached) = self.chars.get(&ch) {
            cached.clone()
        } else {
            let catalog = system_fonts();
            let db = &catalog.db;
            let ids = if self.emphasized {
                &catalog.bold
            } else {
                &catalog.regular
            };
            let outline = ids.iter().find_map(|id| {
                if let Some(font) = self.loaded.get(id) {
                    let glyph = font.glyph_id(ch);
                    return (glyph.0 != 0).then(|| (font.clone(), glyph));
                }
                let (font, glyph) = db
                    .with_face_data(*id, |data, index| {
                        let face = ab_glyph::FontRef::try_from_slice_and_index(data, index).ok()?;
                        let glyph = face.glyph_id(ch);
                        if glyph.0 == 0 {
                            return None;
                        }
                        let font =
                            ab_glyph::FontVec::try_from_vec_and_index(data.to_vec(), index).ok()?;
                        Some((FontArc::new(font), glyph))
                    })
                    .flatten()?;
                self.loaded.insert(*id, font.clone());
                Some((font, glyph))
            });
            self.chars.insert(ch, outline.clone());
            outline
        };
        Character::new(ch, outline)
    }
}

struct SystemFonts {
    db: fontdb::Database,
    regular: Vec<fontdb::ID>,
    bold: Vec<fontdb::ID>,
}

fn system_fonts() -> &'static SystemFonts {
    static FONTS: OnceLock<SystemFonts> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let preferred = [
            "Microsoft YaHei",
            "PingFang SC",
            "Noto Sans CJK SC",
            "Noto Sans SC",
            "Arial",
            "DejaVu Sans",
            "Liberation Sans",
            "Malgun Gothic",
            "Noto Sans CJK KR",
            "Noto Sans CJK JP",
            "Hiragino Sans",
        ];
        let mut ids: Vec<_> = db
            .faces()
            .filter(|face| face.style == fontdb::Style::Normal)
            .map(|face| {
                let rank = face
                    .families
                    .iter()
                    .filter_map(|(name, _)| preferred.iter().position(|family| *family == name))
                    .min();
                (rank.unwrap_or(preferred.len()), face.weight.0, face.id)
            })
            .collect();
        let mut ordered = |target| {
            ids.sort_by_key(|&(rank, weight, _)| (rank, weight.abs_diff(target)));
            ids.iter().map(|&(_, _, id)| id).collect()
        };
        SystemFonts {
            regular: ordered(400),
            bold: ordered(700),
            db,
        }
    })
}

#[derive(Default)]
struct RowWidth {
    pen: f32,
    left: f32,
    right: f32,
}

impl RowWidth {
    fn push(&mut self, glyph: &Character, size: f32) {
        self.left = self.left.min(self.pen + glyph.ink.min.x * size);
        self.right = self.right.max(self.pen + glyph.ink.max.x * size);
        self.pen += glyph.advance(size);
    }

    fn measure(text: &[Character], size: f32) -> Self {
        let mut row = Self::default();
        for glyph in text {
            row.push(glyph, size);
        }
        row
    }

    fn width(&self) -> f32 {
        self.right.max(self.pen) - self.left.floor()
    }
}

struct Layout {
    size: f32,
    line_step: f32,
    rows: Vec<std::ops::Range<usize>>,
}

impl Layout {
    // PxScale describes ascent-to-descent distance. Measure the outlines at
    // a reference scale to convert a visible pixel height into that distance.
    fn ink_ratio(text: &[Character]) -> f32 {
        let mut top = f32::INFINITY;
        let mut bottom = f32::NEG_INFINITY;
        for g in text.iter().filter(|g| !g.ch.is_whitespace()) {
            top = top.min(g.ink.min.y);
            bottom = bottom.max(g.ink.max.y);
        }
        (bottom - top).max(0.5)
    }

    #[cfg(test)]
    fn fit(text: &[Character], rect: Rect) -> Self {
        Self::fit_height(
            text,
            rect,
            Self::ink_ratio(text),
            (rect.bottom - rect.top) as f32,
        )
    }

    fn fit_height(text: &[Character], rect: Rect, ink_ratio: f32, source_height: f32) -> Self {
        let width = (rect.right - rect.left) as f32;
        let height = (rect.bottom - rect.top) as f32;
        let target = (source_height / ink_ratio).clamp(1., 256.);
        for step in 0..=target.ceil() as u32 {
            let size = (target - step as f32).max(1.);
            let ink_height = size * ink_ratio;
            let line_step = (ink_height * 1.20).ceil();
            let capacity = 1 + ((height - ink_height).max(0.) / line_step) as usize;
            let (rows, complete) = Self::wrap(text, width, size, capacity);
            if (complete && ink_height <= height + 0.01) || size == 1. {
                return Self {
                    size,
                    rows,
                    line_step,
                };
            }
        }
        unreachable!("one-pixel fallback is included")
    }

    fn wrap(
        text: &[Character],
        width: f32,
        size: f32,
        capacity: usize,
    ) -> (Vec<std::ops::Range<usize>>, bool) {
        let mut rows = Vec::new();
        let mut start = 0;
        while start < text.len() && rows.len() < capacity {
            let mut used = RowWidth::default();
            let mut end = start;
            let mut boundary = None;
            while let Some(glyph) = text.get(end) {
                if glyph.ch == '\n' {
                    break;
                }
                let space = glyph.ch.is_whitespace();
                if space && end > start {
                    boundary = Some(end);
                }
                used.push(glyph, size);
                if used.width() > width {
                    if end == start {
                        return (rows, false);
                    }
                    // At the minimum scale, a word break can leave enough
                    // unused pixels to lose a suffix that would otherwise fit.
                    if size > 1. {
                        end = boundary.unwrap_or(end);
                    }
                    break;
                }
                end += 1;
                // CJK letters can break between glyphs. Latin words wrap at spaces.
                if matches!(glyph.ch, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{323af}')
                    && !text
                        .get(end)
                        .is_some_and(|next| "。！？，：；、）》」』】”.!?,:%％".contains(next.ch))
                {
                    boundary = Some(end);
                }
            }
            rows.push(start..end);
            start = end;
            while text
                .get(start)
                .is_some_and(|g| g.ch.is_whitespace() && g.ch != '\n')
            {
                start += 1;
            }
            if text.get(start).is_some_and(|g| g.ch == '\n') {
                start += 1;
            }
        }
        (rows, start == text.len())
    }

    fn balance_short_tail(&mut self, glyphs: &[Character], width: f32) {
        if self.rows.len() < 2 || self.rows.len() > 4 || glyphs.iter().any(|g| g.ch == '\n') {
            return;
        }
        let Some(tail) = self.rows.last() else {
            return;
        };
        if RowWidth::measure(&glyphs[tail.clone()], self.size).width() > width * 0.47 {
            return;
        }
        // Avoid a last line consisting of a single word or punctuation.
        // Re-wrap at the same scale, preserving every glyph and row count.
        let mut max_width = width;
        let mut min_width = width / 2.;
        for _ in 0..6 {
            let candidate = f32::midpoint(min_width, max_width);
            let (rows, complete) = Self::wrap(glyphs, candidate, self.size, self.rows.len());
            if complete && rows.len() == self.rows.len() {
                self.rows = rows;
                max_width = candidate;
            } else {
                min_width = candidate;
            }
        }
    }

    fn draw(
        self,
        text: &[Character],
        image: &mut RgbaImage,
        rect: Rect,
        background: Rgba<u8>,
        masks: &[Rect],
    ) -> bool {
        enum GlyphInk {
            Outline(ab_glyph::OutlinedGlyph),
            Bitmap { ch: char, x: i32, y: i32, side: i32 },
        }
        let size = self.size;
        let mut placed = Vec::new();
        let (mut top, mut bottom) = (i32::MAX, i32::MIN);
        // Align the *ink* to the pixel grid. Rounding the baseline instead
        // adds a spurious row when ascent and descent are both fractional.
        let ascent = text.iter().map(|g| -g.ink.min.y * size).fold(0., f32::max);
        for (row, range) in self.rows.into_iter().enumerate() {
            let baseline = ascent.fract() + row as f32 * self.line_step;
            let row_text = &text[range];
            let mut x = rect.left as f32 - RowWidth::measure(row_text, size).left.floor();
            for g in row_text {
                if !g.ch.is_whitespace() {
                    if let Some((font, id)) = &g.outline {
                        if let Some(glyph) =
                            font.outline_glyph(id.with_scale_and_position(size, point(x, baseline)))
                        {
                            let bounds = glyph.px_bounds();
                            if bounds.min.x < rect.left as f32 || bounds.max.x > rect.right as f32 {
                                return false;
                            }
                            top = top.min(bounds.min.y as i32);
                            bottom = bottom.max(bounds.max.y as i32);
                            placed.push(GlyphInk::Outline(glyph));
                        } else {
                            return false;
                        }
                    } else {
                        let side = (size * 0.75).max(1.) as i32;
                        if BASIC_FONTS.get(g.ch).is_none() || x as i32 + side > rect.right as i32 {
                            return false;
                        }
                        let y = baseline.round() as i32 - side;
                        top = top.min(y);
                        bottom = bottom.max(y + side);
                        placed.push(GlyphInk::Bitmap {
                            ch: g.ch,
                            x: x as i32,
                            y,
                            side,
                        });
                    }
                }
                x += g.advance(size);
            }
        }
        // Pixel bounds are rounded by the font rasterizer. Check the actual
        // fit before touching even one original pixel, including on failure
        // to find the glyph for the final character.
        if placed.is_empty() || bottom - top > (rect.bottom - rect.top) as i32 {
            return false;
        }
        let shift = (rect.top as i32 + rect.bottom as i32 - top - bottom) / 2;
        // Erase only the source boxes. A paragraph's gaps and margins are
        // reserved for new ink and never receive a solid mask.
        for mask in masks {
            for y in mask.top..mask.bottom {
                for x in mask.left..mask.right {
                    image.put_pixel(x, y, background);
                }
            }
        }
        let dark = Rgba([17, 24, 39, 255]);
        let light = Rgba([249, 250, 251, 255]);
        let ink = if (luminance(background) + 0.05).powi(2)
            >= (luminance(dark) + 0.05) * (luminance(light) + 0.05)
        {
            dark
        } else {
            light
        };
        for glyph in placed {
            match glyph {
                GlyphInk::Outline(glyph) => {
                    let bounds = glyph.px_bounds();
                    glyph.draw(|dx, dy, coverage| {
                        let px = bounds.min.x as i32 + dx as i32;
                        let py = bounds.min.y as i32 + dy as i32 + shift;
                        if rect.contains(px, py) {
                            let pixel = image.get_pixel_mut(px as u32, py as u32);
                            for ch in 0..3 {
                                pixel[ch] = (f32::from(pixel[ch]) * (1. - coverage)
                                    + f32::from(ink[ch]) * coverage)
                                    .round() as u8;
                            }
                        }
                    });
                }
                GlyphInk::Bitmap { ch, x, y, side } => {
                    let bitmap = BASIC_FONTS
                        .get(ch)
                        .unwrap_or([0xff, 0x81, 0x81, 0x81, 0x81, 0x81, 0x81, 0xff]);
                    for dy in 0..side {
                        for dx in 0..side {
                            let (px, py) = (x + dx, y + dy + shift);
                            if rect.contains(px, py)
                                && bitmap[(dy * 8 / side) as usize] & (1 << (dx * 8 / side)) != 0
                            {
                                image.put_pixel(px as u32, py as u32, ink);
                            }
                        }
                    }
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_core::OcrQuad;

    #[test]
    fn aligned_body_lines_do_not_shrink_just_because_one_lacks_descenders() {
        let mut source = RgbaImage::from_pixel(550, 126, Rgba([250, 250, 250, 255]));
        for (top, height) in [(33, 15), (80, 20)] {
            for y in top..top + height {
                for x in 25..260 {
                    source.put_pixel(x, y, Rgba([30, 30, 30, 255]));
                }
            }
        }
        let overlays = [
            ("Do not disconnect the cable", 22., 29., 248., 24.),
            ("until the update is complete.", 20., 76., 254., 28.),
        ]
        .map(|(label, x, y, w, h)| {
            (
                OcrLine {
                    text: label.into(),
                    bounds: OcrQuad::from_rect(x, y, w, h),
                    confidence: None,
                },
                "Updated text".to_owned(),
            )
        });
        let output =
            InPlaceImageRenderer::overlay(source, &overlays, &CancellationToken::new()).unwrap();
        let image = decode(&output.png_bytes).unwrap();
        let heights = [29..53, 76..104].map(|rows| {
            rows.filter(|&y| (25..260).any(|x| image.get_pixel(x, y)[0] < 180))
                .count()
        });
        assert!(
            heights[0] >= 18 && heights[0].abs_diff(heights[1]) <= 1,
            "{heights:?}"
        );
    }

    #[test]
    fn translated_ink_matches_heading_body_and_legend_at_native_resolution() {
        for target in ["海岸步道开放时间", "Coastal trail hours"] {
            let source = RgbaImage::from_pixel(400, 96, Rgba([255; 4]));
            let lines: Vec<_> = [(4, 20), (38, 16), (71, 11)]
                .into_iter()
                .map(|(y, h)| {
                    (
                        OcrLine {
                            text: "Source".into(),
                            bounds: OcrQuad::from_rect(8., y as f64, 320., h as f64),
                            confidence: None,
                        },
                        target.to_owned(),
                    )
                })
                .collect();
            let output =
                InPlaceImageRenderer::overlay(source, &lines, &CancellationToken::new()).unwrap();
            let image = decode(&output.png_bytes).unwrap();
            for (top, height) in [(4, 20), (38, 16), (71, 11)] {
                let rows: Vec<_> = (top..top + height)
                    .filter(|&y| (8..328).any(|x| image.get_pixel(x, y)[0] < 180))
                    .collect();
                let ink = rows.last().unwrap() - rows.first().unwrap() + 1;
                assert!(
                    (height - 1..=height).contains(&ink),
                    "{target}: expected {height}px, painted {ink}px"
                );
            }
        }
    }

    #[test]
    fn tight_line_borrows_only_uniform_pixels_before_the_next_region() {
        let white = Rgba([255; 4]);
        let mut image = RgbaImage::from_pixel(160, 40, white);
        let line = Rect {
            left: 8,
            top: 8,
            right: 55,
            bottom: 24,
        };
        let next = Rect {
            left: 78,
            right: 108,
            ..line
        };
        let boxes = [Some(line), Some(next)];
        assert_eq!(line.extend_right(&image, white, 90, &boxes, 0).right, 77);
        image.put_pixel(62, 12, Rgba([24, 24, 24, 255]));
        assert_eq!(line.extend_right(&image, white, 90, &boxes, 0).right, 62);
        assert_eq!(line.extend_right(&image, white, 30, &boxes, 0).right, 55);
    }

    #[test]
    fn english_overhang_is_inside_the_fitted_row() {
        let mut fonts = Fonts::default();
        let glyphs: Vec<_> = "just off".chars().map(|ch| fonts.glyph(ch)).collect();
        let width = RowWidth::measure(&glyphs, 24.);
        let mut pen = -width.left.floor();
        for g in &glyphs {
            if let Some((font, id)) = &g.outline
                && let Some(outline) =
                    font.outline_glyph(id.with_scale_and_position(24., point(pen, 0.)))
            {
                let b = outline.px_bounds();
                assert!(b.min.x >= 0. && b.max.x <= width.width().ceil());
            }
            pen += g.advance(24.);
        }
    }

    #[test]
    fn narrow_line_at_right_edge_wraps_into_clean_space_above_the_next_box() {
        let white = Rgba([255; 4]);
        let image = RgbaImage::from_pixel(120, 80, white);
        let line = |y, text: &str| {
            (
                OcrLine {
                    text: "Source".into(),
                    bounds: OcrQuad::from_rect(58., y, 62., 16.),
                    confidence: None,
                },
                text.to_owned(),
            )
        };
        let output = InPlaceImageRenderer::overlay(
            image,
            &[line(5., "步行前往城市公园"), line(47., "")],
            &CancellationToken::new(),
        )
        .unwrap();
        let image = decode(&output.png_bytes).unwrap();
        let rows: Vec<_> = (0..80)
            .filter(|&y| (58..120).any(|x| image.get_pixel(x, y)[0] < 180))
            .collect();
        assert!(
            rows.len() >= 26 && rows[0] >= 5 && *rows.last().unwrap() < 46,
            "ink rows: {rows:?}"
        );
        assert!(rows.windows(2).any(|r| r[1] > r[0] + 1));
    }

    #[test]
    fn last_resort_wrap_uses_the_remaining_width_without_claiming_an_impossible_fit() {
        let glyphs: Vec<_> = "A oversizedword"
            .chars()
            .map(|ch| Character::new(ch, None))
            .collect();
        let layout = Layout::fit(
            &glyphs,
            Rect {
                left: 0,
                top: 0,
                right: 8,
                bottom: 2,
            },
        );
        assert_eq!(layout.rows.last().unwrap().end, glyphs.len());
        let (_, complete) = Layout::wrap(&glyphs, 1., 1., 1);
        assert!(!complete);
    }

    #[test]
    fn a_long_translation_can_wrap_at_a_readable_size() {
        for phrase in [
            "Coastal walk to the old lighthouse",
            "沿海岸步道走到灯塔再前往观景台",
        ] {
            let text = phrase
                .chars()
                .map(|ch| Character::new(ch, None))
                .collect::<Vec<_>>();
            let layout = Layout::fit(
                &text,
                Rect {
                    left: 0,
                    top: 0,
                    right: 120,
                    bottom: 58,
                },
            );
            assert!(layout.size > 9. && layout.rows.len() > 1);
            assert_eq!(layout.rows.last().unwrap().end, text.len());
            assert!(layout.rows.iter().all(|row| {
                text[row.clone()]
                    .iter()
                    .map(|g| g.advance(layout.size))
                    .sum::<f32>()
                    <= 120.
            }));
        }
    }

    #[test]
    fn masks_and_draws_contrasting_ink_inside_each_quad() {
        let mut source = RgbaImage::from_fn(160, 80, |_, y| {
            if y < 40 {
                Rgba([240, 239, 238, 255])
            } else {
                Rgba([28, 26, 24, 255])
            }
        });
        let mut overlays = Vec::new();
        for y in [9, 49] {
            for row in y..y + 22 {
                for x in 10..150 {
                    source.put_pixel(x, row, Rgba([90, 100, 110, 255]));
                }
            }
            overlays.push((
                OcrLine {
                    text: "original".into(),
                    bounds: OcrQuad::from_rect(10., f64::from(y), 140., 22.),
                    confidence: None,
                },
                "Translated text".into(),
            ));
        }
        let input = encode(source.clone()).unwrap();
        let rendered = InPlaceImageRenderer::render(&input.png_bytes, &overlays).unwrap();
        let decoded = decode(&rendered.png_bytes).unwrap();
        assert_eq!(decoded.dimensions(), (160, 80));
        assert_eq!(decoded.as_raw(), &rendered.rgba_bytes);
        let (mut light, mut dark) = (0, 0);
        for (x, y, pixel) in decoded.enumerate_pixels() {
            if (10..150).contains(&x) && (9..31).contains(&y) {
                dark += usize::from(pixel[0] < 50);
                assert_ne!(*pixel, *source.get_pixel(x, y));
            } else if (10..150).contains(&x) && (49..71).contains(&y) {
                light += usize::from(pixel[0] > 200);
                assert_ne!(*pixel, *source.get_pixel(x, y));
            } else {
                assert_eq!(*pixel, *source.get_pixel(x, y));
            }
        }
        assert!(light > 10 && dark > 10);
    }
}
