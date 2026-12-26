use super::super::win_text::Surface;
use super::*;
use bs_platform::{DesktopSnapshot, PlatformBundle, ScreenCapturer};
use std::{fs, path::PathBuf, time::Instant};
use windows_sys::Win32::Graphics::Dwm::DwmFlush;

// Run on a fresh overlay thread per desktop grab, just like the coordinator.
// Only the benchmark requests compositor waits. No screenshots leave memory.
struct FrameProbe {
    start: Instant,
    next: usize,
    immediate_rect: IntRect,
    samples: Vec<(&'static str, f64)>,
}

thread_local! {
    static PROBE: std::cell::RefCell<Option<FrameProbe>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn stage(name: &'static str, start: Instant) {
    elapsed_stage(name, start.elapsed());
}

pub(crate) fn elapsed_stage(name: &'static str, elapsed: std::time::Duration) {
    PROBE.with_borrow_mut(|probe| {
        if let Some(p) = probe
            && matches!(p.next, 0 | 6)
        {
            p.samples.push((name, elapsed.as_secs_f64() * 1000.));
        }
    });
}

thread_local! {
    static FIRST_SELECTION: std::cell::Cell<Option<IntRect>> = const { std::cell::Cell::new(None) };
}

pub(super) fn expect_first_selection(rect: Option<IntRect>) -> Option<IntRect> {
    FIRST_SELECTION.replace(rect)
}

pub(super) fn after_paint(hwnd: HWND, s: &Editor, paint: Instant, canvas: &mut Canvas) {
    if let Some(expected) = FIRST_SELECTION.take() {
        assert_eq!(s.image.rect, expected);
        assert!(!s.dragging());
        let (rect, layout) = canvas.toolbar.as_ref().expect("toolbar on first paint");
        assert_eq!(*rect, expected);
        assert!(
            layout
                .cells
                .iter()
                .any(|cell| cell.enabled && cell.button == Button::Action(Action::Copy))
        );
        let frame = canvas.review_frame();
        for (p, _) in handles(expected) {
            let offset = (p.y as usize * frame.width as usize + p.x as usize) * 4;
            assert_eq!(
                &frame.rgba[offset..offset + 4],
                &bs_capture::overlay_ui::palette::ACCENT,
                "{p:?}"
            );
        }
    }
    PROBE.with_borrow_mut(|probe| {
        let Some(probe) = probe else { return };
        let submitted = Instant::now();
        let w = s.screen.width;
        let h = s.screen.height;
        let a = IntPoint::new(w / 6, h / 6);
        let b = IntPoint::new(w / 2, h / 2);
        let c = IntPoint::new(w / 2 + 15, h / 2 + 12);
        let edge = IntPoint::new(w - 1, h - 1);
        let rev = IntPoint::new(w / 10, h / 10);
        let steps = [
            ("first", IntRect::default(), false),
            ("press", IntRect::from_points(a, b), true),
            ("continuous", IntRect::from_points(a, c), true),
            ("edge", IntRect::from_points(a, edge), true),
            ("reversal", IntRect::from_points(a, rev), false),
            ("reselect", IntRect::from_points(b, c), false),
            ("immediate", probe.immediate_rect, false),
        ];
        let (name, rect, held) = steps[probe.next];
        assert_eq!((s.image.rect, s.dragging()), (rect, held), "{name}");
        assert_eq!(unsafe { DwmFlush() }, 0);
        let visible = probe.start.elapsed();
        if name == "immediate" {
            let [r, g, b, _] = bs_capture::overlay_ui::palette::ACCENT;
            let check = |target| unsafe {
                let dc = GetDC(target);
                let origin = if target == hwnd {
                    IntPoint::default()
                } else {
                    IntPoint::new(s.desktop.x, s.desktop.y)
                };
                let valid = handles(rect)
                    .iter()
                    .all(|(p, _)| GetPixel(dc, origin.x + p.x, origin.y + p.y) == rgb(r, g, b));
                ReleaseDC(target, dc);
                valid
            };
            assert_eq!(canvas.toolbar.as_ref().map(|(r, _)| *r), Some(rect));
            assert!(
                check(null_mut()),
                "missing desktop handles, window ok={}",
                check(hwnd)
            );
        }
        probe.samples.push((name, visible.as_secs_f64() * 1000.));
        if matches!(name, "first" | "immediate") {
            let ms = |t: Instant| (t - probe.start).as_secs_f64() * 1000.;
            let (gdi, render) = if name == "first" {
                ("first_gdi", "first_paint")
            } else {
                ("immediate_gdi", "immediate_paint")
            };
            probe.samples.push((gdi, ms(submitted)));
            probe.samples.push((render, ms(submitted) - ms(paint)));
        }
        if !matches!(name, "first" | "immediate") {
            probe.samples.push((
                match name {
                    "press" => "press_submit",
                    "edge" => "edge_submit",
                    "reversal" => "reversal_submit",
                    "reselect" => "reselect_submit",
                    _ => "continuous_submit",
                },
                (submitted - probe.start).as_secs_f64() * 1000.,
            ));
        }
        let post = |msg, p: IntPoint| {
            let xy = ((p.y as isize) << 16) | p.x as isize;
            assert_ne!(unsafe { PostMessageW(hwnd, msg, 0, xy) }, 0);
        };
        probe.start = Instant::now();
        match probe.next {
            0 => {
                post(WM_LBUTTONDOWN, a);
                post(WM_MOUSEMOVE, b);
            }
            1 => post(WM_MOUSEMOVE, c),
            2 => post(WM_MOUSEMOVE, edge),
            3 => post(WM_LBUTTONUP, rev),
            4 => {
                post(WM_RBUTTONDOWN, rev);
                post(WM_RBUTTONUP, rev);
                post(WM_LBUTTONDOWN, b);
                post(WM_LBUTTONUP, c);
            }
            _ => post(WM_CLOSE, a),
        }
        // SetCapture can synthesize a move at the physical cursor. Keep the
        // scripted batch and its paint contiguous in the posted-message queue.
        if probe.next < 5 {
            post(WM_PAINT, IntPoint::default());
        }
        probe.next += 1;
    });
}

#[test]
#[ignore = "interactive Release desktop benchmark, no image files"]
fn capture_session_benchmark() {
    use super::super::win_input::{EarlyInput, Pointer};
    bs_platform::enable_per_monitor_dpi_awareness();
    // A virtual-desktop fraction can fall in a gap between monitors.
    // Keep all eight desktop probes on one real display.
    let monitor = monitor_bounds(IntRect::new(0, 0, 1, 1), IntRect::default());
    assert!(!monitor.is_empty());
    let point = move |k| {
        IntPoint::new(
            monitor.x + monitor.width / k,
            monitor.y + monitor.height / k,
        )
    };
    let baseline = std::env::var_os("BABELSNAP_BENCH_SEPARATE_DIB").is_some();
    let mut all = std::collections::BTreeMap::<_, Vec<f64>>::new();
    for round in 0..22 {
        for immediate in [false, true] {
            assert_eq!(unsafe { DwmFlush() }, 0);
            let start = Instant::now();
            let samples = std::thread::spawn(move || {
                bs_capture::overlay_ui::OverlayPainter::prepare_fonts();
                let (snap, prepared, targets) = if baseline {
                    (
                        PlatformBundle.capture_virtual_desktop_rgba().unwrap(),
                        None,
                        None,
                    )
                } else {
                    let (snap, surface, targets) = Canvas::grab(Trace::default()).unwrap();
                    (snap, Some(surface), Some(targets))
                };
                let d = snap.bounds;
                let grab = start.elapsed();
                let mut e = Editor::new(Source::Desktop(snap), d, String::new());
                e.candidates = targets.unwrap_or_else(|| bs_platform::capture_window_candidates(d));
                let candidates = start.elapsed() - grab;
                let window = NativeWindow::popup(d, WS_EX_NOACTIVATE).unwrap();
                let created = start.elapsed() - grab - candidates;
                let canvas = prepared.unwrap_or_else(|| Canvas::new(e.screen).unwrap());
                e.first_frame = Some(Trace::default());
                if immediate {
                    let event = |message, k| Pointer {
                        message,
                        point: point(k),
                    };
                    e.early = Some(EarlyInput::replay(vec![
                        event(WM_LBUTTONDOWN, 6),
                        event(WM_MOUSEMOVE, 3),
                        event(WM_LBUTTONUP, 2),
                    ]));
                }
                PROBE.replace(Some(FrameProbe {
                    start,
                    next: if immediate { 6 } else { 0 },
                    immediate_rect: IntRect::from_points(
                        IntPoint::new(point(6).x - d.x, point(6).y - d.y),
                        IntPoint::new(point(2).x - d.x, point(2).y - d.y),
                    ),
                    samples: vec![
                        ("create", created.as_secs_f64() * 1000.),
                        ("grab", grab.as_secs_f64() * 1000.),
                        ("candidates", candidates.as_secs_f64() * 1000.),
                        (
                            "setup",
                            (start.elapsed() - grab - candidates).as_secs_f64() * 1000.,
                        ),
                    ],
                }));
                let showing = Instant::now();
                window.show(false);
                stage("show", showing);
                unsafe { InvalidateRect(window.0, null(), 0) };
                let output = message_loop(e, &window, canvas, None, |_, _, _| panic!()).unwrap();
                assert!(output.is_none());
                let probe = PROBE.take().unwrap();
                assert_eq!(probe.next, if immediate { 7 } else { 6 });
                probe.samples
            })
            .join()
            .unwrap();
            if round >= 2 {
                for (name, value) in samples {
                    all.entry(name).or_default().push(value);
                }
            }
        }
    }
    for (name, mut samples) in all {
        samples.sort_by(f64::total_cmp);
        let n = samples.len();
        eprintln!(
            "{name} n={n} median={:.3} p95={:.3} ms",
            samples[n.div_ceil(2) - 1],
            samples[(95 * n).div_ceil(100) - 1]
        );
    }
}

#[test]
fn exported_crop_keeps_original_rgba_after_mask_and_toolbar_paints() {
    let bounds = IntRect::new(-811, -90, 901, 501);
    let mut editor = fixture(bounds);
    let rect = IntRect::new(153, 75, 419, 265);
    let expected = CapturedFrame {
        width: rect.width as u32,
        height: rect.height as u32,
        rgba: match &editor.image.source {
            Source::Desktop(snap) => snap
                .rgba
                .chunks_exact(bounds.width as usize * 4)
                .skip(rect.y as usize)
                .take(rect.height as usize)
                .flat_map(|line| {
                    line[rect.x as usize * 4..rect.right() as usize * 4]
                        .iter()
                        .copied()
                })
                .collect(),
            _ => unreachable!(),
        },
    };
    let mut png = Vec::new();
    super::super::image::encode(&mut png, &expected).unwrap();
    let target = Surface::new(bounds.width, bounds.height).unwrap();
    let mut canvas = Canvas::simulated_grab(&editor);
    editor.candidates.clear();
    canvas.paint_test_frame(target.dc, &editor, true);
    editor.image.rect = rect;
    canvas.paint_test_frame(target.dc, &editor, true);
    drop(canvas);
    let mut saved = Vec::new();
    editor.image.write(&mut saved).unwrap();
    assert!(png == saved);
    let action = editor.action_frame().unwrap();
    let crop = editor.image.materialize().unwrap();
    for frame in [&*action, &crop] {
        assert_eq!(
            (frame.width, frame.height),
            (expected.width, expected.height)
        );
        assert!(frame.rgba == expected.rgba);
    }
}

#[test]
fn raw_desktop_mask_matches_full_paint_across_lens_moves_and_early_release() {
    let desktop = IntRect::new(-901, -480, 901, 481);
    let mut e = fixture(desktop);
    let mut reference = Surface::new(desktop.width, desktop.height).unwrap();
    let mut actual = Surface::new(desktop.width, desktop.height).unwrap();
    let selected = IntRect::new(113, 97, 515, 245);
    for initial in [IntRect::default(), selected] {
        let mut dirty = Canvas::simulated_grab(&e);
        let mut full = Canvas::new(e.screen).unwrap();
        for (x, y, rect) in [
            (210, 100, initial),
            (250, 120, initial),
            (582, 295, initial),
            (899, 480, IntRect::default()),
            (628, 342, selected),
        ] {
            e.image.rect = rect;
            e.pointer = IntPoint::new(x, y);
            full.paint_test_frame(reference.dc, &e, false);
            dirty.paint_test_frame(actual.dc, &e, true);
            assert!(
                actual.pixels() == reference.pixels(),
                "initial={initial:?} point={x},{y}"
            );
            assert!(!dirty.repair_exposure(actual.dc).unwrap());
        }
    }
}

#[test]
fn repeated_overlay_cleanup() {
    use windows_sys::Win32::System::Threading::{
        GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources,
    };

    // Counts are process-wide. Isolate this assertion from concurrently running UI tests.
    const CHILD: &str = "BS_OVERLAY_CLEANUP_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = concat!(module_path!(), "::repeated_overlay_cleanup");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name.split_once("::").unwrap().1, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
        return;
    }
    let counts = || unsafe {
        let process = GetCurrentProcess();
        (
            GetGuiResources(process, GR_GDIOBJECTS),
            GetGuiResources(process, GR_USEROBJECTS),
        )
    };
    let exits = [
        None,
        Some(Action::Pin),
        Some(Action::Copy),
        Some(Action::Save),
    ];
    let cycle = |exit| {
        let area = IntRect::new(0, 0, 960, 540);
        let window = NativeWindow::popup(area, WS_EX_NOACTIVATE).unwrap();
        let mut editor = fixture(area);
        let mut dib = bs_platform::CaptureSurface::blank(area.width, area.height).unwrap();
        dib.pixels().fill(0x7b);
        let dc = dib.dc();
        let bitmap = unsafe { GetCurrentObject(dc, OBJ_BITMAP as _) };
        assert!(!bitmap.is_null());
        // GetObjectType can still report the encoded type of a deleted handle.
        let bitmap_size = || unsafe {
            let mut info = BITMAP::default();
            GetObjectW(bitmap, size_of::<BITMAP>() as _, (&raw mut info).cast())
        };
        assert_eq!(bitmap_size(), size_of::<BITMAP>() as i32);
        let mut canvas = Canvas::with_surface(area, dib).unwrap();
        let target = Surface::new(area.width, area.height).unwrap();
        canvas.paint_test_frame(target.dc, &editor, true);
        editor.image.rect = IntRect::new(100, 80, 500, 250);
        let frame = editor.action_frame().unwrap();
        let weak = Arc::downgrade(&frame);
        editor.cache_translation(Arc::unwrap_or_clone(frame), ReadyText::sample(0));
        canvas.paint_test_frame(target.dc, &editor, true);
        if let Some(action) = exit {
            let r = editor
                .toolbar()
                .cells
                .into_iter()
                .find(|cell| cell.button == Button::Action(action) && cell.enabled)
                .unwrap()
                .area;
            let xy = ((r.y + r.height / 2) << 16) | (r.x + r.width / 2);
            for msg in [WM_LBUTTONDOWN, WM_LBUTTONUP] {
                assert_ne!(unsafe { PostMessageW(window.0, msg, 0, xy as isize) }, 0);
            }
        }
        assert_ne!(unsafe { PostMessageW(window.0, WM_CLOSE, 0, 0) }, 0);
        let output = message_loop(editor, &window, canvas, None, |_, image, _| {
            assert_eq!(image.materialize()?.rgba.len(), 500 * 250 * 4);
            Ok(Export::Done)
        })
        .unwrap();
        assert_eq!(output.map(|(action, _)| action), exit);
        assert_eq!(bitmap_size(), 0);
        assert!(unsafe { GetCurrentObject(dc, OBJ_BITMAP as _) }.is_null());
        assert!(weak.upgrade().is_none());
    };
    // Warm process-lifetime class, cursor and font discovery before comparing.
    for exit in exits {
        cycle(exit);
    }
    let baseline = counts();
    for i in 0..16 {
        cycle(exits[i % exits.len()]);
        assert_eq!(counts(), baseline, "cycle {i}");
    }
}

fn fixture(desktop: IntRect) -> Editor {
    let w = desktop.width;
    let h = desktop.height;
    let front = IntRect::new(w / 6, h / 8, w * 3 / 5, h * 2 / 3);
    let back = IntRect::new(w / 2, h / 4, w * 2 / 5, h * 5 / 8);
    let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h {
        for x in 0..w {
            let point = IntPoint::new(x, y);
            let rgb = if front.contains(point) {
                if y < front.y + 38 {
                    [241, 245, 250, 255]
                } else if x < front.x + 145 {
                    [221, 232, 244, 255]
                } else if y % 46 < 1 {
                    [226, 235, 244, 255]
                } else {
                    [248, 250, 252, 255]
                }
            } else if back.contains(point) {
                [253, 239, 215, 255]
            } else {
                [35 + (x * 38 / w) as u8, 62 + (y * 50 / h) as u8, 107, 255]
            };
            rgba.extend(rgb);
        }
    }
    let mut editor = Editor::new(
        Source::Desktop(DesktopSnapshot {
            bounds: desktop,
            width: w as u32,
            height: h as u32,
            rgba,
        }),
        desktop,
        String::new(),
    );
    editor.candidates = vec![front, back, editor.screen];
    editor
}

fn motion(editor: &mut Editor, x: i32, y: i32) {
    editor.pointer = IntPoint::new(x, y);
    editor.motion();
}

#[test]
fn first_exposure_restores_the_whole_mask_before_and_after_fast_release() {
    let bounds = IntRect::new(0, 0, 1920, 1080);
    let fixture = DesktopSnapshot {
        bounds,
        width: bounds.width as u32,
        height: bounds.height as u32,
        rgba: vec![255; (bounds.width * bounds.height * 4) as usize],
    };
    let mut e = Editor::new(Source::Desktop(fixture), bounds, String::new());
    let mut target = Surface::new(bounds.width, bounds.height).unwrap();
    let mut expected = Surface::new(bounds.width, bounds.height).unwrap();
    let pixel = |surface: &mut Surface, x: usize, y: usize| {
        let index = (y * bounds.width as usize + x) * 4;
        let data = surface.pixels();
        [data[index], data[index + 1], data[index + 2]]
    };
    for (held, preview) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut canvas = Canvas::new(bounds).unwrap();
        let press = IntPoint::new(165, 132);
        e.image.rect = IntRect::default();
        e.pointer = press;
        e.drag = Some(Drag::Pending(press, Some(bounds)));
        assert!(canvas.needs_full_exposure(&e));
        if preview {
            canvas.paint_test_frame(target.dc, &e, true);
            assert_eq!(e.preview_region(), bounds);
            assert!(!canvas.needs_full_exposure(&e));
            assert!(!canvas.repair_exposure(target.dc).unwrap());
        }
        e.drag = Some(Drag::New(press));
        if held {
            motion(&mut e, 986, 605);
        } else {
            motion(&mut e, 684, 488);
            e.drag = None;
        }
        // Clip the initial paint or the one that replaces a full-screen
        // candidate. Successful blits can leave the old unmasked pixels.
        assert!(canvas.needs_full_exposure(&e));
        if !preview {
            target.pixels().fill(255);
        }
        unsafe {
            let saved = SaveDC(target.dc);
            assert_ne!(saved, 0);
            assert_ne!(IntersectClipRect(target.dc, 0, 0, 4, 4), 0);
            canvas.paint_test_frame(target.dc, &e, true);
            assert_ne!(RestoreDC(target.dc, saved), 0);
        }
        assert!(!canvas.needs_full_exposure(&e));
        assert_eq!(pixel(&mut target, 1440, 900), [255; 3]);
        // The same check as the posted message must repair a stale destination
        // and leave an already complete one alone.
        assert!(canvas.repair_exposure(target.dc).unwrap());
        assert!(!canvas.repair_exposure(target.dc).unwrap());
        if held {
            // Losing the first surface *after* its successful readback used
            // to leave only a few dim strips around the final selection.
            target.pixels().fill(255);
            motion(&mut e, 684, 488);
            assert!(!canvas.needs_full_exposure(&e));
            e.drag = None;
            assert!(canvas.needs_full_exposure(&e));
            canvas.paint_test_frame(target.dc, &e, true);
            assert!(!canvas.needs_full_exposure(&e));
            assert!(
                !canvas
                    .damage()
                    .iter()
                    .any(|r| r.contains(IntPoint::new(1440, 900)))
            );
        }
        for (x, y) in [(980, 580), (1160, 780), (26, 50), (1440, 900), (844, 300)] {
            assert_eq!(
                pixel(&mut target, x, y),
                [127; 3],
                "mask at ({x}, {y}), held={held}"
            );
        }
        assert_eq!(pixel(&mut target, 424, 310), [255; 3]);
        let [red, green, blue, _] = bs_capture::overlay_ui::palette::ACCENT;
        for (x, y) in [(165, 132), (684, 310)] {
            assert_eq!(
                pixel(&mut target, x, y),
                [blue, green, red],
                "handle at ({x}, {y}), held={held}"
            );
        }
        Canvas::new(bounds)
            .unwrap()
            .paint_test_frame(expected.dc, &e, false);
        assert!(
            target
                .pixels()
                .as_chunks::<4>()
                .0
                .iter()
                .zip(expected.pixels().as_chunks::<4>().0)
                .all(|(a, b)| a[..3] == b[..3]),
            "full and incremental presentation differ, held={held}"
        );
    }
}

#[test]
fn exposure_checks_a_shrinking_preview_away_from_the_diagonal() {
    let bounds = IntRect::new(0, 0, 1920, 1080);
    let mut e = fixture(bounds);
    let preview = IntRect::new(1270, 60, 530, 790);
    let press = IntPoint::new(1380, 120);
    let mut canvas = Canvas::new(bounds).unwrap();
    let mut target = Surface::new(bounds.width, bounds.height).unwrap();
    e.pointer = press;
    e.drag = Some(Drag::Pending(press, Some(preview)));
    canvas.paint_test_frame(target.dc, &e, true);
    assert!(!canvas.repair_exposure(target.dc).unwrap());

    e.drag = Some(Drag::New(press));
    motion(&mut e, 1490, 240);
    e.drag = None;
    assert!(canvas.needs_full_exposure(&e));
    // Present the handles but leave the lower half of the previous preview.
    // None of the fixed probes lie in this part of the window.
    unsafe {
        let saved = SaveDC(target.dc);
        assert_ne!(saved, 0);
        assert_ne!(IntersectClipRect(target.dc, 0, 0, bounds.width, 400), 0);
        canvas.paint_test_frame(target.dc, &e, true);
        assert_ne!(RestoreDC(target.dc, saved), 0);
    }
    assert!(canvas.repair_exposure(target.dc).unwrap());
    assert!(!canvas.repair_exposure(target.dc).unwrap());
    let mut expected = Surface::new(bounds.width, bounds.height).unwrap();
    Canvas::new(bounds)
        .unwrap()
        .paint_test_frame(expected.dc, &e, false);
    assert!(
        target
            .pixels()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(expected.pixels().as_chunks::<4>().0)
            .all(|(a, b)| a[..3] == b[..3])
    );
}

#[test]
fn failed_bitblt_copies_updated_pixels_only_in_the_dirty_region() {
    let bounds = IntRect::new(0, 0, 900, 480);
    let mut editor = fixture(bounds);
    motion(&mut editor, 260, 155);
    let mut canvas = Canvas::new(bounds).unwrap();
    let mut target = Surface::new(bounds.width, bounds.height).unwrap();
    let mut reference = Surface::new(bounds.width, bounds.height).unwrap();
    canvas.paint_test_frame(target.dc, &editor, true);
    let before = target.pixels().to_vec();
    motion(&mut editor, 760, 370);
    Canvas::new(bounds)
        .unwrap()
        .paint_test_frame(reference.dc, &editor, false);
    let area = IntRect::new(565, 210, 290, 215);
    canvas.paint_test_fallback(target.dc, &editor, area);

    let expected_frame = reference.pixels();
    let mut changed = 0;
    for (i, pixel) in target.pixels().as_chunks::<4>().0.iter().enumerate() {
        let point = IntPoint::new(i as i32 % bounds.width, i as i32 / bounds.width);
        let old = &before[i * 4..i * 4 + 3];
        let expected = if area.contains(point) {
            let new = &expected_frame[i * 4..i * 4 + 3];
            changed += usize::from(new != old);
            new
        } else {
            old
        };
        assert_eq!(&pixel[..3], expected, "pixel {point:?}");
    }
    assert!(changed > 0);
}

#[test]
fn dirty_frames_match_the_full_win32_repaint() {
    for desktop in [
        IntRect::new(0, 0, 1280, 720),
        IntRect::new(-900, -480, 900, 480),
    ] {
        let mut e = fixture(desktop);
        let r = e.screen;
        let mut full = Canvas::new(r).unwrap();
        let mut dirty = Canvas::new(r).unwrap();
        let mut reference = Surface::new(r.width, r.height).unwrap();
        let mut actual = Surface::new(r.width, r.height).unwrap();
        let mut check = |e: &Editor, step: &str| {
            full.paint_test_frame(reference.dc, e, false);
            dirty.paint_test_frame(actual.dc, e, true);
            // A later WM_PAINT can expose pixels outside the just-blitted area.
            // Compare the complete backing surfaces as well as the GDI output.
            assert!(
                full.review_frame().rgba == dirty.review_frame().rgba,
                "backing surface: {step}"
            );
            let want = reference.pixels().as_chunks::<4>().0;
            let got = actual.pixels().as_chunks::<4>().0;
            assert_ne!(want[0][..3], [0; 3]);
            if let Some(i) = want.iter().zip(got).position(|(a, b)| a[..3] != b[..3]) {
                let (x, y) = (i % r.width as usize, i / r.width as usize);
                panic!(
                    "{step}: pixel ({x}, {y}), expected {:?}, got {:?}",
                    want[i], got[i]
                );
            }
        };

        motion(&mut e, 260, 155);
        check(&e, "initial hover");
        motion(&mut e, 380, 220);
        check(&e, "hover magnifier moves within the same window");
        for (x, y) in [(392, 220), (385, 210), (390, 215), (355, 233), (340, 223)] {
            motion(&mut e, x, y);
            check(&e, "overlapping lens and reversal");
        }
        motion(&mut e, r.width * 4 / 5, r.height / 2);
        check(&e, "hover changes windows");
        motion(&mut e, r.width - 1, r.height - 1);
        check(&e, "magnifier flips at the monitor edge");

        e.drag = Some(Drag::New(IntPoint::new(8, 8)));
        motion(&mut e, 400, 280);
        check(&e, "drag begins near the top edge");
        motion(&mut e, 705, 435);
        check(&e, "drag grows");
        motion(&mut e, 580, 340);
        check(&e, "drag shrinks");
        e.drag = None;
        check(&e, "toolbar opens");
        e.tool = Some(Tool::Rectangle);
        let button = e.toolbar().cells.last().unwrap().area;
        motion(&mut e, button.x + 2, button.y + 2);
        check(&e, "style bar and tooltip open");

        let window = NativeWindow::popup(desktop, WS_EX_NOACTIVATE).unwrap();
        let selection = e.image.rect;
        let start = IntPoint::new(selection.x + 70, selection.y + 65);
        let end = IntPoint::new(start.x + 100, start.y + 80);
        let draw = |e: &mut Editor| {
            motion(e, start.x, start.y);
            e.press(window.0).unwrap();
            motion(e, end.x, end.y);
            e.up(window.0).unwrap();
        };
        draw(&mut e);
        assert_eq!(e.image.document.items().len(), 1);
        motion(&mut e, start.x, start.y + 25);
        e.press(window.0).unwrap();
        e.up(window.0).unwrap();
        e.delete_selected();
        assert!(e.image.document.items().is_empty());
        assert_eq!(e.tool, Some(Tool::Rectangle));
        check(&e, "rectangle deleted with its tool still active");

        for annotated in [false, true] {
            let selection = e.image.rect;
            let before = e.image.document.items().first().map(AnnotationItem::bounds);
            let anchor = IntPoint::new(selection.x + selection.width / 4, selection.y);
            motion(&mut e, anchor.x, anchor.y);
            assert_eq!(e.cursor(), IDC_SIZEALL);
            e.press(window.0).unwrap();
            for (dx, dy) in [(18, 13), (63, 47), (32, 20)] {
                motion(&mut e, anchor.x + dx, anchor.y + dy);
                check(&e, "active tool moves by the blue border");
            }
            e.up(window.0).unwrap();
            assert_eq!(e.tool, Some(Tool::Rectangle));
            assert_eq!(e.image.rect.x, selection.x + 32);
            assert_eq!(e.image.rect.y, selection.y + 20);
            if let Some(before) = before {
                let after = e.image.document.items()[0].bounds();
                assert_eq!(
                    IntRect::new(before.x + 32, before.y + 20, before.width, before.height),
                    after
                );
            }
            check(&e, "drag finished without trails");
            if !annotated {
                draw(&mut e);
                check(&e, "new rectangle can be drawn after moving");
            }
        }
        e.tool = None;
        let selection = e.image.rect;
        e.drag = Some(Drag::Resize(
            IntPoint::new(selection.right(), selection.bottom()),
            selection,
            ResizeHandle::BottomRight,
        ));
        motion(&mut e, 650, 380);
        check(&e, "resize opens magnifier and clears both toolbars");
        e.drag = None;
        e.edit_box = Some(IntRect::new(45, 45, 300, 115));
        check(&e, "text edit uses the full composition");
        e.edit_box = None;
        e.crop_bounds = Some(r);
        check(&e, "long screenshot crop");
        e.crop_bounds = None;
        e.image.rect = IntRect::default();
        check(&e, "returns to hover after full composition");
        motion(&mut e, 450, 250);
        check(&e, "incremental painting resumes");
    }
}

#[test]
fn hover_inside_an_unchanged_4k_window_only_updates_the_two_lens_footprints() {
    let desktop = IntRect::new(-1920, -400, 3840, 2160);
    let mut editor = fixture(desktop);
    let mut canvas = Canvas::new(editor.screen).unwrap();
    let target = Surface::new(editor.screen.width, editor.screen.height).unwrap();
    for x in [1130, 1133, 1147, 1550, 1231] {
        motion(&mut editor, x, 721);
        canvas.paint_test_frame(target.dc, &editor, true);
        assert_eq!(editor.screen_pointer(), IntPoint::new(x - 1920, 321));
        assert_eq!(canvas.sample(&editor), Some([248, 250, 252]));
        if x != 1130 {
            assert_eq!(canvas.damage().len(), 2);
            let area: i32 = canvas.damage().iter().map(|r| r.width * r.height).sum();
            assert!(area < desktop.width * desktop.height / 4);
        }
    }
}

#[test]
#[ignore = "manual Release benchmark of the live renderer and GDI presentation"]
fn capture_frame_benchmark() {
    for (width, height) in [(1920, 1080), (3840, 2160)] {
        let bounds = IntRect::new(0, 0, width, height);
        for drag in [false, true] {
            for partial in [false, true] {
                let mut e = fixture(bounds);
                let target = Surface::new(width, height).unwrap();
                let mut canvas = Canvas::new(bounds).unwrap();
                if drag {
                    e.drag = Some(Drag::New(IntPoint::new(width / 8, height / 8)));
                }
                let mut elapsed = Vec::new();
                for i in 0..144 {
                    let dx = 48 - (i * 7 % 96 - 48_i32).abs();
                    let dy = 36 - (i * 5 % 72 - 36_i32).abs();
                    let x = if drag { width * 3 / 4 } else { width / 3 };
                    let y = if drag { height * 2 / 3 } else { height / 3 };
                    let start = Instant::now();
                    motion(&mut e, x + dx, y + dy);
                    canvas.paint_test_frame(target.dc, &e, partial);
                    if i >= 24 {
                        elapsed.push(start.elapsed().as_secs_f64() * 1000.);
                    }
                }
                elapsed.sort_by(f64::total_cmp);
                eprintln!(
                    "{width}x{height} {} {}: mean={:.3} ms/frame p50={:.3} p95={:.3} max={:.3} (n={})",
                    if drag { "drag" } else { "hover" },
                    if partial { "dirty" } else { "full" },
                    elapsed.iter().sum::<f64>() / elapsed.len() as f64,
                    elapsed[elapsed.len().div_ceil(2) - 1],
                    elapsed[elapsed.len() * 95 / 100 - 1],
                    elapsed[elapsed.len() - 1],
                    elapsed.len(),
                );
            }
        }
    }
}

#[test]
#[ignore = "captures two screenshots from a visible overlay on the interactive Windows desktop"]
fn capture_desktop_review() {
    bs_platform::enable_per_monitor_dpi_awareness();
    let monitor = monitor_bounds(IntRect::new(0, 0, 1, 1), IntRect::default());
    let desktop = IntRect::new(
        monitor.x + 32,
        monitor.y + 32,
        1320.min(monitor.width - 64),
        740.min(monitor.height - 64),
    );
    let mut e = fixture(desktop);
    let window = NativeWindow::popup(desktop, WS_EX_NOACTIVATE).unwrap();
    let mut canvas = Canvas::new(e.screen).unwrap();
    let dir = std::env::var_os("BABELSNAP_CAPTURE_REVIEW_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/review-067"));
    fs::create_dir_all(&dir).unwrap();

    let save = |name: &str, canvas: &mut Canvas| {
        assert_eq!(unsafe { DwmFlush() }, 0);
        let screenshot = PlatformBundle.capture_region_rgba(desktop).unwrap();
        let expected = canvas.review_frame();
        // Refuse to write any unrelated desktop content if the overlay is occluded.
        assert!(
            screenshot
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .zip(expected.rgba.as_chunks::<4>().0)
                .all(|(a, b)| a[..3] == b[..3])
        );
        super::super::image::encode(fs::File::create(dir.join(name)).unwrap(), &screenshot)
            .unwrap();
    };
    window.show(false);
    for (x, y, expose) in [
        (280, 140, true),
        (570, 360, false),
        (350, 280, false),
        (510, 220, false),
    ] {
        motion(&mut e, x, y);
        assert_eq!(canvas.paint(window.0, &e).unwrap(), expose);
        if expose {
            canvas.verify_exposure(window.0).unwrap();
        }
    }
    save("01-fast-hover-magnifier.png", &mut canvas);

    e.drag = Some(Drag::New(IntPoint::new(225, 122)));
    for (x, y, expose) in [(430, 310, true), (1000, 515, false), (945, 468, false)] {
        motion(&mut e, x, y);
        assert_eq!(canvas.paint(window.0, &e).unwrap(), expose);
        if expose {
            canvas.verify_exposure(window.0).unwrap();
        }
    }
    e.drag = None;
    assert!(!canvas.paint(window.0, &e).unwrap());
    save("02-fast-drag-toolbar.png", &mut canvas);
}

#[test]
#[ignore = "captures the visible overlay on the existing Windows desktop"]
fn desktop_border_move_after_delete() {
    bs_platform::enable_per_monitor_dpi_awareness();
    let monitor = monitor_bounds(IntRect::new(0, 0, 1, 1), IntRect::default());
    let desktop = IntRect::new(
        monitor.x + 32,
        monitor.y + 32,
        1320.min(monitor.width - 64),
        740.min(monitor.height - 64),
    );
    let mut e = fixture(desktop);
    let window = NativeWindow::popup(desktop, WS_EX_NOACTIVATE).unwrap();
    let mut canvas = Canvas::new(e.screen).unwrap();
    window.show(false);

    motion(&mut e, 160, 110);
    e.press(window.0).unwrap();
    let corner = IntPoint::new(e.screen.width - 190, e.screen.height - 215);
    motion(&mut e, corner.x, corner.y);
    e.up(window.0).unwrap();
    let tool = e
        .toolbar()
        .cells
        .into_iter()
        .find(|cell| cell.button == Button::Tool(Tool::Rectangle))
        .unwrap();
    motion(&mut e, tool.area.x + 4, tool.area.y + 4);
    e.press(window.0).unwrap();
    e.up(window.0).unwrap();
    assert_eq!(e.tool, Some(Tool::Rectangle));
    motion(&mut e, 240, 180);
    e.press(window.0).unwrap();
    motion(&mut e, 355, 267);
    e.up(window.0).unwrap();
    assert_eq!(e.image.document.items().len(), 1);
    motion(&mut e, 240, 215);
    e.press(window.0).unwrap();
    e.up(window.0).unwrap();
    e.delete_selected();
    assert!(e.image.document.items().is_empty());
    canvas.paint(window.0, &e).unwrap();

    let before = e.image.rect;
    motion(&mut e, before.x + before.width / 4, before.y);
    assert_eq!(e.cursor(), IDC_SIZEALL);
    let anchor = e.pointer;
    e.press(window.0).unwrap();
    for (dx, dy) in [(20, 15), (65, 45), (108, 70)] {
        motion(&mut e, anchor.x + dx, anchor.y + dy);
        canvas.paint(window.0, &e).unwrap();
    }
    e.up(window.0).unwrap();
    assert_eq!(
        e.image.rect,
        IntRect::new(before.x + 108, before.y + 70, before.width, before.height)
    );
    assert_eq!(e.tool, Some(Tool::Rectangle));
    canvas.paint(window.0, &e).unwrap();

    assert_eq!(unsafe { DwmFlush() }, 0);
    let captured = PlatformBundle.capture_region_rgba(desktop).unwrap();
    let expected = canvas.review_frame();
    assert!(
        captured
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(expected.rgba.as_chunks::<4>().0)
            .all(|(a, b)| a[..3] == b[..3]),
        "overlay was occluded or the screen differed from the renderer"
    );
    let dir = std::env::var_os("BABELSNAP_BORDER_REVIEW_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/verify-087"));
    fs::create_dir_all(&dir).unwrap();
    super::super::image::encode(
        fs::File::create(dir.join("03-capture-border-move-after-delete.png")).unwrap(),
        &captured,
    )
    .unwrap();
}

#[test]
fn small_4k_annotation_drag_is_pixel_exact_and_recomposes_local_samples() {
    let bounds = IntRect::new(0, 0, 3840, 2160);
    let mut e = fixture(bounds);
    e.image.rect = IntRect::new(13, 19, 3800, 2100);
    let shape = AnnotationItem {
        id: 1,
        style: AnnotationStyle {
            filled: true,
            ..Default::default()
        },
        kind: AnnotationKind::Ellipse {
            rect: IntRect::new(1049, 691, 39, 31),
        },
    };
    assert!(e.image.document.push_gesture(shape.clone()));
    for (id, block_size, y) in [(2, 11, 724), (3, 17, 755)] {
        assert!(e.image.document.push_gesture(AnnotationItem {
            id,
            style: AnnotationStyle::default(),
            kind: AnnotationKind::Mosaic {
                points: vec![IntPoint::new(221, y - 101), IntPoint::new(2874, y + 193)],
                stroke_width: 92.,
                block_size,
            },
        }));
    }
    let mut canvas = Canvas::new(bounds).unwrap();
    let mut reference = Canvas::new(bounds).unwrap();
    let mut target = Surface::new(bounds.width, bounds.height).unwrap();
    let mut full = Surface::new(bounds.width, bounds.height).unwrap();
    let start = IntPoint::new(1060, 704);
    e.pointer = start;
    e.selected = Some(shape.id);
    canvas.paint_test_frame(target.dc, &e, true);
    e.item_drag = Some(ItemDrag {
        start,
        preview: shape.clone(),
        original: shape,
        handle: EditHandle::Box(ResizeHandle::Move),
    });

    let mut partial_ms = Vec::new();
    let mut full_ms = Vec::new();
    let mut max_pixels = 0;
    for step in 0..48 {
        let begin = Instant::now();
        motion(&mut e, start.x + 14 + step * 2, start.y + 20 + step);
        canvas.paint_test_frame(target.dc, &e, true);
        partial_ms.push(begin.elapsed().as_secs_f64() * 1000.);
        max_pixels = max_pixels.max(canvas.composited_pixels());
        if matches!(step, 0 | 23 | 47) {
            let begin = Instant::now();
            reference.paint_test_frame(full.dc, &e, false);
            full_ms.push(begin.elapsed().as_secs_f64() * 1000.);
            if let Some(i) = full
                .pixels()
                .as_chunks::<4>()
                .0
                .iter()
                .zip(target.pixels().as_chunks::<4>().0)
                .position(|(a, b)| a[..3] != b[..3])
            {
                panic!(
                    "frame {step}, pixel ({}, {}): full={:?}, dirty={:?}",
                    i % 3840,
                    i / 3840,
                    &full.pixels()[i * 4..i * 4 + 4],
                    &target.pixels()[i * 4..i * 4 + 4]
                );
            }
        }
    }
    partial_ms.sort_by(f64::total_cmp);
    let p95 = partial_ms[partial_ms.len() * 95 / 100 - 1];
    let full_mean = full_ms.iter().sum::<f64>() / full_ms.len() as f64;
    eprintln!(
        "4K annotation drag: dirty mean={:.3} ms, p95={p95:.3} ms (48 frames), full mean={full_mean:.3} ms (3 frames), max sampled={max_pixels}/{} px",
        partial_ms.iter().sum::<f64>() / partial_ms.len() as f64,
        3800 * 2100
    );
    assert!(max_pixels < 3800 * 2100 / 10);
    assert!(p95 < full_mean / 2.);
    if !cfg!(debug_assertions) {
        assert!(p95 < 16.7, "4K partial frame p95 is {p95:.3} ms");
    }
}

#[test]
fn annotated_4k_selection_border_move_is_pixel_exact_with_local_damage() {
    let bounds = IntRect::new(0, 0, 3840, 2160);
    let mut editor = fixture(bounds);
    let selection = IntRect::new(13, 19, 3800, 2100);
    editor.image.rect = selection;
    for (id, kind) in [
        (
            1,
            AnnotationKind::Ellipse {
                rect: IntRect::new(1049, 691, 39, 31),
            },
        ),
        (
            2,
            AnnotationKind::Mosaic {
                points: vec![IntPoint::new(1064, 706), IntPoint::new(1087, 733)],
                block_size: 17,
                stroke_width: 18.,
            },
        ),
    ] {
        assert!(editor.image.document.push_gesture(AnnotationItem {
            id,
            style: AnnotationStyle {
                filled: true,
                ..Default::default()
            },
            kind,
        }));
    }
    let mut partial = Canvas::new(bounds).unwrap();
    let mut full = Canvas::new(bounds).unwrap();
    let mut actual = Surface::new(bounds.width, bounds.height).unwrap();
    let mut expected = Surface::new(bounds.width, bounds.height).unwrap();
    let start = IntPoint::new(selection.x, selection.y + 650);
    editor.pointer = start;
    partial.paint_test_frame(actual.dc, &editor, true);
    assert!(matches!(editor.hit(), Hit::Selection(ResizeHandle::Move)));
    editor.press(std::ptr::null_mut()).unwrap();

    let mut times = Vec::new();
    let mut full_times = Vec::new();
    let mut max_pixels = 0;
    for step in 1..=24 {
        let begin = Instant::now();
        motion(&mut editor, start.x + step, start.y + step / 2);
        assert_eq!(editor.image.rect.x, selection.x + step);
        partial.paint_test_frame(actual.dc, &editor, true);
        times.push(begin.elapsed().as_secs_f64() * 1000.);
        max_pixels = max_pixels.max(partial.composited_pixels());
        if matches!(step, 1 | 12 | 24) {
            let begin = Instant::now();
            full.paint_test_frame(expected.dc, &editor, false);
            full_times.push(begin.elapsed().as_secs_f64() * 1000.);
            let mismatch = actual
                .pixels()
                .as_chunks::<4>()
                .0
                .iter()
                .zip(expected.pixels().as_chunks::<4>().0)
                .position(|(a, b)| a[..3] != b[..3]);
            if let Some(i) = mismatch {
                panic!(
                    "frame {step}, pixel ({}, {}): full={:?}, dirty={:?}",
                    i % 3840,
                    i / 3840,
                    &expected.pixels()[i * 4..i * 4 + 4],
                    &actual.pixels()[i * 4..i * 4 + 4],
                );
            }
        }
    }
    times.sort_by(f64::total_cmp);
    let p95 = times[(times.len() * 95).div_ceil(100) - 1];
    let full_mean = full_times.iter().sum::<f64>() / full_times.len() as f64;
    let area = (selection.width * selection.height) as usize;
    eprintln!(
        "4K selection move: partial p95={p95:.3} ms, full mean={full_mean:.3} ms, max sampled={max_pixels}/{area} px ({:.3}%)",
        100. * max_pixels as f64 / area as f64,
    );
    assert!(
        max_pixels < area / 50,
        "sample budget exceeded: {max_pixels}"
    );
    assert!(
        p95 < full_mean / 2.,
        "partial frames did not meet the speed budget"
    );
    if !cfg!(debug_assertions) {
        assert!(p95 < 16.7, "4K selection move p95 is {p95:.3} ms");
    }
}
