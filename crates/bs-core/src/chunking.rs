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

fn fit_chunk(text: &str, limit: usize, budget: ChunkBudgetKind) -> (usize, Option<usize>) {
    let mut remaining = limit;
    let mut encoded_remaining = GOOGLE_ENCODED_QUERY_LIMIT;
    let mut boundaries = [None; 4];
    let mut fit = 0;
    let mut previous_newline = false;
    let mut chars = text.char_indices().peekable();
    while let Some((offset, ch)) = chars.next() {
        let crlf = ch == '\r' && chars.peek().is_some_and(|&(_, next)| next == '\n');
        let bytes = ch.len_utf8() + usize::from(crlf);
        let units = match budget {
            ChunkBudgetKind::Utf8Bytes => bytes,
            _ => ch.len_utf16() + usize::from(crlf),
        };
        let unreserved = ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~');
        let encoded = if unreserved { 1 } else { bytes * 3 };
        if units > remaining
            || (budget == ChunkBudgetKind::GoogleEncodedQuery && encoded > encoded_remaining)
        {
            break;
        }
        remaining -= units;
        if budget == ChunkBudgetKind::GoogleEncodedQuery {
            encoded_remaining -= encoded;
        }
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
        } else if "。！？；".contains(ch)
            || (".!?;".contains(ch) && chars.peek().is_none_or(|&(_, next)| next.is_whitespace()))
        {
            boundaries[2] = Some(fit);
        } else if ch.is_whitespace() {
            boundaries[3] = Some(fit);
        }
        previous_newline = newline;
    }
    (fit, boundaries.into_iter().flatten().next())
}
