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
fn textured_background_and_legacy_username_stay_unchanged() {
    let gradient = RgbaImage::from_fn(256, 48, |x, _| Rgba([x as u8, x as u8, x as u8, 255]));
    let lines = [line("Label", 12, 12, 232, 21)];
    let (unchanged, omitted) = render(&gradient, &lines, &["Changed"]);
    assert_eq!(omitted, 1);
    assert_eq!(unchanged, gradient);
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
        let (unchanged, omitted) = render(&gradient, &lines, &["Changed"]);
        assert_eq!(omitted, 1);
        assert_eq!(unchanged, gradient);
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
    };
    let glyphs = fixed_glyphs("离线下载完成后即可在设备上阅读并搜索所有已保存的文章");
    let place = |image: &RgbaImage, top| {
        let protected = Rect {
            top,
            bottom: 80,
            ..rect
        };
        source.place(image, &glyphs, &[], &[Some(rect), Some(protected)], 0)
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
    let layout = Layout::fit_height(&glyphs, rect, 0.75, 7.5, 0.).unwrap();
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
