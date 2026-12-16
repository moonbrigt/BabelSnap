use super::*;
use std::borrow::Cow;

mod geometry;
mod wrap;
#[cfg(test)]
use wrap::units;
pub(super) use wrap::{cjk, has_cjk, wrap_cjk};

#[cfg(test)]
mod tests;

pub(super) struct Block<'a> {
    pub lines: &'a [OcrLine],
    pub text: Option<&'a str>,
}

fn visible(text: &str) -> Cow<'_, str> {
    let text = text.trim_matches(|ch: char| ch.is_whitespace() || invisible(ch));
    if text.contains(invisible) {
        Cow::Owned(text.chars().filter(|&ch| !invisible(ch)).collect())
    } else {
        Cow::Borrowed(text)
    }
}

impl Block<'_> {
    fn translation(&self) -> Option<Cow<'_, str>> {
        let text = visible(self.text?);
        if !text.contains(char::is_alphabetic) {
            return None;
        }
        let source: Vec<_> = self.lines.iter().map(|l| visible(&l.text)).collect();
        let unchanged = match source.as_slice() {
            [line] => text == *line || !line.is_empty() && line.chars().all(char::is_numeric),
            lines => {
                text.split_whitespace()
                    .eq(lines.iter().flat_map(|s| s.split_whitespace()))
                    || text.chars().eq(lines.iter().flat_map(|s| s.chars()))
            }
        };
        (!unchanged).then_some(text)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Backdrop {
    FlatFill,
    RoundedCard,
}

struct Style {
    paper: Rgba<u8>,
    ink: Rgba<u8>,
    backdrop: Backdrop,
    height: f32,
    bold: bool,
}

struct Placement<'a> {
    index: usize,
    text: &'a str,
    area: Rect,
    style: Style,
    tier: u32,
    raster: Raster,
}

impl Rect {
    fn style(self, image: &RgbaImage, masks: &[Rect], neighbors: &[Rect]) -> Style {
        let left = self.left.saturating_sub(2);
        let right = (self.right + 2).min(image.width());
        let top = self.top.saturating_sub(2);
        let bottom = (self.bottom + 2).min(image.height());
        let ring = Self {
            left,
            top,
            right,
            bottom,
        };
        let nearby: Vec<_> = neighbors
            .iter()
            .filter_map(|n| n.intersection(ring))
            .collect();
        let mut samples = Vec::new();
        let mut sample = |x, y| {
            if !nearby.iter().any(|n| n.contains(x, y)) {
                let p = *image.get_pixel(x, y);
                if p[3] > 0 {
                    samples.push(p);
                }
            }
        };
        for y in (top..self.top).chain(self.bottom..bottom) {
            for x in left..right {
                sample(x, y);
            }
        }
        for y in self.top..self.bottom {
            for x in (left..self.left).chain(self.right..right) {
                sample(x, y);
            }
        }
        // Touching rows can leave only a few side pixels, or no perimeter.
        if samples.len() < 8 {
            let stride = (self.width() * self.height() / 4096).max(1);
            samples.extend(
                self.pixels()
                    .step_by(stride as usize)
                    .map(|(x, y)| *image.get_pixel(x, y))
                    .filter(|p| p[3] > 0),
            );
        }
        let mut paper = median(&mut samples);
        let variation = samples.iter().filter(|&&p| distance(p, paper) > 10).count();
        let mut complex = variation * 10 > samples.len();
        // The perimeter can belong to the page around a selection or button.
        // Require contrasting glyphs too: a solid ink swatch alone is ambiguous.
        samples.clear();
        for mask in masks.iter().filter_map(|m| self.intersection(*m)) {
            let step = (mask.width() * mask.height()).div_ceil(2048).max(1);
            samples.extend(
                mask.pixels()
                    .step_by(step as usize)
                    .map(|(x, y)| *image.get_pixel(x, y)),
            );
        }
        let fill = median(&mut samples);
        let fill_span = |mask: Rect, y| {
            let mut xs =
                (mask.left..mask.right).filter(|&x| distance(*image.get_pixel(x, y), fill) <= 16);
            let start = xs.next().unwrap_or(mask.right);
            start..xs.next_back().unwrap_or(start)
        };
        let highlighted = distance(fill, paper) >= 38
            && samples
                .iter()
                .filter(|&&p| p[3] >= 128 && distance(p, fill) <= 16)
                .count()
                * 2
                >= samples.len()
            && masks
                .iter()
                .filter_map(|m| self.intersection(*m))
                .any(|mask| {
                    (mask.top..mask.bottom).any(|y| {
                        fill_span(mask, y).any(|x| distance(*image.get_pixel(x, y), fill) >= 38)
                    })
                });
        if highlighted {
            paper = fill;
            complex = false;
        }
        let mut heights = Vec::new();
        let mut strongest_ink = None;
        let mut strokes = 0;
        let level = luminance(paper);
        let mut strongest = 0.;
        for mask in masks.iter().filter_map(|m| self.intersection(*m)) {
            let mut rows = Vec::with_capacity(mask.height() as usize);
            for y in mask.top..mask.bottom {
                let mut count = 0;
                let columns = if highlighted {
                    fill_span(mask, y)
                } else {
                    mask.left..mask.right
                };
                for x in columns {
                    let p = *image.get_pixel(x, y);
                    if p[3] < 128 || distance(p, paper) < 38 {
                        continue;
                    }
                    count += 1;
                    let l = luminance(p);
                    let ratio = (l.max(level) + 0.05) / (l.min(level) + 0.05);
                    if ratio > strongest {
                        strongest = ratio;
                        strongest_ink = Some(p);
                    }
                }
                rows.push(count);
                strokes += count;
                complex |=
                    count * 10 >= mask.width() * 9 && (y == mask.top || y + 1 == mask.bottom);
            }
            let h = mask.height();
            // A lone descender or a speck in the padding is not the cap height.
            let core = if masks.len() == 1 && !complex {
                rows.iter()
                    .max()
                    .copied()
                    .unwrap_or(0)
                    .div_ceil(5)
                    .clamp(1, 4)
            } else {
                // Textures distort row counts. Paragraphs use a median across lines.
                1
            };
            let ink = rows.iter().position(|&n| n >= core).map_or(0, |first| {
                (rows.iter().rposition(|&n| n >= core).unwrap() + 1 - first) as u32
            });
            heights.push(if h <= 10 || ink == 0 {
                h
            } else if highlighted {
                ink
            } else {
                // Do not add the discarded tail back via the OCR height floor.
                let tail = rows.iter().filter(|&&n| n > 0 && n < core).count() as u32;
                ink.max(((h - tail) * 7).div_ceil(10))
            });
        }
        heights.sort_unstable();
        let height = heights
            .get(heights.len() / 2)
            .copied()
            .unwrap_or(self.height()) as f32;
        Style {
            paper,
            ink: foreground(paper, strongest_ink),
            backdrop: if complex {
                Backdrop::RoundedCard
            } else {
                Backdrop::FlatFill
            },
            height,
            bold: height >= 18. && strokes * 4 > self.width() * self.height(),
        }
    }

    fn fill(self, image: &mut RgbaImage, style: &Style, original_right: u32) {
        let radius = (self.height().min(self.width()) as f32 / 4.).min(6.);
        for (x, y) in self.pixels() {
            let pixel = image.get_pixel_mut(x, y);
            if x >= original_right {
                *pixel = style.paper;
                continue;
            }
            let dx = (x - self.left).min(self.right - 1 - x) as f32;
            let dy = (y - self.top).min(self.bottom - 1 - y) as f32;
            // Clear even corner ink. Only background tones can contribute
            // to the antialiased rim inside the original OCR rectangle.
            let amount = match style.backdrop {
                Backdrop::FlatFill if dx.min(dy) == 0. && distance(*pixel, style.paper) <= 8 => {
                    0.75
                }
                Backdrop::RoundedCard
                    if dx < radius && dy < radius && distance(*pixel, style.paper) < 64 =>
                {
                    (radius + 0.5 - (radius - dx - 0.5).hypot(radius - dy - 0.5)).clamp(0., 1.)
                }
                _ => 1.,
            };
            blend(pixel, style.paper, amount);
            // A blended rim may sit under the first or last stroke.
            if amount < 1. && (pixel[3] != 255 || contrast(*pixel, style.ink) < 4.5) {
                *pixel = style.paper;
            }
        }
    }
}

fn distance(a: Rgba<u8>, b: Rgba<u8>) -> u8 {
    (0..3).map(|c| a[c].abs_diff(b[c])).max().unwrap()
}

fn median(samples: &mut [Rgba<u8>]) -> Rgba<u8> {
    let mut paper = Rgba([255; 4]);
    if !samples.is_empty() {
        for c in 0..3 {
            paper[c] = samples
                .select_nth_unstable_by_key(samples.len() / 2, |p| p[c])
                .1[c];
        }
    }
    paper
}

fn contrast(a: Rgba<u8>, b: Rgba<u8>) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn foreground(paper: Rgba<u8>, original: Option<Rgba<u8>>) -> Rgba<u8> {
    let level = luminance(paper);
    let dark = Rgba([26, 26, 26, 255]);
    let light = Rgba([240, 240, 240, 255]);
    let neutral = if level < 0.18 { light } else { dark };
    let mut ink = original.unwrap_or(neutral);
    ink[3] = 255;
    let contrast = |p| contrast(paper, p);
    if contrast(ink) >= 4.5 {
        return ink;
    }
    [neutral, dark, light, Rgba([0, 0, 0, 255]), Rgba([255; 4])]
        .into_iter()
        .find(|&p| contrast(p) >= 4.5)
        .unwrap()
}

// Group by source height without letting intermediate sizes bridge headings
// and body text. A tight member can lower its peers within the same tier.
fn tiers(styles: &[Option<Style>], masks: &[Vec<Rect>]) -> Vec<u32> {
    let mut heights: Vec<_> = styles
        .iter()
        .enumerate()
        .filter_map(|(i, s)| Some((i, s.as_ref()?.height)))
        .collect();
    // Normalize aligned single-line siblings before grouping across the page.
    for (i, h) in &mut heights {
        let [r] = masks[*i].as_slice() else { continue };
        let mut peers = Vec::new();
        for (s, lines) in styles.iter().zip(masks) {
            if let (Some(s), [other]) = (s, lines.as_slice())
                && r.bottom
                    .min(other.bottom)
                    .saturating_sub(r.top.max(other.top))
                    * 4
                    >= r.height().min(other.height()) * 3
                && s.height.max(*h) <= s.height.min(*h) * 1.45
            {
                peers.push(s.height);
            }
        }
        let mid = peers.len() / 2;
        *h = *peers.select_nth_unstable_by(mid, f32::total_cmp).1;
    }
    heights.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut targets = vec![0; styles.len()];
    let mut start = 0;
    while start < heights.len() {
        let mut end = start + 1;
        while end < heights.len() && heights[end].1 <= heights[start].1 * 1.20 {
            end += 1;
        }
        let target = heights[(start + end) / 2].1.clamp(MIN_SIZE, 128.).round() as u32;
        for &(i, _) in &heights[start..end] {
            targets[i] = target;
        }
        start = end;
    }
    targets
}

struct Page<'a> {
    masks: Vec<Vec<Rect>>,
    boxes: Vec<Option<Rect>>,
    text: Vec<Option<Cow<'a, str>>>,
}

impl Page<'_> {
    fn allocate(
        &self,
        active: &[bool],
        reserved: &[Rect],
        stop: &CancellationToken,
    ) -> Result<Vec<Option<Rect>>, DocsError> {
        let mut areas = Vec::with_capacity(active.len());
        for (i, &enabled) in active.iter().enumerate() {
            check_cancel(stop)?;
            areas.push(
                self.boxes[i]
                    .filter(|_| enabled)
                    .and_then(|r| r.exclude(reserved)),
            );
        }
        for i in 0..areas.len() {
            check_cancel(stop)?;
            for j in i + 1..areas.len() {
                if let (Some(a), Some(b)) = (areas[i], areas[j]) {
                    let (a, b) = a.split(b);
                    areas[i] = a.usable().then_some(a);
                    areas[j] = b.usable().then_some(b);
                }
            }
        }
        Ok(areas)
    }

    fn layout(
        &self,
        image: &RgbaImage,
        areas: &[Option<Rect>],
        fonts: &mut [Fonts; 2],
        stop: &CancellationToken,
    ) -> Result<Vec<Placement<'_>>, DocsError> {
        let mut styles = Vec::with_capacity(areas.len());
        for (i, area) in areas.iter().enumerate() {
            check_cancel(stop)?;
            styles.push(area.map(|r| {
                let neighbors = self
                    .masks
                    .iter()
                    .enumerate()
                    .filter(|(j, _)| i != *j)
                    .flat_map(|(_, m)| m.iter().copied())
                    .collect::<Vec<_>>();
                r.style(image, &self.masks[i], &neighbors)
            }));
        }
        let targets = tiers(&styles, &self.masks);
        let mut placements = Vec::new();
        let mut smallest = HashMap::new();
        for (i, style) in styles.into_iter().enumerate() {
            check_cancel(stop)?;
            let (Some(style), Some(area), Some(text)) = (style, areas[i], self.text[i].as_deref())
            else {
                continue;
            };
            let Some(mut area) = area.paragraph_area(image, &self.masks[i], style.paper) else {
                continue;
            };
            let tier = targets[i];
            if style.backdrop == Backdrop::FlatFill {
                let needed = (text.chars().count() as u32)
                    .saturating_mul(tier)
                    .div_ceil(self.masks[i].len() as u32);
                area = area.extend_right(image, style.paper, needed, &self.boxes, i);
            }
            let light = luminance(style.ink) > luminance(style.paper);
            let Some(raster) = Raster::fit(
                text,
                area,
                tier as f32,
                light,
                &mut fonts[usize::from(style.bold)],
                stop,
            )?
            else {
                continue;
            };
            let visible = raster.lines.iter().map(|m| m.height).max().unwrap_or(tier) as f32;
            let min = smallest.entry(tier).or_insert(visible);
            *min = min.min(visible);
            placements.push(Placement {
                index: i,
                text,
                area,
                style,
                tier,
                raster,
            });
        }
        for p in &mut placements {
            let target = (smallest[&p.tier] * 1.10).floor();
            if p.raster.size > MIN_SIZE
                && p.raster.lines.iter().any(|m| m.height as f32 > target)
                && let Some(tighter) = Raster::fit(
                    p.text,
                    p.area,
                    target,
                    luminance(p.style.ink) > luminance(p.style.paper),
                    &mut fonts[usize::from(p.style.bold)],
                    stop,
                )?
            {
                p.raster = tighter;
            }
        }
        Ok(placements)
    }
}

pub(super) fn paint(
    mut image: RgbaImage,
    blocks: &[Block<'_>],
    stop: &CancellationToken,
) -> Result<(RgbaImage, Vec<String>), DocsError> {
    check_cancel(stop)?;
    let masks: Vec<Vec<_>> = blocks
        .iter()
        .map(|b| {
            b.lines
                .iter()
                .filter_map(|line| Rect::for_line(line, &image))
                .collect()
        })
        .collect();
    let boxes: Vec<_> = masks
        .iter()
        .map(|m| m.iter().copied().reduce(Rect::union))
        .collect();
    let text = blocks.iter().map(Block::translation).collect();
    let page = Page { masks, boxes, text };
    let mut active: Vec<_> = blocks
        .iter()
        .enumerate()
        .map(|(i, b)| {
            page.text[i].is_some()
                && !b.lines.iter().any(|l| l.bounds.estimated)
                && page.boxes[i].is_some_and(Rect::usable)
        })
        .collect();
    let mut fonts = [
        Fonts::default(),
        Fonts {
            emphasized: true,
            ..Fonts::default()
        },
    ];

    // Rebuild from pristine rectangles after a loss at ANY stage. Every retry
    // retires at least one block. No pixel changes until the plan is stable.
    let (placements, reserved) = loop {
        let reserved: Vec<_> = page
            .masks
            .iter()
            .zip(&active)
            .filter(|(_, enabled)| !**enabled)
            .flat_map(|(m, _)| m.iter().copied())
            .collect();
        let areas = page.allocate(&active, &reserved, stop)?;
        let placements = page.layout(&image, &areas, &mut fonts, stop)?;
        if placements.len() == active.iter().filter(|&&a| a).count() {
            break (placements, reserved);
        }
        active.fill(false);
        for p in placements {
            active[p.index] = true;
        }
    };
    // Full-text and PDF fallback receive the original, unfiltered translation.
    let omitted = blocks
        .iter()
        .enumerate()
        .filter(|(i, _)| page.text[*i].is_some() && !active[*i])
        .filter_map(|(_, b)| Some(b.text?.trim().to_owned()))
        .collect();

    // Clear unshared ends of unequal rows before drawing any new ink.
    for item in &placements {
        check_cancel(stop)?;
        for &mask in &page.masks[item.index] {
            let protected: Vec<_> = reserved
                .iter()
                .filter_map(|r| r.intersection(mask))
                .collect();
            for (x, y) in mask.pixels() {
                if !item.area.contains(x, y) && !protected.iter().any(|r| r.contains(x, y)) {
                    image.put_pixel(x, y, item.style.paper);
                }
            }
        }
    }
    for item in placements {
        check_cancel(stop)?;
        // A wide estimate reserves room, but only the actual ink can borrow it.
        let mut backdrop = item.area;
        let ink_width = item.raster.lines.iter().map(|l| l.width).max().unwrap_or(0);
        let original_right = page.boxes[item.index].unwrap().right;
        backdrop.right = backdrop
            .right
            .min(original_right.max(backdrop.left + ink_width));
        backdrop.fill(&mut image, &item.style, original_right);
        item.raster.draw(&mut image, item.area, item.style.ink);
    }
    check_cancel(stop)?;
    Ok((image, omitted))
}
