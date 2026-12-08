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
    h > 0. && nh > 0. && next - top > 1.45 * h.max(nh)
}

fn unspaced_script(ch: char) -> bool {
    matches!(ch, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}' | '\u{20000}'..='\u{323af}')
}

fn adjacent(previous: &OcrLine, line: &OcrLine) -> bool {
    let (x, _, _, h) = line.bounds.bounding_rect();
    let (px, _, width, ph) = previous.bounds.bounding_rect();
    let gap = x - px - width;
    h > 0. && gap >= -0.15 * h && gap <= h.min(ph) * 0.85
}

pub fn reading_order(mut lines: Vec<OcrLine>) -> (Vec<OcrLine>, String) {
    lines.retain(|line| !line.text.trim().is_empty());
    if lines.iter().any(|line| line.bounds.estimated) {
        for line in &mut lines {
            line.text = punctuation_spacing(&line.text);
        }
        let text = lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        return (lines, text);
    }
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
            (y + h - top - height).abs() <= height.min(h) * 0.25 && y < top + height && top < y + h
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
        for line in band.drain(..) {
            if let Some(previous) = ordered[band_start..].last_mut()
                && adjacent(previous, &line)
            {
                if !(previous.text.ends_with(unspaced_script)
                    && line.text.starts_with(unspaced_script))
                {
                    previous.text.push(' ');
                }
                previous.text.push_str(&line.text);
                previous.bounds =
                    OcrQuad::enclosing(&[previous.bounds, line.bounds]).unwrap_or(previous.bounds);
            } else {
                ordered.push(line);
            }
        }
    }
    let mut text = String::new();
    for i in 0..ordered.len() {
        ordered[i].text = punctuation_spacing(&ordered[i].text);
        if i > 0 {
            text.push('\n');
            if paragraph_before(&ordered[i - 1], &ordered[i]) {
                text.push('\n');
            }
        }
        text.push_str(&ordered[i].text);
    }
    (ordered, text)
}

#[cfg(test)]
mod tests {
    use super::*;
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
