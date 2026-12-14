use super::*;
use crate::OcrQuad;

#[test]
fn addressed_messages_keep_the_name_but_translate_the_body() {
    for (prefix, body) in [
        ("@小明，", "别取消订单。"),
        ("@alice：", "请保留原文件！"),
        ("＠小张、", "把文件发给我。"),
        ("@alex.k-2: ", "Close the original window."),
        ("@alice_2 ", "do not close this tab"),
        ("@sam, ", "0"),
        ("@alice，@bob：", "请保留原文件！"),
        ("＠小张、@alex.k-2: ", "Retry 2"),
        ("@alice ", "Retry 2"),
        ("@alice ", "Do 2"),
        ("@alice @bob @cara ", "Stop 3"),
        ("0 @alice, ", "Do not send it."),
        ("0 @alice ", "Retry 0"),
        ("O @alice, ", "Retry"),
        ("O ＠小张、", "保存 2"),
        ("0 @alice ", "Stop 0"),
        ("0 @alice ", "Send 0"),
        ("0 @alice ", "发送 0"),
        ("0 @alice ", "停止 0"),
        ("0 @alice ", "删除 0"),
        ("@alice ", "Save 0"),
        ("0 @ alice, ", "Stop"),
        ("0 ＠ 小张，", "打开窗口。"),
        ("0  ＠小张、@alex.k-2: ", "Retry 2"),
    ] {
        let text = format!("{prefix}{body}");
        let input = [
            line("8", 5., 0., 62., 62.),
            line(&text, 72., 20., 260., 20.),
        ];
        let blocks = image_paragraphs(&input);
        assert_eq!(blocks.len(), 2);
        assert!(blocks[0].verbatim);
        assert!(!blocks[1].verbatim, "{text}");
        assert_eq!(blocks[1].translation_parts(), (prefix, body));
        assert_eq!(blocks[1].text, text);
        assert_eq!(input[1].text, text);
    }
    for name in [
        "@小明",
        "@alice、@bob",
        "＠小明 ＠李华",
        "0 @alice",
        "O @alice",
        "0 @ alice",
        "0 @sample author 0",
        "0 @sample Sender 0",
        "0 @sample 将军 0",
        "0 ＠小明 @bob，",
        "@alice @bob，@cara:",
        "＠alice_2",
        "@sample-author ．",
        "@sample author 0",
        "@sample_author",
    ] {
        assert!(image_literal(name), "{name}");
    }
    for other in [
        "0 Send",
        "0 @ 1",
        "0 @ 1 USD",
        "0@example.org",
        "00 @alice, go",
        "0",
    ] {
        assert!(!starts_with_image_address(other), "{other}");
        assert_eq!(address(other), None, "{other}");
    }
}

#[test]
fn long_parallel_commands_are_separate_but_connected_prose_stays_together() {
    let rows = |a, b| [line(a, 24., 20., 260., 20.), line(b, 24., 50., 260., 20.)];
    for (a, b) in [
        ("将本页保存到个人收藏夹", "打开新的隐私浏览窗口"),
        ("Close all tabs to the right", "Reopen recently closed tabs"),
        (
            "Save this file as a template...",
            "Export all pages as PDF...",
        ),
        ("Save this file as a template…", "Export all pages as PDF…"),
        ("open all links in the background", "close tabs to the left"),
        ("打开上次访问过的全部页面", "清除最近访问的网站记录"),
    ] {
        for (first, second) in [(a, b), (b, a)] {
            let blocks = image_paragraphs(&rows(first, second));
            assert_eq!(blocks.len(), 2, "{first} {second}");
            assert_eq!(blocks[0].text, first);
            assert_eq!(blocks[1].text, second);
        }
    }
    for (a, b, sep) in [
        (
            "Close all tabs to the right",
            "before removing the account.",
            " ",
        ),
        ("Open the first project and", "save the updated report", " "),
        (
            "The application is compatible with",
            "Windows and Linux computers.",
            " ",
        ),
        ("将所有更改保存到磁盘后，", "打开新的浏览窗口。", ""),
        ("打开设置窗口之后请重新", "打开要翻译的文件", ""),
        ("请在关闭当前的浏览窗口前", "先把修改保存到本地。", ""),
    ] {
        let blocks = image_paragraphs(&rows(a, b));
        assert_eq!(blocks.len(), 1, "{a} {b}");
        assert_eq!(blocks[0].text, format!("{a}{sep}{b}"));
    }
}

#[test]
fn review_parentheses_footnotes_and_equals_do_not_silence_prose() {
    for prose in [
        "不要关闭窗口（包括后台窗口）；",
        "Read the release notes [3];",
        "Read the release notes[3];",
        "Choose a mode (manual or automatic);",
        "Press the = key;",
        "Your current status = pending;",
    ] {
        let block = image_paragraphs(&[line(prose, 20., 20., 260., 21.)]);
        assert!(!block[0].verbatim, "{prose}");
        assert_eq!(block[0].text, prose);
    }
    for code in [
        "showDialog(user);",
        "state.reset();",
        "let value = 12;",
        "items[i] = 7;",
        "return items[0] / 10.5;",
        "values［3］＝12；",
        "return items[3];",
    ] {
        assert!(image_literal(code), "{code}");
    }
}

#[test]
fn review_hyphenated_compounds_keep_their_meaning() {
    for (a, b, expected) in [
        (
            "Use the self-",
            "hosting option.",
            "Use the self-hosting option.",
        ),
        (
            "Enable re-",
            "creation of the file.",
            "Enable re-creation of the file.",
        ),
        (
            "Keep the long-",
            "running job.",
            "Keep the long-running job.",
        ),
        (
            "Enable non-",
            "interactive mode.",
            "Enable non-interactive mode.",
        ),
        (
            "Use the trans-",
            "lation package.",
            "Use the translation package.",
        ),
        (
            "Read the informa-",
            "tion below.",
            "Read the information below.",
        ),
    ] {
        let input = [line(a, 24., 32., 244., 16.), line(b, 25., 80., 246., 21.)];
        let blocks = image_paragraphs(&input);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].text, expected);
        assert_eq!(input[0].text, a);
        assert_eq!(input[1].text, b);
    }
}

fn line(text: &str, x: f64, y: f64, width: f64, height: f64) -> OcrLine {
    OcrLine {
        text: text.into(),
        bounds: OcrQuad::from_rect(x, y, width, height),
        confidence: None,
    }
}

#[test]
fn sparse_lines_merge_conditions_references_and_broken_words_only() {
    for (first, second, expected) in [
        (
            "Do not disconnect the cable",
            "until the update is complete.",
            "Do not disconnect the cable until the update is complete.",
        ),
        (
            "Leave the drive connected",
            "unless the light turns green.",
            "Leave the drive connected unless the light turns green.",
        ),
        (
            "Install the latest trans-",
            "lation package first.",
            "Install the latest translation package first.",
        ),
        (
            "Install a real-",
            "time monitor.",
            "Install a real-time monitor.",
        ),
        (
            "Set the flag to true.",
            "It expires after 20 minutes.",
            "Set the flag to true. It expires after 20 minutes.",
        ),
        (
            "Set the flag t0 true.",
            "lt expires after 20 minutes.",
            "Set the flag t0 true. lt expires after 20 minutes.",
        ),
    ] {
        let source = [
            line(first, 24., 32., 244., 16.),
            line(second, 25., 80., 246., 21.),
        ];
        let blocks = image_paragraphs(&source);
        assert_eq!(blocks.len(), 1, "{first}");
        assert_eq!(blocks[0].lines, 0..2);
        assert_eq!(blocks[0].text, expected);
        assert_eq!(source[0].text, first);
        assert_eq!(source[1].text, second);
    }
}

#[test]
fn retain_menus_chats_and_independent_metadata() {
    for (first, second) in [
        ("Open file", "Close window"),
        ("New tab", "Reopen closed tab"),
        ("Save as", "Export selected pages"),
        ("Cache size: 64 MB", "Cache hit rate: 75%"),
        ("Are you still there?", "Give me a minute."),
        ("搜索历史记录", "清空搜索内容"),
        ("Select all items", "• remove selection"),
        ("https://example.org/samples", "see also the help page"),
    ] {
        let source = [
            line(first, 24., 32., 244., 24.),
            line(second, 25., 67., 246., 24.),
        ];
        assert_eq!(image_paragraphs(&source).len(), 2, "{first}");
    }
}

#[test]
fn preserve_table_and_heading_boundaries_in_dense_layouts() {
    let cells = [
        line("up to a limit", 10., 10., 170., 18.),
        line("64 MB", 248., 10., 70., 18.),
        line("until the end", 10., 37., 170., 18.),
        line("128 MB", 248., 38., 70., 18.),
    ];
    assert_eq!(image_paragraphs(&cells).len(), 4);
    let post = [
        line("@sample_author", 84., 16., 162., 25.),
        line("X Article", 84., 70., 112., 29.),
        line(
            "i told ai to compare prompt hacks with",
            84.,
            112.,
            345.,
            29.,
        ),
        line("one master prompt, not summaries.", 84., 142., 319., 28.),
    ];
    let blocks = image_paragraphs(&post);
    assert_eq!(blocks.len(), 3);
    assert!(blocks[0].verbatim);
    assert_eq!(blocks[1].text, "X Article");
    assert_eq!(blocks[2].lines, 2..4);
    assert!(blocks[2].text.ends_with("not summaries."));
}

#[test]
fn matching_prose_needs_real_geometry_and_no_extra_spaces_between_han() {
    let mut lines = [
        line("按住左键拖动鼠标，", 10., 10., 240., 18.),
        line("直到选中全部文本。", 11., 35., 230., 18.),
    ];
    assert_eq!(
        image_paragraphs(&lines)[0].text,
        "按住左键拖动鼠标，直到选中全部文本。"
    );
    lines[1].bounds = OcrQuad::from_rect(42., 35., 200., 18.);
    assert_eq!(image_paragraphs(&lines).len(), 2);
    lines[1].bounds = OcrQuad::from_rect(10., 35., 200., 18.);
    lines[1].bounds.estimated = true;
    assert_eq!(image_paragraphs(&lines).len(), 2);
}

#[test]
fn avatar_digit_and_misread_badge_are_preserved_but_normal_values_are_not_icons() {
    for handle in [
        "@sample_author 0",
        "@sample-author ．",
        "@sample author 0",
        "@sample_author",
    ] {
        let source = [
            line(handle, 84., 22., 160., 26.),
            line("8", 5., 0., 77., 73.),
            line("8", 85., 74., 16., 18.),
            line("@someone check the screen", 84., 108., 245., 18.),
        ];
        let blocks = image_paragraphs(&source);
        assert!(blocks[0].verbatim && blocks[1].verbatim);
        assert!(!blocks[2].verbatim && !blocks[3].verbatim);
    }
}

#[test]
fn split_code_and_full_width_punctuation_do_not_turn_into_prose() {
    for source in [
        "if 〈 slot 一 1！ = slot 一 0） {",
        "return items[9] / 19， 5；",
        "return items[index]",
        "/ 10.5;",
        "return items［0］",
        "}",
    ] {
        let lines = [line(source, 30., 20., 185., 18.)];
        let blocks = image_paragraphs(&lines);
        assert!(blocks[0].verbatim, "{source}");
        assert_eq!(blocks[0].text, source);
    }
    for prose in [
        "return tickets to the store [3]",
        "return before 5 PM;",
        "Please read the next item；",
        "- 1 new item;",
    ] {
        assert!(!image_literal(prose), "{prose}");
    }
}

#[test]
fn a_possible_icon_never_makes_a_standalone_url_or_code_translatable() {
    for marker in ["0 ", "O ", "0  "] {
        for literal in ["https://example.invalid/a", "return buf[0];", "var a = 3;"] {
            assert!(super::image_literal(&format!("{marker}{literal}")));
        }
    }
    for text in [
        "0 items remaining",
        "O Canada",
        "0 Send 2 more",
        "0 Save (now)",
    ] {
        assert!(!super::image_literal(text));
    }
}

#[test]
fn detached_bullet_leaves_the_following_condition_and_instruction_together() {
    for (first, next, join) in [
        (
            "この端末だけで使う場合は、",
            "同期をオンにしないでください。",
            "",
        ),
        ("若不想在鎖定畫面顯示訊息內容，", "請關閉通知預覽。", ""),
        (
            "If the upload is still running,",
            "do not close the window.",
            " ",
        ),
    ] {
        for mark in ["●", "•"] {
            let rows = [
                line(mark, 13.4, 17.8, 31.4, 34.),
                line(first, 68.4, 18.8, 259.7, 24.8),
                line(next, 67.2, 52.4, 303.5, 23.9),
            ];
            let blocks = image_paragraphs(&rows);
            assert_eq!(blocks.len(), 2, "{first}");
            assert!(blocks[0].verbatim);
            assert_eq!(blocks[0].text, mark);
            assert_eq!(blocks[1].text, format!("{first}{join}{next}"));
            assert_eq!(blocks[1].lines, 1..3);
            assert_eq!(image_paragraphs_with_breaks(&rows, |_, _| true).len(), 3);
        }
    }
}

#[test]
fn detached_bullet_does_not_merge_cells_counts_or_new_items() {
    let mark = line("●", 13., 17., 30., 32.);
    let first = line("登録がまだの場合は、", 68., 19., 258., 24.);
    let next = line("先に登録してください。", 68., 52., 310., 24.);
    for other in [
        line("0", 13., 17., 30., 32.),
        line("O", 13., 17., 30., 32.),
        line("●", 13., 17., 8., 32.),
        line("●", 350., 17., 30., 32.),
        line("●", 2., 17., 10., 10.),
    ] {
        assert_eq!(
            image_paragraphs(&[other, first.clone(), next.clone()]).len(),
            3
        );
    }
    for text in [
        "@sam",
        "• 別の項目",
        "https://example.invalid",
        "return buf[0];",
        "0 次",
    ] {
        let mut last = next.clone();
        last.text = text.into();
        assert_eq!(
            image_paragraphs(&[mark.clone(), first.clone(), last]).len(),
            3,
            "{text}"
        );
    }
    for text in [
        "現在のアカウントを管理する",
        "短、",
        "@sam ご確認ください、",
    ] {
        let mut title = first.clone();
        title.text = text.into();
        assert_eq!(
            image_paragraphs(&[mark.clone(), title, next.clone()]).len(),
            3,
            "{text}"
        );
    }
    let grid = [
        mark.clone(),
        first.clone(),
        next.clone(),
        line("22", 412., 52., 33., 24.),
    ];
    assert_eq!(image_paragraphs(&grid).len(), 4);
    let items = [mark, first, line("●", 13., 52., 30., 32.), next];
    assert_eq!(image_paragraphs(&items).len(), 4);
}

#[test]
fn a_bullet_never_opens_a_setting_value_cell_or_overlapping_region() {
    let mark = line("●", 13., 25., 13., 13.);
    let title = line("若不想在鎖定畫面顯示訊息內容，", 40., 20., 234., 24.);
    let body = line("請關閉通知預覽。", 40., 53., 245., 24.);
    for items in [
        vec![
            mark.clone(),
            title.clone(),
            line("請關閉通知預覽。", 24., 53., 245., 24.),
        ],
        vec![
            mark.clone(),
            line("欄位分隔符號：，", 40., 20., 234., 24.),
            line("刪除空白列", 40., 53., 245., 24.),
        ],
        vec![
            mark.clone(),
            line("Delimiter value: ,", 40., 20., 234., 24.),
            body.clone(),
        ],
        vec![
            mark.clone(),
            title.clone(),
            line("刪除空白列", 40., 53., 245., 24.),
        ],
        vec![
            line("編號", 8., 19., 62., 24.),
            line("●", 113., 17., 30., 32.),
            line(&title.text, 168., 19., 258., 24.),
            line(&body.text, 168., 52., 310., 24.),
        ],
    ] {
        assert_eq!(image_paragraphs(&items).len(), items.len(), "{items:?}");
    }
    assert_eq!(image_paragraphs(&[mark, title, body]).len(), 2);
}

#[test]
fn a_marked_clause_does_not_swallow_a_lettered_choice() {
    for choice in [
        "B) Delete this file.",
        "A. Delete this file.",
        "C）削除する。",
        "Ｂ．削除する。",
    ] {
        let cells = [
            line("●", 13., 17., 30., 32.),
            line("If your upload fails,", 68., 19., 258., 24.),
            line(choice, 68., 52., 310., 24.),
        ];
        assert_eq!(image_paragraphs(&cells).len(), 3, "{choice}");
    }
}

#[test]
fn a_completed_bullet_does_not_take_a_third_line() {
    let items = [
        line("●", 13., 17., 30., 32.),
        line("If your upload fails,", 68., 19., 258., 24.),
        line("try the upload again.", 68., 52., 310., 24.),
        line("O Delete this file.", 67., 83., 270., 25.),
    ];
    let blocks = image_paragraphs(&items);
    assert_eq!(blocks[1].lines, 1..3);
    assert_eq!(blocks[2].text, items[3].text);
}
