use super::*;
use std::{
    sync::atomic::{AtomicU32, Ordering::Relaxed},
    thread,
};
use windows_sys::Win32::{
    Foundation::{LPARAM, LRESULT, WPARAM},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::Input::{GetCurrentInputMessageSource, IMO_INJECTED, INPUT_MESSAGE_SOURCE},
};

const VIEWPORT: IntRect = IntRect::new(292, 178, 550, 377);
const ADVANCE: u32 = 576;
const WIDTH: u32 = 1024;
const HEIGHT: u32 = 742;
const STRIDE: usize = WIDTH as usize * 4;

#[derive(Default)]
struct Wheels {
    offset: AtomicU32,
    posted: AtomicU32,
    system: AtomicU32,
}

struct Fixture {
    window: NativeWindow,
    wheels: Arc<Wheels>,
    pixels: CapturedFrame,
    document: CapturedFrame,
}

impl Fixture {
    fn paint(&self, hwnd: HWND) {
        let offset = self.wheels.offset.load(Relaxed) as usize;
        let mut frame = self.pixels.clone();
        let w = VIEWPORT.width as usize * 4;
        for row in 0..VIEWPORT.height as usize {
            let from = (offset + row) * w;
            let to = (VIEWPORT.y as usize + row) * STRIDE + VIEWPORT.x as usize * 4;
            frame.rgba[to..to + w].copy_from_slice(&self.document.rgba[from..from + w]);
        }
        let thumb = VIEWPORT.y + offset as i32 * (VIEWPORT.height - 53) / ADVANCE as i32;
        block(
            &mut frame,
            IntRect::new(853, thumb, 8, 53),
            [129, 151, 155, 255],
        );
        for p in frame.rgba.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: WIDTH as i32,
                biHeight: -(HEIGHT as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut paint = PAINTSTRUCT::default();
        unsafe {
            let dc = BeginPaint(hwnd, &mut paint);
            SetDIBitsToDevice(
                dc,
                0,
                0,
                WIDTH,
                HEIGHT,
                0,
                0,
                0,
                HEIGHT,
                frame.rgba.as_ptr().cast(),
                &info,
                DIB_RGB_COLORS,
            );
            EndPaint(hwnd, &paint);
        }
    }
}

unsafe extern "system" fn fixture_proc(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let state = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Fixture;
    if let Some(fixture) = unsafe { state.as_ref() } {
        if message == WM_PAINT {
            fixture.paint(hwnd);
            return 0;
        }
        if message == WM_MOUSEWHEEL {
            let mut source = INPUT_MESSAGE_SOURCE::default();
            if unsafe { GetCurrentInputMessageSource(&mut source) } != 0
                && source.originId == IMO_INJECTED
            {
                fixture.wheels.system.fetch_add(1, Relaxed);
                let mut point = POINT {
                    x: l as i16 as i32,
                    y: (l >> 16) as i16 as i32,
                };
                unsafe { ScreenToClient(hwnd, &mut point) };
                if VIEWPORT.contains(IntPoint::new(point.x, point.y)) {
                    let delta = (w >> 16) as i16 as i32;
                    let current = fixture.wheels.offset.load(Relaxed) as i32;
                    let offset = (current - delta * 72 / 120).clamp(0, ADVANCE as i32) as u32;
                    fixture.wheels.offset.store(offset, Relaxed);
                    unsafe { InvalidateRect(hwnd, null(), 0) };
                }
            } else {
                fixture.wheels.posted.fetch_add(1, Relaxed);
            }
            return 0;
        }
    }
    unsafe { DefWindowProcW(hwnd, message, w, l) }
}

fn fixture_images() -> (CapturedFrame, CapturedFrame) {
    let (mut frame, mut history) = (
        canvas(WIDTH, HEIGHT, [53, 68, 82, 255]),
        canvas(
            VIEWPORT.width as u32,
            VIEWPORT.height as u32 + ADVANCE,
            [246, 249, 248, 255],
        ),
    );
    let mut chrome = AnnotationDocument::default();
    block(
        &mut frame,
        IntRect::new(0, 0, 205, HEIGHT as i32),
        [34, 49, 62, 255],
    );
    text(&mut chrome, 22, 35, 23., "Workspace", [201, 216, 222]);
    for (i, label) in [
        "Home", "Inbox", "Drafts", "Projects", "Shared", "Archive", "Settings",
    ]
    .into_iter()
    .enumerate()
    {
        let y = 94 + i as i32 * 48;
        block(
            &mut frame,
            IntRect::new(24, y + 4, 12, 12),
            [104, 155, 170, 255],
        );
        text(&mut chrome, 51, y, 17., label, [171, 192, 204]);
    }
    block(
        &mut frame,
        IntRect::new(260, 67, 635, 612),
        [224, 235, 235, 255],
    );
    block(
        &mut frame,
        IntRect::new(260, 67, 635, 96),
        [197, 222, 223, 255],
    );
    text(
        &mut chrome,
        292,
        94,
        30.,
        "September activity",
        [20, 54, 59],
    );
    text(
        &mut chrome,
        294,
        135,
        15.,
        "Audit trail  /  All projects",
        [60, 92, 94],
    );
    block(
        &mut frame,
        IntRect::new(260, 572, 635, 107),
        [203, 222, 224, 255],
    );
    text(
        &mut chrome,
        292,
        600,
        15.,
        "Project activity is retained for 90 days",
        [54, 81, 86],
    );
    block(
        &mut frame,
        IntRect::new(764, 593, 105, 42),
        [27, 88, 89, 255],
    );
    text(&mut chrome, 793, 603, 17., "Close", [247, 250, 250]);
    CaptureRenderer::render_rgba(WIDTH, HEIGHT, &mut frame.rgba, &chrome).unwrap();

    let mut entries = AnnotationDocument::default();
    for (i, label) in [
        "Specification",
        "Import report",
        "Initial review",
        "Build approved",
        "Dashboard",
        "Release notes",
        "Source archive",
        "Translation",
        "Progress report",
        "Quality review",
        "Web assets",
        "Test package",
        "Layout draft",
        "Final export",
    ]
    .into_iter()
    .enumerate()
    {
        let y = 8 + i as i32 * 67;
        let accent = [28 + i as u8 * 7, 110 - i as u8 * 3, 117 + i as u8 * 5];
        block(
            &mut history,
            IntRect::new(0, y, VIEWPORT.width, 57),
            [232, 243, 239, 255],
        );
        block(
            &mut history,
            IntRect::new(0, y, 5, 57),
            [accent[0], accent[1], accent[2], 255],
        );
        text(
            &mut entries,
            16,
            y + 5,
            17.,
            &format!("{:02}   {label}", i + 1),
            [24, 56, 58],
        );
        text(
            &mut entries,
            17,
            y + 32,
            14.,
            "Project workspace  /  Records updated",
            [66, 91, 92],
        );
        text(
            &mut entries,
            450,
            y + 15,
            15.,
            &format!("09 / {:02}", i + 1),
            accent,
        );
    }
    CaptureRenderer::render_rgba(history.width, history.height, &mut history.rgba, &entries)
        .unwrap();
    (frame, history)
}

fn make_fixture(region: IntRect, browser: bool) -> Box<Fixture> {
    // Exercise real GetClassNameW and the full host against a test-owned root.
    let name = if browser {
        "Chrome_WidgetWin_1"
    } else {
        "BabelSnapTask100Fixture"
    };
    let class: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let module = unsafe { GetModuleHandleW(null()) };
    unsafe {
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(fixture_proc),
            hInstance: module,
            lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..Default::default()
        });
    }
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP,
            region.x,
            region.y,
            region.width,
            region.height,
            null_mut(),
            null_mut(),
            module,
            null(),
        )
    };
    assert!(!hwnd.is_null());
    let (pixels, document) = fixture_images();
    let fixture = Box::new(Fixture {
        window: NativeWindow(hwnd),
        wheels: Arc::default(),
        pixels,
        document,
    });
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&*fixture as *const Fixture) as isize);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        UpdateWindow(hwnd);
        DwmFlush();
    }
    activate_fixture(hwnd, region);
    // Foreground activation can schedule a repaint after the first flush.
    // Present it before taking the reference image for the fixed chrome.
    unsafe {
        UpdateWindow(hwnd);
        DwmFlush();
    }
    fixture
}

fn fixture_cursor() -> Option<IntPoint> {
    let mut point = POINT::default();
    (unsafe { GetPhysicalCursorPos(&mut point) } != 0).then_some(IntPoint::new(point.x, point.y))
}

fn activate_fixture(hwnd: HWND, region: IntRect) {
    if unsafe { GetForegroundWindow() } == hwnd {
        return;
    }
    // A background test process can display a popup without being allowed to
    // activate it. Click the fixture's inert header to exercise normal activation.
    let saved = fixture_cursor().expect("the fixture needs the active desktop");
    let point = POINT {
        x: region.x + 490,
        y: region.y + 92,
    };
    assert_eq!(unsafe { WindowFromPhysicalPoint(point) }, hwnd);
    assert!(unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON)) } >= 0);
    assert_ne!(unsafe { SetPhysicalCursorPos(point.x, point.y) }, 0);
    let click = [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP].map(|flags| INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                ..Default::default()
            },
        },
    });
    let actual = fixture_cursor().expect("read physical fixture landing");
    assert_eq!(actual, IntPoint::new(point.x, point.y));
    assert_eq!(
        unsafe {
            WindowFromPhysicalPoint(POINT {
                x: actual.x,
                y: actual.y,
            })
        },
        hwnd
    );
    assert_eq!(
        unsafe {
            SendInput(
                click.len() as u32,
                click.as_ptr(),
                size_of::<INPUT>() as i32,
            )
        },
        2
    );
    let deadline = Instant::now() + Duration::from_secs(1);
    while unsafe { GetForegroundWindow() } != hwnd && Instant::now() < deadline {
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) } != 0 {
            unsafe { DispatchMessageW(&msg) };
        }
        thread::sleep(Duration::from_millis(10));
    }
    if fixture_cursor() == Some(IntPoint::new(point.x, point.y)) {
        unsafe { SetPhysicalCursorPos(saved.x, saved.y) };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Start {
    Manual,
    Hotkey,
    Browser,
    Button,
}

fn drive(region: IntRect, screen: IntRect, start: Start, fixture: &Fixture) -> ScrollSession {
    let automatic = start != Start::Manual;
    let center = IntPoint::new(region.x + region.width / 2, region.y + region.height / 2);
    let scale = monitor_scale(POINT {
        x: center.x,
        y: center.y,
    });
    let toolbar = ScrollBar::new(region, screen, scale);
    let y = toolbar.bounds.height / 2;
    let x = (0..toolbar.bounds.width)
        .find(|&x| toolbar.hit(IntPoint::new(x, y)) == Some(ScrollButton::Done))
        .unwrap();
    let toggle = (0..toolbar.bounds.width)
        .find(|&x| toolbar.hit(IntPoint::new(x, y)) == Some(ScrollButton::Toggle))
        .unwrap();
    let button = IntPoint::new(toolbar.bounds.x + toggle, toolbar.bounds.y + y);
    let point = POINT {
        x: toolbar.bounds.x + x,
        y: toolbar.bounds.y + y,
    };
    let thread_id = unsafe { GetCurrentThreadId() };
    let fixture_hwnd = fixture.window.0 as usize;
    let wheels = fixture.wheels.clone();
    REVIEW_BOTTOM.store(false, Relaxed);
    let input = thread::spawn(move || {
        let target = ScrollTarget::at(center).unwrap();
        let deadline = Instant::now() + Duration::from_secs(12);
        let bar = loop {
            let hwnd = unsafe { WindowFromPoint(point) };
            if hwnd as usize != fixture_hwnd
                && unsafe { GetWindowThreadProcessId(hwnd, null_mut()) } == thread_id
            {
                break hwnd;
            }
            if Instant::now() > deadline {
                unsafe { PostThreadMessageW(thread_id, REQUEST_CLOSE, 0, 0) };
                panic!("scroll toolbar did not open");
            }
            thread::sleep(Duration::from_millis(20));
        };
        let prior = fixture_cursor();
        let mut positioned = true;
        if start == Start::Button {
            // Direct messages only to the test-owned bar. No system click.
            unsafe {
                positioned = SetPhysicalCursorPos(button.x, button.y) != 0
                    && fixture_cursor() == Some(button);
                PostMessageW(bar, WM_LBUTTONDOWN, 0, ((y << 16) | toggle) as isize);
                PostMessageW(bar, WM_LBUTTONUP, 0, ((y << 16) | toggle) as isize);
            }
        } else if matches!(start, Start::Hotkey | Start::Browser) {
            unsafe { PostMessageW(bar, WM_HOTKEY, SPACE_HOTKEY as usize, 0) };
        }
        let mut parked = Vec::new();
        while wheels.offset.load(Relaxed) < ADVANCE && Instant::now() < deadline {
            if automatic && wheels.offset.load(Relaxed) > 0 {
                parked.push(fixture_cursor());
            }
            if !automatic && target.inject_wheel(center, -120).is_err() {
                break;
            }
            thread::sleep(Duration::from_millis(220));
        }
        let settled = if automatic {
            thread::sleep(WHEEL_INTERVAL * 6);
            let settled_wheels = wheels.system.load(Relaxed);
            thread::sleep(WHEEL_INTERVAL * 2);
            // The viewport reaches its end before capture has necessarily
            // consumed the final wheel. Check restoration only after the
            // host has actually declared Bottom and released its watch.
            while !REVIEW_BOTTOM.load(std::sync::atomic::Ordering::Acquire)
                && Instant::now() < deadline
            {
                thread::sleep(Duration::from_millis(10));
            }
            REVIEW_BOTTOM.load(std::sync::atomic::Ordering::Acquire)
                && wheels.system.load(Relaxed) == settled_wheels
        } else {
            true
        };
        let restored = fixture_cursor();
        unsafe {
            PostMessageW(bar, WM_LBUTTONDOWN, 0, ((y << 16) | x) as isize);
            PostMessageW(bar, WM_LBUTTONUP, 0, ((y << 16) | x) as isize);
        }
        if start == Start::Button
            && fixture_cursor() == Some(button)
            && let Some(p) = prior
        {
            unsafe { SetPhysicalCursorPos(p.x, p.y) };
        }
        assert!(positioned, "pointer did not reach the auto-scroll button");
        assert_eq!(
            wheels.offset.load(Relaxed),
            ADVANCE,
            "{start:?} stopped early"
        );
        assert!(
            settled,
            "{start:?} did not settle after reaching the bottom"
        );
        if automatic {
            assert!(
                !parked.is_empty(),
                "no steady park during automatic scrolling"
            );
            for point in &parked {
                let p = point.expect("missing cursor position");
                assert!(VIEWPORT.contains(IntPoint::new(p.x - region.x, p.y - region.y)));
                assert_eq!(*point, parked[0], "pointer moved between ticks");
            }
        }
        let expected = if start == Start::Button {
            Some(button)
        } else {
            prior
        };
        assert_eq!(restored, expected, "pointer was not restored at bottom");
    });
    // The input worker lives only for this test fixture and joins after capture.
    let result = run_session(
        PlatformBundle.virtual_desktop_bounds().unwrap(),
        region,
        &std::env::temp_dir(),
        true,
        false,
        SessionGuard::default(),
        inspect_scroll,
    );
    input.join().unwrap();
    let Outcome::Complete(session) = result.unwrap() else {
        panic!("capture did not complete for {region:?}");
    };
    eprintln!(
        "automatic={automatic} height={} viewport={:?} outcomes={:?}",
        session.total_height(),
        session.active_viewport(),
        session.debug_entries()
    );
    session
}

#[test]
#[ignore = "opens a test-owned modal and drives its scroll wheel on the interactive desktop"]
fn native_modal_manual_and_auto_scroll() {
    let directory = std::env::var_os("BABELSNAP_SCROLL_REVIEW_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/verify-100"));
    fs::create_dir_all(&directory).unwrap();
    bs_platform::enable_per_monitor_dpi_awareness();
    let desktop = PlatformBundle.virtual_desktop_bounds().unwrap();
    let screen = work_area(IntRect::new(100, 100, 100, 100), desktop);
    assert!(screen.width >= WIDTH as i32 && screen.height >= HEIGHT as i32);
    let region = IntRect::new(
        screen.x + (screen.width - WIDTH as i32) / 2,
        screen.y + (screen.height - HEIGHT as i32) / 2,
        WIDTH as i32,
        HEIGHT as i32,
    );
    for (start, name) in [
        (Start::Manual, "02-inner-modal-manual-long-capture.png"),
        (Start::Hotkey, "01-inner-modal-long-capture.png"),
        (Start::Button, "03-inner-modal-button-long-capture.png"),
        (Start::Browser, "04-inner-modal-browser-long-capture.png"),
    ] {
        let automatic = start != Start::Manual;
        let fixture = make_fixture(region, start == Start::Browser);
        assert_eq!(unsafe { GetForegroundWindow() }, fixture.window.0);
        let prior = fixture_cursor().unwrap();
        let sidebar = IntPoint::new(region.x + 85, region.y + 210);
        if matches!(start, Start::Hotkey | Start::Browser) {
            assert_ne!(unsafe { SetPhysicalCursorPos(sidebar.x, sidebar.y) }, 0);
        }
        let initial = capture(region).unwrap();
        if !automatic {
            crate::capture::image::encode(
                fs::File::create(directory.join("00-inner-modal-first-frame.png")).unwrap(),
                &initial,
            )
            .unwrap();
        }
        let session = drive(region, screen, start, &fixture);
        if matches!(start, Start::Hotkey | Start::Browser) && fixture_cursor() == Some(sidebar) {
            unsafe { SetPhysicalCursorPos(prior.x, prior.y) };
        }
        let final_frame = materialize(&session);
        assert_eq!(fixture.wheels.offset.load(Relaxed), ADVANCE);
        assert!(fixture.wheels.system.load(Relaxed) > 0);
        if start == Start::Browser {
            assert_eq!(fixture.wheels.posted.load(Relaxed), 0);
        }
        if start == Start::Button {
            assert_eq!(unsafe { GetForegroundWindow() }, fixture.window.0);
            assert!(fixture.wheels.posted.load(Relaxed) >= 1);
        }
        if start == Start::Hotkey {
            assert!(
                fixture.wheels.posted.load(Relaxed) >= 2,
                "sidebar and viewport were not probed"
            );
        }
        eprintln!(
            "start={start:?} posted={} system={}",
            fixture.wheels.posted.load(Relaxed),
            fixture.wheels.system.load(Relaxed)
        );
        assert_eq!(final_frame.height, HEIGHT + ADVANCE);
        assert!(
            session
                .debug_entries()
                .iter()
                .all(|entry| entry.result != ScrollMatchOutcome::NoOverlap)
        );
        let top = VIEWPORT.y as usize * STRIDE;
        assert!(final_frame.rgba[..top] == initial.rgba[..top]);
        let end = VIEWPORT.bottom() as usize * STRIDE;
        assert!(final_frame.rgba[end + ADVANCE as usize * STRIDE..] == initial.rgba[end..]);
        let w = VIEWPORT.width as usize * 4;
        for (row, expected) in fixture.document.rgba.chunks_exact(w).enumerate() {
            let at = top + row * STRIDE + VIEWPORT.x as usize * 4;
            assert!(
                final_frame.rgba[at..at + w] == *expected,
                "document row {row}"
            );
        }
        crate::capture::image::encode(
            fs::File::create(directory.join(name)).unwrap(),
            &final_frame,
        )
        .unwrap();
    }
}
