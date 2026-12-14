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

/// Respect additional boundaries supported by the image, such as an
/// independently located status marker. The predicate receives the first
/// row of the current block and the index of the next candidate row.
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
            // Only the first continuation was checked against a detached
            // bullet. Its closing punctuation ends this list item.
            previous_independent = i >= 2
                && bullet(lines[i - 2].text.trim())
                && same_row(&lines[i - 2], &lines[i - 1]);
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
    // Keep a standalone code or URL local even when geometry does not
    // allow removing the suspected icon from a copy of the OCR line.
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

// An avatar or badge can appear as an extra word in the same OCR box.
// Both a zero and the letter O stay in the local prefix, even for a count.
fn marker_body(text: &str) -> &str {
    text.strip_prefix(['0', 'O'])
        .filter(|tail| tail.starts_with(char::is_whitespace))
        .map(str::trim_start)
        .unwrap_or(text)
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
    if badge == "0"
        && let Some(action) = words.clone().next()
        && (command(action, true)
            || ["retry", "stop", "send", "cancel"]
                .iter()
                .any(|word| action.eq_ignore_ascii_case(word))
            || matches!(action, "重试" | "重試" | "停止" | "发送" | "發送" | "取消"))
    {
        return false;
    }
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

// A detached list marker beside a wrapped sentence occupies its own
// box. Keep the marker local and let continuation() check the prose.
// Both lines must clear the marker, even after their boxes are united.
fn marked_clause(lines: &[OcrLine], i: usize) -> bool {
    let marker = &lines[i - 1];
    let clause = &lines[i];
    if !bullet(marker.text.trim())
        || marker.bounds.estimated
        || i >= 2 && same_row(&lines[i - 2], clause)
    {
        return false;
    }
    let Some(next) = lines.get(i + 1) else {
        return false;
    };
    let text = clause.text.trim();
    let tail = next.text.trim();
    let field = ['@', '＠', '|', '｜', ':', '：', '='];
    if !text.ends_with([',', '，', '、'])
        || !tail.ends_with(['。', '.', '！', '!', '？', '?'])
        || !text.starts_with(char::is_alphabetic)
        || !tail.starts_with(char::is_alphabetic)
        || text.contains(field)
        || tail.contains(field)
        || text.chars().filter(|c| c.is_alphabetic()).nth(3).is_none()
        || matches!(tail.split_whitespace().next(), Some("O"))
        || tail
            .chars()
            .nth(1)
            .is_some_and(|c| matches!(c, ')' | '）' | '.' | '．' | '、'))
    {
        return false;
    }
    let (x, y, w, h) = marker.bounds.bounding_rect();
    let (left, top, _, height) = clause.bounds.bounding_rect();
    let (indent, ..) = next.bounds.bounding_rect();
    (0.65..=1.5).contains(&(w / h))
        && (0.45..=1.6).contains(&(h / height))
        && (0.15..=1.5).contains(&((left - x - w) / height))
        && indent >= x + w + 1.
        && (y + h / 2. - top - height / 2.).abs() <= height / 3.
}

fn shares_row(lines: &[OcrLine], i: usize) -> bool {
    let line = &lines[i];
    lines.get(i + 1).is_some_and(|next| same_row(line, next))
        || i > 0 && same_row(&lines[i - 1], line) && !marked_clause(lines, i)
}

enum Join {
    Space,
    Direct,
    RemoveHyphen,
}

fn parallel_commands(a: &str, b: &str) -> bool {
    // A menu ellipsis can be one glyph or three OCR punctuation marks.
    let a = a.strip_suffix("...").unwrap_or(a).trim_end();
    let b = b.strip_suffix("...").unwrap_or(b).trim_end();
    if a.ends_with(['.', ',', '，', '、', '；', '。'])
        || b.ends_with(['.', '!', '?', '。', '！', '？'])
        || a.ends_with(['并', '並', '请', '請'])
        || a.ends_with("重新")
        || matches!(
            a.split_whitespace().next_back(),
            Some("and" | "or" | "to" | "then")
        )
    {
        return false;
    }
    command(a, false) && command(b, false)
}

// Adjacent menu items may start with a command. A word between a handle
// and a possible count must match it exactly to avoid exposing a name.
fn command(s: &str, exact: bool) -> bool {
    let first = s.split_whitespace().next().unwrap_or("");
    matches!(
        first.to_ascii_lowercase().as_str(),
        "open"
            | "reopen"
            | "close"
            | "save"
            | "export"
            | "import"
            | "copy"
            | "paste"
            | "print"
            | "remove"
            | "delete"
            | "add"
            | "show"
            | "hide"
            | "enable"
            | "disable"
            | "move"
            | "restore"
            | "clear"
            | "create"
    ) || [
        "将",
        "將",
        "打开",
        "打開",
        "开启",
        "開啟",
        "关闭",
        "關閉",
        "重新打开",
        "保存",
        "儲存",
        "另存",
        "新建",
        "新增",
        "复制",
        "複製",
        "粘贴",
        "貼上",
        "删除",
        "刪除",
        "清空",
        "清除",
        "导出",
        "导入",
        "显示",
        "顯示",
        "隐藏",
        "隱藏",
    ]
    .iter()
    .any(|prefix| s == *prefix || (!exact && s.starts_with(prefix)))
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
    if a.ends_with(['?', '!', '？', '！', ':', '：'])
        || a.contains("://")
        || b.contains("://")
        || address(b).is_some()
        || parallel_commands(a, b)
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
        // Avoid changing compound identifiers and hyphenated phrases.
        let left = stem.split_whitespace().next_back()?;
        let right = b.split(|c: char| !c.is_alphabetic()).next()?;
        // A whole second word (hosting, creation) can end with a suffix
        // without being one. Preserve ambiguous compounds by default.
        let suffix = matches!(
            right,
            "tion"
                | "tions"
                | "ation"
                | "ations"
                | "lation"
                | "lations"
                | "lated"
                | "lating"
                | "ment"
                | "ments"
                | "mentation"
                | "ence"
                | "ing"
                | "ical"
                | "ness"
                | "ity"
                | "ive"
                | "ize"
        );
        return Some(
            if suffix && left.len() >= 3 && left.chars().all(|c| c.is_ascii_lowercase()) {
                Join::RemoveHyphen
            } else {
                Join::Direct
            },
        );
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
    if a.ends_with(['。', '！', '？']) || a.split_whitespace().any(|word| word.ends_with(':')) {
        return None;
    }
    let period = a.ends_with('.');
    let pronounced = words >= 3 && next_words >= 2;
    if period {
        let referent = b.split_whitespace().next()?.to_ascii_lowercase();
        let related = matches!(
            referent.as_str(),
            "it" | "its"
                | "they"
                | "this"
                | "these"
                | "that"
                | "he"
                | "she"
                | "however"
                | "therefore"
        );
        return (pronounced && (related || (b.ends_with('.') && (lower || tight))))
            .then_some(Join::Space);
    }
    ((lower && pronounced)
        || (tight
            && (comma || lower && words >= 2 && next_words >= 2 && width >= next_width * 0.5))
        || (tight && words >= 5 && next_words >= 3 && width >= 12. * height))
        .then_some(Join::Space)
}

#[cfg(test)]
#[path = "ocr_paragraph/tests.rs"]
mod tests;
