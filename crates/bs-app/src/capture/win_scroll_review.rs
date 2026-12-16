use super::*;
use bs_capture::{
    CaptureRenderer,
    overlay_ui::{Pixmap, scroll_preview},
};
use bs_core::{AnnotationDocument, AnnotationItem, AnnotationKind, AnnotationStyle, RgbaColor};
use std::{fs, path::Path};

#[path = "win_scroll_modal_review.rs"]
mod modal;

fn inspect_scroll(session: ScrollSession, path: Option<&Path>) -> CommitResult {
    assert!(
        path.is_none(),
        "review must never write outside its fixture"
    );
    Ok(Outcome::Complete(session))
}

#[test]
fn a_late_limit_or_reconnected_height_needs_a_fresh_confirmation() {
    let h = 49_960;
    for mode in [
        Mode::Limit,
        Mode::NoOverlap,
        Mode::Interrupted,
        Mode::CopyFailed,
        Mode::SaveFailed,
    ] {
        assert!(!mode.can_finish(None, h));
        assert!(!mode.can_finish(Some((Mode::Manual, h)), h));
        assert!(!mode.can_finish(Some((mode, h - 3)), h));
        assert!(mode.can_finish(Some((mode, h)), h));
    }
    assert!(!Mode::Limit.can_finish(Some((Mode::NoOverlap, h)), h));
    assert!(Mode::Manual.can_finish(Some((Mode::NoOverlap, h)), h + 38));
}

#[test]
fn a_disabled_session_never_opens_or_exports_to_a_file_or_clipboard() {
    let guard = SessionGuard::expired();
    let dir = tempfile::tempdir().unwrap();
    let stopped = run_session(
        IntRect::new(0, 0, 640, 480),
        IntRect::new(0, 0, 10, 10),
        dir.path(),
        false,
        false,
        guard,
        |_, _| panic!("expired session committed"),
    )
    .unwrap();
    assert!(matches!(stopped, Outcome::Cancelled));
    let frame = canvas(10, 10, [19, 20, 21, 255]);
    let session = ScrollSession::new(view(&frame), MAX_SCROLL_HEIGHT, false).unwrap();
    let (session, save) =
        export_scroll(session, Some(&dir.path().join("cutoff.png")), false, guard);
    assert!(save.is_err());
    assert_eq!(dir.path().read_dir().unwrap().count(), 0);
    let (session, result) = export_with(session, None, false, guard, |_| {
        panic!("disabled session attempted to copy");
    });
    assert!(result.is_err());
    assert_eq!(materialize(&session).rgba, frame.rgba);
}

#[test]
fn clipboard_failure_keeps_the_same_pixels_for_one_explicit_retry() {
    let guard = SessionGuard::default();
    let frame = canvas(32, 60, [17, 55, 88, 255]);
    let session = ScrollSession::new(view(&frame), MAX_SCROLL_HEIGHT, false).unwrap();
    let mut attempts = 0;
    let mut deliver = |out: &CapturedFrame| {
        attempts += 1;
        assert_eq!(out.rgba, frame.rgba);
        if attempts == 1 {
            Err("clipboard busy".to_string())
        } else {
            Ok(())
        }
    };
    let (session, failed) = export_with(session, None, false, guard, &mut deliver);
    assert!(failed.is_err());
    let (_, retried) = export_with(session, None, false, guard, deliver);
    assert_eq!(retried.unwrap(), copied(false));
    assert_eq!(attempts, 2);
}

#[test]
fn manual_idle_and_automatic_bottom_keep_the_session_open() {
    let idle = Sample::Frame(ScrollMatchOutcome::Stationary);
    let mut mode = Mode::Manual;
    for _ in 0..20 {
        mode.accepted(idle, true);
    }
    assert_eq!(mode, Mode::Manual);
    mode.toggle();
    assert!(mode.automatic());
    mode.accepted(Sample::Frame(ScrollMatchOutcome::NoOverlap), true);
    assert!(mode.automatic());
    mode.accepted(idle, true);
    let point = IntPoint::new(10, 20);
    let mut cycle = WheelCycle::new(vec![point]);
    let start = Instant::now();
    assert_eq!(
        cycle.advance(start, 400, 400, false),
        wheel::Action::Wheel(point, wheel::Method::Posted, -120)
    );
    cycle.observe(start + SAMPLE_INTERVAL, Sample::AlreadyCaptured);
    let confirmed = start + WHEEL_INTERVAL;
    cycle.observe(confirmed, idle);
    assert_eq!(
        cycle.advance(confirmed, 400, 400, false),
        wheel::Action::Wheel(point, wheel::Method::Posted, -120)
    );
    for ms in [150, 300, 450, 1000] {
        let now = confirmed + Duration::from_millis(ms);
        cycle.observe(now - SAMPLE_INTERVAL, idle);
        assert_eq!(cycle.advance(now, 400, 400, false), wheel::Action::Wait);
        cycle.observe(now, idle);
        let expected = if ms == 1000 {
            wheel::Action::Bottom
        } else {
            wheel::Action::Wheel(point, wheel::Method::Posted, -120)
        };
        assert_eq!(cycle.advance(now, 400, 400, false), expected);
    }
    mode = Mode::Bottom;
    mode.accepted(idle, true);
    assert_eq!(mode, Mode::Bottom);
    mode.accepted(
        Sample::Frame(ScrollMatchOutcome::Matched {
            seam_in_prev: 100,
            seam_in_next: 30,
            shift_px: 70,
            score: 1.,
        }),
        true,
    );
    assert_eq!(mode, Mode::Manual);
    mode.toggle();
    mode.toggle();
    assert_eq!(mode, Mode::Paused);
    mode.accepted(Sample::Frame(ScrollMatchOutcome::NoOverlap), true);
    assert_eq!(mode, Mode::NoOverlap);
    mode.accepted(Sample::Limit, false);
    mode.toggle();
    assert_eq!(mode, Mode::Limit);
}

#[test]
fn quiet_posts_probe_system_input_and_alternate_points_before_pausing() {
    use wheel::{Action, Method};
    let region = IntRect::new(-40, 50, 200, 400);
    let cursor = IntPoint::new(20, 130);
    let viewport = IntRect::new(50, 60, 100, 140);
    let area = wheel::target_area(region, Some(viewport));
    let center = IntPoint::new(60, 180);
    let targets = wheel::targets(area, Some(cursor), &[IntRect::new(-40, 240, 140, 30)]);
    assert_eq!(targets[..2], [cursor, center]);
    assert!(!targets.contains(&IntPoint::new(60, 250)));
    let outside = IntPoint::new(-20, 90);
    assert!(!wheel::targets(area, Some(outside), &[]).contains(&outside));
    let start = Instant::now();
    let mut cycle = WheelCycle::new(vec![cursor, center]);
    let expected = [
        Action::Wheel(cursor, Method::Posted, -120),
        Action::Wheel(cursor, Method::System, -120),
        Action::Wheel(center, Method::Posted, -120),
        Action::Wheel(center, Method::System, -120),
        Action::Unavailable,
    ];
    for (attempt, action) in expected.into_iter().enumerate() {
        let now = start + wheel::FIRST_RESPONSE * attempt as u32;
        if attempt == 1 {
            assert_eq!(
                cycle.advance(start + WHEEL_INTERVAL, 400, 400, false),
                Action::Wait
            );
        }
        cycle.observe(now, Sample::Unchanged);
        let dispatched = cycle.advance(now, 400, 400, false);
        assert_eq!(dispatched, action);
        if let Action::Wheel(park, Method::System, -120) = dispatched
            && park != cursor
        {
            cycle.parked(now);
            assert_eq!(
                cycle.advance(now + SAMPLE_INTERVAL, 400, 400, false),
                Action::Wait
            );
            assert_eq!(
                cycle.advance(now + SAMPLE_INTERVAL * 2, 400, 400, false),
                action
            );
            // While parked, the center stays the anchor across samples.
            // Once released, a move from the original cursor still counts.
            assert!(!WheelTakeover::moved_from(park, center));
            assert!(WheelTakeover::moved_from(
                park,
                IntPoint::new(center.x + 12, center.y)
            ));
            assert!(WheelTakeover::moved_from(cursor, center));
            cycle.observe(now + SAMPLE_INTERVAL * 3, Sample::Unchanged);
            continue;
        }
        cycle.observe(now + SAMPLE_INTERVAL, Sample::Unchanged);
    }
    let mut mode = Mode::Unavailable;
    assert!(mode.hint(false).contains("手动"));
    assert!(mode.hint(true).contains("manually"));
    mode.accepted(Sample::AlreadyCaptured, true);
    assert_eq!(mode, Mode::Manual);
}

#[test]
fn automatic_wheel_reaches_narrow_side_panes_without_hitting_controls() {
    let region = IntRect::new(-1200, 10, 1200, 800);
    let right_pane = IntRect::new(-200, 110, 180, 600);
    let bar = IntRect::new(-180, 350, 170, 100);
    let points = wheel::targets(wheel::target_area(region, None), None, &[bar]);
    assert!(points.iter().any(|&point| right_pane.contains(point)));
    assert!(
        points
            .iter()
            .all(|&point| region.contains(point) && !bar.contains(point))
    );
}

#[test]
fn successful_wheel_tunes_against_inner_height() {
    let point = IntPoint::new(10, 20);
    let start = Instant::now();
    let mut cycle = WheelCycle::new(vec![point]);
    cycle.advance(start, 742, 742, false);
    cycle.observe(
        start + SAMPLE_INTERVAL,
        Sample::Frame(ScrollMatchOutcome::Matched {
            shift_px: 140,
            seam_in_prev: 240,
            seam_in_next: 100,
            score: 1.,
        }),
    );
    cycle.observe(start + WHEEL_INTERVAL, Sample::Unchanged);
    assert_eq!(
        cycle.advance(start + WHEEL_INTERVAL, 882, 250, false),
        wheel::Action::Wheel(point, wheel::Method::Posted, -90)
    );
}

fn canvas(width: u32, height: u32, color: [u8; 4]) -> CapturedFrame {
    CapturedFrame {
        width,
        height,
        rgba: color.repeat((width * height) as usize),
    }
}

fn block(frame: &mut CapturedFrame, r: IntRect, color: [u8; 4]) {
    let stride = frame.width as usize * 4;
    for y in r.y as usize..r.bottom() as usize {
        let x = y * stride + r.x as usize * 4;
        for pixel in frame.rgba[x..x + r.width as usize * 4]
            .as_chunks_mut::<4>()
            .0
        {
            *pixel = color;
        }
    }
}

fn text(doc: &mut AnnotationDocument, x: i32, y: i32, size: f32, text: &str, rgb: [u8; 3]) {
    let [r, g, b] = rgb;
    doc.push_gesture(AnnotationItem {
        id: doc.items().len() as u64 + 1,
        kind: AnnotationKind::Text {
            origin: IntPoint::new(x, y),
            text: text.into(),
            font_size: size,
        },
        style: AnnotationStyle {
            color: RgbaColor { r, g, b, a: 255 },
            ..Default::default()
        },
    });
}

fn page() -> CapturedFrame {
    let mut page = canvas(820, 2456, [246, 248, 247, 255]);
    let mut doc = AnnotationDocument::default();
    block(
        &mut page,
        IntRect::new(0, 0, 820, 174),
        [231, 241, 236, 255],
    );
    text(&mut doc, 44, 28, 17., "WEEKEND FIELD GUIDE", [38, 99, 76]);
    text(
        &mut doc,
        44,
        55,
        43.,
        "A walk along the coast",
        [26, 48, 41],
    );
    text(
        &mut doc,
        45,
        116,
        19.,
        "Four stops from the harbour to the headland",
        [71, 93, 84],
    );
    let sections = [
        (
            "Harbour steps",
            "Start at the old harbour and follow the stone steps.",
            [189, 216, 211, 255],
        ),
        (
            "Salt marsh",
            "Turn inland where the path crosses the tidal channel.",
            [216, 226, 186, 255],
        ),
        (
            "Lighthouse point",
            "Take the western fork to reach the lighthouse.",
            [222, 201, 170, 255],
        ),
        (
            "Cliff gardens",
            "Return through the gardens and the upper promenade.",
            [204, 209, 229, 255],
        ),
    ];
    for (i, (title, description, accent)) in sections.into_iter().enumerate() {
        let y = 192 + i as i32 * 551;
        block(
            &mut page,
            IntRect::new(28, y, 764, 515),
            [255, 255, 255, 255],
        );
        block(&mut page, IntRect::new(28, y, 764, 5), accent);
        text(
            &mut doc,
            54,
            y + 28,
            17.,
            &format!("STOP {:02}", i + 1),
            [38, 99, 76],
        );
        text(&mut doc, 54, y + 59, 32., title, [26, 48, 41]);
        text(&mut doc, 54, y + 115, 19., description, [54, 68, 63]);
        let details = [
            (
                "Surface",
                "Gravel and flat stones",
                "Stay on the marked route",
            ),
            (
                "Distance",
                "About 1.2 km to the next stop",
                "Allow 25 minutes",
            ),
            (
                "Shelter",
                "Limited cover along the coast",
                "Bring a windproof layer",
            ),
            (
                "Tide",
                "Higher water covers the low path",
                "Follow the upper trail",
            ),
            (
                "Access",
                "Steeper grades near the headland",
                "Steps at the harbour",
            ),
            ("Water", "Refill at the harbour entrance", "Carry a bottle"),
            (
                "Lookout",
                "Clear views across the bay",
                "Keep back from the edge",
            ),
            (
                "Return",
                "Waymarks point inland at the fork",
                "Follow the green markers",
            ),
        ];
        let mut top = y + 155;
        for (row, (key, value, note)) in details.into_iter().enumerate() {
            let height = 34 + (i * 13 + row * 11 + row * row * 3) % 12;
            let light = 228 + ((i * 17 + row * 7 + row * row) % 23) as u8;
            block(
                &mut page,
                IntRect::new(54, top, 710, height as i32 - 3),
                [light - 9, light, light - 3, 255],
            );
            text(&mut doc, 66, top + 8, 15., key, [31, 83, 64]);
            text(&mut doc, 194, top + 8, 15., value, [43, 57, 51]);
            text(&mut doc, 528, top + 8, 14., note, [61, 75, 69]);
            top += height as i32;
        }
    }
    CaptureRenderer::render_rgba(page.width, page.height, &mut page.rgba, &doc).unwrap();
    page
}

fn viewport(page: &CapturedFrame, y: u32, height: u32) -> FrameView<'_> {
    let stride = page.width as usize * 4;
    FrameView::rgba(
        page.width,
        height,
        &page.rgba[y as usize * stride..(y + height) as usize * stride],
    )
}

fn alpha_composite(frame: &mut CapturedFrame, at: IntRect, layer: &Pixmap) {
    let stride = frame.width as usize * 4;
    for (y, row) in layer.data().chunks_exact(at.width as usize * 4).enumerate() {
        let start = (at.y as usize + y) * stride + at.x as usize * 4;
        let target = &mut frame.rgba[start..start + row.len()];
        for (dst, src) in target
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(row.as_chunks::<4>().0)
        {
            let inverse = 255 - u16::from(src[3]);
            for c in 0..3 {
                dst[c] = (u16::from(src[c]) + (u16::from(dst[c]) * inverse + 127) / 255) as u8;
            }
        }
    }
}

fn affinity(window: &NativeWindow, expected: u32) {
    let mut mode = 0;
    assert_ne!(unsafe { GetWindowDisplayAffinity(window.0, &mut mode) }, 0);
    assert_eq!(mode, expected);
}

fn window_bounds(window: &NativeWindow) -> IntRect {
    let mut bounds = windows_sys::Win32::Foundation::RECT::default();
    assert_ne!(unsafe { GetWindowRect(window.0, &mut bounds) }, 0);
    IntRect::new(
        bounds.left,
        bounds.top,
        bounds.right - bounds.left,
        bounds.bottom - bounds.top,
    )
}

#[test]
fn live_masks_stay_outside_and_only_overlapping_cards_are_excluded() {
    let screen = IntRect::new(-20000, -20000, 1000, 700);
    let center = IntRect::new(screen.x + 250, screen.y + 140, 500, 320);
    for region in [center, IntRect::new(screen.x, screen.y, 500, 320), screen] {
        let mut layers = Layers::new(screen, screen, region, 1.).unwrap();
        let frame = canvas(region.width as _, region.height as _, [170, 180, 190, 255]);
        let stitched = ScrollSession::new(view(&frame), MAX_SCROLL_HEIGHT, false).unwrap();
        layers.render(Mode::Manual, None, Some(&stitched)).unwrap();
        for mask in &layers.masks {
            affinity(&mask.window, WDA_NONE);
            assert!(window_bounds(&mask.window).intersect(region).is_none());
        }
        for card in [&layers.hint, &layers.preview, &layers.bar] {
            assert_ne!(unsafe { IsWindowVisible(card.window.0) }, 0);
            let overlap = window_bounds(&card.window).intersect(region).is_some();
            if region == center {
                assert!(!overlap);
            }
            if region == screen {
                assert!(overlap);
            }
            affinity(
                &card.window,
                if overlap {
                    WDA_EXCLUDEFROMCAPTURE
                } else {
                    WDA_NONE
                },
            );
        }
        // The same card can move as the preview or hint changes size.
        let outside = IntRect::new(screen.right() + 1, screen.y, 32, 24);
        let inside = IntRect::new(region.x, region.y, 32, 24);
        for bounds in [inside, outside] {
            layers
                .preview
                .update(bounds, &[255; 32 * 24 * 4], 4)
                .unwrap();
            layers.preview.place_on_top(region).unwrap();
            affinity(
                &layers.preview.window,
                if bounds == inside {
                    WDA_EXCLUDEFROMCAPTURE
                } else {
                    WDA_NONE
                },
            );
        }
    }
}

#[test]
#[ignore = "briefly displays a test-owned backdrop on the interactive Windows desktop"]
fn overlapping_controls_leave_the_sampled_desktop_pixels_unchanged() {
    bs_platform::enable_per_monitor_dpi_awareness();
    let screen = IntRect::new(140, 140, 800, 480);
    let frame = canvas(800, 480, [171, 204, 186, 255]);
    let session = ScrollSession::new(view(&frame), MAX_SCROLL_HEIGHT, false).unwrap();
    let backdrop = CardWindow::new(screen, false).unwrap();
    backdrop.update(screen, &frame.rgba, 0).unwrap();
    backdrop.place_on_top(IntRect::default()).unwrap();
    backdrop.refresh();
    let settle = || {
        std::thread::sleep(Duration::from_millis(350));
        unsafe {
            DwmFlush();
        }
    };
    settle();
    let interior = IntRect::new(
        screen.x + 8,
        screen.y + 8,
        screen.width - 16,
        screen.height - 16,
    );
    let clean = capture(interior).unwrap();
    assert!(
        clean
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [171, 204, 186, 255])
    );
    let centered = IntRect::new(screen.x + 200, screen.y + 90, 400, 250);
    for region in [centered, screen] {
        let mut layers = Layers::new(screen, screen, region, 1.).unwrap();
        layers.show_masks().unwrap();
        layers.render(Mode::Manual, None, Some(&session)).unwrap();
        settle();
        for card in [&layers.bar, &layers.hint, &layers.preview] {
            affinity(
                &card.window,
                if region == screen {
                    WDA_EXCLUDEFROMCAPTURE
                } else {
                    WDA_NONE
                },
            );
            assert_ne!(unsafe { IsWindowVisible(card.window.0) }, 0);
        }
        let sample = if region == screen { interior } else { region };
        let actual = capture(sample).unwrap();
        assert!(
            actual
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [171, 204, 186, 255]),
            "helper or shadow pixels entered the capture region {region:?}"
        );
    }
}

// Interactive driver supplies a private scrollable page at these coordinates.
#[test]
fn interactive_scroll_session() {
    let Ok(action) = std::env::var("BABELSNAP_REVIEW_SCROLL_INPUT") else {
        return;
    };
    bs_platform::enable_per_monitor_dpi_awareness();
    let region = IntRect::new(320, 260, 640, 320);
    let fixture_pid = matches!(action.as_str(), "fixture" | "cycles" | "retry").then(|| {
        let pid: u32 = std::env::var("BABELSNAP_SCROLL_FIXTURE_PID")
            .unwrap()
            .parse()
            .unwrap();
        assert_ne!(pid, 0);
        pid
    });
    let start = || {
        if let Some(pid) = fixture_pid {
            for x in [region.x, region.x + 320, region.right() - 1] {
                for y in [region.y, region.y + 160, region.bottom() - 1] {
                    let window = unsafe { WindowFromPoint(POINT { x, y }) };
                    let mut owner = 0;
                    unsafe { GetWindowThreadProcessId(window, &mut owner) };
                    assert_eq!(owner, pid, "fixture obscured");
                }
            }
        }
        let mut attempts = 0;
        let result = run_session(
            IntRect::new(100, 100, 1280, 750),
            region,
            &std::env::temp_dir(),
            fixture_pid.is_some(),
            false,
            SessionGuard::default(),
            |session, path| {
                attempts += 1;
                if action == "retry" && attempts == 1 {
                    return Err(Box::new(session));
                }
                inspect_scroll(session, path)
            },
        )
        .unwrap();
        if action == "retry" {
            assert_eq!(attempts, 2);
        }
        result
    };
    if action == "cycles" {
        for index in 0..100 {
            match (index % 2, start()) {
                (0, Outcome::Cancelled) => {}
                (1, Outcome::Complete(s)) => assert_eq!(s.total_height(), 320),
                _ => panic!("unexpected repeated capture outcome at {index}"),
            }
            eprintln!("scroll_cycle_completed={}", index + 1);
        }
        return;
    }
    let result = start();
    match (action.as_str(), result) {
        ("fixture" | "retry", Outcome::Complete(s)) => {
            let temporary = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../.tmp")
                .canonicalize()
                .unwrap();
            let directory =
                std::path::PathBuf::from(std::env::var_os("BABELSNAP_SCROLL_FIXTURE_DIR").unwrap())
                    .canonicalize()
                    .unwrap();
            assert!(directory.starts_with(temporary));
            let expected: u32 = std::env::var("BABELSNAP_SCROLL_FIXTURE_HEIGHT")
                .unwrap()
                .parse()
                .unwrap();
            let tick = Instant::now();
            CaptureRenderer::render_scroll(
                fs::File::create_new(directory.join("result.png")).unwrap(),
                &s,
                &AnnotationDocument::default(),
            )
            .unwrap();
            eprintln!(
                "export_us={} width={} height={} frames={}",
                tick.elapsed().as_micros(),
                s.width(),
                s.total_height(),
                s.frame_count()
            );
            assert_eq!((s.width(), s.total_height()), (640, expected));
        }
        ("complete", Outcome::Complete(s)) => assert_eq!((s.width(), s.total_height()), (640, 800)),
        ("cancel", Outcome::Cancelled) => {}
        _ => panic!("unexpected scroll review outcome"),
    }
}

#[test]
fn export_scroll_review_pngs() {
    let export = std::env::var("BABELSNAP_EXPORT_SCROLL_PNG");
    if !matches!(export.as_deref(), Ok("1" | "044")) {
        return;
    }
    bs_platform::enable_per_monitor_dpi_awareness();
    let screen = IntRect::new(0, 0, 1340, 860);
    let region = IntRect::new(252, 204, 820, 476);
    let page = page();
    let view_height = region.height as u32;
    let mut stitched =
        ScrollSession::new(viewport(&page, 0, view_height), MAX_SCROLL_HEIGHT, false).unwrap();
    let task_044 = export.as_deref() == Ok("044");
    let scale = if task_044 {
        monitor_scale(POINT {
            x: region.x,
            y: region.y,
        })
    } else {
        1.
    };
    let mut layers = Layers::new(screen, screen, region, scale).unwrap();
    for window in layers.masks.iter().map(|p| &p.window).chain([
        &layers.bar.window,
        &layers.hint.window,
        &layers.preview.window,
    ]) {
        affinity(window, WDA_NONE);
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(if task_044 {
        "../../.tmp/review-044"
    } else {
        "../../.tmp/review-scroll"
    });
    fs::create_dir_all(&dir).unwrap();
    let mut previous = 0;
    for (file, end, final_mode) in [
        ("01-scroll-live-preview-and-bar.png", 540, Mode::Manual),
        (
            "02-scroll-bottom-reached.png",
            page.height - view_height,
            Mode::Bottom,
        ),
    ] {
        while previous < end {
            previous = (previous + 120).min(end);
            let result = stitched
                .append_frame(viewport(&page, previous, view_height))
                .unwrap();
            assert!(
                matches!(result, ScrollMatchOutcome::Matched { .. }),
                "row {previous}: {result:?}"
            );
        }
        assert_eq!(stitched.total_height(), end + view_height);
        let mode = final_mode;
        let mut desktop = canvas(screen.width as _, screen.height as _, [206, 222, 217, 255]);
        block(
            &mut desktop,
            IntRect::new(210, 66, 920, 759),
            [248, 250, 249, 255],
        );
        block(
            &mut desktop,
            IntRect::new(210, 66, 920, 82),
            [233, 240, 238, 255],
        );
        let mut chrome = AnnotationDocument::default();
        text(
            &mut chrome,
            242,
            89,
            22.,
            "Coastal walks / Field guide",
            [29, 58, 48],
        );
        CaptureRenderer::render_rgba(desktop.width, desktop.height, &mut desktop.rgba, &chrome)
            .unwrap();
        let mut clean = desktop.clone();
        for panel in &layers.masks {
            let mut area = rect(panel.area);
            unsafe {
                GetWindowRect(panel.window.0, &mut area);
            }
            let r = IntRect::new(
                area.left,
                area.top,
                area.right - area.left,
                area.bottom - area.top,
            )
            .clamp_to(screen);
            let pm = Pixmap::new(r.width as _, r.height as _).unwrap();
            if panel.color == 0 {
                let mut pm = pm;
                for pixel in pm.data_mut().as_chunks_mut::<4>().0 {
                    pixel[3] = 128;
                }
                alpha_composite(&mut desktop, r, &pm);
            } else {
                block(&mut desktop, r, bs_capture::overlay_ui::palette::ACCENT);
            }
        }
        let stride = desktop.width as usize * 4;
        let row_bytes = region.width as usize * 4;
        let start = previous as usize * row_bytes;
        for (y, row) in page.rgba[start..]
            .chunks_exact(row_bytes)
            .take(view_height as usize)
            .enumerate()
        {
            let xy = (region.y as usize + y) * stride + region.x as usize * 4;
            desktop.rgba[xy..xy + row_bytes].copy_from_slice(row);
            clean.rgba[xy..xy + row_bytes].copy_from_slice(row);
        }
        let bar = layers
            .layout
            .render(&mut layers.painter, mode.automatic(), None)
            .unwrap();
        let hint = scroll_hint(
            &mut layers.painter,
            region,
            screen,
            layers.layout.bounds,
            layers.scale,
            mode.hint(false),
        )
        .unwrap();
        let preview = scroll_preview(
            &mut layers.painter,
            &stitched,
            region,
            screen,
            layers.layout.bounds,
            Some(hint.0),
            layers.scale,
        )
        .unwrap();
        // Provide our own opaque background. The review never needs user content.
        let backdrop = task_044.then(|| {
            let card = CardWindow::new(screen, false).unwrap();
            assert_ne!(
                unsafe { SetWindowDisplayAffinity(card.window.0, WDA_NONE) },
                0
            );
            card.update(screen, &clean.rgba, 0).unwrap();
            card.place_on_top(IntRect::default()).unwrap();
            card.refresh();
            unsafe { DwmFlush() };
            card
        });
        layers.show_masks().unwrap();
        layers.render(mode, None, Some(&stitched)).unwrap();
        for (card, at, mut pixels) in [
            (&layers.preview, preview.0, preview.1),
            (&layers.hint, hint.0, hint.1),
            (&layers.bar, layers.layout.bounds, bar),
        ] {
            unsafe {
                let hwnd = card.window.0;
                assert_ne!(IsWindowVisible(hwnd), 0);
                let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
                let expected = if hwnd == layers.bar.window.0 {
                    WS_EX_LAYERED
                } else {
                    WS_EX_LAYERED | WS_EX_TRANSPARENT
                };
                assert_eq!(style & (WS_EX_LAYERED | WS_EX_TRANSPARENT), expected);
                if hwnd != layers.bar.window.0 {
                    let region = CreateRectRgn(0, 0, 0, 0);
                    assert!(GetWindowRgn(hwnd, region) > 0);
                    // Hint and preview use HWND regions; the toolbar already has raster alpha.
                    for (i, p) in pixels
                        .data_mut()
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .enumerate()
                    {
                        if PtInRegion(region, i as i32 % at.width, i as i32 / at.width) == 0 {
                            *p = [0; 4];
                        }
                    }
                    DeleteObject(region);
                }
            }
            alpha_composite(&mut desktop, at, &pixels);
        }
        if let Some(backdrop) = backdrop {
            // Only the selected rectangle feeds the stitcher. Everything outside
            // it, including the masks and controls, is visible to other tools.
            unsafe { DwmFlush() };
            let captured = capture(region).unwrap();
            for (y, row) in captured
                .rgba
                .chunks_exact(region.width as usize * 4)
                .enumerate()
            {
                let start =
                    ((y + region.y as usize) * clean.width as usize + region.x as usize) * 4;
                assert_eq!(row, &clean.rgba[start..start + row.len()]);
            }
            // Let DWM complete its visibility transitions before sampling.
            std::thread::sleep(std::time::Duration::from_millis(300));
            unsafe { DwmFlush() };
            let actual = capture(screen).unwrap();
            let rgb = |x: i32, y: i32| {
                let i = (y as usize * actual.width as usize + x as usize) * 4;
                &actual.rgba[i..i + 3]
            };
            assert_eq!(
                rgb(region.x - 1, region.y + 30),
                &bs_capture::overlay_ui::palette::ACCENT[..3]
            );
            assert!(rgb(30, 30).iter().all(|&c| c < 130));

            for card in [&layers.preview, &layers.hint, &layers.bar] {
                let mut bounds = windows_sys::Win32::Foundation::RECT::default();
                assert_ne!(unsafe { GetWindowRect(card.window.0, &mut bounds) }, 0);
                let mut matching = 0;
                let mut count = 0;
                for y in bounds.top + 4..bounds.bottom - 4 {
                    for x in bounds.left + 4..bounds.right - 4 {
                        let i = (y as usize * clean.width as usize + x as usize) * 4;
                        matching += usize::from(actual.rgba[i..i + 3] == desktop.rgba[i..i + 3]);
                        count += 1;
                    }
                }
                assert!(
                    matching * 100 >= count * 97,
                    "card pixels: {matching}/{count}"
                );
            }
            desktop = actual;
            drop(backdrop);
        }
        layers.hide();
        crate::capture::image::encode(
            fs::File::create(dir.join(if task_044 {
                "04-scroll-visible-bar.png"
            } else {
                file
            }))
            .unwrap(),
            &desktop,
        )
        .unwrap();
        if task_044 {
            break;
        }
    }
}

#[test]
fn chat_scroll_desktop_review() {
    let Ok(output) = std::env::var("BABELSNAP_REVIEW_CHAT_OUTPUT") else {
        return;
    };
    bs_platform::enable_per_monitor_dpi_awareness();
    let rect: Vec<i32> = std::env::var("BABELSNAP_REVIEW_CHAT_RECT")
        .unwrap()
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    let desktop = PlatformBundle.virtual_desktop_bounds().unwrap();
    let region = IntRect::new(rect[0], rect[1], rect[2], rect[3]);
    let Outcome::Complete(session) = run_session(
        desktop,
        region,
        &std::env::temp_dir(),
        true,
        false,
        SessionGuard::default(),
        inspect_scroll,
    )
    .unwrap() else {
        panic!("capture did not finish")
    };
    let f = materialize(&session);
    crate::capture::image::encode(fs::File::create(&output).unwrap(), &f).unwrap();
    fs::write(
        format!("{output}.log"),
        format!("{:#?}", session.debug_entries()),
    )
    .unwrap();
}
