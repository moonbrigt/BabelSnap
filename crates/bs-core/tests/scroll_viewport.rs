use bs_core::{FrameView, IntRect, ScrollMatchOutcome, ScrollSession};

const W: usize = 1024;
const H: usize = 742;

fn texture(x: usize, y: usize) -> u8 {
    let n = (x as u32).wrapping_mul(0x9e3779b9) ^ (y as u32).wrapping_mul(0x85ebca6b);
    ((n ^ (n >> 11)).wrapping_mul(0x7feb352d) >> 24) as u8
}

fn content(x: usize, y: usize, sparse: bool) -> [u8; 4] {
    let v = if sparse {
        if (35..164).contains(&x) && y % 37 < 9 && texture(x / 3, y + y / 37) > 95 {
            233
        } else {
            241
        }
    } else {
        texture(x, y)
    };
    [v, v, v, 255]
}

fn render(r: IntRect, offset: usize, sparse: bool, epoch: usize) -> Vec<u8> {
    (0..H)
        .flat_map(|y| {
            (0..W).flat_map(move |x| {
                let inside = r.contains(bs_core::IntPoint::new(x as i32, y as i32));
                let right = r.right() as usize;
                let top = r.y as usize;
                if sparse
                    && (right + 3..right + 11).contains(&x)
                    && (top + epoch * 19..top + epoch * 19 + 40).contains(&y)
                {
                    return [90, 90, 90, 255];
                }
                if inside {
                    let (xx, yy) = (x - r.x as usize, y - top);
                    if sparse && xx == 110 && (40..66).contains(&yy) && epoch % 2 == 1 {
                        return [106, 106, 106, 255];
                    }
                    return content(xx, yy + offset, sparse);
                }
                if x < 190 {
                    // Static sidebar items and icons with strong vertical texture.
                    let through_seam = (r.bottom() as usize - 7..r.bottom() as usize).contains(&y);
                    let v = if (20..156).contains(&x) && (y % 43 < 15 || through_seam) {
                        111 + texture(x / 3, y / 2) / 5
                    } else {
                        53
                    };
                    return [v, v, v, 255];
                }
                if (r.x as usize..right).contains(&x) {
                    return if y < top {
                        [189, 209, 219, 255]
                    } else {
                        [151, 181, 196, 255]
                    };
                }
                [38, 43, 53, 255]
            })
        })
        .collect()
}

fn view(bytes: &[u8]) -> FrameView<'_> {
    FrameView::rgba(W as u32, H as u32, bytes)
}

fn stitch(r: IntRect, sparse: bool) -> (Vec<u8>, Vec<u8>, usize) {
    let first = render(r, 0, sparse, 0);
    let mut session = ScrollSession::new(view(&first), 10_000, true).unwrap();
    let offsets = [61, 124, 196, 273, 346];
    let mut previous = 0;
    for (epoch, offset) in offsets.into_iter().enumerate() {
        let next = render(r, offset, sparse, epoch + 1);
        let outcome = session.append_frame(view(&next)).unwrap();
        assert!(
            matches!(outcome, ScrollMatchOutcome::Matched { shift_px, .. }
            if shift_px as usize == offset - previous),
            "offset {offset}: {outcome:?}"
        );
        let active = session.active_viewport().unwrap();
        assert_eq!((active.y, active.height), (r.y, r.height));
        if sparse {
            assert_eq!((active.x, active.width), (r.x, r.width));
        }
        assert_eq!(session.total_height() as usize, H + offset);
        previous = offset;
    }
    if sparse {
        let idle = render(r, previous, true, 6);
        assert_eq!(
            session.append_frame(view(&idle)).unwrap(),
            ScrollMatchOutcome::Stationary,
        );
        assert_eq!(session.total_height() as usize, H + previous);
        assert_eq!(session.active_viewport(), Some(r));
    }
    let bytes = session
        .strips()
        .iter()
        .flat_map(|s| s.pixels_rgba.iter().copied())
        .collect();
    (first, bytes, previous)
}

#[test]
fn centered_modal_preserves_chrome_and_appends_each_content_row_once() {
    let r = IntRect::new(262, 185, 562, 371);
    let (first, actual, offset) = stitch(r, false);
    let last = render(r, offset, false, 5);
    let stride = W * 4;
    let top = r.y as usize;
    let bottom = r.bottom() as usize;
    assert_eq!(&actual[..top * stride], &first[..top * stride]);
    assert_eq!(
        &actual[(bottom + offset) * stride..],
        &last[bottom * stride..]
    );
    for y in top..bottom + offset {
        let at = y * stride;
        let outer = if y < bottom { y } else { bottom - 11 } * stride;
        for x in 0..W {
            let expected = if (r.x as usize..r.right() as usize).contains(&x) {
                content(x - r.x as usize, y - top, false)
            } else {
                first[outer + x * 4..outer + x * 4 + 4].try_into().unwrap()
            };
            assert_eq!(
                actual[at + x * 4..at + x * 4 + 4],
                expected,
                "pixel ({x}, {y})"
            );
        }
    }
}

#[test]
fn chrome_uses_the_first_header_and_latest_matched_footer_after_backtracking() {
    let r = IntRect::new(262, 185, 562, 371);
    let first = render(r, 0, false, 0);
    let mut session = ScrollSession::new(view(&first), 10_000, false).unwrap();
    let stride = W * 4;
    let footer = r.bottom() as usize * stride;
    for (offset, update) in [(72, 150), (144, 160), (80, 170)] {
        let mut frame = render(r, offset, false, 0);
        frame[310 * 4] = update;
        frame[footer + 310 * 4] = update;
        assert!(matches!(
            session.append_frame(view(&frame)).unwrap(),
            ScrollMatchOutcome::Matched { .. }
        ));
    }
    let actual: Vec<_> = session
        .strips()
        .iter()
        .flat_map(|s| s.pixels_rgba.iter().copied())
        .collect();
    assert_eq!(session.total_height() as usize, H + 144);
    assert_eq!(
        &actual[..r.y as usize * stride],
        &first[..r.y as usize * stride]
    );
    assert_eq!(actual[footer + 144 * stride + 310 * 4], 170);
}

#[test]
fn short_sparse_modal_survives_low_contrast_text_caret_and_scrollbar() {
    let r = IntRect::new(400, 240, 282, 207);
    let (_, actual, offset) = stitch(r, true);
    for y in r.y as usize..r.bottom() as usize + offset {
        for x in r.x as usize..r.right() as usize {
            let at = (y * W + x) * 4;
            // The caret may legitimately be present in the source pixels.
            if x != r.x as usize + 110 {
                assert_eq!(
                    actual[at..at + 4],
                    content(x - r.x as usize, y - r.y as usize, true)
                );
            }
        }
    }
}

#[test]
fn later_wider_motion_preserves_new_columns_and_static_sidebar() {
    const WIDTH: usize = 280;
    const HEIGHT: usize = 160;
    const BOTTOM: usize = 140;
    const DY: usize = 16;

    let render = |offset, wide| -> Vec<u8> {
        (0..HEIGHT)
            .flat_map(|y| {
                (0..WIDTH).flat_map(move |x| {
                    let value = if y < BOTTOM && (100..200).contains(&x) {
                        texture(x, y + offset)
                    } else if y < BOTTOM && (200..240).contains(&x) {
                        // Fixed during the first step. The next step scrolls the table
                        // and reveals new rows at its bottom.
                        texture(x, y + if wide { DY } else { 0 })
                    } else if y < BOTTOM - 80 && x < 75 {
                        texture(x, y)
                    } else {
                        36
                    };
                    [value, value, value, 255]
                })
            })
            .collect()
    };
    let first = render(0, false);
    let second = render(DY, false);
    let third = render(2 * DY, true);
    let frame = |pixels| FrameView::rgba(WIDTH as u32, HEIGHT as u32, pixels);
    let mut session = ScrollSession::new(frame(&first), 1000, false).unwrap();
    for (pixels, right) in [(&second, 200), (&third, 240)] {
        assert!(matches!(
            session.append_frame(frame(pixels)).unwrap(),
            ScrollMatchOutcome::Matched { shift_px: 16, .. }
        ));
        let active = session.active_viewport().unwrap();
        assert_eq!((active.x, active.right()), (100, right));
    }

    let stitched: Vec<_> = session
        .strips()
        .iter()
        .flat_map(|strip| strip.pixels_rgba.as_chunks::<{ WIDTH * 4 }>().0)
        .collect();
    assert_eq!(stitched.len(), HEIGHT + 2 * DY);
    let sidebar_fill = [36, 36, 36, 255].repeat(75);
    for (y, row) in stitched.iter().enumerate().take(BOTTOM + 2 * DY) {
        let sidebar = if y < BOTTOM {
            &first[y * WIDTH * 4..][..75 * 4]
        } else {
            &sidebar_fill
        };
        assert_eq!(&row[..75 * 4], sidebar);
    }
    for y in BOTTOM - DY..BOTTOM {
        let source = (y * WIDTH + 220) * 4;
        assert_eq!(
            &stitched[y + 2 * DY][220 * 4..221 * 4],
            &third[source..source + 4]
        );
    }
}

#[test]
fn ordinary_full_width_pages_with_and_without_sticky_bars_stitch_exactly() {
    for r in [
        IntRect::new(0, 0, W as i32, H as i32),
        IntRect::new(0, 45, W as i32, H as i32 - 93),
    ] {
        let (first, actual, offset) = stitch(r, false);
        let stride = W * 4;
        let top = r.y as usize;
        let bottom = r.bottom() as usize;
        let mut expected = first[..top * stride].to_vec();
        for y in 0..bottom - top + offset {
            expected.extend((0..W).flat_map(|x| content(x, y, false)));
        }
        expected.extend_from_slice(&first[bottom * stride..]);
        assert!(actual == expected, "sticky bands: {r:?}");
    }
}
