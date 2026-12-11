use super::{Display, MODULE, Operation, Status};
use crate::{
    I18n, MainWindow, SelectionHover, SelectionPopup, ToastSource,
    commands::Command,
    controller::AppSnapshot,
    feedback, labels,
    ui_bridge::{english, shortcut_warning, show_notice},
    view_model,
};
use bs_core::{IntPoint, ModelKind};
#[cfg(not(target_os = "macos"))]
use slint::PhysicalPosition;
use slint::{
    ComponentHandle, SharedString,
    winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent},
};
use std::cell::{Cell, RefCell};
use tokio::sync::mpsc::UnboundedSender;

thread_local! {
    static CREATING_NONACTIVATING_WINDOW: Cell<bool> = const { Cell::new(false) };
    // Retained Slint components belong to the UI thread, never the event publisher.
    static FLOATING: RefCell<Option<Floating>> = const { RefCell::new(None) };
}
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW};
#[cfg(windows)]
const NONACTIVATING_EX_STYLE: u32 = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;

pub(crate) fn window_attributes(
    attrs: slint::winit_030::winit::window::WindowAttributes,
) -> slint::winit_030::winit::window::WindowAttributes {
    #[cfg(windows)]
    let attrs = crate::desktop::auxiliary_attributes(attrs);
    if CREATING_NONACTIVATING_WINDOW.get() {
        #[cfg(target_os = "linux")]
        let attrs = {
            use slint::winit_030::winit::platform::x11::{WindowAttributesExtX11, WindowType};
            attrs
                .with_override_redirect(true)
                .with_x11_window_type(vec![WindowType::Tooltip])
        };
        attrs.with_active(false)
    } else {
        attrs
    }
}
pub(crate) struct Floating {
    popup_id: u64,
    sender: UnboundedSender<Command>,
    hover: Option<FloatingWindow<SelectionHover>>,
    popup: Option<FloatingWindow<SelectionPopup>>,
    models: Vec<(String, SharedString)>,
    model_index: i32,
    status: Option<Status>,
    pub apps: Vec<String>,
}
#[cfg(windows)]
impl Drop for Floating {
    fn drop(&mut self) {
        if let Some(popup) = &self.popup {
            super::popup_dismiss::stop_for(&popup.component);
        }
    }
}

struct FloatingWindow<T: ComponentHandle + 'static> {
    component: T,
    #[cfg(windows)]
    opening: Option<slint::JoinHandle<()>>,
}
impl<T: ComponentHandle + 'static> FloatingWindow<T> {
    fn new(component: T) -> Self {
        Self {
            component,
            #[cfg(windows)]
            opening: None,
        }
    }

    fn hide(&mut self) {
        self.cancel_opening();
        let _ = self.component.hide();
    }

    fn cancel_opening(&mut self) {
        #[cfg(windows)]
        if let Some(opening) = self.opening.take() {
            opening.abort();
        }
    }

    fn show(
        &mut self,
        _ui: &MainWindow,
        anchor: Option<IntPoint>,
        timing: bs_platform::selection_diag::Timer,
        stage: &'static str,
        on_shown: fn(&T),
    ) -> Result<(), slint::PlatformError> {
        self.cancel_opening();
        let w = &self.component;
        if let Some(p) = anchor {
            place(w.window(), p, 12);
        }
        if w.window().is_visible() {
            on_shown(w);
            timing.finish(stage, "already_visible");
            return Ok(());
        }
        #[cfg(windows)]
        match w.window().with_winit_window(set_noactivate) {
            Some(true) => {}
            Some(false) => return Err(slint::PlatformError::Other("window setup failed".into())),
            None => {
                // Winit signals HWND readiness. Apply the style before showing the first frame.
                let w = w.clone_strong();
                let main = _ui.as_weak();
                let opening = slint::spawn_local(async move {
                    let configured = w
                        .window()
                        .winit_window()
                        .await
                        .is_ok_and(|native| set_noactivate(&native));
                    let shown = configured && w.show().is_ok();
                    timing.finish(stage, if shown { "shown" } else { "failed" });
                    if shown {
                        if let Some(p) = anchor {
                            place(w.window(), p, 12);
                        }
                        on_shown(&w);
                    } else if let Some(ui) = main.upgrade() {
                        let code = "selection-service-failed";
                        ui.set_selection_status(feedback::notice(code, english(&ui)).into());
                        show_notice(&ui, code, false);
                    }
                })
                .map_err(|error| slint::PlatformError::Other(error.to_string()))?;
                self.opening = Some(opening);
                return Ok(());
            }
        }
        w.show()?;
        if let Some(p) = anchor {
            place(w.window(), p, 12);
        }
        on_shown(w);
        timing.finish(stage, "shown");
        Ok(())
    }
}
impl<T: ComponentHandle + 'static> Drop for FloatingWindow<T> {
    fn drop(&mut self) {
        self.hide();
    }
}
// CoreGraphics reports desktop points. Winit's window geometry uses backing pixels.
fn window_rect(w: &slint::Window) -> bs_core::IntRect {
    let pos = w.position();
    let size = w.size();
    #[cfg(target_os = "macos")]
    let (pos, size) = (
        pos.to_logical(w.scale_factor()),
        size.to_logical(w.scale_factor()),
    );
    #[cfg(target_os = "macos")]
    let (x, y) = (pos.x.round() as i32, pos.y.round() as i32);
    #[cfg(not(target_os = "macos"))]
    let (x, y) = (pos.x, pos.y);
    bs_core::IntRect::new(x, y, size.width as i32, size.height as i32)
}
fn position(w: &slint::Window, p: IntPoint) {
    #[cfg(target_os = "macos")]
    let pos = slint::LogicalPosition::new(p.x as f32, p.y as f32).to_physical(w.scale_factor());
    #[cfg(not(target_os = "macos"))]
    let pos = PhysicalPosition::new(p.x, p.y);
    if w.position() != pos {
        w.set_position(pos)
    }
}
fn place(w: &slint::Window, anchor: IntPoint, offset: i32) {
    let preferred = IntPoint::new(
        anchor.x.saturating_add(offset),
        anchor.y.saturating_add(offset),
    );
    let Some(work) = bs_platform::popup_work_area(anchor) else {
        if offset != 0 {
            position(w, preferred);
        }
        return;
    };
    let rect = window_rect(w);
    let width = rect.width.min(work.width.max(1)) as u32;
    let height = rect.height.min(work.height.max(1)) as u32;
    if (width, height) != (rect.width as u32, rect.height as u32) {
        #[cfg(target_os = "macos")]
        w.set_size(slint::LogicalSize::new(width as f32, height as f32));
        #[cfg(not(target_os = "macos"))]
        w.set_size(slint::PhysicalSize::new(width, height));
    }
    position(
        w,
        bs_platform::clamp_to_work_area(preferred, width, height, work),
    );
}
fn reclamp(w: &slint::Window) {
    let rect = window_rect(w);
    place(w, IntPoint::new(rect.x, rect.y), 0);
}
fn contains(w: &slint::Window, p: IntPoint) -> bool {
    window_rect(w).contains(p)
}
fn nonactivating<T>(
    create: impl FnOnce() -> Result<T, slint::PlatformError>,
) -> Result<T, slint::PlatformError> {
    CREATING_NONACTIVATING_WINDOW.set(true);
    let window = crate::desktop::auxiliary_window(create);
    CREATING_NONACTIVATING_WINDOW.set(false);
    window
}

impl Floating {
    pub fn install(sender: UnboundedSender<Command>) {
        FLOATING.set(Some(Self::new(sender)));
    }

    pub fn uninstall() {
        FLOATING.set(None);
    }

    pub fn with<R>(f: impl FnOnce(&mut Self) -> R) -> Option<R> {
        FLOATING.with_borrow_mut(|slot| slot.as_mut().map(f))
    }

    fn new(sender: UnboundedSender<Command>) -> Self {
        Self {
            sender,
            popup_id: 0,
            hover: None,
            popup: None,
            models: Vec::new(),
            model_index: -1,
            status: None,
            apps: Vec::new(),
        }
    }
    pub fn refresh_models(&mut self, ui: &MainWindow, snapshot: &AppSnapshot) {
        let english = english(ui);
        let models: Vec<_> = snapshot
            .pool
            .assets()
            .iter()
            .filter(|asset| asset.kind == ModelKind::Translation && snapshot.model_ready(asset))
            .map(|asset| {
                (
                    asset.id.clone(),
                    SharedString::from(labels::model_name(asset, english)),
                )
            })
            .collect();
        let bound = snapshot.pool.resolve_module_translation(MODULE);
        self.model_index = models
            .iter()
            .position(|(id, _)| bound.is_some_and(|binding| *id == binding.asset.id))
            .map_or(-1, |i| i as i32);
        let changed = models != self.models;
        self.models = models;
        if let Some(w) = self.popup.as_ref().map(|w| &w.component) {
            w.global::<I18n>().set_english(english);
            if changed {
                self.paint_models(w);
            } else {
                w.set_model_index(self.model_index);
            }
        }
    }
    fn paint_models(&self, w: &SelectionPopup) {
        w.set_translation_models(view_model::list(
            self.models.iter().map(|(_, name)| name.clone()),
        ));
        w.set_model_index(self.model_index);
        let ids: Vec<_> = self.models.iter().map(|(id, _)| id.clone()).collect();
        let tx = self.sender.clone();
        let session = self.popup_id;
        w.on_select_model(move |index| {
            if let Some(id) = ids.get(index as usize) {
                let _ = tx.send(Command::Selection(Operation::Retry(
                    session,
                    None,
                    Some(id.clone()),
                )));
            }
        });
    }
    pub fn paint_status(&self, ui: &MainWindow) {
        if let Some(status) = &self.status {
            let en = english(ui);
            ui.set_selection_status(match status {
                Status::Notice(code) => feedback::notice(code, en).into(),
                Status::HotkeyConflict { shortcut, retained } => {
                    feedback::selection_shortcut_conflict(shortcut, *retained, en).into()
                }
            });
        }
    }
    pub fn display(&mut self, ui: &MainWindow, d: Display) {
        match d {
            Display::Status(status) => {
                match &status {
                    Status::HotkeyConflict { shortcut, retained } => shortcut_warning(
                        ui,
                        ToastSource::SelectionShortcut,
                        Some(&feedback::selection_shortcut_conflict(
                            shortcut,
                            *retained,
                            english(ui),
                        )),
                    ),
                    Status::Notice(
                        "selection-hotkey" | "selection-keyboard" | "selection-both"
                        | "selection-mouse" | "selection-paused",
                    ) => {
                        shortcut_warning(ui, ToastSource::SelectionShortcut, None);
                    }
                    _ => {}
                }
                self.status = Some(status);
            }
            Display::Apps(apps) => {
                ui.set_selection_apps(view_model::list(apps.iter().map(|a| {
                    SharedString::from(format!("{} ({})", a.display_name, a.process_name))
                })));
                self.apps = apps.into_iter().map(|a| a.process_name).collect();
            }
            Display::Close => {
                self.hide_hover();
                self.popup_id = 0;
                if let Some(popup) = &mut self.popup {
                    #[cfg(windows)]
                    super::popup_dismiss::stop_for(&popup.component);
                    popup.hide();
                    popup.component.set_source("".into());
                    popup.component.set_translated("".into());
                    popup.component.set_pinned(false);
                    popup.component.on_save(|| {});
                }
            }
            Display::Outside(p) => {
                if self
                    .hover
                    .as_ref()
                    .is_some_and(|w| !contains(w.component.window(), p))
                {
                    self.hide_hover();
                }
                #[cfg(not(windows))]
                if let Some(w) = self.popup.as_ref().map(|w| &w.component)
                    && w.window().is_visible()
                    && !w.get_pinned()
                    && !contains(w.window(), p)
                {
                    w.invoke_dismiss();
                }
            }
            Display::Hover(id, p) => {
                self.hide_hover();
                let timing = bs_platform::selection_diag::Timer::start();
                if self.show_hover(ui, id, p, timing).is_err() {
                    timing.finish("hover_first_show", "failed");
                    self.status = Some(Status::Notice("selection-service-failed"));
                }
            }
            Display::Busy(id, p, text, target) => {
                self.hide_hover();
                let timing = bs_platform::selection_diag::Timer::start();
                if self.show_popup(ui, id, p, text, target, timing).is_err() {
                    timing.finish("popup_show", "failed");
                    self.status = Some(Status::Notice("selection-service-failed"));
                }
            }
            Display::Done(id, out) => {
                if let Some(w) = self.popup.as_ref().map(|w| &w.component)
                    && self.popup_id == id
                {
                    w.set_busy(false);
                    w.set_translated(out.entry.translated_text.as_str().into());
                    w.set_status(format!("{} ms", out.entry.latency_ms).into());
                    let tx = self.sender.clone();
                    w.on_save(move || {
                        let _ = tx.send(Command::SaveText(out.clone()));
                    });
                }
            }
            #[cfg(windows)]
            Display::DragMiss(point, code) => {
                self.status = Some(Status::Notice(code));
                crate::capture::win_toast::show(
                    feedback::notice(code, english(ui)),
                    bs_core::IntRect::new(point.x, point.y, 1, 1),
                );
            }
            Display::Failed(id, code, notify) => {
                self.status = Some(Status::Notice(code));
                if notify {
                    show_notice(ui, code, false);
                }
                if let Some(w) = self.popup.as_ref().map(|w| &w.component)
                    && self.popup_id == id
                {
                    w.set_busy(false);
                    w.set_status(feedback::notice(code, english(ui)).into());
                }
            }
        }
        self.paint_status(ui);
    }
    fn hide_hover(&mut self) {
        if let Some(hover) = &mut self.hover {
            hover.hide();
        }
    }

    fn show_hover(
        &mut self,
        ui: &MainWindow,
        id: u64,
        p: IntPoint,
        timing: bs_platform::selection_diag::Timer,
    ) -> Result<(), slint::PlatformError> {
        if self.hover.is_none() {
            let w = nonactivating(SelectionHover::new)?;
            let bounds = w.as_weak();
            w.on_check_bounds(move || {
                if let Some(w) = bounds.upgrade()
                    && w.window().is_visible()
                {
                    reclamp(w.window());
                }
            });
            w.window().on_winit_window_event(|win, ev| {
                if matches!(
                    ev,
                    WindowEvent::Resized(_)
                        | WindowEvent::ScaleFactorChanged { .. }
                        | WindowEvent::Moved(_)
                ) {
                    reclamp(win);
                }
                EventResult::Propagate
            });
            self.hover = Some(FloatingWindow::new(w));
        }
        let hover = self.hover.as_mut().expect("hover window initialized");
        let w = &hover.component;
        w.set_cjk_font_family(ui.get_cjk_font_family());
        let weak = w.as_weak();
        let tx = self.sender.clone();
        w.on_translate(move || {
            if let Some(w) = weak.upgrade() {
                let _ = w.hide();
            }
            let _ = tx.send(Command::Selection(Operation::Hover(id)));
        });
        hover.show(ui, Some(p), timing, "hover_first_show", |_| {})
    }
    fn show_popup(
        &mut self,
        ui: &MainWindow,
        id: u64,
        p: IntPoint,
        text: String,
        target: String,
        timing: bs_platform::selection_diag::Timer,
    ) -> Result<(), slint::PlatformError> {
        if self.popup.is_none() {
            #[cfg(windows)]
            let w = nonactivating(SelectionPopup::new)?;
            #[cfg(not(windows))]
            let w = SelectionPopup::new()?;
            // Winit can size the first frame from the content's minimum.
            w.window().set_size(slint::LogicalSize::new(
                w.get_initial_width(),
                w.get_initial_height(),
            ));
            bind_popup_window(&w);
            self.popup = Some(FloatingWindow::new(w));
        }
        let w = &self.popup.as_ref().expect("popup initialized").component;
        let first_show = !w.window().is_visible();
        let reposition = first_show || (self.popup_id != id && !w.get_pinned());
        w.set_cjk_font_family(ui.get_cjk_font_family());
        w.global::<I18n>().set_english(english(ui));
        let new_session = self.popup_id != id || first_show;
        self.popup_id = id;
        if new_session {
            #[cfg(windows)]
            super::popup_dismiss::stop_for(w);
            self.paint_models(w);
        }
        w.set_busy(true);
        w.set_status("".into());
        w.set_source(text.into());
        w.set_translated("".into());
        w.set_target_index(view_model::target_index(&target));
        if new_session {
            w.invoke_reset_session();
        }
        let weak = w.as_weak();
        let tx = self.sender.clone();
        w.on_dismiss(move || {
            if let Some(w) = weak.upgrade() {
                #[cfg(windows)]
                super::popup_dismiss::stop_for(&w);
                let _ = w.hide();
            }
            let _ = tx.send(Command::Selection(Operation::Dismiss(id)));
        });
        let tx = self.sender.clone();
        w.on_retry(move || {
            let _ = tx.send(Command::Selection(Operation::Retry(id, None, None)));
        });
        let tx = self.sender.clone();
        w.on_target(move |i| {
            let _ = tx.send(Command::Selection(Operation::Retry(
                id,
                Some(view_model::language(i + 1).into()),
                None,
            )));
        });
        w.on_save(|| {});
        let popup = self.popup.as_mut().expect("popup initialized");
        popup.show(
            ui,
            reposition.then_some(p),
            timing,
            "popup_show",
            popup_shown,
        )?;
        #[cfg(not(windows))]
        if first_show {
            popup
                .component
                .window()
                .with_winit_window(|native| native.focus_window());
        }
        Ok(())
    }
}

fn popup_shown(_w: &SelectionPopup) {
    #[cfg(windows)]
    super::popup_dismiss::refresh(_w);
}

fn bind_popup_window(w: &SelectionPopup) {
    #[cfg(windows)]
    {
        let weak = w.as_weak();
        w.on_pin_changed(move || {
            if let Some(w) = weak.upgrade() {
                super::popup_dismiss::refresh(&w);
            }
        });
    }
    let bounds = w.as_weak();
    w.on_check_bounds(move || {
        if let Some(w) = bounds.upgrade()
            && w.window().is_visible()
        {
            reclamp(w.window());
        }
    });
    let weak = w.as_weak();
    w.on_drag(move || {
        if let Some(w) = weak.upgrade() {
            w.window().with_winit_window(|native| {
                let _ = native.drag_window();
            });
        }
    });
    let weak = w.as_weak();
    w.on_copy(move || {
        let Some(w) = weak.upgrade() else {
            return false;
        };
        if crate::ui_bridge::write_clipboard_text(w.get_translated().as_str()).is_ok() {
            true
        } else {
            w.set_status(feedback::notice("clipboard", w.global::<I18n>().get_english()).into());
            false
        }
    });
    let weak = w.as_weak();
    w.window().on_winit_window_event(move |win, ev| {
        match ev {
            WindowEvent::Focused(false) => {
                if let Some(w) = weak.upgrade()
                    && w.window().is_visible()
                    && !w.get_pinned()
                {
                    bs_platform::selection_diag::Timer::start()
                        .finish("popup_dismiss", "focus_lost");
                    w.invoke_dismiss();
                }
            }
            WindowEvent::ScaleFactorChanged { .. }
            | WindowEvent::Resized(_)
            | WindowEvent::Moved(_) => reclamp(win),
            _ => {}
        }
        EventResult::Propagate
    });
    let weak = w.as_weak();
    w.window().on_close_requested(move || {
        if let Some(w) = weak.upgrade() {
            w.invoke_dismiss();
        }
        slint::CloseRequestResponse::HideWindow
    });
}
#[cfg(windows)]
fn set_noactivate(native: &slint::winit_030::winit::window::Window) -> bool {
    native_hwnd(native).is_some_and(configure_noactivate_hwnd)
}
#[cfg(windows)]
pub(super) fn native_hwnd(
    native: &slint::winit_030::winit::window::Window,
) -> Option<windows_sys::Win32::Foundation::HWND> {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let RawWindowHandle::Win32(handle) = native.window_handle().ok()?.as_raw() else {
        return None;
    };
    Some(handle.hwnd.get() as _)
}
#[cfg(windows)]
fn configure_noactivate_hwnd(hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    use std::ptr::null_mut;
    use windows_sys::Win32::UI::{Shell::SetWindowSubclass, WindowsAndMessaging::*};

    unsafe {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        SetWindowLongW(
            hwnd,
            GWL_EXSTYLE,
            ((style | NONACTIVATING_EX_STYLE) & !WS_EX_APPWINDOW) as i32,
        );
        GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & NONACTIVATING_EX_STYLE == NONACTIVATING_EX_STYLE
            && SetWindowSubclass(hwnd, Some(noactivate_window_proc), 0, 0) != 0
            && SetWindowPos(
                hwnd,
                null_mut(),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            ) != 0
    }
}
#[cfg(windows)]
unsafe extern "system" fn noactivate_window_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    message: u32,
    wparam: usize,
    lparam: isize,
    subclass: usize,
    _: usize,
) -> isize {
    use windows_sys::Win32::UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass},
        WindowsAndMessaging::{
            GWL_EXSTYLE, MA_NOACTIVATE, STYLESTRUCT, WM_MOUSEACTIVATE, WM_NCDESTROY, WM_SHOWWINDOW,
            WM_STYLECHANGING,
        },
    };

    if message == WM_MOUSEACTIVATE {
        return MA_NOACTIVATE as isize;
    }
    if message == super::popup_dismiss::MESSAGE {
        super::popup_dismiss::dispatch(hwnd, wparam);
        return 0;
    }
    if message == WM_NCDESTROY || (message == WM_SHOWWINDOW && wparam == 0) {
        super::popup_dismiss::stop(hwnd);
    }
    unsafe {
        if message == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(noactivate_window_proc), subclass);
        }
        let result = DefSubclassProc(hwnd, message, wparam, lparam);
        if message == WM_STYLECHANGING && wparam as i32 == GWL_EXSTYLE && lparam != 0 {
            // Winit replaces the extended style when showing the window.
            // WM_STYLECHANGING provides a writable STYLESTRUCT for this call.
            let style = &mut (*(lparam as *mut STYLESTRUCT)).styleNew;
            *style = (*style | NONACTIVATING_EX_STYLE)
                & !windows_sys::Win32::UI::WindowsAndMessaging::WS_EX_APPWINDOW;
        }
        result
    }
}

#[cfg(all(windows, test))]
#[path = "window_tests.rs"]
mod tests;
