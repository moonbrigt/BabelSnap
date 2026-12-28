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
use bs_platform::diagnostics::{Stage, Trace};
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
        #[cfg(windows)]
        let attrs =
            attrs.with_window_level(slint::winit_030::winit::window::WindowLevel::AlwaysOnTop);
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
// A retry replaces the request but keeps the popup and its native listener.
// Read this only when reporting a dismissal, never on ordinary hook input.
#[derive(Clone, Default)]
pub(super) struct PopupTrace(std::sync::Arc<std::sync::Mutex<Trace>>);

impl PopupTrace {
    pub(super) fn set(&self, trace: Trace) {
        *self.0.lock().expect("popup trace poisoned") = trace;
    }

    pub(super) fn dismiss(&self, outcome: &'static str) {
        let trace = *self.0.lock().expect("popup trace poisoned");
        bs_platform::selection_diag::Timer::traced(trace).finish("popup_dismiss", outcome);
    }
}

pub(crate) struct Floating {
    #[cfg(windows)]
    release_hint: Option<(u64, crate::capture::win_toast::ReleaseHint)>,
    popup_id: u64,
    popup_trace: PopupTrace,
    popup_anchor: std::rc::Rc<Cell<Option<IntPoint>>>,
    sender: UnboundedSender<Command>,
    hover: Option<FloatingWindow<SelectionHover>>,
    popup: Option<FloatingWindow<SelectionPopup>>,
    models: Vec<(String, SharedString)>,
    model_index: i32,
    bound_provider: Option<String>,
    bound_source: String,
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
        prepare: impl FnOnce(&T) + 'static,
        timing: bs_platform::selection_diag::Timer,
        stage: &'static str,
        on_shown: impl Fn(&T) + 'static,
    ) -> Result<(), slint::PlatformError> {
        self.cancel_opening();
        let w = &self.component;
        let shown = move |w: &T| {
            #[cfg(windows)]
            raise_floating(w.window());
            on_shown(w);
        };
        if w.window().is_visible() {
            prepare(w);
            shown(w);
            timing.finish(stage, "already_visible");
            return Ok(());
        }
        // Both paths measure the current component only once its native window
        // exists. A fast completion may have replaced the busy text by then.
        let reveal = move |w: &T| {
            prepare(w);
            w.show()?;
            shown(w);
            timing.finish(stage, "shown");
            Ok(())
        };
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
                    if configured && reveal(&w).is_ok() {
                        return;
                    }
                    timing.finish(stage, "failed");
                    if let Some(ui) = main.upgrade() {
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
        reveal(w)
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
    // Winit on Windows applies SetWindowPos immediately but queues Resized.
    // Slint's cached size can still describe the previous frame here.
    #[cfg(windows)]
    let size = w
        .with_winit_window(|native| {
            let size = native.inner_size();
            slint::PhysicalSize::new(size.width, size.height)
        })
        .unwrap_or_else(|| w.size());
    #[cfg(not(windows))]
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
    place_measured(
        anchor,
        offset,
        work,
        || {
            let rect = window_rect(w);
            let width = rect.width.min(work.width.max(1)) as u32;
            let height = rect.height.min(work.height.max(1)) as u32;
            if (width, height) != (rect.width as u32, rect.height as u32) {
                #[cfg(target_os = "macos")]
                w.set_size(slint::LogicalSize::new(width as f32, height as f32));
                #[cfg(not(target_os = "macos"))]
                w.set_size(slint::PhysicalSize::new(width, height));
            }
            (width, height)
        },
        |p| position(w, p),
    );
}

fn place_measured(
    anchor: IntPoint,
    offset: i32,
    work: bs_core::IntRect,
    measure: impl Fn() -> (u32, u32),
    mut move_to: impl FnMut(IntPoint),
) {
    let (width, height) = measure();
    move_to(popup_origin(anchor, offset, width, height, work));
    // A cross-monitor move can synchronously resize the HWND. Recompute the
    // flip from the pointer, not the clamped origin on the previous scale.
    if offset != 0 {
        let (w, h) = measure();
        if (w, h) != (width, height) {
            move_to(popup_origin(anchor, offset, w, h, work));
        }
    }
}

fn popup_origin(
    anchor: IntPoint,
    offset: i32,
    width: u32,
    height: u32,
    work: bs_core::IntRect,
) -> IntPoint {
    let mut preferred = IntPoint::new(
        anchor.x.saturating_add(offset),
        anchor.y.saturating_add(offset),
    );
    // Keep the pointer and the line directly underneath it visible at monitor edges.
    if offset > 0 {
        let above = anchor
            .y
            .saturating_sub(offset)
            .saturating_sub_unsigned(height);
        if preferred.y.saturating_add_unsigned(height) > work.bottom() && above >= work.y {
            preferred.y = above;
        } else if preferred.y.saturating_add_unsigned(height) > work.bottom()
            && preferred.x.saturating_add_unsigned(width) > work.right()
        {
            preferred.x = anchor
                .x
                .saturating_sub(offset)
                .saturating_sub_unsigned(width);
        }
    }
    bs_platform::clamp_to_work_area(preferred, width, height, work)
}

fn fit_popup(popup: &SelectionPopup, anchor: Option<IntPoint>) {
    if popup.get_pinned() {
        return;
    }
    let window = popup.window();
    #[cfg(windows)]
    if let Some(p) = anchor {
        // Use the destination monitor even on the first show across monitors.
        // WM_DPICHANGED reaches Slint later, after the first pre-render.
        use windows_sys::Win32::{
            Foundation::POINT,
            Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint, MonitorFromWindow},
            UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        };
        let mut dpi = 0;
        let mut y = 0;
        let monitor =
            unsafe { MonitorFromPoint(POINT { x: p.x, y: p.y }, MONITOR_DEFAULTTONEAREST) };
        // Moving between monitors can itself resize the HWND. Complete the
        // transfer before requesting the final physical size, while still hidden.
        if window.with_winit_window(native_hwnd).flatten().is_some_and(
            |hwnd| unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) } != monitor,
        ) {
            place(window, p, 12);
        }
        if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut y) } == 0
            && dpi > 0
            && std::env::var_os("SLINT_SCALE_FACTOR").is_none()
        {
            let scale_factor = dpi as f32 / 96.;
            if window.scale_factor() != scale_factor {
                window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
                    scale_factor,
                });
            }
        }
    }
    let size = slint::LogicalSize::new(popup.get_initial_width(), popup.get_content_height());
    #[cfg(windows)]
    let size = slint::PhysicalSize::new(
        (size.width * window.scale_factor()).round() as u32,
        (size.height * window.scale_factor()).round() as u32,
    );
    // On a rapid reopen the new HWND can still have the busy size while
    // Slint reports the *previous* result size. Always apply the measured
    // size before placing the popup, including when those cached sizes match.
    window.set_size(size);
    if let Some(p) = anchor {
        place(window, p, 12);
    } else {
        reclamp(window);
    }
}

fn refresh_popup(popup: &SelectionPopup, anchor: Option<IntPoint>) {
    if popup.window().is_visible() {
        fit_popup(popup, anchor);
        #[cfg(windows)]
        raise_floating(popup.window());
    }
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
            #[cfg(windows)]
            release_hint: None,
            popup_id: 0,
            popup_trace: Default::default(),
            popup_anchor: Default::default(),
            hover: None,
            popup: None,
            models: Vec::new(),
            model_index: -1,
            bound_provider: None,
            bound_source: String::new(),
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
        self.bound_source = snapshot
            .pool
            .bindings()
            .get(&MODULE)
            .map(|b| b.source_language.clone())
            .unwrap_or_default();
        self.bound_provider = bound.map(|r| r.asset.provider_key.clone());
        self.model_index = models
            .iter()
            .position(|(id, _)| bound.is_some_and(|binding| *id == binding.asset.id))
            .map_or(-1, |i| i as i32);
        let changed = models != self.models;
        self.models = models;
        if let Some(w) = self.popup.as_ref().map(|w| &w.component) {
            w.global::<I18n>().set_english(english);
            w.set_language_note(view_model::language_note(
                self.bound_provider.as_deref(),
                &self.bound_source,
                view_model::language(w.get_target_index() + 1),
                english,
            ));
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
            Display::Notice(code) => show_notice(ui, code, true),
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
                #[cfg(windows)]
                self.release_hint.take();
                self.hide_hover();
                self.popup_id = 0;
                if let Some(popup) = &mut self.popup {
                    popup.component.set_tracking_bounds(false);
                    #[cfg(windows)]
                    super::popup_dismiss::stop_for(&popup.component);
                    popup.hide();
                    popup.component.set_source("".into());
                    popup.component.set_translated("".into());
                    popup.component.set_pinned(false);
                    #[cfg(windows)]
                    popup.component.invoke_pin_changed();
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
            Display::Busy(id, p, text, target, trace) => {
                self.hide_hover();
                if self.show_popup(ui, id, p, text, target, trace).is_err() {
                    bs_platform::selection_diag::Timer::traced(trace)
                        .finish("popup_show", "failed");
                    self.status = Some(Status::Notice("selection-service-failed"));
                }
            }
            Display::Cancelled(id) => {
                if let Some(w) = self.popup.as_ref().map(|w| &w.component)
                    && self.popup_id == id
                {
                    w.set_busy(false);
                    w.set_session_status(
                        view_model::tr(
                            english(ui),
                            "已取消，可重试",
                            "Cancelled. Retry when ready.",
                        )
                        .into(),
                    );
                    refresh_popup(w, self.popup_anchor.get());
                }
            }
            Display::Done(id, out) => {
                if let Some(w) = self.popup.as_ref().map(|w| &w.component)
                    && self.popup_id == id
                {
                    w.set_busy(false);
                    w.set_translated(out.entry.translated_text.as_str().into());
                    w.set_format_warning(bs_providers::format_arguments_changed(
                        &out.entry.source_text,
                        &out.entry.translated_text,
                    ));
                    w.set_session_status(format!("{} ms", out.entry.latency_ms).into());
                    refresh_popup(w, self.popup_anchor.get());
                    out.trace.step(Stage::SelectionDelivered);
                    let tx = self.sender.clone();
                    w.on_save(move || {
                        let _ = tx.send(Command::SaveText(out.clone()));
                    });
                }
            }
            #[cfg(windows)]
            Display::WaitingForCtrl(id, point) => match point {
                Some(point) => {
                    match crate::capture::win_toast::ReleaseHint::show(point, english(ui)) {
                        Ok(hint) => self.release_hint = Some((id, hint)),
                        Err(_) => self.status = Some(Status::Notice("selection-release")),
                    }
                }
                None if self
                    .release_hint
                    .as_ref()
                    .is_some_and(|(active, _)| *active == id) =>
                {
                    self.release_hint.take();
                }
                None => {}
            },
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
                    w.set_session_status(feedback::notice(code, english(ui)).into());
                    refresh_popup(w, self.popup_anchor.get());
                }
            }
        }
        self.paint_status(ui);
    }
    fn hide_hover(&mut self) {
        if let Some(hover) = &mut self.hover {
            hover.component.set_tracking_bounds(false);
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
            let closing = w.as_weak();
            w.window().on_close_requested(move || {
                if let Some(w) = closing.upgrade() {
                    w.set_tracking_bounds(false);
                }
                slint::CloseRequestResponse::HideWindow
            });
            self.hover = Some(FloatingWindow::new(w));
        }
        let hover = self.hover.as_mut().expect("hover window initialized");
        let w = &hover.component;
        // Some backends deliver the destination size only after show. The
        // reused HWND must always use the current gesture's anchor.
        w.window().on_winit_window_event(move |win, ev| {
            match ev {
                WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                    place(win, p, 12)
                }
                WindowEvent::Moved(_) => reclamp(win),
                _ => {}
            }
            EventResult::Propagate
        });
        w.set_cjk_font_family(ui.get_cjk_font_family());
        let weak = w.as_weak();
        let tx = self.sender.clone();
        w.on_translate(move || {
            if let Some(w) = weak.upgrade() {
                w.set_tracking_bounds(false);
                let _ = w.hide();
            }
            let _ = tx.send(Command::Selection(Operation::Hover(id)));
        });
        hover.show(
            ui,
            move |w| place(w.window(), p, 12),
            timing,
            "hover_first_show",
            |w| w.set_tracking_bounds(true),
        )
    }
    fn show_popup(
        &mut self,
        ui: &MainWindow,
        id: u64,
        p: IntPoint,
        text: String,
        target: String,
        trace: Trace,
    ) -> Result<(), slint::PlatformError> {
        let timing = bs_platform::selection_diag::Timer::traced(trace);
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
            bind_popup_window(&w, self.popup_anchor.clone(), self.popup_trace.clone());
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
            bind_popup_events(w, self.popup_trace.clone());
            self.paint_models(w);
        }
        self.popup_trace.set(trace);
        w.set_busy(true);
        w.set_copy_failed(false);
        w.set_format_warning(false);
        w.set_session_status("".into());
        w.set_source(text.into());
        w.set_translated("".into());
        w.set_target_index(view_model::target_index(&target));
        w.set_language_note(view_model::language_note(
            self.bound_provider.as_deref(),
            &self.bound_source,
            &target,
            english(ui),
        ));
        if new_session {
            w.invoke_reset_session();
        }
        if reposition {
            self.popup_anchor.set(Some(p));
        }
        let weak = w.as_weak();
        let tx = self.sender.clone();
        w.on_dismiss(move || {
            if let Some(w) = weak.upgrade() {
                w.set_tracking_bounds(false);
                #[cfg(windows)]
                super::popup_dismiss::stop_for(&w);
                let _ = w.hide();
            }
            let _ = tx.send(Command::Selection(Operation::Dismiss(id)));
        });
        let tx = self.sender.clone();
        w.on_cancel(move || {
            let _ = tx.send(Command::Selection(Operation::Cancel(id)));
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
        let popup_trace = self.popup_trace.clone();
        popup.show(
            ui,
            move |w| fit_popup(w, reposition.then_some(p)),
            timing,
            "popup_show",
            move |w| {
                popup_shown(w, &popup_trace);
                trace.step(Stage::SelectionFeedback);
            },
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

fn popup_shown(w: &SelectionPopup, _trace: &PopupTrace) {
    w.set_tracking_bounds(true);
    #[cfg(windows)]
    super::popup_dismiss::refresh(w, _trace);
}

fn bind_copy(w: &SelectionPopup, write: impl Fn(&str) -> bool + 'static) {
    let weak = w.as_weak();
    w.on_copy(move || {
        let Some(w) = weak.upgrade() else {
            return false;
        };
        let text = w.get_translated();
        if text.is_empty() {
            return false;
        }
        let copied = write(text.as_str());
        w.set_copy_failed(!copied);
        if !copied {
            w.set_session_status("".into());
        }
        copied
    });
}

fn bind_popup_window(
    w: &SelectionPopup,
    anchor: std::rc::Rc<Cell<Option<IntPoint>>>,
    _trace: PopupTrace,
) {
    #[cfg(windows)]
    {
        let weak = w.as_weak();
        let pin_anchor = anchor.clone();
        w.on_pin_changed(move || {
            pin_anchor.set(None);
            if let Some(w) = weak.upgrade() {
                w.window().with_winit_window(|native| {
                    if let Some(hwnd) = native_hwnd(native) {
                        set_click_activation(hwnd, w.get_pinned());
                    }
                });
                super::popup_dismiss::refresh(&w, &_trace);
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
        anchor.set(None);
        if let Some(w) = weak.upgrade() {
            w.window().with_winit_window(|native| {
                let _ = native.drag_window();
            });
        }
    });
    bind_copy(w, |text| {
        !cfg!(test) && crate::ui_bridge::write_clipboard_text(text).is_ok()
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
fn dismiss_on_focus_change(active: &Cell<bool>, focused: bool, monitoring: bool) -> bool {
    // A NOACTIVATE popup normally never had focus. Its serial-tagged listener
    // owns dismissal. Use blur only as a fallback after actual activation
    // in this session, never for a queued blur from the previous session.
    active.replace(focused) && !focused && !monitoring
}

fn bind_popup_events(w: &SelectionPopup, trace: PopupTrace) {
    let weak = w.as_weak();
    #[cfg(windows)]
    let active = Cell::new(false);
    w.window().on_winit_window_event(move |win, ev| {
        match ev {
            WindowEvent::Focused(focused) => {
                #[cfg(windows)]
                let dismiss =
                    dismiss_on_focus_change(&active, *focused, super::popup_dismiss::monitoring());
                #[cfg(not(windows))]
                let dismiss = !focused;
                if dismiss
                    && let Some(w) = weak.upgrade()
                    && w.window().is_visible()
                    && !w.get_pinned()
                {
                    trace.dismiss("focus_lost");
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
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    unsafe {
        let style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        SetWindowLongW(
            hwnd,
            GWL_EXSTYLE,
            ((style | NONACTIVATING_EX_STYLE) & !WS_EX_APPWINDOW) as i32,
        );
        GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & NONACTIVATING_EX_STYLE == NONACTIVATING_EX_STYLE
            && set_click_activation(hwnd, false)
            && raise_hwnd(hwnd, SWP_FRAMECHANGED)
    }
}

// Winit caches the requested window level. Reassert the native Z order after
// show/reuse even when Slint's always-on-top property has not changed.
#[cfg(windows)]
fn raise_floating(window: &slint::Window) {
    window.with_winit_window(|native| {
        if let Some(hwnd) = native_hwnd(native) {
            raise_hwnd(hwnd, 0);
        }
    });
}

#[cfg(windows)]
fn raise_hwnd(hwnd: windows_sys::Win32::Foundation::HWND, flags: u32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            flags | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        ) != 0
    }
}
#[cfg(windows)]
fn set_click_activation(hwnd: windows_sys::Win32::Foundation::HWND, pinned: bool) -> bool {
    // Re-registering this pair updates the subclass data. Merely pinning or showing
    // the popup never takes focus. A subsequent primary click can opt into keyboard use.
    unsafe {
        windows_sys::Win32::UI::Shell::SetWindowSubclass(
            hwnd,
            Some(noactivate_window_proc),
            0,
            usize::from(pinned),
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
    pinned: usize,
) -> isize {
    use windows_sys::Win32::UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass},
        WindowsAndMessaging::{
            GWL_EXSTYLE, MA_ACTIVATE, MA_NOACTIVATE, STYLESTRUCT, WM_LBUTTONDOWN, WM_MOUSEACTIVATE,
            WM_NCDESTROY, WM_SHOWWINDOW, WM_STYLECHANGING,
        },
    };

    #[cfg(test)]
    if message == WM_SHOWWINDOW && wparam != 0 {
        tests::record_show_bounds(hwnd);
    }
    if message == WM_MOUSEACTIVATE {
        if pinned != 0 && (lparam >> 16) as u32 == WM_LBUTTONDOWN {
            return MA_ACTIVATE as isize;
        }
        return MA_NOACTIVATE as isize;
    }
    if message == super::popup_dismiss::MESSAGE {
        super::popup_dismiss::dispatch(hwnd, wparam, lparam);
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

#[cfg(all(windows, test))]
mod drag_review;

#[cfg(test)]
mod geometry_tests {
    use super::*;
    use bs_core::IntRect;

    #[test]
    fn popup_flips_at_the_bottom_edge_without_covering_the_selected_line() {
        let work = IntRect::new(-1920, -320, 1920, 1060);
        let anchor = IntPoint::new(-5, 710);
        let p = popup_origin(anchor, 12, 600, 450, work);
        assert_eq!(p, IntPoint::new(-600, 248));
        assert!(p.y + 450 < anchor.y);
        assert_eq!(
            popup_origin(anchor, 0, 600, 450, work),
            IntPoint::new(-600, 290)
        );
        assert_eq!(
            popup_origin(IntPoint::new(-1800, -290), 12, 600, 230, work),
            IntPoint::new(-1788, -278)
        );
    }
}
