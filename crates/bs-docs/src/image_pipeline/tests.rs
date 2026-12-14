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
        ("Set the flag to true.", "It expires after 20 minutes."),
        ("Leave the drive connected", "unless the light turns green."),
        (
            "Check for a strong recency bias",
            "before increasing the sample size by 10x.",
        ),
    ] {
        let input = lines(first, second);
        for source in ["en", "auto"] {
            let output = paragraph_inputs(&input, source, "zh-Hans", true);
            assert_eq!(output.len(), 1);
            assert_eq!(output[0].text, format!("{first}\n{second}"));
            assert_eq!(output[0].lines, 0..2);
            assert_eq!(input[1].text, second);
        }
        for (source, target, trial) in [
            ("en", "zh-Hans", false),
            ("en", "zh-Hant", true),
            ("de", "zh-Hans", true),
        ] {
            let output = paragraph_inputs(&input, source, target, trial);
            assert_eq!(output[0].text, format!("{first} {second}"));
        }
    }
    for (first, second) in [
        ("Open file", "Close window"),
        ("New tab", "Reopen closed tab"),
        ("Save as", "Save"),
        ("Save", "Save as"),
        ("Open in browser", "Open in private window"),
        ("Reopen closed tab", "New tab"),
    ] {
        let output = paragraph_inputs(&lines(first, second), "en", "zh-Hans", true);
        assert_eq!(output.len(), 2);
        assert_eq!(output[0].text, first);
        assert_eq!(output[1].text, second);
    }
}

#[test]
fn formatting_hint_does_not_undo_an_ocr_word_join_or_rewrite_other_scripts() {
    for (first, second, expected) in [
        (
            "Install the latest trans-",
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
        let output = paragraph_inputs(&lines(first, second), "auto", "zh-Hans", true);
        assert_eq!(output.len(), 1);
        assert_eq!(output[0].text, expected);
    }
}
