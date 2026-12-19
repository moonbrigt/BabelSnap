use std::{
    fs,
    io::{BufRead as _, BufReader, Write as _},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use bs_capture::TallPngEncoder;
use bs_core::{
    ModuleId, StartupOptions,
    update::{InstallKind, MANIFEST_NAME},
};
use bs_providers::{ProviderError, TranslationHttpClient};
use bs_storage::{AppDataPaths, JsonSettingsStore};
use slint::{
    BackendSelector, ComponentHandle, Timer, TimerMode,
    platform::{Key, WindowEvent},
    winit_030::{
        WinitWindowAccessor,
        winit::{event_loop::EventLoop, platform::windows::EventLoopBuilderExtWindows},
    },
};

use crate::{MainWindow, UiPage, UpdatePhase};

struct Review {
    output: PathBuf,
    root: PathBuf,
    origin: String,
    stop: AtomicBool,
    done: AtomicBool,
    downloads: AtomicUsize,
    cancel_requested: AtomicBool,
}

static REVIEW: OnceLock<Review> = OnceLock::new();
fn next_version() -> &'static str {
    static TAG: OnceLock<String> = OnceLock::new();
    TAG.get_or_init(|| {
        let current = bs_core::parse_semver(bs_core::APP_VERSION).unwrap();
        format!("v{}.{}.{}", current.major, current.minor, current.patch + 1)
    })
}

pub(crate) fn active(root: &Path) -> bool {
    REVIEW.get().is_some_and(|review| review.root == root)
}

pub(crate) fn mock_http(root: &Path) -> Option<Result<TranslationHttpClient, ProviderError>> {
    REVIEW
        .get()
        .filter(|review| review.root == root)
        .map(|review| {
            TranslationHttpClient::new()?
                .with_origin_override("https://api.github.com", &review.origin)?
                .with_origin_override("https://github.com", &review.origin)
        })
}

pub(crate) fn test_backend(backend: BackendSelector) -> BackendSelector {
    let mut builder = EventLoop::with_user_event();
    builder.with_any_thread(true);
    backend.with_winit_event_loop_builder(builder)
}

#[test]
#[ignore = "opens an isolated window on the existing Windows desktop"]
fn existing_desktop_update_flow() {
    bs_platform::enable_per_monitor_dpi_awareness();
    let output = std::env::var_os("BABELSNAP_DESKTOP_REVIEW_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp/verify-081"),
        PathBuf::from,
    );
    fs::create_dir_all(&output).unwrap();
    let isolated = tempfile::tempdir_in(&output).unwrap();
    let paths = AppDataPaths::resolve(&StartupOptions {
        isolated: true,
        data_root: Some(isolated.path().into()),
    })
    .unwrap();
    let settings = JsonSettingsStore::open(&paths).unwrap();
    let mut labs = settings.labs().unwrap();
    for module in [ModuleId::Capture, ModuleId::SelectionTranslate] {
        labs = labs.with_toggle(module, false);
    }
    settings.save_labs(&labs).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    assert!(
        REVIEW
            .set(Review {
                output,
                root: paths.data_root.clone(),
                origin: format!("http://{}", listener.local_addr().unwrap()),
                stop: false.into(),
                done: false.into(),
                downloads: 0.into(),
                cancel_requested: false.into(),
            })
            .is_ok()
    );
    let review = REVIEW.get().unwrap();
    let server = thread::spawn(move || {
        while !review.stop.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((socket, _)) => serve(socket, review),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(20))
                }
                Err(error) => panic!("{error}"),
            }
        }
    });
    let result = crate::run_app(paths.clone(), false, None, None, Instant::now());
    review.stop.store(true, Ordering::Release);
    server.join().unwrap();
    result.unwrap();
    assert!(review.done.load(Ordering::Acquire));
    let settings = JsonSettingsStore::open(&paths).unwrap().general().unwrap();
    assert!(!settings.auto_check_updates);
    assert_eq!(
        settings.ignored_update_version.as_deref(),
        Some(next_version())
    );
}

pub(crate) fn attach(window: &MainWindow, root: &Path) -> Option<Timer> {
    let review = REVIEW.get().filter(|review| review.root == root)?;
    let weak = window.as_weak();
    let timer = Timer::default();
    let step = std::cell::Cell::new(0);
    let since = std::cell::Cell::new(Instant::now());
    timer.start(TimerMode::Repeated, Duration::from_millis(120), move || {
        let Some(ui) = weak.upgrade() else { return };
        if since.get().elapsed() > Duration::from_secs(35) {
            eprintln!("desktop update flow timed out at stage {}", step.get());
            slint::quit_event_loop().unwrap();
        }
        if interact(&ui, review, step.get()) {
            step.set(step.get() + 1);
            since.set(Instant::now());
        }
    });
    Some(timer)
}

fn interact(ui: &MainWindow, review: &Review, step: usize) -> bool {
    match step {
        0 if ui.get_update_available() => {
            assert!(!ui.get_update_open());
            assert!(ui.get_toast().is_empty());
            screenshot(ui, review, "01-sidebar-update-badge.png");
            ui.invoke_navigate(UiPage::General);
        }
        1 if ui.get_active_page() == UiPage::General => {
            assert!(ui.get_settings().auto_check_updates);
            screenshot(ui, review, "02-settings-auto-update-toggle.png");
            ui.invoke_show_update();
        }
        2 if ui.get_update_open() => {
            assert_eq!(ui.get_update_version().as_str(), next_version());
            assert!(ui.get_update_notes().contains("下载进度"));
            screenshot(ui, review, "03-update-modal-ready.png");
            ui.window().dispatch_event(WindowEvent::KeyPressed {
                text: Key::Escape.into(),
            });
        }
        3 if !ui.get_update_open() => ui.invoke_check_update(),
        4 if ui.get_update_open() => ui.invoke_download_update(),
        5 if ui.get_update_phase() == UpdatePhase::Downloading
            && ui.get_update_progress() > 0.4 =>
        {
            screenshot(ui, review, "04-update-modal-downloading.png");
            ui.invoke_cancel_update();
            review.cancel_requested.store(true, Ordering::Release);
        }
        6 if ui.get_update_phase() == UpdatePhase::Ready => ui.invoke_download_update(),
        7 if ui.get_update_phase() == UpdatePhase::Error => {
            assert!(ui.get_update_error().contains("SHA-256"));
            screenshot(ui, review, "05-update-modal-error-fallback.png");
            ui.invoke_dismiss_update();
            ui.invoke_show_update();
        }
        8 if ui.get_update_open() && ui.get_update_phase() == UpdatePhase::Ready => {
            ui.invoke_ignore_update()
        }
        9 if !ui.get_update_open() && !ui.get_update_available() => {
            ui.invoke_auto_check_updates(false)
        }
        10 if !ui.get_settings().auto_check_updates => ui.invoke_check_update(),
        11 if ui.get_update_open() && ui.get_update_phase() == UpdatePhase::Ready => {
            assert!(!ui.get_update_available());
            review.done.store(true, Ordering::Release);
            slint::quit_event_loop().unwrap();
        }
        _ => return false,
    }
    true
}

fn screenshot(ui: &MainWindow, review: &Review, filename: &str) {
    assert!(
        ui.window()
            .with_winit_window(|window| window.is_visible() == Some(true))
            .unwrap_or(false)
    );
    let snapshot = ui.window().take_snapshot().unwrap();
    let path = review.output.join(filename);
    TallPngEncoder::encode(
        fs::File::create(&path).unwrap(),
        snapshot.width(),
        snapshot.height(),
        |rows| rows.write_band(snapshot.as_bytes()),
    )
    .unwrap();
    println!(
        "{} {}x{} scale={}",
        path.display(),
        snapshot.width(),
        snapshot.height(),
        ui.window().scale_factor()
    );
}

fn serve(mut socket: TcpStream, review: &Review) {
    socket.set_nonblocking(false).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    socket
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(&socket);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let path = line
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_owned();
    while line != "\r\n" {
        line.clear();
        if reader.read_line(&mut line).unwrap() == 0 {
            break;
        }
    }
    let version = next_version();
    let asset = InstallKind::Portable.asset_name(version);
    let url = format!("{}/download/{version}", bs_core::UPDATE_RELEASES_PAGE_URL);
    if path.ends_with("/latest") {
        let body = format!(
            r###"{{"tag_name":"{version}","body":"## 更新内容\n- 新增便携版与安装版一键更新\n- 下载进度支持取消\n- 使用 SHA-256 核对更新文件\n\n## 细节改进\n- 后台静默检查并在侧栏提示\n- 可在通用设置关闭自动检查\n- 支持忽略当前版本提示\n- 便携版更新保留隔离数据目录\n- 错误时可打开发布页面\n- 关闭窗口时继续在托盘运行","assets":[{{"name":"{asset}","browser_download_url":"{url}/{asset}"}},{{"name":"{MANIFEST_NAME}","browser_download_url":"{url}/{MANIFEST_NAME}"}}]}}"###
        );
        reply(&mut socket, body.as_bytes());
    } else if path.ends_with(MANIFEST_NAME) {
        reply(
            &mut socket,
            format!("{}  {asset}\n", "00".repeat(32)).as_bytes(),
        );
    } else {
        let first = review.downloads.fetch_add(1, Ordering::Relaxed) == 0;
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Length: 25600000\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        let block = vec![b'x'; 800_000];
        for n in 0..32 {
            // Give the controller's throttled progress callback a chunk after its refresh interval.
            if first && n >= 12 {
                thread::sleep(Duration::from_millis(150));
            }
            if socket.write_all(&block).is_err() {
                break;
            }
            if first && n == 13 {
                let deadline = Instant::now() + Duration::from_secs(8);
                while !review.cancel_requested.load(Ordering::Acquire) && Instant::now() < deadline
                {
                    thread::sleep(Duration::from_millis(20));
                }
                return;
            }
        }
    }
}

fn reply(socket: &mut TcpStream, body: &[u8]) {
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .unwrap();
    socket.write_all(body).unwrap();
}
