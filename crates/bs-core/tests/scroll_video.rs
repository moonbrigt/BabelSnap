use bs_core::{FrameView, ScrollMatchOutcome, ScrollSession};
use std::time::Instant;

const W: usize = 819;
const H: usize = 595;

fn noise(x: usize, y: usize, tick: usize) -> u8 {
    let mut v = (x + W * y + W * 8192 * tick) as u32;
    v = (v ^ (v >> 16)).wrapping_mul(0x7feb352d);
    v = (v ^ (v >> 15)).wrapping_mul(0x846ca68b);
    (v ^ (v >> 16)) as u8
}

// Page coordinates stay fixed. Only the embedded player uses a new frame
// number on each exposure, including when the wheel is at rest.
fn feed(offset: usize, tick: usize, video: (usize, usize)) -> Vec<u8> {
    let (width, height) = video;
    let left = (W - width) / 2;
    let mut pixels = Vec::with_capacity(W * H * 4);
    for y in offset..offset + H {
        for x in 0..W {
            let value = if (left..left + width).contains(&x) && (800..800 + height).contains(&y) {
                noise(x, y, tick)
            } else if x == 8 || x == W - 9 || y % 113 == 0 {
                215
            } else if x.abs_diff(37).pow(2) + (y % 113).abs_diff(34).pow(2) < 19 * 19 {
                noise(x, y, 0)
            } else if (70..W - 40).contains(&x)
                && (12..91).contains(&(y % 113))
                && y % 19 < 12
                && x % 9 < 7
                && noise(x / 52, y / 19, 0) > 60
                && noise(x, y, 0) > 160
            {
                35
            } else {
                251
            };
            pixels.extend_from_slice(&[value, value, value, 255]);
        }
    }
    pixels
}

fn view(pixels: &[u8]) -> FrameView<'_> {
    FrameView::rgba(W as u32, H as u32, pixels)
}

fn report(label: &str, times: &mut [u128], correct: usize) {
    times.sort_unstable();
    let n = times.len();
    let p95 = times[(95 * n).div_ceil(100) - 1];
    eprintln!(
        "{label} {correct}/{n} p50={}us p95={p95}us max={}us",
        times[n.div_ceil(2) - 1],
        times[n - 1]
    );
    assert_eq!(correct, n);
    if !cfg!(debug_assertions) {
        assert!(p95 < 20_000, "{label} stalled: {p95}us");
    }
}

#[test]
fn playing_feed_tracks_both_directions_jumps_and_pauses() {
    let offsets = [
        240, 251, 315, 315, 415, 590, 590, 593, 625, 839, 839, 951, 1170, 1345, 1060, 887, 781,
        781, 749, 521, 521, 318, 163, 100, 100,
    ];
    let mut times = Vec::new();
    let mut correct = 0;
    for video in [(490, 314), (680, 455)] {
        let mut session =
            ScrollSession::new(view(&feed(offsets[0], 0, video)), 4000, false).unwrap();
        let (mut top, mut bottom) = (offsets[0], offsets[0]);
        for (i, pair) in offsets.windows(2).enumerate() {
            let [old, new] = [pair[0], pair[1]];
            let pixels = feed(new, i + 1, video);
            let start = Instant::now();
            let outcome = session.append_frame(view(&pixels)).unwrap();
            times.push(start.elapsed().as_micros());
            top = top.min(new);
            bottom = bottom.max(new);
            let ok = match outcome {
                ScrollMatchOutcome::Stationary => old == new,
                ScrollMatchOutcome::Matched {
                    shift_px,
                    seam_in_prev,
                    seam_in_next,
                    ..
                } => {
                    shift_px as usize == new.abs_diff(old)
                        && seam_in_prev as usize + old == seam_in_next as usize + new
                }
                ScrollMatchOutcome::NoOverlap => false,
            };
            if ok
                && session.position() as usize == new - top
                && session.total_height() as usize == bottom - top + H
            {
                correct += 1;
            } else {
                eprintln!(
                    "{video:?} {old}->{new} {outcome:?} position={}",
                    session.position()
                );
            }
        }
        // Check the actual composite, including the rows added at the head.
        // The time shown inside the player can differ across exposures.
        let mut rows = session
            .strips()
            .iter()
            .flat_map(|s| s.pixels_rgba.as_chunks::<{ W * 4 }>().0);
        for origin in (top..bottom + H).step_by(H) {
            let expected = feed(origin, 0, video);
            for (i, row) in expected
                .as_chunks::<{ W * 4 }>()
                .0
                .iter()
                .take(bottom + H - origin)
                .enumerate()
            {
                let actual = rows.next().unwrap();
                let (left, right) = if (800..800 + video.1).contains(&(origin + i)) {
                    let left = (W - video.0) / 2;
                    (left * 4, (left + video.0) * 4)
                } else {
                    (W * 4, W * 4)
                };
                assert!(
                    actual[..left] == row[..left] && actual[right..] == row[right..],
                    "row {}",
                    origin + i
                );
            }
        }
        assert!(rows.next().is_none());
    }
    report("video", &mut times, correct);
}

#[test]
fn a_player_already_running_at_start_cannot_become_the_viewport() {
    let frame = |offset, tick| feed(offset, tick, (680, 455));
    let mut session = ScrollSession::new(view(&frame(700, 0)), 4000, false).unwrap();
    for tick in 1..=3 {
        assert_eq!(
            session.append_frame(view(&frame(700, tick))),
            Ok(ScrollMatchOutcome::Stationary)
        );
        assert_eq!(session.active_viewport(), None);
    }
    assert!(matches!(
        session.append_frame(view(&frame(310, 4))),
        Ok(ScrollMatchOutcome::Matched { shift_px: 390, .. })
    ));
    assert!(session.last_growth_at_head());
    assert_eq!(session.total_height() as usize, H + 390);
}

#[test]
fn motion_inside_a_player_cannot_scroll_a_blank_page() {
    let frame = |tick| {
        let mut pixels = feed(800, tick, (W, H));
        for (y, row) in pixels.as_chunks_mut::<{ W * 4 }>().0.iter_mut().enumerate() {
            if !(130..450).contains(&y) {
                row.fill(255);
                continue;
            }
            row[..160 * 4].fill(255);
            row[650 * 4..].fill(255);
            if (210..260).contains(&(y + tick * 8)) {
                for x in 240..560 {
                    row[x * 4..x * 4 + 3].fill(noise(x, y + tick * 8, 0));
                }
            }
        }
        pixels
    };
    let mut session = ScrollSession::new(view(&frame(0)), 4000, false).unwrap();
    assert!(!matches!(
        session.append_frame(view(&frame(1))).unwrap(),
        ScrollMatchOutcome::Matched { .. }
    ));
    assert_eq!(session.total_height(), H as u32);
}

#[test]
fn short_overlap_can_still_use_exact_columns_next_to_an_overlay() {
    let page = feed(800, 0, (W, H));
    let mut pixels = page.repeat(3);
    for (y, row) in pixels.as_chunks_mut::<{ W * 4 }>().0.iter_mut().enumerate() {
        for pixel in row.as_chunks_mut::<4>().0 {
            pixel[1] = y as u8;
            pixel[2] = (y >> 8) as u8;
        }
    }
    let mut session = ScrollSession::new(view(&pixels), 4000, false).unwrap();
    session.append_frame(view(&pixels[40 * W * 4..])).unwrap();
    assert_eq!(session.position(), 40);
    let mut frame = pixels[580 * W * 4..].to_vec();
    for y in 4..20 {
        frame[(y * W + 365) * 4..(y * W + 425) * 4].fill(255);
    }
    assert!(matches!(
        session.append_frame(view(&frame)),
        Ok(ScrollMatchOutcome::Matched { shift_px: 540, .. })
    ));
}

#[test]
fn unrelated_frames_after_a_long_scroll_never_grow_the_page() {
    let mut session = ScrollSession::new(view(&feed(1500, 0, (0, 0))), 4000, false).unwrap();
    for offset in (1700..=3300).step_by(200) {
        assert!(matches!(
            session.append_frame(view(&feed(offset, 0, (0, 0)))),
            Ok(ScrollMatchOutcome::Matched { .. })
        ));
    }
    for (label, video) in [("no_overlap", true), ("distant_feed", false)] {
        let mut times = Vec::new();
        let mut correct = 0;
        for tick in 1..=12 {
            let pixels = if video {
                feed(800, tick, (W, H))
            } else {
                feed(4950 + tick * 50, 0, (0, 0))
            };
            let start = Instant::now();
            let result = session.append_frame(view(&pixels)).unwrap();
            times.push(start.elapsed().as_micros());
            correct += usize::from(result == ScrollMatchOutcome::NoOverlap);
        }
        assert_eq!(session.total_height() as usize, H + 1800);
        report(label, &mut times, correct);
    }
}
