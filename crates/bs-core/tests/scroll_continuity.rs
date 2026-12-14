//! Golden, font-independent long page. The digits identify logical rows. Each of the
//! column charts has an independent value, so a repeated background cannot fake a seam.
use bs_core::{FrameView, IntRect, MAX_SCROLL_HEIGHT, ScrollMatchOutcome, ScrollSession};

const W: usize = 360;
const H: usize = 270;
const ROW: usize = 18;
const TOP: usize = 32;
const BOTTOM: usize = H - 22;
const LEFT: usize = 68;
const RIGHT: usize = W - 22;
const BODY: usize = BOTTOM - TOP;
const WIDTH: usize = RIGHT - LEFT;
const STRIDE: usize = W * 4;
const DIGITS: [[u8; 5]; 10] = [
    [7, 5, 5, 5, 7],
    [2, 6, 2, 2, 7],
    [7, 1, 7, 4, 7],
    [7, 1, 7, 1, 7],
    [5, 5, 7, 1, 1],
    [7, 4, 7, 1, 7],
    [7, 4, 7, 5, 7],
    [7, 1, 1, 1, 1],
    [7, 5, 7, 5, 7],
    [7, 5, 7, 1, 7],
];

fn entry(x: usize, y: usize) -> [u8; 4] {
    let number = y / ROW + 1;
    let line = y % ROW;
    if (6..46).contains(&x) && (4..14).contains(&line) {
        let divisor = [10000, 1000, 100, 10, 1][(x - 6) / 8];
        if DIGITS[number / divisor % 10][(line - 4) / 2] & (4 >> ((x - 6) % 8 / 2)) != 0 {
            return [28, 42, 46, 255];
        }
    }
    if (50..WIDTH - 2).contains(&x) && (3..15).contains(&line) {
        let column = x / 4;
        let seed = ((number * 74_321 + column * 314_531) ^ (number * column * 29)) % 83;
        if line - 3 <= seed % 12 {
            return [37 + seed as u8, 143, 126, 255];
        }
    }
    if line == ROW - 1 {
        [198, 208, 206, 255]
    } else {
        [248, 250, 248, 255]
    }
}

fn page(offset: usize) -> Vec<u8> {
    (0..H)
        .flat_map(|y| {
            (0..W).flat_map(move |x| {
                if y < TOP {
                    [17, 55, 78, 255]
                } else if y >= BOTTOM {
                    [238, 238, 231, 255]
                } else if (LEFT..RIGHT).contains(&x) {
                    entry(x - LEFT, y - TOP + offset)
                } else if (9..40).contains(&x) && (42..52).contains(&y) {
                    [255, 220, 76, 255]
                } else {
                    [98, 114, 130, 255]
                }
            })
        })
        .collect()
}

fn view(pixels: &[u8]) -> FrameView<'_> {
    FrameView::rgba(W as u32, H as u32, pixels)
}

fn check(session: &ScrollSession, end: usize, dynamic: bool) {
    assert_eq!(session.total_height() as usize, H + end);
    let first = page(0);
    let mut rows = 0;
    for row in session
        .strips()
        .iter()
        .flat_map(|s| s.pixels_rgba.as_chunks::<STRIDE>().0)
    {
        let y = rows;
        rows += 1;
        let fixed_y = if y < BOTTOM {
            y
        } else if y < BOTTOM + end {
            BOTTOM - 1
        } else {
            y - end
        };
        let fixed = &first[fixed_y * STRIDE..][..STRIDE];
        if !(TOP..BOTTOM + end).contains(&y) {
            assert_eq!(row, fixed, "header/footer {y}");
            continue;
        }
        assert_eq!(&row[..LEFT * 4], &fixed[..LEFT * 4], "left sidebar {y}");
        assert_eq!(&row[RIGHT * 4..], &fixed[RIGHT * 4..], "right sidebar {y}");
        for x in 0..WIDTH {
            if dynamic && (121..168).contains(&x) {
                continue;
            }
            let i = (x + LEFT) * 4;
            assert_eq!(
                row[i..i + 4],
                entry(x, y - TOP),
                "entry {} at ({x},{y})",
                (y - TOP) / ROW + 1
            );
        }
    }
    assert_eq!(rows, H + end);
}

fn run(offsets: &[usize], dynamic: bool) {
    let mut session = ScrollSession::new(view(&page(0)), MAX_SCROLL_HEIGHT, false).unwrap();
    let mut last = 0;
    for &y in offsets {
        let mut pixels = page(y);
        if dynamic {
            // A floating status button and an independently refreshing in-feed tile.
            for line in (70..100).chain(196..215) {
                let row = &mut pixels[line * STRIDE..][..STRIDE];
                for x in 121..168 {
                    let at = (LEFT + x) * 4;
                    row[at..at + 4].copy_from_slice(&[27, (y + line + x) as u8, 167, 255]);
                }
            }
        }
        let outcome = session.append_frame(view(&pixels)).unwrap();
        if last == y {
            assert_eq!(outcome, ScrollMatchOutcome::Stationary);
        } else {
            let ScrollMatchOutcome::Matched {
                seam_in_prev,
                seam_in_next,
                ..
            } = outcome
            else {
                panic!("offset {last} -> {y}, {outcome:?}");
            };
            assert_eq!(
                seam_in_prev as isize - seam_in_next as isize,
                y as isize - last as isize
            );
        }
        assert_eq!(
            session.active_viewport(),
            Some(IntRect::new(LEFT as _, TOP as _, WIDTH as _, BODY as _)),
            "offset {last} -> {y}"
        );
        last = y;
    }
    check(&session, *offsets.iter().max().unwrap(), dynamic);
}

#[test]
fn unchanged_leading_digits_and_striped_gutters_are_not_fixed_sidebars() {
    // A notch scrolls exactly four rows. The first digits are repeated zeros,
    // and alternating row fills have the same phase in both frames.
    let table = (0..H + 4 * ROW)
        .flat_map(|y| {
            (0..W).flat_map(move |x| {
                let value = entry(x % WIDTH, y);
                if value == [248, 250, 248, 255] && (y / ROW).is_multiple_of(2) {
                    [233, 241, 238, 255]
                } else {
                    value
                }
            })
        })
        .collect::<Vec<_>>();
    let mut session = ScrollSession::new(view(&table), MAX_SCROLL_HEIGHT, false).unwrap();
    let result = session
        .append_frame(view(&table[4 * ROW * STRIDE..]))
        .unwrap();
    assert!(matches!(
        result,
        ScrollMatchOutcome::Matched { shift_px: 72, .. }
    ));
    let rows = session
        .strips()
        .iter()
        .flat_map(|part| part.pixels_rgba.as_chunks::<STRIDE>().0);
    for (y, (actual, expected)) in rows.zip(table.as_chunks::<STRIDE>().0).enumerate() {
        assert!(actual == expected, "first altered pixel row {y}");
    }
    assert_eq!(session.total_height() as usize, H + 4 * ROW);
}

#[test]
fn an_image_entering_the_bottom_row_can_widen_the_feed_without_copying_sidebar_badges() {
    for gap in [None, Some(RIGHT - 57), Some(RIGHT - 32)] {
        check_wider_feed(gap);
    }
}

fn check_wider_feed(gap: Option<usize>) {
    let render = |offset: usize| {
        (0..H)
            .flat_map(move |y| {
                (0..W).flat_map(move |x| {
                    // A pixel of the new scanline can equal the old background.
                    if Some(x) == gap && y + offset == H + 28 {
                        [46, 46, 46, 255]
                    } else if (LEFT..RIGHT - 64).contains(&x)
                        || ((RIGHT - 64..RIGHT).contains(&x) && y + offset >= H + 28)
                    {
                        let value = (x * 1973) ^ ((y + offset) * 2341);
                        [value as u8, (value >> 8) as u8, (value >> 11) as u8, 255]
                    } else if y >= H - 28
                        && offset > 28
                        && (x < 42 || (LEFT - 17..LEFT).contains(&x))
                    {
                        [21, 142, 213, 255]
                    } else {
                        [46, 46, 46, 255]
                    }
                })
            })
            .collect::<Vec<_>>()
    };
    let last = render(56);
    for offsets in [&[28, 56][..], &[28, 29, 56], &[27, 29, 30, 56]] {
        let mut session = ScrollSession::new(view(&render(0)), MAX_SCROLL_HEIGHT, false).unwrap();
        let mut previous = 0;
        for &offset in offsets {
            assert!(matches!(
                session.append_frame(view(&render(offset))),
                Ok(ScrollMatchOutcome::Matched { shift_px, .. }) if shift_px as usize == offset - previous
            ));
            previous = offset;
            if offset <= 28 {
                continue;
            }
            let viewport = session.active_viewport().unwrap();
            assert_eq!((viewport.x, viewport.right()), (LEFT as i32, RIGHT as i32));
            let rows = session
                .strips()
                .iter()
                .flat_map(|s| s.pixels_rgba.as_chunks::<STRIDE>().0)
                .skip(H + 28);
            for (i, row) in rows.enumerate() {
                let expected = &last[(H - 28 + i) * STRIDE..];
                assert_eq!(&row[LEFT * 4..RIGHT * 4], &expected[LEFT * 4..RIGHT * 4]);
                assert!(
                    row[..LEFT * 4]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|p| *p == [46, 46, 46, 255])
                );
            }
            assert_eq!(session.total_height() as usize, H + offset);
        }
    }
}

#[test]
fn numbered_nested_table_survives_fast_wheel_pause_inertia_and_reverse() {
    run(
        &[
            1, 5, 18, 71, 181, 338, 493, 577, 594, 596, 596, 551, 504, 625, 652,
        ],
        false,
    );
}

#[test]
fn small_unique_overlap_reconnects_after_fast_scroll() {
    run(&[183, 368, 552, 740, 922, 1096], false);
}

#[test]
fn independent_stable_columns_agree_despite_floating_and_late_content() {
    run(&[29, 99, 225, 305, 430, 505, 466, 577], true);
}

#[test]
fn first_full_width_frame_with_sticky_bars_and_a_late_tile_uses_both_sides() {
    let table = |offset: usize, right_offset: usize| {
        (0..H)
            .flat_map(|y| {
                (0..W).flat_map(move |x| {
                    if !(12..H - 20).contains(&y) {
                        [42, 81, 55, 255]
                    } else if (129..218).contains(&x) && (25..132).contains(&y) && offset > 0 {
                        [24, (y + x) as u8, 200, 255]
                    } else {
                        let shift = if x < W / 2 { offset } else { right_offset };
                        entry(x % WIDTH, y + shift)
                    }
                })
            })
            .collect::<Vec<_>>()
    };
    let mut session = ScrollSession::new(view(&table(0, 0)), MAX_SCROLL_HEIGHT, false).unwrap();
    let conflicting = session.append_frame(view(&table(207, 113))).unwrap();
    assert_eq!(conflicting, ScrollMatchOutcome::NoOverlap);
    assert_eq!(session.total_height(), H as u32);
    for offset in [207, 285, 460] {
        let outcome = session.append_frame(view(&table(offset, offset))).unwrap();
        assert!(
            matches!(outcome, ScrollMatchOutcome::Matched { .. }),
            "{offset} {outcome:?}"
        );
        assert_eq!(session.total_height() as usize, H + offset);
        assert_eq!(
            session.active_viewport(),
            Some(IntRect::new(0, 12, W as i32, (H - 32) as i32))
        );
    }
    let mut count = 0;
    for (y, row) in session
        .strips()
        .iter()
        .flat_map(|s| s.pixels_rgba.as_chunks::<STRIDE>().0)
        .enumerate()
    {
        count += 1;
        for x in (0..129).chain(218..W) {
            let expected = if (12..H + 460 - 20).contains(&y) {
                entry(x % WIDTH, y)
            } else {
                [42, 81, 55, 255]
            };
            assert_eq!(row[x * 4..][..4], expected, "column {x} at {y}");
        }
    }
    assert_eq!(count, H + 460);
}

#[test]
fn rejected_jump_keeps_exact_tail_until_manual_recovery() {
    let mut session = ScrollSession::new(view(&page(0)), MAX_SCROLL_HEIGHT, false).unwrap();
    for offset in [77, 156, 262, 375] {
        session.append_frame(view(&page(offset))).unwrap();
    }
    let revision = session.content_revision();
    for offset in [873, 738, 652] {
        assert_eq!(
            session.append_frame(view(&page(offset))),
            Ok(ScrollMatchOutcome::NoOverlap)
        );
        assert_eq!(session.content_revision(), revision);
    }
    check(&session, 375, false);
    for offset in [420, 540, 620, 708, 790, 888] {
        assert!(matches!(
            session.append_frame(view(&page(offset))),
            Ok(ScrollMatchOutcome::Matched { .. })
        ));
    }
    check(&session, 888, false);
}

#[test]
fn pure_color_or_non_unique_patterns_never_grow_the_output() {
    for period in [1, 11, 36, 54, 90, 126, 162] {
        let render = |offset| {
            (0..H)
                .flat_map(|y| (0..W).flat_map(move |x| entry(x % WIDTH, (y + offset) % period)))
                .collect::<Vec<_>>()
        };
        let first = render(0);
        let mut session = ScrollSession::new(view(&first), MAX_SCROLL_HEIGHT, false).unwrap();
        for y in [3, 51, 83, 107] {
            let result = session.append_frame(view(&render(y))).unwrap();
            assert!(
                !matches!(result, ScrollMatchOutcome::Matched { .. }),
                "period {period}, offset {y}, {result:?}"
            );
            assert_eq!(session.total_height(), H as u32);
        }
    }
}

#[test]
fn a_shorter_exact_match_in_the_other_direction_is_still_ambiguous() {
    // The same pair can mean -56 (backtracking) or +84 (a jump). The longer
    // +14 alignment must not win just because it has more row transitions.
    let render = |offset: usize| {
        (0..80)
            .flat_map(move |y| {
                (0..80).flat_map(move |x| {
                    let j = (y + offset) % 70;
                    let id = if j < 10 {
                        j / 4
                    } else if j >= 56 {
                        100 + (j - 56) / 4
                    } else {
                        j
                    };
                    let v = (id + 128 * ((x / 4) % 2)) as u8;
                    [v, v, v, 255]
                })
            })
            .collect::<Vec<_>>()
    };
    let first = render(56);
    let mut session = ScrollSession::new(FrameView::rgba(80, 80, &first), 500, false).unwrap();
    for top in [0, 140] {
        let next = render(top);
        assert_eq!(
            session.append_frame(FrameView::rgba(80, 80, &next)),
            Ok(ScrollMatchOutcome::NoOverlap)
        );
        assert_eq!(session.total_height(), 80);
        assert_eq!(session.content_revision(), 0);
    }
}

#[test]
fn a_retained_anchor_must_not_turn_an_ambiguous_periodic_jump_into_progress() {
    let frame = |offset: usize| {
        (0..100)
            .flat_map(move |y| {
                let n = y + offset;
                let id = if n < 60 { 100 + n } else { (n - 60) % 90 };
                (0..80).flat_map(move |x| {
                    let v = (id + 96 * (x / 4 % 2)) as u8;
                    [v, v, v, 255]
                })
            })
            .collect::<Vec<_>>()
    };
    let mut session = ScrollSession::new(FrameView::rgba(80, 100, &frame(0)), 900, false).unwrap();
    assert!(matches!(
        session.append_frame(FrameView::rgba(80, 100, &frame(60))),
        Ok(ScrollMatchOutcome::Matched { shift_px: 60, .. })
    ));
    // The current view supports both -80 and +10. An older view has just
    // one candidate (+70), but cannot prove that a 90-row gap did not occur.
    assert_eq!(
        session.append_frame(FrameView::rgba(80, 100, &frame(160))),
        Ok(ScrollMatchOutcome::NoOverlap)
    );
    assert_eq!(session.total_height(), 160);
}

#[test]
fn a_conflicting_full_height_center_column_cannot_be_treated_as_a_floating_tile() {
    // The 20-pixel section straddles the boundary between two probe bands.
    for (left, right, divider, period) in [
        (120, 220, 0, 601),
        (120, 220, 1, 601),
        (120, 220, 8, 601),
        (161, 181, 8, 601),
        (161, 181, 8, 650),
    ] {
        let render = |offset: usize| {
            (0..H)
                .flat_map(move |y| {
                    (0..W).flat_map(move |x| {
                        let center = (left..right).contains(&x);
                        let j = (y + offset) % if center { period } else { 400 };
                        let j = if center && j % 20 < divider { 0 } else { j };
                        let t = (x / 4 % 2) * 55;
                        let shade = (j % 200 + t) as u8;
                        [shade, (j / 200 * 80 + t) as u8, shade, 255]
                    })
                })
                .collect::<Vec<_>>()
        };
        let mut session = ScrollSession::new(view(&render(0)), 900, false).unwrap();
        // Both sides suggest +30, but the full-height center suggests -171 or -220.
        assert_eq!(
            session.append_frame(view(&render(430))),
            Ok(ScrollMatchOutcome::NoOverlap)
        );
        assert_eq!(session.total_height(), H as u32);
        assert!(matches!(
            session.append_frame(view(&render(30))),
            Ok(ScrollMatchOutcome::Matched { shift_px: 30, .. })
        ));
    }
}
