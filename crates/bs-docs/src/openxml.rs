use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    future::Future,
    io::{self, Read, Write},
    ops::Range,
    path::{Path, PathBuf},
};

use quick_xml::{NsReader, events::Event, name::ResolveResult};
use tokio_util::sync::CancellationToken;
use zip::{
    ZipArchive, ZipWriter, read::Config, unstable::read::ZipIterable, write::SimpleFileOptions,
};

use crate::{
    DocsError,
    error::{cancellable, check_cancel},
};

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

struct TextRun {
    bytes: Range<usize>,
    empty_name: Option<Vec<u8>>,
    space_at: Option<usize>,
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

fn parse_part(
    xml: &[u8],
    part: TextPart,
    stop: &CancellationToken,
) -> Result<Vec<Unit>, DocsError> {
    // Splice text payloads so declarations, attributes and unrelated XML survive.
    let mut reader = NsReader::from_reader(xml);
    let mut depth = 0usize;
    let mut groups: Vec<(usize, Unit)> = Vec::new();
    let mut units = Vec::new();
    let mut run: Option<(usize, TextRun)> = None;
    let mut phonetic_depth = None;
    loop {
        check_cancel(stop)?;
        let start = reader.buffer_position() as usize;
        let (ns, event) = reader
            .read_resolved_event()
            .map_err(|_| DocsError::InvalidOffice)?;
        let in_namespace = part.namespace(ns);
        let end = reader.buffer_position() as usize;
        match event {
            Event::Start(e) => {
                if run.is_some() {
                    return Err(DocsError::InvalidOffice);
                }
                depth += 1;
                if in_namespace && e.local_name().as_ref() == part.unit() {
                    groups.push((depth, Unit::default()));
                } else if in_namespace
                    && e.local_name().as_ref() == b"rPh"
                    && matches!(part, TextPart::Shared | TextPart::Inline)
                {
                    phonetic_depth = Some(depth);
                } else if in_namespace
                    && e.local_name().as_ref() == b"t"
                    && !groups.is_empty()
                    && phonetic_depth.is_none()
                {
                    run = Some((
                        depth,
                        TextRun {
                            bytes: end..end,
                            empty_name: None,
                            space_at: space_at(&e, end - 1)?,
                        },
                    ));
                }
            }
            Event::Empty(e)
                if in_namespace && e.local_name().as_ref() == b"t" && phonetic_depth.is_none() =>
            {
                if let Some((_, group)) = groups.last_mut() {
                    group.runs.push(TextRun {
                        bytes: end - 2..end,
                        empty_name: Some(e.name().as_ref().to_vec()),
                        space_at: space_at(&e, end - 2)?,
                    });
                }
            }
            Event::End(_) => {
                if phonetic_depth == Some(depth) {
                    phonetic_depth = None;
                }
                if run.as_ref().is_some_and(|(level, _)| *level == depth) {
                    let (_, mut span) = run.take().expect("the text run is open");
                    span.bytes.end = start;
                    groups
                        .last_mut()
                        .expect("a text run has a unit")
                        .1
                        .runs
                        .push(span);
                }
                if groups.last().is_some_and(|(level, _)| *level == depth) {
                    let (_, group) = groups.pop().expect("the unit is open");
                    if !group.text.trim().is_empty() {
                        units.push(group);
                    }
                }
                depth = depth.checked_sub(1).ok_or(DocsError::InvalidOffice)?;
            }
            Event::Text(text) if run.is_some() => {
                groups
                    .last_mut()
                    .unwrap()
                    .1
                    .text
                    .push_str(&text.xml10_content().map_err(|_| DocsError::InvalidOffice)?);
            }
            Event::CData(text) if run.is_some() => {
                groups
                    .last_mut()
                    .unwrap()
                    .1
                    .text
                    .push_str(&text.xml10_content().map_err(|_| DocsError::InvalidOffice)?);
            }
            Event::GeneralRef(reference) if run.is_some() => {
                let group = &mut groups.last_mut().unwrap().1.text;
                if let Some(ch) = reference
                    .resolve_char_ref()
                    .map_err(|_| DocsError::InvalidOffice)?
                {
                    group.push(ch);
                } else {
                    let name = reference.decode().map_err(|_| DocsError::InvalidOffice)?;
                    group.push_str(
                        quick_xml::escape::resolve_xml_entity(&name)
                            .ok_or(DocsError::InvalidOffice)?,
                    );
                }
            }
            Event::DocType(_) => return Err(DocsError::InvalidOffice),
            Event::Eof if depth == 0 => break,
            Event::Eof => return Err(DocsError::InvalidOffice),
            _ => {}
        }
    }
    units.sort_by_key(|unit| unit.runs[0].bytes.start);
    Ok(units)
}

fn space_at(
    event: &quick_xml::events::BytesStart<'_>,
    position: usize,
) -> Result<Option<usize>, DocsError> {
    Ok(event
        .try_get_attribute("xml:space")
        .map_err(|_| DocsError::InvalidOffice)?
        .is_none()
        .then_some(position))
}

fn write_part(
    part: Part,
    writer: &mut impl Write,
    stop: &CancellationToken,
) -> Result<(), DocsError> {
    let mut edits = Vec::new();
    for unit in part.units {
        let Some(translated) = unit.translated else {
            continue;
        };
        let text: String = translated.chars().filter(|&ch| {
            matches!(ch, '\u{9}' | '\u{a}' | '\u{d}' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}')
        }).collect();
        let escaped = quick_xml::escape::escape(&text);
        for (index, run) in unit.runs.into_iter().enumerate() {
            if index != 0 {
                if run.empty_name.is_none() {
                    edits.push((run.bytes, Vec::new()));
                }
                continue;
            }
            if let Some(at) = run.space_at.filter(|_| text.trim() != text) {
                edits.push((at..at, b" xml:space=\"preserve\"".to_vec()));
            }
            let value = if let Some(name) = run.empty_name {
                [b">", escaped.as_bytes(), b"</", &name, b">"].concat()
            } else {
                escaped.as_bytes().to_vec()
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
