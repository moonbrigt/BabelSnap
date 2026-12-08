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
