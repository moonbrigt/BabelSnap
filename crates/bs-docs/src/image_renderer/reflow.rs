use super::*;

#[cfg(test)]
mod tests;

pub(super) struct Block<'a> {
    pub lines: &'a [OcrLine],
    pub text: Option<&'a str>,
}

impl Block<'_> {
    // Matching text is already visible on the page. Reserve its pixels
    // without adding a duplicate to a PDF continuation or partial image.
    fn unchanged(&self) -> bool {
        matches!((self.lines, self.text), ([line], Some(text))
            if text == line.text && text.contains(char::is_alphanumeric))
    }
}

// Keep the clipped mask for collision detection, but never use it as
// permission to erase the visible part of an out-of-frame recognition.
// A punctuation-only guess can also stand for an entire unreadable line.
fn paintable(line: &OcrLine, image: &RgbaImage) -> bool {
    !line.bounds.estimated
        && line.text.contains(char::is_alphanumeric)
        && !bs_core::starts_with_image_address(&line.text)
        && !line
            .text
            .contains(['●', '○', '◉', '■', '□', '☐', '☑', '☒', '•', '✓', '✔'])
        && line.bounds.points.iter().all(|p| {
            (-1.0..=f64::from(image.width()) + 1.).contains(&p.x)
                && (-1.0..=f64::from(image.height()) + 1.).contains(&p.y)
        })
}

struct Placement {
    index: usize,
    background: Rgba<u8>,
    area: Rect,
    glyphs: Vec<Character>,
    layout: Layout,
}

/// Calculate every reservation against the pristine image. In particular a
/// successful placement must never expand into the original of a skipped one.
pub(super) fn paint(
    mut image: RgbaImage,
    blocks: &[Block<'_>],
    stop: &CancellationToken,
) -> Result<(RgbaImage, Vec<String>), DocsError> {
    let mut masks: Vec<Vec<_>> = blocks
        .iter()
        .map(|block| {
            block
                .lines
                .iter()
                .filter_map(|line| Rect::for_line(line, &image))
                .collect()
        })
        .collect();
    let mut boxes: Vec<_> = masks
        .iter()
        .map(|m| m.iter().copied().reduce(Rect::union))
        .collect();
    let mut sources = Vec::with_capacity(blocks.len());
    for (index, block) in blocks.iter().enumerate() {
        check_cancel(stop)?;
        let source = boxes[index].and_then(|mut rect| {
            // A mixed handle and message has no trustworthy boundary
            // inside its OCR box. Preserve the entire original region
            // and surface the translated body in the full-text view.
            if !block
                .text
                .is_some_and(|text| text.contains(char::is_alphanumeric))
                || block.unchanged()
                || !block.lines.iter().all(|line| paintable(line, &image))
                || masks[index].len() != block.lines.len()
            {
                return None;
            }
            for (i, other) in boxes.iter().enumerate() {
                if i != index
                    && let Some(other) = other
                    && rect.intersects(*other)
                {
                    if masks[index].len() != 1 {
                        return None;
                    }
                    rect = rect.trim_empty_edge(*other, &image)?;
                }
            }
            if masks[index].len() == 1 {
                masks[index][0] = rect;
            } else {
                for mask in &mut masks[index][1..] {
                    mask.include_diacritics(&image, rect.top);
                }
            }
            rect.source(&image, &masks[index])
        });
        sources.push(source);
    }
    let mut fonts = Fonts::default();
    let mut bold = Fonts {
        emphasized: true,
        ..Fonts::default()
    };
    let mut work = Vec::new();
    let mut omitted = vec![false; blocks.len()];
    for (index, block) in blocks.iter().enumerate() {
        check_cancel(stop)?;
        let Some(text) = block.text else {
            continue;
        };
        let Some(source) = sources[index] else {
            omitted[index] = !block.unchanged();
            continue;
        };
        let face = if source.emphasized {
            &mut bold
        } else {
            &mut fonts
        };
        let glyphs: Vec<_> = text.trim().chars().map(|ch| face.glyph(ch)).collect();
        let neighbors = &sources[index.saturating_sub(1)..(index + 2).min(sources.len())];
        let Some((area, layout)) = source.place(&image, &glyphs, neighbors, &boxes, index) else {
            omitted[index] = true;
            continue;
        };
        boxes[index] = Some(area);
        work.push(Placement {
            index,
            area,
            glyphs,
            layout,
            background: source.background,
        });
    }
    for Placement {
        index,
        area,
        glyphs,
        layout,
        background,
    } in work
    {
        check_cancel(stop)?;
        omitted[index] = !layout.draw(&glyphs, &mut image, area, background, &masks[index]);
    }
    check_cancel(stop)?;
    let omitted = blocks
        .iter()
        .zip(omitted)
        .filter_map(|(b, failed)| b.text.filter(|_| failed).map(str::to_owned))
        .collect();
    Ok((image, omitted))
}

impl SourceInk {
    fn place(
        self,
        image: &RgbaImage,
        glyphs: &[Character],
        neighbors: &[Option<Self>],
        boxes: &[Option<Rect>],
        index: usize,
    ) -> Option<(Rect, Layout)> {
        let ratio = Layout::ink_ratio(glyphs);
        let preferred = self.body_height(neighbors).max(10.);
        let measure = |h| RowWidth::measure(glyphs, h / ratio).width().ceil() as u32;
        let available = self.rect.bottom - self.rect.top;
        let capacity =
            1 + ((available as f32 - preferred).max(0.) / (preferred * 1.2).ceil()) as usize;
        let original_width = self.rect.right - self.rect.left;
        let needed = measure(preferred);
        let desired = if self.line_count > 1 && needed > original_width + original_width / 3 {
            let rows = capacity.min(self.line_count) as u32;
            let ideal = needed.div_ceil(rows);
            if ideal <= original_width {
                original_width
            } else {
                (ideal + preferred.ceil() as u32).min(original_width + original_width / 3)
            }
        } else {
            needed
        };
        let mut area = self
            .rect
            .extend_right(image, self.background, desired, boxes, index);
        let width = (area.right - area.left) as f32;
        let height =
            if preferred > self.height && self.height >= 10. && measure(preferred) as f32 > width {
                self.height
            } else {
                preferred
            };
        if width < measure(height) as f32 * 0.88
            || glyphs.iter().any(|g| g.ch == '\n')
            || height > (area.bottom - area.top) as f32
        {
            let (rows, _) = Layout::wrap(glyphs, width, height / ratio, 4);
            area = area.extend_down(
                image,
                self.background,
                height,
                rows.len().max(1),
                boxes,
                index,
            );
        }
        let mut layout = Layout::fit_height(glyphs, area, ratio, height);
        // Never hide a suffix or turn a translation into an unreadable
        // one-pixel approximation. Full text is available independently.
        let ink = layout.size * ratio;
        if ink < (height * 0.67).max(9.)
            || ink.ceil() > (area.bottom - area.top) as f32
            || layout.rows.last()?.end != glyphs.len()
        {
            return None;
        }
        layout.balance_short_tail(glyphs, width);
        if self.line_count > 1 && layout.rows.len() > 1 {
            let space =
                ((area.bottom - area.top) as f32 - ink.ceil()) / (layout.rows.len() - 1) as f32;
            layout.line_step = layout.line_step.max(space.min(ink * 1.45).floor());
        }
        Some((area, layout))
    }
}

fn differs(a: Rgba<u8>, b: Rgba<u8>, threshold: u8) -> bool {
    (0..4).any(|c| a[c].abs_diff(b[c]) > threshold)
}

impl Rect {
    fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    fn intersects(self, other: Self) -> bool {
        self.left < other.right
            && self.right > other.left
            && self.top < other.bottom
            && self.bottom > other.top
    }

    fn trim_empty_edge(self, other: Self, image: &RgbaImage) -> Option<Self> {
        // Adjacent OCR bounds can overlap by a couple of pixels. Only
        // discard a narrow, uniformly blank strip, never source ink.
        let background = self.background(image);
        let limit = ((self.bottom - self.top) / 4).clamp(1, 8);
        let blank = |mut xs: std::ops::Range<u32>, ys: std::ops::Range<u32>| {
            xs.all(|x| {
                ys.clone()
                    .all(|y| !differs(*image.get_pixel(x, y), background, 8))
            })
        };
        if other.right < self.right
            && other.right - self.left <= limit
            && blank(self.left..other.right, self.top..self.bottom)
        {
            Some(Self {
                left: other.right,
                ..self
            })
        } else if other.left > self.left
            && self.right - other.left <= limit
            && blank(other.left..self.right, self.top..self.bottom)
        {
            Some(Self {
                right: other.left,
                ..self
            })
        } else if other.bottom < self.bottom
            && other.bottom - self.top <= limit
            && blank(self.left..self.right, self.top..other.bottom)
        {
            Some(Self {
                top: other.bottom,
                ..self
            })
        } else if other.top > self.top
            && self.bottom - other.top <= limit
            && blank(self.left..self.right, other.top..self.bottom)
        {
            Some(Self {
                bottom: other.top,
                ..self
            })
        } else {
            None
        }
    }

    fn source(self, image: &RgbaImage, masks: &[Self]) -> Option<SourceInk> {
        let background = masks.first()?.background(image);
        let mut height = 0_f32;
        let mut emphasized = false;
        for mask in masks {
            if differs(background, mask.background(image), 8)
                || mask.varied_background(image, background)
                || mask.cuts_through_ink(image, background)
            {
                return None;
            }
            let ink = mask.source_ink_height(image, background);
            emphasized |= mask.weight(image, background, ink)?;
            height = height.max(ink);
        }
        if masks.len() > 1 {
            // A paragraph with a short final line has an L-shaped union.
            // Its rectangular wrap area must not cover an intervening icon,
            // separator, different background or a neighboring paragraph.
            for y in self.top..self.bottom {
                let mut cursor = self.left;
                for mask in masks.iter().filter(|r| r.top <= y && y < r.bottom) {
                    if (cursor..mask.left).any(|x| differs(*image.get_pixel(x, y), background, 8)) {
                        return None;
                    }
                    cursor = cursor.max(mask.right);
                }
                if (cursor..self.right).any(|x| differs(*image.get_pixel(x, y), background, 8)) {
                    return None;
                }
            }
        }
        Some(SourceInk {
            rect: self,
            background,
            height,
            emphasized: masks.len() == 1 && emphasized,
            line_count: masks.len(),
        })
    }

    fn include_diacritics(&mut self, image: &RgbaImage, limit: u32) {
        // Native OCR sometimes excludes a dot above a lower-case i from
        // the box. Only consider the two rows inside an existing paragraph,
        // with isolated, neutral ink aligned to a stem in that same line.
        let top = self.top.saturating_sub(2).max(limit);
        if top >= self.top {
            return;
        }
        let bg = self.background(image);
        let h = self.bottom - self.top;
        let mut dots = 0;
        for x in self.left..self.right {
            for y in top..self.top {
                let p = *image.get_pixel(x, y);
                if !differs(p, bg, 8) {
                    continue;
                }
                dots += 1;
                let stem = self.top..(self.top + h / 2);
                if dots > h
                    || x - self.left <= 2
                    || self.right - x <= 2
                    || p[3] != 255
                    || p[0].abs_diff(p[1]) > 24
                    || p[1].abs_diff(p[2]) > 24
                    || stem
                        .filter(|&row| differs(*image.get_pixel(x, row), bg, 24))
                        .count()
                        < 2
                {
                    return;
                }
            }
        }
        if dots != 0 {
            self.top = top;
        }
    }

    // A misplaced box can intersect just the tops or bottoms of glyphs.
    // Require several continuing strokes two pixels beyond a horizontal
    // edge. A one-pixel separator or an isolated dot is not enough.
    fn cuts_through_ink(self, image: &RgbaImage, bg: Rgba<u8>) -> bool {
        let limit = (self.right - self.left).div_ceil(12).max(5);
        let crosses = |edge, near, far| {
            let mut outside = 0;
            let mut linked = 0;
            for x in self.left..self.right {
                let ink = *image.get_pixel(x, near);
                if differs(ink, bg, 32) && differs(*image.get_pixel(x, far), bg, 32) {
                    outside += 1;
                    let inside = *image.get_pixel(x, edge);
                    if differs(inside, bg, 32) && !differs(inside, ink, 80) {
                        linked += 1;
                    }
                    if outside >= limit && linked >= 3 {
                        return true;
                    }
                }
            }
            false
        };
        (self.top >= 2 && crosses(self.top, self.top - 1, self.top - 2))
            || (self.bottom + 1 < image.height()
                && crosses(self.bottom - 1, self.bottom, self.bottom + 1))
    }

    fn varied_background(self, image: &RgbaImage, bg: Rgba<u8>) -> bool {
        if self.top > 0 && self.bottom < image.height() {
            let mixed = (self.left..self.right)
                .filter(|&x| {
                    let upper = *image.get_pixel(x, self.top - 1);
                    let lower = *image.get_pixel(x, self.bottom);
                    differs(upper, bg, 12) && differs(lower, bg, 12)
                })
                .count();
            if mixed * 3 > (self.right - self.left) as usize {
                return true;
            }
        }
        // A vertical gradient can have two completely uniform horizontal
        // edges. Consult the side margins even if the crop touches the top.
        if self.left > 0 && self.right < image.width() {
            let mixed = (self.top..self.bottom)
                .filter(|&y| {
                    let left = *image.get_pixel(self.left - 1, y);
                    let right = *image.get_pixel(self.right, y);
                    differs(left, bg, 12) && differs(right, bg, 12) && !differs(left, right, 12)
                })
                .count();
            return mixed * 3 > (self.bottom - self.top) as usize;
        }
        false
    }

    // A hollow monochrome checkbox has little ink, just like an O. Require
    // four straight sides, sharp corners and a gap from the label. Test the
    // actual pixels before erasing any part of this block.
    fn outline_icon(self, band: Self, image: &RgbaImage, background: Rgba<u8>) -> bool {
        let w = self.right - self.left;
        let h = self.bottom - self.top;
        if w.min(h) < 7 || w.abs_diff(h) > h / 5 || w > band.bottom - band.top {
            return false;
        }
        let ink = |x, y| differs(*image.get_pixel(x, y), background, 32);
        if !(self.left..self.right).all(|x| ink(x, self.top) && ink(x, self.bottom - 1))
            || !(self.top..self.bottom).all(|y| ink(self.left, y) && ink(self.right - 1, y))
        {
            return false;
        }
        let gap = (h / 4).max(2);
        let blank = |x| (band.top..band.bottom).all(|y| !ink(x, y));
        (self.left.saturating_sub(gap).max(band.left)..self.left).all(blank)
            && (self.right..(self.right + gap).min(band.right)).all(blank)
            && (self.top + h / 3..self.bottom - h / 3)
                .any(|y| (self.left + w / 3..self.right - w / 3).any(|x| !ink(x, y)))
    }

    fn weight(self, image: &RgbaImage, background: Rgba<u8>, ink_height: f32) -> Option<bool> {
        // Some engines include a colored badge or a solid icon in the
        // text box. Conservatively keep the block intact when a compact
        // dense patch is present. Entire solid text masks are supported.
        let h = self.bottom - self.top;
        let width = self.right - self.left;
        let mut dense = 0;
        let mut peak = 0;
        let mut colored = 0_u32;
        let mut coverage = 0_u32;
        let mut active = 0;
        let mut run: Option<Self> = None;
        for x in self.left..self.right {
            let mut ink = 0;
            let mut top = self.bottom;
            let mut bottom = self.top;
            for y in self.top..self.bottom {
                let p = *image.get_pixel(x, y);
                if p[3] != 255 {
                    // An opaque fill cannot safely reproduce a transparent
                    // layer against the application's actual background.
                    return None;
                }
                if differs(p, background, 32) {
                    ink += 1;
                    top = top.min(y);
                    bottom = y + 1;
                    coverage += u32::from(differs(p, background, 105));
                    let red = i16::from(p[0]) - i16::from(background[0]);
                    let green = i16::from(p[1]) - i16::from(background[1]);
                    let blue = i16::from(p[2]) - i16::from(background[2]);
                    if red.max(green).max(blue) - red.min(green).min(blue) > 70 {
                        colored += 1;
                    }
                }
            }
            if ink > 0 {
                active += 1;
                let column = Self {
                    left: x,
                    right: x + 1,
                    top,
                    bottom,
                };
                run = Some(run.map_or(column, |r| r.union(column)));
            }
            if (ink == 0 || x + 1 == self.right)
                && let Some(component) = run.take()
                && component.outline_icon(self, image, background)
            {
                return None;
            }
            if ink * 5 >= h * 3 {
                dense += 1;
                peak = peak.max(dense);
            } else {
                dense = 0;
            }
        }
        if (colored >= 9 && colored * 8 >= h * h)
            || (peak * 2 >= h && peak >= 6 && peak < width && peak < active)
        {
            return None;
        }
        let density = coverage as f32 / (ink_height * width as f32);
        Some(ink_height >= 15. && (0.30..0.54).contains(&density))
    }
}
