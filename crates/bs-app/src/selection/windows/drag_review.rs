//! Native smoke test. User32 messages target our child editor only. The controller receives
//! matching Ctrl samples at the hook boundary, uses native selection APIs, and never sends Ctrl+C.
use super::*;
use crate::{
    selection::{Coordinator, Update},
    tests::{
        Fixture, configure_mock,
        mock::{accept_request, reply},
    },
};
use bs_core::selection::SelectionInput;
use bs_platform::SelectionTarget;
use slint::{
    BackendSelector, Timer,
    winit_030::winit::{event_loop::EventLoop, platform::windows::EventLoopBuilderExtWindows},
};
use std::{
    process::{Child, Command as ChildProcess},
    ptr::{null, null_mut},
    rc::Rc,
    time::{Duration, Instant},
};
use tokio::{net::TcpListener, sync::mpsc, time::timeout};
use windows_sys::{
    Win32::{
        Foundation::{HWND, POINT},
        Graphics::Dwm::DwmFlush,
        System::LibraryLoader::{LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
        UI::{Input::KeyboardAndMouse::SetFocus, WindowsAndMessaging::*},
    },
    core::w,
};

const EDITOR: &str = "BABELSNAP_DRAG_EDITOR";
const SOURCE: &str = "Translate my selection";
const TRANSLATION: &str = "翻译所选内容";
const FOCUS_SECOND_EDIT: u32 = WM_APP + 41;

#[derive(Clone, Copy)]
enum Control {
    RichEdit,
    Edit,
}

impl Control {
    fn class(self) -> *const u16 {
        match self {
            Self::RichEdit => w!("RICHEDIT50W"),
            Self::Edit => w!("EDIT"),
        }
    }
}

// RichEdit's built-in drag depends on the physical button state. Implement the
// fixture's Ctrl drag using RichEdit's own text hit testing. No global input.
unsafe extern "system" fn drag(
    hwnd: HWND,
    msg: u32,
    flags: usize,
    xy: isize,
    _: usize,
    plain: usize,
) -> isize {
    use windows_sys::Win32::UI::{Controls::EM_SETSEL, Shell::DefSubclassProc};
    thread_local! {
        static ANCHOR: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }
    if plain != 0 && msg == FOCUS_SECOND_EDIT {
        // Simulate Tab moving to a different field while a request from the
        // first field is queued. Both share the exact same top-level HWND/PID.
        unsafe {
            let second = CreateWindowExW(
                0,
                w!("EDIT"),
                w!("second field"),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP,
                0,
                50,
                600,
                40,
                GetParent(hwnd),
                null_mut(),
                null_mut(),
                null(),
            );
            if second.is_null() {
                return 0;
            }
            SetFocus(second);
            SendMessageW(second, EM_SETSEL, 0, 6);
            return (windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() == second)
                as isize;
        }
    }
    if (msg == WM_LBUTTONDOWN && flags == 9)
        || (ANCHOR.get().is_some() && matches!(msg, WM_MOUSEMOVE | WM_LBUTTONUP))
    {
        let point = POINT {
            x: xy as i16 as i32,
            y: (xy >> 16) as i16 as i32,
        };
        // RichEdit EM_CHARFROMPOS uses a POINTL pointer, unlike the EDIT message.
        let at = if plain != 0 {
            use windows_sys::Win32::UI::Controls::EM_CHARFROMPOS;
            unsafe { SendMessageW(hwnd, EM_CHARFROMPOS, 0, xy) & 0xffff }
        } else {
            unsafe { SendMessageW(hwnd, WM_USER + 39, 0, (&raw const point) as isize) }
        };
        if at >= 0 {
            if msg == WM_LBUTTONDOWN {
                ANCHOR.set(Some(at as usize));
            }
            if let Some(start) = ANCHOR.get() {
                unsafe { SendMessageW(hwnd, EM_SETSEL, start, at) };
            }
        }
        if msg == WM_LBUTTONUP {
            ANCHOR.set(None);
        }
        return 0;
    }
    unsafe { DefSubclassProc(hwnd, msg, flags, xy) }
}

#[test]
#[ignore = "child process for ctrl_drag_to_native_popup"]
fn synthetic_editor() {
    let control = match std::env::var(EDITOR).as_deref() {
        Ok("EDIT") => Control::Edit,
        Ok("1") => Control::RichEdit,
        _ => return,
    };
    bs_platform::enable_per_monitor_dpi_awareness();
    let source: Vec<_> = SOURCE.encode_utf16().chain([0]).collect();
    unsafe {
        if matches!(control, Control::RichEdit) {
            let library =
                LoadLibraryExW(w!("Msftedit.dll"), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            assert!(!library.is_null());
        }
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            w!("BabelSnap Test Editor"),
            WS_POPUP | WS_VISIBLE,
            64,
            72,
            680,
            96,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        assert!(!hwnd.is_null());
        let edit = CreateWindowExW(
            0,
            control.class(),
            source.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | (ES_MULTILINE | ES_NOHIDESEL) as u32,
            0,
            0,
            680,
            96,
            hwnd,
            null_mut(),
            null_mut(),
            null(),
        );
        assert!(!edit.is_null());
        assert_ne!(
            windows_sys::Win32::UI::Shell::SetWindowSubclass(
                edit,
                Some(drag),
                1,
                matches!(control, Control::Edit) as usize
            ),
            0
        );
        assert_eq!(GetWindowTextLengthW(edit) as usize, SOURCE.len());
        crate::capture::activate_test_window(hwnd);
        SetFocus(edit);
        assert_ne!(SetTimer(hwnd, 1, 30000, None), 0);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            if msg.hwnd == hwnd
                && (msg.message == WM_CLOSE || (msg.message == WM_TIMER && msg.wParam == 1))
            {
                break;
            }
            DispatchMessageW(&msg);
        }
        DestroyWindow(hwnd);
    }
}

struct Editor(Child, SelectionTarget, Control);
impl Editor {
    fn focused_edit(hwnd: HWND, control: Control) -> Option<HWND> {
        let mut info = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            let edit = FindWindowExW(hwnd, null_mut(), control.class(), null());
            (!edit.is_null() && GetGUIThreadInfo(0, &mut info) != 0 && info.hwndFocus == edit)
                .then_some(edit)
        }
    }
    fn open(control: Control) -> Self {
        let mut child = ChildProcess::new(std::env::current_exe().unwrap())
            .env(
                EDITOR,
                match control {
                    Control::RichEdit => "1",
                    Control::Edit => "EDIT",
                },
            )
            .args([
                "--ignored",
                "--exact",
                "selection::windows::drag_review::synthetic_editor",
            ])
            .spawn()
            .unwrap();
        let start = Instant::now();
        loop {
            if let Some(sample) = bs_platform::foreground_sample()
                && sample.target.pid == child.id()
                && Self::focused_edit(sample.target.window as HWND, control).is_some()
            {
                return Self(child, sample.target, control);
            }
            assert!(child.try_wait().unwrap().is_none(), "editor already exited");
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "editor never became foreground"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    fn send(&self, message: u32, flags: usize, parameter: isize) -> usize {
        let hwnd = self.1.window as HWND;
        let mut pid = 0;
        let mut result = 0;
        unsafe {
            assert_eq!(GetForegroundWindow(), hwnd);
            let edit = Self::focused_edit(hwnd, self.2).expect("focus left the test editor");
            GetWindowThreadProcessId(edit, &mut pid);
            assert_eq!(pid, self.0.id());
            assert_ne!(
                SendMessageTimeoutW(
                    edit,
                    message,
                    flags,
                    parameter,
                    SMTO_ABORTIFHUNG,
                    1000,
                    &mut result
                ),
                0
            );
        }
        result
    }
}
impl Drop for Editor {
    fn drop(&mut self) {
        let hwnd = self.1.window as HWND;
        let mut pid = 0;
        unsafe {
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == self.0.id() {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
        }
        let _ = self.0.wait();
    }
}

fn render_frame() {
    Timer::single_shot(Duration::from_millis(1), || {
        slint::quit_event_loop().unwrap()
    });
    slint::run_event_loop_until_quit().unwrap();
    assert_eq!(unsafe { DwmFlush() }, 0);
}

fn save_fixture(window: &slint::Window, file: &str) {
    if let Some(base) = std::env::var_os("BABELSNAP_REVIEW_UIA_DIR") {
        let dir = std::path::PathBuf::from(base);
        std::fs::create_dir_all(&dir).unwrap();
        let frame = window.take_snapshot().unwrap();
        let png = bs_docs::InPlaceImageRenderer::encode_rgba(
            frame.width(),
            frame.height(),
            frame.as_bytes().to_vec(),
        )
        .unwrap();
        std::fs::write(dir.join(file), png).unwrap();
    }
}

/// Exercise the native workbench, then reopen its isolated settings before using the
/// real selection worker. The fixture controller never registers global input hooks.
async fn configure_selection(ui: &MainWindow, fixture: &Fixture) {
    use crate::{
        UiPage,
        commands::{Command, Event},
        tests::{next, open},
        ui_bridge::{Bridge, UiState},
        ui_events::on_event,
    };
    use bs_core::ModuleId;
    use slint::{LogicalSize, Model};
    use std::sync::{Arc, Mutex};

    fixture.service.set_lab(MODULE, false).unwrap();
    let capture = fixture.service.binding(ModuleId::Capture).unwrap();
    let io = fixture.service.binding(ModuleId::IoTranslate).unwrap();
    let state = Arc::new(Mutex::new(UiState::default()));
    let (bus, mut events, task) = fixture.start();
    let bridge = Bridge::new(ui, bus.clone(), state.clone());
    bridge.bind(ui);
    bridge.bind_translation_history(ui);
    let reflect = |event| on_event(ui, &mut state.lock().unwrap(), event);
    reflect(next(&mut events, |e| matches!(e, Event::Snapshot(_))).await);
    ui.invoke_navigate(UiPage::Labs);
    ui.show().unwrap();
    ui.window().set_size(LogicalSize::new(1040., 600.));
    render_frame();
    ui.set_lab_search("划词".into());
    ui.invoke_filter_labs(ui.get_lab_search(), 0);
    render_frame();
    let row = ui.get_lab_cards().row_data(0).unwrap();
    assert!(row.has_settings && !row.enabled);
    assert_eq!(row.page, UiPage::Selection);
    save_fixture(ui.window(), "01-search-disabled.png");
    ui.invoke_inspect_module(row.page);
    render_frame();
    assert!(ui.get_inspecting_disabled());
    assert_eq!(ui.get_active_page(), row.page);
    assert!(
        !open(&fixture.paths)
            .settings
            .labs()
            .unwrap()
            .is_enabled(MODULE)
    );
    save_fixture(ui.window(), "02-inspect.png");
    ui.invoke_navigate(UiPage::Labs);
    ui.invoke_toggle_lab(row.page, true);
    reflect(
        next(
            &mut events,
            |e| matches!(e, Event::Snapshot(s) if s.labs.is_enabled(MODULE)),
        )
        .await,
    );
    ui.invoke_navigate(row.page);
    assert!(!ui.get_inspecting_disabled());
    let target = view_model::target_index("zh-Hans");
    assert_ne!(ui.get_binding().target_index, target);
    ui.invoke_module_target(target);
    reflect(next(&mut events, |e| matches!(e, Event::Snapshot(s) if s.pool.bindings()[&MODULE].target_language == "zh-Hans")).await);
    ui.invoke_navigate(UiPage::Capture);
    assert_eq!(
        ui.get_binding().target_index,
        view_model::target_index(&capture.target_language)
    );
    ui.invoke_navigate(row.page);
    render_frame();
    assert_eq!(ui.get_binding().target_index, target);
    save_fixture(ui.window(), "03-enabled-selection.png");
    ui.invoke_toggle_lab(row.page, false);
    reflect(
        next(
            &mut events,
            |e| matches!(e, Event::Snapshot(s) if !s.labs.is_enabled(MODULE)),
        )
        .await,
    );
    assert_eq!(ui.get_active_page(), UiPage::Labs);
    assert!(!ui.get_navigation().iter().any(|item| item.page == row.page));
    let saved = open(&fixture.paths);
    assert_eq!(saved.binding(MODULE).unwrap().target_language, "zh-Hans");
    assert_eq!(saved.binding(ModuleId::Capture).unwrap(), capture);
    assert_eq!(saved.binding(ModuleId::IoTranslate).unwrap(), io);
    ui.invoke_toggle_lab(row.page, true);
    reflect(
        next(
            &mut events,
            |e| matches!(e, Event::Snapshot(s) if s.labs.is_enabled(MODULE)),
        )
        .await,
    );
    ui.hide().unwrap();
    bus.send(Command::Stop).unwrap();
    task.await.unwrap();
    eprintln!("settings search=ok inspect=ok module_isolation=ok target=zh-Hans restore=ok");
}

#[test]
#[ignore = "opens a private RichEdit and the Slint popup on the interactive desktop"]
fn ctrl_drag_to_native_popup() {
    drag_to_popup(Control::RichEdit);
}

#[test]
#[ignore = "opens a private EDIT and the Slint popup on the interactive desktop"]
fn ctrl_drag_edit_to_native_popup() {
    drag_to_popup(Control::Edit);
}

fn drag_to_popup(control: Control) {
    bs_platform::enable_per_monitor_dpi_awareness();
    let mut builder = EventLoop::with_user_event();
    builder.with_any_thread(true);
    BackendSelector::new()
        .with_winit_event_loop_builder(builder)
        .with_winit_window_attributes_hook(window_attributes)
        .renderer_name("software".into())
        .select()
        .unwrap();
    let ui = MainWindow::new().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let fixture = Fixture::new(false);
    let diagnostics = bs_platform::diagnostics::start(&fixture.paths.data_root).unwrap();
    let service = &fixture.service;
    let listener = runtime
        .block_on(TcpListener::bind(("127.0.0.1", 0)))
        .unwrap();
    configure_mock(&fixture, &listener);
    let mut binding = service.binding(MODULE).unwrap();
    binding.translation_model_id = Some("openai-compatible".into());
    binding.target_language = "ja".into();
    service.select_module_binding(binding, true).unwrap();
    runtime.block_on(configure_selection(&ui, &fixture));
    let service = &std::sync::Arc::new(crate::tests::open(&fixture.paths));
    let binding = service.binding(MODULE).unwrap();
    assert_eq!(binding.target_language, "zh-Hans");
    assert_eq!(
        binding.translation_model_id.as_deref(),
        Some("openai-compatible")
    );
    let (input, mut rx) = mpsc::unbounded_channel();
    let mut coordinator = Coordinator::new(input, false);
    assert_eq!(
        coordinator.sync(service).unwrap(),
        Status::Notice("selection-both")
    );
    let (tx, _commands) = mpsc::unbounded_channel();
    let windows = RefCell::new(Floating::new(tx));
    let display = |event| windows.borrow_mut().display(&ui, event);
    render_frame();
    let editor = Editor::open(control);
    assert_eq!(editor.send(WM_GETTEXTLENGTH, 0, 0), SOURCE.len());
    for i in 0..31 {
        let sample = |input, x| bs_platform::SelectionSample {
            target: editor.1,
            input,
            point: IntPoint::new(x + 64, 80),
            time: Instant::now(),
            clipboard_sequence: 0,
            focus: bs_platform::foreground_sample().unwrap().focus,
        };
        // MK_CONTROL and MK_LBUTTON are sent to the fixture, never to the global input queue.
        editor.send(WM_LBUTTONDOWN, 9, (8 << 16) + 1);
        coordinator
            .update(
                Update::Input(
                    coordinator.epoch,
                    sample(SelectionInput::Down { held: true }, 1),
                ),
                service,
                &display,
            )
            .unwrap();
        editor.send(WM_MOUSEMOVE, 9, (8 << 16) + 560);
        let held = i % 2 == 0;
        if !held {
            coordinator
                .update(
                    Update::Input(
                        coordinator.epoch,
                        sample(
                            SelectionInput::Modifier {
                                key: bs_core::HoldModifier::Ctrl,
                                pressed: false,
                            },
                            555,
                        ),
                    ),
                    service,
                    &display,
                )
                .unwrap();
        }
        editor.send(WM_LBUTTONUP, if held { 8 } else { 0 }, (8 << 16) + 560);
        assert_eq!(
            editor.send(0x00b0 /* EM_GETSEL */, 0, 0),
            SOURCE.len() << 16
        );
        let started = Instant::now();
        let acquired = runtime.block_on(async {
            coordinator
                .update(
                    Update::Input(coordinator.epoch, sample(SelectionInput::Up { held }, 560)),
                    service,
                    &display,
                )
                .unwrap();
            timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap()
        });
        let acquired_us = started.elapsed().as_micros();
        match &acquired {
            Update::Acquired(_, text) => assert_eq!(text, SOURCE),
            Update::Finished(_, Err(e)) => panic!("acquisition failed: {e:?}"),
            _ => panic!("missing selection"),
        }
        coordinator.update(acquired, service, &display).unwrap();
        let popup = windows
            .borrow()
            .popup
            .as_ref()
            .unwrap()
            .component
            .clone_strong();
        render_frame();
        while !popup.window().is_visible() && started.elapsed() < Duration::from_secs(2) {
            render_frame();
        }
        assert!(popup.window().is_visible() && popup.get_busy());
        assert_eq!(popup.get_source(), SOURCE);
        let feedback_us = started.elapsed().as_micros();
        let done = runtime.block_on(async {
            reply(&mut accept_request(&listener, SOURCE).await, TRANSLATION).await;
            timeout(Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap()
        });
        coordinator.update(done, service, &display).unwrap();
        render_frame();
        let delivered_us = started.elapsed().as_micros();
        assert!(!popup.get_busy() && popup.get_translated() == TRANSLATION);
        assert_eq!(
            popup.get_target_index(),
            view_model::target_index("zh-Hans")
        );
        if i == 0 {
            save_fixture(popup.window(), "04-popup.png");
        }
        assert_eq!(unsafe { GetForegroundWindow() }, editor.1.window as HWND);
        let copied = Rc::new(RefCell::new(String::new()));
        let sink = copied.clone();
        bind_copy(&popup, |_| false);
        assert!(!popup.invoke_copy() && !popup.get_status().is_empty());
        let original_language = popup.global::<I18n>().get_english();
        popup.global::<I18n>().set_english(!original_language);
        assert!(popup.get_status().contains(if original_language {
            "剪贴板"
        } else {
            "Clipboard"
        }));
        bind_copy(&popup, move |text| {
            text.clone_into(&mut sink.borrow_mut());
            true
        });
        assert!(popup.invoke_copy() && popup.get_status().is_empty());
        popup.global::<I18n>().set_english(original_language);
        if i == 0 {
            popup.set_format_warning(true);
            bind_copy(&popup, |_| false);
            assert!(!popup.invoke_copy());
            bind_copy(&popup, |_| true);
            assert!(popup.invoke_copy());
            assert_eq!(
                popup.get_status(),
                feedback::notice("format-arguments", original_language)
            );
            popup.set_format_warning(false);
        }
        assert_eq!(copied.borrow().as_str(), TRANSLATION);
        coordinator
            .operation(
                Operation::Dismiss(coordinator.session_id()),
                service,
                &display,
            )
            .unwrap();
        assert!(!popup.window().is_visible());
        eprintln!(
            "iteration={i} held_at_release={held} uia_us={acquired_us} feedback_us={feedback_us} result_us={delivered_us}"
        );
    }
    runtime.block_on(coordinator.shutdown());
    if matches!(control, Control::Edit) {
        check_edit_boundaries(&editor);
    }
    drop(diagnostics);
    let path = bs_platform::diagnostics::log_path(&fixture.paths.data_root);
    if path.is_file() {
        let events = std::fs::read_to_string(path).unwrap();
        assert!(!events.contains(SOURCE) && !events.contains(TRANSLATION));
        for line in events.lines().filter(|line| line.starts_with("timing ")) {
            eprintln!("{line}");
        }
    }
}

fn check_edit_boundaries(editor: &Editor) {
    use windows_sys::Win32::UI::Controls::EM_SETSEL;
    let sample = bs_platform::foreground_sample().unwrap();
    assert_eq!(sample.target, editor.1);
    let read = |sample: bs_platform::SelectionSample| {
        bs_platform::acquire_selected_text_with_progress(
            bs_platform::SelectionSample {
                input: SelectionInput::Up { held: false },
                ..sample
            },
            bs_platform::SelectionSource::UiaOnly,
            bs_core::SelectionTriggerMode::HoldModifierDrag,
            &|| false,
            bs_platform::diagnostics::Trace::default(),
            |show| assert!(!show),
        )
        .unwrap()
    };
    editor.send(EM_SETSEL, 10, 12);
    assert_eq!(read(sample).as_deref(), Some("my"));
    editor.send(EM_SETSEL, 5, 5);
    assert_eq!(read(sample), None);
    editor.send(EM_SETSEL, 0, 9);
    assert_eq!(editor.send(FOCUS_SECOND_EDIT, 0, 0), 1);
    let second = bs_platform::foreground_sample().unwrap();
    assert_eq!(second.target, sample.target);
    assert_eq!(read(sample), None, "stale request read a sibling EDIT");
    assert_eq!(read(second).as_deref(), Some("second"));
    let other = Editor::open(Control::Edit);
    other.send(EM_SETSEL, 13, SOURCE.len() as isize);
    assert_ne!(other.1, sample.target);
    assert_eq!(
        read(second),
        None,
        "selection request outlived the foreground editor"
    );
    assert_eq!(unsafe { GetForegroundWindow() }, other.1.window as HWND);
    eprintln!("edit partial=ok empty=ok changed_foreground=blocked sibling_edit=blocked");
}
