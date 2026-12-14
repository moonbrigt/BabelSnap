use super::{OcrLine, OcrQuad};

fn punctuation_spacing(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.trim().chars().peekable();
    while let Some(ch) = chars.next() {
        if !ch.is_whitespace() {
            out.push(ch);
            continue;
        }
        let start = out.len();
        out.push(ch);
        while let Some(space) = chars.next_if(|c| c.is_whitespace()) {
            out.push(space);
        }
        let Some(&next) = chars.peek() else { break };
        let prefix = &out[..start];
        let decimal = prefix
            .strip_suffix('.')
            .is_some_and(|s| s.ends_with(|c: char| c.is_ascii_digit()))
            && next.is_ascii_digit();
        if decimal || ",:;.".contains(next) {
            out.truncate(start);
        } else if prefix.ends_with([',', ':', ';', '.']) {
            out.truncate(start);
            out.push(' ');
        }
    }
    out
}

pub fn paragraph_before(previous: &OcrLine, current: &OcrLine) -> bool {
    let (_, top, _, h) = previous.bounds.bounding_rect();
    let (_, next, _, nh) = current.bounds.bounding_rect();
    h > 0. && nh > 0. && (next - top > 1.45 * h.max(nh) || top - next >= h.min(nh))
}

pub(super) fn unspaced_script(ch: char) -> bool {
    matches!(ch, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{323af}')
}

fn adjacent(previous: &OcrLine, line: &OcrLine) -> bool {
    let (x, _, _, h) = line.bounds.bounding_rect();
    let (px, _, width, ph) = previous.bounds.bounding_rect();
    let gap = x - px - width;
    h > 0. && gap >= -0.15 * h && gap <= h.min(ph) * 0.85
}

// Never embed a protected handle, URL or code fragment in ordinary text.
// A handle can still need its display name, badge or message.
fn can_join(previous: &OcrLine, line: &OcrLine, next: Option<&OcrLine>) -> bool {
    if !adjacent(previous, line) {
        return false;
    }
    let left = previous.text.trim();
    let right = line.text.trim();
    if super::starts_with_image_address(right) {
        if matches!(left, "0" | "O") && right.starts_with(['@', '＠']) {
            return true;
        }
        // A final isolated @ can be a badge. Never consume the marker
        // if it may still belong to a following name.
        return matches!(right, "@" | "＠")
            && super::starts_with_image_address(left)
            && !next.is_some_and(|n| adjacent(line, n))
            && super::image_literal(&format!("{left} {right}"));
    }
    if super::image_literal(right) {
        // A recognizer may split the keyword from a parenthesized
        // condition. Rejoin only if the entire result will remain local.
        return matches!(
            left,
            "if" | "else if" | "while" | "for" | "switch" | "catch"
        ) && right.starts_with(['(', '（'])
            && super::image_literal(&format!("{} {}", previous.text, line.text));
    }
    super::starts_with_image_address(left) || !super::image_literal(left)
}

pub fn reading_order(lines: Vec<OcrLine>) -> (Vec<OcrLine>, String) {
    super::OcrPage::new(lines).finish(None)
}

pub(super) fn rows(mut lines: Vec<OcrLine>) -> Vec<OcrLine> {
    lines.retain(|line| !line.text.trim().is_empty());
    if lines.iter().any(|line| line.bounds.estimated) {
        for line in &mut lines {
            line.text = punctuation_spacing(&line.text);
        }
        return lines;
    }
    let count = lines.len();
    let mut ordered = merge_bands(lines);
    // Individual glyph fragments can initially cluster into different
    // bands. Re-evaluate once using their merged extents, never to a
    // fixed point (which could bridge into the next line).
    if ordered.len() < count
        && ordered.windows(2).any(|pair| {
            let (_, top, _, h) = pair[0].bounds.bounding_rect();
            let (_, next, _, n) = pair[1].bounds.bounding_rect();
            (top + h).min(next + n) - top.max(next) >= h.min(n) * 0.78
        })
    {
        ordered = merge_bands(ordered);
    }
    for line in &mut ordered {
        line.text = punctuation_spacing(&line.text);
    }
    ordered
}

// A tilted bullet can be the first fragment of an otherwise horizontal
// row. Projecting the full row onto that short baseline can sweep across
// unrelated rows. Retain the rotation only if it fits the actual band,
// allowing for rounding at the two edges.
fn merged_bounds(first: OcrQuad, next: OcrQuad) -> OcrQuad {
    let oriented = OcrQuad::enclosing(&[first, next]).unwrap_or(first);
    let (x, y, w, h) = first.bounding_rect();
    let (nx, ny, nw, nh) = next.bounding_rect();
    let top = y.min(ny);
    let height = (y + h).max(ny + nh) - top;
    if oriented.bounding_rect().3 <= height + 1. {
        return oriented;
    }
    let left = x.min(nx);
    OcrQuad::from_rect(left, top, (x + w).max(nx + nw) - left, height)
}

fn merge_bands(mut lines: Vec<OcrLine>) -> Vec<OcrLine> {
    let baseline = |line: &OcrLine| {
        let (_, top, _, height) = line.bounds.bounding_rect();
        top + height
    };
    lines.sort_by(|a, b| baseline(a).total_cmp(&baseline(b)));
    let mut ordered: Vec<OcrLine> = Vec::with_capacity(lines.len());
    let mut remaining = lines.into_iter().peekable();
    let mut band = Vec::new();
    while let Some(first) = remaining.next() {
        let (_, top, _, height) = first.bounds.bounding_rect();
        band.push(first);
        while let Some(line) = remaining.next_if(|line| {
            let (_, y, _, h) = line.bounds.bounding_rect();
            let shorter = height.min(h);
            // A label with a descender may have a lower bounding-box bottom
            // than a numeric cell on the same row. Also accept aligned tops,
            // but never combine a tall heading with a much smaller row.
            let aligned = ((y - top).abs() <= shorter * 0.15
                || (y + h / 2. - top - height / 2.).abs() <= shorter * 0.25)
                && height.max(h) <= shorter * 1.65;
            ((y + h - top - height).abs() <= shorter * 0.25 || aligned)
                && y < top + height
                && top < y + h
        }) {
            band.push(line);
        }
        band.sort_by(|a, b| {
            a.bounds
                .bounding_rect()
                .0
                .total_cmp(&b.bounds.bounding_rect().0)
        });
        let band_start = ordered.len();
        let mut fragments = band.drain(..).peekable();
        while let Some(line) = fragments.next() {
            if let Some(previous) = ordered[band_start..].last_mut()
                && can_join(previous, &line, fragments.peek())
            {
                if !(previous.text.ends_with(unspaced_script)
                    && line.text.starts_with(unspaced_script))
                {
                    previous.text.push(' ');
                }
                previous.text.push_str(&line.text);
                previous.bounds = merged_bounds(previous.bounds, line.bounds);
            } else {
                ordered.push(line);
            }
        }
    }
    ordered
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_tilted_symbol_cannot_expand_a_horizontal_row_across_the_page() {
        let mut symbol = OcrQuad::from_rect(14., 24., 22., 22.);
        for (point, (dx, dy)) in
            symbol
                .points
                .iter_mut()
                .zip([(0., 0.), (0., -6.), (6., -6.), (6., 0.)])
        {
            point.x += dx;
            point.y += dy;
        }
        let fragment = |text: &str, bounds| OcrLine {
            text: text.into(),
            bounds,
            confidence: None,
        };
        let (ordered, _) = reading_order(vec![
            fragment("●", symbol),
            fragment("Keep this line", OcrQuad::from_rect(61., 21., 360., 27.)),
            fragment("Next row", OcrQuad::from_rect(61., 58., 280., 27.)),
        ]);
        assert_eq!(ordered.len(), 2);
        assert_eq!(ordered[0].text, "● Keep this line");
        assert_eq!(ordered[0].bounds.bounding_rect(), (14., 18., 407., 30.));
        assert_eq!(ordered[1].text, "Next row");

        for label in ["@alice", "https://example.invalid/private", "@alice Retry"] {
            let (lines, _) = reading_order(vec![
                fragment("●", symbol),
                fragment("By", OcrQuad::from_rect(61., 21., 27., 27.)),
                fragment(label, OcrQuad::from_rect(89., 21., 150., 27.)),
                fragment("OK", OcrQuad::from_rect(240., 21., 42., 27.)),
            ]);
            let blocks = crate::image_paragraphs(&lines);
            let requests: Vec<_> = blocks
                .iter()
                .filter(|b| !b.verbatim)
                .map(|b| b.translation_parts().1)
                .collect();
            assert!(
                !requests
                    .iter()
                    .any(|s| s.contains("alice") || s.contains("private")),
                "{requests:?}"
            );
            if label.ends_with("Retry") {
                assert!(requests.contains(&"Retry OK"));
            }
        }
    }

    #[test]
    fn an_isolated_at_sign_stays_with_its_name() {
        let glyph = |text: &str, x, w| OcrLine {
            text: text.into(),
            bounds: OcrQuad::from_rect(x, 18., w, 20.),
            confidence: None,
        };
        let (lines, _) = reading_order(vec![glyph("0", 5., 20.), glyph("@alice, Send", 32., 140.)]);
        let blocks = crate::image_paragraphs(&lines);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].translation_parts(), ("0 @alice, ", "Send"));
        for label in ["0 @alice Retry", "0 ＠alice Retry"] {
            let (lines, _) = reading_order(vec![glyph("0", 5., 20.), glyph(label, 32., 140.)]);
            let blocks = crate::image_paragraphs(&lines);
            assert_eq!(blocks.len(), 2);
            assert_eq!(blocks[1].translation_parts().1, "Retry");
        }
        for (name, badge) in [("@sample", "author 0"), ("0 @sample Sender", "0")] {
            let (lines, _) = reading_order(vec![glyph(name, 5., 140.), glyph(badge, 147., 65.)]);
            let blocks = crate::image_paragraphs(&lines);
            assert_eq!(blocks.len(), 1);
            assert!(blocks[0].verbatim);
        }
        let (lines, _) = reading_order(vec![
            glyph("@alice, Retry", 5., 140.),
            glyph("2", 147., 20.),
        ]);
        let blocks = crate::image_paragraphs(&lines);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].translation_parts(), ("@alice, ", "Retry 2"));
        for mark in ["@", "＠"] {
            let (lines, _) = reading_order(vec![
                glyph("By", 3., 25.),
                glyph(mark, 32., 15.),
                glyph("alice", 50., 40.),
                glyph("Retry", 94., 51.),
            ]);
            let blocks = crate::image_paragraphs(&lines);
            assert_eq!(blocks.len(), 2);
            assert_eq!(
                blocks[1].translation_parts(),
                (format!("{mark} alice ").as_str(), "Retry")
            );
        }
    }

    #[test]
    fn a_badge_is_local_but_the_at_sign_of_a_second_name_stays_with_that_name() {
        let glyph = |text: &str, x, w| OcrLine {
            text: text.into(),
            bounds: OcrQuad::from_rect(x, 18., w, 20.),
            confidence: None,
        };
        for mark in ["@", "＠"] {
            let row = vec![glyph("@sample author", 8., 150.), glyph(mark, 160., 18.)];
            let (lines, _) = reading_order(row.clone());
            let blocks = crate::image_paragraphs(&lines);
            assert_eq!(blocks.len(), 1);
            assert!(blocks[0].verbatim);
            let mut two = row;
            two.push(glyph("bob", 182., 35.));
            let (lines, _) = reading_order(two);
            let blocks = crate::image_paragraphs(&lines);
            assert_eq!(blocks.len(), 2);
            assert_eq!(blocks[1].text, format!("{mark} bob"));
            assert!(blocks[1].verbatim);
        }
    }

    #[test]
    fn adjacent_code_after_an_address_stays_out_of_the_following_message() {
        let fragment = |text: &str, x, w| OcrLine {
            text: text.into(),
            bounds: OcrQuad::from_rect(x, 12., w, 20.),
            confidence: None,
        };
        for sender in ["@alice", "0 ＠alice", "@alice, Send", "See", "示例"] {
            let (lines, _) = reading_order(vec![
                fragment(sender, 4., 128.),
                fragment("if (slot != other) {", 136., 160.),
                fragment("Retry", 300., 58.),
            ]);
            let blocks = crate::image_paragraphs(&lines);
            assert_eq!(blocks.len(), 3);
            assert!(blocks[1].verbatim);
            assert_eq!(blocks[2].translation_parts(), ("", "Retry"));
        }
    }

    #[test]
    fn an_independent_code_fragment_can_join_only_into_another_literal() {
        let fragment = |text: &str, x, w| OcrLine {
            text: text.into(),
            bounds: OcrQuad::from_rect(x, 12., w, 21.),
            confidence: None,
        };
        let (lines, _) = reading_order(vec![
            fragment("if", 10., 14.),
            fragment("(slot != other) {", 30., 118.),
        ]);
        let blocks = crate::image_paragraphs(&lines);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].text, "if (slot != other) {");
        assert!(blocks[0].verbatim);
        let (lines, _) = reading_order(vec![
            fragment("return ", 10., 55.),
            fragment("buf[0];", 69., 68.),
        ]);
        let blocks = crate::image_paragraphs(&lines);
        assert!(
            blocks
                .iter()
                .any(|block| block.verbatim && block.text.contains("buf"))
        );
        let (lines, _) = reading_order(vec![
            fragment("See", 10., 26.),
            fragment("return buf[0]", 39., 118.),
        ]);
        let blocks = crate::image_paragraphs(&lines);
        assert_eq!(blocks.len(), 2);
        assert!(!blocks[0].verbatim && blocks[1].verbatim);
    }

    #[test]
    fn top_aligned_table_cells_use_horizontal_order_despite_descenders() {
        let cell = |text: &str, x, y, width, height| OcrLine {
            text: text.into(),
            bounds: OcrQuad::from_rect(x, y, width, height),
            confidence: None,
        };
        let (lines, _) = reading_order(vec![
            cell("64 MB", 285., 33., 55., 15.),
            cell("Peak usage", 25., 80., 95., 20.),
            cell("Current usage", 24., 33., 120., 19.),
            cell("128 MB", 286., 81., 65., 15.),
        ]);
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["Current usage", "64 MB", "Peak usage", "128 MB"]
        );
        assert_eq!(lines[0].bounds.bounding_rect(), (24., 33., 120., 19.));
        // Adjacent rows with a small vertical overlap still read top to bottom.
        let (_, text) = reading_order(vec![
            cell("lower", 20., 43., 66., 16.),
            cell("upper", 210., 29., 65., 17.),
        ]);
        assert_eq!(text, "upper\nlower");
    }
    #[test]
    fn mixed_sizes_on_one_baseline_read_left_to_right_without_splitting_chinese() {
        let line = |text: &str, x, y, h| OcrLine {
            text: text.into(),
            bounds: OcrQuad::from_rect(x, y, 30., h),
            confidence: None,
        };
        let (_, text) = reading_order(vec![
            line("注释", 90., 0., 20.),
            line("结果", 32., 8., 12.),
            line("识别", 0., 8., 12.),
        ]);
        assert_eq!(text, "识别结果\n注释");
    }

    #[test]
    fn fragments_sort_merge_and_keep_paragraphs() {
        fn line(s: &str, x: f64, y: f64) -> OcrLine {
            OcrLine {
                text: s.into(),
                bounds: OcrQuad::from_rect(x, y, 50., 10.),
                confidence: None,
            }
        }
        let (lines, text) = reading_order(vec![
            line("new skill:  extract-taste.", 0., 50.),
            line("4 . 3M", 54., 11.),
            line("1 . 5K", 0., 10.),
            line("3 . 14", 140., 10.),
            line("components ,  layouts,   motion,  etc.", 0., 24.),
        ]);
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0].bounds.bounding_rect(), (0., 10., 104., 11.));
        assert_eq!(
            text,
            "1.5K 4.3M\n3.14\ncomponents, layouts, motion, etc.\n\nnew skill: extract-taste."
        );
    }
}
