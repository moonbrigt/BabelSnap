use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    future::Future,
    io::{self, Read, Write},
    ops::Range,
    path::{Path, PathBuf},
};

use quick_xml::name::ResolveResult;
use tokio_util::sync::CancellationToken;
use zip::{
    ZipArchive, ZipWriter, read::Config, unstable::read::ZipIterable, write::SimpleFileOptions,
};

use crate::{
    DocsError,
    error::{cancellable, check_cancel},
};

mod parse;
use parse::parse_part;

const MAX_ENTRIES: usize = 4096;
const MAX_UNCOMPRESSED: u64 = 128 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub enum OfficeFormat {
    Word,
    PowerPoint,
    Excel,
}

impl OfficeFormat {
    fn part(self, name: &str) -> Option<TextPart> {
        fn matching_part(name: &str, prefix: &str) -> bool {
            name.strip_prefix(prefix)
                .and_then(|name| name.strip_suffix(".xml"))
                .is_some_and(|suffix| !suffix.contains('/'))
        }
        match self {
            Self::Word
                if name == "word/document.xml"
                    || matching_part(name, "word/header")
                    || matching_part(name, "word/footer") =>
            {
                Some(TextPart::Word)
            }
            Self::PowerPoint if matching_part(name, "ppt/slides/slide") => Some(TextPart::Slide),
            Self::Excel if name == "xl/sharedStrings.xml" => Some(TextPart::Shared),
            Self::Excel if matching_part(name, "xl/worksheets/sheet") => Some(TextPart::Inline),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
enum TextPart {
    Word,
    Slide,
    Shared,
    Inline,
}

impl TextPart {
    fn namespace(self, ns: ResolveResult<'_>) -> bool {
        let ResolveResult::Bound(ns) = ns else {
            return false;
        };
        let (standard, strict): (&[u8], &[u8]) = match self {
            Self::Word => (
                b"http://schemas.openxmlformats.org/wordprocessingml/2006/main",
                b"http://purl.oclc.org/ooxml/wordprocessingml/main",
            ),
            Self::Slide => (
                b"http://schemas.openxmlformats.org/drawingml/2006/main",
                b"http://purl.oclc.org/ooxml/drawingml/main",
            ),
            Self::Shared | Self::Inline => (
                b"http://schemas.openxmlformats.org/spreadsheetml/2006/main",
                b"http://purl.oclc.org/ooxml/spreadsheetml/main",
            ),
        };
        ns.as_ref() == standard || ns.as_ref() == strict
    }

    fn unit(self) -> &'static [u8] {
        match self {
            Self::Word | Self::Slide => b"p",
            Self::Shared => b"si",
            Self::Inline => b"is",
        }
    }
}

pub struct OpenXmlDocument {
    source: PathBuf,
    parts: BTreeMap<usize, Part>,
    total: usize,
}

struct Part {
    xml: Vec<u8>,
    encoding: XmlEncoding,
    units: Vec<Unit>,
}

#[derive(Clone, Copy)]
enum XmlEncoding {
    Utf8,
    Utf16Le,
    Utf16Be,
}

impl XmlEncoding {
    fn decode(bytes: Vec<u8>) -> Result<(Self, Vec<u8>), DocsError> {
        let (encoding, payload) = match bytes.as_slice() {
            [0xff, 0xfe, rest @ ..] => (Self::Utf16Le, rest),
            [0xfe, 0xff, rest @ ..] => (Self::Utf16Be, rest),
            _ => {
                std::str::from_utf8(&bytes).map_err(|_| DocsError::InvalidOffice)?;
                return Ok((Self::Utf8, bytes));
            }
        };
        let (words, tail) = payload.as_chunks::<2>();
        if !tail.is_empty() {
            return Err(DocsError::InvalidOffice);
        }
        let mut xml = String::new();
        for ch in char::decode_utf16(words.iter().map(|&word| match encoding {
            Self::Utf16Le => u16::from_le_bytes(word),
            _ => u16::from_be_bytes(word),
        })) {
            xml.push(ch.map_err(|_| DocsError::InvalidOffice)?);
        }
        Ok((encoding, xml.into_bytes()))
    }

    fn write(self, writer: &mut impl Write, bytes: &[u8]) -> Result<(), DocsError> {
        if matches!(self, Self::Utf8) {
            writer.write_all(bytes)?;
            return Ok(());
        }
        let text = std::str::from_utf8(bytes).map_err(|_| DocsError::InvalidOffice)?;
        let encoded: Vec<u8> = text
            .encode_utf16()
            .flat_map(|word| match self {
                Self::Utf16Le => word.to_le_bytes(),
                _ => word.to_be_bytes(),
            })
            .collect();
        writer.write_all(&encoded)?;
        Ok(())
    }
}

#[derive(Default)]
struct Unit {
    text: String,
    runs: Vec<TextRun>,
    translated: Option<String>,
}

enum TextNode {
    Content,
    Empty(Vec<u8>),
    PlainRun(String, bool),
}

struct TextRun {
    bytes: Range<usize>,
    node: TextNode,
    space_at: Option<usize>,
    source_start: usize,
    link: Option<usize>,
}

impl Unit {
    fn first_visible(&self) -> usize {
        self.runs
            .partition_point(|r| r.source_start == 0)
            .saturating_sub(1)
    }

    fn needs_neutral_run(&self) -> bool {
        if self.runs.iter().any(|run| run.link.is_none()) {
            return false;
        }
        let first = self.runs[self.first_visible()].link;
        self.runs.iter().enumerate().any(|(i, run)| {
            let end = self
                .runs
                .get(i + 1)
                .map_or(self.text.len(), |next| next.source_start);
            run.source_start != end && run.link != first
        })
    }

    /// Keep the original clickable runs when the visible label (often a URL,
    /// file name, or product name) occurs exactly once on each side. Do not
    /// guess a new anchor for a translated, reordered or ambiguous label.
    fn preserved_link(&self, target: &str) -> Option<(Range<usize>, Range<usize>)> {
        // A synthetic neutral run can precede the last field if the field
        // continues into the next paragraph. Do not place a suffix there.
        if self
            .runs
            .last()
            .is_some_and(|r| matches!(r.node, TextNode::PlainRun(..)))
        {
            return None;
        }
        let first = self.runs.iter().position(|r| r.link.is_some())?;
        let end = self.runs.iter().rposition(|r| r.link.is_some())? + 1;
        let start = self.runs[first].source_start;
        let stop = self
            .runs
            .get(end)
            .map_or(self.text.len(), |r| r.source_start);
        let label = &self.text[start..stop];
        if label.trim().is_empty()
            || self.text.find(label) != self.text.rfind(label)
            || !whole_link_label(&self.text, start..stop)
            || self.runs[first..end]
                .iter()
                .any(|run| run.link != self.runs[first].link)
        {
            return None;
        }
        let left = target.find(label)?;
        let right = left + label.len();
        if target.rfind(label) != Some(left)
            || !whole_link_label(target, left..right)
            || (first == 0 && left != 0)
            || (end == self.runs.len() && right != target.len())
        {
            return None;
        }
        Some((first..end, left..right))
    }
}

// A unique substring can still be part of another word, address or path.
// Keep CJK adjacency and ordinary sentence punctuation, but never infer an
// anchor inside a larger token (e.g. Go in Google or a subdomain suffix).
fn whole_link_label(text: &str, label: Range<usize>) -> bool {
    let boundary = |ch: char| {
        ch.is_whitespace()
            || "()[]{}<>\"'“”‘’«»，。：；、？！（）《》「」".contains(ch)
            || matches!(ch, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}')
    };
    let mut after = text[label.end..].chars();
    text[..label.start].chars().next_back().is_none_or(boundary)
        && match after.next() {
            Some('.' | ',' | ':' | ';' | '?' | '!') => after
                .next()
                .is_none_or(|ch| !ch.is_alphanumeric() && boundary(ch)),
            next => next.is_none_or(boundary),
        }
}

impl OpenXmlDocument {
    pub fn extract(
        source: &Path,
        format: OfficeFormat,
        stop: &CancellationToken,
    ) -> Result<Self, DocsError> {
        let mut archive = open_archive(source)?;
        let mut parts = BTreeMap::new();
        let mut total = 0;
        for index in 0..archive.len() {
            check_cancel(stop)?;
            let mut file = archive.by_index(index).map_err(zip_error)?;
            let size = file.size();
            let mut reader = (&mut file).take(size + 1);
            if let Some(text_part) = format.part(&reader.get_ref().name().map_err(zip_error)?) {
                let mut xml = Vec::new();
                if read_entry(&mut reader, &mut xml, stop)? != size {
                    return Err(DocsError::InvalidOffice);
                }
                let (encoding, xml) = XmlEncoding::decode(xml)?;
                let units = parse_part(&xml, text_part, stop)?;
                total += units.len();
                if !units.is_empty() {
                    parts.insert(
                        index,
                        Part {
                            xml,
                            encoding,
                            units,
                        },
                    );
                }
            } else if read_entry(&mut reader, &mut io::sink(), stop)? != size {
                return Err(DocsError::InvalidOffice);
            }
        }
        Ok(Self {
            source: source.to_path_buf(),
            parts,
            total,
        })
    }

    pub fn unit_count(&self) -> usize {
        self.total
    }

    pub async fn translate<F, Fut>(
        &mut self,
        stop: &CancellationToken,
        mut translate: F,
    ) -> Result<(), DocsError>
    where
        F: FnMut(usize, usize, String) -> Fut,
        Fut: Future<Output = Result<String, DocsError>>,
    {
        for (index, unit) in self
            .parts
            .values_mut()
            .flat_map(|part| &mut part.units)
            .enumerate()
        {
            check_cancel(stop)?;
            unit.translated =
                Some(cancellable(stop, translate(index, self.total, unit.text.clone())).await?);
        }
        Ok(())
    }

    pub fn translated_units(&self) -> impl Iterator<Item = (&str, &str)> {
        self.parts
            .values()
            .flat_map(|part| &part.units)
            .filter_map(|unit| Some((unit.text.as_str(), unit.translated.as_deref()?)))
    }

    pub fn refill(self, output: &Path, stop: &CancellationToken) -> Result<(), DocsError> {
        let mut archive = open_archive(&self.source)?;
        let mut writer = ZipWriter::new(File::options().write(true).create_new(true).open(output)?);
        writer
            .set_raw_comment(archive.comment().into())
            .map_err(zip_error)?;
        let mut parts = self.parts;
        for index in 0..archive.len() {
            check_cancel(stop)?;
            let file = archive.by_index_raw(index).map_err(zip_error)?;
            if let Some(part) = parts.remove(&index) {
                let mut options = SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Deflated);
                if let Some(modified) = file.last_modified() {
                    options = options.last_modified_time(modified);
                }
                if let Some(mode) = file.unix_mode() {
                    options = options.unix_permissions(mode);
                }
                writer
                    .start_file(file.name().map_err(zip_error)?, options)
                    .map_err(zip_error)?;
                write_part(part, &mut writer, stop)?;
            } else {
                writer.raw_copy_file(file).map_err(zip_error)?;
            }
        }
        writer.finish().map_err(zip_error)?;
        Ok(())
    }
}

fn read_entry(
    reader: &mut impl Read,
    writer: &mut impl Write,
    stop: &CancellationToken,
) -> Result<u64, DocsError> {
    let mut buffer = [0; 32768];
    let mut total = 0;
    loop {
        check_cancel(stop)?;
        let n = reader
            .read(&mut buffer)
            .map_err(|_| DocsError::InvalidOffice)?;
        if n == 0 {
            return Ok(total);
        }
        writer.write_all(&buffer[..n])?;
        total += n as u64;
    }
}

fn zip_error(error: zip::result::ZipError) -> DocsError {
    match error {
        zip::result::ZipError::Io(error) if error.kind() != io::ErrorKind::InvalidData => {
            error.into()
        }
        _ => DocsError::InvalidOffice,
    }
}

fn open_archive(path: &Path) -> Result<ZipArchive<File>, DocsError> {
    let mut file = File::open(path)?;
    // Read the entry count before ZipArchive allocates and populates its index.
    let count = ZipIterable::try_new(&mut file, Config::default())
        .map_err(zip_error)?
        .len();
    if count > MAX_ENTRIES {
        return Err(DocsError::OfficeBudget);
    }
    let mut archive = ZipArchive::new(file).map_err(zip_error)?;
    if archive.len() != count {
        return Err(DocsError::InvalidOffice);
    }
    archive.validate_header_consistency().map_err(zip_error)?;
    let mut total = 0u64;
    let mut names = HashSet::new();
    for index in 0..archive.len() {
        let file = archive.by_index_raw(index).map_err(zip_error)?;
        let name = file.name().map_err(zip_error)?;
        let name_key = name.to_ascii_lowercase();
        if file.is_symlink()
            || file.enclosed_name().is_none()
            || name.contains(['\\', ':', '\0'])
            || name_key.ends_with("vbaproject.bin")
            || name
                .trim_end_matches('/')
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
            || !names.insert(name_key)
        {
            return Err(DocsError::InvalidOffice);
        }
        total = total.saturating_add(file.size());
        if total > MAX_UNCOMPRESSED {
            return Err(DocsError::OfficeBudget);
        }
    }
    Ok(archive)
}

fn write_part(
    part: Part,
    writer: &mut impl Write,
    stop: &CancellationToken,
) -> Result<(), DocsError> {
    let mut edits = Vec::new();
    for unit in part.units {
        let Some(translated) = &unit.translated else {
            continue;
        };
        // Echoes and non-translated cells must keep runs, tabs and hard breaks.
        if *translated == unit.text {
            continue;
        }
        let text: String = translated.chars().filter(|&ch| {
            matches!(ch, '\u{9}' | '\u{a}' | '\u{d}' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
        }).collect();
        let link = unit.preserved_link(&text);
        // When the label changed or cannot be located safely, place the
        // translation in an ordinary run, even if the paragraph starts with a
        // hyperlink. A standalone linked label has no ordinary text to move.
        let plain = unit
            .runs
            .iter()
            .position(|run| run.link.is_none())
            .unwrap_or_else(|| unit.first_visible());
        for (index, run) in unit.runs.into_iter().enumerate() {
            let replacement = match &link {
                Some((runs, _)) if runs.contains(&index) => continue,
                Some((runs, label)) if index == runs.end => &text[label.end..],
                Some((_, label)) if index == 0 => &text[..label.start],
                None if index == plain => &text,
                _ => "",
            };
            if replacement.is_empty() {
                if matches!(run.node, TextNode::Content) {
                    edits.push((run.bytes, Vec::new()));
                }
                continue;
            }
            if let Some(at) = run.space_at.filter(|_| replacement.trim() != replacement) {
                edits.push((at..at, b" xml:space=\"preserve\"".to_vec()));
            }
            let escaped = quick_xml::escape::escape(replacement);
            let value = match run.node {
                TextNode::Content => escaped.as_bytes().to_vec(),
                TextNode::Empty(name) => [b">", escaped.as_bytes(), b"</", &name, b">"].concat(),
                TextNode::PlainRun(p, inside_run) => {
                    let text = format!(r#"<{p}t xml:space="preserve">{escaped}</{p}t>"#);
                    if inside_run {
                        text.into_bytes()
                    } else {
                        format!("<{p}r>{text}</{p}r>").into_bytes()
                    }
                }
            };
            edits.push((run.bytes, value));
        }
    }
    edits.sort_by_key(|(range, _)| (range.start, range.end));
    let mut position = 0;
    match part.encoding {
        XmlEncoding::Utf8 => {}
        XmlEncoding::Utf16Le => writer.write_all(&[0xff, 0xfe])?,
        XmlEncoding::Utf16Be => writer.write_all(&[0xfe, 0xff])?,
    }
    for (range, value) in edits {
        check_cancel(stop)?;
        part.encoding
            .write(writer, &part.xml[position..range.start])?;
        part.encoding.write(writer, &value)?;
        position = range.end;
    }
    part.encoding.write(writer, &part.xml[position..])?;
    Ok(())
}

#[cfg(test)]
mod tests;
