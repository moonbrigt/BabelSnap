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

// An opaque toolbar with a faint shadow, changing counters and optional rails.
// The document coordinates below are independent of the session's seams.
#[derive(Clone, Copy)]
struct Browser {
    top: usize,
    bottom: usize,
    rail: usize,
}

const PORTAL: Browser = Browser {
    top: 74,
    bottom: H - 62,
    rail: 72,
};

fn photo(x: usize, y: usize) -> [u8; 4] {
    let n = (y as u32).wrapping_mul(0x9e37_79b9) ^ (x as u32).wrapping_mul(0x85eb_ca6b);
    [n as u8, (n >> 8) as u8, (n >> 16) as u8, 255]
}

impl Browser {
    fn frame(self, offset: usize, tick: u8) -> Vec<u8> {
        (0..H)
            .flat_map(|y| {
                (0..W).flat_map(move |x| {
                    if y < self.top || y >= self.bottom {
                        let inset = if y < self.top {
                            self.top - y
                        } else {
                            y - self.bottom + 1
                        };
                        if (26..40).contains(&inset) && (148..181).contains(&x) {
                            return [tick, tick, 50, 255];
                        }
                        let shade = if inset <= 4 {
                            231 + inset as u8 * 2
                        } else {
                            241
                        };
                        return [shade, shade, if y < self.top { 200 } else { 250 }, 255];
                    }
                    if x < self.rail || x >= W - self.rail {
                        if (104..118).contains(&y) && (16..40).contains(&x) {
                            return [tick, tick, 90, 255];
                        }
                        return photo(x, y);
                    }
                    photo(x, y + offset)
                })
            })
            .collect()
    }

    fn check(self, session: &ScrollSession, end: usize, tick: u8) {
        let first = self.frame(0, 0);
        let last = self.frame(end, tick);
        let rows = session
            .strips()
            .iter()
            .flat_map(|s| s.pixels_rgba.as_chunks::<STRIDE>().0);
        assert_eq!(session.total_height() as usize, H + end);
        let mut count = 0;
        for (y, row) in rows.enumerate() {
            count += 1;
            if y < self.top {
                assert!(row == &first[y * STRIDE..][..STRIDE], "header {y}");
            } else if y >= self.bottom + end {
                assert!(row == &last[(y - end) * STRIDE..][..STRIDE], "footer {y}");
            } else {
                if y < self.bottom {
                    let original = &first[y * STRIDE..][..STRIDE];
                    let left = self.rail * 4;
                    let right = STRIDE - left;
                    assert!(
                        row[..left] == original[..left] && row[right..] == original[right..],
                        "rail {y}"
                    );
                }
                for x in self.rail..W - self.rail {
                    assert_eq!(row[x * 4..][..4], photo(x, y), "body ({x}, {y})");
                }
            }
        }
        assert_eq!(count, H + end);
    }

    fn capture(self, offsets: &[usize]) -> ScrollSession {
        let mut session =
            ScrollSession::new(view(&self.frame(0, 0)), MAX_SCROLL_HEIGHT, false).unwrap();
        let mut previous = 0usize;
        let mut end = 0;
        for (i, &offset) in offsets.iter().enumerate() {
            let tick = 100 + i as u8;
            let outcome = session
                .append_frame(view(&self.frame(offset, tick)))
                .unwrap();
            let ScrollMatchOutcome::Matched {
                seam_in_prev,
                seam_in_next,
                shift_px,
                ..
            } = outcome
            else {
                panic!("offset {previous} -> {offset}: {outcome:?}");
            };
            assert_eq!(shift_px as usize, previous.abs_diff(offset));
            assert_eq!(
                seam_in_prev as usize + previous,
                seam_in_next as usize + offset
            );
            assert_eq!(
                session.active_viewport(),
                Some(IntRect::new(
                    self.rail as _,
                    self.top as _,
                    (W - self.rail * 2) as _,
                    (self.bottom - self.top) as _
                ))
            );
            assert!(!session.should_auto_stop());
            previous = offset;
            end = end.max(offset);
            self.check(&session, end, tick);
        }
        session
    }
}

#[test]
fn sticky_header_with_live_clock_keeps_the_first_header_once() {
    let browser = Browser {
        top: 96,
        bottom: H,
        rail: 0,
    };
    browser.capture(&[57, 108, 209, 210]);
    browser.capture(&[148, 209, 210]);
}

#[test]
fn sticky_footer_with_badge_keeps_the_last_line_and_latest_banner() {
    let browser = Browser {
        top: 0,
        bottom: H - 82,
        rail: 0,
    };
    let mut session = browser.capture(&[59, 183, 207, 208]);
    browser.capture(&[156, 207, 208]);
    for i in 1..=3 {
        assert_eq!(
            session.append_frame(view(&browser.frame(208, 200 + i))),
            Ok(ScrollMatchOutcome::Stationary)
        );
        assert_eq!(session.should_auto_stop(), i == 3);
        browser.check(&session, 208, 200 + i);
    }
}

#[test]
fn fixed_rails_and_live_bars_do_not_outvote_the_document() {
    for rail in [54, 72, 108] {
        Browser { rail, ..PORTAL }.capture(&[37, 99, 174, 245, 246]);
    }
}

#[test]
fn sticky_overshoot_and_rollback_rejoin_at_the_first_unseen_row() {
    let mut session = PORTAL.capture(&[65, 146, 212, 295]);
    let revision = session.content_revision();
    for offset in [780, 600] {
        assert_eq!(
            session.append_frame(view(&PORTAL.frame(offset, 180))),
            Ok(ScrollMatchOutcome::NoOverlap)
        );
        assert_eq!(session.content_revision(), revision);
    }
    PORTAL.check(&session, 295, 103);
    // Beyond the last viewport, then cross the old tail by exactly one row.
    for offset in [112, 195, 278, 296, 367] {
        let outcome = session
            .append_frame(view(&PORTAL.frame(offset, 190)))
            .unwrap();
        assert!(
            matches!(outcome, ScrollMatchOutcome::Matched { .. }),
            "{offset}: {outcome:?}"
        );
        PORTAL.check(&session, offset.max(295), 190);
    }
}

#[test]
fn transient_corner_toast_is_replaced_by_clear_overlap_at_the_seam() {
    check_toast(Browser {
        top: 0,
        bottom: H,
        rail: 0,
    });
    check_toast(PORTAL);
}

fn check_toast(browser: Browser) {
    let mut first = browser.frame(0, 0);
    let right = W - browser.rail;
    for y in browser.bottom - 44..browser.bottom {
        let end = y * STRIDE + right * 4;
        first[end - 38 * 4..end].fill(255);
    }
    let mut session = ScrollSession::new(view(&first), 900, false).unwrap();
    for offset in [42, 118, 197] {
        let outcome = session
            .append_frame(view(&browser.frame(offset, 100)))
            .unwrap();
        assert!(
            matches!(outcome, ScrollMatchOutcome::Matched { .. }),
            "{offset}: {outcome:?}"
        );
        browser.check(&session, offset, 100);
    }
}

#[test]
fn spinner_at_rest_does_not_create_a_gap_or_hide_the_next_scroll() {
    let mut session = PORTAL.capture(&[59, 108]);
    for tick in 1..=3 {
        let mut frame = PORTAL.frame(108, tick);
        for y in 142..156 {
            let at = y * STRIDE + 112 * 4;
            frame[at..at + 14 * 4].fill(tick);
        }
        assert_eq!(
            session.append_frame(view(&frame)),
            Ok(ScrollMatchOutcome::Stationary)
        );
        assert_eq!(session.should_auto_stop(), tick == 3);
    }
    assert!(matches!(
        session.append_frame(view(&PORTAL.frame(109, 200))),
        Ok(ScrollMatchOutcome::Matched { shift_px: 1, .. })
    ));
    PORTAL.check(&session, 109, 200);
}

#[test]
fn blinking_caret_cannot_hide_exact_low_contrast_motion() {
    let render = |offset: usize| {
        (0..H)
            .flat_map(|y| {
                (0..W).flat_map(move |x| {
                    if x == 16 && (120..138).contains(&y) && offset % 2 == 1 {
                        return [0, 0, 0, 255];
                    }
                    let n = photo(x, y + offset);
                    let shade = 140 + (x / 7 % 2) as u8 * 72 + n[2] % 3;
                    [shade, shade, shade, 255]
                })
            })
            .collect::<Vec<_>>()
    };
    let mut session = ScrollSession::new(view(&render(0)), 900, false).unwrap();
    for offset in [37, 74, 111, 148] {
        assert!(
            matches!(
                session.append_frame(view(&render(offset))),
                Ok(ScrollMatchOutcome::Matched { shift_px: 37, .. })
            ),
            "offset {offset}, stationary {}",
            session.stationary_streak()
        );
    }
    assert_eq!(session.total_height() as usize, H + 148);
}

#[test]
fn sparse_moving_margin_next_to_a_dense_image_is_not_a_rail_badge() {
    for newly_visible in [false, true] {
        let doc: Vec<_> = (0..H + 96)
            .flat_map(|y| {
                let label = if newly_visible {
                    (H + 4..H + 13).contains(&y)
                } else {
                    y % 133 < 9
                };
                (0..W).flat_map(move |x| {
                    if x >= 90 || ((16..40).contains(&x) && label) {
                        photo(x, y)
                    } else {
                        [246, 246, 246, 255]
                    }
                })
            })
            .collect();
        check_plain(&doc, &[52, 96]);
    }
}

#[test]
fn quiet_similar_page_margins_are_real_rows() {
    let doc: Vec<_> = (0..H + 152)
        .flat_map(|y| {
            (0..W).flat_map(move |x| {
                if !(72..H - 59).contains(&y) {
                    let shade = 234 + ((x ^ y) % 3) as u8;
                    [shade, shade, shade, 255]
                } else {
                    photo(x, y)
                }
            })
        })
        .collect();
    check_plain(&doc, &[32, 94, 152]);
}

fn check_plain(doc: &[u8], offsets: &[usize]) {
    let mut session = ScrollSession::new(view(doc), 900, false).unwrap();
    for &offset in offsets {
        assert!(matches!(
            session.append_frame(view(&doc[offset * STRIDE..])),
            Ok(ScrollMatchOutcome::Matched { .. })
        ));
        assert!(
            session
                .strips()
                .iter()
                .flat_map(|s| &s.pixels_rgba)
                .eq(&doc[..(H + offset) * STRIDE])
        );
    }
}

#[test]
fn ambiguous_texture_under_live_bars_cannot_supply_displacement() {
    let render = |offset, tick| {
        let mut frame = PORTAL.frame(offset, tick);
        for y in PORTAL.top..PORTAL.bottom {
            for x in PORTAL.rail..W - PORTAL.rail {
                frame[y * STRIDE + x * 4..][..4].copy_from_slice(&photo(x, (y + offset) % 31));
            }
        }
        frame
    };
    let mut session = ScrollSession::new(view(&render(0, 0)), 900, false).unwrap();
    for offset in [8, 26, 79] {
        assert_eq!(
            session.append_frame(view(&render(offset, 190))),
            Ok(ScrollMatchOutcome::NoOverlap)
        );
        assert_eq!(session.content_revision(), 0);
    }
}

fn document(height: usize, pixel: impl Fn(usize, usize) -> [u8; 4]) -> Vec<u8> {
    let pixel = &pixel;
    (0..height)
        .flat_map(|y| (0..W).flat_map(move |x| pixel(x, y)))
        .collect()
}

fn assert_page(session: &ScrollSession, expected: &[u8]) {
    assert_eq!(session.total_height() as usize * STRIDE, expected.len());
    let mut rows = session
        .strips()
        .iter()
        .flat_map(|s| s.pixels_rgba.as_chunks::<STRIDE>().0);
    for (y, row) in expected.as_chunks::<STRIDE>().0.iter().enumerate() {
        assert!(rows.next() == Some(row), "incorrect stitched row {y}");
    }
    assert!(rows.next().is_none());
}

#[test]
fn upward_plain_sticky_and_nested_pages_keep_every_pixel_once() {
    const DISTANCE: usize = 6 * 81;
    for (top, bottom, rail) in [(0, H, 0), (TOP, BOTTOM, 0), (TOP, BOTTOM, LEFT)] {
        let render = |offset: usize, extra: usize| {
            document(H + extra, |x, y| {
                if y < top {
                    [20, 40, 60, 255]
                } else if y >= bottom + extra {
                    [180, 200, 220, 255]
                } else if x < rail || x >= W - rail {
                    // A fixed badge belongs only to the original viewport.
                    if x < 28 && (60 + extra..70 + extra).contains(&y) {
                        [250, 90, 20, 255]
                    } else {
                        [x as u8, 100, 80, 255]
                    }
                } else {
                    photo(x, y + offset)
                }
            })
        };
        let mut session =
            ScrollSession::new(view(&render(DISTANCE, 0)), MAX_SCROLL_HEIGHT, false).unwrap();
        for offset in (0..DISTANCE).step_by(81).rev() {
            assert!(matches!(
                session.append_frame(view(&render(offset, 0))),
                Ok(ScrollMatchOutcome::Matched { shift_px: 81, .. })
            ));
            assert_page(&session, &render(offset, DISTANCE - offset));
        }
    }
}

#[test]
fn bidirectional_growth_and_backtracking_are_exact_in_both_orders() {
    let doc = document(H + 600, photo);
    let frame = |y: usize| view(&doc[y * STRIDE..]);
    for offsets in [
        [200, 100, 0, 100, 200, 300, 400, 500, 600],
        [400, 500, 600, 500, 400, 300, 200, 100, 0],
        [400, 500, 600, 450, 320, 200, 90, 1, 0],
    ] {
        let mut session = ScrollSession::new(frame(300), MAX_SCROLL_HEIGHT, false).unwrap();
        let (mut start, mut end) = (300, 300);
        for y in offsets {
            let revision = session.content_revision();
            assert!(matches!(
                session.append_frame(frame(y)),
                Ok(ScrollMatchOutcome::Matched { .. })
            ));
            assert_eq!(
                session.content_revision(),
                revision + u64::from(y < start || y > end)
            );
            start = start.min(y);
            end = end.max(y);
            assert_page(&session, &doc[start * STRIDE..(end + H) * STRIDE]);
        }
    }
}

#[test]
fn upward_jump_rejoins_retained_head_far_from_the_last_view() {
    let doc = document(H + 1200, photo);
    let frame = |y: usize| view(&doc[y * STRIDE..]);
    let mut session = ScrollSession::new(frame(360), MAX_SCROLL_HEIGHT, false).unwrap();
    for y in (500..=1200).step_by(140) {
        session.append_frame(frame(y)).unwrap();
    }
    let revision = session.content_revision();
    // Only the second head anchor overlaps this interior view.
    assert!(matches!(
        session.append_frame(frame(700)),
        Ok(ScrollMatchOutcome::Matched { .. })
    ));
    assert_eq!(session.position(), 340);
    assert_eq!(
        session.append_frame(frame(70)),
        Ok(ScrollMatchOutcome::NoOverlap)
    );
    assert_eq!(session.content_revision(), revision);
    assert_eq!(session.position(), 340);
    assert_page(&session, &doc[360 * STRIDE..]);
    for y in [160, 80, 0] {
        assert!(matches!(
            session.append_frame(frame(y)),
            Ok(ScrollMatchOutcome::Matched { .. })
        ));
        assert_page(&session, &doc[y * STRIDE..]);
    }
}

#[test]
fn upward_header_refreshes_on_return_and_at_rest_without_growing() {
    let mut session = ScrollSession::new(view(&PORTAL.frame(60, 0)), 1000, false).unwrap();
    for (offset, tick) in [(0, 1), (45, 2), (0, 3), (0, 4)] {
        let before = session.head_revision();
        let frame = PORTAL.frame(offset, tick);
        let result = session.append_frame(view(&frame)).unwrap();
        assert_ne!(result, ScrollMatchOutcome::NoOverlap);
        assert_eq!(session.total_height(), H as u32 + 60);
        assert_eq!(session.head_revision() > before, offset == 0);
        assert!(session.last_growth_at_head());
        if offset == 0 {
            let header = PORTAL.top * STRIDE;
            assert!(session.strips()[0].pixels_rgba[..header] == frame[..header]);
        }
    }
}

#[test]
fn upward_limit_is_atomic_and_crop_tracks_the_original_rows() {
    let doc = document(H + 130, photo);
    let frame = |y: usize| view(&doc[y * STRIDE..]);
    let mut session = ScrollSession::new(frame(130), H as u32 + 120, false).unwrap();
    session.crop_vertical(20, 140).unwrap();
    session.append_frame(frame(50)).unwrap();
    assert_eq!(session.output_rows(), 100..220);
    session.append_frame(frame(80)).unwrap();
    assert_eq!(session.position(), 30);
    let revision = session.content_revision();
    assert_eq!(
        session.append_frame(frame(0)),
        Err(bs_core::ScrollError::Limit)
    );
    assert_eq!(session.content_revision(), revision);
    assert_eq!(session.position(), 30);
    assert_eq!(session.output_rows(), 100..220);
    assert_page(&session, &doc[50 * STRIDE..]);
    session.append_frame(frame(10)).unwrap();
    assert!(session.at_limit());
    assert_page(&session, &doc[10 * STRIDE..]);
    assert_eq!(session.output_rows(), 140..260);
    session.crop_vertical(0, 50).unwrap();
    assert_eq!(session.output_rows(), 0..50);
}

#[test]
fn restored_low_contrast_rows_expose_a_reverse_periodic_match() {
    let doc = document(H + 16, |x, y| {
        let row = y % 260;
        let n = photo(x, row);
        if row < 32 {
            let v = 100 + (x / 5 % 2) as u8 * 50 + n[2] % 3;
            [v, v, v, 255]
        } else {
            n
        }
    });
    let mut session = ScrollSession::new(view(&doc), 900, false).unwrap();
    // Both +16 and -244 agree byte for byte. The reverse overlap needs the quiet rows.
    assert_eq!(
        session.append_frame(view(&doc[16 * STRIDE..])),
        Ok(ScrollMatchOutcome::NoOverlap)
    );
    assert_eq!(session.content_revision(), 0);
    assert_eq!(session.total_height() as usize, H);
}

#[test]
fn recovery_prefers_a_verified_rollback_over_a_repeated_head() {
    let doc: Vec<_> = (0..500)
        .flat_map(|y| (0..80).flat_map(move |x| photo(x, if y < 40 { y + 160 } else { y })))
        .collect();
    let frame = |y: usize| FrameView::rgba(80, 100, &doc[y * 320..]);
    let mut session = ScrollSession::new(frame(0), 900, false).unwrap();
    for y in (50..=400).step_by(50) {
        session.append_frame(frame(y)).unwrap();
        assert_eq!(session.position(), y as u32);
    }
    let revision = session.content_revision();
    session.append_frame(frame(100)).unwrap();
    assert_eq!((session.total_height(), session.position()), (500, 100));
    assert_eq!(session.content_revision(), revision);
    assert!(
        session
            .strips()
            .iter()
            .flat_map(|s| &s.pixels_rgba)
            .eq(&doc)
    );
}

#[test]
fn recovery_rejects_competing_anchors_without_a_retained_winner() {
    let doc: Vec<_> = (0..500)
        .flat_map(|y| (0..80).flat_map(move |x| photo(x, y)))
        .collect();
    let frame = |y: usize| FrameView::rgba(80, 100, &doc[y * 320..]);
    let mut session = ScrollSession::new(frame(0), 900, false).unwrap();
    for y in (50..=400).step_by(50).chain([350, 300, 250, 200]) {
        session.append_frame(frame(y)).unwrap();
    }
    let mut jump = doc[460 * 320..].to_vec();
    jump.extend_from_slice(&doc[130 * 320..150 * 320]);
    jump.extend_from_slice(&doc[..40 * 320]);
    let revision = session.content_revision();
    assert_eq!(
        session.append_frame(FrameView::rgba(80, 100, &jump)),
        Ok(ScrollMatchOutcome::NoOverlap)
    );
    assert_eq!((session.total_height(), session.position()), (500, 200));
    assert_eq!(session.content_revision(), revision);
}

#[test]
fn historical_stationary_matches_are_not_a_stationary_streak() {
    let doc: Vec<_> = (0..500)
        .flat_map(|y| {
            (0..80).flat_map(move |x| {
                if (75..100).contains(&y) {
                    [255; 4]
                } else {
                    photo(x, y)
                }
            })
        })
        .collect();
    let frame = |y: usize| FrameView::rgba(80, 100, &doc[y * 320..]);
    let mut session = ScrollSession::new(frame(0), 900, false).unwrap();
    for y in (50..=400).step_by(50).chain([0, 75, 0]) {
        session.append_frame(frame(y)).unwrap();
        assert_eq!(session.position(), y as u32);
        assert_eq!(session.stationary_streak(), 0);
        assert!(!session.should_auto_stop());
    }
    for count in 1..=3 {
        session.append_frame(frame(0)).unwrap();
        assert_eq!(session.stationary_streak(), count);
        assert_eq!(session.should_auto_stop(), count == 3);
    }
}

#[test]
fn upward_wide_image_entering_at_the_top_survives_sidebar_masking() {
    for gap in [None, Some(274), Some(302)] {
        check_upward_wide_image(gap);
    }
}

fn check_upward_wide_image(gap: Option<usize>) {
    let doc = document(H + 280, |x, y| {
        if Some(x) == gap && y == 149 {
            return [46, 46, 46, 255];
        }
        if (LEFT..274).contains(&x) || ((274..RIGHT).contains(&x) && (90..150).contains(&y)) {
            photo(x, y)
        } else {
            [46, 46, 46, 255]
        }
    });
    let frame = |y: usize| view(&doc[y * STRIDE..]);
    for offsets in [&[200, 0][..], &[200, 150, 149, 90, 0]] {
        let mut session = ScrollSession::new(frame(280), 900, false).unwrap();
        for &y in offsets {
            assert!(matches!(
                session.append_frame(frame(y)),
                Ok(ScrollMatchOutcome::Matched { .. })
            ));
            assert_page(&session, &doc[y * STRIDE..]);
            assert_eq!(
                session.active_viewport().unwrap().right(),
                if y < 150 { RIGHT as i32 } else { 274 }
            );
        }
    }
}

#[test]
fn periodic_body_cannot_discard_a_moving_right_column_as_a_scrollbar() {
    for mark in [56, 80] {
        check_periodic_right_column(mark);
    }
}

fn check_periodic_right_column(mark: usize) {
    let render = |offset: usize| {
        (0..100)
            .flat_map(|y| {
                (0..320).flat_map(move |x| {
                    let row = offset + y;
                    if x >= 304 {
                        if (mark..mark + 5).contains(&row) {
                            [64, 64, 64, 255]
                        } else {
                            [220, 220, 220, 255]
                        }
                    } else if offset == 70 && (10..40).contains(&x) && (10..15).contains(&y) {
                        [255; 4]
                    } else {
                        photo(x, if row < 50 { row + 200 } else { row % 80 })
                    }
                })
            })
            .collect::<Vec<_>>()
    };
    let frame = |pixels| FrameView::rgba(320, 100, pixels);
    let first = render(0);
    let second = render(50);
    let third = render(70);
    let mut session = ScrollSession::new(frame(&first), 900, false).unwrap();
    session.append_frame(frame(&second)).unwrap();
    assert_eq!((session.position(), session.total_height()), (50, 150));
    assert_eq!(
        session.append_frame(frame(&third)),
        Ok(ScrollMatchOutcome::NoOverlap)
    );
    assert_eq!((session.position(), session.total_height()), (50, 150));
}

#[test]
fn upward_corner_toast_is_replaced_by_clear_overlap() {
    for browser in [
        Browser {
            top: 0,
            bottom: H,
            rail: 0,
        },
        PORTAL,
    ] {
        let mut first = browser.frame(42, 0);
        let right = W - browser.rail;
        for y in browser.top..browser.top + 44 {
            let end = y * STRIDE + right * 4;
            first[end - 38 * 4..end].fill(255);
        }
        let mut session = ScrollSession::new(view(&first), 900, false).unwrap();
        let next = browser.frame(0, 0);
        assert!(matches!(
            session.append_frame(view(&next)),
            Ok(ScrollMatchOutcome::Matched { shift_px: 42, .. })
        ));
        let rows = session
            .strips()
            .iter()
            .flat_map(|s| s.pixels_rgba.as_chunks::<STRIDE>().0);
        assert_eq!(session.total_height(), H as u32 + 42);
        for (y, row) in rows
            .enumerate()
            .skip(browser.top)
            .take(browser.bottom + 42 - browser.top)
        {
            for x in browser.rail..right {
                assert_eq!(row[x * 4..x * 4 + 4], photo(x, y), "({x}, {y})");
            }
        }
    }
}

#[test]
fn upward_overlap_keeps_committed_pixels_under_a_new_overlay() {
    let doc = document(H + 32, photo);
    for left in [148, 304] {
        let mut next = doc[..H * STRIDE].to_vec();
        for y in 100..138 {
            let i = y * STRIDE + left * 4;
            next[i..i + 32 * 4].fill(255);
        }
        let mut session = ScrollSession::new(view(&doc[32 * STRIDE..]), 900, false).unwrap();
        assert!(matches!(
            session.append_frame(view(&next)),
            Ok(ScrollMatchOutcome::Matched { shift_px: 32, .. })
        ));
        assert_page(&session, &doc);
    }
}

#[test]
fn new_overlay_does_not_replace_clean_committed_pixels() {
    let doc = document(H + 32, photo);
    for left in [148, 304] {
        let mut next = doc[32 * STRIDE..].to_vec();
        for y in 200..238 {
            let i = y * STRIDE + left * 4;
            next[i..i + 32 * 4].fill(255);
        }
        let mut session = ScrollSession::new(view(&doc), 900, false).unwrap();
        assert!(matches!(
            session.append_frame(view(&next)),
            Ok(ScrollMatchOutcome::Matched { shift_px: 32, .. })
        ));
        assert!(
            session
                .strips()
                .iter()
                .flat_map(|s| &s.pixels_rgba)
                .eq(&doc),
            "new overlay at x={left}"
        );
    }
}

#[test]
fn new_corner_overlay_does_not_replace_a_committed_blank_margin() {
    let doc = document(H + 32, |x, y| {
        if x >= 322 && (232..270).contains(&y) {
            [255; 4]
        } else {
            photo(x, y)
        }
    });
    let mut next = doc[32 * STRIDE..].to_vec();
    for y in 200..238 {
        let i = y * STRIDE + 322 * 4;
        next[i..i + 8 * 4]
            .as_chunks_mut::<4>()
            .0
            .fill([0, 0, 0, 255]);
    }
    let mut session = ScrollSession::new(view(&doc), 900, false).unwrap();
    assert!(matches!(
        session.append_frame(view(&next)),
        Ok(ScrollMatchOutcome::Matched { shift_px: 32, .. })
    ));
    assert!(
        session
            .strips()
            .iter()
            .flat_map(|s| &s.pixels_rgba)
            .eq(&doc)
    );
}

#[test]
fn narrow_bottom_motion_survives_edge_noise_and_rollback() {
    for width in [40, 16] {
        let doc = document(H + 82, |x, y| {
            if y < 230 || (160..160 + width).contains(&x) {
                photo(x, y)
            } else {
                [255; 4]
            }
        });
        let mut session = ScrollSession::new(view(&doc), 900, false).unwrap();
        for (i, offset) in [32, 82, 32].into_iter().enumerate() {
            let mut frame = doc[offset * STRIDE..][..H * STRIDE].to_vec();
            if i == 0 {
                frame[204 * STRIDE..][..3].fill(0);
            }
            let outcome = session.append_frame(view(&frame)).unwrap();
            assert!(
                matches!(outcome, ScrollMatchOutcome::Matched { .. }),
                "{offset}: {outcome:?}"
            );
            assert_eq!(
                session.active_viewport(),
                Some(IntRect::new(0, 0, W as _, H as _))
            );
        }
        assert_eq!(session.total_height() as usize, H + 82);
        assert!(
            session
                .strips()
                .iter()
                .flat_map(|s| &s.pixels_rgba)
                .eq(&doc)
        );
    }
}

#[test]
fn monochrome_margin_entering_a_blank_gutter_survives() {
    for alternating in [true, false] {
        let doc = document(H + 96, |x, y| {
            if x >= 90 {
                photo(x, y)
            } else if (16..40).contains(&x)
                && (274..283).contains(&y)
                && (x / 4 + if alternating { y } else { 0 }) % 2 == 0
            {
                [0, 0, 0, 255]
            } else {
                [255; 4]
            }
        });
        check_plain(&doc, &[52, 96]);
    }
}

#[test]
fn small_moving_block_with_color_drift_beats_indicator_fallback() {
    let doc = document(H + 75, |x, y| {
        if y < 60 || ((120..178).contains(&x) && (170..198).contains(&y)) {
            photo(x, y)
        } else if x / 5 % 2 == 0 {
            [200, 200, 200, 255]
        } else {
            [255; 4]
        }
    });
    let mut session = ScrollSession::new(view(&doc), 900, false).unwrap();
    let initial = session.append_frame(view(&doc[60 * STRIDE..])).unwrap();
    assert!(
        matches!(initial, ScrollMatchOutcome::Matched { shift_px: 60, .. }),
        "{initial:?}"
    );
    for step in 1..=3 {
        let offset = 60 + step * 5;
        let mut frame = doc[offset * STRIDE..][..H * STRIDE].to_vec();
        frame[(182 - offset) * STRIDE + 150 * 4] ^= step as u8;
        let outcome = session.append_frame(view(&frame)).unwrap();
        assert!(
            matches!(outcome, ScrollMatchOutcome::Matched { shift_px: 5, .. }),
            "step {step}: {outcome:?}"
        );
        assert_eq!(session.stationary_streak(), 0);
    }
    assert_eq!(session.total_height() as usize, H + 75);
}

const SHORT: usize = 80;

fn animated(offset: usize, height: usize, blend: u16, period: Option<usize>) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(height * STRIDE);
    for row in offset..offset + height {
        let y = period.map_or(row, |p| row % p);
        for x in 0..W {
            // A fractional vertical translation blends two neighbouring scanlines.
            // The last pixel identifies the original row independently of the matcher.
            let a = photo(x, y);
            let b = photo(x, period.map_or(y + 1, |p| (y + 1) % p));
            if x == W - 1 {
                pixels.extend_from_slice(&[y as u8, (y >> 8) as u8, 0, 255]);
            } else {
                for c in 0..4 {
                    pixels.push(
                        ((u16::from(a[c]) * (100 - blend) + u16::from(b[c]) * blend + 50) / 100)
                            as u8,
                    );
                }
            }
        }
    }
    pixels
}

fn check_animated(height: usize, offsets: &[(usize, u16, bool)]) {
    let initial = animated(0, height, 0, None);
    let mut session = ScrollSession::new(
        FrameView::rgba(W as _, height as _, &initial),
        MAX_SCROLL_HEIGHT,
        false,
    )
    .unwrap();
    let mut end = height;
    for &(offset, blend, connected) in offsets {
        let pixels = animated(offset, height, blend, None);
        let result = session
            .append_frame(FrameView::rgba(W as _, height as _, &pixels))
            .unwrap();
        assert_eq!(
            result != ScrollMatchOutcome::NoOverlap,
            connected,
            "offset={offset}, blend={blend}: {result:?}"
        );
        if connected {
            end = end.max(offset + height);
        }
        assert_eq!(session.total_height() as usize, end);
        let rows = session
            .strips()
            .iter()
            .flat_map(|s| s.pixels_rgba.as_chunks::<STRIDE>().0)
            .map(|line| usize::from(u16::from_le_bytes([line[STRIDE - 4], line[STRIDE - 3]])));
        assert!(rows.eq(0..end), "lost or duplicated rows at {offset}");
    }
}

#[test]
fn short_smooth_scroll_keeps_large_notches_connected() {
    check_animated(
        SHORT,
        &[
            (48, 6, true),
            (108, 0, true),
            (167, 9, true),
            (222, 0, true),
        ],
    );
    check_animated(160, &[(120, 20, true), (221, 0, true), (338, 17, true)]);
}

#[test]
fn smooth_rollback_rejoins_without_losing_committed_rows() {
    check_animated(
        SHORT,
        &[
            (48, 4, true),
            (102, 0, true),
            (235, 8, false),
            (190, 0, false),
            (162, 9, true),
            (128, 0, true),
            (83, 5, true),
            (140, 0, true),
            (200, 8, true),
        ],
    );
}

#[test]
fn jitter_cannot_connect_repeated_or_unrelated_frames() {
    for (period, offset) in [(Some(12), 53), (Some(37), 57), (None, 120), (None, 257)] {
        let mut session = ScrollSession::new(
            FrameView::rgba(W as _, SHORT as _, &animated(0, SHORT, 0, period)),
            MAX_SCROLL_HEIGHT,
            false,
        )
        .unwrap();
        let next = animated(offset, SHORT, 8, period);
        assert_eq!(
            session
                .append_frame(FrameView::rgba(W as _, SHORT as _, &next))
                .unwrap(),
            ScrollMatchOutcome::NoOverlap
        );
        assert_eq!(session.total_height(), SHORT as u32);
    }
}

#[test]
fn a_fractional_match_cannot_ignore_a_conflicting_boundary_row() {
    let first = animated(0, 160, 0, None);
    let mut next = animated(120, 160, 20, None);
    let row = (160 - 120 - 1) * STRIDE;
    for pixel in next[row..row + STRIDE].as_chunks_mut::<4>().0 {
        *pixel = [0, 0, 0, 255];
    }
    assert_eq!(
        bs_core::ScrollMatcher::match_frames(
            FrameView::rgba(W as _, 160, &first),
            FrameView::rgba(W as _, 160, &next)
        ),
        ScrollMatchOutcome::NoOverlap
    );
}

#[test]
fn short_overlap_rejects_periodic_rollback_with_a_plausible_reverse_blend() {
    let frame = |offset: usize, blend: u16| {
        let mut pixels = Vec::with_capacity(SHORT * STRIDE);
        for row in offset..offset + SHORT {
            for x in 0..W {
                let color = |row: usize| {
                    let y = row % 70;
                    let n = photo(x, y);
                    if (11..55).contains(&y) {
                        n
                    } else {
                        [104 + n[0] / 5, 104 + n[1] / 5, 104 + n[2] / 5, 255]
                    }
                };
                let a = color(row);
                let b = color(row + 1);
                for c in 0..4 {
                    pixels.push(
                        ((u16::from(a[c]) * (100 - blend) + u16::from(b[c]) * blend + 50) / 100)
                            as u8,
                    );
                }
            }
        }
        pixels
    };
    let a = frame(70, 0);
    let b = frame(60, 8);
    let mut session = ScrollSession::new(
        FrameView::rgba(W as _, SHORT as _, &a),
        MAX_SCROLL_HEIGHT,
        false,
    )
    .unwrap();
    assert_eq!(
        session
            .append_frame(FrameView::rgba(W as _, SHORT as _, &b))
            .unwrap(),
        ScrollMatchOutcome::NoOverlap
    );
    assert_eq!(session.total_height(), SHORT as u32);
    assert!(session.strips().iter().flat_map(|s| &s.pixels_rgba).eq(&a));
}

#[test]
fn short_overlap_rejects_one_blackened_row_despite_low_average_error() {
    let first = animated(0, SHORT, 0, None);
    let mut next = animated(60, SHORT, 1, None);
    for pixel in next[19 * STRIDE..20 * STRIDE].as_chunks_mut::<4>().0 {
        *pixel = [0, 0, 0, 255];
    }
    assert_eq!(
        bs_core::ScrollMatcher::match_frames(
            FrameView::rgba(W as _, SHORT as _, &first),
            FrameView::rgba(W as _, SHORT as _, &next)
        ),
        ScrollMatchOutcome::NoOverlap
    );
}

#[test]
fn fractional_overlap_checks_real_preceding_row_outside_overlap() {
    let first = animated(0, 160, 0, None);
    let mut next = animated(119, 160, 80, None);
    let match_next = |pixels: &[u8]| {
        bs_core::ScrollMatcher::match_frames(
            FrameView::rgba(W as _, 160, &first),
            FrameView::rgba(W as _, 160, pixels),
        )
    };
    assert!(matches!(
        match_next(&next),
        ScrollMatchOutcome::Matched { shift_px: 120, .. }
    ));
    for (p, q) in first[120 * STRIDE..121 * STRIDE]
        .as_chunks::<4>()
        .0
        .iter()
        .zip(next[..STRIDE].as_chunks_mut::<4>().0)
    {
        for c in 0..3 {
            q[c] = ((u16::from(p[c]) * 80 + 50) / 100) as u8;
        }
    }
    assert_eq!(match_next(&next), ScrollMatchOutcome::NoOverlap);
}

#[test]
fn exact_short_overlap_cannot_hide_a_near_exact_reverse_match() {
    let first = animated(0, SHORT, 0, Some(70));
    let mut next = animated(60, SHORT, 0, Some(70));
    // Outside the exact +60 overlap, but inside the longer -10 rollback.
    for pixel in next[30 * STRIDE..31 * STRIDE].as_chunks_mut::<4>().0 {
        for value in &mut pixel[..3] {
            *value = value.saturating_add(1);
        }
    }
    assert_eq!(
        bs_core::ScrollMatcher::match_frames(
            FrameView::rgba(W as _, SHORT as _, &first),
            FrameView::rgba(W as _, SHORT as _, &next),
        ),
        ScrollMatchOutcome::NoOverlap,
    );
}

// The document, chrome and animations are prepared outside the timed region.
struct BenchPage {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl BenchPage {
    fn new(width: usize, height: usize) -> Self {
        let pixels = (0..height * 11)
            .flat_map(|y| {
                (0..width).flat_map(move |x| {
                    let p = photo(x, y);
                    if x >= width * 4 / 5 || y % 220 < 93 || x % 360 < 68 {
                        p
                    } else if y % 19 < 13 && x % 10 < 7 && p[1] > 100 {
                        [32, 53, 74, 255]
                    } else {
                        [247, 248, 249, 255]
                    }
                })
            })
            .collect();
        Self {
            width,
            height,
            pixels,
        }
    }

    fn frame(&self, offset: usize, tick: u8, caret: bool) -> Vec<u8> {
        let (w, h) = (self.width, self.height);
        let mut pixels = Vec::with_capacity(w * h * 4);
        let right = w * 4 / 5;
        for y in 0..h {
            let fixed = y < 54 || y >= h - 36;
            let start = (if fixed { 10 * h + y } else { offset + y }) * w * 4;
            pixels.extend_from_slice(&self.pixels[start..start + right * 4]);
            pixels.extend_from_slice(&self.pixels[(y * w + right) * 4..(y + 1) * w * 4]);
            let row = pixels[y * w * 4..].as_chunks_mut::<4>().0;
            if (117..151).contains(&y) {
                row[right + 52..right + 138].fill([tick, 80, 160, 255]);
            }
            if (h - 78..h - 54).contains(&y) {
                row[right - 54..right - 6].fill([tick / 2, 90, 50, 255]);
            }
            if caret && (305..323).contains(&y) {
                row[w / 2] = [0, 0, 0, 255];
            }
        }
        pixels
    }

    fn view<'a>(&self, pixels: &'a [u8]) -> FrameView<'a> {
        FrameView::rgba(self.width as _, self.height as _, pixels)
    }

    fn measure(&self, label: &str, offsets: &[usize], rounds: usize, jump: bool) {
        let mut timings = Vec::new();
        let mut ok = 0;
        let origin = offsets[0];
        let low = *offsets.iter().min().unwrap();
        let mut session = ScrollSession::new(
            self.view(&self.frame(origin, 0, false)),
            MAX_SCROLL_HEIGHT,
            false,
        )
        .unwrap();
        for round in 0..rounds {
            if !jump && round > 0 {
                session = ScrollSession::new(
                    self.view(&self.frame(origin, 0, false)),
                    MAX_SCROLL_HEIGHT,
                    false,
                )
                .unwrap();
            }
            for (i, &offset) in offsets.iter().enumerate().skip(1) {
                let pixels = self.frame(offset, (i + round) as u8, false);
                let frame = self.view(&pixels);
                let start = std::time::Instant::now();
                let result = session.append_frame(frame).unwrap();
                let elapsed = start.elapsed();
                if !jump {
                    timings.push(elapsed);
                    ok += usize::from(
                        matches!(result, ScrollMatchOutcome::Matched { shift_px, .. }
                            if shift_px as usize == offset.abs_diff(offsets[i - 1]))
                            && session.position() as usize == offset - origin.min(offset)
                            && session.total_height() as usize
                                == self.height + origin.abs_diff(offset),
                    );
                }
            }
            if jump {
                break;
            }
        }
        if jump {
            let end = *offsets.last().unwrap();
            assert_eq!(
                session.total_height() as usize,
                self.height + origin.abs_diff(end)
            );
            let target = if end > origin {
                end - self.height * 5
            } else {
                end + self.height * 5
            };
            for i in 0..rounds {
                let pixels = self.frame(target, i as u8, false);
                let frame = self.view(&pixels);
                let start = std::time::Instant::now();
                let result = session.append_frame(frame).unwrap();
                timings.push(start.elapsed());
                ok += usize::from(
                    result != ScrollMatchOutcome::NoOverlap
                        && session.position() as usize == target - low
                        && session.total_height() as usize == self.height + origin.abs_diff(end),
                );
                session
                    .append_frame(self.view(&self.frame(end, 0, false)))
                    .unwrap();
                assert_eq!(session.position() as usize, end - low);
            }
        }
        assert_eq!(
            ok,
            timings.len(),
            "{label} incorrect displacement or extent"
        );
        self.report(label, timings, ok);
    }

    fn report(&self, label: &str, mut timings: Vec<std::time::Duration>, ok: usize) {
        timings.sort_unstable();
        let ms = |p: usize| timings[(timings.len() * p).div_ceil(100) - 1].as_secs_f64() * 1000.;
        println!(
            "{}x{} {label:14} {ok}/{} {:.4} {:.4} {:.4} ms",
            self.width,
            self.height,
            timings.len(),
            ms(50),
            ms(95),
            ms(99)
        );
    }

    // Alternating fractional phases and a four-level brightness shift defeat
    // exact row hashes even on the white space between lines of text.
    fn subpixel(&self, offset: usize, phase: usize, video: bool) -> Vec<u8> {
        let (w, h) = (self.width, self.height);
        let source = &self.pixels[offset * w * 4..];
        let mut pixels = source[..w * h * 4].to_vec();
        let blend = 2 + (phase % 2) as u16;
        for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i % w, i / w);
            if video && (w / 3..2 * w / 3).contains(&x) && (h / 3..2 * h / 3).contains(&y) {
                *pixel = photo(x, y + phase * 37);
                continue;
            }
            for (c, v) in pixel[..3].iter_mut().enumerate() {
                let next = source[(i + w) * 4 + c];
                *v = ((u16::from(*v) * (24 - blend) + u16::from(next) * blend) / 24) as u8;
                if phase % 2 == 1 {
                    *v = v.saturating_sub(4);
                }
            }
        }
        pixels
    }
}

#[test]
fn a_new_blank_half_below_repeating_detail_is_still_motion() {
    let first: Vec<_> = (0..400)
        .flat_map(|y| (0..480).flat_map(move |x| photo(x, y % 200)))
        .collect();
    let mut next = first.clone();
    for p in next.as_chunks_mut::<4>().0.iter_mut().take(480 * 200) {
        for c in &mut p[..3] {
            *c = c.saturating_sub(4);
        }
    }
    next[480 * 200 * 4..].fill(255);
    let mut session =
        ScrollSession::new(FrameView::rgba(480, 400, &first), MAX_SCROLL_HEIGHT, false).unwrap();
    let result = session
        .append_frame(FrameView::rgba(480, 400, &next))
        .unwrap();
    assert!(
        matches!(result, ScrollMatchOutcome::Matched { shift_px: 200, .. }),
        "{result:?}"
    );
    assert_eq!(session.total_height(), 600);
}

#[test]
fn coarse_search_keeps_offsets_visible_only_in_outer_cell_edges() {
    // Five 96-pixel bands within the comparison span. Every row has
    // the same average brightness, but each pair has a distinct edge.
    let frame = |offset: usize, dim: u8, period: usize| {
        (0..400)
            .flat_map(|y| {
                (0..514usize).flat_map(move |x| {
                    let level = if (32..64).contains(&(x.saturating_sub(8) % 96)) {
                        128
                    } else if (photo(x / 2, (y + offset) % period)[1] < 128) == x.is_multiple_of(2)
                    {
                        64
                    } else {
                        192
                    };
                    let v = level - dim;
                    [v, v, v, 255]
                })
            })
            .collect::<Vec<_>>()
    };
    for period in [600, 200] {
        let a = frame(0, 0, period);
        let b = frame(137, 4, period);
        for (prev, next, expected) in [(&a, &b, 137), (&b, &a, -137)] {
            let outcome = bs_core::ScrollMatcher::match_frames(
                FrameView::rgba(514, 400, prev),
                FrameView::rgba(514, 400, next),
            );
            if period == 200 {
                assert_eq!(outcome, ScrollMatchOutcome::NoOverlap);
            } else {
                assert!(
                    matches!(outcome, ScrollMatchOutcome::Matched {shift_px:137,seam_in_prev,seam_in_next,..}
                    if seam_in_prev as i32 - seam_in_next as i32 == expected),
                    "{outcome:?}"
                );
            }
        }
    }
}

#[test]
fn subpixel_animation_keeps_the_last_accepted_scroll_reference() {
    let page = BenchPage::new(480, 400);
    let initial = page.subpixel(0, 0, false);
    let mut session = ScrollSession::new(page.view(&initial), MAX_SCROLL_HEIGHT, false).unwrap();
    for (y, phase, video) in [
        (243, 1, false),
        (520, 2, false),
        (520, 3, true),
        (801, 3, false),
    ] {
        let frame = page.subpixel(y, phase, video);
        let outcome = session.append_frame(page.view(&frame)).unwrap();
        assert_eq!(outcome == ScrollMatchOutcome::Stationary, video);
        assert_eq!(session.position() as usize, y);
        assert_eq!(session.total_height() as usize, 400 + y);
    }
}

#[test]
#[ignore = "release subpixel append_frame latency, run alone with --nocapture"]
fn subpixel_flick_latency() {
    let mut failures = 0;
    for (w, h) in [(1200, 900), (1920, 1080)] {
        let page = BenchPage::new(w, h);
        for label in ["down", "up", "video"] {
            let mut timings = Vec::new();
            let mut ok = 0;
            let video = label == "video";
            for round in 0..10 {
                let start = if label == "up" { 8 * h } else { 0 };
                let mut y = start;
                let initial = page.subpixel(y, 0, false);
                let mut session =
                    ScrollSession::new(page.view(&initial), MAX_SCROLL_HEIGHT, false).unwrap();
                if video {
                    // Establish history before the stationary animation.
                    for i in 1..=3 {
                        y += h / 2;
                        session
                            .append_frame(page.view(&page.subpixel(y, i, false)))
                            .unwrap();
                    }
                }
                for i in 0..10 {
                    let step = h * [50, 61, 69, 75][i % 4] / 100;
                    let prev = y;
                    y = match label {
                        "up" => y - step,
                        "down" => y + step,
                        _ => y,
                    };
                    let phase = if video { 2 * (round * 10 + i) } else { i + 1 };
                    let pixels = page.subpixel(y, phase, video);
                    let frame = page.view(&pixels);
                    let now = std::time::Instant::now();
                    let result = session.append_frame(frame).unwrap();
                    timings.push(now.elapsed());
                    let correct = match result {
                        ScrollMatchOutcome::Matched {
                            seam_in_prev,
                            seam_in_next,
                            ..
                        } => {
                            !video
                                && seam_in_prev as isize - seam_in_next as isize
                                    == y as isize - prev as isize
                        }
                        ScrollMatchOutcome::Stationary => video,
                        ScrollMatchOutcome::NoOverlap => false,
                    };
                    ok += usize::from(
                        correct
                            && session.position() as usize == y.saturating_sub(start)
                            && session.total_height() as usize == h + y.abs_diff(start),
                    );
                }
            }
            failures += timings.len() - ok;
            page.report(label, timings, ok);
        }
    }
    assert_eq!(failures, 0, "wrong displacement, position or extent");
}

#[test]
#[ignore = "release append_frame latency, run alone with --nocapture"]
fn browser_append_latency() {
    for (w, h) in [(1200, 900), (1920, 1080)] {
        let page = BenchPage::new(w, h);
        for (name, up) in [("down", false), ("up", true)] {
            for (speed, steps) in [("steady", [10, 15, 20, 25]), ("fast", [50, 60, 70, 75])] {
                let mut offsets = vec![if up { 9 * h } else { 0 }];
                for pct in steps.into_iter().cycle().take(10) {
                    let last = *offsets.last().unwrap();
                    let step = h * pct / 100;
                    offsets.push(if up { last - step } else { last + step });
                }
                page.measure(&format!("{name}-{speed}"), &offsets, 10, false);
            }
            let offsets: Vec<_> = (0..=15)
                .map(|i| if up { i * h / 2 } else { (15 - i) * h / 2 })
                .collect();
            page.measure(&format!("{name}-jump"), &offsets, 100, true);
        }
        let mut session = ScrollSession::new(
            page.view(&page.frame(0, 0, false)),
            MAX_SCROLL_HEIGHT,
            false,
        )
        .unwrap();
        session
            .append_frame(page.view(&page.frame(h / 4, 0, false)))
            .unwrap();
        let mut timings = Vec::new();
        let mut ok = 0;
        for i in 0..100 {
            let pixels = page.frame(h / 4, i % 3, i % 3 == 2);
            let frame = page.view(&pixels);
            let start = std::time::Instant::now();
            let result = session.append_frame(frame).unwrap();
            timings.push(start.elapsed());
            ok += usize::from(
                result == ScrollMatchOutcome::Stationary
                    && session.position() as usize == h / 4
                    && session.total_height() as usize == h + h / 4,
            );
        }
        assert_eq!(ok, timings.len(), "idle frame changed position or extent");
        page.report("idle", timings, ok);
    }
}

#[test]
fn cross_the_entire_page_then_grow_the_other_end_in_both_directions() {
    let pixels = document(16 * H, photo);
    let frame = |y: usize| view(&pixels[y * STRIDE..]);
    for flick in [false, true] {
        let mut s = ScrollSession::new(frame(5 * H), MAX_SCROLL_HEIGHT, false).unwrap();
        let (mut low, mut high) = (5 * H, 5 * H);
        let mut visit = |y: usize| {
            let result = s.append_frame(frame(y)).unwrap();
            assert_ne!(result, ScrollMatchOutcome::NoOverlap, "origin {y}");
            low = low.min(y);
            high = high.max(y);
            assert_eq!(s.position() as usize, y - low);
            assert_eq!(s.stationary_streak(), 0);
            assert_page(&s, &pixels[low * STRIDE..(high + H) * STRIDE]);
        };
        let step = if flick { H / 2 } else { H / 10 };
        for y in (2 * H..5 * H).step_by(step).rev() {
            visit(y);
        }
        if flick {
            for y in [7 * H / 2, 5 * H] {
                visit(y);
            }
        } else {
            for y in (2 * H + step..=5 * H).step_by(step) {
                visit(y);
            }
        }
        for y in (5 * H + step..=7 * H).step_by(step) {
            visit(y);
        }
        if flick {
            for y in [3 * H, 2 * H] {
                visit(y);
            }
        } else {
            for y in (2 * H..7 * H).step_by(step).rev() {
                visit(y);
            }
        }
        visit(2 * H - H / 2);
        assert!(s.last_growth_at_head());
    }
}

#[test]
fn jump_to_unseen_interior_origins_and_extend_past_the_original_top() {
    let pixels = document(16 * H, photo);
    let frame = |y: usize| view(&pixels[y * STRIDE..]);
    let mut s = ScrollSession::new(frame(H), MAX_SCROLL_HEIGHT, false).unwrap();
    for i in 1..=8 {
        s.append_frame(frame(H + i * H / 2)).unwrap();
    }
    for i in (1..=5).rev() {
        let y = i * H / 2;
        assert_ne!(
            s.append_frame(frame(y)).unwrap(),
            ScrollMatchOutcome::NoOverlap
        );
        assert_eq!(s.position() as usize, y.saturating_sub(H));
    }
    assert_page(&s, &pixels[H / 2 * STRIDE..6 * H * STRIDE]);
    s.crop_vertical(10, 300).unwrap();
    for i in 1..=18 {
        s.append_frame(frame(5 * H + i * H / 2)).unwrap();
    }
    let mut low = H / 2;
    for y in [4 * H + 13, 11 * H + 41, 6 * H + 5, 0, 10 * H + 19] {
        assert_ne!(
            s.append_frame(frame(y)).unwrap(),
            ScrollMatchOutcome::NoOverlap
        );
        low = low.min(y);
        assert_eq!(s.position() as usize, y - low);
    }
    assert_eq!(s.output_rows(), 10 + H as u32 / 2..300 + H as u32 / 2);
    assert_page(&s, &pixels[..15 * H * STRIDE]);
}

#[test]
fn inner_thumb_live_sidebar_and_sticky_bars_survive_repeated_reversals() {
    let right = W - 82;
    let render = |offset: usize, tick: u8| {
        document(H, |x, y| {
            if y < TOP {
                return [70, 50, 60, 255];
            }
            if y >= BOTTOM {
                return [21, 27, 32, 255];
            }
            if (LEFT..right).contains(&x) {
                return photo(x, y + offset);
            }
            let thumb = TOP + offset / 12;
            if (right + 2..right + 10).contains(&x) && (thumb..thumb + 19).contains(&y) {
                return [120, 120, 120, 255];
            }
            if (right + 24..right + 46).contains(&x) && (TOP + 42..TOP + 52).contains(&y) {
                return [tick, 80, 110, 255];
            }
            [225, 225, 225, 255]
        })
    };
    let start = 4 * H;
    let first = render(start, 0);
    let mut s = ScrollSession::new(view(&first), MAX_SCROLL_HEIGHT, false).unwrap();
    let mut low = start;
    let mut high = start;
    for (i, y) in (2..8)
        .rev()
        .chain([5, 8, 9, 10, 11, 12, 7, 2, 1, 8, 12, 13])
        .map(|i| i * H / 2)
        .enumerate()
    {
        let result = s.append_frame(view(&render(y, (i + 1) as u8))).unwrap();
        assert_ne!(result, ScrollMatchOutcome::NoOverlap, "{i} {y}");
        assert_eq!(
            s.active_viewport(),
            Some(IntRect::new(
                LEFT as _,
                TOP as _,
                (right - LEFT) as _,
                BODY as _
            ))
        );
        low = low.min(y);
        high = high.max(y);
        assert_eq!(
            (s.position() as usize, s.total_height() as usize),
            (y - low, H + high - low)
        );
    }
    let expected = document(H + high - low, |x, y| {
        if y < TOP {
            return [70, 50, 60, 255];
        }
        if y >= BOTTOM + high - low {
            return [21, 27, 32, 255];
        }
        if (LEFT..right).contains(&x) {
            return photo(x, y + low);
        }
        if (TOP + start - low..BOTTOM + start - low).contains(&y) {
            return first[(y + low - start) * STRIDE + x * 4..][..4]
                .try_into()
                .unwrap();
        }
        [225, 225, 225, 255]
    });
    assert_page(&s, &expected);
}

#[test]
fn coincident_textured_footer_does_not_lock_the_first_downward_view() {
    let render = |offset: usize| {
        document(H, |x, y| {
            if !(TOP..BOTTOM).contains(&y) {
                photo(x, y)
            } else {
                photo(x, y + offset)
            }
        })
    };
    let mut s = ScrollSession::new(view(&render(0)), MAX_SCROLL_HEIGHT, false).unwrap();
    for y in [74, 204, 350, 204, 74, 0, 144, 304, 435] {
        assert_ne!(
            s.append_frame(view(&render(y))).unwrap(),
            ScrollMatchOutcome::NoOverlap
        );
        assert_eq!(
            s.active_viewport(),
            Some(IntRect::new(0, TOP as _, W as _, BODY as _))
        );
    }
    let expected = document(H + 435, |x, y| {
        photo(x, if y >= BOTTOM + 435 { y - 435 } else { y })
    });
    assert_page(&s, &expected);
}

#[test]
fn two_identical_interior_views_never_choose_a_position_by_insertion_order() {
    let pixels = document(12 * H, |x, y| {
        let id = if (7 * H..8 * H).contains(&y) {
            y - 4 * H
        } else {
            y
        };
        photo(x, id)
    });
    let frame = |y: usize| view(&pixels[y * STRIDE..]);
    let mut s = ScrollSession::new(frame(0), MAX_SCROLL_HEIGHT, false).unwrap();
    for i in 1..=22 {
        assert_ne!(
            s.append_frame(frame(i * H / 2)).unwrap(),
            ScrollMatchOutcome::NoOverlap
        );
    }
    let revision = s.content_revision();
    assert_eq!(
        s.append_frame(frame(3 * H)).unwrap(),
        ScrollMatchOutcome::NoOverlap
    );
    assert_eq!(s.content_revision(), revision);
    assert_eq!(s.position() as usize, 11 * H);
    assert_ne!(
        s.append_frame(frame(3 * H + 1)).unwrap(),
        ScrollMatchOutcome::NoOverlap
    );
    assert_eq!(s.position() as usize, 3 * H + 1);
    assert_page(&s, &pixels);
}

#[test]
fn first_crop_cannot_hide_a_full_height_reverse_overlap() {
    let a: Vec<_> = (0..144)
        .flat_map(|y| (0..192).flat_map(move |x| photo(x, y)))
        .collect();
    let b: Vec<_> = (0..16)
        .chain(48..144)
        .chain(144..152)
        .chain(0..24)
        .flat_map(|y| (0..192).flat_map(move |x| photo(x, y)))
        .collect();
    let flip = |p: &[u8]| {
        p.as_chunks::<{ 192 * 4 }>()
            .0
            .iter()
            .rev()
            .flatten()
            .copied()
            .collect::<Vec<_>>()
    };
    let (c, d) = (flip(&a), flip(&b));
    let mut noisy = b.clone();
    noisy[(130 * 192 + 191) * 4] ^= 255;
    for (first, second) in [
        (&a, &b),
        (&b, &a),
        (&c, &d),
        (&d, &c),
        (&a, &noisy),
        (&noisy, &a),
    ] {
        let first = FrameView::rgba(192, 144, first);
        let second = FrameView::rgba(192, 144, second);
        assert_eq!(
            bs_core::ScrollMatcher::match_frames(first, second),
            ScrollMatchOutcome::NoOverlap
        );
        let mut session = ScrollSession::new(first, 1000, false).unwrap();
        assert_eq!(
            session.append_frame(second).unwrap(),
            ScrollMatchOutcome::NoOverlap
        );
        assert_eq!(session.active_viewport(), None);
        assert_eq!(session.total_height(), 144);
    }
}

#[test]
fn stationary_badge_on_a_repeated_gradient_or_card_keeps_the_live_tail() {
    for card in [false, true] {
        let pixels: Vec<_> = (0..400)
            .flat_map(|y| {
                (0..192).flat_map(move |x| {
                    let shade = (y % 256) as u8;
                    if card {
                        photo(x, y % 256)
                    } else {
                        [shade, shade, shade, 255]
                    }
                })
            })
            .collect();
        let frame = |offset: usize| FrameView::rgba(192, 128, &pixels[offset * 192 * 4..]);
        let mut session = ScrollSession::new(frame(0), 1000, false).unwrap();
        for y in [64, 128, 192, 256] {
            session.append_frame(frame(y)).unwrap();
            assert_eq!(session.position(), y as u32);
        }
        let mut badge = frame(256).pixels[..128 * 192 * 4].to_vec();
        for y in 36..40 {
            badge[(y * 192 + 184) * 4..(y + 1) * 192 * 4].fill(255);
        }
        assert_eq!(
            session
                .append_frame(FrameView::rgba(192, 128, &badge))
                .unwrap(),
            ScrollMatchOutcome::Stationary
        );
        assert_eq!((session.position(), session.stationary_streak()), (256, 1));
        session.append_frame(frame(272)).unwrap();
        assert_eq!((session.position(), session.total_height()), (272, 400));
        assert!(
            session
                .strips()
                .iter()
                .flat_map(|s| &s.pixels_rgba)
                .eq(&pixels)
        );
    }
}

#[test]
fn one_exact_retained_card_beats_two_badges_in_every_order() {
    let target = document(H, photo);
    for exact in [2, 5, 8] {
        let pixels = document(12 * H, |x, y| {
            let slot = y / H;
            if [2, 5, 8].contains(&slot) {
                if slot != exact && x >= W - 8 && (40..44).contains(&(y % H)) {
                    return [slot as u8, 0, 0, 255];
                }
                return photo(x, y % H);
            }
            photo(x, y + H)
        });
        let frame = |y: usize| view(&pixels[y * STRIDE..]);
        let mut session = ScrollSession::new(frame(0), MAX_SCROLL_HEIGHT, false).unwrap();
        for i in 1..=22 {
            session.append_frame(frame(i * H / 2)).unwrap();
            assert_eq!(session.position() as usize, i * H / 2);
        }
        assert_ne!(
            session.append_frame(view(&target)).unwrap(),
            ScrollMatchOutcome::NoOverlap
        );
        assert_eq!(session.position() as usize, exact * H);
        assert_page(&session, &pixels);
    }
}

#[test]
fn blank_center_with_only_side_columns_recovers_a_distant_interior_page() {
    let pixels = document(12 * H, |x, y| {
        if !(2 * H..9 * H).contains(&y) {
            return photo(x, y);
        }
        // Only the two 40px line-number columns carry ink on these seven screens.
        for left in [12, W - 52] {
            if (left..left + 40).contains(&x) && entry(x - left + 6, y) == [28, 42, 46, 255] {
                return [28, (y % 128) as u8, (y / 128) as u8, 255];
            }
        }
        [255; 4]
    });
    let frame = |y: usize| view(&pixels[y * STRIDE..]);
    let mut session = ScrollSession::new(frame(0), MAX_SCROLL_HEIGHT, false).unwrap();
    for i in 1..=22 {
        session.append_frame(frame(i * H / 2)).unwrap();
        assert_eq!(session.position() as usize, i * H / 2);
    }
    let target = 5 * H + 17;
    assert_ne!(
        session.append_frame(frame(target)).unwrap(),
        ScrollMatchOutcome::NoOverlap
    );
    assert_eq!(session.position() as usize, target);
    assert_page(&session, &pixels);
}

#[test]
fn the_rarest_badge_row_must_not_exclude_the_live_gradient() {
    let pixels: Vec<_> = (0..400)
        .flat_map(|y| {
            (0..192).flat_map(move |x| {
                if (128..256).contains(&y) || y >= 384 {
                    return photo(x, y);
                }
                let row = y % 256;
                if (62..66).contains(&y) && (176..184).contains(&x) {
                    return [255; 4];
                }
                // The badge rows contain the thirtieth shade required for vertical
                // detail. Discarding these rows loses the live stationary evidence.
                let value = 8 * match row {
                    0..62 => row % 29,
                    62..66 => 29,
                    _ => (row - 66) * 7 % 29,
                } as u8;
                [value, value, value, 255]
            })
        })
        .collect();
    let frame = |offset: usize| FrameView::rgba(192, 128, &pixels[offset * 192 * 4..]);
    let mut session = ScrollSession::new(frame(0), 1000, false).unwrap();
    for y in [64, 128, 192, 256] {
        session.append_frame(frame(y)).unwrap();
        assert_eq!(session.position(), y as u32);
    }
    assert_eq!(
        session.append_frame(frame(0)).unwrap(),
        ScrollMatchOutcome::Stationary
    );
    assert_eq!((session.position(), session.stationary_streak()), (256, 1));
    session.append_frame(frame(272)).unwrap();
    assert_eq!((session.position(), session.total_height()), (272, 400));
}
