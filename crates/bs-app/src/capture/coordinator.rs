#[cfg(not(windows))]
use super::CaptureWork;
use super::{Result, image::Source, ocr_window, pin_window};
#[cfg(windows)]
use super::{
    image,
    win_overlay::{self, Action},
    win_scroll_host,
    work::RecognizedText,
};
use crate::{
    MainWindow,
    commands::Command,
    ui_bridge::{Bridge, toast},
};
use bs_core::ModuleId;
use bs_platform::{CapturedFrame, PlatformBundle, ScreenCapturer};
use slint::ComponentHandle;
#[cfg(windows)]
use slint::winit_030::{
    WinitWindowAccessor,
    winit::raw_window_handle::{HasWindowHandle, RawWindowHandle},
};
use std::{cell::Cell, path::PathBuf, rc::Rc};
use tokio::sync::{mpsc::UnboundedSender, oneshot};

pub(super) enum Output {
    Cancelled,
    Notice(String),
    Pin(CapturedFrame, bs_core::IntPoint),
    #[cfg(windows)]
    Recognized(CapturedFrame, RecognizedText),
    #[cfg(not(windows))]
    Ocr(CapturedFrame, Vec<u8>),
    #[cfg(not(windows))]
    Translate(Vec<u8>),
}
#[cfg(windows)]
fn capture(directory: PathBuf, sender: UnboundedSender<Command>) -> Result<Output> {
    let desktop = PlatformBundle
        .capture_virtual_desktop_rgba()
        .map_err(|e| e.to_string())?;
    let bounds = desktop.bounds;
    let mut notice = String::new();
    let mut recognized = None;
    let Some((action, selected)) = win_overlay::run(desktop, sender, |action, image, text| {
        recognized = text;
        notice = match action {
            Action::Save => format!(
                "已保存到 {}",
                image::save(&directory, |out| image.write(out))?.display()
            ),
            Action::Copy => {
                image::copy(&image.materialize()?)?;
                "已复制截图".into()
            }
            _ => return Ok(()),
        };
        Ok(())
    })?
    else {
        return Ok(Output::Cancelled);
    };
    let origin = bs_core::IntPoint::new(bounds.x + selected.rect.x, bounds.y + selected.rect.y);
    match action {
        Action::Scroll => {
            let region = bs_core::IntRect::new(
                origin.x,
                origin.y,
                selected.rect.width,
                selected.rect.height,
            );
            drop(selected);
            finish_scroll(win_scroll_host::run(bounds, region)?, &directory)
        }
        Action::Save | Action::Copy => Ok(Output::Notice(notice)),
        Action::Pin => Ok(Output::Pin(selected.materialize()?, origin)),
        Action::Ocr => Ok(Output::Recognized(
            selected.materialize()?,
            recognized.ok_or("识别结果已失效")?,
        )),
        Action::Translate => Err("截图翻译结果已失效".into()),
    }
}
#[cfg(windows)]
fn finish_scroll(outcome: win_scroll_host::Outcome, directory: &std::path::Path) -> Result<Output> {
    use win_scroll_host::Outcome;
    let copy = |frame: CapturedFrame| {
        image::copy(&frame)?;
        Ok(Output::Notice("已复制长截图".into()))
    };
    let saved = |path: PathBuf| Output::Notice(format!("已保存到 {}", path.display()));
    match outcome {
        Outcome::Cancelled => Ok(Output::Cancelled),
        Outcome::Edited(Action::Save, frame) => {
            image::save(directory, |out| image::encode(out, &frame)).map(saved)
        }
        Outcome::Edited(_, frame) => copy(frame),
        Outcome::Complete(session) => copy(win_scroll_host::materialize(&session)),
        Outcome::Save(session) => {
            let source = Source::Scroll(session);
            let mut selected = image::SelectionImage {
                rect: source.bounds(),
                source,
                document: Default::default(),
                translated: None,
            };
            image::save(directory, |out| selected.write(out)).map(saved)
        }
    }
}
pub(super) async fn receive<T>(
    rx: oneshot::Receiver<crate::controller::AppResult<T>>,
) -> Result<T> {
    rx.await
        .map_err(|_| "截图服务已关闭".to_owned())?
        .map_err(|e| e.to_string())
}
async fn present(
    output: Output,
    ui: &MainWindow,
    sender: UnboundedSender<Command>,
    directory: PathBuf,
) -> Result<()> {
    match output {
        Output::Cancelled => Ok(()),
        Output::Notice(message) => {
            toast(ui, message, false);
            Ok(())
        }
        Output::Pin(frame, origin) => pin_window::open(frame, origin, directory, sender).map(drop),
        #[cfg(windows)]
        Output::Recognized(frame, text) => ocr_window::open(frame, text, sender).map(drop),
        #[cfg(not(windows))]
        Output::Ocr(frame, png) => {
            toast(ui, "正在识别截图…".into(), false);
            let (tx, rx) = oneshot::channel();
            sender
                .send(Command::CaptureWork(CaptureWork::Recognize(png, tx)))
                .map_err(|_| "截图服务已关闭")?;
            let text = receive(rx).await?;
            ocr_window::open(frame, text, sender)?;
            toast(ui, "截图识别完成".into(), false);
            Ok(())
        }
        #[cfg(not(windows))]
        Output::Translate(png) => {
            toast(ui, "正在翻译截图…".into(), false);
            let (tx, rx) = oneshot::channel();
            sender
                .send(Command::CaptureWork(CaptureWork::Translate(png, tx)))
                .map_err(|_| "截图服务已关闭")?;
            ocr_window::translated(receive(rx).await?)?;
            toast(ui, "截图翻译完成".into(), false);
            Ok(())
        }
    }
}

thread_local! {static ACTIVE:Cell<bool>=const{Cell::new(false)};}
pub(super) struct SessionLease;
impl SessionLease {
    pub fn acquire() -> Option<Self> {
        if ACTIVE.replace(true) {
            None
        } else {
            Some(Self)
        }
    }
}
impl Drop for SessionLease {
    fn drop(&mut self) {
        ACTIVE.set(false);
    }
}
pub fn bind(bridge: &Rc<Bridge>, ui: &MainWindow) {
    ui.on_launch_capture(bridge.listen0(move |b, ui| {
        let Some(lease) = SessionLease::acquire() else {
            return;
        };
        let (hide, directory) = {
            let state = b.state.lock().expect("UI state poisoned");
            let Some(s) = &state.snapshot else { return };
            if !s.labs.is_enabled(ModuleId::Capture) {
                return;
            }
            (
                s.capture.hide_main_window_on_capture,
                s.general.results_directory.clone(),
            )
        };
        #[cfg(windows)]
        let handle = ui
            .window()
            .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
                RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
                _ => None,
            })
            .flatten();
        #[cfg(windows)]
        let guard = if hide && ui.window().is_visible() {
            match handle {
                Some(h) => Some(bs_platform::hide_window_for_capture(h)),
                None => {
                    toast(ui, "无法获取主窗口句柄".into(), true);
                    return;
                }
            }
        } else {
            None
        };
        #[cfg(not(windows))]
        let restore = hide && ui.window().is_visible();
        #[cfg(not(windows))]
        if restore && let Err(e) = ui.hide() {
            toast(ui, e.to_string(), true);
            return;
        }
        let (tx, rx) = oneshot::channel();
        #[cfg(windows)]
        let dest = directory.clone();
        #[cfg(windows)]
        let capture_sender = b.sender.clone();
        if std::thread::Builder::new()
            .name("capture-overlay".into())
            .spawn(move || {
                #[cfg(windows)]
                let _ = tx.send(capture(dest, capture_sender));
                #[cfg(not(windows))]
                let _ = tx.send(
                    PlatformBundle
                        .capture_virtual_desktop_rgba()
                        .map_err(|e| e.to_string()),
                );
            })
            .is_err()
        {
            #[cfg(not(windows))]
            if restore {
                let _ = ui.show();
            }
            toast(ui, "无法启动截图线程".into(), true);
            return;
        }

        let weak = ui.as_weak();
        let sender = b.sender.clone();
        let _ = slint::spawn_local(async move {
            let output = rx.await.unwrap_or_else(|_| Err("截图线程已停止".into()));
            #[cfg(windows)]
            drop(guard);
            #[cfg(not(windows))]
            let output = match output {
                Ok(snapshot) => {
                    super::slint_overlay::capture(Source::Desktop(snapshot), &directory).await
                }
                Err(e) => Err(e),
            };
            if let Some(ui) = weak.upgrade() {
                #[cfg(not(windows))]
                if restore {
                    let _ = ui.show();
                }
                let result = match output {
                    Ok(o) => present(o, &ui, sender, directory).await,
                    Err(e) => Err(e),
                };
                if let Err(error) = result {
                    toast(&ui, error, true);
                }
            }
            drop(lease);
        });
    }));
}

#[cfg(all(windows, test))]
#[test]
fn scroll_completion_exports_the_stitched_pixels() {
    use bs_core::{FrameView, ScrollSession};
    let directory = tempfile::tempdir().unwrap();
    let rgba = (0_u8..80)
        .flat_map(|y| {
            (0_u8..64).flat_map(move |x| {
                [
                    x.wrapping_mul(17) ^ y.wrapping_mul(53),
                    y.wrapping_mul(73),
                    x ^ y,
                    255,
                ]
            })
        })
        .collect::<Vec<_>>();
    let session = || {
        let mut s =
            ScrollSession::new(FrameView::rgba(64, 64, &rgba[..64 * 64 * 4]), 200, false).unwrap();
        s.append_frame(FrameView::rgba(64, 64, &rgba[16 * 64 * 4..]))
            .unwrap();
        assert_eq!(s.total_height(), 80);
        s
    };
    let finish = |action| finish_scroll(action, directory.path()).unwrap();
    assert!(matches!(
        finish(win_scroll_host::Outcome::Save(session())),
        Output::Notice(_)
    ));
    let files = std::fs::read_dir(directory.path())
        .unwrap()
        .collect::<std::io::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(files.len(), 1);
    let png = slint::Image::load_from_path(&files[0].path()).unwrap();
    let pixels = png.to_rgba8().unwrap();
    assert_eq!((pixels.width(), pixels.height()), (64, 80));
    assert_eq!(pixels.as_bytes(), rgba.as_slice());

    // Only the private window station has a clipboard reserved for this test.
    if std::env::var_os("BABELSNAP_PRIVATE_CLIPBOARD_REVIEW").is_some() {
        assert!(matches!(
            finish(win_scroll_host::Outcome::Complete(session())),
            Output::Notice(_)
        ));
        let copied = crate::ui_bridge::with_clipboard(|c| c.get_image()).unwrap();
        assert_eq!((copied.width, copied.height), (64, 80));
        assert_eq!(copied.bytes.as_ref(), rgba.as_slice());
    }
}
