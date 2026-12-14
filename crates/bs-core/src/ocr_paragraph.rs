use std::ops::Range;

use super::{OcrLine, reading::unspaced_script};

/// One request and one reflow region. Ranges index the unmodified reading
/// order, so source editing never has to reverse a translation or a wrap.
#[derive(Debug, PartialEq, Eq)]
pub struct OcrParagraph {
    pub lines: Range<usize>,
    pub text: String,
    /// Keep handles, standalone URLs and code unchanged in the image.
    pub verbatim: bool,
}

impl OcrParagraph {
    /// An address and its punctuation stay local. Only the message body
    /// goes to the provider, even when OCR returned them in one box.
    pub fn translation_parts(&self) -> (&str, &str) {
        if !self.verbatim
            && let Some((prefix, body)) = address(&self.text)
            && !body.is_empty()
        {
            return (prefix, body);
        }
        ("", &self.text)
    }
}

pub fn image_paragraphs(lines: &[OcrLine]) -> Vec<OcrParagraph> {
    image_paragraphs_with_breaks(lines, |_, _| false)
}

/// Apply explicit layout boundaries in addition to the normal grouping rules.
/// The predicate receives the first row of the block and the next candidate.
pub fn image_paragraphs_with_breaks(
    lines: &[OcrLine],
    break_before: impl Fn(usize, usize) -> bool,
) -> Vec<OcrParagraph> {
    let mut blocks: Vec<OcrParagraph> = Vec::new();
    let mut previous_independent = false;
    for (i, line) in lines.iter().enumerate() {
        let text = line.text.trim();
        let verbatim = bullet(text) || image_literal(text) || avatar_label(lines, i);
        let independent = verbatim
            || line.bounds.estimated
            || text.is_empty()
            || list_item(text)
            || shares_row(lines, i);
        if !independent
            && !previous_independent
            && let Some(block) = blocks.last_mut()
            && !break_before(block.lines.start, i)
            && let Some(join) = continuation(&lines[i - 1], line)
        {
            match join {
                Join::Space => block.text.push(' '),
                Join::Direct => (),
                Join::RemoveHyphen => {
                    block.text.pop();
                }
            }
            block.text.push_str(text);
            block.lines.end = i + 1;
        } else {
            blocks.push(OcrParagraph {
                lines: i..i + 1,
                text: text.to_owned(),
                verbatim,
            });
            previous_independent = independent;
        }
    }
    blocks
}

pub fn image_literal(text: &str) -> bool {
    let text = text.trim();
    // An extra OCR token must not expose a standalone URL or code line.
    let body = marker_body(text);
    handle(text)
        || (!body.contains(char::is_whitespace)
            && (body.starts_with("https://") || body.starts_with("http://")))
        || code_fragment(body)
        || (body.len() != text.len() && code_fragment(text))
}

fn code_fragment(text: &str) -> bool {
    // Full-width punctuation is a frequent OCR substitution. Inspect it
    // without rewriting the text the user will see in the OCR editor.
    if matches!(text, "{" | "}" | "};" | "}；")
        || text
            .strip_suffix('{')
            .is_some_and(|prefix| prefix.trim_end().ends_with([')', '）']))
    {
        return true;
    }
    let Some(statement) = text.strip_suffix([';', '；']).map(str::trim_end) else {
        // A recognizer can split `return array[i] / 10;` before the operator.
        return text.strip_prefix("return ").and_then(index_tail) == Some("");
    };
    // A citation such as "See details [3];" and a parenthesized aside
    // are prose. Require a syntactic name directly attached to the call
    // or subscript, or a complete assignment target before the operator.
    if let Some((left, right)) = statement.split_once(['=', '＝']) {
        let left = left.trim_end();
        let target = match left.split_once(' ') {
            Some(("let" | "const" | "var" | "int" | "bool" | "auto", name)) => name.trim_start(),
            _ => left,
        };
        if !right.trim().is_empty() && (identifier(target) || index_tail(target) == Some("")) {
            return true;
        }
    }
    let expr = statement.strip_prefix("return ").unwrap_or(statement);
    (expr.ends_with([')', '）'])
        && expr
            .split_once(['(', '（'])
            .is_some_and(|(name, _)| identifier(name)))
        || index_tail(expr).is_some_and(|tail| tail.is_empty() || numeric_operation(tail))
        || numeric_operation(expr)
}

fn identifier(text: &str) -> bool {
    text.split('.').all(|part| {
        part.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

fn index_tail(text: &str) -> Option<&str> {
    let (name, rest) = text.split_once(['[', '［'])?;
    let (index, tail) = rest.split_once([']', '］'])?;
    (identifier(name) && (identifier(index) || index.parse::<usize>().is_ok()))
        .then(|| tail.trim_start())
}

fn numeric_operation(expr: &str) -> bool {
    expr.starts_with(['/', '*', '+', '-', '%'])
        && expr.contains(|c: char| c.is_ascii_digit())
        && expr
            .chars()
            .all(|c| c.is_ascii_digit() || "+-*/%., ，".contains(c))
}

// Look past standalone markers for literal detection, keeping the original
// text intact for review and any local address prefix.
fn marker_body(mut text: &str) -> &str {
    while let Some(tail) = text.strip_prefix(['0', 'O'])
        && tail.starts_with(char::is_whitespace)
    {
        text = tail.trim_start();
    }
    text
}

/// Leave a possible handle untouched when its exact bounds are unknown.
pub fn starts_with_image_address(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with(['@', '＠']) || address(text).is_some()
}

fn address(text: &str) -> Option<(&str, &str)> {
    let candidate = marker_body(text);
    let mut body = candidate;
    while let Some(name) = body.strip_prefix(['@', '＠']) {
        // OCR can separate the marker from the name. An isolated @ before
        // a number can be a unit price, so require a name in that case.
        let joined = name.trim_start();
        if joined.len() != name.len()
            && !joined.starts_with(|c: char| c.is_alphabetic() || c == '_')
        {
            break;
        }
        let name = joined;
        let tail =
            name.trim_start_matches(|c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'));
        if tail.len() == name.len() {
            break;
        }
        body = tail
            .trim_start_matches(|c: char| c.is_whitespace() || ",:;!?、，：；。！？".contains(c));
    }
    (body.len() < candidate.len()).then(|| text.split_at(text.len() - body.len()))
}

fn handle(text: &str) -> bool {
    let Some((prefix, body)) = address(text) else {
        return false;
    };
    if body.is_empty() {
        return true;
    }
    // A verification mark is sometimes returned as a trailing "0", "@" or dot.
    // A colon or comma before a message is a stronger signal than a badge.
    let words = body.split_whitespace();
    let badge = words.clone().next_back().unwrap_or("");
    prefix.ends_with(char::is_whitespace)
        && !prefix.contains([',', ':', '，', '：'])
        && words.count() <= 2
        && matches!(badge, "0" | "@" | "＠" | "." | "．" | "✓" | "✔" | "☑")
}

fn avatar_label(lines: &[OcrLine], i: usize) -> bool {
    // A circular avatar may be read as one large digit beside the handle.
    // Keep the raw OCR text for correction, and leave the picture untouched.
    let line = &lines[i];
    if line.text.trim().chars().count() != 1 || line.bounds.estimated {
        return false;
    }
    let (x, y, w, h) = line.bounds.bounding_rect();
    [i.checked_sub(1), Some(i + 1)]
        .into_iter()
        .flatten()
        .filter_map(|j| lines.get(j))
        .any(|other| {
            let (nx, ny, _, nh) = other.bounds.bounding_rect();
            address(other.text.trim()).is_some()
                && h > 1.65 * nh
                && (0.65..=1.5).contains(&(w / h))
                && nx > x
                && (nx - x - w).abs() < h
                && y < ny + nh
                && ny < y + h
        })
}

fn list_item(s: &str) -> bool {
    let first = s.split_whitespace().next().unwrap_or("");
    matches!(first, "-" | "*" | "–")
        || s.starts_with(['•', '●', '☐', '□'])
        || first
            .strip_suffix(['.', ')'])
            .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

fn bullet(text: &str) -> bool {
    matches!(text, "●" | "•")
}

fn same_row(a: &OcrLine, b: &OcrLine) -> bool {
    let (_, top, _, h) = a.bounds.bounding_rect();
    let (_, y, _, height) = b.bounds.bounding_rect();
    (top + h).min(y + height) - top.max(y) > h.min(height) * 0.5
}

fn shares_row(lines: &[OcrLine], i: usize) -> bool {
    let line = &lines[i];
    lines.get(i + 1).is_some_and(|next| same_row(line, next))
        || i > 0 && same_row(&lines[i - 1], line)
}

enum Join {
    Space,
    Direct,
    RemoveHyphen,
}

fn continuation(previous: &OcrLine, next: &OcrLine) -> Option<Join> {
    let (x, top, width, h) = previous.bounds.bounding_rect();
    let (nx, y, next_width, nh) = next.bounds.bounding_rect();
    let height = h.max(nh);
    let shorter = h.min(nh);
    // Use the larger box for line advance: descenders on only one of
    // the two lines can easily change the OCR box height by a third.
    let advance = (y - top) / height;
    if !(0.62..=2.55).contains(&advance)
        || shorter <= 0.
        || height > shorter * 1.5
        || (nx - x).abs() > shorter * 0.85
        || width < shorter * 3.
    {
        return None;
    }
    let a = previous.text.trim();
    let b = next.text.trim();
    let first = b.chars().next()?;
    if a.ends_with(['.', '。', '?', '!', '？', '！', '…', ':', '：'])
        || a.contains("://")
        || b.contains("://")
        || address(b).is_some()
        || a.split_whitespace().any(|word| word.ends_with(':'))
    {
        return None;
    }
    if a.ends_with('\u{ad}') && first.is_alphabetic() {
        return Some(Join::RemoveHyphen);
    }
    let words = a.split_whitespace().count();
    let next_words = b.split_whitespace().count();
    let lower = first.is_lowercase();
    if let Some(stem) = a.strip_suffix('-')
        && lower
        && stem.ends_with(|c: char| c.is_alphabetic())
    {
        // Only a soft hyphen is unambiguously discretionary.
        return Some(Join::Direct);
    }
    let comma = a.ends_with([',', '，', '、', '；']);
    if first.is_numeric() && !comma {
        return None;
    }
    let tight = advance <= 1.68;
    let cjk = (a.ends_with(unspaced_script) || comma) && unspaced_script(first);
    if cjk {
        return (tight && (comma || a.chars().count() >= 10 && b.chars().count() >= 4))
            .then_some(Join::Direct);
    }
    ((lower && words >= 3 && next_words >= 2)
        || (tight
            && (comma || lower && words >= 2 && next_words >= 2 && width >= next_width * 0.5))
        || (tight
            && words >= 5
            && next_words >= 3
            && width >= 12. * height
            && b.ends_with(['.', '!', '?'])))
    .then_some(Join::Space)
}

#[cfg(test)]
#[path = "ocr_paragraph/tests.rs"]
mod tests;
