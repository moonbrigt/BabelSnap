//! Keep raw recognition for editing. Separately located words or lines
//! over verified solid swatches can be protected during translation and paint.
use bs_core::{OcrLine, OcrParagraph, OcrQuad, OcrWordPair};
use image::RgbaImage;
use std::collections::HashMap;

pub(super) struct LabelLayout {
    pub lines: Vec<OcrLine>,
    pub protected: Vec<OcrLine>,
}

pub(super) fn separate_icons(
    image: &RgbaImage,
    lines: &[OcrLine],
    paragraphs: &mut Vec<OcrParagraph>,
    words: &[OcrWordPair],
) -> Option<LabelLayout> {
    if words.is_empty() && !lines.iter().any(ambiguous_mark) {
        return None;
    }
    let key = |q: &OcrQuad| (q.points[0].x.to_bits(), q.points[0].y.to_bits());
    let mut candidates = HashMap::new();
    for pair in words {
        if let Some(label) = pair.text.strip_prefix("0 ")
            && let Some(bounds) = OcrQuad::enclosing(&[pair.first, pair.second])
        {
            candidates
                .entry(key(&bounds))
                .and_modify(|v| *v = None)
                .or_insert(Some((pair, bounds, label)));
        }
    }
    // Never resolve duplicated word or line positions by input order.
    let mut seen = std::collections::HashSet::new();
    for line in lines {
        let pos = key(&line.bounds);
        if candidates.contains_key(&pos) && !seen.insert(pos) {
            candidates.remove(&pos);
        }
    }

    let mut adjusted = None;
    for block in paragraphs.iter() {
        if block.lines.end > lines.len() {
            continue;
        }
        for i in block.lines.clone() {
            let line = &lines[i];
            if block.lines.len() == 1
                && !block.verbatim
                && ambiguous_mark(line)
                && let Some(label) = lines.get(i + 1)
                && let Some(bounds) = detached_disc(image, line, label)
            {
                let layout = adjusted.get_or_insert_with(|| LabelLayout::new(lines));
                layout.lines[i].bounds = bounds;
                layout.lines[i].text = "●".into();
                continue;
            }
            let Some(&Some((pair, bounds, label))) = candidates.get(&key(&line.bounds)) else {
                continue;
            };
            if (block.verbatim && !bs_core::image_literal(label))
                || line.bounds != bounds
                || line.text != pair.text
                || !solid_icon(image, pair)
            {
                continue;
            }
            // The original square-button rule applies only to a standalone
            // label. A run of marked clauses may already have been joined.
            if block.lines.len() == 1 {
                if block.text != pair.text {
                    continue;
                }
            } else if label.bytes().all(|b| b.is_ascii_alphabetic()) {
                continue;
            }
            let layout = adjusted.get_or_insert_with(|| LabelLayout::new(lines));
            layout.protected.push(OcrLine {
                text: String::new(),
                bounds: pair.first,
                confidence: None,
            });
            let copy = &mut layout.lines[i];
            copy.bounds = pair.second;
            copy.text = label.to_owned();
        }
    }
    if let Some(layout) = &adjusted {
        *paragraphs = layout.paragraphs(lines);
    }
    adjusted
}

fn ambiguous_mark(line: &OcrLine) -> bool {
    matches!(line.text.trim(), "0" | "O")
}

// A recognizer may place a coloured dot in a box of its own and read
// it as O or 0. Recover the exact ink bounds inside a small padded box.
// Accept only a completely filled disc, including an empty outer border.
fn detached_disc(image: &RgbaImage, mark: &OcrLine, label: &OcrLine) -> Option<OcrQuad> {
    let (x, y, w, h) = mark.bounds.bounding_rect();
    let pad = 6.;
    if mark.bounds.estimated
        || label.bounds.estimated
        || !(10.0..=48.).contains(&w)
        || !(10.0..=48.).contains(&h)
        || !((pad..=f64::from(image.width()) - pad).contains(&x)
            && (pad..=f64::from(image.height()) - pad).contains(&y))
        || x + w + pad > f64::from(image.width())
        || y + h + pad > f64::from(image.height())
        || bs_core::image_literal(&label.text)
        || !valid_body(label.text.trim(), false)
    {
        return None;
    }
    let (l, t) = ((x - pad).floor() as u32, (y - pad).floor() as u32);
    let (r, b) = ((x + w + pad).ceil() as u32, (y + h + pad).ceil() as u32);
    let paper = image.get_pixel(l, t);
    let (mut left, mut top, mut right, mut bottom) = (r, b, l, t);
    for v in t..b {
        for u in l..r {
            if image.get_pixel(u, v) != paper {
                left = left.min(u);
                top = top.min(v);
                right = right.max(u + 1);
                bottom = bottom.max(v + 1);
            }
        }
    }
    let size = right.checked_sub(left)?;
    if left < l + 2
        || top < t + 2
        || right + 2 > r
        || bottom + 2 > b
        || !(10..=48).contains(&size)
        || bottom.checked_sub(top)? != size
        || !solid_pixels(image, left, top, size, false)
    {
        return None;
    }
    let (a, b, d) = (f64::from(left), f64::from(top), f64::from(size));
    let disc = OcrQuad::from_rect(a, b, d, d);
    let size_tolerance = d / 4.;
    if [x - a, y - b, x + w - a - d, y + h - b - d]
        .iter()
        .any(|v| v.abs() > size_tolerance)
        || !aligned_icon(image, &disc, &label.bounds)
    {
        return None;
    }
    OcrQuad::enclosing(&[disc, mark.bounds])
}

fn aligned_icon(image: &RgbaImage, first: &OcrQuad, second: &OcrQuad) -> bool {
    let (x, y, size, height) = first.bounding_rect();
    let (left, top, width, h) = second.bounding_rect();
    let gap = left - x - size;
    !(first.estimated
        || second.estimated
        || size != height
        || !(10.0..=48.0).contains(&size)
        || [x, y, size].iter().any(|v| v.fract() != 0.)
        || x < 2.
        || y < 2.
        || !(0.5..=1.5).contains(&(gap / size))
        || !(0.6..=1.4).contains(&(h / size))
        || (top + h / 2. - y - size / 2.).abs() > size / 4.
        || x + size + 2. > f64::from(image.width())
        || y + size + 2. > f64::from(image.height())
        || ![left, top, width, h].into_iter().all(f64::is_finite)
        || width <= 0.
        || top < 0.
        || left + width > f64::from(image.width())
        || top + h > f64::from(image.height()))
}

fn solid_icon(image: &RgbaImage, pair: &OcrWordPair) -> bool {
    if !aligned_icon(image, &pair.first, &pair.second) {
        return false;
    }
    let (x, y, size, _) = pair.first.bounding_rect();
    let (x, y, size) = (x as u32, y as u32, size as u32);
    let square = image.get_pixel(x, y) == image.get_pixel(x + size / 2, y + size / 2);
    let Some(label) = pair.text.strip_prefix("0 ") else {
        return false;
    };
    valid_body(label, square) && solid_pixels(image, x, y, size, square)
}

fn valid_body(label: &str, square: bool) -> bool {
    if square {
        return (2..=32).contains(&label.len())
            && label.as_bytes()[0].is_ascii_uppercase()
            && label.bytes().all(|b| b.is_ascii_alphabetic());
    }
    // Never strip an address prefix, a leading quantity, or a lone O.
    // An exposed URL or code fragment will be marked verbatim.
    bs_core::image_literal(label)
        || (label.starts_with(char::is_alphabetic)
            && !label.contains(['@', '＠', '|', '｜'])
            && !ambiguous_quantity(label)
            && !label.starts_with("O ")
            && !label.bytes().all(|b| b.is_ascii_alphabetic())
            && label
                .chars()
                .filter(|ch| ch.is_alphabetic())
                .nth(3)
                .is_some())
}

// Keep the existing request when a number may be split or part of
// a case-sensitive identifier. Never join digits or guess a spelling.
fn ambiguous_quantity(text: &str) -> bool {
    if !text.contains(char::is_numeric) {
        return false;
    }
    let mut previous_number = false;
    for token in text.split_whitespace() {
        if previous_number && token.starts_with(char::is_numeric) {
            return true;
        }
        if token.chars().zip(token.chars().skip(1)).any(|(a, b)| {
            a.is_lowercase() && b.is_uppercase()
                || a.is_numeric() && b.is_ascii_alphabetic()
                || a.is_ascii_alphabetic() && b.is_numeric()
        }) {
            return true;
        }
        previous_number = token.ends_with(char::is_numeric);
    }
    false
}

fn solid_pixels(image: &RgbaImage, x: u32, y: u32, size: u32, square: bool) -> bool {
    let background = image.get_pixel(x - 2, y - 2);
    let icon = image.get_pixel(x + size / 2, y + size / 2);
    let [r, g, b, a] = icon.0;
    if a != 255
        || background[3] != 255
        || r.max(g).max(b) - r.min(g).min(b) < 60
        || (0..3).all(|c| icon[c].abs_diff(background[c]) < 70)
    {
        return false;
    }
    // A counter, a hole, a clipped edge or an extra color is ambiguous.
    // Compare squared distances in doubled pixel coordinates so odd and
    // even diameters use the same test without guessing the raster radius.
    let mut outer_ink = 0;
    let mut inner_paper = u32::MAX;
    for v in y - 2..y + size + 2 {
        for u in x - 2..x + size + 2 {
            let pixel = image.get_pixel(u, v);
            let inside = (x..x + size).contains(&u) && (y..y + size).contains(&v);
            if !inside || square {
                if pixel != if inside { icon } else { background } {
                    return false;
                }
                continue;
            }
            let dx = (2 * (u - x) + 1).abs_diff(size);
            let dy = (2 * (v - y) + 1).abs_diff(size);
            let radius = dx * dx + dy * dy;
            if pixel == icon {
                outer_ink = outer_ink.max(radius);
            } else if pixel == background {
                inner_paper = inner_paper.min(radius);
            } else {
                return false;
            }
        }
    }
    square
        || (outer_ink >= (size - 1).pow(2)
            && outer_ink < (size + 1).pow(2)
            && outer_ink < inner_paper)
}

// Native OCR sometimes drops a comma. Require both halves of a
// conditional in addition to the usual CJK length and alignment checks.
fn conditional(first: &str, next: &str) -> bool {
    if first.contains(['，', ',', '就', '則', '则'])
        || next.starts_with("请求")
        || next.starts_with("請求")
    {
        return false;
    }
    ["如果", "若要", "若需", "若不", "假如", "倘若"]
        .iter()
        .any(|s| first.starts_with(s))
        && ["请", "請", "切勿", "务必", "務必", "则", "則"]
            .iter()
            .any(|s| next.starts_with(s))
}

impl LabelLayout {
    fn new(lines: &[OcrLine]) -> Self {
        Self {
            lines: lines.to_vec(),
            protected: Vec::new(),
        }
    }

    fn paragraphs(&self, raw: &[OcrLine]) -> Vec<OcrParagraph> {
        // A second marker always starts an item. Never infer the end
        // of a condition from a non-adjacent instruction.
        bs_core::image_paragraphs_with_breaks(&self.lines, |start, i| {
            let first = &self.lines[start];
            let next = &self.lines[i];
            if next.bounds != raw[i].bounds {
                return true;
            }
            if first.bounds == raw[start].bounds {
                return false;
            }
            let comma = [',', '，', '、'];
            let continuation = first.text.ends_with(comma)
                || if i == start + 1 {
                    conditional(&first.text, &next.text)
                } else {
                    // A conditional may introduce a multi-line instruction.
                    self.lines[i - 1].text.ends_with(comma)
                };
            !continuation
                || matches!(next.text.split_whitespace().next(), Some("0" | "O"))
                || bs_core::starts_with_image_address(&next.text)
        })
    }
}

#[cfg(test)]
mod tests;
