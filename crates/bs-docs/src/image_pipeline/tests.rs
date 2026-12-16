use super::*;
use bs_core::OcrQuad;

fn lines(first: &str, second: &str) -> [OcrLine; 2] {
    let line = |text: &str, y| OcrLine {
        text: text.to_owned(),
        bounds: OcrQuad::from_rect(22., y, 253., 20.),
        confidence: None,
    };
    [line(first, 14.), line(second, 44.)]
}

#[test]
fn one_request_preserves_the_continuation_but_never_joins_two_labels() {
    for (first, second) in [
        (
            "Do not disconnect the cable",
            "until the update is complete.",
        ),
        ("Leave the drive connected", "unless the light turns green."),
        (
            "Check for a strong recency bias",
            "before increasing the sample size by 10x.",
        ),
    ] {
        let input = lines(first, second);
        let output = image_paragraphs(&input);
        assert_eq!(output.len(), 1);
        assert_eq!(output[0].text, format!("{first} {second}"));
        assert_eq!(output[0].lines, 0..2);
        assert_eq!(input[0].text, first);
        assert_eq!(input[1].text, second);
    }
    for (first, second) in [
        ("Open file", "Close window"),
        ("New tab", "Reopen closed tab"),
        ("Save as", "Save"),
        ("Save", "Save as"),
        ("Open in browser", "Open in private window"),
        ("Reopen closed tab", "New tab"),
    ] {
        let output = image_paragraphs(&lines(first, second));
        assert_eq!(output.len(), 2);
        assert_eq!(output[0].text, first);
        assert_eq!(output[1].text, second);
    }
}

#[test]
fn paragraph_inputs_preserve_compounds_and_script_spacing() {
    for (first, second, expected) in [
        (
            "Install the latest trans\u{ad}",
            "lation package first.",
            "Install the latest translation package first.",
        ),
        ("Use a real-", "time clock.", "Use a real-time clock."),
        (
            "更新完毕之前，",
            "请不要断开连接。",
            "更新完毕之前，请不要断开连接。",
        ),
        (
            "Trennen Sie das Gerät nicht,",
            "bis die Übertragung beendet ist.",
            "Trennen Sie das Gerät nicht, bis die Übertragung beendet ist.",
        ),
    ] {
        let output = image_paragraphs(&lines(first, second));
        assert_eq!(output.len(), 1);
        assert_eq!(output[0].text, expected);
    }
}

#[test]
fn ambiguous_characters_are_never_converted_to_icons() {
    for text in ["0", "O", "0 Send", "O Canada", "0 items remaining"] {
        let input = lines(text, "Next item");
        let blocks = image_paragraphs(&input);
        assert_eq!(blocks.len(), 2);
        assert!(!blocks[0].verbatim);
        assert_eq!(blocks[0].translation_parts(), ("", text));
        assert_eq!(input[0].text, text);
    }
}

#[test]
fn verbatim_regions_reserve_their_pixels_even_when_a_neighbor_needs_space() {
    use image::{Rgba, RgbaImage};

    let mut image = RgbaImage::from_pixel(303, 91, Rgba([250, 251, 252, 255]));
    for y in 37..55 {
        for x in 32..50 {
            image.put_pixel(x, y, Rgba([62, 151, 113, 255]));
        }
    }
    for x in [10, 11, 17, 18, 22, 23, 70, 71, 76, 77] {
        let y = if x < 30 { 21 } else { 38 };
        for row in y..y + 13 {
            image.put_pixel(x, row, Rgba([23, 23, 23, 255]));
        }
    }
    let row = |text: &str, bounds| OcrLine {
        text: text.into(),
        bounds,
        confidence: None,
    };
    for literal in ["●", "•", "@user", "https://example.org", "return buf[0];"] {
        let input = [
            row("Hi", OcrQuad::from_rect(5., 18., 47., 21.)),
            row(literal, OcrQuad::from_rect(32., 37., 18., 18.)),
            row("Send", OcrQuad::from_rect(67., 36.5, 41.5, 16.)),
        ];
        let blocks = image_paragraphs(&input);
        assert_eq!(blocks.len(), 3);
        assert!(blocks[1].verbatim);
        assert_eq!(blocks[1].text, literal);
        let translations = ["OK".into(), literal.into(), "Go".into()];
        let render = |stop| {
            InPlaceImageRenderer::overlay_pixels(
                image.clone(),
                &input,
                &blocks,
                &translations,
                &[],
                stop,
            )
        };
        let stop = CancellationToken::new();
        let (pixels, omitted) = render(&stop).unwrap();
        for y in 37..55 {
            for x in 32..50 {
                assert_eq!(pixels.get_pixel(x, y), image.get_pixel(x, y), "{literal}");
            }
        }
        assert!(omitted.is_empty());
        assert!(
            (18..37).any(|y| (5..52)
                .any(|x| { image.get_pixel(x, y)[0] > 200 && pixels.get_pixel(x, y)[0] < 100 })),
            "no new OK strokes above {literal}"
        );
        assert!(
            (67..108).any(|x| (37..52).any(|y| pixels.get_pixel(x, y) != image.get_pixel(x, y)))
        );
        stop.cancel();
        assert!(matches!(render(&stop), Err(DocsError::Cancelled)));
    }
}
