use std::{collections::HashMap, sync::OnceLock};

use ab_glyph::{Font, FontArc, GlyphId, ScaleFont, point};
use bs_core::{OcrLine, validate_image_payload};
use bs_platform::native_text::{Mask, Strike};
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
        Self::encode_rgba_slice(width, height, &rgba)
    }

    /// Encode shared clipboard pixels without first allocating a second RGBA image.
    pub fn encode_rgba_slice(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, DocsError> {
        if width == 0
            || height == 0
            || width > 16384
            || height > 16384
            || u64::from(width) * u64::from(height) > 100_000_000
            || u64::from(width) * u64::from(height) * 4 != rgba.len() as u64
        {
            return Err(bs_core::CoreError::InvalidImageSize.into());
        }
        encode_pixels(width, height, rgba)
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
                text: (!block.verbatim && text != &block.text).then_some(text.as_str()),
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

fn encode_pixels(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, DocsError> {
    let mut png_bytes = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png_bytes).write_image(
        rgba,
        width,
        height,
        image::ExtendedColorType::Rgba8,
    )?;
    Ok(png_bytes)
}

pub(crate) fn encode(image: RgbaImage) -> Result<RenderedImage, DocsError> {
    let (width, height) = image.dimensions();
    Ok(RenderedImage {
        png_bytes: encode_pixels(width, height, image.as_raw())?,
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

impl Rect {
    fn for_line(line: &OcrLine, image: &RgbaImage) -> Option<Self> {
        let points = &line.bounds.points;
        if !points.iter().all(|p| p.x.is_finite() && p.y.is_finite()) {
            return None;
        }
        let mut r = Self {
            left: image.width(),
            top: image.height(),
            right: 0,
            bottom: 0,
        };
        for p in points {
            r.left = r.left.min(p.x.floor() as u32);
            r.top = r.top.min(p.y.floor() as u32);
            r.right = r.right.max(p.x.ceil() as u32).min(image.width());
            r.bottom = r.bottom.max(p.y.ceil() as u32).min(image.height());
        }
        (r.left < r.right && r.top < r.bottom).then_some(r)
    }

    fn width(self) -> u32 {
        self.right - self.left
    }

    fn height(self) -> u32 {
        self.bottom - self.top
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
                    p[3] != 255 || (0..3).any(|c| p[c].abs_diff(bg[c]) > 8)
                })
            })
            .unwrap_or(limit);
        Self {
            right: right.max(self.right),
            ..self
        }
    }
}

fn luminance(color: Rgba<u8>) -> f32 {
    static LINEAR: OnceLock<[f32; 256]> = OnceLock::new();
    let table = LINEAR.get_or_init(|| {
        std::array::from_fn(|ch| {
            let value = ch as f32 / 255.0;
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        })
    });
    let linear = |ch: u8| table[usize::from(ch)];
    linear(color[0]) * 0.2126 + linear(color[1]) * 0.7152 + linear(color[2]) * 0.0722
}

// These formatting controls have no independent ink or advance. Exclude
// them before estimating margin space and measuring in either backend.
fn invisible(ch: char) -> bool {
    matches!(ch, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{180b}'..='\u{180f}'
        | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
        | '\u{e0000}'..='\u{e007f}' | '\u{e0100}'..='\u{e01ef}')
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
    native_advance: Option<f32>,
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
        Self {
            ch,
            outline,
            ink,
            native_advance: None,
        }
    }

    fn advance(&self, size: f32) -> f32 {
        if let Some(advance) = self.native_advance {
            return advance;
        }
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
    fn fallback(
        &mut self,
        text: &str,
        stop: &CancellationToken,
    ) -> Result<Option<Vec<Character>>, DocsError> {
        let mut glyphs = Vec::new();
        for ch in text.chars() {
            check_cancel(stop)?;
            let g = self.glyph(ch);
            if !ch.is_whitespace() && g.outline.is_none() && BASIC_FONTS.get(ch).is_none() {
                return Ok(None);
            }
            glyphs.push(g);
        }
        Ok(Some(glyphs))
    }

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
                    return (glyph.0 != 0 && (ch.is_whitespace() || font.outline(glyph).is_some()))
                        .then(|| (font.clone(), glyph));
                }
                let (font, glyph) = db
                    .with_face_data(*id, |data, index| {
                        let face = ab_glyph::FontRef::try_from_slice_and_index(data, index).ok()?;
                        let glyph = face.glyph_id(ch);
                        if glyph.0 == 0 || !ch.is_whitespace() && face.outline(glyph).is_none() {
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
        let ratio = Self::ink_ratio(text);
        let max = (rect.height() as f32 / ratio) as u32;
        (1..=max)
            .rev()
            .find_map(|s| {
                Self::fit_height(
                    text,
                    rect,
                    s as f32,
                    s as f32 * ratio,
                    &CancellationToken::new(),
                )
            })
            .unwrap()
    }

    fn fit_height(
        text: &[Character],
        rect: Rect,
        scale: f32,
        height: f32,
        stop: &CancellationToken,
    ) -> Option<Self> {
        let width = rect.width() as f32;
        let available = rect.height() as f32;
        if height > available {
            return None;
        }
        let mut tried = 0;
        for leading in [1.20, 1.12, 1.04] {
            let line_step = (height * leading).ceil();
            let capacity = 1 + ((available - height) / line_step) as usize;
            if capacity <= tried {
                continue;
            }
            tried = capacity;
            let (rows, complete) = Self::wrap(text, width, scale, capacity, stop);
            if complete {
                return Some(Self {
                    size: scale,
                    rows,
                    line_step,
                });
            }
        }
        None
    }

    fn wrap(
        text: &[Character],
        width: f32,
        size: f32,
        capacity: usize,
        stop: &CancellationToken,
    ) -> (Vec<std::ops::Range<usize>>, bool) {
        if reflow::has_cjk(text) {
            return reflow::wrap_cjk(text, width, size, capacity, stop);
        }
        let mut rows = Vec::new();
        let mut start = 0;
        while start < text.len() && rows.len() < capacity {
            let mut used = RowWidth::default();
            let mut end = start;
            let mut boundary = None;
            while let Some(glyph) = text.get(end) {
                if end.is_multiple_of(256) && stop.is_cancelled() {
                    return (rows, false);
                }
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

    fn balance_short_tail(&mut self, glyphs: &[Character], width: f32, stop: &CancellationToken) {
        if self.rows.len() < 2
            || self.rows.len() > 4
            || reflow::has_cjk(glyphs)
            || glyphs.iter().any(|g| g.ch == '\n')
        {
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
            let (rows, complete) = Self::wrap(glyphs, candidate, self.size, self.rows.len(), stop);
            if complete && rows.len() == self.rows.len() {
                self.rows = rows;
                max_width = candidate;
            } else {
                min_width = candidate;
            }
        }
    }
}

// Both engines return tight alpha masks. Only the exceptional case where the
// entire translation still overflows at the minimum strike needs resampling.
struct Raster {
    lines: Vec<Mask>,
    height: u32,
    ascent: i32,
    step: u32,
    size: f32,
}

const MIN_SIZE: f32 = 5.5;

enum Fit {
    Ready(Raster),
    Shrink,
}

impl Raster {
    fn fit(
        text: &str,
        rect: Rect,
        target: f32,
        light: bool,
        fonts: &mut Fonts,
        stop: &CancellationToken,
    ) -> Result<Option<Self>, DocsError> {
        check_cancel(stop)?;
        // More hard rows than pixels cannot be assigned distinct bands.
        // Join excess breaks before measuring, preserving all visible glyphs.
        let joined;
        let rows = 1 + text.matches('\n').count();
        let text = if rows > rect.height() as usize {
            let mut row = 0;
            let band = |i: usize| i * rect.height() as usize / rows;
            joined = text
                .chars()
                .map(|ch| {
                    if ch != '\n' {
                        return ch;
                    }
                    row += 1;
                    if band(row) == band(row - 1) {
                        ' '
                    } else {
                        '\n'
                    }
                })
                .collect::<String>();
            joined.as_str()
        } else {
            text
        };
        let cjk = text.contains(reflow::cjk);
        let measurement = text.replace('\n', " ");
        let mut preferred = target.min(rect.height() as f32).clamp(MIN_SIZE, 128.);
        let preferred_height = preferred.ceil() as u32;
        let mut fallback = None;
        loop {
            check_cancel(stop)?;
            let em = if cjk { preferred } else { preferred / 0.80 };
            let strike = Strike::new(em, fonts.emphasized);
            let native = strike.as_ref().and_then(|s| {
                let metrics = s.measure_line(&measurement)?;
                let glyphs = text
                    .chars()
                    .zip(metrics.advances)
                    .map(|(ch, advance)| Character {
                        ch,
                        outline: None,
                        ink: ab_glyph::Rect {
                            min: point(0., 0.),
                            max: point(0., 0.),
                        },
                        native_advance: Some(advance),
                    })
                    .collect::<Vec<_>>();
                Self::layout(&glyphs, rect, preferred, em, stop, |row| {
                    let line = row.iter().map(|g| g.ch).collect::<String>();
                    s.rasterize(&line, light)
                })
            });
            match native {
                Some(Fit::Ready(raster))
                    if raster.lines.len() > 1
                        || raster.height <= preferred_height
                        || preferred <= MIN_SIZE =>
                {
                    return Ok(Some(raster));
                }
                Some(_) => (), // Valid strike, but the current size does not fit.
                None => {
                    check_cancel(stop)?;
                    if fallback.is_none() {
                        fallback = fonts.fallback(text, stop)?;
                    }
                    let Some(glyphs) = fallback.as_ref() else {
                        return Ok(None);
                    };
                    let scale = preferred / Layout::ink_ratio(glyphs);
                    match Self::layout(glyphs, rect, preferred, scale, stop, |row| {
                        outline_mask(row, scale)
                    }) {
                        Some(Fit::Ready(raster)) => return Ok(Some(raster)),
                        Some(Fit::Shrink) => (),
                        None => {
                            check_cancel(stop)?;
                            return Ok(None);
                        }
                    }
                }
            }
            preferred = (preferred - if preferred > 20. { 1. } else { 0.5 }).max(MIN_SIZE);
        }
    }

    // None means the native API failed. A successful measurement can still
    // ask the caller to retry a smaller strike before committing any pixels.
    fn layout(
        glyphs: &[Character],
        area: Rect,
        size: f32,
        scale: f32,
        stop: &CancellationToken,
        mut rasterize: impl FnMut(&[Character]) -> Option<Mask>,
    ) -> Option<Fit> {
        let last = size <= MIN_SIZE;
        let height = area.height();
        let mut width = area.width() as f32;
        let mut layout = match Layout::fit_height(glyphs, area, scale, size, stop) {
            Some(layout) => layout,
            None if !last => return Some(Fit::Shrink),
            None => {
                // Even at the floor an unusually long translation may need a
                // wider virtual line. Keep the full suffix and compress only
                // the overflowing dimension when compositing into this box.
                let step = (size * 1.04).ceil();
                let capacity = 1 + ((height as f32 - size).max(0.) / step) as usize;
                let rows_allowed = capacity.max(1 + glyphs.iter().filter(|g| g.ch == '\n').count());
                let full = RowWidth::measure(glyphs, scale).width().ceil();
                width = width.max(full / rows_allowed as f32);
                let rows = loop {
                    if stop.is_cancelled() {
                        return None;
                    }
                    let (rows, complete) = Layout::wrap(glyphs, width, scale, rows_allowed, stop);
                    if complete {
                        break rows;
                    }
                    if width >= full {
                        break Layout::wrap(glyphs, f32::MAX, scale, usize::MAX, stop).0;
                    }
                    width = (width * 1.1).ceil();
                };
                Layout {
                    rows,
                    size: scale,
                    line_step: step,
                }
            }
        };
        if stop.is_cancelled() {
            return None;
        }
        layout.balance_short_tail(glyphs, width, stop);
        let mut lines = Vec::with_capacity(layout.rows.len());
        for range in layout.rows {
            if stop.is_cancelled() {
                return None;
            }
            let row = &glyphs[range];
            if row.iter().any(|g| !g.ch.is_whitespace()) {
                lines.push(rasterize(row)?);
            }
        }
        if lines.is_empty() || stop.is_cancelled() {
            return None;
        }
        let ascent = lines.iter().map(|l| l.baseline).max().unwrap_or(0);
        let descent = lines
            .iter()
            .map(|l| l.height as i32 - l.baseline)
            .max()
            .unwrap_or(0);
        let line_height = (ascent + descent) as u32;
        let intervals = lines.len().saturating_sub(1) as u32;
        let space = height.saturating_sub(line_height) / intervals.max(1);
        let minimum = layout.line_step as u32;
        if !last
            && (line_height > height
                || lines.iter().any(|l| l.width > area.width())
                || intervals > 0 && space < minimum.max(line_height))
        {
            return Some(Fit::Shrink);
        }
        let step = space.min((size * 1.42).round() as u32).max(line_height);
        Some(Fit::Ready(Self {
            lines,
            ascent,
            height: line_height + intervals * step,
            step,
            size,
        }))
    }

    fn draw(self, image: &mut RgbaImage, rect: Rect, ink: Rgba<u8>) {
        let top = rect.top + rect.height().saturating_sub(self.height) / 2;
        let count = self.lines.len() as u32;
        let band = |i: u32| i * rect.height() / count;
        for (i, line) in self.lines.into_iter().enumerate() {
            let i = i as u32;
            let (y0, height) = if self.height > rect.height() {
                // Both neighboring rows use exactly the same half-open edge.
                let start = band(i);
                (start, band(i + 1) - start)
            } else {
                (
                    i * self.step + (self.ascent - line.baseline) as u32,
                    line.height,
                )
            };
            let width = line.width.min(rect.width());
            let alpha = image::GrayImage::from_raw(line.width, line.height, line.alpha).unwrap();
            let alpha = if (width, height) == alpha.dimensions() {
                alpha
            } else {
                image::imageops::resize(
                    &alpha,
                    width,
                    height,
                    image::imageops::FilterType::Triangle,
                )
            };
            for (x, dy, a) in alpha.enumerate_pixels() {
                let pixel = image.get_pixel_mut(rect.left + x, top + y0 + dy);
                blend(pixel, ink, f32::from(a[0]) / 255.);
            }
        }
    }
}

fn blend(pixel: &mut Rgba<u8>, ink: Rgba<u8>, coverage: f32) {
    for c in 0..4 {
        pixel[c] =
            (f32::from(pixel[c]) * (1. - coverage) + f32::from(ink[c]) * coverage).round() as u8;
    }
}

fn outline_mask(row: &[Character], size: f32) -> Option<Mask> {
    let side = (size * 0.75).max(1.) as i32;
    let mut x = 0.;
    let mut left = i32::MAX;
    let mut top = i32::MAX;
    let mut right = i32::MIN;
    let mut bottom = i32::MIN;
    let mut glyphs = Vec::new();
    for g in row {
        if !g.ch.is_whitespace() {
            let glyph = g.outline.as_ref().and_then(|(font, id)| {
                font.outline_glyph(id.with_scale_and_position(size, point(x, 0.)))
            });
            let (u, v, w, h) = glyph
                .as_ref()
                .map_or((x as i32, -side, side, side), |glyph| {
                    let b = glyph.px_bounds();
                    (
                        b.min.x as i32,
                        b.min.y as i32,
                        b.width() as i32,
                        b.height() as i32,
                    )
                });
            left = left.min(u);
            top = top.min(v);
            right = right.max(u + w);
            bottom = bottom.max(v + h);
            glyphs.push((u, v, g.ch, glyph));
        }
        x += g.advance(size);
    }
    let width = (right - left) as u32;
    let height = (bottom - top) as u32;
    let mut alpha = vec![0; width as usize * height as usize];
    for (u, v, ch, glyph) in glyphs {
        let mut plot = |x: u32, y: u32, a: f32| {
            let offset = (v - top) as usize + y as usize;
            let p = &mut alpha[offset * width as usize + (u - left) as usize + x as usize];
            *p = (*p).max((a * 255.).round() as u8);
        };
        if let Some(glyph) = glyph {
            // Subpixel outline stems can have no fully covered sample at
            // tiny sizes. Restore their peak coverage without tinting gaps.
            let gain = (12. / height as f32).clamp(1., 1.75);
            glyph.draw(|x, y, a| plot(x, y, a * gain));
        } else {
            let bitmap = BASIC_FONTS.get(ch)?;
            for y in 0..side {
                for x in 0..side {
                    plot(x as u32, y as u32, bitmap_coverage(&bitmap, x, y, side));
                }
            }
        }
    }
    alpha.iter().any(|a| *a != 0).then_some(Mask {
        width,
        height,
        baseline: -top,
        alpha,
    })
}

// On a sub-8px strike, a destination pixel spans 8 units on each axis
// and each source bit spans 'side' units. Integrate every covered bit so
// that even the last row of a bitmap contributes to the result.
fn bitmap_coverage(bitmap: &[u8; 8], dx: i32, dy: i32, side: i32) -> f32 {
    let set = |x: i32, y: i32| bitmap[(y / side) as usize] & (1_u8 << (x / side)) != 0;
    if side >= 8 {
        return f32::from(set(dx * 8, dy * 8));
    }
    let mut hits = 0;
    for y in dy * 8..dy * 8 + 8 {
        for x in dx * 8..dx * 8 + 8 {
            hits += u8::from(set(x, y));
        }
    }
    f32::from(hits) / 64.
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
    fn narrow_line_at_right_edge_stays_inside_its_ocr_box() {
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
            rows.len() >= 7 && rows[0] >= 5 && *rows.last().unwrap() < 21,
            "ink rows: {rows:?}"
        );
        assert!((21..80).all(|y| (0..120).all(|x| *image.get_pixel(x, y) == white)));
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
        let (_, complete) = Layout::wrap(&glyphs, 1., 1., 1, &CancellationToken::new());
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
                dark += usize::from(pixel[0] <= 90);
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
