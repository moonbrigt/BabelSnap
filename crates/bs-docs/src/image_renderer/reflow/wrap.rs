use super::*;

const MAX_BALANCED_UNITS: usize = 512;
const MAX_BACKTRACK: usize = 8;
const OPEN: &str = "（《【“‘([｛{「『〈〔［〖〘〚〝｢﹙﹛﹝︵︷︹︻︽︿﹁﹃﹇«‹";
const CLOSE: &str = "，。．！？、；：）》】”’…,.!?;:)]}」』〉〕］｝%％〗〙〛〞〟｣｡､・･‥‼⁇⁈⁉﹐﹑﹒﹔﹕﹖﹗﹚﹜﹞︶︸︺︼︾﹀﹂﹄﹈»›";

pub(in crate::image_renderer) fn cjk(ch: char) -> bool {
    matches!(ch, '\u{3040}'..='\u{30ff}' | '\u{31f0}'..='\u{31ff}'
        | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}'
        | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{323af}')
}

pub(in crate::image_renderer) fn has_cjk(text: &[Character]) -> bool {
    text.iter().any(|g| cjk(g.ch))
}

pub(super) struct Unit {
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) hard_break: bool,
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
pub(super) fn units(
    text: &[Character],
    size: f32,
    width: f32,
    stop: &CancellationToken,
) -> Vec<Unit> {
    let mut units = Vec::new();
    let mut i = 0;
    while i < text.len() {
        if i.is_multiple_of(256) && stop.is_cancelled() {
            break;
        }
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
                if cursor.is_multiple_of(256) && stop.is_cancelled() {
                    return units;
                }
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
    stop: &'a CancellationToken,
    width: f32,
    size: f32,
}

impl Paragraph<'_> {
    // Incrementally measure with the same bearings and advances as draw().
    fn candidates(&self, start: usize) -> impl Iterator<Item = (usize, f32)> {
        let mut used = RowWidth::default();
        let mut cursor = self.units[start].start;
        (start..self.units.len()).map_while(move |i| {
            if (i > start && self.units[i - 1].hard_break)
                || (i.is_multiple_of(256) && self.stop.is_cancelled())
            {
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

    fn single(&self, start: usize, next: usize) -> bool {
        let unit = &self.units[start];
        next == start + 1
            && unit.start < unit.end
            && cluster_end(self.text, unit.start) == unit.end
            && !(unit.hard_break && (start == 0 || self.units[start - 1].hard_break))
    }

    fn strands_tail(&self, next: usize) -> bool {
        next < self.units.len()
            && !self.units[next - 1].hard_break
            && (next + 1 == self.units.len() || self.units[next].hard_break)
            && self.single(next, next + 1)
    }

    // Reflow forward from a bad greedy break. At most eight units can be
    // remeasured at the next row, independent of the line width. Keep the
    // original fit if tightening the breaks would exceed the row budget.
    fn repair(&self, mut start: usize, capacity: usize) -> Option<Vec<std::ops::Range<usize>>> {
        let mut repaired = Vec::new();
        while start < self.units.len() {
            if self.stop.is_cancelled() || repaired.len() == capacity {
                return None;
            }
            let (end, _) = self.candidates(start).last()?;
            let mut next = end;
            let forbidden = self.boundary(end).0;
            if forbidden || self.strands_tail(end) {
                let first = (start + 1).max(end.saturating_sub(MAX_BACKTRACK));
                for split in (first..end).rev() {
                    if !self.boundary(split).0 && (forbidden || !self.single(start, split)) {
                        next = split;
                        break;
                    }
                }
            }
            repaired.push(self.range(start, next));
            start = next;
        }
        Some(repaired)
    }

    fn balanced(
        &self,
        capacity: usize,
        boundaries: &[(bool, f32)],
        allow_single: bool,
        allow_forbidden: bool,
    ) -> Option<Vec<std::ops::Range<usize>>> {
        let n = self.units.len();
        // Short labels benefit from natural clause and script boundaries. On
        // longer lines the same fractional gap leaves more visible blank space.
        let balance = (self.width / (8. * self.size)).clamp(1., 2.5);
        // Each suffix has one plan in the strict passes. When punctuation is
        // unavoidable, keep shorter alternatives for prefixes that need room.
        let mut plans = Vec::with_capacity(n + 1);
        plans.push(Plan::default());
        let mut suffixes = vec![0..1; n + 1];
        let mut choices = Vec::new();
        for start in (0..n).rev() {
            if self.stop.is_cancelled() {
                return None;
            }
            for (next, used) in self.candidates(start) {
                let (forbidden, penalty) = boundaries[next - 1];
                let single = self.single(start, next);
                if forbidden && !allow_forbidden || single && !allow_single {
                    continue;
                }
                let cost = balance * ((self.width - used) / self.width).powi(2) + penalty;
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

pub(in crate::image_renderer) fn wrap_cjk(
    text: &[Character],
    width: f32,
    size: f32,
    capacity: usize,
    stop: &CancellationToken,
) -> (Vec<std::ops::Range<usize>>, bool) {
    let paragraph = Paragraph {
        text,
        units: units(text, size, width, stop),
        stop,
        width,
        size,
    };
    if stop.is_cancelled() {
        return (Vec::new(), false);
    }
    // Font fitting calls this repeatedly. Reject impossible sizes in one pass
    // and preserve the partial row count used to probe vertical expansion.
    let mut rows = Vec::new();
    let mut start = 0;
    let long = paragraph.units.len() > MAX_BALANCED_UNITS;
    let mut repair_from = None;
    while start < paragraph.units.len() {
        if rows.len() == capacity || stop.is_cancelled() {
            return (rows, false);
        }
        let Some((next, _)) = paragraph.candidates(start).last() else {
            return (rows, false);
        };
        if long
            && repair_from.is_none()
            && (paragraph.boundary(next).0 || paragraph.strands_tail(next))
        {
            repair_from = Some((rows.len(), start));
        }
        rows.push(paragraph.range(start, next));
        start = next;
    }
    if long {
        if let Some((prefix, start)) = repair_from
            && let Some(suffix) = paragraph.repair(start, capacity - prefix)
        {
            rows.truncate(prefix);
            rows.extend(suffix);
        }
    } else if rows.len() > 1 && width > 0. {
        // Relax typography only when the available rows cannot accommodate it.
        // Even a one-glyph box must progress without reducing the selected size.
        let boundaries: Vec<_> = (1..=paragraph.units.len())
            .map(|next| paragraph.boundary(next))
            .collect();
        for (single, forbidden) in [(false, false), (true, false), (true, true)] {
            if let Some(balanced) = paragraph.balanced(capacity, &boundaries, single, forbidden) {
                rows = balanced;
                break;
            }
        }
    }
    (rows, !stop.is_cancelled())
}
