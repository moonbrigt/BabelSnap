use super::*;

const W: usize = 320;
const H: usize = 540;
const TOP: usize = 48;
const FOOT: usize = 40;
const WHITE: [u8; 4] = [255; 4];
const BLUE: [u8; 4] = [70, 143, 218, 255];

// Three-by-five bitmap characters keep the domain fixture independent of fonts.
fn glyph(ch: u8) -> [u8; 5] {
    match ch {
        b'M' => [5, 7, 7, 5, 5],
        b'E' => [7, 4, 6, 4, 7],
        b'S' => [7, 4, 7, 1, 7],
        b'A' => [2, 5, 7, 5, 5],
        b'G' => [7, 4, 5, 5, 7],
        b'0' => [7, 5, 5, 5, 7],
        b'1' => [2, 6, 2, 2, 7],
        b'2' => [7, 1, 7, 4, 7],
        b'3' => [7, 1, 7, 1, 7],
        b'4' => [5, 5, 7, 1, 1],
        b'5' => [7, 4, 7, 1, 7],
        b'6' => [7, 4, 7, 5, 7],
        b'7' => [7, 1, 1, 1, 1],
        b'8' => [7, 5, 7, 5, 7],
        b'9' => [7, 5, 7, 1, 7],
        _ => [0; 5],
    }
}
fn document() -> Vec<u8> {
    let mut doc = Vec::new();
    for n in 1..=25 {
        let gap = 180 + (n * 19 % 81);
        let mut rows = WHITE.repeat(W * (gap + 32));
        let left = if n % 2 == 0 { W - 112 } else { 16 };
        for y in 0usize..32 {
            let corner = 8usize.saturating_sub(y.min(31 - y));
            for x in left + corner..left + 92 - corner {
                let at = (y * W + x) * 4;
                rows[at..at + 4].copy_from_slice(&BLUE);
            }
        }
        for (i, ch) in format!("MESSAGE {n:02}").bytes().enumerate() {
            for (row, bits) in glyph(ch).into_iter().enumerate() {
                for col in 0..3 {
                    if bits & (4 >> col) != 0 {
                        let at = ((10 + row) * W + left + 8 + i * 7 + col) * 4;
                        rows[at..at + 4].copy_from_slice(&[18, 32, 46, 255]);
                    }
                }
            }
        }
        doc.extend(rows);
    }
    doc
}

fn viewport(doc: &[u8], y: usize) -> Vec<u8> {
    let mut rows = [43, 52, 64, 255].repeat(TOP * W);
    rows.extend_from_slice(&doc[y * W * 4..(y + H - TOP - FOOT) * W * 4]);
    rows.extend([225, 230, 236, 255].repeat(FOOT * W));
    let thumb = TOP + y * (H - TOP - FOOT - 24) / (doc.len() / (4 * W) - (H - TOP - FOOT));
    for row in thumb..thumb + 24 {
        rows[(row * W + W - 12) * 4..(row * W + W - 3) * 4].fill(128);
    }
    rows
}
fn view(bytes: &[u8]) -> FrameView<'_> {
    FrameView::rgba(W as _, H as _, bytes)
}

#[test]
fn sparse_messages_fixed_bars_and_scrolling_thumb_are_pixel_exact() {
    check_sparse_messages(false);
}

#[test]
fn upward_chat_from_the_last_message_preserves_each_bubble() {
    check_sparse_messages(true);
}

fn check_sparse_messages(upward: bool) {
    let doc = document();
    let max = doc.len() / (W * 4) - (H - TOP - FOOT);
    let offset = |distance| if upward { max - distance } else { distance };
    let mut s =
        ScrollSession::new(view(&viewport(&doc, offset(0))), MAX_SCROLL_HEIGHT, false).unwrap();
    let mut y = 0;
    for step in [15, H * 35 / 100, 15, 15].into_iter().cycle() {
        y = (y + step).min(max);
        let outcome = s.append_frame(view(&viewport(&doc, offset(y)))).unwrap();
        assert!(
            matches!(outcome, ScrollMatchOutcome::Matched { .. }),
            "y={y} {outcome:?}"
        );
        assert_eq!(s.total_height() as usize, H + y, "y={y}");
        if y == max {
            break;
        }
    }
    let expected = [
        [43, 52, 64, 255].repeat(W * TOP),
        doc,
        [225, 230, 236, 255].repeat(W * FOOT),
    ]
    .concat();
    for (i, (got, want)) in s
        .strips()
        .iter()
        .flat_map(|s| s.pixels_rgba.as_chunks::<{ W * 4 }>().0)
        .zip(expected.as_chunks::<{ W * 4 }>().0)
        .enumerate()
    {
        assert!(got[..(W - 14) * 4] == want[..(W - 14) * 4], "row {i}");
    }
}

#[test]
fn upward_scrollbar_recovery_rejects_changed_message_pixels() {
    let doc = document();
    let mut s = ScrollSession::new(view(&viewport(&doc, 5920)), MAX_SCROLL_HEIGHT, false).unwrap();
    for offset in [5905, 5716, 5701, 5686, 5671] {
        assert!(matches!(
            s.append_frame(view(&viewport(&doc, offset))),
            Ok(ScrollMatchOutcome::Matched { .. })
        ));
    }
    let mut next = viewport(&doc, 5482);
    let glyph = (TOP + 5827 - 5482 + 10) * W + W - 112 + 8;
    next[glyph * 4] ^= 255;
    let revision = s.content_revision();
    assert_eq!(
        s.append_frame(view(&next)),
        Ok(ScrollMatchOutcome::NoOverlap)
    );
    assert_eq!(s.content_revision(), revision);
    next[glyph * 4] ^= 255;
    assert!(matches!(
        s.append_frame(view(&next)),
        Ok(ScrollMatchOutcome::Matched { shift_px: 189, .. })
    ));
}

#[test]
fn skipped_view_relocks_to_retained_tail_and_backtrack_adds_no_pixels() {
    let doc = document();
    let mut s = ScrollSession::new(view(&viewport(&doc, 0)), MAX_SCROLL_HEIGHT, false).unwrap();
    for y in [145, 290, 435, 580, 725, 870] {
        assert!(matches!(
            s.append_frame(view(&viewport(&doc, y))),
            Ok(ScrollMatchOutcome::Matched { .. })
        ));
    }
    assert_eq!(
        s.append_frame(view(&viewport(&doc, 2300))).unwrap(),
        ScrollMatchOutcome::NoOverlap
    );
    let revision = s.content_revision();
    for y in [430, 510, 680, 850] {
        assert_ne!(
            s.append_frame(view(&viewport(&doc, y))).unwrap(),
            ScrollMatchOutcome::NoOverlap,
            "y={y}"
        );
        assert_eq!(s.content_revision(), revision);
    }
    let next = viewport(&doc, 970);
    s.append_frame(view(&next)).unwrap();
    let mut noise = next;
    noise[W * 4 * 140 + 86 * 4] ^= 18;
    assert_eq!(
        s.append_frame(view(&noise)).unwrap(),
        ScrollMatchOutcome::Stationary
    );
    assert_eq!(s.total_height() as usize, H + 970);
}

#[test]
fn partial_rounded_bubbles_cannot_claim_a_different_message() {
    let doc = document();
    let mut s = ScrollSession::new(view(&viewport(&doc, 15)), MAX_SCROLL_HEIGHT, false).unwrap();
    assert_eq!(
        s.append_frame(view(&viewport(&doc, 780))).unwrap(),
        ScrollMatchOutcome::NoOverlap
    );
    assert!(matches!(
        s.append_frame(view(&viewport(&doc, 30))),
        Ok(ScrollMatchOutcome::Matched { shift_px: 15, .. })
    ));
}

#[test]
fn reversing_a_live_chat_thumb_can_revisit_the_middle_and_grow_either_end() {
    let doc = document();
    let mut s = ScrollSession::new(view(&viewport(&doc, 2700)), MAX_SCROLL_HEIGHT, false).unwrap();
    let mut low = 2700;
    let mut high = 2700;
    let path = (5..30)
        .rev()
        .chain([17, 28])
        .chain(29..58)
        .chain([32, 14, 5, 4, 3]);
    for y in path.map(|y| y * 90) {
        let result = s.append_frame(view(&viewport(&doc, y))).unwrap();
        assert_ne!(
            result,
            ScrollMatchOutcome::NoOverlap,
            "y={y}, previous={} viewport={:?}",
            s.position() as usize + low,
            s.active_viewport()
        );
        low = low.min(y);
        high = high.max(y);
        assert_eq!(s.position() as usize, y - low, "y={y}");
        assert_eq!(s.total_height() as usize, H + high - low);
    }
    for (y, row) in s
        .strips()
        .iter()
        .flat_map(|s| s.pixels_rgba.as_chunks::<{ W * 4 }>().0)
        .skip(TOP)
        .take(H + high - low - TOP - FOOT)
        .enumerate()
    {
        assert!(
            row[..(W - 16) * 4] == doc[(y + low) * W * 4..][..(W - 16) * 4],
            "y={y}"
        );
    }
}
