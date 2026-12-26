use crate::{ChunkBudgetKind, CoreError};

pub const GOOGLE_ENCODED_QUERY_LIMIT: usize = 7000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationChunk {
    pub text: String,
    pub forced: bool,
}

/// Character limits count UTF-16 code units, matching the v1 provider limits.
/// Google applies both its character limit and the encoded query limit.
pub fn split_for_translation(
    mut text: &str,
    limit: usize,
    budget: ChunkBudgetKind,
) -> Result<Vec<TranslationChunk>, CoreError> {
    if limit < 2 {
        return Err(CoreError::ChunkBudgetTooSmall);
    }
    let mut chunks = Vec::new();
    while !text.is_empty() {
        // A UTF-8 byte count bounds UTF-16 units from above. Percent-encoding
        // costs at most three bytes per input byte, even for non-ASCII text.
        if text.len() <= limit
            && (budget != ChunkBudgetKind::GoogleEncodedQuery
                || text.len() <= GOOGLE_ENCODED_QUERY_LIMIT / 3)
        {
            chunks.push(TranslationChunk {
                text: text.into(),
                forced: false,
            });
            break;
        }
        let (fit, boundary) = fit_chunk(text, limit, budget);
        if fit == 0 {
            return Err(CoreError::ChunkBudgetTooSmall);
        }
        let (end, forced) = if fit == text.len() {
            (fit, false)
        } else {
            boundary.map_or((fit, true), |boundary| (boundary, false))
        };
        chunks.push(TranslationChunk {
            text: text[..end].into(),
            forced,
        });
        text = &text[end..];
    }
    Ok(chunks)
}

/// A short last request can lose a pronoun's antecedent or the subject
/// of a payment. Move a whole sentence group across the final boundary.
/// The number of requests, whitespace and explicit paragraph breaks stay
/// unchanged. This option is only for providers with UTF-16 limits.
pub fn balance_sentence_tail(chunks: &mut [TranslationChunk], limit: usize) {
    let [.., previous, last] = chunks else { return };
    if previous.forced
        || last.forced
        || last.text.encode_utf16().count() >= limit / 8
        || previous.text.contains(['\n', '\r'])
        || last.text.contains(['\n', '\r'])
        || !previous.text.ends_with(['.', '!', '?', '。', '！', '？'])
    {
        return;
    }
    let (_, end) = fit_chunk(
        &previous.text,
        limit - limit / 4,
        ChunkBudgetKind::Characters,
    );
    let Some(cut) = end else { return };
    if !previous.text[..cut].ends_with(['.', '!', '?', '。', '！', '？'])
        || previous.text[..cut].encode_utf16().count() < limit / 2
        || previous.text[cut..].encode_utf16().count() + last.text.encode_utf16().count() > limit
    {
        return;
    }
    last.text.insert_str(0, &previous.text[cut..]);
    previous.text.truncate(cut);
}

fn fit_chunk(text: &str, limit: usize, budget: ChunkBudgetKind) -> (usize, Option<usize>) {
    let mut remaining = limit;
    let mut encoded_remaining = GOOGLE_ENCODED_QUERY_LIMIT;
    let mut boundaries = [None; 4];
    let mut fit = 0;
    let mut previous_newline = false;
    let mut chars = text.char_indices();
    while let Some((offset, ch)) = chars.next() {
        let crlf = ch == '\r' && chars.as_str().starts_with('\n');
        let bytes = ch.len_utf8() + usize::from(crlf);
        let units = match budget {
            ChunkBudgetKind::Utf8Bytes => bytes,
            _ => ch.len_utf16() + usize::from(crlf),
        };
        if units > remaining {
            break;
        }
        if budget == ChunkBudgetKind::GoogleEncodedQuery {
            let unreserved = ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~');
            let encoded = if unreserved { 1 } else { bytes * 3 };
            if encoded > encoded_remaining {
                break;
            }
            encoded_remaining -= encoded;
        }
        remaining -= units;
        if crlf {
            chars.next();
        }
        fit = offset + bytes;
        let newline = ch == '\n' || crlf;
        if newline {
            boundaries[1] = Some(fit);
            if previous_newline {
                boundaries[0] = Some(fit);
            }
        } else if matches!(ch, '。' | '！' | '？' | '；')
            || (matches!(ch, '.' | '!' | '?' | ';')
                && chars
                    .as_str()
                    .chars()
                    .next()
                    .is_none_or(char::is_whitespace))
        {
            boundaries[2] = Some(fit);
        } else if ch.is_whitespace() {
            boundaries[3] = Some(fit);
        }
        previous_newline = newline;
    }
    (fit, boundaries.into_iter().flatten().next())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn punctuation_and_encoded_limits_preserve_exact_boundaries() {
        for (text, first) in [
            ("a.b.\u{2005}cd", "a.b."),
            ("ab。cde", "ab。"),
            ("a\r\n😀x", "a\r\n"),
            ("a\r\nb。c", "a\r\n"),
            ("a\nb\ncd", "a\nb\n"),
        ] {
            let parts = split_for_translation(text, 5, ChunkBudgetKind::Characters).unwrap();
            assert_eq!(parts[0].text, first, "{text:?}");
            assert!(!parts[0].forced);
            assert_eq!(
                parts.iter().map(|p| p.text.as_str()).collect::<String>(),
                text
            );
        }
        for count in [2333, 2334] {
            let parts = split_for_translation(
                &"%".repeat(count),
                count,
                ChunkBudgetKind::GoogleEncodedQuery,
            )
            .unwrap();
            assert_eq!(parts[0].text.len(), 2333);
            assert_eq!(parts[0].forced, count > 2333);
            assert_eq!(parts.len(), 1 + usize::from(count > 2333));
        }
    }

    #[test]
    fn short_tail_keeps_neighboring_sentences_and_exact_text_within_the_limit() {
        let intro = "First note. ".repeat(5);
        let sentence = "Pay once. Do not charge twice.";
        let text = format!("{intro}{sentence}");
        let chunks = |s: &str| split_for_translation(s, 80, ChunkBudgetKind::Characters).unwrap();
        let mut rows = chunks(&text);
        // Only tails under one eighth of the budget are rebalanced.
        let original = rows.clone();
        balance_sentence_tail(&mut rows, 80);
        assert_eq!(rows, original);
        for (input, move_tail) in [
            (format!("{intro}Pay once, $49. No more."), true),
            (format!("{intro}Pay once, $49.\r\nNo more."), false),
            (format!("{intro}支付 49 美元。只付一次。"), false),
            ("😀".repeat(42), false),
        ] {
            let mut rows = chunks(&input);
            let original = rows.clone();
            balance_sentence_tail(&mut rows, 80);
            assert_eq!(rows != original, move_tail, "{input}");
            assert_eq!(rows.len(), original.len());
            assert!(
                rows.iter()
                    .all(|r| !r.text.is_empty() && r.text.encode_utf16().count() <= 80)
            );
            assert_eq!(
                rows.iter().map(|r| r.text.as_str()).collect::<String>(),
                input
            );
            if move_tail {
                assert!(
                    rows.last()
                        .unwrap()
                        .text
                        .contains("Pay once, $49. No more.")
                );
            }
        }
    }
}
