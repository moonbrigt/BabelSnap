use super::*;
use image::Rgba;

fn fixture() -> (RgbaImage, OcrWordPair) {
    let mut image = RgbaImage::from_pixel(303, 91, Rgba([250, 251, 252, 255]));
    for y in 37..55 {
        for x in 32..50 {
            image.put_pixel(x, y, Rgba([62, 151, 113, 255]));
        }
    }
    let pair = OcrWordPair {
        first: OcrQuad::from_rect(32., 37., 18., 18.),
        second: OcrQuad::from_rect(67., 36.5, 41.5, 16.),
        text: "0 Send".into(),
    };
    (image, pair)
}

fn input(pair: &OcrWordPair) -> (OcrLine, OcrParagraph) {
    let line = OcrLine {
        text: pair.text.clone(),
        bounds: OcrQuad::enclosing(&[pair.first, pair.second]).unwrap(),
        confidence: None,
    };
    let block = OcrParagraph {
        lines: 0..1,
        text: line.text.clone(),
        verbatim: false,
    };
    (line, block)
}

#[test]
fn an_isolated_swatch_changes_only_translation_and_paint_geometry() {
    for label in ["Send", "Save", "Open", "OK"] {
        let (image, mut pair) = fixture();
        pair.text = format!("0 {label}");
        let (line, block) = input(&pair);
        let original = [line];
        let mut blocks = vec![block];
        let adjusted =
            separate_icons(&image, &original, &mut blocks, std::slice::from_ref(&pair)).unwrap();
        assert_eq!(blocks[0].text, label);
        assert_eq!(adjusted.lines[0].bounds, pair.second);
        assert_eq!(adjusted.lines[0].text, label);
        assert_eq!(original[0].text, pair.text);
        assert_eq!(original[0].bounds.bounding_rect().0, 32.);
    }
}

#[test]
fn an_ocr_zero_and_a_square_box_do_not_prove_an_icon() {
    let (image, pair) = fixture();
    for (x, y, rgba) in [
        (41, 46, [255, 255, 255, 255]), // a count or the hole in a zero
        (41, 46, [62, 151, 113, 254]),
        (32, 37, [250, 251, 252, 255]), // rounded corner
        (30, 40, [62, 151, 113, 255]),  // no blank border
    ] {
        let mut changed = image.clone();
        changed.put_pixel(x, y, Rgba(rgba));
        assert!(!solid_icon(&changed, &pair));
    }
    for bounds in [
        OcrQuad::from_rect(34.5, 37.5, 9.5, 15.),
        OcrQuad::from_rect(32., 37., 17., 18.),
        OcrQuad::from_rect(32., 37., 18.5, 18.5),
        OcrQuad::from_rect(0., 0., 18., 18.),
        OcrQuad::from_rect(304., 0., 18., 18.),
        OcrQuad {
            estimated: true,
            ..pair.first
        },
    ] {
        let changed = OcrWordPair {
            first: bounds,
            ..pair.clone()
        };
        assert!(!solid_icon(&image, &changed));
    }
}

#[test]
fn keep_original_text_if_a_word_or_paragraph_is_ambiguous() {
    let (image, mut pair) = fixture();
    for text in [
        "0 0 Send",
        "0 O Send",
        "0 10 pcs",
        "0.50",
        "0 @Account",
        "0 A",
        "O Send",
        "USend",
        "0 付款",
        "0 SAVE42",
    ] {
        pair.text = text.into();
        let (line, block) = input(&pair);
        let mut blocks = vec![block];
        assert!(
            separate_icons(&image, &[line], &mut blocks, std::slice::from_ref(&pair)).is_none()
        );
        assert_eq!(blocks[0].text, text);
    }
    let (image, pair) = fixture();
    for scenario in 0..5 {
        let (mut line, mut block) = input(&pair);
        let mut words = vec![pair.clone()];
        match scenario {
            0 => block.verbatim = true,
            1 => block.lines = 0..2,
            2 => words.clear(),
            3 => line.text = "0 Save".into(),
            _ => line.bounds = pair.second,
        }
        assert!(separate_icons(&image, &[line], &mut vec![block], &words).is_none());
    }
}

#[cfg(windows)]
#[test]
fn the_removed_symbol_still_reserves_pixels_against_a_neighbor() {
    let (mut image, pair) = fixture();
    for x in [10, 11, 17, 18, 22, 23, 70, 71, 76, 77] {
        let y = if x < 30 { 21 } else { 38 };
        for row in y..y + 13 {
            image.put_pixel(x, row, Rgba([23, 23, 23, 255]));
        }
    }
    let before = image.clone();
    let (label, _) = input(&pair);
    let lines = [
        OcrLine {
            text: "Hi".into(),
            bounds: OcrQuad::from_rect(5., 18., 47., 21.),
            confidence: None,
        },
        label,
    ];
    let mut blocks = bs_core::image_paragraphs(&lines);
    assert_eq!(blocks.len(), 2);
    let adjusted = separate_icons(&image, &lines, &mut blocks, &[pair]).unwrap();
    let (pixels, omitted) = crate::InPlaceImageRenderer::overlay_pixels(
        image,
        &adjusted.lines,
        &blocks,
        &["好".into(), "发送".into()],
        &adjusted.protected,
        &tokio_util::sync::CancellationToken::new(),
    )
    .unwrap();
    for y in 37..55 {
        for x in 32..50 {
            assert_eq!(
                pixels.get_pixel(x, y),
                before.get_pixel(x, y),
                "icon {x},{y}"
            );
        }
    }
    assert_eq!(omitted, ["好"]);
    assert!((67..108).any(|x| (37..52).any(|y| pixels.get_pixel(x, y) != before.get_pixel(x, y))));
}

fn disc() -> (RgbaImage, OcrWordPair) {
    let mut image = RgbaImage::from_pixel(420, 160, Rgba([249, 250, 251, 255]));
    for y in 22u32..49 {
        for x in 16u32..43 {
            if x.abs_diff(29).pow(2) + y.abs_diff(35).pow(2) <= 180 {
                image.put_pixel(x, y, Rgba([49, 133, 105, 255]));
            }
        }
    }
    let pair = OcrWordPair {
        first: OcrQuad::from_rect(16., 22., 27., 27.),
        second: OcrQuad::from_rect(69., 26.5, 234., 22.),
        text: "0 If the preview looks blurry,".into(),
    };
    (image, pair)
}

#[test]
fn a_real_disc_and_the_exact_body_region_are_both_required() {
    let (image, pair) = disc();
    let (line, block) = input(&pair);
    let mut blocks = vec![block];
    let layout = separate_icons(
        &image,
        std::slice::from_ref(&line),
        &mut blocks,
        std::slice::from_ref(&pair),
    )
    .unwrap();
    assert_eq!(layout.protected[0].bounds, pair.first);
    assert_eq!(layout.lines[0].bounds, pair.second);
    assert_eq!(blocks[0].text, "If the preview looks blurry,");
    assert_eq!(line.text, pair.text);
    let bg = *image.get_pixel(0, 0);
    for (x, y, pixel) in [
        (29, 35, bg),             // counter in a zero
        (24, 30, Rgba([255; 4])), // badge content
        (21, 31, Rgba([49, 133, 105, 254])),
        (29, 22, bg), // clipped edge
        (19, 27, bg), // asymmetric gap
        (23, 21, Rgba([49, 133, 105, 255])),
    ] {
        let mut changed = image.clone();
        changed.put_pixel(x, y, pixel);
        let (_, block) = input(&pair);
        assert!(
            separate_icons(
                &changed,
                std::slice::from_ref(&line),
                &mut vec![block],
                std::slice::from_ref(&pair)
            )
            .is_none(),
            "{x} {y}"
        );
    }
    for text in [
        "0 9 items",
        "0 O Send",
        "0 @alice, Retry",
        "0 Send",
        "0.0",
        "0 付款",
    ] {
        let p = OcrWordPair {
            text: text.into(),
            ..pair.clone()
        };
        let (line, block) = input(&p);
        assert!(
            separate_icons(&image, &[line], &mut vec![block], &[p]).is_none(),
            "{text}"
        );
    }
    let (_, block) = input(&pair);
    assert!(separate_icons(&image, &[line], &mut vec![block], &[pair.clone(), pair]).is_none());
}

fn with_following(text: &str, second_disc: bool) -> (Vec<OcrLine>, Vec<OcrParagraph>) {
    let (mut image, pair) = disc();
    let (first, _) = input(&pair);
    let mut words = vec![pair];
    let next = if second_disc {
        for y in 22..49 {
            for x in 16..43 {
                image.put_pixel(x, y + 33, *image.get_pixel(x, y));
            }
        }
        let pair = OcrWordPair {
            first: OcrQuad::from_rect(16., 55., 27., 27.),
            second: OcrQuad::from_rect(69., 59.5, 268., 22.),
            text: format!("0 {text}"),
        };
        let (line, _) = input(&pair);
        words.push(pair);
        line
    } else {
        OcrLine {
            bounds: OcrQuad::from_rect(69., 59.5, 268., 22.),
            text: text.into(),
            confidence: None,
        }
    };
    let raw = vec![first, next];
    let mut blocks = bs_core::image_paragraphs(&raw);
    separate_icons(&image, &raw, &mut blocks, &words).unwrap();
    (raw, blocks)
}

#[test]
fn only_a_plain_continuation_can_join_a_marked_clause() {
    let end = "don't publish it yet.";
    let (raw, joined) = with_following(end, false);
    assert_eq!(raw[0].text, "0 If the preview looks blurry,");
    assert_eq!(joined.len(), 1);
    assert_eq!(joined[0].lines, 0..2);
    assert_eq!(
        joined[0].text,
        "If the preview looks blurry, don't publish it yet."
    );
    let (_, distinct) = with_following(end, true);
    assert_eq!(distinct.len(), 2);
    assert_eq!(distinct[1].text, end);
    for other in ["0 Send", "0", "O Keep", "0 @alice, Retry"] {
        let (_, blocks) = with_following(other, false);
        assert_eq!(blocks.len(), 2, "{other}");
        assert_eq!(blocks[1].text, other);
    }
    let (_, addressed) = with_following("@alice, don't publish it yet.", false);
    assert_eq!(addressed.len(), 2);
    assert_eq!(addressed[1].translation_parts(), ("@alice, ", end));
    let (_, literal) = with_following("https://example.invalid/keep", true);
    assert_eq!(literal.len(), 2);
    assert!(literal[1].verbatim);
    assert_eq!(literal[1].text, "https://example.invalid/keep");
}

#[test]
fn a_third_indented_marker_cannot_continue_a_marked_clause() {
    let (image, pair) = disc();
    for end in ["0 Send", "O Keep"] {
        let (first, _) = input(&pair);
        let row = |text: &str, top| OcrLine {
            text: text.into(),
            bounds: OcrQuad::from_rect(69., top, 234., 22.),
            confidence: None,
        };
        let raw = vec![first, row("save a local copy,", 59.5), row(end, 92.5)];
        let mut blocks = bs_core::image_paragraphs(&raw);
        separate_icons(&image, &raw, &mut blocks, std::slice::from_ref(&pair)).unwrap();
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].lines, 0..2);
        assert_eq!(blocks[1].text, end);
    }
}

#[test]
fn ambiguous_identifiers_and_quantities_keep_the_original_request() {
    for text in [
        "Batch 1 5 ready",
        "批次 １ ５ 已处理完成。",
        "FooBar 2 of 5",
        "Ref 3Az87B expired",
        "Save | 2 more",
    ] {
        assert!(!valid_body(text, false), "{text}");
    }
    for text in [
        "Only 2 of 5 files uploaded.",
        "Build 17 finished.",
        "已保存 2 个文件。",
        "Keep 1–5 copies.",
    ] {
        assert!(valid_body(text, false), "{text}");
    }
}

#[test]
fn a_missing_comma_must_not_detach_an_aligned_conditional_from_its_instruction() {
    let (image, mut pair) = disc();
    for (head, body, join) in [
        ("若要在离线时继续使用此功能", "请提前下载所需文件", true),
        ("如果暂时不想接收其他消息", "請關閉桌面通知", true),
        ("查看最近收到的所有通知记录", "请打开高级选项", false),
        ("如果无人接听则转接语音信箱", "请求通话记录权限", false),
        ("如果无人接听则转接语音信箱", "请打开高级选项", false),
        ("如果没有任何用户能够连接", "请求通话记录权限", false),
        ("如果沒有任何使用者能夠連線", "請求通話記錄權限", false),
        ("若要在离线时继续使用此功能", "管理其他设备", false),
        ("若要在离线时继续使用此功能。", "请提前下载所需文件", false),
        ("若要在离线时继续使用此功能", "0 请提前下载所需文件", false),
        (
            "若要在离线时继续使用此功能",
            "@alice 请提前下载所需文件",
            false,
        ),
    ] {
        pair.text = format!("0 {head}");
        for (x, y) in [(69., 59.), (139., 59.), (69., 123.)] {
            let (first, _) = input(&pair);
            let second = OcrLine {
                text: body.into(),
                bounds: OcrQuad::from_rect(x, y, 153., 21.),
                confidence: None,
            };
            let raw = [first, second];
            let mut blocks = bs_core::image_paragraphs(&raw);
            separate_icons(&image, &raw, &mut blocks, std::slice::from_ref(&pair)).unwrap();
            if join && x == 69. && y == 59. {
                assert_eq!(blocks.len(), 1);
                assert_eq!(blocks[0].text, format!("{head}{body}"));
            } else {
                assert_eq!(blocks.len(), 2, "{head} / {body}");
                assert_eq!(blocks[0].text, head);
            }
        }
    }
}

#[test]
fn a_third_line_can_finish_the_instruction_but_cannot_start_a_new_item() {
    let (image, mut pair) = disc();
    pair.text = "0 若要在离线时继续使用此功能".into();
    let row = |text: &str, y| OcrLine {
        text: text.into(),
        bounds: OcrQuad::from_rect(69., y, 180., 21.),
        confidence: None,
    };
    for (tail, join) in [
        ("再关闭网络连接。", true),
        ("0 切换同步设置", false),
        ("O 显示已保存文件", false),
        ("@alice 请先下载", false),
        ("https://example.invalid", false),
    ] {
        let raw = [
            input(&pair).0,
            row("请提前下载所需文件，", 59.),
            row(tail, 92.),
        ];
        let mut blocks = bs_core::image_paragraphs(&raw);
        separate_icons(&image, &raw, &mut blocks, std::slice::from_ref(&pair)).unwrap();
        assert_eq!(blocks.len(), if join { 1 } else { 2 }, "{tail}");
        assert_eq!(blocks[0].lines.end, if join { 3 } else { 2 });
    }
}

fn detached(text: &str) -> Vec<OcrLine> {
    let row = |text: &str, x, y, w, h| OcrLine {
        text: text.into(),
        bounds: OcrQuad::from_rect(x, y, w, h),
        confidence: None,
    };
    vec![
        row(text, 15.25, 21.5, 24.7, 25.7),
        row("この端末だけで使う場合は、", 68.4, 18.3, 259.7, 24.8),
        row("同期をオンにしないでください。", 66.9, 50.9, 304., 26.3),
    ]
}

#[test]
fn detached_disc_reunites_a_clause_without_sending_the_marker() {
    let (image, pair) = disc();
    for mark in ["O", "0"] {
        let raw = detached(mark);
        let mut paragraphs = bs_core::image_paragraphs(&raw);
        assert_eq!(paragraphs.len(), 3);
        let layout = separate_icons(&image, &raw, &mut paragraphs, &[]).unwrap();
        assert_eq!(raw[0].text, mark);
        assert_eq!(layout.lines[0].text, "●");
        assert!(paragraphs[0].verbatim);
        assert_eq!(paragraphs.len(), 2);
        assert_eq!(paragraphs[1].lines, 1..3);
        assert_eq!(
            paragraphs[1].text,
            "この端末だけで使う場合は、同期をオンにしないでください。"
        );
        let (x, y, w, h) = layout.lines[0].bounds.bounding_rect();
        let (a, b, c, d) = pair.first.bounding_rect();
        assert!(x <= a && y <= b && x + w >= a + c && y + h >= b + d);
    }
}

#[test]
fn detached_disc_rejects_holes_counts_badges_and_distant_labels() {
    let (image, _) = disc();
    let check = |img: &RgbaImage, raw: &[OcrLine]| {
        let mut paragraphs = bs_core::image_paragraphs(raw);
        let original = bs_core::image_paragraphs(raw);
        assert!(
            separate_icons(img, raw, &mut paragraphs, &[]).is_none(),
            "{raw:?}"
        );
        assert_eq!(paragraphs, original);
    };
    let bg = *image.get_pixel(0, 0);
    for (x, y, p) in [
        (29, 35, bg),
        (21, 33, Rgba([255; 4])),
        (43, 37, Rgba([12, 12, 12, 255])),
        (29, 22, bg),
        (32, 35, Rgba([49, 133, 105, 120])),
    ] {
        let mut img = image.clone();
        img.put_pixel(x, y, p);
        check(&img, &detached("0"));
    }
    for mark in ["O.", "○", "９", "00", "8", "0%", "０"] {
        check(&image, &detached(mark));
    }
    for label in [
        "@member 0",
        "0 new messages",
        "1 9 minutes",
        "A1B2 Option",
        "O Canada",
    ] {
        let mut raw = detached("O");
        raw[1].text = label.into();
        check(&image, &raw);
    }
    for bounds in [
        OcrQuad::from_rect(0., 0., 26., 26.),
        OcrQuad::from_rect(23., 21., 11., 23.),
        OcrQuad::from_rect(401., 23., 23., 23.),
        OcrQuad::from_rect(15., 22., f64::NAN, 25.),
        OcrQuad {
            estimated: true,
            ..OcrQuad::from_rect(15., 22., 27., 27.)
        },
    ] {
        let mut raw = detached("O");
        raw[0].bounds = bounds;
        check(&image, &raw);
    }
    let mut raw = detached("O");
    raw[1].bounds = OcrQuad::from_rect(150., 18., 210., 25.);
    check(&image, &raw);
}
