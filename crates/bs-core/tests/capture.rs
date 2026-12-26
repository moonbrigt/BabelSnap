use bs_core::*;

fn p(x: i32, y: i32) -> IntPoint {
    IntPoint::new(x, y)
}
#[test]
fn geometry_edges_handles_and_crossed_anchor() {
    use ResizeHandle::*;
    let bounds = IntRect::new(-10, -10, 50, 50);
    let r = IntRect::new(0, 0, 10, 20);
    for (h, want) in [
        (TopLeft, (3, 4, 7, 16)),
        (Top, (0, 4, 10, 16)),
        (TopRight, (0, 4, 13, 16)),
        (Right, (0, 0, 13, 20)),
        (BottomRight, (0, 0, 13, 24)),
        (Bottom, (0, 0, 10, 24)),
        (BottomLeft, (3, 0, 7, 24)),
        (Left, (3, 0, 7, 20)),
        (Move, (3, 4, 10, 20)),
    ] {
        let (x, y, w, ht) = want;
        assert_eq!(
            apply_handle_drag(r, h, 3, 4, bounds),
            IntRect::new(x, y, w, ht)
        );
    }
    assert_eq!(
        apply_handle_drag(r, Left, i32::MAX, 0, bounds),
        IntRect::new(10, 0, 30, 20)
    );
    assert_eq!(
        apply_handle_drag(r, Move, i32::MIN, i32::MAX, bounds),
        IntRect::new(-10, 20, 10, 20)
    );
    assert_eq!(IntRect::from_points(p(10, 20), p(0, 0)), r);
    assert!(!r.contains(p(10, 19)));
    assert!(r.contains(p(9, 19)));
    assert!(r.intersect(IntRect::new(10, 0, 1, 1)).is_none());
    assert_eq!(bounds.clamp_to(r), r);
}
#[test]
fn default_hotkeys_and_blacklist_match_the_settings_contract() {
    assert_eq!(CaptureSettings::default().hotkey, "Ctrl+Alt+A");
    assert_eq!(SelectionSettings::default().hotkey, "Alt+Q");
    for (entry, process, want) in [
        ("微信.exe", "WeChatAppEx.EXE", true),
        (" WeChat ", "  Weixin.exe ", true),
        ("企业微信", "WXWORK", true),
        ("WxWork", "Weixin", false),
        ("钉钉", "DINGTALK.ExE", true),
        ("LaRk.exe", "Feishu", true),
        ("qq.exe", "TIM.exe", true),
        ("vS CoDe", "CODE.EXE", true),
        ("Edge", "MsEdge.exe", true),
        ("NOTEPAD  .EXE", "记事本", true),
        (" custom.EXE ", " CUSTOM ", true),
        ("notepad", "notepadplusplus.exe", false),
        (" .exe ", "", false),
    ] {
        let settings = SelectionSettings {
            blacklisted_processes: vec![entry.into()],
            ..Default::default()
        };
        assert_eq!(
            settings.is_process_blacklisted(process),
            want,
            "{entry} / {process}"
        );
    }
    let s = SelectionSettings {
        blacklisted_processes: vec![" .exe ".into(), " NotePad.exe ".into(), "notepad".into()],
        ..Default::default()
    }
    .validate()
    .unwrap();
    assert_eq!(s.blacklisted_processes, ["notepad"]);
    assert!(s.is_app_blacklisted("", Some("Windows NOTEPAD"), None));
}
#[test]
fn undo_tracks_gestures_and_edits_in_paint_order() {
    use AnnotationKind::*;
    let rect = IntRect::new(3, 4, 12, 10);
    let cases = [
        (Rectangle { rect }, p(3, 8)),
        (Ellipse { rect }, p(9, 4)),
        (
            Arrow {
                start: p(3, 4),
                end: p(15, 14),
            },
            p(9, 9),
        ),
        (
            Brush {
                points: vec![p(3, 4), p(10, 7), p(13, 5)],
            },
            p(10, 7),
        ),
        (
            Mosaic {
                points: vec![p(6, 8)],
                stroke_width: 7.,
                block_size: 3,
            },
            p(6, 8),
        ),
        (
            Text {
                origin: p(3, 4),
                text: "中文".into(),
                font_size: 10.,
            },
            p(5, 8),
        ),
        (
            Emoji {
                center: p(8, 9),
                glyph: "😀".into(),
                size: 10.,
            },
            p(8, 9),
        ),
    ];
    let mut doc = AnnotationDocument::default();
    for (i, (kind, point)) in cases.into_iter().enumerate() {
        let id = i as u64;
        let item = AnnotationItem {
            id,
            style: Default::default(),
            kind,
        };
        assert!(doc.push_gesture(item.clone()));
        let mut preview = doc.offset_copy(0, 0);
        assert!(std::ptr::eq(doc.items(), preview.items()));
        assert!(!preview.can_undo());
        assert_eq!(doc.hit_test(point), Some(id));
        assert!(doc.translate_item(id, 60, 30));
        assert_eq!(preview.items().last(), Some(&item));
        assert!(preview.remove_item(id));
        assert!(preview.undo());
        assert_eq!(preview.items().last(), Some(&item));
        assert_eq!(doc.hit_test(p(point.x + 60, point.y + 30)), Some(id));
        assert!(doc.undo());
        assert_eq!(doc.items().last(), Some(&item));
        assert!(doc.resize_item(
            id,
            ResizeHandle::BottomRight,
            3,
            5,
            IntRect::new(0, 0, 100, 100)
        ));
        assert!(doc.undo());
        assert_eq!(doc.items().last(), Some(&item));
    }
    assert!(doc.move_arrow_endpoint(
        2,
        ArrowEndpoint::End,
        p(200, 40),
        IntRect::new(0, 0, 100, 100)
    ));
    assert_eq!(doc.hit_test(p(100, 40)), Some(2));
    assert!(doc.undo());
    let frozen = doc.offset_copy(0, 0);
    doc.clear();
    assert_eq!(frozen.items().len(), 7);
    assert!(doc.items().is_empty());
    assert!(doc.undo());
    assert_eq!(doc.items().len(), 7);
    for n in (0..7).rev() {
        assert!(doc.undo());
        assert_eq!(doc.items().len(), n)
    }
    assert!(!doc.undo());
}
const W: u32 = 256;
const H: u32 = 160;
fn gray(x: u32, y: u32) -> u8 {
    let mut n = x.wrapping_mul(0x9e3779b9) ^ y.wrapping_mul(0x85ebca6b);
    n ^= n >> 16;
    n = n.wrapping_mul(0x7feb352d);
    (n >> 17) as u8
}
fn frame(shift: u32, epoch: u32) -> Vec<u8> {
    (0..H)
        .flat_map(|y| {
            (0..W).flat_map(move |x| {
                let v = if !(15..H - 12).contains(&y) {
                    50 + ((x + y) % 10) as u8 + (epoch % 3) as u8
                } else if x > W - 42 {
                    gray(x, y + epoch * 19)
                } else {
                    gray(x, y + shift)
                };
                [v, v / 2, 255 - v, 255]
            })
        })
        .collect()
}
#[test]
fn matches_feed_with_dynamic_sidebar_header_jitter_and_seam_then_crops() {
    let (a, b, c) = (frame(0, 0), frame(36, 1), frame(73, 2));
    let view = |v| FrameView::rgba(W, H, v);
    let mut session = ScrollSession::new(view(&a), 120_000, true).unwrap();
    for (bytes, shift) in [(&b, 36), (&c, 37)] {
        let m = session.append_frame(view(bytes)).unwrap();
        let ScrollMatchOutcome::Matched {
            shift_px,
            seam_in_prev,
            seam_in_next,
            score,
        } = m
        else {
            panic!("{m:?}")
        };
        assert_eq!(shift_px, shift);
        assert_eq!(seam_in_prev - seam_in_next, shift);
        assert!(seam_in_next >= 15 && seam_in_prev < H - 10);
        assert!(score > 0.9);
    }
    assert_eq!(session.total_height(), 233);
    let stitched: Vec<_> = session
        .strips()
        .iter()
        .flat_map(|s| s.pixels_rgba.iter().copied())
        .collect();
    for y in 15..233 - 12 {
        let i = ((y * W + 51) * 4) as usize;
        assert_eq!(stitched[i], gray(51, y), "row {y}");
    }
    for n in 1..=3 {
        assert_eq!(
            session.append_frame(view(&c)).unwrap(),
            ScrollMatchOutcome::Stationary
        );
        assert_eq!(session.should_auto_stop(), n == 3);
    }
    assert_eq!(session.debug_entries().len(), 5);
    assert_eq!(session.debug_entries()[4].stitched_height, 233);
    session.crop_vertical(20, 210).unwrap();
    assert!(session.crop_vertical(210, 234).is_err());
    assert!(session.crop_vertical(2, 2).is_err());
    assert_eq!(session.output_rows(), 20..210);
    let mut limited = ScrollSession::new(view(&a), H + 30, false).unwrap();
    assert_eq!(limited.append_frame(view(&b)), Err(ScrollError::Limit));
    assert_eq!(limited.strips().len(), 1);
    assert_eq!(limited.total_height(), H);
}
#[test]
fn repeated_rows_and_horizontal_page_motion_never_extend_the_document() {
    let render = |offset: u32, dx: u32, period: u32| {
        (0..H)
            .flat_map(|y| {
                (0..W).flat_map(move |x| {
                    let v = gray(x + dx, (y + offset) % period);
                    [v, v, v, 255]
                })
            })
            .collect::<Vec<_>>()
    };
    for (dx, period) in [(0, 13), (2, 2000)] {
        let prev = render(0, 0, period);
        let next = render(29, dx, period);
        let mut state = ScrollSession::new(FrameView::rgba(W, H, &prev), 1000, false).unwrap();
        assert_eq!(
            state.append_frame(FrameView::rgba(W, H, &next)),
            Ok(ScrollMatchOutcome::NoOverlap)
        );
        assert_eq!(state.total_height(), H);
        let same = state.append_frame(FrameView::rgba(W, H, &prev)).unwrap();
        assert_eq!(same, ScrollMatchOutcome::Stationary);
    }
}

#[test]
fn rolling_back_past_the_origin_then_returning_appends_only_unseen_rows() {
    let first = frame(70, 0);
    let mut session = ScrollSession::new(FrameView::rgba(W, H, &first), 1000, false).unwrap();
    for (offset, height) in [(106, 196), (58, 208), (85, 208), (126, 228)] {
        let f = frame(offset, 0);
        assert!(matches!(
            session.append_frame(FrameView::rgba(W, H, &f)),
            Ok(ScrollMatchOutcome::Matched { .. })
        ));
        assert_eq!(session.total_height(), height);
    }
    let bytes: Vec<_> = session
        .strips()
        .iter()
        .flat_map(|s| s.pixels_rgba.iter().copied())
        .collect();
    for y in 15..228 - 12 {
        assert_eq!(bytes[((y * W + 51) * 4) as usize], gray(51, y + 58));
    }
}

#[test]
fn minimum_error_seam_bgra_padding_and_unreliable_matches() {
    let mut a = frame(0, 0);
    let mut b = frame(29, 1);
    // Exactly one flat, equal pair of adjacent rows near the overlap tail.
    for y in 103..105 {
        for x in 0..W {
            for (bytes, row) in [(&mut a, y + 29), (&mut b, y)] {
                let i = ((row * W + x) * 4) as usize;
                bytes[i..i + 4].copy_from_slice(&[128, 128, 128, 255]);
            }
        }
    }
    let stride = W as usize * 4 + 7;
    let mut padded = vec![0; stride * H as usize];
    for (src, dst) in b
        .as_chunks::<{ W as usize * 4 }>()
        .0
        .iter()
        .zip(padded.chunks_mut(stride))
    {
        for (s, d) in src
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst.as_chunks_mut::<4>().0)
        {
            d.copy_from_slice(&[s[2], s[1], s[0], s[3]])
        }
    }
    let prev = FrameView::rgba(W, H, &a);
    let next = FrameView {
        width: W,
        height: H,
        stride,
        pixels: &padded,
        format: PixelFormat::Bgra,
    };
    assert!(matches!(
        ScrollMatcher::match_frames(prev, next),
        ScrollMatchOutcome::Matched {
            shift_px: 29,
            seam_in_next: 104,
            ..
        }
    ));
    assert!(matches!(
        ScrollMatcher::match_frames(next, prev),
        ScrollMatchOutcome::Matched {
            shift_px: 29,
            seam_in_prev: 104,
            seam_in_next: 133,
            ..
        }
    ));
    assert_eq!(
        ScrollMatcher::match_frames(prev, FrameView::rgba(W, H, &b[..3])),
        ScrollMatchOutcome::NoOverlap
    );
    assert_eq!(
        ScrollMatcher::match_frames(prev, FrameView::rgba(W, H, &frame(300, 3))),
        ScrollMatchOutcome::NoOverlap
    );
}
