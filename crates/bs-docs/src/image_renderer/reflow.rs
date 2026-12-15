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
            if (text == line.text && text.contains(char::is_alphanumeric))
            || (!line.text.trim().is_empty() && line.text.trim().chars().all(char::is_numeric)))
    }
}

// Keep the clipped mask for collision detection, but never use it as
// permission to erase the visible part of an out-of-frame recognition.
// A punctuation-only guess can also stand for an entire unreadable line.
fn paintable(line: &OcrLine, image: &RgbaImage) -> bool {
    !line.bounds.estimated
        // Each segment needs real prose. Whitespace and format controls
        // (including a leading zero-width space) cannot legitimize a dot.
        && line.text.split('•').all(|part| part.contains(char::is_alphanumeric))
        && !bs_core::starts_with_image_address(&line.text)
        && !line
            .text
            .contains(['●', '○', '◉', '■', '□', '☐', '☑', '☒', '✓', '✔'])
        && line.bounds.points.iter().all(|p| {
            (0.0..=f64::from(image.width())).contains(&p.x)
                && (0.0..=f64::from(image.height())).contains(&p.y)
        })
}

struct Placement {
    index: usize,
    area: Rect,
    glyphs: Vec<Character>,
    raster: Raster,
    height: f32,
    source: SourceInk,
    tier: (u32, bool, bool),
}

impl Placement {
    // Reclaim a failed neighbor's half of a provisional split. Rebuild
    // the masks from the original lines, including any recovered dots.
    fn exclude(
        &mut self,
        other: Rect,
        image: &RgbaImage,
        lines: &[OcrLine],
        masks: &mut Vec<Rect>,
    ) -> Option<()> {
        if !self.area.intersects(other) {
            return Some(());
        }
        let mut rect = self.source.rect;
        let mut limit = self.area;
        if rect.top < other.top {
            rect.bottom = rect.bottom.min(other.top);
            limit.bottom = other.top;
        } else {
            rect.top = other.bottom;
            limit.top = other.bottom;
        }
        if rect.top >= rect.bottom {
            return None;
        }
        masks.clear();
        masks.extend(lines.iter().filter_map(|line| Rect::for_line(line, image)));
        self.source = rect.prepare(image, masks)?;
        (self.area, self.raster, self.height) =
            self.source.fit(&self.glyphs, self.height, limit)?;
        Some(())
    }
}

// Sorted runs make the result independent of reading order and columns.
// Bound the full span as well as the distance to the median: an intermediate
// height must not bridge body text and headings. Prefer the upper median.
fn font_tiers(sources: &[Option<SourceInk>]) -> Vec<f32> {
    let mut heights: Vec<_> = sources
        .iter()
        .enumerate()
        .filter_map(|(i, source)| Some((i, source.as_ref()?.height)))
        .collect();
    heights.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut targets = vec![0.; sources.len()];
    let mut start = 0;
    while start < heights.len() {
        let mut end = start + 1;
        while end < heights.len()
            && heights[end].1 <= heights[start].1 * 1.25
            && heights[end].1 <= heights[(start + end) / 2].1 * 1.22
        {
            end += 1;
        }
        let target = heights[(start + end) / 2].1.clamp(8., 128.).round();
        for &(index, _) in &heights[start..end] {
            targets[index] = target;
        }
        start = end;
    }
    targets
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
    // A verbatim, unchanged or otherwise unpaintable neighbor must retain
    // its entire reservation, even if its edge looks almost blank.
    let eligible: Vec<_> = blocks
        .iter()
        .zip(&masks)
        .map(|(block, masks)| {
            block
                .text
                .is_some_and(|text| text.contains(char::is_alphanumeric))
                && !block.unchanged()
                && block.lines.iter().all(|line| paintable(line, &image))
                && masks.len() == block.lines.len()
        })
        .collect();
    // A split is provisional until both translations have a complete
    // raster. Record which placements depend on each neighbor succeeding.
    let mut dependents = vec![Vec::new(); blocks.len()];
    let mut sources = Vec::with_capacity(blocks.len());
    for index in 0..blocks.len() {
        check_cancel(stop)?;
        let source = boxes[index].and_then(|mut rect| {
            if !eligible[index] {
                return None;
            }
            for (i, other) in boxes.iter().enumerate() {
                if i != index
                    && let Some(other) = other
                    && rect.intersects(*other)
                {
                    if let Some(trimmed) = rect.trim_empty_edge(*other, &image) {
                        rect = trimmed;
                    } else if eligible[i] {
                        rect = rect.split_faint_overlap(*other, &image)?;
                        dependents[i].push(index);
                    } else {
                        return None;
                    }
                }
            }
            rect.prepare(&image, &mut masks[index])
        });
        sources.push(source);
    }
    let targets = font_tiers(&sources);
    let originals = boxes.clone();
    let mut fonts = Fonts::default();
    let mut bold = Fonts {
        emphasized: true,
        ..Fonts::default()
    };
    let mut work: Vec<Option<Placement>> = (0..blocks.len()).map(|_| None).collect();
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
        let latin_to_cjk = has_cjk(&glyphs)
            && block
                .lines
                .iter()
                .any(|l| l.text.contains(|c: char| c.is_ascii_alphabetic()))
            && !block.lines.iter().any(|l| l.text.contains(cjk));
        let target = source.preferred(targets[index], latin_to_cjk);
        let available = source.available(&image, &glyphs, target, &boxes, index);
        let Some((area, raster, height)) = source.fit(&glyphs, target, available) else {
            omitted[index] = true;
            continue;
        };
        // Keep the original reserved as well until all splits are final.
        boxes[index] = originals[index].map(|r| r.union(area));
        work[index] = Some(Placement {
            index,
            area,
            glyphs,
            raster,
            height,
            source,
            tier: source.tier_key(targets[index], latin_to_cjk),
        });
    }
    // A failed refit may invalidate another split. Each block can fail
    // only once, even when a paragraph has neighbors on both sides.
    let mut failed: Vec<_> = (0..blocks.len()).filter(|&i| omitted[i]).collect();
    while let Some(i) = failed.pop() {
        check_cancel(stop)?;
        let Some(other) = originals[i] else { continue };
        for &j in &dependents[i] {
            if let Some(item) = &mut work[j]
                && item
                    .exclude(other, &image, blocks[j].lines, &mut masks[j])
                    .is_none()
            {
                work[j] = None;
                omitted[j] = true;
                failed.push(j);
            }
        }
    }
    boxes = originals;
    let mut smallest = HashMap::new();
    for item in work.iter().flatten() {
        boxes[item.index] = Some(item.area);
        let minimum = smallest.entry(item.tier).or_insert(item.height);
        *minimum = minimum.min(item.height);
    }
    // Re-fit larger siblings within their reserved space. Never discard
    // a successful placement if a new line break proves less favorable.
    for item in work.iter_mut().flatten() {
        check_cancel(stop)?;
        let i = item.index;
        let smallest = smallest[&item.tier];
        if item.height > smallest * 1.10 {
            let target = (smallest * 1.08).floor().max(smallest);
            if let Some((area, raster, _)) = item.source.fit(&item.glyphs, target, item.area) {
                item.area = area;
                item.raster = raster;
                boxes[i] = Some(area);
            }
        }
    }
    for Placement {
        index,
        area,
        raster,
        source,
        ..
    } in work.into_iter().flatten()
    {
        check_cancel(stop)?;
        let card = (source.backdrop == Backdrop::RoundedCard)
            .then(|| area.padded(&image, &boxes, index, source.background));
        // Always clear the source masks first. An antialiased corner may lie
        // inside a mask when padding is blocked by the frame or a neighbor.
        for mask in &masks[index] {
            for y in mask.top..mask.bottom {
                for x in mask.left..mask.right {
                    image.put_pixel(x, y, source.background);
                }
            }
        }
        if let Some(card) = card {
            boxes[index] = Some(card);
            card.draw_card(&mut image, source.background);
        }
        raster.draw(&mut image, area, source.background);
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
    fn preferred(self, tier: f32, latin_to_cjk: bool) -> f32 {
        // A Latin line includes both ascenders and descenders. In small
        // print or tight leading a full-height ideograph looks oversized.
        let pitch = (self.rect.bottom - self.rect.top) as f32 / self.line_count as f32;
        let tight = self.line_count > 1 && pitch <= tier * 1.2;
        if (tier <= 14. || tight) && latin_to_cjk {
            let compact = (tier * 0.86).round().max(10.).min(tier);
            if tight {
                compact.min((pitch / 1.08).floor())
            } else {
                compact
            }
        } else {
            tier
        }
    }

    fn minimum(self) -> f32 {
        // A taller peer may raise the preferred size, never this label's floor.
        let floor = if self.height <= 11. { 6.5 } else { 8. };
        (self.height.min(128.) * 0.67).max(floor)
    }

    fn tier_key(self, target: f32, latin_to_cjk: bool) -> (u32, bool, bool) {
        let compact = ((self.rect.right - self.rect.left) as f32) < target * 4.;
        (target as u32, compact, latin_to_cjk)
    }

    // Raster rounding depends on the actual baseline and pen position.
    // Retry the whole layout before erasing or reserving a single pixel.
    fn fit(
        self,
        glyphs: &[Character],
        target: f32,
        available: Rect,
    ) -> Option<(Rect, Raster, f32)> {
        if glyphs.iter().any(|g| {
            !g.ch.is_whitespace() && g.outline.is_none() && BASIC_FONTS.get(g.ch).is_none()
        }) {
            return None;
        }
        let ratio = Layout::ink_ratio(glyphs);
        let minimum = self.minimum();
        let mut preferred = target.max(minimum);
        loop {
            let (area, layout) = self.place(glyphs, preferred, minimum, available)?;
            let height = layout.size * ratio;
            if let Some(raster) = layout.rasterize(glyphs, area) {
                return Some((area, raster, height));
            }
            if height <= minimum || preferred <= minimum {
                return None;
            }
            preferred = (height - 1.).max(minimum);
        }
    }

    fn available(
        self,
        image: &RgbaImage,
        glyphs: &[Character],
        preferred: f32,
        boxes: &[Option<Rect>],
        index: usize,
    ) -> Rect {
        let ratio = Layout::ink_ratio(glyphs);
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
        if width < needed as f32
            || glyphs.iter().any(|g| g.ch == '\n')
            || preferred > (area.bottom - area.top) as f32
        {
            let (rows, _) =
                Layout::wrap(glyphs, width, preferred / ratio, self.line_count.max(4) + 2);
            area = area.extend_down(
                image,
                self.background,
                preferred,
                rows.len().max(1),
                boxes,
                index,
            );
        }
        area
    }

    fn place(
        self,
        glyphs: &[Character],
        height: f32,
        minimum: f32,
        mut area: Rect,
    ) -> Option<(Rect, Layout)> {
        let ratio = Layout::ink_ratio(glyphs);
        let width = (area.right - area.left) as f32;
        let mut layout = Layout::fit_height(glyphs, area, ratio, height, minimum, self.line_count)?;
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

// One bit per pixel, allocated only for lines with colored ink. Flood
// through diagonal contacts too, so an open arc is still one component.
#[derive(Default)]
struct ColoredInk {
    bits: Vec<u64>,
}

impl ColoredInk {
    fn insert(&mut self, i: usize) {
        if self.bits.len() <= i / 64 {
            self.bits.resize(i / 64 + 1, 0);
        }
        self.bits[i / 64] |= 1 << (i % 64);
    }

    fn take(&mut self, i: usize) -> bool {
        let Some(word) = self.bits.get_mut(i / 64) else {
            return false;
        };
        let bit = 1 << (i % 64);
        let present = *word & bit != 0;
        *word &= !bit;
        present
    }

    fn has_icon(mut self, width: usize, height: usize) -> bool {
        let mut stack = Vec::new();
        for word in 0..self.bits.len() {
            while self.bits[word] != 0 {
                let first = word * 64 + self.bits[word].trailing_zeros() as usize;
                self.take(first);
                stack.push(first);
                let (mut left, mut right, mut top, mut bottom) = (width, 0, height, 0);
                let mut area = 0;
                while let Some(i) = stack.pop() {
                    let (x, y) = (i % width, i / width);
                    area += 1;
                    left = left.min(x);
                    right = right.max(x + 1);
                    top = top.min(y);
                    bottom = bottom.max(y + 1);
                    for v in y.saturating_sub(1)..=(y + 1).min(height - 1) {
                        for u in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                            if self.take(v * width + u) {
                                stack.push(v * width + u);
                            }
                        }
                    }
                }
                // Tall letters and joined words can have considerable area
                // too. Require a compact component at the line's scale.
                let (w, h) = (right - left, bottom - top);
                if area >= 50 && area * 8 >= height * height && w.min(h) * 5 >= w.max(h) * 4 {
                    return true;
                }
            }
        }
        false
    }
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

    fn blank_pixel(self, image: &RgbaImage, x: u32, y: u32, bg: Rgba<u8>) -> bool {
        let p = *image.get_pixel(x, y);
        if p == bg {
            return true;
        }
        if p[3] != 255 || differs(p, bg, 8) {
            return false;
        }
        // A faint pixel next to stronger ink may be an antialiased tail.
        let xs = x.saturating_sub(1).max(self.left)..=(x + 1).min(self.right - 1);
        let mut ys = y.saturating_sub(1).max(self.top)..=(y + 1).min(self.bottom - 1);
        ys.all(|v| xs.clone().all(|u| !differs(*image.get_pixel(u, v), bg, 8)))
    }

    fn trim_empty_edge(self, other: Self, image: &RgbaImage) -> Option<Self> {
        // Adjacent OCR bounds can overlap by a couple of pixels. Only
        // discard a narrow, uniformly blank strip, never source ink.
        let background = self.background(image);
        let limit = ((self.bottom - self.top) / 3).clamp(1, 6);
        let blank = |mut xs: std::ops::Range<u32>, ys: std::ops::Range<u32>| {
            xs.all(|x| {
                ys.clone()
                    .all(|y| self.blank_pixel(image, x, y, background))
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

    fn split_faint_overlap(mut self, other: Self, image: &RgbaImage) -> Option<Self> {
        let top = self.top.max(other.top);
        let bottom = self.bottom.min(other.bottom);
        let overlap = bottom.checked_sub(top)?;
        if overlap == 0
            || overlap > 8
            || overlap * 3 > (self.bottom - self.top).min(other.bottom - other.top)
        {
            return None;
        }
        // Only share opaque paper with antialiasing below the ink threshold.
        // Both parties must agree. Outside the common width there is no
        // other mask to clear even a faint tail after the split.
        let shared = self.left.max(other.left)..self.right.min(other.right);
        if shared.is_empty() {
            return None;
        }
        for band in [self, other] {
            let bg = band.background(image);
            for y in top..bottom {
                for x in band.left..band.right {
                    let p = *image.get_pixel(x, y);
                    let tolerance = if shared.contains(&x) { 32 } else { 8 };
                    if p[3] != 255 || differs(p, bg, tolerance) {
                        return None;
                    }
                }
            }
        }
        if self.top < other.top {
            self.bottom = u32::midpoint(top, bottom);
        } else {
            self.top = u32::midpoint(top, bottom);
        }
        Some(self)
    }

    fn prepare(self, image: &RgbaImage, masks: &mut Vec<Self>) -> Option<SourceInk> {
        let mut previous = None;
        let mut dots = Vec::new();
        for mask in &mut *masks {
            mask.left = mask.left.max(self.left);
            mask.top = mask.top.max(self.top);
            mask.right = mask.right.min(self.right);
            mask.bottom = mask.bottom.min(self.bottom);
            if mask.left >= mask.right || mask.top >= mask.bottom {
                return None;
            }
            if let Some(prev) = previous {
                mask.include_diacritics(image, self.top, prev, &mut dots);
            }
            previous = Some(*mask);
        }
        let mut source = self.source(image, masks)?;
        // Detached marks are part of the erasure, never extra text rows.
        if !dots.is_empty() {
            masks.extend(dots);
            masks.sort_by_key(|mask| mask.left);
        }
        if masks.len() > 1 && self.gap_variation(image, masks, source.background)? {
            source.backdrop = Backdrop::RoundedCard;
        }
        Some(source)
    }

    fn source(self, image: &RgbaImage, masks: &[Self]) -> Option<SourceInk> {
        let background = self.background(image);
        let mut height = 0_f32;
        let mut emphasized = false;
        let mut card = false;
        for mask in masks {
            let local = mask.background(image);
            let varied = mask.varied_background(image, local);
            if mask.cuts_through_ink(image, local) {
                return None;
            }
            card |= differs(background, local, 8) || varied;
            let ink = mask.source_ink_height(image, local);
            emphasized |= mask.weight(image, local, ink, varied)?;
            height = height.max(ink);
        }
        Some(SourceInk {
            rect: self,
            background,
            height,
            emphasized: masks.len() == 1 && emphasized,
            line_count: masks.len(),
            backdrop: if card {
                Backdrop::RoundedCard
            } else {
                Backdrop::FlatFill
            },
        })
    }

    // A rule or changing paper in the L-shaped gap calls for a card.
    // An isolated high-contrast component may be an icon or a detached
    // dot. Keep it intact, including in the short line's right margin.
    fn gap_variation(self, image: &RgbaImage, masks: &[Self], bg: Rgba<u8>) -> Option<bool> {
        let mut varied = false;
        // Each column remembers the next expected gap row and the depth
        // of its continuous ink. A masked row breaks the sequence even if
        // a glyph above it has exactly the same color as an underline.
        let mut columns = vec![(0, 0); (self.right - self.left) as usize];
        for y in self.top..self.bottom {
            let mut cursor = self.left;
            for (left, right) in masks
                .iter()
                .filter(|r| r.top <= y && y < r.bottom)
                .map(|r| (r.left, r.right))
                .chain([(self.right, self.right)])
            {
                let mut run = 0;
                let mut previous_depth = 0;
                for x in cursor..left {
                    let p = *image.get_pixel(x, y);
                    if p[3] != 255 {
                        return None;
                    }
                    varied |= differs(p, bg, 8);
                    let (next, depth) = &mut columns[(x - self.left) as usize];
                    if differs(p, bg, 48)
                        && !(self.on_gradient(image, x, y, p)
                            && self.balanced_paper(image, x, y, bg))
                    {
                        *depth = if *depth > 0
                            && *next == y
                            && !differs(p, *image.get_pixel(x, y - 1), 16)
                        {
                            *depth + 1
                        } else {
                            1
                        };
                        *next = y + 1;
                    } else {
                        *depth = 0;
                    }
                    // Two adjacent columns at least three rows deep are
                    // a graphic, regardless of its total width.
                    if *depth >= 3 && previous_depth >= 3 {
                        return None;
                    }
                    previous_depth = *depth;
                    if *depth >= 2 {
                        run += 1;
                    }
                    if *depth < 2 || x + 1 == left {
                        // Keep detached dots, but allow long 2px rules.
                        if (2..=4).contains(&run) {
                            return None;
                        }
                        run = 0;
                    }
                }
                cursor = cursor.max(right);
            }
        }
        Some(varied)
    }

    // A matching edge alone could be a solid avatar that straddles the
    // mask. For a smooth gradient, opposite samples about the original
    // rectangle's center should also average to the local paper color.
    fn balanced_paper(self, image: &RgbaImage, x: u32, y: u32, bg: Rgba<u8>) -> bool {
        let p = *image.get_pixel(x, y);
        let Some(mx) = (self.left + self.right - 1).checked_sub(x) else {
            return false;
        };
        let Some(my) = (self.top + self.bottom - 1).checked_sub(y) else {
            return false;
        };
        let Some(other) = image.get_pixel_checked(mx, my) else {
            return false;
        };
        other[3] == 255 && (0..3).all(|c| u8::midpoint(p[c], other[c]).abs_diff(bg[c]) <= 8)
    }

    fn padding_pixel(self, image: &RgbaImage, x: u32, y: u32, bg: Rgba<u8>) -> bool {
        let p = *image.get_pixel(x, y);
        if p[3] != 255 {
            return false;
        }
        if !differs(p, bg, 12) {
            return true;
        }
        if !self.balanced_paper(image, x, y, bg) {
            return false;
        }
        // Require a smooth transition from the border, allowing for a
        // one-pixel rule that ends just inside the original rectangle.
        let u = x.clamp(self.left, self.right - 1);
        let v = y.clamp(self.top, self.bottom - 1);
        let matches = |u, v| !differs(p, *image.get_pixel(u, v), 8);
        matches(u, v) || (x != u && matches(u, self.top)) || (y != v && matches(self.left, v))
    }

    fn padded(self, image: &RgbaImage, boxes: &[Option<Self>], index: usize, bg: Rgba<u8>) -> Self {
        // Grow each edge independently. Only borrow opaque paper or a
        // continuation of the local gradient, never a neighboring mark.
        let mut area = self;
        for _ in 0..3 {
            for side in 0..4 {
                let mut next = area;
                let strip = match side {
                    0 if area.left > 0 => {
                        next.left -= 1;
                        Self {
                            right: area.left,
                            ..next
                        }
                    }
                    1 if area.right < image.width() => {
                        next.right += 1;
                        Self {
                            left: area.right,
                            ..next
                        }
                    }
                    2 if area.top > 0 => {
                        next.top -= 1;
                        Self {
                            bottom: area.top,
                            ..next
                        }
                    }
                    3 if area.bottom < image.height() => {
                        next.bottom += 1;
                        Self {
                            top: area.bottom,
                            ..next
                        }
                    }
                    _ => continue,
                };
                if boxes
                    .iter()
                    .enumerate()
                    .any(|(i, b)| i != index && b.is_some_and(|b| b.intersects(strip)))
                {
                    continue;
                }
                let clean = (strip.left..strip.right).all(|x| {
                    (strip.top..strip.bottom).all(|y| self.padding_pixel(image, x, y, bg))
                });
                if clean {
                    area = next;
                }
            }
        }
        area
    }

    fn draw_card(self, image: &mut RgbaImage, bg: Rgba<u8>) {
        let radius = 5_f32.min((self.bottom - self.top).min(self.right - self.left) as f32 / 2.);
        let border = if luminance(bg) > 0.18 { -14. } else { 18. };
        for y in self.top..self.bottom {
            let dy = (y - self.top).min(self.bottom - 1 - y) as f32 + 0.5;
            for x in self.left..self.right {
                let dx = (x - self.left).min(self.right - 1 - x) as f32 + 0.5;
                let distance = radius - (radius - dx).max(0.).hypot((radius - dy).max(0.));
                let coverage = (distance + 0.5).clamp(0., 1.);
                let edge = (1.5 - distance).clamp(0., 1.) * border;
                let pixel = image.get_pixel_mut(x, y);
                for c in 0..3 {
                    let fill = (f32::from(bg[c]) + edge).clamp(0., 255.);
                    pixel[c] =
                        (f32::from(pixel[c]) * (1. - coverage) + fill * coverage).round() as u8;
                }
            }
        }
    }

    fn include_diacritics(
        &mut self,
        image: &RgbaImage,
        limit: u32,
        previous: Self,
        extra: &mut Vec<Self>,
    ) {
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
        let mut left = self.right;
        let mut right = self.left;
        for x in self.left..self.right {
            let start = if (previous.left..previous.right).contains(&x) {
                top.max(previous.bottom)
            } else {
                top
            };
            for y in start..self.top {
                let p = *image.get_pixel(x, y);
                if !differs(p, bg, 8) {
                    continue;
                }
                dots += 1;
                left = left.min(x);
                right = right.max(x + 1);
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
            if top < previous.bottom {
                // Extending the entire line would include descenders from
                // its neighbor in this line's measured height.
                extra.push(Self {
                    left,
                    right,
                    top,
                    bottom: self.top,
                });
            } else {
                self.top = top;
            }
        }
    }

    // Only reject genuinely displaced text. Gradients and borders form
    // continuous bands, not several distinct stems extending past the mask.
    fn cuts_through_ink(self, image: &RgbaImage, bg: Rgba<u8>) -> bool {
        let crosses = |edge, near, far| {
            let mut stems = 0;
            let mut linked = false;
            for x in self.left..self.right {
                let first = *image.get_pixel(x, near);
                let second = *image.get_pixel(x, far);
                // Count distinct runs in the two outside rows. A single
                // continuous underline may touch many separate stems.
                if !differs(first, bg, 48) || !differs(second, bg, 48) {
                    linked = false;
                    continue;
                }
                let ink = *image.get_pixel(x, edge);
                if !linked
                    && differs(ink, bg, 48)
                    && !differs(first, ink, 32)
                    && !differs(second, ink, 32)
                {
                    stems += 1;
                    linked = true;
                }
            }
            stems >= 3
        };
        (self.top >= 2 && crosses(self.top, self.top - 1, self.top - 2))
            || (self.bottom + 1 < image.height()
                && crosses(self.bottom - 1, self.bottom, self.bottom + 1))
    }

    fn varied_background(self, image: &RgbaImage, bg: Rgba<u8>) -> bool {
        let xs = self.left..self.right;
        let ys = self.top..self.bottom;
        let mixed = |x, y| differs(*image.get_pixel(x, y), bg, 8);
        // A rule may sit just inside the OCR bounds. Distinguish it
        // from a solid mask by looking for paper two pixels inward.
        if ys.len() > 4
            && [(self.top, self.top + 2), (self.bottom - 1, self.bottom - 3)]
                .into_iter()
                .any(|(edge, inner)| {
                    xs.clone()
                        .filter(|&x| mixed(x, edge) && !mixed(x, inner))
                        .count()
                        * 2
                        > xs.len()
                })
        {
            return true;
        }
        [
            self.top.checked_sub(1),
            (self.bottom < image.height()).then_some(self.bottom),
        ]
        .into_iter()
        .flatten()
        .any(|y| xs.clone().filter(|&x| mixed(x, y)).count() * 5 > xs.len())
            // A uniformly colored neighbor on just one side is often
            // an avatar. Look for variation on both margins instead.
            || (self.left > 0 && self.right < image.width()
                && ys.clone().filter(|&y| mixed(self.left-1,y) && mixed(self.right,y)).count()*5 > ys.len())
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

    // On a nonuniform surface compare against the local paper along
    // both axes so a dark end of a gradient does not look like a badge.
    fn on_gradient(self, image: &RgbaImage, x: u32, y: u32, p: Rgba<u8>) -> bool {
        let matches = |x, y| !differs(p, *image.get_pixel(x, y), 16);
        (self.left > 0 && matches(self.left - 1, y))
            || (self.right < image.width() && matches(self.right, y))
            || (self.top > 0 && matches(x, self.top - 1))
            || (self.bottom < image.height() && matches(x, self.bottom))
    }

    fn weight(
        self,
        image: &RgbaImage,
        background: Rgba<u8>,
        ink_height: f32,
        varied: bool,
    ) -> Option<bool> {
        // Some engines include a colored badge or a solid icon in the
        // text box. Conservatively keep the block intact when a compact
        // dense patch is present. Entire solid text masks are supported.
        let h = self.bottom - self.top;
        let width = self.right - self.left;
        let mut dense = 0;
        let mut peak = 0;
        let mut colored_run = 0;
        let mut colored_area = 0_u32;
        let mut colored = ColoredInk::default();
        let mut coverage = 0_u32;
        let mut active = 0;
        let mut run: Option<Self> = None;
        for x in self.left..self.right {
            let mut ink = 0;
            let mut color_start = self.top;
            let mut color_depth = 0;
            let mut top = self.bottom;
            let mut bottom = self.top;
            for y in self.top..self.bottom {
                let p = *image.get_pixel(x, y);
                if p[3] != 255 {
                    // An opaque fill cannot safely reproduce a transparent
                    // layer against the application's actual background.
                    return None;
                }
                if varied && self.on_gradient(image, x, y, p) {
                    color_start = y + 1;
                    continue;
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
                        colored.insert(((y - self.top) * width + x - self.left) as usize);
                        color_depth = color_depth.max(y + 1 - color_start);
                        continue;
                    }
                }
                color_start = y + 1;
            }
            // Measure each dense patch independently. Summing across
            // separate letters turns colored words into a single badge.
            if color_depth >= 3 {
                colored_run += 1;
                colored_area += color_depth;
                if colored_run >= 3 && colored_area * 8 >= h * h {
                    return None;
                }
            } else {
                colored_run = 0;
                colored_area = 0;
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
        if (peak * 2 >= h && peak >= 6 && peak < width && peak < active)
            || colored.has_icon(width as usize, h as usize)
        {
            return None;
        }
        let density = coverage as f32 / (ink_height * width as f32);
        Some(ink_height >= 15. && (0.30..0.54).contains(&density))
    }
}
