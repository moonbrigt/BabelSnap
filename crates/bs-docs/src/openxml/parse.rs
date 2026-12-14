use super::{DocsError, TextNode, TextPart, TextRun, Unit, check_cancel};
use quick_xml::{NsReader, events::Event};
use tokio_util::sync::CancellationToken;

/// A field result can be a hyperlink even without w:hyperlink. Instructions
/// can span runs and paragraphs. Never treat a computed result (even a date
/// or page number) as a neutral container for unrelated translated prose.
#[derive(Default)]
struct WordRanges {
    wrappers: Vec<usize>,
    fields: Vec<WordField>,
    instructions: usize,
}

struct WordField {
    start: usize,
    instruction: bool,
}

impl WordRanges {
    // An opening byte offset identifies a range, including across paragraphs.
    fn current(&self) -> Option<usize> {
        self.wrappers
            .last()
            .copied()
            .max(self.fields.last().map(|field| field.start))
    }

    fn observe(
        &mut self,
        event: &Event<'_>,
        reader: &NsReader<&[u8]>,
        at: usize,
    ) -> Result<bool, DocsError> {
        let mut crossed = false;
        match event {
            Event::Start(e) if matches!(e.local_name().as_ref(), b"hyperlink" | b"fldSimple") => {
                self.wrappers.push(at);
            }
            Event::End(e) if matches!(e.local_name().as_ref(), b"hyperlink" | b"fldSimple") => {
                let previous = self.current();
                crossed = self.wrappers.pop() != previous;
            }
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == b"fldChar" => {
                for attr in e.attributes() {
                    let attr = attr.map_err(|_| DocsError::InvalidOffice)?;
                    let (ns, key) = reader.resolver().resolve_attribute(attr.key);
                    if key.as_ref() != b"fldCharType" || !TextPart::Word.namespace(ns) {
                        continue;
                    }
                    match attr
                        .decoded_and_normalized_value(
                            quick_xml::XmlVersion::Explicit1_0,
                            reader.decoder(),
                        )
                        .map_err(|_| DocsError::InvalidOffice)?
                        .as_ref()
                    {
                        "begin" => {
                            self.fields.push(WordField {
                                start: at,
                                instruction: true,
                            });
                            self.instructions += 1;
                        }
                        "separate" => {
                            if let Some(field) = self.fields.last_mut()
                                && std::mem::take(&mut field.instruction)
                            {
                                self.instructions -= 1;
                            }
                        }
                        "end" => {
                            let previous = self.current();
                            if let Some(field) = self.fields.pop() {
                                self.instructions -= usize::from(field.instruction);
                                crossed = Some(field.start) != previous;
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        Ok(crossed)
    }
}

#[derive(Clone, Copy)]
struct Insertion {
    range: Option<usize>,
    at: usize,
    inside_run: bool,
}

#[derive(Default)]
struct OpenUnit {
    depth: usize,
    unit: Unit,
    link: Option<usize>,
    slide_run: bool,
    crossed: bool,
    insertion: Option<Insertion>,
    between: Option<Insertion>,
}

impl OpenUnit {
    fn observe_slide(&mut self, event: &Event<'_>, depth: usize, at: usize) {
        match event {
            Event::Start(e) if matches!(e.local_name().as_ref(), b"r" | b"fld") => {
                self.slide_run = true;
                self.link = None;
            }
            Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                b"hlinkClick" | b"hlinkMouseOver" if self.slide_run => self.link = Some(at),
                b"endParaRPr" if self.depth == depth => {
                    self.insertion = Some(Insertion {
                        range: None,
                        at,
                        inside_run: false,
                    });
                }
                _ => {}
            },
            Event::End(e) if matches!(e.local_name().as_ref(), b"r" | b"fld") => {
                self.slide_run = false;
                self.link = None;
            }
            _ => {}
        }
    }

    fn word_boundary(&mut self, event: &Event<'_>, depth: usize, at: usize, range: Option<usize>) {
        if self.unit.text.is_empty() {
            return;
        }
        if self.depth == depth
            && matches!(event, Event::End(_))
            && range.is_none()
            && self.between.is_some_and(|s| s.range.is_none())
        {
            self.between = Some(Insertion {
                range,
                at,
                inside_run: false,
            });
        }
        let inside_run = match event {
            Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                b"fldChar" | b"t" => true,
                b"hyperlink" | b"fldSimple" | b"r" => false,
                _ => return,
            },
            _ => return,
        };
        // Across adjacent fields the oldest range still open *between*
        // visible runs is their common container (often a multi-page TOC).
        // Prefer a whole run over inserting text inside an existing run.
        if self
            .insertion
            .is_none_or(|prev| (range, inside_run) < (prev.range, prev.inside_run))
        {
            self.insertion = Some(Insertion {
                range,
                at,
                inside_run,
            });
        }
    }

    // A field can start inside a hyperlink and end outside it. In such a
    // paragraph there is no reliable nesting order. Keep each text payload
    // inside its original boundaries, never guessing a shared destination.
    fn separate_runs(self, units: &mut Vec<Unit>) {
        let mut runs = self.unit.runs.into_iter().peekable();
        while let Some(mut run) = runs.next() {
            let end = runs
                .peek()
                .map_or(self.unit.text.len(), |next| next.source_start);
            let text = &self.unit.text[run.source_start..end];
            if !text.trim().is_empty() {
                run.source_start = 0;
                units.push(Unit {
                    text: text.to_owned(),
                    runs: vec![run],
                    translated: None,
                });
            }
        }
    }

    fn finish(mut self, name: &[u8], at: usize) -> Result<Option<Unit>, DocsError> {
        if self.unit.text.trim().is_empty() {
            return Ok(None);
        }
        // Adjacent links have no neutral run. If the translation changes,
        // never assign it all to the first destination.
        if self.unit.needs_neutral_run() {
            let prefix = std::str::from_utf8(name)
                .ok()
                .and_then(|name| name.strip_suffix('p'))
                .ok_or(DocsError::InvalidOffice)?;
            let slot = self.between.or(self.insertion);
            let at = slot.map_or(at, |s| s.at);
            let inside_run = slot.is_some_and(|s| s.inside_run);
            // If part of the text already sits directly in the common
            // enclosing field, keep its formatting and XML location.
            if let Some(outer) = slot.and_then(|s| s.range)
                && self.unit.runs.iter().any(|run| run.link == Some(outer))
            {
                for run in &mut self.unit.runs {
                    if run.link == Some(outer) {
                        run.link = None;
                    }
                }
                return Ok(Some(self.unit));
            }
            self.unit.runs.push(TextRun {
                bytes: at..at,
                node: TextNode::PlainRun(prefix.to_owned(), inside_run),
                space_at: None,
                source_start: self.unit.text.len(),
                link: None,
            });
        }
        Ok(Some(self.unit))
    }
}

pub(super) fn parse_part(
    xml: &[u8],
    part: TextPart,
    stop: &CancellationToken,
) -> Result<Vec<Unit>, DocsError> {
    // Splice text payloads so declarations, attributes and unrelated XML survive.
    let mut reader = NsReader::from_reader(xml);
    let mut depth = 0usize;
    let mut groups: Vec<OpenUnit> = Vec::new();
    let mut units = Vec::new();
    let mut run: Option<(usize, TextRun)> = None;
    let mut phonetic_depth = None;
    let mut word = WordRanges::default();
    loop {
        check_cancel(stop)?;
        let start = reader.buffer_position() as usize;
        let (ns, event) = reader
            .read_resolved_event()
            .map_err(|_| DocsError::InvalidOffice)?;
        let in_namespace = part.namespace(ns);
        let end = reader.buffer_position() as usize;
        if in_namespace && matches!(part, TextPart::Word) {
            if word.instructions == 0
                && let Some(group) = groups.last_mut()
            {
                group.word_boundary(&event, depth, start, word.current());
            }
            let crossed = word.observe(&event, &reader, start)?;
            if let Some(group) = groups.last_mut() {
                group.crossed |= crossed;
                group.link = word.current();
            }
        } else if in_namespace
            && matches!(part, TextPart::Slide)
            && let Some(group) = groups.last_mut()
        {
            group.observe_slide(&event, depth, start);
        }
        match event {
            Event::Start(e) => {
                if run.is_some() {
                    return Err(DocsError::InvalidOffice);
                }
                depth += 1;
                if in_namespace && e.local_name().as_ref() == part.unit() {
                    groups.push(OpenUnit {
                        depth,
                        link: word.current(),
                        ..OpenUnit::default()
                    });
                } else if in_namespace
                    && e.local_name().as_ref() == b"rPh"
                    && matches!(part, TextPart::Shared | TextPart::Inline)
                {
                    phonetic_depth = Some(depth);
                } else if in_namespace
                    && e.local_name().as_ref() == b"t"
                    && phonetic_depth.is_none()
                    && word.instructions == 0
                    && let Some(group) = groups.last()
                {
                    run = Some((
                        depth,
                        TextRun {
                            bytes: end..end,
                            node: TextNode::Content,
                            space_at: space_at(&e, end - 1)?,
                            source_start: group.unit.text.len(),
                            link: group.link,
                        },
                    ));
                }
            }
            Event::Empty(e)
                if in_namespace
                    && e.local_name().as_ref() == b"t"
                    && phonetic_depth.is_none()
                    && word.instructions == 0 =>
            {
                if let Some(group) = groups.last_mut() {
                    group.unit.runs.push(TextRun {
                        bytes: end - 2..end,
                        node: TextNode::Empty(e.name().as_ref().to_vec()),
                        space_at: space_at(&e, end - 2)?,
                        source_start: group.unit.text.len(),
                        link: group.link,
                    });
                }
            }
            Event::End(e) => {
                if phonetic_depth == Some(depth) {
                    phonetic_depth = None;
                }
                if run.as_ref().is_some_and(|(level, _)| *level == depth) {
                    let (_, mut span) = run.take().expect("the text run is open");
                    span.bytes.end = start;
                    let group = groups.last_mut().expect("a text run has a unit");
                    if span.source_start < group.unit.text.len() {
                        group.between = group.insertion;
                    }
                    group.unit.runs.push(span);
                }
                if let Some(group) = groups.pop_if(|group| group.depth == depth) {
                    if group.crossed {
                        group.separate_runs(&mut units);
                    } else if let Some(unit) = group.finish(e.name().as_ref(), start)? {
                        units.push(unit);
                    }
                }
                depth = depth.checked_sub(1).ok_or(DocsError::InvalidOffice)?;
            }
            Event::Text(text) if run.is_some() => {
                groups
                    .last_mut()
                    .unwrap()
                    .unit
                    .text
                    .push_str(&text.xml10_content().map_err(|_| DocsError::InvalidOffice)?);
            }
            Event::CData(text) if run.is_some() => {
                groups
                    .last_mut()
                    .unwrap()
                    .unit
                    .text
                    .push_str(&text.xml10_content().map_err(|_| DocsError::InvalidOffice)?);
            }
            Event::GeneralRef(reference) if run.is_some() => {
                let group = &mut groups.last_mut().unwrap().unit.text;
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
            // An unfinished instruction could hide all subsequent paragraphs.
            Event::Eof if depth == 0 && word.instructions == 0 => break,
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
