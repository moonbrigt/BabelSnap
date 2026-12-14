use super::*;
use crate::OcrQuad;

fn line(text: &str, x: f64, y: f64, width: f64) -> OcrLine {
    OcrLine {
        text: text.into(),
        bounds: OcrQuad::from_rect(x, y, width, 16.),
        confidence: None,
    }
}

fn cells() -> Vec<OcrLine> {
    vec![
        line("First", 15., 32., 100.),
        line("Second", 205., 32., 100.),
        line("Details", 13., 75., 100.),
        line("More", 203., 75., 100.),
    ]
}

fn image(vertical: bool, horizontal: bool) -> Vec<u8> {
    let mut data = vec![255; 320 * 140 * 4];
    for y in 20..120 {
        for x in 0..320 {
            if (vertical && (156..158).contains(&x)) || (horizontal && y == 59) {
                let offset = (y * 320 + x) * 4;
                data[offset..offset + 3].fill(225);
            }
        }
    }
    data
}

fn ordered(lines: Vec<OcrLine>, pixels: &[u8]) -> Vec<String> {
    OcrPage::new(lines)
        .finish(Some((320, 140, pixels)))
        .0
        .into_iter()
        .map(|l| l.text)
        .collect()
}

#[test]
fn crossing_rule_or_missing_pixels_keep_cells_in_rows() {
    for pixels in [
        image(true, true),
        image(false, true),
        image(false, false),
        vec![0; 4],
    ] {
        assert_eq!(
            ordered(cells(), &pixels),
            ["First", "Second", "Details", "More"]
        );
    }
    let mut numeric = cells();
    numeric[1].text = "64 MB".into();
    numeric[3].text = "128 MB".into();
    assert_eq!(
        ordered(numeric, &image(true, false)),
        ["First", "64 MB", "Details", "128 MB"]
    );
}

#[test]
fn review_thick_table_rules_still_cross_the_divider() {
    for thickness in [1, 3, 5, 6, 8, 12] {
        let mut pixels = image(true, false);
        for y in 59 - thickness / 2..59 - thickness / 2 + thickness {
            for x in 0..320 {
                let offset = (y * 320 + x) * 4;
                pixels[offset..offset + 3].fill(225);
            }
        }
        assert_eq!(
            ordered(cells(), &pixels),
            ["First", "Second", "Details", "More"],
            "{thickness}px rule"
        );
    }
    assert_eq!(
        ordered(cells(), &image(true, false)),
        ["First", "Details", "Second", "More"]
    );
}

#[test]
fn preserve_column_order_under_jitter_with_spanning_title_and_footer() {
    let mut lines = cells();
    lines.push(line("Heading", 12., 5., 290.));
    lines.push(line("Footer", 12., 112., 290.));
    lines.reverse();
    let pixels = image(true, false);
    assert_eq!(
        ordered(lines.clone(), &pixels),
        ["Heading", "First", "Details", "Second", "More", "Footer"]
    );
    let (_, text) = OcrPage::new(lines).finish(Some((320, 140, &pixels)));
    assert!(text.contains("Details\n\nSecond"));
}

#[test]
fn repeated_stagger_can_confirm_an_unruled_gutter_but_estimates_never_do() {
    let mut lines = vec![
        line("A", 10., 5., 100.),
        line("D", 200., 8., 80.),
        line("B", 10., 36., 100.),
        line("E", 200., 51., 80.),
        line("C", 10., 65., 100.),
        line("F", 200., 87., 80.),
    ];
    assert_eq!(
        ordered(lines.clone(), &image(false, false)),
        ["A", "B", "C", "D", "E", "F"]
    );
    lines[1].bounds.estimated = true;
    assert_eq!(
        ordered(lines, &image(true, false)),
        ["A", "D", "B", "E", "C", "F"]
    );
}

#[test]
fn no_decode_for_independent_lines_or_invalid_geometry() {
    let lines = cells();
    assert!(!OcrPage::new(lines[..3].to_vec()).needs_pixels());
    let mut bad = lines;
    bad[0].bounds = OcrQuad::from_rect(0., 0., f64::INFINITY, 30.);
    assert!(!OcrPage::new(bad).needs_pixels());
}

#[test]
fn heading_fragments_do_not_break_a_gutter_and_word_fragments_regroup() {
    let mut lines = cells();
    lines.push(line("Title", 10., 5., 65.));
    lines.push(line("spanning two columns", 68., 5., 232.));
    assert_eq!(
        ordered(lines, &image(true, false)),
        [
            "Title",
            "spanning two columns",
            "First",
            "Details",
            "Second",
            "More"
        ]
    );

    let mut fragments = vec![
        line("one master", 84., 148., 98.),
        line("not summaries.", 260., 142., 134.),
        line("prompt,", 185., 148., 71.),
    ];
    fragments[0].bounds = OcrQuad::from_rect(84., 148., 98., 18.);
    fragments[1].bounds = OcrQuad::from_rect(260., 142., 134., 29.);
    fragments[2].bounds = OcrQuad::from_rect(185., 148., 71., 21.);
    assert_eq!(
        super::super::reading_order(fragments).1,
        "one master prompt, not summaries."
    );
}
