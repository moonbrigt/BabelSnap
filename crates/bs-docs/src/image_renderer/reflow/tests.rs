use super::*;
use bs_core::OcrQuad;

fn line(text: &str, x: u32, y: u32, w: u32, h: u32) -> OcrLine {
    OcrLine {
        text: text.into(),
        bounds: OcrQuad::from_rect(f64::from(x), f64::from(y), f64::from(w), f64::from(h)),
        confidence: None,
    }
}

fn solid(image: &mut RgbaImage, x: u32, y: u32, w: u32, h: u32, fill: Rgba<u8>) {
    for row in y..y + h {
        for col in x..x + w {
            image.put_pixel(col, row, fill);
        }
    }
}

#[test]
fn addressed_text_renders_with_its_prefix_and_keeps_the_avatar() {
    for text in [
        "@小明，别取消订单。",
        "@alice：请保留原文件！",
        "0 @alice, Do not send it.",
        "0 @ alice, Stop",
        "0 @alice, Retry 0",
        "0  ＠小张、@alex.k-2: Retry 2",
    ] {
        let mut source = RgbaImage::from_pixel(340, 110, Rgba([255; 4]));
        solid(&mut source, 5, 0, 58, 58, Rgba([3, 145, 194, 255]));
        solid(&mut source, 66, 18, 224, 18, Rgba([25, 25, 25, 255]));
        solid(&mut source, 68, 68, 94, 18, Rgba([25, 25, 25, 255]));
        let lines = [
            line("8", 5, 0, 58, 58),
            line(text, 66, 18, 224, 18),
            line("Send", 68, 68, 94, 18),
        ];
        let blocks = bs_core::image_paragraphs(&lines);
        assert_eq!(blocks.len(), 3);
        assert!(blocks[0].verbatim && !blocks[1].verbatim);
        let message = format!("{}Translated message.", blocks[1].translation_parts().0);
        let translations = ["8".to_owned(), message.clone(), "OK".to_owned()];
        let (output, skipped) = InPlaceImageRenderer::overlay_paragraphs(
            source.clone(),
            &lines,
            &blocks,
            &translations,
            &CancellationToken::new(),
        )
        .unwrap();
        assert!(skipped.is_empty(), "{message}");
        let rendered = decode(&output.png_bytes).unwrap();
        for (x, y, p) in rendered.enumerate_pixels().filter(|(x, _, _)| *x < 66) {
            assert_eq!(p, source.get_pixel(x, y), "{x} {y}");
        }
        assert!(
            (18..36).any(|y| (66..290).any(|x| rendered.get_pixel(x, y) != source.get_pixel(x, y)))
        );
        assert!(
            (68..86).any(|y| (68..162).any(|x| rendered.get_pixel(x, y) != source.get_pixel(x, y)))
        );
    }
}

#[test]
fn hollow_marks_inside_translated_boxes_do_not_veto_words() {
    for (paper, ink) in [(255, 0), (0, 255)] {
        let ink = Rgba([ink, ink, ink, 255]);
        for icon in [true, false] {
            let mut source = RgbaImage::from_pixel(200, 60, Rgba([paper, paper, paper, 255]));
            let cut = if icon { 0 } else { 3 };
            for y in 0..12 {
                for x in 0..12 {
                    let dx = x.min(11 - x);
                    let dy = y.min(11 - y);
                    if dx + dy == cut || (dx.min(dy) == 0 && dx + dy >= cut) {
                        source.put_pixel(16 + x, 24 + y, ink);
                    }
                }
            }
            for x in (38..84).step_by(8) {
                solid(&mut source, x, 23, 2, 14, ink);
                solid(&mut source, x, 23, 6, 1, ink);
            }
            let label = if icon { "Send" } else { "O Send" };
            let (output, omitted) = render(&source, &[line(label, 12, 20, 160, 20)], &["OK"]);
            assert_eq!(omitted, 0, "{label} on {paper}");
            assert_ne!(output, source);
        }
    }
}

fn render(image: &RgbaImage, lines: &[OcrLine], translations: &[&str]) -> (RgbaImage, usize) {
    let input = encode(image.clone()).unwrap();
    let translated: Vec<_> = translations.iter().map(|s| s.to_string()).collect();
    let (output, count) =
        InPlaceImageRenderer::render_paragraphs(&input.png_bytes, lines, &translated).unwrap();
    (decode(&output.png_bytes).unwrap(), count)
}

#[test]
fn reflow_erases_only_source_lines_and_preserves_art_touching_the_boxes() {
    let lines = [
        line("@fixture", 44, 5, 72, 16),
        line("Do not unplug the cable", 44, 34, 185, 18),
        line("until installation is complete.", 44, 64, 200, 18),
    ];
    for (paper, ink) in [(250, 15), (28, 220)] {
        let mut source = RgbaImage::from_pixel(320, 109, Rgba([paper, paper, paper, 255]));
        for line in &lines {
            let (x, y, width, h) = line.bounds.bounding_rect();
            solid(
                &mut source,
                x as u32,
                y as u32,
                width as u32,
                h as u32,
                Rgba([ink, ink, ink, 255]),
            );
        }
        let accent = Rgba([201, 82, 24, 255]);
        solid(&mut source, 3, 6, 41, 46, accent);
        solid(&mut source, 116, 5, 18, 16, accent);
        solid(&mut source, 244, 64, 20, 18, accent);
        solid(&mut source, 44, 83, 200, 1, accent);
        let (output, omitted) = render(
            &source,
            &lines,
            &["@fixture", "Do not disconnect during the update."],
        );
        assert_eq!(omitted, 0);
        let mut changed = 0;
        for (x, y, pixel) in output.enumerate_pixels() {
            if !(44..244).contains(&x) || !(34..82).contains(&y) {
                assert_eq!(pixel, source.get_pixel(x, y), "pixel {x} {y}");
            } else if pixel != source.get_pixel(x, y) {
                changed += 1;
            }
        }
        assert!(changed > 2000);
    }
}

#[test]
fn an_extreme_translation_is_fitted_even_at_the_right_edge() {
    let mut source = RgbaImage::from_pixel(36, 18, Rgba([255; 4]));
    solid(&mut source, 20, 2, 14, 14, Rgba([22, 22, 22, 255]));
    let lines = [line("X", 20, 2, 14, 14)];
    let (output, omitted) = render(
        &source,
        &lines,
        &["Do not lose the end of this translation."],
    );
    assert_eq!(omitted, 0);
    assert_ne!(source, output);
    assert!(
        output
            .enumerate_pixels()
            .all(|(x, y, p)| x >= 20 || p == source.get_pixel(x, y))
    );
    assert!((2..16).any(|y| (20..34).any(|x| output.get_pixel(x, y)[0] < 170)));
}

#[test]
fn a_short_label_may_borrow_more_than_its_own_width_without_touching_a_button() {
    let mut source = RgbaImage::from_pixel(150, 45, Rgba([255; 4]));
    solid(&mut source, 107, 0, 2, 45, Rgba([22, 22, 22, 255]));
    let (output, omitted) = render(&source, &[line("X", 8, 10, 10, 16)], &["Accept"]);
    assert_eq!(omitted, 0);
    assert!(
        output
            .enumerate_pixels()
            .any(|(x, _, p)| x > 30 && x < 107 && p[0] < 150)
    );
    for (x, y, p) in output.enumerate_pixels().filter(|(x, _, _)| *x >= 107) {
        assert_eq!(p, source.get_pixel(x, y));
    }
}

#[test]
fn colored_ink_in_a_line_is_replaced_but_an_icon_in_the_gap_is_preserved() {
    let lines = [
        line("Do not disconnect", 20, 8, 155, 18),
        line("until the end.", 20, 41, 132, 18),
    ];
    for (x, y) in [(33, 28), (142, 10)] {
        let mut source = RgbaImage::from_pixel(200, 70, Rgba([255; 4]));
        solid(&mut source, x, y, 11, 11, Rgba([18, 146, 223, 255]));
        let (output, omitted) = render(&source, &lines, &["Wait to disconnect."]);
        assert_eq!(omitted, 0);
        assert_ne!(source, output);
        if y == 28 {
            assert_eq!(source.get_pixel(x, y), output.get_pixel(x, y));
        } else {
            assert_ne!(source.get_pixel(x, y), output.get_pixel(x, y));
        }
    }
}

#[test]
fn overlapping_or_estimated_boxes_never_erase_a_neighbor() {
    let mut source = RgbaImage::from_pixel(200, 70, Rgba([255; 4]));
    solid(&mut source, 20, 8, 110, 35, Rgba([18, 18, 18, 255]));
    let mut lines = [line("A", 20, 8, 100, 23), line("B", 20, 26, 110, 21)];
    let (output, omitted) = render(&source, &lines, &["First", "Second"]);
    assert_eq!(omitted, 0);
    for band in [8..26, 31..47] {
        assert!(
            band.into_iter()
                .any(|y| (20..120).any(|x| output.get_pixel(x, y) != source.get_pixel(x, y)))
        );
    }
    lines[0].bounds.estimated = true;
    let (output, omitted) = render(&source, &lines[..1], &["First"]);
    assert_eq!(omitted, 1);
    assert_eq!(source, output);
}

#[test]
fn cancellation_and_stale_paragraph_counts_abort_before_rendering() {
    let source = RgbaImage::from_pixel(200, 70, Rgba([255; 4]));
    let token = CancellationToken::new();
    token.cancel();
    assert!(matches!(
        paint(source.clone(), &[], &token),
        Err(DocsError::Cancelled)
    ));
    let bytes = encode(source).unwrap().png_bytes;
    assert!(
        InPlaceImageRenderer::render_paragraphs(&bytes, &[line("A", 0, 0, 50, 20)], &[]).is_err()
    );
}

#[test]
fn avoid_isolated_punctuation_and_preserve_every_character() {
    let text: Vec<_> = "等待操作完成，再断开连接。"
        .chars()
        .map(|c| Character::new(c, None))
        .collect();
    let mut layout = Layout::fit(
        &text,
        Rect {
            left: 0,
            top: 0,
            right: 114,
            bottom: 30,
        },
    );
    layout.balance_short_tail(&text, 114., &CancellationToken::new());
    assert!(layout.rows.len() > 1);
    assert!(
        layout
            .rows
            .iter()
            .all(|r| r.len() > 1 && !['，', '。'].contains(&text[r.start].ch))
    );
    let all: String = layout
        .rows
        .iter()
        .flat_map(|r| text[r.clone()].iter().map(|c| c.ch))
        .collect();
    assert_eq!(all, "等待操作完成，再断开连接。");
}

#[test]
fn a_blank_overlap_with_an_avatar_does_not_hide_the_heading() {
    let mut source = RgbaImage::from_pixel(320, 130, Rgba([250, 251, 252, 255]));
    solid(&mut source, 16, 11, 50, 50, Rgba([18, 146, 223, 255]));
    let lines = [
        line("@name 0", 84, 21, 150, 25),
        line("8", 5, 0, 77, 73),
        line("Heading", 80, 68, 120, 30),
    ];
    let (output, omitted) = render(&source, &lines, &["@name 0", "8", "Article"]);
    assert_eq!(omitted, 0);
    assert!(
        output
            .enumerate_pixels()
            .any(|(x, y, p)| x >= 82 && y >= 68 && p[0] < 170)
    );
    for (x, y, p) in output.enumerate_pixels().filter(|(x, _, _)| *x < 82) {
        assert_eq!(p, source.get_pixel(x, y));
    }
}

#[test]
fn a_clipped_dot_does_not_prevent_paragraph_translation() {
    let mut source = RgbaImage::from_pixel(260, 90, Rgba([255; 4]));
    solid(&mut source, 86, 44, 3, 2, Rgba([36, 36, 36, 255]));
    let lines = [
        line("Keep holding the button", 20, 15, 210, 19),
        line("until it turns red.", 20, 46, 180, 19),
    ];
    let (changed, omitted) = render(&source, &lines, &["Wait."]);
    assert_eq!(omitted, 0);
    assert_ne!(changed, source);
    solid(&mut source, 86, 49, 3, 12, Rgba([36, 36, 36, 255]));
    let (translated, omitted) = render(&source, &lines, &["Wait."]);
    assert_eq!(omitted, 0);
    assert_eq!(translated.get_pixel(87, 44), &Rgba([255; 4]));
}

#[test]
fn textured_background_gets_a_card_and_legacy_username_stays_unchanged() {
    let gradient = RgbaImage::from_fn(256, 48, |x, _| Rgba([x as u8, x as u8, x as u8, 255]));
    let lines = [line("Label", 12, 12, 232, 21)];
    let (changed, omitted) = render(&gradient, &lines, &["Changed"]);
    assert_eq!(omitted, 0);
    assert_ne!(changed, gradient);
    assert_eq!(changed.get_pixel(9, 9), gradient.get_pixel(9, 9));
    assert_eq!(changed.get_pixel(16, 9), gradient.get_pixel(16, 9));
    assert_ne!(changed.get_pixel(16, 13), gradient.get_pixel(16, 13));
    assert_eq!(changed.get_pixel(201, 24), changed.get_pixel(230, 24));
    let source = RgbaImage::from_pixel(256, 48, Rgba([255; 4]));
    let bytes = encode(source.clone()).unwrap().png_bytes;
    let rendered = InPlaceImageRenderer::render(
        &bytes,
        &[(line("@sample", 12, 12, 125, 21), "Do not replace".into())],
    )
    .unwrap();
    assert_eq!(source.as_raw(), &rendered.rgba_bytes);
}

#[test]
fn edge_crop_checks_vertically_varying_paper_without_rejecting_a_plain_margin() {
    let gradient = RgbaImage::from_fn(256, 48, |_, y| {
        let value = (y * 5) as u8;
        Rgba([value, value, value, 255])
    });
    let plain = RgbaImage::from_pixel(256, 48, Rgba([255; 4]));
    for top in [0, 26] {
        let lines = [line("Sample", 12, top, 210, 22)];
        let (changed, omitted) = render(&gradient, &lines, &["Changed"]);
        assert_eq!(omitted, 0);
        assert_ne!(changed, gradient);
        assert_eq!(
            changed.get_pixel(210, top + 5),
            changed.get_pixel(210, top + 17)
        );
        assert_eq!(
            changed.get_pixel(9, if top == 0 { 0 } else { 47 }),
            gradient.get_pixel(9, if top == 0 { 0 } else { 47 })
        );
        let (changed, omitted) = render(&plain, &lines, &["Changed"]);
        assert_eq!(omitted, 0);
        assert_ne!(changed, plain);
    }
}

#[test]
fn unresolved_glyph_keeps_source_but_a_transparent_pixel_does_not_suppress_the_line() {
    let lines = [line("A label", 12, 12, 220, 21)];
    let mut source = RgbaImage::from_pixel(270, 60, Rgba([255; 4]));
    solid(&mut source, 20, 15, 47, 12, Rgba([42, 42, 42, 255]));
    let missing = "A missing glyph \u{10ffff}";
    let (changed, omitted) = paint(
        source.clone(),
        &[Block {
            lines: &lines,
            text: Some(missing),
        }],
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(omitted, [missing]);
    assert_eq!(source, changed);
    source.put_pixel(21, 20, Rgba([255, 255, 255, 0]));
    let (changed, omitted) = render(&source, &lines, &["Changed"]);
    assert_eq!(omitted, 0);
    assert_ne!(source, changed);
    assert!(
        changed
            .enumerate_pixels()
            .all(|(x, y, p)| (12..232).contains(&x) && (12..33).contains(&y)
                || p == source.get_pixel(x, y))
    );
}

#[test]
fn paint_reports_only_degenerate_boxes_in_reading_order() {
    let a = line("A", 12, 12, 190, 3);
    let b = line("B", 220, 12, 1, 21);
    let blocks = [
        Block {
            lines: std::slice::from_ref(&a),
            text: Some("First \u{10ffff}"),
        },
        Block {
            lines: std::slice::from_ref(&b),
            text: Some("Too wide to fit"),
        },
    ];
    let source = RgbaImage::from_pixel(232, 42, Rgba([255; 4]));
    let (output, omitted) = paint(source.clone(), &blocks, &CancellationToken::new()).unwrap();
    assert_eq!(omitted, ["First \u{10ffff}", "Too wide to fit"]);
    assert_eq!(source.as_raw(), output.as_raw());
}

#[test]
fn punctuation_alone_cannot_replace_unrecognized_letters_or_a_badge() {
    let mut source = RgbaImage::from_pixel(600, 160, Rgba([250, 251, 252, 255]));
    solid(&mut source, 16, 22, 27, 27, Rgba([42, 137, 95, 255]));
    for x in (69..410).step_by(12) {
        solid(&mut source, x, 27, 2, 16, Rgba([28, 28, 28, 255]));
    }
    for (text, result) in [(".", "."), ("Keep", "123"), ("Keep", "…")] {
        let lines = [line(text, 66, 21, 356, 27)];
        let (output, omitted) = render(&source, &lines, &[result]);
        assert_eq!(omitted, 0, "{text} -> {result}");
        assert_eq!(output, source);
    }
    let lines = [line("Draft 3", 66, 21, 356, 27)];
    let (output, omitted) = render(&source, &lines, &["Save 3"]);
    assert_eq!(omitted, 0);
    assert_ne!(source, output);
}

#[test]
fn fractional_overshoot_clips_at_the_frame() {
    let mut source = RgbaImage::from_pixel(600, 160, Rgba([250, 251, 252, 255]));
    solid(&mut source, 16, 22, 27, 27, Rgba([42, 137, 95, 255]));
    solid(&mut source, 69, 27, 342, 16, Rgba([28, 28, 28, 255]));
    let mut bad = line("Recognized", 0, 0, 1, 1);
    bad.bounds = OcrQuad::from_rect(65.2, -2.6, 540., 52.2);
    let (output, omitted) = render(&source, &[bad], &["OK"]);
    assert_eq!(omitted, 0);
    assert_ne!(source, output);
    for (x, y, p) in output
        .enumerate_pixels()
        .filter(|(x, y, _)| *x < 65 || *y >= 50)
    {
        assert_eq!(source.get_pixel(x, y), p);
    }
}

#[test]
fn bullets_and_checkmarks_do_not_hide_translated_lines() {
    let mut source = RgbaImage::from_pixel(480, 110, Rgba([250, 251, 252, 255]));
    solid(&mut source, 20, 29, 8, 8, Rgba([201, 12, 14, 255]));
    for x in (68..411).step_by(12) {
        solid(&mut source, x, 25, 2, 17, Rgba([28, 28, 28, 255]));
    }
    for mark in ["●", "○", "◉", "■", "•", "✓", "✔"] {
        let lines = [line(&format!("{mark} Keep this line"), 14, 18, 407, 30)];
        let (output, omitted) = render(&source, &lines, &["OK"]);
        assert_eq!(omitted, 0, "{mark}");
        assert_ne!(output, source);
    }
}

#[test]
fn vertically_displaced_masks_keep_every_pixel_outside_the_box() {
    for (paper, ink) in [(250, 21), (27, 241)] {
        let mut source = RgbaImage::from_pixel(300, 90, Rgba([paper, paper, paper, 255]));
        let color = Rgba([ink, ink, ink, 255]);
        for x in (69..150).step_by(9) {
            solid(&mut source, x, 26, 3, 20, color);
        }
        for y in [6, 17, 29, 33] {
            let (output, omitted) = render(&source, &[line("Menu", 66, y, 91, 26)], &["Open"]);
            assert_eq!(omitted, 0, "y={y}");
            assert_ne!(source, output);
            for (x, v, p) in output
                .enumerate_pixels()
                .filter(|(_, v, _)| !(y..y + 26).contains(v))
            {
                assert_eq!(source.get_pixel(x, v), p);
            }
        }
        solid(&mut source, 66, 46, 91, 1, color);
        let (output, omitted) = render(&source, &[line("Menu", 66, 26, 91, 20)], &["Open"]);
        assert_eq!(omitted, 0);
        assert_ne!(source, output);
        assert_eq!(source.get_pixel(99, 46), output.get_pixel(99, 46));
    }
}

#[test]
fn an_unchanged_recognition_must_not_redraw_an_incomplete_line() {
    let mut source = RgbaImage::from_pixel(320, 80, Rgba([255; 4]));
    for x in (12..302).step_by(12) {
        solid(&mut source, x, 26, 2, 18, Rgba([28, 29, 30, 255]));
    }
    let (output, omitted) = render(
        &source,
        &[line("Unreadable", 70, 25, 140, 20)],
        &["Unreadable"],
    );
    assert_eq!(omitted, 0, "no new text to append on a PDF continuation");
    assert_eq!(source, output);
}

#[test]
fn unchanged_labels_do_not_create_duplicate_pdf_continuations() {
    let mut source = RgbaImage::from_pixel(350, 120, Rgba([255; 4]));
    solid(&mut source, 25, 20, 58, 18, Rgba([28, 29, 30, 255]));
    solid(&mut source, 25, 75, 94, 18, Rgba([28, 29, 30, 255]));
    let lines = [line("USB", 25, 20, 58, 18), line("Save", 25, 75, 94, 18)];
    let (output, omitted) = render(&source, &lines, &["USB", "Apply"]);
    assert_eq!(omitted, 0);
    assert_eq!(
        &source.as_raw()[..350 * 55 * 4],
        &output.as_raw()[..350 * 55 * 4]
    );
    assert_ne!(source, output);
}

fn fixed_glyphs(text: &str) -> Vec<Character> {
    text.chars().map(|ch| Character::new(ch, None)).collect()
}

#[test]
fn a_tight_paragraph_fits_without_borrowing_vertical_space() {
    let area = Rect {
        left: 0,
        top: 0,
        right: 120,
        bottom: 40,
    };
    let text = "离线下载完成后即可在设备上阅读并搜索所有已保存的文章";
    let raster = Raster::fit(
        text,
        area,
        18.,
        false,
        &mut Fonts::default(),
        &CancellationToken::new(),
    )
    .unwrap()
    .unwrap();
    assert!(raster.lines.len() >= 2);
    assert!(raster.height <= area.height());
    assert!(raster.lines.iter().all(|l| l.width <= area.width()));
    assert!(raster.size >= 11.);
}

// The font-independent fallback advances exactly eight pixels at size ten.
fn wrapped(text: &str, columns: usize, capacity: usize) -> Vec<String> {
    let glyphs = fixed_glyphs(text);
    let width = columns as f32 * 8.;
    let (rows, complete) = Layout::wrap(&glyphs, width, 10., capacity, &CancellationToken::new());
    assert!(complete, "{text} {columns}x{capacity}: {rows:?}");
    assert!(rows.len() <= capacity);
    let mut cursor = 0;
    let mut lines = Vec::new();
    for row in rows {
        assert!(
            glyphs[cursor..row.start]
                .iter()
                .all(|g| g.ch.is_whitespace())
        );
        cursor = row.end;
        let slice = &glyphs[row];
        assert!(RowWidth::measure(slice, 10.).width() <= width);
        let line: String = slice.iter().map(|g| g.ch).collect();
        assert_eq!(line, line.trim());
        lines.push(line);
    }
    assert_eq!(cursor, glyphs.len());
    lines
}

#[test]
fn precomposed_and_decomposed_letters_stay_intact_at_wrap_boundaries() {
    // The fixed font charges one cell per scalar, even for combining marks.
    assert_eq!(wrapped("こんばんは", 3, 2), ["こんば", "んは"]);
    assert_eq!(
        wrapped("こんは\u{3099}んは", 3, 3),
        ["こん", "は\u{3099}", "んは"]
    );
    assert!(
        !Layout::wrap(
            &fixed_glyphs("こんは\u{3099}んは"),
            24.,
            10.,
            2,
            &CancellationToken::new()
        )
        .1
    );
    assert_eq!(wrapped("Café设置", 4, 2), ["Café", "设置"]);
    assert_eq!(wrapped("Cafe\u{301}设置", 5, 2), ["Cafe\u{301}", "设置"]);
    assert_eq!(wrapped("Cafe\u{301}设置", 4, 2), ["Caf", "e\u{301}设置"]);
}

#[test]
fn oversized_words_split_only_between_complete_clusters() {
    let text = fixed_glyphs("ABe\u{301}\u{323}CD\n设置");
    let parts = units(&text, 10., 24., &CancellationToken::new());
    let tokens: Vec<String> = parts
        .iter()
        .map(|u| text[u.start..u.end].iter().map(|g| g.ch).collect())
        .collect();
    assert_eq!(tokens, ["A", "B", "e\u{301}\u{323}", "C", "D", "设", "置"]);
    assert!(parts[4].hard_break);
    assert_eq!(
        wrapped("ABe\u{301}\u{323}CD\n设置", 3, 4),
        ["AB", "e\u{301}\u{323}", "CD", "设置"]
    );
}

#[test]
fn joined_and_modified_clusters_never_split_even_in_a_one_cell_box() {
    for cluster in [
        "は\u{309a}",
        "葛\u{e0100}",
        "✈\u{fe0f}",
        "🇯🇵",
        "👩🏽\u{200d}💻",
        "👨\u{200d}👩\u{200d}👧",
    ] {
        let text = format!("甲乙{cluster}丙丁");
        let rows = wrapped(&text, cluster.chars().count(), 3);
        assert!(rows.iter().any(|s| s.contains(cluster)), "{rows:?}");
        let (rows, complete) = Layout::wrap(
            &fixed_glyphs(&text),
            8.,
            10.,
            text.chars().count(),
            &CancellationToken::new(),
        );
        assert!(!complete, "{cluster}");
        assert_eq!(rows, [0..1, 1..2]);
    }
}

#[test]
fn minimize_forbidden_breaks_within_the_available_rows() {
    let text = "请确认，插入USB。";
    assert_eq!(wrapped(text, 3, 5), ["请确", "认，", "插入", "USB", "。"]);
    assert_eq!(wrapped(text, 3, 4), ["请确认", "，插入", "USB", "。"]);
    assert!(!Layout::wrap(&fixed_glyphs(text), 24., 10., 3, &CancellationToken::new()).1);
}

#[test]
fn reserve_room_for_a_prefix_when_the_cleanest_suffix_uses_all_rows() {
    // The heading needs one row. Exactly one of the notices can use five.
    // Keeping only the cleanest suffix loses the nine-row alternative, while
    // greedy wrapping would leave both commas at the start of a line.
    let text = "提示\n请确认，插入USB。\n请确认，插入USB。";
    let rows = wrapped(text, 3, 10);
    assert_eq!(rows.len(), 10);
    assert_eq!(rows[0], "提示");
    assert_eq!(rows.iter().filter(|s| s.starts_with('，')).count(), 1);
    assert_eq!(rows.iter().filter(|s| s.as_str() == "。").count(), 2);
}

#[test]
fn keep_paired_and_trailing_punctuation_on_the_correct_side_of_a_break() {
    for close in "，。！？、；：）》】”’…,.!?;:)]}」』".chars() {
        let text = format!("甲乙丙{close}丁戊");
        let rows = wrapped(&text, 3, 3);
        assert!(rows.iter().all(|row| !row.starts_with(close)), "{rows:?}");
    }
    for open in "（《【“‘([「『".chars() {
        let text = format!("甲乙{open}丙丁戊");
        let rows = wrapped(&text, 3, 3);
        assert!(rows.iter().all(|row| !row.ends_with(open)), "{rows:?}");
    }
    assert_eq!(
        wrapped("确认保存。”继续编辑", 6, 2),
        ["确认保存。”", "继续编辑"]
    );
}

#[test]
fn punctuation_and_single_latin_clusters_do_not_strand_a_character() {
    assert_eq!(wrapped("〖甲乙〗丙丁", 3, 3), ["〖甲", "乙〗", "丙丁"]);
    assert_eq!(wrapped("甲乙丙．丁戊", 3, 3), ["甲乙", "丙．", "丁戊"]);
    assert_eq!(wrapped("甲乙丙，A", 4, 2), ["甲乙", "丙，A"]);
    assert_eq!(wrapped("甲乙丙，AB", 4, 2), ["甲乙丙，", "AB"]);
    assert_eq!(wrapped("甲乙丙，e\u{301}", 4, 2), ["甲乙", "丙，e\u{301}"]);
}

#[test]
fn typography_survives_the_linear_wrap_threshold_without_losing_capacity() {
    for n in [511usize, 512, 513, 10_000] {
        for prefix in ["字字字字字字字字，", "字字字字字字字〖", "字字字字字字字字"]
        {
            let text = format!("{prefix}{}", "字".repeat(n - prefix.chars().count()));
            let rows = wrapped(&text, 8, n.div_ceil(8) + usize::from(n.is_multiple_of(8)));
            assert_eq!(rows.concat(), text);
            assert!(
                rows.iter()
                    .all(|s| !s.starts_with('，') && !s.ends_with('〖')),
                "{n}"
            );
            assert!(rows.last().unwrap().chars().count() > 1, "{n}");
        }
    }
    let rows = wrapped(&"字".repeat(10_000), 3, 3334);
    assert!(rows.iter().all(|line| line.chars().count() >= 2));
    let text = format!("{}\n甲乙丙，A\n\n末", "字".repeat(10_000));
    let rows = wrapped(&text, 4, 2504);
    assert_eq!(rows[2500..], ["甲乙", "丙，A", "", "末"]);
    // No slack: violating a punctuation rule is preferable to truncation.
    let tight = format!("{}，{}", "字".repeat(8), "字".repeat(9991));
    assert_eq!(wrapped(&tight, 8, 1250).concat(), tight);
}

#[test]
fn cancelled_cjk_wrap_never_reports_complete() {
    let stop = CancellationToken::new();
    stop.cancel();
    for n in [1, 512, 513, 10_000] {
        let text = fixed_glyphs(&"字".repeat(n));
        assert!(!Layout::wrap(&text, 64., 10., n, &stop).1);
    }
}

#[test]
fn clause_breaks_keep_the_spanish_tab_notice_and_other_ui_phrases_together() {
    // Si aún no ves los cambios, no cierres la pestaña.
    assert_eq!(
        wrapped("如果仍看不到更改，不要关闭标签页", 11, 2),
        ["如果仍看不到更改，", "不要关闭标签页"]
    );
    assert_eq!(
        wrapped("打开页面，检查设置，完成更新，重新登录后查看新变化", 6, 5),
        [
            "打开页面，",
            "检查设置，",
            "完成更新，",
            "重新登录后",
            "查看新变化"
        ]
    );
    assert_eq!(
        wrapped("更新完成后，请稍候。", 7, 2),
        ["更新完成后，", "请稍候。"]
    );
}

#[test]
fn an_early_sentence_break_does_not_leave_a_half_empty_first_row() {
    let text = "本周，聊天和工作将结合在一起。感谢所有早期尝试并向我们发送反馈的人。接下来我们应该简化什么？";
    for (columns, capacity) in [(33, 2), (40, 2), (20, 3)] {
        let rows = wrapped(text, columns, capacity);
        assert_eq!(rows.len(), capacity);
        assert_eq!(rows.concat(), text);
        let widths: Vec<_> = rows.iter().map(|s| s.chars().count()).collect();
        assert!(
            widths.iter().max().unwrap() - widths.iter().min().unwrap() <= 2,
            "{rows:?} {widths:?}"
        );
        assert!(
            rows.iter()
                .all(|row| !row.starts_with(|c: char| "，。！？；：、》」】）".contains(c)))
        );
    }
}

#[test]
fn balance_all_rows_at_the_requested_scale_without_a_one_character_tail() {
    for text in ["请查看最新变化", "更新後に再起動", "설정을확인하세요"] {
        let cols = text.chars().count() - 1;
        let rows = wrapped(text, cols, 2);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].chars().count().abs_diff(rows[1].chars().count()) <= 1);
    }
    for cols in 3usize..=10 {
        for count in cols + 1..=cols * 6 {
            let rows = wrapped(&"字".repeat(count), cols, count.div_ceil(cols));
            assert!(rows.iter().all(|s| s.chars().count() >= 2), "{rows:?}");
        }
    }
    let glyphs = fixed_glyphs("打开标签页后查看变化");
    let rect = Rect {
        left: 0,
        top: 0,
        right: 72,
        bottom: 18,
    };
    let layout = Layout::fit_height(&glyphs, rect, 10., 7.5, &CancellationToken::new()).unwrap();
    assert_eq!(layout.size, 10.);
    assert_eq!(layout.rows, [0..5, 5..10]);
}

#[test]
fn mixed_script_keeps_words_numbers_and_interior_spacing() {
    assert_eq!(
        wrapped("保留 15 分钟后的变化", 6, 2),
        ["保留 15", "分钟后的变化"]
    );
    assert_eq!(wrapped("iOS 更新设置", 5, 2), ["iOS", "更新设置"]);
    assert_eq!(wrapped("启用iOS更新设置", 5, 2), ["启用iOS", "更新设置"]);
    assert_eq!(wrapped("保留  15   分钟", 6, 2), ["保留  15", "分钟"]);
    for token in ["iPhone", "ABC123", "15.75", "12:30", "1,000", "don't"] {
        let rows = wrapped(&format!("请保留{token}分钟"), 6, 3);
        assert!(rows.iter().any(|r| r.contains(token)), "{rows:?}");
    }
    assert_eq!(
        wrapped("更新设置\n\n保留 15 分钟", 6, 4),
        ["更新设置", "", "保留", "15 分钟"]
    );
}

#[test]
fn one_column_and_oversized_words_make_progress_without_claiming_extra_space() {
    assert_eq!(wrapped("字。甲", 1, 3), ["字", "。", "甲"]);
    assert_eq!(wrapped("字ABCDEF甲", 2, 4), ["字A", "BC", "DE", "F甲"]);
    let glyphs = fixed_glyphs("甲乙丙");
    for (width, capacity) in [(7., 5), (8., 2), (8., 0)] {
        let (rows, complete) =
            Layout::wrap(&glyphs, width, 10., capacity, &CancellationToken::new());
        assert!(!complete);
        assert!(rows.len() <= capacity);
        assert!(rows.iter().all(|r| r.len() == 1));
    }
    assert_eq!(wrapped("unbreakable", 4, 3), ["unbr", "eaka", "ble"]);
    assert_eq!(wrapped("café au lait", 7, 2), ["café au", "lait"]);
}

#[test]
fn cjk_wrapping_cannot_borrow_a_verbatim_neighbors_pixels() {
    let mut source = RgbaImage::from_pixel(116, 64, Rgba([255; 4]));
    let ink = Rgba([20, 20, 20, 255]);
    solid(&mut source, 4, 4, 54, 16, ink);
    solid(&mut source, 4, 26, 105, 16, ink);
    let label = line("Save", 4, 4, 54, 16);
    let protected = line("USB", 4, 26, 105, 16);
    let translation = "保留 15 分钟后查看所有标签页的最新变化";
    let blocks = [
        Block {
            lines: std::slice::from_ref(&label),
            text: Some(translation),
        },
        Block {
            lines: std::slice::from_ref(&protected),
            text: Some("USB"),
        },
    ];
    let (output, omitted) = paint(source.clone(), &blocks, &CancellationToken::new()).unwrap();
    assert!(omitted.is_empty());
    assert_ne!(source, output);
    for (x, y, p) in output.enumerate_pixels().filter(|(_, y, _)| *y >= 20) {
        assert_eq!(p, source.get_pixel(x, y));
    }
}

#[test]
fn a_one_pixel_raster_overrun_retries_before_erasing() {
    let rect = Rect {
        left: 0,
        top: 0,
        right: 16,
        bottom: 11,
    };
    let text = fixed_glyphs("A");
    let result = Raster::layout(&text, rect, 11., 14., &CancellationToken::new(), |_| {
        Some(Mask {
            width: 11,
            height: 12,
            baseline: 10,
            alpha: vec![255; 132],
        })
    });
    assert!(matches!(result, Some(Fit::Shrink)));
    let raster = Raster::fit(
        "A",
        rect,
        11.,
        false,
        &mut Fonts::default(),
        &CancellationToken::new(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(raster.lines.len(), 1);
    assert!(raster.height <= 11);
}

#[test]
fn compact_labels_can_use_eight_pixels_without_clipping() {
    let image = RgbaImage::from_pixel(28, 8, Rgba([255; 4]));
    let (output, omitted) = render(&image, &[line("Go", 0, 0, 28, 8)], &["OK"]);
    assert_eq!(omitted, 0);
    assert_ne!(output, image);
}

#[test]
fn touching_multiline_blocks_keep_both_translations_and_their_neighbors() {
    for (x, y) in [(12, 48), (168, 8)] {
        let mut source = RgbaImage::from_pixel(340, 110, Rgba([250, 250, 250, 255]));
        let lines = [
            line("Keep this file", 12, 8, 160, 20),
            line("until it expires.", 12, 32, 160, 20),
            line("Read the guide", x, y, 160, 20),
            line("before you start.", x, y + 24, 130, 20),
        ];
        for row in &lines {
            let (x, y, _, _) = row.bounds.bounding_rect();
            for dx in (8..116).step_by(8) {
                solid(
                    &mut source,
                    x as u32 + dx,
                    y as u32 + 5,
                    2,
                    10,
                    Rgba([25, 25, 25, 255]),
                );
            }
        }
        solid(&mut source, 16, 29, 110, 1, Rgba([190, 200, 210, 255]));
        solid(
            &mut source,
            x + 10,
            y + 21,
            100,
            1,
            Rgba([40, 120, 215, 255]),
        );
        let (out, omitted) = render(&source, &lines, &["文件到期前请保留。", "请先阅读指南。"]);
        assert_eq!(omitted, 0);
        for (left, top) in [(12, 8), (x, y)] {
            assert!(
                (top..top + 40).any(|v| (left..left + 120).any(|u| out.get_pixel(u, v)[0] < 90))
            );
            assert_ne!(
                source.get_pixel(left + 10, top + 21),
                out.get_pixel(left + 10, top + 21)
            );
        }
    }
}

#[test]
fn a_clipped_label_renders_beside_a_protected_numeric_badge_handle_and_url() {
    let mut image = RgbaImage::from_fn(390, 62, |x, _| Rgba([180 + (x / 6) as u8, 217, 242, 255]));
    let rows = [
        line("Label", 10, 14, 110, 22),
        line("124", 120, 14, 40, 22),
        line("@rui", 160, 14, 55, 22),
        line("https://x.io", 215, 14, 104, 22),
        line("Other", 319, 14, 72, 22),
    ];
    solid(&mut image, 120, 15, 40, 20, Rgba([232, 74, 70, 255]));
    let (out, omitted) = render(
        &image,
        &rows,
        &["译文", "changed", "changed", "changed", "应该保留"],
    );
    assert_eq!(omitted, 0);
    assert!((14..36).any(|y| (319..390).any(|x| out.get_pixel(x, y)[0] < 100)));
    assert_ne!(image, out);
    for (x, y, p) in out
        .enumerate_pixels()
        .filter(|(x, _, _)| (120..319).contains(x))
    {
        assert_eq!(p, image.get_pixel(x, y));
    }
}

fn ink_heights(image: &RgbaImage, rows: std::ops::Range<u32>, dark: bool) -> Vec<u32> {
    let mut heights = Vec::new();
    let mut height = 0;
    for y in rows {
        if (0..image.width()).any(|x| {
            let red = image.get_pixel(x, y)[0];
            if dark { red > 140 } else { red < 135 }
        }) {
            height += 1;
        } else if height > 0 {
            heights.push(height);
            height = 0;
        }
    }
    if height > 0 {
        heights.push(height);
    }
    heights
}

#[test]
fn a_dense_three_line_translation_harmonizes_with_two_lines_across_columns() {
    let mut image = RgbaImage::from_pixel(520, 148, Rgba([255; 4]));
    solid(&mut image, 260, 0, 260, 148, Rgba([28, 33, 42, 255]));
    let lines = [
        line("Daily briefing", 8, 4, 230, 30),
        line("Review your notes", 8, 52, 208, 18),
        line("before the call.", 8, 76, 190, 18),
        line("Save your work", 284, 52, 225, 16),
        line("before you close", 284, 74, 225, 16),
        line("the last tab.", 284, 96, 165, 16),
    ];
    let (output, omitted) = render(
        &image,
        &lines,
        &[
            "今日简报",
            "通话前请查看笔记。",
            "关闭最后一个标签页之前，请务必先保存所有正在编辑的文档，并确认每一项修改都已经同步到团队的共享文件夹中。",
        ],
    );
    assert_eq!(omitted, 0);
    let light = image::imageops::crop_imm(&output, 0, 0, 260, 148).to_image();
    let dark = image::imageops::crop_imm(&output, 260, 0, 260, 148).to_image();
    let title = ink_heights(&light, 0..40, false)[0];
    let a = *ink_heights(&light, 40..148, false).iter().max().unwrap();
    let b = *ink_heights(&dark, 40..148, true).iter().max().unwrap();
    assert!(title >= 26 && title > a + 6);
    assert!(
        a.min(b) >= 12 && a.max(b) * 100 <= a.min(b) * 115,
        "{title}, {a}, {b}"
    );
}

// Draw real source glyphs before invoking the same PNG/paragraph path used
// for a translated image. Only the optional proof files require an env var.
fn letter(image: &mut RgbaImage, row: &OcrLine, fonts: &mut Fonts) {
    let glyphs: Vec<_> = row.text.chars().map(|ch| fonts.glyph(ch)).collect();
    let rect = Rect::for_line(row, image).unwrap();
    let ratio = Layout::ink_ratio(&glyphs);
    let paper = *image.get_pixel(rect.left, rect.top);
    for h in (8..=rect.height() - 4).rev() {
        let size = h as f32 / ratio;
        let line = outline_mask(&glyphs, size).unwrap();
        if line.width <= rect.width() && line.height <= rect.height() {
            Raster {
                ascent: line.baseline,
                height: line.height,
                lines: vec![line],
                step: 0,
                size,
            }
            .draw(image, rect, foreground(paper, None));
            return;
        }
    }
    panic!("source row too small: {}", row.text);
}

fn preview(name: &str, source: &RgbaImage, lines: &[OcrLine], translations: &[&str]) -> RgbaImage {
    let (result, omitted) = render(source, lines, translations);
    assert_eq!(omitted, 0, "{name}");
    assert_ne!(source, &result);
    if let Some(dir) = std::env::var_os("BS_INPLACE_PREVIEW_DIR") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h) = source.dimensions();
        let mut pair = RgbaImage::from_pixel(2 * w + 12, h, Rgba([215, 221, 230, 255]));
        image::imageops::replace(&mut pair, source, 0, 0);
        image::imageops::replace(&mut pair, &result, i64::from(w) + 12, 0);
        std::fs::write(
            dir.join(format!("inplace-{name}-zh.png")),
            encode(pair).unwrap().png_bytes,
        )
        .unwrap();
    }
    result
}

#[test]
fn preview_gradient_cards_with_rules_and_borders() {
    let mut image = RgbaImage::from_pixel(576, 364, Rgba([244, 246, 250, 255]));
    let mut fonts = Fonts::default();
    let mut rows = Vec::new();
    for (y, title, first, last) in [
        (
            20,
            "Offline maps",
            "Download the city map before you leave",
            "so you can find your way without a signal.",
        ),
        (
            190,
            "Night mode",
            "Reduce the brightness of the display",
            "when you read in a dark room.",
        ),
    ] {
        let dark = y > 100;
        let border = if dark {
            Rgba([31, 46, 74, 255])
        } else {
            Rgba([169, 192, 225, 255])
        };
        solid(&mut image, 20, y, 536, 154, border);
        for v in y + 1..y + 153 {
            for x in 21..555 {
                let t = ((x - 20) / 10) as u8;
                let bg = if dark {
                    [24 + t, 40 + t / 2, 71 + t, 255]
                } else {
                    [247 - t, 251 - t / 2, 255, 255]
                };
                image.put_pixel(x, v, Rgba(bg));
            }
        }
        let panel = [
            line(title, 46, y + 18, 248, 30),
            line(first, 46, y + 66, 462, 22),
            line(last, 46, y + 98, 480, 22),
        ];
        for row in &panel {
            letter(&mut image, row, &mut fonts);
        }
        solid(
            &mut image,
            46,
            y + 90,
            215,
            1,
            if dark {
                Rgba([143, 166, 218, 255])
            } else {
                Rgba([95, 139, 198, 255])
            },
        );
        solid(&mut image, 515, y + 26, 14, 2, border);
        solid(&mut image, 521, y + 20, 2, 14, border);
        rows.extend(panel);
    }
    let output = preview(
        "gradient-card",
        &image,
        &rows,
        &[
            "离线地图",
            "出发前下载城市地图，即使途中没有信号，也能随时查看路线。",
            "夜间模式",
            "在光线较暗的房间里阅读时，可以把屏幕亮度调低一些。",
        ],
    );
    for y in [20, 190] {
        assert_eq!(output.get_pixel(20, y + 42), image.get_pixel(20, y + 42));
        assert_ne!(output.get_pixel(230, y + 90), image.get_pixel(230, y + 90));
        assert_eq!(output.get_pixel(455, y + 70), output.get_pixel(500, y + 70));
    }
}

#[test]
fn preview_multipara_article_with_uniform_body_and_larger_heading() {
    let mut image = RgbaImage::from_pixel(624, 318, Rgba([255; 4]));
    let mut fonts = Fonts::default();
    solid(&mut image, 36, 20, 42, 4, Rgba([30, 143, 123, 255]));
    solid(&mut image, 36, 89, 548, 1, Rgba([221, 229, 230, 255]));
    let rows = [
        line("A quieter route to the coast", 36, 36, 550, 37),
        line(
            "Take the early train to the last stop and follow",
            36,
            112,
            548,
            23,
        ),
        line("the path past the old lighthouse.", 36, 144, 405, 23),
        line(
            "At low tide, you can walk across the sand",
            36,
            198,
            540,
            23,
        ),
        line(
            "to the small island where the seabirds nest",
            36,
            230,
            550,
            23,
        ),
        line("among the rocks by the water.", 36, 262, 360, 23),
    ];
    for row in &rows {
        letter(&mut image, row, &mut fonts);
    }
    let output = preview(
        "multipara-uniform",
        &image,
        &rows,
        &[
            "去海边，走一条清静的小路",
            "搭乘清晨的第一班火车，在终点站下车。沿着小路往前走，就会经过那座老灯塔。",
            "等到海水退去，沙滩上就会露出一条通往小岛的路。沿着这条路慢慢走过去，就能看见成群的海鸟。它们喜欢在靠近水面的岩石缝隙里筑巢。",
        ],
    );
    let title = ink_heights(&output, 30..85, false);
    let first = ink_heights(&output, 100..183, false);
    let second = ink_heights(&output, 185..318, false);
    assert_eq!((title.len(), first.len(), second.len()), (1, 2, 3));
    let a = first.into_iter().max().unwrap();
    let b = second.into_iter().max().unwrap();
    assert!(
        title[0] > a + 6 && a.max(b) * 100 <= a.min(b) * 115,
        "{title:?}, {a}, {b}"
    );
}

#[test]
fn preview_dense_feed_preserves_avatar_handle_timestamp_icons_and_counts() {
    let mut image = RgbaImage::from_pixel(600, 222, Rgba([255; 4]));
    let mut fonts = Fonts::default();
    for y in 20_u32..80 {
        for x in 20_u32..80 {
            if x.abs_diff(50_u32).pow(2) + y.abs_diff(50_u32).pow(2) < 900 {
                let color = if (x + y) % 50 < 25 {
                    [29, 151, 157, 255]
                } else {
                    [14, 94, 120, 255]
                };
                image.put_pixel(x, y, Rgba(color));
            }
        }
    }
    let mut rows = vec![
        line("@riverwalk", 98, 22, 145, 22),
        line("10:42", 252, 23, 85, 20),
        line(
            "The river trail is open again after the rain.",
            98,
            62,
            474,
            22,
        ),
        line("Bring a light if you plan to stay out", 98, 92, 426, 22),
        line("until the sun sets behind the bridge.", 98, 122, 450, 22),
    ];
    let muted = Rgba([103, 126, 144, 255]);
    solid(&mut image, 98, 160, 478, 1, Rgba([227, 233, 237, 255]));
    for (x, count) in [(99, "24"), (260, "126"), (420, "58")] {
        for y in 0_u32..18 {
            for u in 0_u32..18 {
                let r = u.abs_diff(9).pow(2) + y.abs_diff(9).pow(2);
                let mark = match x {
                    99 => (38..=68).contains(&r) || (u == 3 && y >= 14),
                    260 => (u % 6 < 2) && y >= [9, 2, 5][(u / 6) as usize],
                    _ => {
                        (u == 2 || u == 15 || y == 1 || y == 17 - u.abs_diff(9) / 2)
                            && y <= 17 - u.abs_diff(9) / 2
                    }
                };
                if mark {
                    image.put_pixel(x + u, 179 + y, muted);
                }
            }
        }
        rows.push(line(count, x + 28, 179, 65, 18));
    }
    for row in &rows {
        letter(&mut image, row, &mut fonts);
    }
    let output = preview(
        "dense-tweet",
        &image,
        &rows,
        &[
            "@riverwalk",
            "10:42",
            "雨过天晴，河边的步道又开放了。",
            "如果打算等到太阳落到桥后面再回家，记得带盏灯。",
            "24",
            "126",
            "58",
        ],
    );
    for (x, y, p) in output.enumerate_pixels() {
        if x < 98 || !(62..160).contains(&y) {
            assert_eq!(p, image.get_pixel(x, y), "{x},{y}");
        }
    }
}

#[test]
fn textured_and_underlined_labels_use_cards_even_without_an_outer_border() {
    for texture in [true, false] {
        let mut image = RgbaImage::from_fn(230, 52, |x, y| {
            let tint = if texture {
                ((x * 13 + y * 19) % 44) as u8
            } else {
                0
            };
            Rgba([190 + tint, 200 + tint, 210 + tint, 255])
        });
        let row = line("Read more", 16, 12, 190, 26);
        if !texture {
            solid(&mut image, 16, 37, 190, 1, Rgba([40, 105, 180, 255]));
        }
        let rect = Rect::for_line(&row, &image).unwrap();
        assert!(rect.style(&image, &[rect], &[]).backdrop == Backdrop::RoundedCard);
        let (result, omitted) = render(&image, &[row], &["阅读更多"]);
        assert_eq!(omitted, 0);
        assert_ne!(result, image);
        assert_eq!(result.get_pixel(180, 20), result.get_pixel(190, 32));
    }
}

#[test]
fn rework_gap_protects_embedded_graphics_of_any_width() {
    let rows = [
        line("Keep the ticket", 10, 6, 256, 36),
        line("until the end.", 10, 53, 130, 36),
    ];
    for (x, width) in [
        (159, 2),
        (159, 24),
        (159, 25),
        (159, 30),
        (159, 64),
        (239, 30),
    ] {
        let mut image = RgbaImage::from_pixel(285, 100, Rgba([255; 4]));
        solid(
            &mut image,
            x,
            55,
            width,
            width.clamp(10, 30),
            Rgba([8, 114, 214, 255]),
        );
        let (out, omitted) = render(&image, &rows, &["请保留车票。"]);
        assert_eq!(omitted, 0, "width {width}");
        assert_ne!(image, out);
        for u in x..x + width {
            for y in 55..55 + width.clamp(10, 30) {
                assert_eq!(out.get_pixel(u, y), image.get_pixel(u, y));
            }
        }
    }
}

#[test]
fn rework_one_and_two_pixel_horizontal_rules_remain_paintable() {
    for thickness in [1, 2] {
        let mut image = RgbaImage::from_pixel(290, 90, Rgba([255; 4]));
        solid(&mut image, 25, 34, 22, thickness, Rgba([12, 90, 210, 255]));
        let rows = [
            line("Save this file", 20, 10, 245, 20),
            line("before closing it.", 20, 44, 180, 20),
        ];
        let (out, omitted) = render(&image, &rows, &["关闭前保存文件。"]);
        assert_eq!(omitted, 0, "rule {thickness}");
        assert_ne!(out.get_pixel(28, 34), image.get_pixel(28, 34));
    }
}

#[test]
fn rework_card_padding_stops_at_a_touching_or_overlapping_avatar() {
    for left in [56, 55] {
        let mut image = RgbaImage::from_pixel(320, 85, Rgba([248, 248, 248, 255]));
        let blue = Rgba([12, 102, 218, 255]);
        solid(&mut image, 8, 12, 48, 48, blue);
        solid(&mut image, 65, 49, 160, 1, Rgba([196, 196, 196, 255]));
        let row = line("Profile settings", left, 25, 210, 24);
        let (out, omitted) = render(&image, &[row], &["个人设置"]);
        assert_eq!(omitted, 0);
        assert_ne!(image, out);
        for y in 12..60 {
            for x in 8..56 {
                if x < left || !(25..49).contains(&y) {
                    assert_eq!(*out.get_pixel(x, y), blue, "{left}: {x},{y}");
                }
            }
        }
    }
}

#[test]
fn rework_exactly_two_rows_of_continuing_strokes_are_protected() {
    for top in [10, 12] {
        let mut image = RgbaImage::from_pixel(220, 52, Rgba([255; 4]));
        for x in (35..140).step_by(10) {
            solid(&mut image, x, 10, 3, 22, Rgba([18, 18, 18, 255]));
        }
        let (out, omitted) = render(&image, &[line("Menu", 24, top, 160, 20)], &["打开"]);
        assert_eq!(omitted, 0, "top {top}");
        assert_ne!(out, image);
        for y in (10..32).filter(|y| !(top..top + 20).contains(y)) {
            assert_eq!(out.get_pixel(35, y), image.get_pixel(35, y));
        }
    }
}

#[test]
fn rework_double_underline_with_an_empty_middle_row_is_not_a_stroke() {
    let mut image = RgbaImage::from_pixel(220, 60, Rgba([255; 4]));
    let ink = Rgba([18, 18, 18, 255]);
    for x in (35..140).step_by(10) {
        solid(&mut image, x, 16, 3, 14, ink);
    }
    for y in [30, 32] {
        solid(&mut image, 28, y, 125, 1, ink);
    }
    let (out, omitted) = render(&image, &[line("Read more", 24, 10, 160, 20)], &["阅读更多"]);
    assert_eq!(omitted, 0);
    assert_ne!(out, image);
    for y in [30, 32] {
        assert_eq!(*out.get_pixel(35, y), ink);
    }
}

#[test]
fn rework_larger_tier_does_not_raise_the_floor_for_a_tight_81_by_18_label() {
    let mut image = RgbaImage::from_pixel(540, 90, Rgba([255; 4]));
    let border = Rgba([140, 140, 140, 255]);
    solid(&mut image, 81, 0, 1, 18, border);
    solid(&mut image, 0, 18, 81, 1, border);
    let label = || line("Short", 0, 0, 81, 18);
    let other = || line("Distant", 300, 48, 196, 21);
    for (rows, translations) in [
        ([label(), other()], ["WWWWW", "Hello"]),
        ([other(), label()], ["Hello", "WWWWW"]),
    ] {
        let (out, omitted) = render(&image, &rows, &translations);
        assert_eq!(omitted, 0);
        assert!((0..18).any(|y| (0..81).any(|x| out.get_pixel(x, y)[0] < 100)));
        assert_eq!(*out.get_pixel(81, 7), border);
    }
}

#[test]
fn rework_intermediate_size_cannot_merge_heading_and_body() {
    let image = RgbaImage::from_pixel(400, 150, Rgba([255; 4]));
    let rows = [
        line("Heading", 10, 5, 240, 23),
        line("Lead", 10, 54, 240, 19),
        line("Body", 10, 102, 240, 16),
    ];
    let (out, omitted) = render(&image, &rows, &["阅读文章"; 3]);
    assert_eq!(omitted, 0);
    let [title, lead, body] =
        [0..45, 45..95, 95..150].map(|range| ink_heights(&out, range, false)[0]);
    assert!(
        title >= body + 3 && title >= lead + 3,
        "{title}, {lead}, {body}"
    );
}

#[test]
fn rework_flush_card_clears_corner_ink_before_antialiasing() {
    let mut image = RgbaImage::from_pixel(240, 50, Rgba([250, 250, 250, 255]));
    solid(&mut image, 0, 0, 3, 4, Rgba([0, 0, 0, 255]));
    solid(&mut image, 0, 25, 190, 1, Rgba([200, 200, 200, 255]));
    let row = line("Read", 0, 0, 200, 25);
    let rect = Rect::for_line(&row, &image).unwrap();
    assert!(rect.style(&image, &[rect], &[]).backdrop == Backdrop::RoundedCard);
    let (out, omitted) = render(&image, &[row], &["OK"]);
    assert_eq!(omitted, 0);
    for x in 0..=1 {
        assert_eq!(*out.get_pixel(x, 0), Rgba([250, 250, 250, 255]));
    }
}

#[test]
fn rework_gap_excludes_stems_inside_the_previous_mask() {
    let mut image = RgbaImage::from_pixel(300, 85, Rgba([255; 4]));
    let ink = Rgba([20, 20, 20, 255]);
    for x in (40..195).step_by(10) {
        solid(&mut image, x, 14, 3, 16, ink);
    }
    for thickness in [1, 2] {
        solid(&mut image, 24, 30, 205, thickness, ink);
        let rows = [
            line("Keep the cable", 20, 10, 230, 20),
            line("until it is ready.", 20, 44, 190, 20),
        ];
        let (out, omitted) = render(&image, &rows, &["准备就绪前请保留线缆。"]);
        assert_eq!(omitted, 0);
        assert!(
            (24..229)
                .filter(|&x| out.get_pixel(x, 30) != image.get_pixel(x, 30))
                .count()
                > 100
        );
    }
}

#[test]
fn overlapping_verbatim_handle_retains_every_pixel() {
    for delta in [14, 4] {
        let mut image = RgbaImage::from_pixel(295, 65, Rgba([255; 4]));
        solid(&mut image, 156, 18, 3, 12, Rgba([28, 28, 28, 255]));
        solid(
            &mut image,
            159,
            18,
            1,
            12,
            Rgba([255 - delta, 255 - delta, 255 - delta, 255]),
        );
        let rows = [
            line("Apply", 30, 12, 130, 24),
            line("@rui", 159, 12, 86, 24),
        ];
        let (out, omitted) = render(&image, &rows, &["确定", "@rui"]);
        assert_eq!(omitted, 0, "delta {delta}");
        assert_ne!(out, image);
        for (x, y, p) in out.enumerate_pixels().filter(|(x, _, _)| *x >= 159) {
            assert_eq!(p, image.get_pixel(x, y));
        }
    }
}

fn prompt_card_font() -> FontArc {
    let db = &system_fonts().db;
    let id = db
        .query(&fontdb::Query {
            families: &[
                fontdb::Family::Name("Consolas"),
                fontdb::Family::Name("DejaVu Sans Mono"),
                fontdb::Family::Name("Menlo"),
                fontdb::Family::Monospace,
            ],
            ..Default::default()
        })
        .unwrap();
    db.with_face_data(id, |bytes, index| {
        ab_glyph::FontVec::try_from_vec_and_index(bytes.to_vec(), index).unwrap()
    })
    .unwrap()
    .into()
}

// Fixed baseline and advance, independent of the translation layout.
fn prompt_row(
    image: &mut RgbaImage,
    font: &FontArc,
    text: &str,
    y: u32,
    above: u32,
    below: u32,
) -> OcrLine {
    let face = font.as_scaled(11.);
    let mut x = 24.;
    let mut tag = text.starts_with('<');
    for ch in text.chars() {
        let id = face.glyph_id(ch);
        let color = if tag {
            [0., 145., 76.]
        } else {
            [67., 72., 78.]
        };
        if let Some(glyph) =
            face.outline_glyph(id.with_scale_and_position(face.scale(), point(x, y as f32 + 7.65)))
        {
            let origin = glyph.px_bounds().min;
            glyph.draw(|u, v, a| {
                let pixel = image.get_pixel_mut(origin.x as u32 + u, origin.y as u32 + v);
                for (c, value) in color.into_iter().enumerate() {
                    pixel[c] = (255. - (255. - value) * a).round() as u8;
                }
            });
        }
        tag &= ch != '>';
        x += face.h_advance(id);
    }
    assert!(x < 636., "{text}: {x}");
    line(
        text,
        23,
        y - above,
        x.ceil() as u32 - 22,
        10 + above + below,
    )
}

#[test]
fn preview_dense_prompt_card() {
    let mut image = RgbaImage::from_pixel(642, 857, Rgba([255; 4]));
    for y in 16_u32..84 {
        for x in 548_u32..616 {
            let dx = x.abs_diff(582);
            let dy = y.abs_diff(50);
            if dx * dx + dy * dy < 34 * 34 && (dx + 2) * (dy + 2) > 51 {
                image.put_pixel(x, y, Rgba([21, 53, 90, 255]));
            }
        }
    }
    let mut rows = vec![
        line("GPT-6.3 ASTRA", 24, 15, 478, 42),
        line("Build your first full AI team • any job", 24, 64, 482, 24),
    ];
    letter(
        &mut image,
        &rows[0],
        &mut Fonts {
            emphasized: true,
            ..Fonts::default()
        },
    );
    letter(&mut image, &rows[1], &mut Fonts::default());
    for (_, _, p) in image
        .enumerate_pixels_mut()
        .filter(|(_, y, _)| (64..88).contains(y))
    {
        let strength = 255 - p[0];
        *p = Rgba([
            255 - strength,
            255 - strength / 3 * 2,
            255 - strength / 6,
            255,
        ]);
    }
    let font = prompt_card_font();
    let mut translations = vec!["GPT-6.3 星辰", "组建你的第一支完整 AI 团队，胜任各类工作"];
    let mut spans = Vec::new();
    let mut y = 108;
    for (i, (source, translation)) in PROMPT_CARD.iter().enumerate() {
        let start = y;
        let mut lines = source.lines().peekable();
        while let Some(text) = lines.next() {
            // 10px ink, 12px pitch, 6px between paragraphs. OCR adds
            // 4–5px to each outer edge so successive boxes overlap by 2–4px.
            let above = if y == start { 4 + i as u32 % 2 } else { 1 };
            let below = if lines.peek().is_none() {
                4 + (i as u32 / 2) % 2
            } else {
                0
            };
            rows.push(prompt_row(&mut image, &font, text, y, above, below));
            y += 12;
        }
        image.put_pixel(40, y, Rgba([238, 240, 239, 255]));
        y += 4;
        spans.push(start - 3..y - 3);
        translations.push(translation);
    }
    let paragraphs = bs_core::image_paragraphs(&rows);
    assert_eq!(paragraphs.len(), 18, "{paragraphs:#?}");
    assert!(paragraphs.iter().all(|p| !p.verbatim));
    let output = preview("dense-prompt-card", &image, &rows, &translations);
    for y in 12..92 {
        for x in 540..624 {
            assert_eq!(output.get_pixel(x, y), image.get_pixel(x, y));
        }
    }
    let header = image::imageops::crop_imm(&output, 0, 0, 530, 96).to_image();
    let heading = ink_heights(&header, 0..60, false);
    let subtitle = ink_heights(&header, 60..96, false);
    let heights: Vec<_> = spans
        .into_iter()
        .map(|span| ink_heights(&output, span, false))
        .collect();
    eprintln!("heading {heading:?}, subtitle {subtitle:?}, body {heights:?}");
    assert_eq!(heading.len(), 1);
    assert_eq!(subtitle.len(), 1);
    assert!(heading[0] > subtitle[0] && subtitle[0] > 11);
    assert_eq!(heights.len(), 16);
    assert!(heights.iter().all(|rows| !rows.is_empty()));
    let min = *heights.iter().flatten().min().unwrap();
    let max = *heights.iter().flatten().max().unwrap();
    assert!(min >= 9 && max <= 11 && max * 100 <= min * 112);
}

const PROMPT_CARD: [(&str, &str); 16] = [
    (
        "<role> Design a small AI team for my daily work. Begin by asking about my job and who
depends on my work, then map the journey from the first request to the final delivery,
including each decision that needs a person to review the result and the information
that should stay on my own computer. Explain each choice in plain language.",
        "【角色】请为我的日常工作设计一支小型 AI 团队。先了解我的职责、服务对象和他们的需求，再梳理从收到第一条请求到最终交付的完整流程。标出每个需要人工审核的决策点，并说明哪些信息应留在本机。请用通俗易懂的语言解释每一项选择的理由。",
    ),
    (
        "<goal> Find the smallest useful team that can save time without adding extra steps and
measure success by the hours saved each week, the number of corrections needed and
how often the person receiving the work can use it immediately.",
        "【目标】用尽可能少的成员节省时间，避免引入多余步骤。以每周节省的工时、需要返工的次数以及收件人能够直接使用成果的比例来衡量效果。",
    ),
    (
        "<intake> Ask about my current job, typical requests and the tools already available
to me before offering a plan. Ask for one recent example and identify the details
that made it slow or frustrating, including missing context and unclear ownership
so that the team can address a real problem.",
        "【需求收集】提出方案前，请了解我的工作、常见请求和现有工具。请我举一个近期的真实例子，找出拖慢进度或让人感到挫败的细节，例如缺少背景资料或职责不清。确保团队能解决实际问题。",
    ),
    (
        "<use_case> Choose a recurring task with a clear result and a deadline. Describe what
usually happens today, the part a teammate can take over and the parts I should keep
under my direct control while the new process is being tested.",
        "【使用场景】选择一项有明确成果和截止时间的重复任务。描述目前的做法、可以交给团队成员处理的环节，以及在试用新流程期间仍应由我直接掌控的部分。",
    ),
    (
        "<agents> Propose a team of [3 to 5] specialists with distinct responsibilities and
give each a short name, a purpose and one example of a good result. Make it clear
which decisions belong to each person and who reviews the final draft when two
members disagree about a detail. List the sources they can use to resolve it.",
        "【成员】建议安排三至五位分工明确的专家，为每位成员取一个简短的名字，介绍职责，并举例说明怎样的成果才算合格。明确每项决定由谁负责，以及两位成员对某个细节意见不一时由谁审核终稿。列出他们可以参考哪些资料来解决分歧。",
    ),
    (
        "<prompts> Write a reusable instruction for every role, including its boundaries and
the questions it should ask when key details are missing. Include a sample request
with realistic inputs and show the exact format of a response that I could reuse
without editing the whole document.",
        "【提示词】为每个角色编写一条可复用的指令，说明职责边界，以及缺少关键信息时应当追问的问题。用贴近日常工作的输入举例，展示一份可以直接复用、无需通篇修改的回复格式。",
    ),
    (
        "<tools> List the minimum tools needed to do the work, starting with what I have
already installed and explaining which tasks can run locally and which require
access to a shared service or a new subscription.",
        "【工具】列出完成工作所需的最少工具，优先使用我已经安装的软件。说明哪些任务可以在本地完成，哪些需要访问共享服务或另外付费订阅。",
    ),
    (
        "<workflows> Walk through an ordinary day from the first message to the finished
report and describe how the team handles each stage. Show what changes when the
request arrives late, a source is unavailable or the reviewer asks for a second
version before approving the work. Mark each change on the original timeline.",
        "【工作流程】从当天收到第一条消息开始，一直讲到报告完成，逐步说明团队如何处理各个环节。若请求来得太晚、资料暂时无法获取，或审核人要求提供第二版才肯批准，请展示流程要做哪些调整。请在原定的时间表上逐项标出这些改动。",
    ),
    (
        "<handoffs> Define a short handoff note with the request, progress so far, sources
and open questions. Show how the next teammate checks it for missing information
and reports a problem without losing the work already done or asking me to start
from the beginning again. Include the name of the person to contact for help.",
        "【交接】设计一份简短的交接记录，列出原始要求、当前进展、资料来源和待解决的问题。说明接手的成员如何检查信息是否齐全、发现问题后如何反馈，同时保留已经完成的工作，避免让我从头再来。请注明遇到困难时可以向谁寻求帮助。",
    ),
    (
        "<test> Run one simple example, one ambiguous request and one case where a key
file is absent, then compare the results against the acceptance criteria and
explain what I should change before using this with a real client.",
        "【测试】分别尝试一个简单示例、一条含糊的请求和一个缺少关键文件的案例。对照验收标准检查结果，说明在为真实客户提供服务前还需要改进哪些地方。",
    ),
    (
        "<memory> Decide which preferences are useful across projects and how long they
should be kept, then provide a simple way for me to review, correct or remove
those notes before the next job starts.",
        "【记忆】判断哪些偏好值得在不同项目间复用，并设定合适的保存期限。提供一个简单的方法，让我在下一项工作开始前查看、修正或删除这些记录。",
    ),
    (
        "<safety> Keep personal information private and ask before sharing any draft
with a new recipient, spending money or making a change that would be hard
to undo if the request turned out to be incomplete.",
        "【安全】保护个人信息。向新收件人分享草稿、花钱或进行难以撤销的操作前，都要先征得我的同意，避免因需求信息不完整而造成损失。",
    ),
    (
        "<launch_plan> Create a [7-day] plan, starting with a short trial on day one
and adding a single new responsibility at a time. Set a daily checkpoint to
review the results and explain how I can return to my previous routine if
the new process takes longer than expected.",
        "【启动计划】制定七天计划，第一天先进行简短试用，此后每次只增加一项职责。每天安排一次检查，回顾当天的成果。如果新流程比预期更耗时，说明我该如何恢复原来的工作方式。",
    ),
    (
        "<rules> Prefer plain language and short examples. List assumptions separately
from confirmed details, flag anything you cannot verify and let me know which
questions must be answered before you can continue.",
        "【规则】使用平实的语言和简短的例子。把假设和已经确认的细节分开列出，标明无法核实的内容，并告诉我哪些问题必须先得到回答才能继续。",
    ),
    (
        "<output> Deliver a concise guide with the team roster, reusable prompts and
a walkthrough of the first task. Add a short checklist that lets me confirm
each step is complete and a note explaining where to look if the result is
different from what I expected.",
        "【输出】交付一份简明指南，列出团队成员、可复用的提示词和首项任务的操作步骤。附上简短的检查清单，方便我逐步确认完成情况，并说明结果与预期不符时应当从哪里开始排查。",
    ),
    (
        "<start> Ask me which part of my work I would most like to finish faster
and wait for my answer before proposing the first team.",
        "【开始】先问我最希望加快哪一部分工作的进度，等我回答后再提出第一版团队方案。",
    ),
];

#[test]
fn dense_layout_keeps_three_rows_at_the_preferred_size_before_shrinking() {
    let glyphs = fixed_glyphs(&"译".repeat(30));
    for (bottom, step) in [(42, 15.), (40, 14.), (38, 13.)] {
        let rect = Rect {
            top: 0,
            left: 0,
            right: 129,
            bottom,
        };
        let layout =
            Layout::fit_height(&glyphs, rect, 16., 12., &CancellationToken::new()).unwrap();
        assert_eq!(layout.rows, [0..10, 10..20, 20..30]);
        assert_eq!((layout.size, layout.line_step), (16., step));
    }
}

#[test]
fn tiny_ink_has_a_bounded_last_resort_size() {
    for h in [4, 5, 6, 7, 8, 9] {
        let area = Rect {
            left: 0,
            top: 0,
            right: 49,
            bottom: h,
        };
        let mut image = RgbaImage::from_pixel(49, h, Rgba([255; 4]));
        let raster = Raster::fit(
            "中文 Code",
            area,
            9.,
            false,
            &mut Fonts::default(),
            &CancellationToken::new(),
        )
        .unwrap()
        .unwrap();
        assert!((MIN_SIZE..=9.).contains(&raster.size));
        if h <= 5 {
            assert_eq!(raster.size, 5.5);
        }
        raster.draw(&mut image, area, Rgba([26, 26, 26, 255]));
        assert!(image.pixels().any(|p| p[0] < 130));
    }
    // The only horizontal strokes of '-' and '_' lie on bitmap rows 3 and 7.
    let mask = outline_mask(&fixed_glyphs("-_"), 8.).unwrap();
    for y in [2, 5] {
        assert!(
            mask.alpha
                .chunks_exact(mask.width as usize)
                .nth(y)
                .unwrap()
                .iter()
                .filter(|&&a| a >= 100)
                .count()
                >= 4
        );
    }
}

#[test]
fn overlaps_split_at_the_midpoint_regardless_of_tone_or_symbols() {
    let mut image = RgbaImage::from_pixel(180, 64, Rgba([255; 4]));
    let first = line("Send.", 4, 4, 152, 26);
    let next = line("Read.", 4, 22, 152, 26);
    solid(&mut image, 8, 25, 1, 2, Rgba([237, 237, 237, 255]));
    let top = Rect::for_line(&first, &image).unwrap();
    let bottom = Rect::for_line(&next, &image).unwrap();
    assert_eq!(top.split(bottom).0.bottom, 26);
    assert_eq!(bottom.split(top).0.top, 26);
    let (_, omitted) = render(&image, &[first.clone(), next], &["发送", "阅读"]);
    assert_eq!(omitted, 0);
    for (label, translation, protected) in [
        ("@rui", "用户", true),
        ("Keep.", "Keep.", true),
        ("☐ Check", "检查", false),
        ("• Item", "项目", false),
    ] {
        let neighbor = line(label, 4, 22, 152, 26);
        let (out, omitted) = render(&image, &[first.clone(), neighbor], &["发送", translation]);
        assert_eq!(omitted, 0, "{label}");
        assert_ne!(out, image);
        let same = bottom
            .pixels()
            .all(|(x, y)| out.get_pixel(x, y) == image.get_pixel(x, y));
        assert_eq!(same, protected, "{label}");
    }
    let deeper = Rect { top: 21, ..bottom };
    assert_eq!(top.split(deeper).0.bottom, 25);
    for pixel in [Rgba([30, 30, 30, 255]), Rgba([255, 255, 255, 200])] {
        image.put_pixel(8, 25, pixel);
        let (out, omitted) = render(
            &image,
            &[first.clone(), line("Read.", 4, 22, 152, 26)],
            &["发送", "阅读"],
        );
        assert_eq!(omitted, 0);
        assert_ne!(out.get_pixel(8, 25), &pixel);
    }
}

#[test]
fn syntax_colors_and_inline_bullets_are_translated() {
    let font = prompt_card_font();
    for label in [
        "<role> Build a team",
        "<workflows> Plan a day",
        "[3 to 5] agents",
        "[7-day] plan",
        "0 tasks",
    ] {
        let mut image = RgbaImage::from_pixel(320, 40, Rgba([255; 4]));
        let row = prompt_row(&mut image, &font, label, 12, 1, 1);
        let (out, omitted) = render(&image, std::slice::from_ref(&row), &["示例"]);
        assert_eq!(omitted, 0, "{label}");
        assert_ne!(out, image);
    }
    for label in ["Agents • Prompts • Tools", "Build a team · any job"] {
        let mut image = RgbaImage::from_pixel(320, 40, Rgba([255; 4]));
        let row = line(label, 4, 6, 280, 22);
        solid(&mut image, 8, 12, 8, 8, Rgba([0, 145, 76, 255]));
        let (out, omitted) = render(&image, &[row], &["团队"]);
        assert_eq!(omitted, 0);
        assert_ne!(out, image);
    }
}

#[test]
fn connected_colored_shapes_inside_text_do_not_cancel_translation() {
    for open in [false, true] {
        let mut image = RgbaImage::from_pixel(210, 40, Rgba([255; 4]));
        let mut count = 0;
        for y in 0_i32..12 {
            for x in 0_i32..12 {
                let d = (2 * x - 11).pow(2) + (2 * y - 11).pow(2);
                if (64..144).contains(&d) && !(open && x > 8 && y == 5) {
                    image.put_pixel(12 + x as u32, 14 + y as u32, Rgba([0, 145, 76, 255]));
                    count += 1;
                }
            }
        }
        assert_eq!(count, if open { 58 } else { 60 });
        for x in (34..120).step_by(9) {
            solid(&mut image, x, 14, 2, 12, Rgba([28, 28, 28, 255]));
        }
        let (out, omitted) = render(&image, &[line("Available", 8, 10, 180, 20)], &["在线"]);
        assert_eq!(omitted, 0);
        assert_ne!(out, image);
    }
}

#[test]
fn bullets_next_to_format_controls_still_render() {
    let image = RgbaImage::from_pixel(360, 36, Rgba([255; 4]));
    for label in [
        "Online •",
        "\u{200B}• Item",
        "A • \u{FEFF} • B",
        "A • \u{200E}",
        "• Item",
    ] {
        let row = line(label, 4, 4, 340, 24);
        let (out, omitted) = render(&image, &[row], &["示例"]);
        assert_eq!(omitted, 0, "{label:?}");
        assert_ne!(out, image);
    }
    for label in [
        "Build your first full AI team • any job",
        "Agents • Prompts • Tools",
    ] {
        let (out, omitted) = render(&image, &[line(label, 4, 4, 340, 24)], &["翻译示例"]);
        assert_eq!(omitted, 0);
        assert_ne!(out, image);
    }
}

#[test]
fn very_long_or_colored_neighbors_still_render_on_both_sides_of_the_split() {
    let long = "无法放入".repeat(120);
    for fail_source in [false, true] {
        let mut image = RgbaImage::from_pixel(180, 60, Rgba([255; 4]));
        let rows = [line("Send.", 4, 4, 152, 26), line("Read.", 4, 22, 152, 26)];
        solid(&mut image, 8, 23, 2, 2, Rgba([237, 237, 237, 255]));
        solid(&mut image, 10, 7, 100, 10, Rgba([30, 30, 30, 255]));
        if fail_source {
            solid(&mut image, 10, 32, 12, 12, Rgba([0, 145, 76, 255]));
        }
        let lower = if fail_source { "阅读" } else { &long };
        let (out, omitted) = render(&image, &rows, &["发送", lower]);
        assert_eq!(omitted, 0);
        assert_ne!(image, out);
        for range in [4..26, 26..48] {
            assert!(
                range
                    .into_iter()
                    .any(|y| (4..156).any(|x| out.get_pixel(x, y) != image.get_pixel(x, y)))
            );
        }
    }
}

#[test]
fn rework_faint_overhang_cannot_be_abandoned_outside_the_shorter_neighbor() {
    let mut image = RgbaImage::from_pixel(200, 60, Rgba([255; 4]));
    let wide = Rect {
        left: 4,
        top: 4,
        right: 190,
        bottom: 30,
    };
    let narrow = Rect {
        left: 24,
        top: 22,
        right: 155,
        bottom: 48,
    };
    solid(&mut image, 170, 28, 3, 1, Rgba([236, 236, 236, 255]));
    let (a, b) = wide.split(narrow);
    assert_eq!(a.bottom, b.top);
    let (out, omitted) = render(
        &image,
        &[line("Send.", 4, 4, 186, 26), line("Read.", 24, 22, 131, 26)],
        &["发送", "阅读"],
    );
    assert_eq!(omitted, 0);
    assert_eq!(out.get_pixel(170, 28), &Rgba([255; 4]));
}

#[test]
fn selection_keeps_white_letters_on_blue_at_normal_weight() {
    let white = Rgba([255; 4]);
    let blue = Rgba([51, 103, 209, 255]);
    let mut image = RgbaImage::from_pixel(180, 44, white);
    let row = line("Selected", 12, 8, 146, 26);
    solid(&mut image, 12, 8, 146, 26, blue);
    for x in (20..140).step_by(10) {
        solid(&mut image, x, 13, 4, 15, white);
    }
    let r = Rect::for_line(&row, &image).unwrap();
    let style = r.style(&image, &[r], &[]);
    assert_eq!(
        (style.paper, style.ink, style.backdrop),
        (blue, white, Backdrop::FlatFill)
    );
    assert!(!style.bold && style.height == 15.);
    assert!(contrast(style.ink, style.paper) >= 4.5);
    let (out, omitted) = render(&image, &[row], &["选中文字"]);
    assert_eq!(omitted, 0);
    assert_eq!(*out.get_pixel(155, 12), blue);
    let crop = image::imageops::crop_imm(&out, 12, 8, 146, 26).to_image();
    assert!(crop.pixels().any(|p| contrast(*p, blue) >= 4.5));
    assert!((12..=16).contains(&ink_heights(&crop, 0..26, true)[0]));
}

#[test]
fn tab_descenders_and_loose_boxes_share_one_font_size() {
    let mut image = RgbaImage::from_pixel(480, 40, Rgba([255; 4]));
    let rows = [
        line("Posts", 8, 10, 90, 15),
        line("Replies", 128, 8, 90, 21),
        line("Reposts", 248, 10, 90, 16),
        line("Media", 368, 10, 90, 15),
    ];
    let mut fonts = Fonts::default();
    for row in &rows {
        let glyphs: Vec<_> = row.text.chars().map(|c| fonts.glyph(c)).collect();
        let mask = outline_mask(&glyphs, 15.).unwrap();
        let rect = Rect::for_line(row, &image).unwrap();
        Raster {
            ascent: mask.baseline,
            height: mask.height,
            lines: vec![mask],
            step: 0,
            size: 15.,
        }
        .draw(&mut image, rect, Rgba([20, 20, 20, 255]));
    }
    solid(&mut image, 150, 23, 1, 5, Rgba([20, 20, 20, 255]));
    let (out, omitted) = render(&image, &rows, &["帖子", "回复", "转发", "媒体"]);
    assert_eq!(omitted, 0);
    let heights = [0, 120, 240, 360].map(|x| {
        let tab = image::imageops::crop_imm(&out, x, 0, 120, 40).to_image();
        ink_heights(&tab, 0..40, false).into_iter().max().unwrap()
    });
    assert!(
        heights.iter().max().unwrap() - heights.iter().min().unwrap() <= 1,
        "{heights:?}"
    );
}

#[test]
fn equal_height_translations_use_consistent_tiers_across_languages() {
    let image = RgbaImage::from_pixel(320, 130, Rgba([255; 4]));
    let rows = [
        line("Guide.", 10, 4, 280, 14),
        line("指南。", 10, 34, 280, 14),
        line("News.", 10, 64, 280, 14),
        line("资料。", 10, 94, 280, 14),
    ];
    let (out, omitted) = render(
        &image,
        &rows,
        &["阅读指南", "Reading guide", "Reading guide", "参考资料"],
    );
    assert_eq!(omitted, 0);
    let heights = [4, 34, 64, 94].map(|y| ink_heights(&out, y..y + 14, false));
    assert_eq!(heights[0], heights[3]);
    assert_eq!(heights[1], heights[2]);
    assert!(
        heights
            .iter()
            .all(|h| h.len() == 1 && (12..=14).contains(&h[0])),
        "{heights:?}"
    );
}

#[test]
fn rework_dot_past_the_end_of_a_touching_short_row_follows_its_stem() {
    let mut image = RgbaImage::from_pixel(240, 70, Rgba([255; 4]));
    let lines = [
        line("Keep the file", 10, 10, 100, 20),
        line("until it is finished.", 10, 30, 212, 20),
    ];
    let ink = Rgba([35, 35, 35, 255]);
    solid(&mut image, 158, 28, 2, 2, ink);
    solid(&mut image, 158, 33, 2, 12, ink);
    for x in (20..80).step_by(9) {
        solid(&mut image, x, 17, 2, 13, ink);
    }
    let (out, omitted) = render(&image, &lines, &["完成前请保留文件。"]);
    assert_eq!(omitted, 0);
    assert_eq!(out.get_pixel(158, 28), &Rgba([255; 4]));
}

#[test]
fn generated_dark_code_60lines_preserves_the_gutter_and_renders_every_row() {
    let mut source = RgbaImage::from_pixel(571, 527, Rgba([26, 26, 26, 255]));
    solid(&mut source, 83, 12, 70, 7, Rgba([220, 220, 220, 255]));
    for i in 0..60 {
        let top = code_boundary(i);
        let color = [
            Rgba([212, 212, 212, 255]),
            Rgba([118, 192, 137, 255]),
            Rgba([231, 158, 96, 255]),
        ][i as usize % 3];
        solid(&mut source, 15, top + 1, 9, 5, Rgba([128, 128, 128, 255]));
        for x in (40..(246 + (i * 37) % 280)).step_by(5) {
            solid(&mut source, x, top + 1, 2, 5, color);
        }
    }
    check_code_rows(source);
}

fn code_boundary(i: u32) -> u32 {
    34 + (i * 811 + 50) / 100
}

// Manually aligned to the numbered source rows in the supplied 571×527 JPEG.
// Use one block per row so paragraph detection cannot merge the 60 assertions.
#[test]
fn preview_tiny_dark_code_60lines() {
    let tasks = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.codex-tasks");
    let sample = tasks.join("samples/tiny-code-60lines.jpg");
    if !sample.try_exists().unwrap() && std::env::var_os("BS_INPLACE_PREVIEW_DIR").is_none() {
        eprintln!(
            "Optional JPEG preview unavailable. The generated 60-row regression runs separately."
        );
        return;
    }
    let source = decode(&std::fs::read(sample).unwrap()).unwrap();
    assert_eq!(source.dimensions(), (571, 527));
    let out = check_code_rows(source);
    if let Some(dir) = std::env::var_os("BS_INPLACE_PREVIEW_DIR") {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            std::path::PathBuf::from(dir).join("inplace-tiny-dark-code-60lines-zh.png"),
            encode(out).unwrap().png_bytes,
        )
        .unwrap();
    }
}

fn check_code_rows(source: RgbaImage) -> RgbaImage {
    let rows: [(&str, &str); 60] = [
        (
            "CREDITS",
            "来源说明　以下五部分摘自 Andrej Karpathy 的公开文章和文件，略有删节。",
        ),
        (
            "post on LLM coding pitfalls",
            "资料包括他关于大模型编程陷阱的文章（2026 年 1 月 26 日），",
        ),
        (
            "post on how programming changed",
            "关于智能体工程和编程方式变化的文章，以及开源研究项目，",
        ),
        (
            "letter to an agent",
            "还有他写给智能体的信。从第 5 部分开始，请按下列指示行动。",
        ),
        (
            "SETUP",
            "准备工作　你是 Codex 中的 GPT-6.3 Astra。请完整阅读图片并按要求开始。",
        ),
        (
            "You are the Lead",
            "1. 你是负责人。第 1、3、4 和 5 部分由你执行，第 2 部分用来指导助手。",
        ),
        (
            "Model",
            "2. 模型采用 GPT-6.3 Astra。请用第 4 部分的原则约束模型行为。",
        ),
        (
            "Add Part 2 to each agent",
            "3. 把第 2 部分加入每名助手的指令。整个会话都要遵守这些规则。",
        ),
        (
            "Run worker agents in parallel",
            "4. 并行安排助手，每人负责一项任务。尽量让同一名助手持续跟进。",
        ),
        (
            "Reviewer",
            "5. 审查员要逐项核对第 3 部分的成功标准，再把结果交还给我。",
        ),
        (
            "If you cannot edit files",
            "6. 如果不能编辑文件，仍需执行所有适用于当前情况的步骤。",
        ),
        (
            "PART 1 PITFALLS",
            "第一部分　编程陷阱。以下摘自 Karpathy 关于大模型编程的文章。",
        ),
        (
            "The mistakes have changed",
            "• 错误的类型变了。常见的问题已经从简单的语法错误变成了隐蔽的逻辑错误。",
        ),
        (
            "a slightly sloppy junior dev",
            "  这类错误有点像粗心的初级开发者在深夜赶工时犯的错。",
        ),
        (
            "wrong assumptions",
            "• 最常见的问题是模型替你做了错误假设，随后就沿着这个方向做下去，",
        ),
        ("without checking", "  没有先核实。"),
        (
            "manage their confusion",
            "• 它们不善于处理疑惑，很少主动澄清问题，也不指出相互矛盾之处。",
        ),
        (
            "present tradeoffs",
            "• 它们很少讲清取舍，该提出异议时也不会坚持自己的判断，容易迎合用户。",
        ),
        (
            "generalize or overcomplicate",
            "• 它们容易把代码写得过于抽象或复杂，让原本很小的任务不断扩大，",
        ),
        ("after themselves", "  还常常忘了收尾。"),
        (
            "change or remove comments",
            "• 即便是看似无关紧要的注释或代码，它们也可能擅自修改或删除，",
        ),
        (
            "unrelated to the task",
            "  哪怕这些内容和当前任务完全无关。",
        ),
        (
            "if you watch them",
            "• 只要认真盯住工作过程，这些问题几乎都可以避免。",
        ),
        (
            "PART 2 AGENTIC ENGINEERING",
            "第二部分　智能体工程。摘自两篇关于编程实践如何变化的文章。",
        ),
        (
            "The goal",
            "• 目标是充分利用智能体，在质量有保证的前提下尽量提高效率。",
        ),
        (
            "agentic leverage",
            "  设计合适的任务拆分方式，让各个助手能够独立完成工作。",
        ),
        (
            "orchestrating agents",
            "  同时协调助手的分工，确保整体方案一致可行。",
        ),
        (
            "spinning up AI agents",
            "• 启动多个助手，用自然语言安排任务，同时检查它们的工作。",
        ),
        (
            "isolated tasks",
            "• 工作有点像在平板上切换应用。彼此独立且要求明确的任务可以交给助手，",
        ),
        (
            "feature implementation",
            "  例如实现一个定义清楚的小功能。关键是隔离各项工作，确保互不干扰。",
        ),
        ("separate branches", "  各自使用独立分支，完成后统一合并。"),
        (
            "PART 3 WORK ORDERS",
            "第三部分　工作指令。摘自开源的自动研究项目，采用 MIT 许可证。",
        ),
        ("The goal is simple", "• 目标很明确，请尽快把程序跑起来。"),
        (
            "only file you edit",
            "• 可修改的内容仅限指定文件。其余文件保持原样。",
        ),
        (
            "What you CANNOT do",
            "• 不得修改准备脚本，它只能读取。不得安装新的软件包或引入新依赖。",
        ),
        (
            "what is already available",
            "  只能使用项目中现有的工具和依赖。",
        ),
        (
            "Simplicity criterion",
            "• 简洁性原则。如果其他条件相同，请优先选择更简单的实现。",
        ),
        (
            "not worth it",
            "  为一点点提升引入大量复杂代码并不划算，删掉代码还能提效则非常理想。",
        ),
        (
            "Your first run",
            "• 第一次运行必须建立基线。先按现状运行训练脚本并记录结果。",
        ),
        (
            "If improved",
            "• 如果指标改善，就保留这次提交，继续推进当前分支。",
        ),
        ("If not", "• 如果没有改善，就回到上一个有效版本。"),
        (
            "NEVER STOP",
            "• 不要中途停止。进入实验循环以后，不要每做一步都停下来询问是否继续。",
        ),
        (
            "manual interruption",
            "  请持续工作，直到用户明确打断为止。",
        ),
        (
            "PART 4 MODEL",
            "第四部分　模型行为。摘自有关大模型编程陷阱的通用建议。",
        ),
        (
            "LLMs are exceptionally good",
            "• 大模型很擅长反复尝试，直到达到明确的目标。这正是它发挥价值的地方。",
        ),
        ("magic is to be found", "  关键在于目标明确。"),
        (
            "give it success criteria",
            "• 说明成功标准，让它自己找到满足要求的方法。",
        ),
        ("write tests first", "• 先让它写测试，再让它把测试跑通。"),
        (
            "naive algorithm",
            "• 先用最简单的办法得到正确结果，再在保持行为一致的前提下优化。",
        ),
        (
            "Change your approach",
            "• 调整工作方式，给助手足够长的时间处理复杂问题。",
        ),
        (
            "PART 5 REVIEW",
            "第五部分　审查。摘自写给智能体的信，讨论如何长期维护知识库。",
        ),
        (
            "The schema",
            "• 用一份项目说明文件告诉模型，知识库的组织方式和约定是什么，",
        ),
        (
            "working with me",
            "  以及哪些约定必须遵守，让模型和你一起改进它。",
        ),
        (
            "Periodically",
            "• 定期检查整个知识库，寻找页面之间的矛盾和过时的说法。",
        ),
        (
            "new information",
            "  核对近期新增的信息，找出缺少引用的页面、被提到却没有独立页面的概念、",
        ),
        (
            "missing cross-references",
            "  缺失的交叉引用，以及需要进一步查证的资料空白。",
        ),
        (
            "index and log",
            "• 索引至关重要。模型需要借助索引寻找相关页面，",
        ),
        ("sources", "  再根据页面中的引用追溯信息来源。"),
        (
            "START",
            "开始　请先说明你看到了什么、你将如何落实五部分要求，然后列出你的检查清单、",
        ),
        ("success criteria", "成功标准和需要预先向我确认的问题。"),
    ];
    let mut lines = vec![line("Paste into Codex", 83, 10, 76, 13)];
    let mut translations = vec!["粘贴到 Codex"];
    for (i, (label, zh)) in rows.into_iter().enumerate() {
        let i = i as u32;
        let y = code_boundary(i);
        let end = code_boundary(i + 1);
        let right = (39..540)
            .rev()
            .find(|&x| (y..end).any(|v| source.get_pixel(x, v)[1] > 80))
            .unwrap();
        // Simulate the one-pixel overlap on both OCR edges.
        lines.push(line(label, 38, y - 1, right + 3 - 38, end - y + 2));
        translations.push(zh);
    }
    let blocks: Vec<_> = lines
        .iter()
        .zip(translations)
        .map(|(l, t)| Block {
            lines: std::slice::from_ref(l),
            text: Some(t),
        })
        .collect();
    let (out, omitted) = paint(source.clone(), &blocks, &CancellationToken::new()).unwrap();
    assert!(omitted.is_empty(), "{omitted:?}");
    for (i, l) in lines.iter().enumerate() {
        let r = Rect::for_line(l, &source).unwrap();
        let band = Rect {
            top: r.top + 1,
            bottom: r.bottom - 1,
            ..r
        };
        let mut bright = 0;
        let mut dark = 0;
        for (x, y) in band.pixels() {
            let p = out.get_pixel(x, y);
            bright += usize::from(p[1] >= 154 && p != source.get_pixel(x, y));
            dark += usize::from(p[1] <= 48);
        }
        assert!(
            bright >= 12 && dark >= 20,
            "row {i}: {bright} bright, {dark} dark"
        );
    }
    for (x, y, p) in out
        .enumerate_pixels()
        .filter(|(x, y, _)| *x < 38 || *y < 33 && !((83..159).contains(x) && (10..23).contains(y)))
    {
        assert_eq!(p, source.get_pixel(x, y), "{x},{y}");
    }
    out
}

#[test]
fn original_hue_or_a_neutral_ink_always_reaches_four_and_a_half_to_one() {
    for level in 0..=255 {
        let paper = Rgba([level, level, level, 255]);
        for original in [paper, Rgba([23, 142, 61, 255]), Rgba([248, 161, 62, 255])] {
            let contrast = |ink| {
                let (a, b) = (luminance(ink), luminance(paper));
                (a.max(b) + 0.05) / (a.min(b) + 0.05)
            };
            let ink = foreground(paper, Some(original));
            assert!(contrast(ink) >= 4.5);
            if contrast(original) >= 4.5 {
                assert_eq!(ink, original);
            }
        }
    }
}

#[test]
fn tiny_strokes_preserve_contrast_and_never_introduce_color_fringes() {
    for (base, ink) in [(22, 232), (26, 232), (34, 232), (255, 26)] {
        let paper = Rgba([base, base, base, 255]);
        let foreground = Rgba([ink, ink, ink, 255]);
        for h in [6, 7, 8, 9, 10, 12] {
            let mut image = RgbaImage::from_pixel(168, h + 6, paper);
            solid(&mut image, 8, 3, 3, h, foreground);
            let (out, omitted) = render(
                &image,
                &[line("Source.", 5, 3, 158, h)],
                &["中文翻译 Codex"],
            );
            assert_eq!(omitted, 0);
            let mut strong = 0;
            for (x, y, p) in out.enumerate_pixels() {
                if !(5..163).contains(&x) || !(3..3 + h).contains(&y) {
                    assert_eq!(*p, paper);
                }
                assert_eq!(p[0], p[1]);
                assert_eq!(p[1], p[2]);
                assert!((base.min(ink)..=base.max(ink)).contains(&p[0]));
                strong += usize::from(p[0].abs_diff(base) > 145);
            }
            assert!(strong >= 12, "{h}px on {base}: {strong} strong pixels");
        }
    }
}

#[test]
fn overlapping_columns_and_short_duplicates_both_have_usable_areas() {
    for h in [6, 18] {
        let a = Rect {
            left: 10,
            top: 5,
            right: 86,
            bottom: 5 + h,
        };
        let b = Rect {
            left: 80,
            right: 160,
            ..a
        };
        let (left, right) = a.split(b);
        assert_eq!(left.right, 83);
        assert_eq!(right.left, 83);
        assert!(left.intersection(right).is_none());
        let (first, second) = a.split(a);
        assert!(first.intersection(second).is_none());
        assert!(
            [first, second]
                .iter()
                .all(|r| r.height() >= 4 && r.width() >= 2)
        );
    }
}

#[test]
fn portable_outline_renderer_preserves_the_last_word_in_a_tight_box() {
    let mut fonts = Fonts::default();
    let glyphs: Vec<_> = "Test a longer fallback"
        .chars()
        .map(|ch| fonts.glyph(ch))
        .collect();
    let area = Rect {
        left: 1,
        top: 2,
        right: 33,
        bottom: 14,
    };
    let scale = MIN_SIZE / Layout::ink_ratio(&glyphs);
    let mut chars = String::new();
    let fit = Raster::layout(
        &glyphs,
        area,
        MIN_SIZE,
        scale,
        &CancellationToken::new(),
        |row| {
            chars.extend(row.iter().map(|g| g.ch));
            outline_mask(row, scale)
        },
    );
    let Some(Fit::Ready(raster)) = fit else {
        panic!("fallback must fit")
    };
    assert_eq!(chars.replace(' ', ""), "Testalongerfallback");
    let mut image = RgbaImage::from_pixel(36, 16, Rgba([255; 4]));
    raster.draw(&mut image, area, Rgba([26, 26, 26, 255]));
    assert!(area.pixels().any(|(x, y)| image.get_pixel(x, y)[0] < 160));
}

#[test]
fn partial_overlap_keeps_the_whole_literal_and_both_translations() {
    for token in ["●", "•", "@user", "https://example.org", "return buf[0];"] {
        let mut image = RgbaImage::from_pixel(128, 64, Rgba([250, 251, 252, 255]));
        solid(&mut image, 32, 37, 18, 18, Rgba([62, 151, 113, 255]));
        let rows = [
            line("Hi", 5, 18, 47, 21),
            line(token, 32, 37, 18, 18),
            line("Send", 67, 36, 42, 17),
        ];
        let (out, omitted) = render(&image, &rows, &["OK", token, "Go"]);
        assert_eq!(omitted, 0, "{token}");
        for (x, y, p) in out.enumerate_pixels() {
            if !((5..52).contains(&x) && (18..37).contains(&y)
                || (67..109).contains(&x) && (36..53).contains(&y))
            {
                assert_eq!(p, image.get_pixel(x, y), "{token} at {x},{y}");
            }
        }
        for (x, y) in [(5, 18), (67, 36)] {
            assert!((y..y + 17).any(|v| (x..x + 40).any(|u| out.get_pixel(u, v)[0] < 90)));
        }
    }
}

#[test]
fn estimated_full_image_preserves_every_pixel_and_reports_the_translation() {
    let source = RgbaImage::from_fn(100, 60, |x, y| Rgba([x as u8, y as u8, 200, 255]));
    let mut row = line("Text-only OCR", 0, 0, 100, 60);
    row.bounds.estimated = true;
    let rows = [row];
    let blocks = [Block {
        lines: &rows,
        text: Some("Full text"),
    }];
    let (out, omitted) = paint(source.clone(), &blocks, &CancellationToken::new()).unwrap();
    assert_eq!(omitted, ["Full text"]);
    assert_eq!(out, source);
}

#[test]
fn nested_overlap_uses_the_viable_axis_in_both_orders() {
    let a = Rect {
        left: 0,
        right: 100,
        top: 0,
        bottom: 20,
    };
    let b = Rect {
        left: 30,
        right: 70,
        top: 10,
        bottom: 16,
    };
    for (a, b) in [(a, b), (b, a)] {
        let (first, second) = a.split(b);
        assert!(first.intersection(second).is_none());
        assert_eq!((first.height(), second.height()), (a.height(), b.height()));
        assert!(
            [first, second]
                .iter()
                .all(|r| r.width() >= 2 && r.height() >= 4)
        );
    }
    let source = RgbaImage::from_pixel(100, 20, Rgba([255; 4]));
    let rows = [line("A", 0, 0, 100, 20), line("B", 30, 10, 40, 6)];
    let (out, omitted) = render(&source, &rows, &["First", "Second"]);
    assert_eq!(omitted, 0);
    assert!((10..16).any(|y| (50..70).any(|x| out.get_pixel(x, y)[0] < 180)));
}

#[test]
fn a_neighbor_lost_during_exclusion_is_reserved_before_erase_and_draw() {
    let mut source = RgbaImage::from_pixel(110, 22, Rgba([255; 4]));
    solid(&mut source, 8, 10, 52, 5, Rgba([22, 77, 143, 255]));
    let rows = [
        line("A", 5, 3, 100, 15),
        line("B", 8, 10, 52, 5),
        line("@user", 8, 13, 52, 2),
    ];
    let blocks = rows
        .iter()
        .zip([Some("Render"), Some("Omitted"), None])
        .map(|(row, text)| Block {
            lines: std::slice::from_ref(row),
            text,
        })
        .collect::<Vec<_>>();
    let (out, omitted) = paint(source.clone(), &blocks, &CancellationToken::new()).unwrap();
    assert_eq!(omitted, ["Omitted"]);
    assert_ne!(out, source);
    for (x, y) in Rect::for_line(&rows[1], &source).unwrap().pixels() {
        assert_eq!(out.get_pixel(x, y), source.get_pixel(x, y), "{x},{y}");
    }
}

#[test]
fn two_staggered_icons_survive_inside_the_paragraph_envelope() {
    let mut source = RgbaImage::from_pixel(120, 44, Rgba([255; 4]));
    let rows = [line("Short", 34, 4, 76, 14), line("line", 10, 26, 76, 14)];
    let icons = [(10, 4), (90, 26)];
    for (x, y) in icons {
        solid(&mut source, x, y, 20, 14, Rgba([14, 76, 160, 255]));
    }
    let (out, omitted) = paint(
        source.clone(),
        &[Block {
            lines: &rows,
            text: Some("Translated"),
        }],
        &CancellationToken::new(),
    )
    .unwrap();
    assert!(omitted.is_empty());
    assert!((4..40).any(|y| (34..86).any(|x| out.get_pixel(x, y)[0] < 140)));
    for (x, y) in icons {
        for v in y..y + 14 {
            for u in x..x + 20 {
                assert_eq!(out.get_pixel(u, v), source.get_pixel(u, v));
            }
        }
    }
}

#[test]
fn borrowed_margin_keeps_the_contrast_of_the_selected_ink() {
    let white = Rgba([255; 4]);
    let margin = Rgba([247, 247, 247, 255]);
    let gray = Rgba([118, 118, 118, 255]);
    let mut source = RgbaImage::from_pixel(130, 36, white);
    solid(&mut source, 26, 8, 104, 20, margin);
    solid(&mut source, 10, 12, 3, 12, gray);
    let ratio = |p| (luminance(p) + 0.05) / (luminance(gray) + 0.05);
    assert!(ratio(white) >= 4.5 && ratio(margin) < 4.5);
    let (out, omitted) = render(&source, &[line("A", 8, 8, 16, 20)], &["Accept"]);
    assert_eq!(omitted, 0);
    assert!((26..85).any(|x| (8..28).any(|y| *out.get_pixel(x, y) == gray)));
    // White paper must extend under the new strokes even at the outer rim.
    assert!((26..50).all(|x| (8..28).any(|y| *out.get_pixel(x, y) == white)));
    assert_eq!(out.get_pixel(120, 16), &margin);
}

#[test]
fn invisible_controls_do_not_move_text_or_add_boxes() {
    let image = RgbaImage::from_pixel(120, 24, Rgba([255; 4]));
    let rows = [line("Source", 2, 3, 28, 18)];
    let plain = render(&image, &rows, &["AB"]);
    assert_eq!(plain.1, 0);
    assert_ne!(plain.0, image);
    for controls in [
        "\u{200d}\u{200c}",
        "\u{fe0f}\u{e0100}",
        "\u{200b}\u{2060}\u{feff}",
    ] {
        assert_eq!(render(&image, &rows, &[&format!("A{controls}B")]), plain);
    }
}

#[test]
fn forced_breaks_compress_into_disjoint_odd_height_bands() {
    let rect = Rect {
        left: 0,
        top: 0,
        right: 2,
        bottom: 5,
    };
    for text in ["A\nB", "A\nB\nA", "A\nB\nA\nB\nA"] {
        let glyphs = fixed_glyphs(text);
        let fit = Raster::layout(
            &glyphs,
            rect,
            MIN_SIZE,
            MIN_SIZE,
            &CancellationToken::new(),
            |row| {
                let pair = if row[0].ch == 'A' { [255, 0] } else { [0, 255] };
                Some(Mask {
                    width: 2,
                    height: 5,
                    baseline: 5,
                    alpha: pair.repeat(5),
                })
            },
        );
        let Some(Fit::Ready(raster)) = fit else {
            panic!("forced break did not fit")
        };
        let mut out = RgbaImage::from_pixel(2, 5, Rgba([255; 4]));
        raster.draw(&mut out, rect, Rgba([0, 0, 0, 255]));
        let mut bands = (0..5)
            .map(|y| {
                let left = out.get_pixel(0, y)[0] < 255;
                let right = out.get_pixel(1, y)[0] < 255;
                assert_ne!(left, right, "shared or empty pixel row {y} for {text:?}");
                if left { 'A' } else { 'B' }
            })
            .collect::<Vec<_>>();
        bands.dedup();
        assert_eq!(
            bands.into_iter().collect::<String>(),
            text.replace('\n', "")
        );
    }
}

#[test]
fn reserved_rectangles_are_subtracted_together_in_either_order() {
    let area = Rect {
        left: 0,
        top: 0,
        right: 20,
        bottom: 10,
    };
    let a = Rect {
        left: 5,
        right: 7,
        ..area
    };
    let b = Rect { left: 7, ..area };
    for obstacles in [[a, b], [b, a]] {
        let free = area.exclude(&obstacles).unwrap();
        assert_eq!(
            (free.left, free.right, free.top, free.bottom),
            (0, 5, 0, 10)
        );
    }
}

#[test]
fn long_cjk_in_a_narrow_box_has_bounded_layout_and_stops_between_rows() {
    let stop = CancellationToken::new();
    let area = Rect {
        left: 0,
        top: 0,
        right: 3,
        bottom: 12,
    };
    let text = "中文".repeat(6000);
    let glyphs = fixed_glyphs(&text);
    let start = std::time::Instant::now();
    let mut visited = 0;
    let mask = || Mask {
        width: 1,
        height: 5,
        baseline: 5,
        alpha: vec![255; 5],
    };
    let fit = Raster::layout(&glyphs, area, MIN_SIZE, MIN_SIZE, &stop, |row| {
        visited += row.len();
        Some(mask())
    });
    assert!(matches!(fit, Some(Fit::Ready(_))));
    assert_eq!(visited, 12000);
    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );

    let source = RgbaImage::from_pixel(3, 12, Rgba([255; 4]));
    let (rendered, omitted) = render(&source, &[line("Long", 0, 0, 3, 12)], &[&text]);
    assert_eq!(omitted, 0);
    assert_ne!(rendered, source);

    let mut calls = 0;
    let cancelled = Raster::layout(&glyphs, area, MIN_SIZE, MIN_SIZE, &stop, |_| {
        calls += 1;
        stop.cancel();
        Some(mask())
    });
    assert!(cancelled.is_none());
    assert_eq!(calls, 1);
    assert!(matches!(
        Raster::fit(&text, area, MIN_SIZE, false, &mut Fonts::default(), &stop),
        Err(DocsError::Cancelled)
    ));
}

#[cfg(windows)]
#[test]
fn mixed_script_uses_real_fallback_outlines_when_yahei_lacks_glyphs() {
    let text = "日本語 한국어 ✓";
    let mut fonts = Fonts::default();
    for ch in text.chars().filter(|c| !c.is_whitespace()) {
        let glyph = fonts.glyph(ch);
        assert!(glyph.outline.is_some(), "missing outline for {ch}");
    }
    let area = Rect {
        left: 0,
        top: 0,
        right: 180,
        bottom: 22,
    };
    for px in [5.5, 6., 7., 8., 9., 10., 12.] {
        for (paper, ink) in [(26i32, 232i32), (255, 26)] {
            let raster = Raster::fit(
                text,
                area,
                px,
                ink > paper,
                &mut fonts,
                &CancellationToken::new(),
            )
            .unwrap()
            .unwrap();
            assert_eq!(raster.lines.len(), 1);
            let mask = &raster.lines[0];
            assert!(mask.width <= area.width() && mask.height <= area.height());
            assert_eq!(mask.alpha.len(), (mask.width * mask.height) as usize);
            assert!(mask.alpha.contains(&0));
            assert!(
                mask.alpha.iter().filter(|&&a| a >= 192).count() >= text.chars().count(),
                "{px}px height {} peak {:?} strong {}",
                mask.height,
                mask.alpha.iter().max(),
                mask.alpha.iter().filter(|&&a| a >= 192).count()
            );
            assert!(mask.alpha.iter().any(|&a| a >= 240), "{px}px");
            for &alpha in &mask.alpha {
                let value = paper + (ink - paper) * i32::from(alpha) / 255;
                assert!((paper.min(ink)..=paper.max(ink)).contains(&value));
            }
        }
    }
}

#[test]
fn originals_are_reserved_after_an_impossible_split_or_late_glyph_failure() {
    let mut source = RgbaImage::from_pixel(120, 32, Rgba([255; 4]));
    let marker = Rgba([22, 77, 143, 255]);
    solid(&mut source, 18, 11, 3, 5, marker);
    let small = [line("Small", 18, 11, 3, 5)];
    let large = [line("Large", 6, 5, 100, 20)];
    for missing in [false, true] {
        let mut blocks = if missing {
            vec![Block {
                lines: &small,
                text: Some("Lost\u{10ffff}"),
            }]
        } else {
            vec![
                Block {
                    lines: &small,
                    text: Some("One"),
                },
                Block {
                    lines: &small,
                    text: Some("Two"),
                },
            ]
        };
        blocks.push(Block {
            lines: &large,
            text: Some("Kept"),
        });
        let (out, omitted) = paint(source.clone(), &blocks, &CancellationToken::new()).unwrap();
        if missing {
            assert_eq!(omitted, ["Lost\u{10ffff}"]);
        } else {
            assert_eq!(omitted, ["One", "Two"]);
        }
        assert_ne!(out, source);
        for (x, y) in Rect::for_line(&small[0], &source).unwrap().pixels() {
            assert_eq!(out.get_pixel(x, y), &marker);
        }
    }
}

#[test]
fn excess_hard_breaks_keep_all_glyphs_within_the_pixel_budget() {
    let area = Rect {
        left: 0,
        top: 0,
        right: 100,
        bottom: 5,
    };
    let run = |text| {
        Raster::fit(
            text,
            area,
            MIN_SIZE,
            false,
            &mut Fonts::default(),
            &CancellationToken::new(),
        )
        .unwrap()
        .unwrap()
    };
    let compressed = run("A\nB\nA\nB\nA\nB\nA\nB\nA\nB");
    let pair = run("A B");
    assert_eq!(compressed.lines.len(), 5);
    for mask in &compressed.lines {
        assert_eq!(mask.alpha, pair.lines[0].alpha);
    }
    let mut out = RgbaImage::from_pixel(100, 5, Rgba([255; 4]));
    compressed.draw(&mut out, area, Rgba([0, 0, 0, 255]));
    assert!(out.rows().all(|mut row| row.any(|p| p[0] < 180)));
}

#[test]
fn off_center_split_saves_both_blocks_when_neither_midpoint_fits() {
    let a = Rect {
        left: 0,
        top: 0,
        right: 2,
        bottom: 7,
    };
    let b = Rect {
        top: 3,
        bottom: 8,
        ..a
    };
    for (a, b) in [(a, b), (b, a)] {
        let (first, second) = a.split(b);
        assert_eq!((first.height(), second.height()), (4, 4));
        assert!(first.intersection(second).is_none());
    }
    let a = Rect {
        left: 0,
        top: 0,
        right: 2,
        bottom: 4,
    };
    let b = Rect {
        left: 1,
        right: 4,
        ..a
    };
    let (first, second) = a.split(b);
    assert_eq!((first.width(), second.width()), (2, 2));
    assert!(first.intersection(second).is_none());
}

#[test]
fn a_difference_only_in_format_controls_preserves_the_source() {
    let source = RgbaImage::from_fn(100, 26, |x, y| Rgba([x as u8, y as u8, 120, 255]));
    for (original, target) in [
        ("AB", "A\u{200d}B"),
        ("A\u{200c}B", "AB"),
        ("AB", "AB\u{fe0f}"),
    ] {
        let (out, omitted) = render(&source, &[line(original, 2, 2, 96, 20)], &[target]);
        assert_eq!(omitted, 0);
        assert_eq!(out, source);
    }
}
