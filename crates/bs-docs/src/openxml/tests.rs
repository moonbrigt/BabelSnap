use super::*;

const WORD: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const DRAWING: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const SHEET: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";

fn package(path: &Path, entries: &[(&str, &str)]) {
    let mut zip = ZipWriter::new(File::create(path).unwrap());
    for &(name, text) in entries {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

fn text(archive: &mut ZipArchive<File>, name: &str) -> String {
    let mut output = String::new();
    archive
        .by_name(name)
        .unwrap()
        .read_to_string(&mut output)
        .unwrap();
    output
}

#[tokio::test]
async fn roundtrip_preserves_parts_and_run_styles() {
    let doc = format!(
        "<w:document xmlns:w=\"{WORD}\"><w:body><w:p><w:r><w:rPr><w:b/></w:rPr><w:t/></w:r><w:r><w:t>A &amp; </w:t></w:r><w:r><w:t><![CDATA[B]]></w:t></w:r></w:p></w:body></w:document>"
    );
    let header =
        format!("<h:hdr xmlns:h=\"{WORD}\"><h:p><h:r><h:t>Header</h:t></h:r></h:p></h:hdr>");
    let ppt = format!(
        "<root xmlns:a=\"{DRAWING}\"><a:p><a:r><a:rPr b=\"1\"/><a:t>A &#38; B</a:t></a:r></a:p></root>"
    );
    let shared = format!(
        "<sst xmlns=\"{SHEET}\" count=\"1\" uniqueCount=\"1\"><si><r><rPr><b/></rPr><t>A &amp; </t></r><r><t>B</t></r><rPh sb=\"0\" eb=\"1\"><t>phonetic</t></rPh></si></sst>"
    );
    let inline = format!(
        "<worksheet xmlns=\"{SHEET}\"><sheetData><row><c r=\"A1\" t=\"inlineStr\"><is><t>Inline</t></is></c><c r=\"B1\" t=\"s\"><v>0</v></c><c r=\"C1\"><f>SUM(A2:A3)</f><v>42</v></c></row></sheetData></worksheet>"
    );
    let cases = [
        (
            OfficeFormat::Word,
            "word/document.xml",
            doc.as_str(),
            Some(("word/header1.xml", header.as_str(), "Header")),
            "<w:rPr><w:b/></w:rPr>",
        ),
        (
            OfficeFormat::PowerPoint,
            "ppt/slides/slide1.xml",
            ppt.as_str(),
            None,
            "<a:rPr b=\"1\"/>",
        ),
        (
            OfficeFormat::Excel,
            "xl/sharedStrings.xml",
            shared.as_str(),
            Some(("xl/worksheets/sheet1.xml", inline.as_str(), "Inline")),
            "<rPr><b/></rPr>",
        ),
    ];
    for (format, part, original, extra, style) in cases {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.zip");
        let output = dir.path().join("out.zip");
        let mut entries = vec![
            ("[Content_Types].xml", "<Types/>"),
            (part, original),
            ("other.bin", "untouched"),
        ];
        if let Some((name, xml, _)) = extra {
            entries.push((name, xml));
        }
        package(&input, &entries);
        let stop = CancellationToken::new();
        let mut extracted = OpenXmlDocument::extract(&input, format, &stop).unwrap();
        let units = 1 + usize::from(extra.is_some());
        assert_eq!(extracted.unit_count(), units);
        extracted
            .translate(&stop, |index, total, text| async move {
                assert_eq!(total, units);
                assert_eq!(
                    text,
                    if index == 0 {
                        "A & B"
                    } else {
                        extra.unwrap().2
                    }
                );
                Ok(" 译文 & <한글> ".into())
            })
            .await
            .unwrap();
        extracted.refill(&output, &stop).unwrap();
        let mut result = ZipArchive::new(File::open(output).unwrap()).unwrap();
        let changed = text(&mut result, part);
        assert!(changed.contains(style), "{changed}");
        assert!(
            changed.contains("xml:space=\"preserve\"> 译文 &amp; &lt;한글&gt; "),
            "{changed}"
        );
        assert_eq!(text(&mut result, "other.bin"), "untouched");
        if matches!(format, OfficeFormat::Word) {
            assert!(changed.contains("<w:t></w:t>"), "{changed}");
        }
        if matches!(format, OfficeFormat::Excel) {
            assert!(changed.contains("<t>phonetic</t>"));
            let sheet = text(&mut result, "xl/worksheets/sheet1.xml");
            assert!(
                sheet.contains("译文")
                    && sheet.contains("<v>0</v>")
                    && sheet.contains("<f>SUM(A2:A3)</f><v>42</v>")
            );
        }
    }
}

#[tokio::test]
async fn narrow_slide_and_worksheet_keep_the_complete_text_and_original_geometry() {
    let extent = r#"<a:ext cx="300000" cy="100000"/>"#;
    let fit = r#"<a:bodyPr wrap="square"><a:normAutofit/></a:bodyPr>"#;
    let slide = format!(
        r#"<root xmlns:a="{DRAWING}"><a:xfrm>{extent}</a:xfrm>{fit}<a:p><a:r><a:t>Stop</a:t></a:r></a:p></root>"#
    );
    let column = r#"<col min="1" max="1" width="4" customWidth="1"/>"#;
    let formula = r#"<c r="B1"><f>SUM(B2:B3)</f><v>24</v></c>"#;
    let sheet = format!(
        r#"<worksheet xmlns="{SHEET}"><cols>{column}</cols><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Stop</t></is></c>{formula}</row></sheetData></worksheet>"#
    );
    for (format, name, xml, expected) in [
        (
            OfficeFormat::PowerPoint,
            "ppt/slides/slide1.xml",
            slide,
            [extent, fit],
        ),
        (
            OfficeFormat::Excel,
            "xl/worksheets/sheet1.xml",
            sheet,
            [column, formula],
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("narrow.zip");
        let output = dir.path().join("refilled.zip");
        let stop = CancellationToken::new();
        let translated = "请停止上传，等待空间恢复至 40 GB 后再继续。";
        package(&input, &[(name, &xml)]);
        let mut doc = OpenXmlDocument::extract(&input, format, &stop).unwrap();
        doc.translate(&stop, |_, count, source| async move {
            assert_eq!(count, 1);
            assert_eq!(source, "Stop");
            Ok(translated.to_owned())
        })
        .await
        .unwrap();
        doc.refill(&output, &stop).unwrap();
        let mut zip = ZipArchive::new(File::open(&output).unwrap()).unwrap();
        let changed = text(&mut zip, name);
        assert!(expected.iter().all(|s| changed.contains(s)), "{changed}");
        let reopened = OpenXmlDocument::extract(&output, format, &stop).unwrap();
        assert_eq!(reopened.parts[&0].units[0].text, translated);
    }
}

#[test]
fn rejects_traversal_and_entry_and_uncompressed_budgets() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("invalid.docx");
    let stop = CancellationToken::new();
    package(&input, &[("word/../outside.xml", "test")]);
    assert!(matches!(
        OpenXmlDocument::extract(&input, OfficeFormat::Word, &stop),
        Err(DocsError::InvalidOffice)
    ));
    package(&input, &[("word/VbaProject.BIN", "test")]);
    assert!(matches!(
        OpenXmlDocument::extract(&input, OfficeFormat::Word, &stop),
        Err(DocsError::InvalidOffice)
    ));

    let mut zip = ZipWriter::new(File::create(&input).unwrap());
    for i in 0..=MAX_ENTRIES {
        zip.start_file(format!("{i}.xml"), SimpleFileOptions::default())
            .unwrap();
    }
    zip.finish().unwrap();
    assert!(matches!(
        OpenXmlDocument::extract(&input, OfficeFormat::Word, &stop),
        Err(DocsError::OfficeBudget)
    ));

    // A highly compressed member still counts against its full uncompressed size.
    let mut zip = ZipWriter::new(File::create(&input).unwrap());
    zip.start_file(
        "word/document.xml",
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
    )
    .unwrap();
    let data = vec![0; 1024 * 1024];
    for _ in 0..=MAX_UNCOMPRESSED / data.len() as u64 {
        zip.write_all(&data).unwrap();
    }
    zip.finish().unwrap();
    assert!(matches!(
        OpenXmlDocument::extract(&input, OfficeFormat::Word, &stop),
        Err(DocsError::OfficeBudget)
    ));
}

#[tokio::test]
async fn preserves_utf16_byte_order_and_xml_declaration() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("utf16.docx");
    let output = dir.path().join("translated.docx");
    let part = "word/document.xml";
    let mut archive = ZipWriter::new(File::create(&input).unwrap());
    archive
        .start_file(part, SimpleFileOptions::default())
        .unwrap();
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-16\"?><w:document xmlns:w=\"{WORD}\"><w:p><w:r><w:t>你好</w:t></w:r></w:p></w:document>"
    );
    archive.write_all(&[0xfe, 0xff]).unwrap();
    for word in xml.encode_utf16() {
        archive.write_all(&word.to_be_bytes()).unwrap();
    }
    archive.finish().unwrap();
    let stop = CancellationToken::new();
    let mut document = OpenXmlDocument::extract(&input, OfficeFormat::Word, &stop).unwrap();
    assert_eq!(document.unit_count(), 1);
    document
        .translate(&stop, |_, _, text| async move {
            assert_eq!(text, "你好");
            Ok("한글 & English".into())
        })
        .await
        .unwrap();
    document.refill(&output, &stop).unwrap();
    let mut archive = ZipArchive::new(File::open(output).unwrap()).unwrap();
    let mut bytes = Vec::new();
    archive
        .by_name(part)
        .unwrap()
        .read_to_end(&mut bytes)
        .unwrap();
    assert!(bytes.starts_with(&[0xfe, 0xff]));
    let (_, decoded) = XmlEncoding::decode(bytes).unwrap();
    assert_eq!(
        String::from_utf8(decoded).unwrap(),
        xml.replace("你好", "한글 &amp; English")
    );
}

#[tokio::test]
async fn linked_label_stays_clickable_and_echo_preserves_breaks() {
    let word = format!(
        r#"<w:document xmlns:w="{WORD}" xmlns:r="urn:rels"><w:p><w:r><w:t>Read </w:t></w:r><w:hyperlink r:id="rId1"><w:r><w:t>example.</w:t></w:r><w:r><w:t>org</w:t></w:r></w:hyperlink><w:r><w:t> now.</w:t></w:r></w:p><w:p><w:r><w:t>Hello</w:t><w:tab/><w:t>world</w:t><w:br/><w:t>Keep</w:t></w:r></w:p></w:document>"#
    );
    let slide = format!(
        r#"<root xmlns:a="{DRAWING}" xmlns:r="urn:rels"><a:p><a:r><a:t>Read </a:t></a:r><a:r><a:rPr><a:hlinkClick r:id="rId1"/></a:rPr><a:t>example.org</a:t></a:r><a:r><a:t> now.</a:t></a:r></a:p></root>"#
    );
    let stop = CancellationToken::new();
    for (format, name, xml, label) in [
        (
            OfficeFormat::Word,
            "word/document.xml",
            word,
            "<w:t>example.</w:t></w:r><w:r><w:t>org</w:t>",
        ),
        (
            OfficeFormat::PowerPoint,
            "ppt/slides/slide1.xml",
            slide,
            "<a:t>example.org</a:t>",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("in.zip");
        let output = dir.path().join("out.zip");
        package(&input, &[(name, &xml)]);
        let mut doc = OpenXmlDocument::extract(&input, format, &stop).unwrap();
        doc.translate(&stop, |index, _, source| async move {
            if index == 0 {
                assert_eq!(source, "Read example.org now.");
                Ok("请阅读 example.org 文档。".into())
            } else {
                Ok(source)
            }
        })
        .await
        .unwrap();
        doc.refill(&output, &stop).unwrap();
        let mut zip = ZipArchive::new(File::open(&output).unwrap()).unwrap();
        let changed = text(&mut zip, name);
        assert!(changed.contains(label));
        assert!(changed.contains(">请阅读 <") && changed.contains("> 文档。<"));
        if matches!(format, OfficeFormat::Word) {
            assert!(
                changed.contains("<w:t>Hello</w:t><w:tab/><w:t>world</w:t><w:br/><w:t>Keep</w:t>")
            );
        }
    }
}

#[test]
fn a_link_does_not_spread_to_a_neighbor_or_a_repeated_label() {
    let xml = format!(
        r#"<root xmlns:a="{DRAWING}" xmlns:r="urn:rels"><a:p><a:r><a:t>See </a:t></a:r><a:r><a:rPr><a:hlinkClick r:id="rId1"/></a:rPr><a:t>指南</a:t></a:r><a:fld id="field"><a:t> today.</a:t></a:fld></a:p></root>"#
    );
    let parsed = parse_part(xml.as_bytes(), TextPart::Slide, &CancellationToken::new()).unwrap();
    let unit = &parsed[0];
    assert_eq!(unit.text, "See 指南 today.");
    let target = "请查看这份指南。";
    let (runs, text) = unit.preserved_link(target).unwrap();
    assert_eq!(runs, 1..2);
    assert_eq!(&target[text], "指南");
    assert!(unit.preserved_link("请查看这份手册。").is_none());
    assert!(unit.preserved_link("请查看指南或下载指南。").is_none());
}

#[tokio::test]
async fn docx_and_pptx_reopen_without_clickable_substrings_or_paragraphs() {
    // Prefix, linked source, suffix, translation, expected clickable text.
    let cases = [
        (
            "Read ",
            "example.org",
            " now",
            "请访问 new.example.org 网页。",
            "",
        ),
        (
            "Read ",
            "example.org",
            " now",
            "请访问 example.org.cn 网页。",
            "",
        ),
        (
            "Read ",
            "example.org",
            " now",
            "请访问 example.org/other 网页。",
            "",
        ),
        (
            "Read new.",
            "example.org",
            " now",
            "请访问 example.org 网页。",
            "",
        ),
        ("Try ", "Go", " now", "请试用 Google 搜索。", ""),
        ("", "Help", " opens this guide", "帮助会打开这份指南。", ""),
        ("", "Go", " opens the page", "Go 或 Go 均可。", ""),
        ("", "Go", " opens the page", "要打开网页，请使用 Go。", ""),
        ("", "Go", " opens the page", "Go 可打开网页。", "Go"),
        ("", "Help", "", "帮助", "帮助"),
        (
            "Read ",
            "example.org",
            " now",
            "Visit example.org.",
            "example.org",
        ),
    ];
    for (format, name, ext, prefix, namespace) in [
        (OfficeFormat::Word, "word/document.xml", "docx", "w", WORD),
        (
            OfficeFormat::PowerPoint,
            "ppt/slides/slide1.xml",
            "pptx",
            "a",
            DRAWING,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join(format!("source.{ext}"));
        let output = dir.path().join(format!("result.{ext}"));
        let rel_name = if matches!(format, OfficeFormat::Word) {
            "word/_rels/document.xml.rels"
        } else {
            "ppt/slides/_rels/slide1.xml.rels"
        };
        let relations = r#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org" TargetMode="External"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink" Target="https://example.org/help" TargetMode="External"/></Relationships>"#;
        let mut xml = format!(
            r#"<root xmlns:{prefix}="{namespace}" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">"#
        );
        let run = |text: &str| format!("<{prefix}:r><{prefix}:t>{text}</{prefix}:t></{prefix}:r>");
        let anchor = |label: &str, id: u8| {
            if matches!(format, OfficeFormat::Word) {
                format!(
                    r#"<w:hyperlink r:id="rId{id}">{}</w:hyperlink>"#,
                    run(label)
                )
            } else {
                format!(
                    r#"<a:r><a:rPr><a:hlinkClick r:id="rId{id}"/></a:rPr><a:t>{label}</a:t></a:r>"#
                )
            }
        };
        for (before, label, after, _, _) in cases {
            xml.push_str(&format!("<{prefix}:p>"));
            if !before.is_empty() {
                xml.push_str(&run(before));
            }
            xml.push_str(&anchor(label, 1));
            if !after.is_empty() {
                xml.push_str(&run(after));
            }
            xml.push_str(&format!("</{prefix}:p>"));
        }
        let adjacent = "前往 & 帮助";
        xml.push_str(&format!(
            "<{prefix}:p>{}{}",
            anchor("Go", 1),
            anchor("Help", 2)
        ));
        if matches!(format, OfficeFormat::PowerPoint) {
            xml.push_str("<a:endParaRPr/>");
        }
        xml.push_str(&format!("</{prefix}:p>"));
        xml.push_str("</root>");
        package(&input, &[(name, &xml), (rel_name, relations)]);
        let stop = CancellationToken::new();
        let mut doc = OpenXmlDocument::extract(&input, format, &stop).unwrap();
        doc.translate(&stop, |index, _, _| async move {
            Ok(cases.get(index).map_or(adjacent, |case| case.3).to_owned())
        })
        .await
        .unwrap();
        doc.refill(&output, &stop).unwrap();
        let mut zip = ZipArchive::new(File::open(&output).unwrap()).unwrap();
        assert_eq!(text(&mut zip, rel_name), relations);
        let changed = text(&mut zip, name);
        assert_eq!(changed.matches(r#"r:id="rId1""#).count(), cases.len() + 1);
        assert_eq!(changed.matches(r#"r:id="rId2""#).count(), 1);
        if matches!(format, OfficeFormat::PowerPoint) {
            assert!(changed.contains("前往 &amp; 帮助</a:t></a:r><a:endParaRPr/></a:p>"));
        }
        let reopened = OpenXmlDocument::extract(&output, format, &stop).unwrap();
        let units = &reopened.parts[&0].units;
        assert_eq!(units.len(), cases.len() + 1);
        let checks = cases
            .into_iter()
            .map(|case| (case.3, case.4))
            .chain([(adjacent, "")]);
        for (unit, (translation, expected)) in units.iter().zip(checks) {
            assert_eq!(unit.text, translation);
            let mut clickable = String::new();
            for (index, run) in unit.runs.iter().enumerate() {
                if run.link.is_some() {
                    let end = unit
                        .runs
                        .get(index + 1)
                        .map_or(unit.text.len(), |next| next.source_start);
                    clickable.push_str(&unit.text[run.source_start..end]);
                }
            }
            assert_eq!(clickable, expected, "{ext}: {translation}");
        }
    }
}

#[tokio::test]
async fn word_fields_never_receive_the_rest_of_a_translated_paragraph() {
    let simple = r#"<w:fldSimple w:instr=' HYPERLINK "https://example.invalid/b" '><w:r><w:t>Go</w:t></w:r></w:fldSimple>"#;
    let complex = r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText>HYPER</w:instrText></w:r><w:r><w:instrText>LINK "https://example.invalid/c"</w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Go</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#;
    let explicit = r#"<w:hyperlink r:id="rId1"><w:r><w:t>Go</w:t></w:r></w:hyperlink>"#;
    for field in [simple, complex] {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("links.docx");
        let output = dir.path().join("result.docx");
        let stop = CancellationToken::new();
        let name = "word/document.xml";
        let xml = format!(
            r#"<w:document xmlns:w="{WORD}" xmlns:r="urn:rels"><w:p>{explicit}{field}</w:p><w:p>{field}<w:r><w:t> Home</w:t></w:r></w:p><w:p>{field}</w:p><w:p>{field}{explicit}</w:p></w:document>"#
        );
        package(&input, &[(name, &xml)]);
        let mut doc = OpenXmlDocument::extract(&input, OfficeFormat::Word, &stop).unwrap();
        doc.translate(&stop, |i, _, source| async move {
            assert_eq!(source, ["GoGo", "Go Home", "Go", "GoGo"][i]);
            Ok(["前往首页或查看帮助", "打开首页", "前往", "GoGo"][i].into())
        })
        .await
        .unwrap();
        doc.refill(&output, &stop).unwrap();
        let mut zip = ZipArchive::new(File::open(&output).unwrap()).unwrap();
        let changed = text(&mut zip, name);
        let cleared = field.replace(">Go<", "><");
        let cleared_explicit = explicit.replace(">Go<", "><");
        assert!(changed.contains(&format!("{cleared_explicit}{cleared}<w:r><w:t xml:space=\"preserve\">前往首页或查看帮助</w:t></w:r></w:p>")), "{changed}");
        assert!(changed.contains(&format!("{cleared}<w:r><w:t>打开首页</w:t></w:r></w:p>")));
        assert!(changed.contains(&field.replace(">Go<", ">前往<")));
        assert!(changed.contains(&format!("{field}{explicit}</w:p>")));
    }
}

#[tokio::test]
async fn spanning_fields_keep_toc_entries_and_never_move_prose_into_a_nested_link() {
    let begin = |field: &str| {
        format!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/><w:instrText>{field}</w:instrText><w:fldChar w:fldCharType="separate"/></w:r>"#
        )
    };
    let toc = begin("TOC");
    let inner = begin("HYPERLINK");
    let end = r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#;
    let link = r#"<w:hyperlink r:id="rId7"><w:r><w:t>Help</w:t></w:r></w:hyperlink>"#;
    let empty = format!("{}{end}", begin("XE"));
    let xml = format!(
        r#"<w:document xmlns:w="{WORD}" xmlns:r="urn:rels"><w:p>{toc}{link}</w:p><w:p>{link}{empty}</w:p><w:p>{link}{end}</w:p><w:p>{toc}{inner}</w:p><w:p><w:r><w:t>Go</w:t></w:r>{end}<w:r><w:t> Home</w:t></w:r>{end}</w:p><w:p>{inner}</w:p><w:p><w:r><w:t>Go</w:t></w:r>{end}<w:r><w:t> Home</w:t></w:r></w:p></w:document>"#
    );
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("toc.docx");
    let output = dir.path().join("out.docx");
    let stop = CancellationToken::new();
    let name = "word/document.xml";
    package(&input, &[(name, &xml)]);
    let mut doc = OpenXmlDocument::extract(&input, OfficeFormat::Word, &stop).unwrap();
    doc.translate(&stop, |i, total, source| async move {
        assert_eq!(total, 5);
        assert_eq!(source, if i < 3 { "Help" } else { "Go Home" });
        Ok(if i < 3 { "帮助" } else { "打开首页" }.into())
    })
    .await
    .unwrap();
    doc.refill(&output, &stop).unwrap();
    let mut zip = ZipArchive::new(File::open(&output).unwrap()).unwrap();
    let changed = text(&mut zip, name);
    let label = link.replace(">Help<", ">帮助<");
    assert!(changed.contains(&format!(
        "{toc}{label}</w:p><w:p>{label}{empty}</w:p><w:p>{label}{end}"
    )));
    assert_eq!(changed.matches(">打开首页<").count(), 2);
    assert_eq!(
        changed
            .matches(&format!("<w:r><w:t></w:t></w:r>{end}"))
            .count(),
        2
    );
    assert!(changed.contains(&format!(">打开首页</w:t></w:r>{end}</w:p>")));
    let reopened = OpenXmlDocument::extract(&output, OfficeFormat::Word, &stop).unwrap();
    assert_eq!(reopened.unit_count(), 5);
}

#[test]
fn hover_ranges_are_scoped_to_slide_runs_with_visible_labels() {
    let xml = format!(
        r#"<root xmlns:a="{DRAWING}" xmlns:r="urn:rels"><a:p><a:r><a:rPr><a:hlinkMouseOver r:id="hover"/></a:rPr><a:t>Help</a:t></a:r><a:r><a:t> here</a:t></a:r></a:p><a:p><a:r><a:rPr><a:hlinkClick r:id="click"/></a:rPr><a:t>Help</a:t></a:r><a:endParaRPr><a:hlinkMouseOver r:id="unrelated"/></a:endParaRPr></a:p></root>"#
    );
    let units = parse_part(xml.as_bytes(), TextPart::Slide, &CancellationToken::new()).unwrap();
    assert_eq!(units.len(), 2);
    assert!(units[0].runs[0].link.is_some());
    assert!(units[0].runs[1].link.is_none());
    assert_eq!(units[1].runs.len(), 1);
    assert!(units[1].runs[0].link.is_some());
}

#[tokio::test]
async fn crossed_ranges_are_isolated_and_field_instructions_are_not_translation_input() {
    let begin = r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#;
    let sep = r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#;
    let end = r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#;
    let open = r#"<w:hyperlink r:id="rId7">"#;
    let instruction = format!(
        r#"{begin}<w:r><w:instrText> HYPERLINK "https://example.invalid/b" </w:instrText></w:r>{sep}"#
    );
    let condition = format!(
        r#"{begin}<w:r><w:instrText> IF </w:instrText></w:r><w:fldSimple w:instr=" MERGEFIELD Country "><w:r><w:t>CN</w:t></w:r></w:fldSimple><w:r><w:instrText> = "CN" "Help" "Else" </w:instrText></w:r>{sep}"#
    );
    let go = "<w:r><w:t>Go</w:t></w:r>";
    let home = "<w:r><w:t>Home</w:t></w:r>";
    let help = "<w:r><w:t>Help</w:t></w:r>";
    let sample = |go: &str, home: &str, help: &str| {
        format!(
            r#"<w:document xmlns:w="{WORD}" xmlns:r="urn:rels"><w:p>{open}{go}{instruction}</w:hyperlink>{home}{end}</w:p><w:p>{instruction}{go}{open}{end}{home}</w:hyperlink></w:p><w:p>{condition}{open}{help}</w:hyperlink>{end}</w:p></w:document>"#
        )
    };
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("cross.docx");
    let output = dir.path().join("out.docx");
    let stop = CancellationToken::new();
    let name = "word/document.xml";
    package(&input, &[(name, &sample(go, home, help))]);
    let mut doc = OpenXmlDocument::extract(&input, OfficeFormat::Word, &stop).unwrap();
    doc.translate(&stop, |i, total, source| async move {
        assert_eq!(total, 5);
        assert_eq!(source, ["Go", "Home", "Go", "Home", "Help"][i]);
        Ok(["前往", "主页", "前往", "主页", "帮助"][i].into())
    })
    .await
    .unwrap();
    doc.refill(&output, &stop).unwrap();
    let mut zip = ZipArchive::new(File::open(&output).unwrap()).unwrap();
    assert_eq!(
        text(&mut zip, name),
        sample(
            &go.replace("Go", "前往"),
            &home.replace("Home", "主页"),
            &help.replace("Help", "帮助")
        )
    );
}

#[test]
fn an_unfinished_field_instruction_cannot_silently_hide_later_paragraphs() {
    let xml = format!(
        r#"<w:document xmlns:w="{WORD}"><w:p><w:r><w:t>One</w:t><w:fldChar w:fldCharType="begin"/><w:instrText>IF</w:instrText></w:r></w:p><w:p><w:r><w:t>Two</w:t></w:r></w:p></w:document>"#
    );
    assert!(matches!(
        parse_part(xml.as_bytes(), TextPart::Word, &CancellationToken::new()),
        Err(DocsError::InvalidOffice)
    ));
}
