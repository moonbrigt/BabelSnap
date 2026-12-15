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
fn addressed_text_is_readable_in_full_without_painting_over_the_handle_or_avatar() {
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
        assert_eq!(skipped, [message]);
        let rendered = decode(&output.png_bytes).unwrap();
        for (x, y, p) in rendered.enumerate_pixels().filter(|(_, y, _)| *y < 68) {
            assert_eq!(p, source.get_pixel(x, y), "{x} {y}");
        }
        assert_ne!(source, rendered);
    }
}

#[test]
fn review_hollow_checkbox_survives_but_rounded_o_is_still_translatable() {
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
            assert_eq!(omitted, usize::from(icon), "{label} on {paper}");
            assert_eq!(output == source, icon);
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
fn text_too_long_for_a_narrow_box_keeps_the_source_intact() {
    let mut source = RgbaImage::from_pixel(36, 18, Rgba([255; 4]));
    solid(&mut source, 20, 2, 14, 14, Rgba([22, 22, 22, 255]));
    let lines = [line("X", 20, 2, 14, 14)];
    let (output, omitted) = render(
        &source,
        &lines,
        &["Do not lose the end of this translation."],
    );
    assert_eq!(omitted, 1);
    assert_eq!(source, output);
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
fn never_erase_a_badge_inside_a_box_or_an_icon_between_lines() {
    let lines = [
        line("Do not disconnect", 20, 8, 155, 18),
        line("until the end.", 20, 41, 132, 18),
    ];
    for (x, y) in [(33, 28), (142, 10)] {
        let mut source = RgbaImage::from_pixel(200, 70, Rgba([255; 4]));
        solid(&mut source, x, y, 11, 11, Rgba([18, 146, 223, 255]));
        let (output, omitted) = render(&source, &lines, &["Wait to disconnect."]);
        assert_eq!(omitted, 1);
        assert_eq!(source, output);
    }
}

#[test]
fn overlapping_or_estimated_boxes_never_erase_a_neighbor() {
    let mut source = RgbaImage::from_pixel(200, 70, Rgba([255; 4]));
    solid(&mut source, 20, 8, 110, 35, Rgba([18, 18, 18, 255]));
    let mut lines = [line("A", 20, 8, 100, 23), line("B", 20, 26, 110, 21)];
    let (output, omitted) = render(&source, &lines, &["First", "Second"]);
    assert_eq!(omitted, 2);
    assert_eq!(source, output);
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
    layout.balance_short_tail(&text, 114.);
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
fn recover_a_clipped_dot_only_above_matching_ink() {
    let mut source = RgbaImage::from_pixel(260, 90, Rgba([255; 4]));
    solid(&mut source, 86, 44, 3, 2, Rgba([36, 36, 36, 255]));
    let lines = [
        line("Keep holding the button", 20, 15, 210, 19),
        line("until it turns red.", 20, 46, 180, 19),
    ];
    let (unchanged, omitted) = render(&source, &lines, &["Wait."]);
    assert_eq!(omitted, 1);
    assert_eq!(unchanged, source);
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
    assert_ne!(changed.get_pixel(16, 9), gradient.get_pixel(16, 9));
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
fn preserve_transparency_and_never_erase_a_partial_translation() {
    let lines = [line("A label", 12, 12, 220, 21)];
    let mut source = RgbaImage::from_pixel(270, 60, Rgba([255; 4]));
    solid(&mut source, 20, 15, 47, 12, Rgba([42, 42, 42, 255]));
    let (unchanged, omitted) = render(&source, &lines, &["A missing glyph \u{10ffff}"]);
    assert_eq!(omitted, 1);
    assert_eq!(source, unchanged);
    source.put_pixel(21, 20, Rgba([255, 255, 255, 0]));
    let (unchanged, omitted) = render(&source, &lines, &["Changed"]);
    assert_eq!(omitted, 1);
    assert_eq!(source, unchanged);
}

#[test]
fn paint_reports_failures_in_reading_order_even_after_a_late_font_failure() {
    let a = line("A", 12, 12, 190, 21);
    let b = line("B", 220, 12, 8, 21);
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
    for (text, result) in [(".", "."), ("●.", "Translation"), ("Keep", "…")] {
        let lines = [line(text, 66, 21, 356, 27)];
        let (output, omitted) = render(&source, &lines, &[result]);
        assert_eq!(omitted, 1, "{text} -> {result}");
        assert_eq!(output, source);
    }
    let lines = [line("Draft 3", 66, 21, 356, 27)];
    let (output, omitted) = render(&source, &lines, &["Save 3"]);
    assert_eq!(omitted, 0);
    assert_ne!(source, output);
}

#[test]
fn out_of_bounds_masks_still_reserve_pixels_but_cannot_erase_a_page() {
    let mut source = RgbaImage::from_pixel(600, 160, Rgba([250, 251, 252, 255]));
    solid(&mut source, 16, 22, 27, 27, Rgba([42, 137, 95, 255]));
    solid(&mut source, 69, 27, 342, 16, Rgba([28, 28, 28, 255]));
    let mut bad = line("Recognized", 0, 0, 1, 1);
    bad.bounds = OcrQuad::from_rect(11.2, -94.6, 418., 260.2);
    let (output, omitted) = render(&source, &[bad], &["OK"]);
    assert_eq!(omitted, 1);
    assert_eq!(source, output);
}

#[test]
fn a_small_status_dot_survives_even_in_a_combined_text_box() {
    let mut source = RgbaImage::from_pixel(480, 110, Rgba([250, 251, 252, 255]));
    solid(&mut source, 20, 29, 8, 8, Rgba([201, 12, 14, 255]));
    for x in (68..411).step_by(12) {
        solid(&mut source, x, 25, 2, 17, Rgba([28, 28, 28, 255]));
    }
    for mark in ["●", "○", "◉", "■", "•", "✓", "✔"] {
        let lines = [line(&format!("{mark} Keep this line"), 14, 18, 407, 30)];
        let (output, omitted) = render(&source, &lines, &["OK"]);
        assert_eq!(omitted, 1, "{mark}");
        assert_eq!(output, source);
    }
}

#[test]
fn never_leave_half_a_word_when_the_mask_is_vertically_displaced() {
    for (paper, ink) in [(250, 21), (27, 241)] {
        let mut source = RgbaImage::from_pixel(300, 90, Rgba([paper, paper, paper, 255]));
        let color = Rgba([ink, ink, ink, 255]);
        for x in (69..150).step_by(9) {
            solid(&mut source, x, 26, 3, 20, color);
        }
        for y in [6, 17, 29, 33] {
            let (output, omitted) = render(&source, &[line("Menu", 66, y, 91, 26)], &["Open"]);
            assert_eq!(omitted, 1, "y={y}");
            assert_eq!(source, output);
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
fn tight_paragraph_uses_a_clean_strip_only_if_a_complete_readable_row_fits() {
    let paper = Rgba([255; 4]);
    let mut image = RgbaImage::from_pixel(120, 80, paper);
    let rect = Rect {
        left: 0,
        top: 0,
        right: 120,
        bottom: 40,
    };
    let source = SourceInk {
        rect,
        background: paper,
        height: 18.,
        emphasized: false,
        line_count: 2,
        backdrop: Backdrop::FlatFill,
    };
    let glyphs = fixed_glyphs("离线下载完成后即可在设备上阅读并搜索所有已保存的文章");
    let place = |image: &RgbaImage, top| {
        let protected = Rect {
            top,
            bottom: 80,
            ..rect
        };
        let available = source.available(image, &glyphs, 18., &[Some(rect), Some(protected)], 0);
        source.place(&glyphs, 18., source.minimum(), available)
    };
    // At 18px the margin cannot fit a third row. At 12–13px it can.
    let (area, layout) = place(&image, 51).expect("usable margin");
    assert!(area.bottom > 40 && area.bottom < 51);
    assert_eq!(layout.rows.len(), 3);
    assert_eq!(layout.rows.last().unwrap().end, glyphs.len());
    assert!(layout.size * Layout::ink_ratio(&glyphs) >= 18. * 0.67);
    assert!(place(&image, 42).is_none(), "verbatim neighbor");
    image.put_pixel(119, 41, Rgba([12, 72, 160, 255]));
    assert!(place(&image, 51).is_none(), "unrecognized icon");
}

// The font-independent fallback advances exactly eight pixels at size ten.
fn wrapped(text: &str, columns: usize, capacity: usize) -> Vec<String> {
    let glyphs = fixed_glyphs(text);
    let width = columns as f32 * 8.;
    let (rows, complete) = Layout::wrap(&glyphs, width, 10., capacity);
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
    assert!(!Layout::wrap(&fixed_glyphs("こんは\u{3099}んは"), 24., 10., 2).1);
    assert_eq!(wrapped("Café设置", 4, 2), ["Café", "设置"]);
    assert_eq!(wrapped("Cafe\u{301}设置", 5, 2), ["Cafe\u{301}", "设置"]);
    assert_eq!(wrapped("Cafe\u{301}设置", 4, 2), ["Caf", "e\u{301}设置"]);
}

#[test]
fn oversized_words_split_only_between_complete_clusters() {
    let text = fixed_glyphs("ABe\u{301}\u{323}CD\n设置");
    let parts = units(&text, 10., 24.);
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
        let (rows, complete) = Layout::wrap(&fixed_glyphs(&text), 8., 10., text.chars().count());
        assert!(!complete, "{cluster}");
        assert_eq!(rows, [0..1, 1..2]);
    }
}

#[test]
fn minimize_forbidden_breaks_within_the_available_rows() {
    let text = "请确认，插入USB。";
    assert_eq!(wrapped(text, 3, 5), ["请确", "认，", "插入", "USB", "。"]);
    assert_eq!(wrapped(text, 3, 4), ["请确认", "，插入", "USB", "。"]);
    assert!(!Layout::wrap(&fixed_glyphs(text), 24., 10., 3).1);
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
    let layout = Layout::fit_height(&glyphs, rect, 0.75, 7.5, 0., 2).unwrap();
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
        let (rows, complete) = Layout::wrap(&glyphs, width, 10., capacity);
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
    assert_eq!(omitted, [translation]);
    assert_eq!(source, output);
}

#[test]
fn a_one_pixel_raster_overrun_retries_before_erasing() {
    let image = RgbaImage::from_pixel(16, 11, Rgba([255; 4]));
    let rect = Rect {
        left: 0,
        top: 0,
        right: 16,
        bottom: 11,
    };
    let source = rect.source(&image, &[rect]).unwrap();
    let mut text = fixed_glyphs("A");
    // Model a reference outline 11px tall whose actual strike occupies 12px.
    text[0].ink.min.y = -11. / 16.;
    let (_, initial) = source.place(&text, 11., 8., rect).unwrap();
    assert!(initial.rasterize(&text, rect).is_none());
    let (_, raster, height) = source.fit(&text, 11., rect).unwrap();
    assert!((9.9..=10.1).contains(&height));
    assert_eq!(raster.placed.len(), 1);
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
fn a_card_cannot_borrow_a_numeric_badge_handle_url_or_clipped_label() {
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
    assert_eq!(omitted, 1);
    assert_ne!(image, out);
    for (x, y, p) in out.enumerate_pixels().filter(|(x, _, _)| *x >= 120) {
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
    for h in (8..=(rect.bottom - rect.top) - 4).rev() {
        let size = h as f32 / ratio;
        let (rows, complete) = Layout::wrap(&glyphs, (rect.right - rect.left) as f32, size, 1);
        if complete
            && let Some(raster) = (Layout {
                size,
                rows,
                line_step: 0.,
            })
            .rasterize(&glyphs, rect)
        {
            raster.draw(image, rect, paper);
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
        assert!(rect.source(&image, &[rect]).unwrap().backdrop == Backdrop::RoundedCard);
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
        assert_eq!(omitted, 1, "width {width}");
        assert_eq!(image, out);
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
        assert_eq!(omitted, 1, "top {top}");
        assert_eq!(out, image);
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
    assert!(rect.source(&image, &[rect]).unwrap().backdrop == Backdrop::RoundedCard);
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
        assert_ne!(out.get_pixel(45, 30), image.get_pixel(45, 30));
    }
}

#[test]
fn rework_overlap_never_detaches_a_faint_tail_beside_a_handle() {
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
        assert_eq!(omitted, 1, "delta {delta}");
        assert_eq!(out, image);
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
        let layout = Layout::fit_height(&glyphs, rect, 0.75, 12., 8., 3).unwrap();
        assert_eq!(layout.rows, [0..10, 10..20, 20..30]);
        assert_eq!((layout.size, layout.line_step), (16., step));
    }
}

#[test]
fn tiny_ink_has_a_bounded_last_resort_size() {
    let image = RgbaImage::from_pixel(100, 20, Rgba([255; 4]));
    let rect = Rect {
        left: 0,
        top: 0,
        right: 100,
        bottom: 9,
    };
    let source = rect.source(&image, &[rect]).unwrap();
    assert_eq!(source.minimum(), 6.5);
    assert_eq!(
        SourceInk {
            height: 12.,
            ..source
        }
        .minimum(),
        12. * 0.67
    );
    let text = fixed_glyphs("ABCDEFG");
    let area = Rect {
        right: 49,
        bottom: 7,
        ..rect
    };
    let (_, _, height) = source.fit(&text, 9., area).unwrap();
    assert!((6.5..=7.).contains(&height));
    assert!(source.fit(&text, 9., Rect { bottom: 6, ..area }).is_none());

    // The only horizontal strokes of '-' and '_' lie on bitmap rows 3 and 7.
    let mut pixels = image.clone();
    let (_, raster, _) = source.fit(&fixed_glyphs("-_"), 6.5, area).unwrap();
    raster.draw(&mut pixels, area, Rgba([255; 4]));
    for (x, y) in [(0, 2), (6, 5)] {
        assert!(
            (x..x + 6)
                .filter(|&u| pixels.get_pixel(u, y)[0] < 160)
                .count()
                >= 4
        );
    }
}

#[test]
fn only_faint_vertical_overlaps_between_translations_can_be_shared() {
    let mut image = RgbaImage::from_pixel(180, 64, Rgba([255; 4]));
    let first = line("Send.", 4, 4, 152, 26);
    let next = line("Read.", 4, 22, 152, 26);
    solid(&mut image, 8, 25, 1, 2, Rgba([237, 237, 237, 255]));
    let top = Rect::for_line(&first, &image).unwrap();
    let bottom = Rect::for_line(&next, &image).unwrap();
    assert_eq!(top.split_faint_overlap(bottom, &image).unwrap().bottom, 26);
    assert_eq!(bottom.split_faint_overlap(top, &image).unwrap().top, 26);
    let (_, omitted) = render(&image, &[first.clone(), next], &["发送", "阅读"]);
    assert_eq!(omitted, 0);
    for (label, translation, expected) in [
        ("@rui", "用户", 1),
        ("Keep.", "Keep.", 1),
        ("☐ Check", "检查", 2),
        ("• Item", "项目", 2),
    ] {
        let neighbor = line(label, 4, 22, 152, 26);
        let (out, omitted) = render(&image, &[first.clone(), neighbor], &["发送", translation]);
        assert_eq!(omitted, expected, "{label}");
        assert_eq!(out, image);
    }
    let deeper = Rect { top: 21, ..bottom };
    assert!(top.split_faint_overlap(deeper, &image).is_none());
    for pixel in [Rgba([30, 30, 30, 255]), Rgba([255, 255, 255, 200])] {
        image.put_pixel(8, 25, pixel);
        assert!(top.split_faint_overlap(bottom, &image).is_none());
    }
}

#[test]
fn colored_letters_and_inline_bullets_do_not_hide_real_badges() {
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
        assert!(paintable(&row, &image));
        solid(&mut image, 8, 12, 8, 8, Rgba([0, 145, 76, 255]));
        let (out, omitted) = render(&image, &[row], &["团队"]);
        assert_eq!(omitted, 1);
        assert_eq!(out, image);
    }
}

#[test]
fn rework_protects_connected_colored_rings_without_an_ocr_icon() {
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
        assert_eq!(omitted, 1);
        assert_eq!(out, image);
    }
}

#[test]
fn rework_bullets_require_text_between_each_separator() {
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
        assert_eq!(omitted, 1, "{label:?}");
        assert_eq!(out, image);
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
fn rework_failed_split_neighbor_keeps_its_entire_original_box() {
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
        assert_eq!(omitted, 1);
        assert_ne!(image, out);
        for y in 22..48 {
            for x in 4..156 {
                assert_eq!(out.get_pixel(x, y), image.get_pixel(x, y), "{x},{y}");
            }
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
    assert!(wide.split_faint_overlap(narrow, &image).is_none());
    assert!(narrow.split_faint_overlap(wide, &image).is_none());
}

#[test]
fn rework_calibrated_chinese_does_not_shrink_other_language_pairs() {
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
    assert_eq!(heights, [vec![12], vec![14], vec![14], vec![14]]);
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
