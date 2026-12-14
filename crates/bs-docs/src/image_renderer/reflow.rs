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
        let mut layout = Layout::fit_height(glyphs, area, ratio, height, (height * 0.67).max(9.))?;
        let ink = layout.size * ratio;
        if layout.rows.last()?.end != glyphs.len() {
            return None;
        }
        // Reserve only the space actually needed at the chosen size.
        // Surplus margin must not push a single line away from its source.
        let used = ink.ceil() as u32 + (layout.rows.len() - 1) as u32 * layout.line_step as u32;
        area.bottom = self.rect.bottom.max(area.top + used).min(area.bottom);
        layout.balance_short_tail(glyphs, width);
        if self.line_count > 1 && layout.rows.len() > 1 {
            let space =
                ((area.bottom - area.top) as f32 - ink.ceil()) / (layout.rows.len() - 1) as f32;
            layout.line_step = layout.line_step.max(space.min(ink * 1.45).floor());
        }
        Some((area, layout))
    }
}

const OPEN: &str = "（《【“‘([｛{「『〈〔［";
const CLOSE: &str = "，。！？、；：）》】”’…,.!?;:)]}」』〉〕］｝%％";

fn cjk(ch: char) -> bool {
    matches!(ch, '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}'
        | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}'
        | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{323af}')
}

pub(super) fn has_cjk(text: &[Character]) -> bool {
    text.iter().any(|g| cjk(g.ch))
}

struct Unit {
    start: usize,
    end: usize,
    hard_break: bool,
}

// Common combining blocks, kana voicing marks, variation selectors and emoji
// modifiers. Keep indices in the original glyph slice for measurement and draw.
fn extends_cluster(ch: char) -> bool {
    matches!(ch,
        '\u{0300}'..='\u{036f}' | '\u{0483}'..='\u{0489}'
        | '\u{0591}'..='\u{05bd}' | '\u{05bf}' | '\u{05c1}'..='\u{05c2}'
        | '\u{05c4}'..='\u{05c5}' | '\u{05c7}'
        | '\u{0610}'..='\u{061a}' | '\u{064b}'..='\u{065f}' | '\u{0670}'
        | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}'
        | '\u{200c}' | '\u{20d0}'..='\u{20ff}' | '\u{302a}'..='\u{302f}'
        | '\u{3099}'..='\u{309a}' | '\u{ff9e}'..='\u{ff9f}'
        | '\u{fe00}'..='\u{fe0f}' | '\u{fe20}'..='\u{fe2f}'
        | '\u{1f3fb}'..='\u{1f3ff}' | '\u{e0020}'..='\u{e007f}'
        | '\u{e0100}'..='\u{e01ef}')
}

fn cluster_end(text: &[Character], start: usize) -> usize {
    let mut end = start + 1;
    let regional = |ch| matches!(ch, '\u{1f1e6}'..='\u{1f1ff}');
    if regional(text[start].ch) && text.get(end).is_some_and(|g| regional(g.ch)) {
        end += 1;
    }
    while let Some(g) = text.get(end) {
        if extends_cluster(g.ch) {
            end += 1;
        } else if g.ch == '\u{200d}' {
            // Include the joiner and its following base, never a hard break.
            end += 1;
            if text.get(end).is_some_and(|g| !g.ch.is_whitespace()) {
                end += 1;
            }
        } else {
            break;
        }
    }
    end
}

fn token_end(text: &[Character], start: usize) -> usize {
    let word = |ch: char| !cjk(ch) && (ch.is_alphanumeric() || ch == '_');
    let mut i = cluster_end(text, start);
    if !word(text[start].ch) {
        return i;
    }
    while i < text.len() {
        let ch = text[i].ch;
        if word(ch) {
            i = cluster_end(text, i);
            continue;
        }
        let Some(next) = text.get(i + 1) else { break };
        // Keep contractions, decimals, thousands separators and times intact.
        if matches!(ch, '\'' | '’') && word(next.ch)
            || matches!(ch, '.' | ',' | ':')
                && text[i - 1].ch.is_ascii_digit()
                && next.ch.is_ascii_digit()
        {
            i = cluster_end(text, i + 1);
        } else {
            break;
        }
    }
    i
}

// Leave whitespace in the original slice so it contributes its actual width
// inside a row, but never charge it to either side of a soft break.
fn units(text: &[Character], size: f32, width: f32) -> Vec<Unit> {
    let mut units = Vec::new();
    let mut i = 0;
    while i < text.len() {
        if text[i].ch.is_whitespace() && text[i].ch != '\n' {
            i += 1;
            continue;
        }
        let start = i;
        let end = if text[i].ch == '\n' {
            i
        } else {
            token_end(text, i)
        };
        i = end;
        while i < text.len() && text[i].ch.is_whitespace() && text[i].ch != '\n' {
            i += 1;
        }
        let hard_break = text.get(i).is_some_and(|g| g.ch == '\n');
        i += usize::from(hard_break);
        // Even an over-wide token may only break between complete clusters.
        if end > start + 1 && RowWidth::measure(&text[start..end], size).width() > width {
            let mut cursor = start;
            while cursor < end {
                let next = cluster_end(text, cursor);
                units.push(Unit {
                    start: cursor,
                    end: next,
                    hard_break: hard_break && next == end,
                });
                cursor = next;
            }
        } else {
            units.push(Unit {
                start,
                end,
                hard_break,
            });
        }
    }
    units
}

#[derive(Clone, Copy, Default)]
struct Plan {
    next: usize,
    tail: usize,
    rows: usize,
    forbidden: usize,
    singles: usize,
    cost: f32,
}

impl Plan {
    fn rank(self) -> (usize, usize, usize, f32) {
        (self.forbidden, self.rows, self.singles, self.cost)
    }

    // A better suffix can replace another only if it also fits every budget
    // the other one fits. Equal ranks favor the later first break as before.
    fn consider(self, choices: &mut Vec<Self>) {
        if choices
            .iter()
            .any(|p| p.rows <= self.rows && p.rank() < self.rank())
        {
            return;
        }
        choices.retain(|p| p.rows < self.rows || p.rank() < self.rank());
        choices.push(self);
    }
}

struct Paragraph<'a> {
    text: &'a [Character],
    units: Vec<Unit>,
    width: f32,
    size: f32,
}

impl Paragraph<'_> {
    // Incrementally measure with the same bearings and advances as draw().
    fn candidates(&self, start: usize) -> impl Iterator<Item = (usize, f32)> {
        let mut used = RowWidth::default();
        let mut cursor = self.units[start].start;
        (start..self.units.len()).map_while(move |i| {
            if i > start && self.units[i - 1].hard_break {
                return None;
            }
            for g in &self.text[cursor..self.units[i].end] {
                used.push(g, self.size);
            }
            cursor = self.units[i].end;
            let width = used.width();
            (width <= self.width).then_some((i + 1, width))
        })
    }

    fn range(&self, start: usize, next: usize) -> std::ops::Range<usize> {
        self.units[start].start..self.units[next - 1].end
    }

    // Prefer a clause break over a small width imbalance. Penalize splitting
    // continuous CJK more than a space or a change of script.
    fn boundary(&self, next: usize) -> (bool, f32) {
        let left = &self.units[next - 1];
        if next == self.units.len() || left.hard_break {
            return (false, 0.);
        }
        let right = &self.units[next];
        let a = self.text[left.start..left.end]
            .iter()
            .rev()
            .find(|g| !extends_cluster(g.ch) && g.ch != '\u{200d}')
            .unwrap_or(&self.text[left.start])
            .ch;
        let b = self.text[right.start].ch;
        let forbidden = OPEN.contains(a) || CLOSE.contains(b);
        let penalty = if CLOSE.contains(a) || OPEN.contains(b) {
            0.
        } else if a.is_ascii_digit() && b.is_alphabetic() {
            // Prefer to keep a quantity with its unit when both breaks fit.
            0.08
        } else if left.end < right.start || cjk(a) != cjk(b) {
            0.04
        } else if left.start > 0 && CLOSE.contains(self.text[left.start - 1].ch)
            || self
                .text
                .get(right.end)
                .is_some_and(|g| CLOSE.contains(g.ch))
        {
            // A break one character away from punctuation often splits a short phrase.
            0.32
        } else {
            0.12
        };
        (forbidden, penalty)
    }

    fn balanced(
        &self,
        capacity: usize,
        boundaries: &[(bool, f32)],
        allow_single: bool,
        allow_forbidden: bool,
    ) -> Option<Vec<std::ops::Range<usize>>> {
        let n = self.units.len();
        // Each suffix has one plan in the strict passes. When punctuation is
        // unavoidable, keep shorter alternatives for prefixes that need room.
        let mut plans = Vec::with_capacity(n + 1);
        plans.push(Plan::default());
        let mut suffixes = vec![0..1; n + 1];
        let mut choices = Vec::new();
        for start in (0..n).rev() {
            for (next, used) in self.candidates(start) {
                let (forbidden, penalty) = boundaries[next - 1];
                let single = next == start + 1
                    && cjk(self.text[self.units[start].start].ch)
                    && !(self.units[start].hard_break
                        && (start == 0 || self.units[start - 1].hard_break));
                if forbidden && !allow_forbidden || single && !allow_single {
                    continue;
                }
                let cost = ((self.width - used) / self.width).powi(2) + penalty;
                for tail in suffixes[next].clone() {
                    let suffix = plans[tail];
                    if suffix.rows >= capacity {
                        continue;
                    }
                    Plan {
                        next,
                        tail,
                        rows: suffix.rows + 1,
                        forbidden: suffix.forbidden + usize::from(forbidden),
                        singles: suffix.singles + usize::from(single),
                        cost: suffix.cost + cost,
                    }
                    .consider(&mut choices);
                }
            }
            suffixes[start] = plans.len()..plans.len() + choices.len();
            plans.append(&mut choices);
        }
        // For any given violation count only the best plan survives.
        let mut plan = plans[suffixes[0].clone()]
            .iter()
            .min_by_key(|p| p.forbidden)?;
        let mut rows = Vec::with_capacity(plan.rows);
        let mut start = 0;
        while start < n {
            rows.push(self.range(start, plan.next));
            start = plan.next;
            plan = &plans[plan.tail];
        }
        Some(rows)
    }
}

pub(super) fn wrap_cjk(
    text: &[Character],
    width: f32,
    size: f32,
    capacity: usize,
) -> (Vec<std::ops::Range<usize>>, bool) {
    let paragraph = Paragraph {
        text,
        units: units(text, size, width),
        width,
        size,
    };
    // Font fitting calls this repeatedly. Reject impossible sizes in one pass
    // and preserve the partial row count used to probe vertical expansion.
    let mut rows = Vec::new();
    let mut start = 0;
    while start < paragraph.units.len() {
        if rows.len() == capacity {
            return (rows, false);
        }
        let Some((next, _)) = paragraph.candidates(start).last() else {
            return (rows, false);
        };
        rows.push(paragraph.range(start, next));
        start = next;
    }
    if rows.len() > 1 && width > 0. {
        // Relax typography only when the available rows cannot accommodate it.
        // Even a one-glyph box must progress without reducing the selected size.
        let boundaries: Vec<_> = (1..=paragraph.units.len())
            .map(|next| paragraph.boundary(next))
            .collect();
        for (single, forbidden) in [(false, false), (true, false), (true, true)] {
            if let Some(balanced) = paragraph.balanced(capacity, &boundaries, single, forbidden) {
                return (balanced, true);
            }
        }
    }
    (rows, true)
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
