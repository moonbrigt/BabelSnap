#[cfg(windows)]
mod popup_dismiss;
mod queue;
mod settings;
#[cfg(test)]
mod tests;
mod windows;
use crate::{
    commands::TranslationOutcome,
    controller::{AppError, AppResult, AppService},
};
use bs_core::{
    ModelKind, ModuleId, SelectionSettings, SelectionTriggerMode,
    selection::{
        ActionKind, ForegroundAppInfo, GestureMiss, SelectionInput, SelectionTriggerStateMachine,
    },
};
use bs_platform::{
    GlobalHotkeyHost, PlatformError, SelectionHookHost, SelectionSample, SelectionTarget,
    selection_diag,
};
pub(crate) use queue::{Display, Status, Update};
use queue::{Queue, Request};
pub(crate) use settings::{Change, paint_settings};
use std::{sync::Arc, time::Instant};
use tokio::sync::mpsc::UnboundedSender;
pub(crate) use windows::{Floating, window_attributes};

pub(crate) const MODULE: ModuleId = ModuleId::SelectionTranslate;
pub(crate) enum Operation {
    Change(Change),
    Recording(bool),
    RefreshApps,
    Hover(u64),
    Cancel(u64),
    Retry(u64, Option<String>, Option<String>),
    Dismiss(u64),
}
pub(crate) struct Coordinator {
    hook: SelectionHookHost,
    hotkey: GlobalHotkeyHost,
    epoch: u64,
    recording: bool,
    rejected_shortcut: Option<Status>,
    listen: bool,
    settings: Option<SelectionSettings>,
    machine: SelectionTriggerStateMachine,
    gesture_target: Option<SelectionTarget>,
    origin: Instant,
    queue: Queue,
    #[cfg(windows)]
    popup_session: Option<u64>,
    #[cfg(windows)]
    focus_current: fn(SelectionSample, SelectionTriggerMode) -> bool,
    hover: Option<Request>,
    updates: UnboundedSender<Update>,
}
impl Coordinator {
    pub fn new(updates: UnboundedSender<Update>, listen: bool) -> Self {
        Self {
            hook: Default::default(),
            hotkey: Default::default(),
            epoch: 0,
            recording: false,
            rejected_shortcut: None,
            listen,
            settings: None,
            machine: Default::default(),
            gesture_target: None,
            origin: Instant::now(),
            queue: Default::default(),
            #[cfg(windows)]
            popup_session: None,
            #[cfg(windows)]
            focus_current: SelectionSample::selection_focus_current,
            hover: None,
            updates,
        }
    }
    pub fn route_changed(&mut self) {
        #[cfg(windows)]
        self.popup_session.take();
        self.queue.cancel();
        self.reset_input();
    }
    fn reset_input(&mut self) {
        self.hover = None;
        self.machine = Default::default();
        self.gesture_target = None;
        // Input already queued by the hook must not cross a change of recipient.
        self.origin = Instant::now();
    }
    pub fn sync(&mut self, service: &AppService) -> AppResult<Status> {
        self.route_changed();
        self.epoch = self.epoch.wrapping_add(1);
        self.hook.disable();
        self.hotkey.unregister_all();
        self.settings = None;
        let s = service.settings.selection()?;
        if !service.settings.labs()?.is_enabled(MODULE) || !settings::listening(&s) {
            return Ok(Status::Notice("selection-paused"));
        }
        if self.recording && s.mode == SelectionTriggerMode::SelectThenHotkey {
            return Ok(Status::Notice("selection-recording"));
        }
        let mode = s.mode;
        self.settings = Some(s.clone());
        let tx = self.updates.clone();
        let epoch = self.epoch;
        let callback = Arc::new(move |sample| {
            let _ = tx.send(Update::Input(epoch, sample));
        });
        if self.listen {
            if mode == SelectionTriggerMode::SelectThenHotkey {
                if let Err(error) = self.hotkey.register(
                    2,
                    &s.hotkey,
                    Arc::new(move |_| {
                        if let Some(sample) = bs_platform::foreground_sample() {
                            callback(sample)
                        }
                    }),
                ) {
                    crate::shortcuts::Shortcut::Selection.diagnose(&error);
                    self.hotkey.unregister_all();
                    return Ok(match error {
                        PlatformError::Unavailable(_) if cfg!(target_os = "macos") => {
                            Status::Notice("selection-mac-access")
                        }
                        PlatformError::HotkeyConflict => Status::HotkeyConflict {
                            shortcut: s.hotkey,
                            retained: false,
                        },
                        PlatformError::Unavailable(msg)
                            if cfg!(target_os = "linux") && msg.contains("Portal") =>
                        {
                            Status::Notice("selection-portal")
                        }
                        PlatformError::Unsupported(_) => Status::Notice("selection-unsupported"),
                        _ => Status::Notice("selection-hotkey-failed"),
                    });
                }
            } else if let Err(error) = self.hook.configure(Some(&s), callback) {
                crate::shortcuts::Shortcut::Selection.diagnose(&error);
                if cfg!(target_os = "linux")
                    && matches!(error, bs_platform::PlatformError::Unavailable(_))
                {
                    return Ok(Status::Notice("selection-use-hotkey"));
                }
                if cfg!(target_os = "macos") {
                    return Ok(Status::Notice("selection-mac-access"));
                }
                return Ok(Status::Notice(if cfg!(windows) {
                    "selection-hooks-failed"
                } else {
                    "selection-unsupported"
                }));
            }
        }
        Ok(Status::Notice(match mode {
            SelectionTriggerMode::SelectThenHotkey => "selection-hotkey",
            SelectionTriggerMode::DoubleCtrlC => "selection-keyboard",
            SelectionTriggerMode::HoldModifierDrag => "selection-both",
            _ => "selection-mouse",
        }))
    }
    pub fn session_id(&self) -> u64 {
        self.queue.session_id
    }
    pub async fn shutdown(&mut self) {
        self.hook.disable();
        self.hotkey.unregister_all();
        self.queue.cancel();
        self.queue.drain().await;
    }
    /// Reports whether the controller needs to publish a new settings snapshot.
    pub fn operation(
        &mut self,
        op: Operation,
        service: &Arc<AppService>,
        emit: &impl Fn(Display),
    ) -> AppResult<bool> {
        match op {
            Operation::Change(change) => {
                if let Change::Hotkey(key) = &change
                    && self.recording
                    && self.listen
                    && cfg!(any(windows, target_os = "linux", target_os = "macos"))
                    && settings::listening(&service.settings.selection()?)
                    && service.settings.labs()?.is_enabled(MODULE)
                    && let Err(error) =
                        GlobalHotkeyHost::default().register(2, key, Arc::new(|_| {}))
                {
                    crate::shortcuts::Shortcut::Selection.diagnose(&error);
                    let status = match error {
                        PlatformError::HotkeyConflict => Status::HotkeyConflict {
                            shortcut: key.clone(),
                            retained: true,
                        },
                        _ => Status::Notice("selection-shortcut-retained"),
                    };
                    self.rejected_shortcut = Some(status);
                    return Ok(true);
                }
                change.save(service)?;
                emit(Display::Close);
                emit(Display::Status(self.sync(service)?));
                return Ok(true);
            }
            Operation::Recording(v) => {
                if v != self.recording {
                    self.recording = v;
                    emit(Display::Close);
                    let status = self.sync(service)?;
                    let status = if v {
                        status
                    } else {
                        self.rejected_shortcut.take().unwrap_or(status)
                    };
                    emit(Display::Status(status));
                }
            }
            Operation::RefreshApps => match bs_platform::list_running_visible_apps() {
                Ok(apps) => emit(Display::Apps(apps)),
                Err(_) => emit(Display::Notice("selection-apps-failed")),
            },
            Operation::Hover(id) if id == self.queue.generation => {
                if let Some(request) = self.hover.take() {
                    #[cfg(windows)]
                    let request = Request {
                        sample: request.sample.at_hover_click(),
                        ..request
                    };
                    selection_diag::record("hover_click", "ready", request.sample.time);
                    self.queue
                        .submit(service.clone(), request, self.updates.clone())
                } else {
                    selection_diag::Timer::start().finish("hover_click", "stale");
                }
            }
            Operation::Hover(_) => {
                selection_diag::Timer::start().finish("hover_click", "superseded")
            }
            Operation::Retry(id, target, model_id) if id == self.queue.session_id => {
                if let Some(mut req) = self.queue.request.clone() {
                    let changed = if let Some(model_id) = &model_id {
                        if req.text.is_none() {
                            return Ok(false);
                        }
                        let snapshot = service.snapshot()?;
                        let asset = snapshot.pool.asset(model_id)?;
                        if asset.kind != ModelKind::Translation || !snapshot.model_ready(asset) {
                            return Err(AppError::Message("selection-translation-failed"));
                        }
                        let mut binding = snapshot.pool.bindings()[&MODULE].clone();
                        binding.translation_model_id = Some(model_id.clone());
                        service.select_module_binding(binding, true)?;
                        self.reset_input();
                        true
                    } else {
                        false
                    };
                    if let Some(t) = target {
                        req.target = t;
                    }
                    req.model_id = model_id;
                    self.queue.retry(service.clone(), req, self.updates.clone());
                    return Ok(changed);
                }
            }
            Operation::Cancel(id) if id == self.queue.session_id => {
                self.queue.cancel_translation();
                emit(Display::Cancelled(id));
            }
            Operation::Dismiss(id) if id == self.queue.session_id => {
                #[cfg(windows)]
                self.popup_session.take();
                self.queue.cancel();
                self.hover = None;
                emit(Display::Close);
            }
            _ => {}
        }
        Ok(false)
    }
    // Keep a pinned popup in place on successful replacement. If acquisition
    // fails, the previous session no longer accepts cancel or retry commands.
    #[cfg(windows)]
    fn close_superseded_popup(&mut self, emit: &impl Fn(Display)) {
        if self
            .popup_session
            .is_some_and(|id| id != self.queue.session_id)
        {
            self.popup_session = None;
            emit(Display::Close);
        }
    }

    #[cfg(windows)]
    fn retire_pending_drag(
        &mut self,
        superseded: impl FnOnce(SelectionSample, SelectionTriggerMode) -> bool,
        emit: &impl Fn(Display),
    ) {
        if let Some(settings) = &self.settings
            && matches!(
                settings.mode,
                SelectionTriggerMode::HoldModifierDrag | SelectionTriggerMode::AutoOnSelect
            )
            && let Some(req) = &self.queue.request
            && req.text.is_none()
            && matches!(req.sample.input, SelectionInput::Up { .. })
            && superseded(req.sample, settings.mode)
        {
            selection_diag::record_traced(
                self.queue.trace,
                "acquire",
                "superseded",
                req.sample.time,
            );
            emit(Display::WaitingForCtrl(self.queue.generation, None));
            self.queue.cancel();
            self.close_superseded_popup(emit);
        }
    }

    fn input(
        &mut self,
        service: &Arc<AppService>,
        sample: SelectionSample,
        emit: &impl Fn(Display),
    ) -> AppResult<()> {
        if matches!(
            sample.input,
            SelectionInput::Down { .. } | SelectionInput::OtherButtonDown
        ) {
            // Retire only pending acquisition. A click on a popup must not
            // discard an already acquired translation or its retry context.
            #[cfg(windows)]
            self.retire_pending_drag(|_, _| true, emit);
            if self.hover.is_some() || (!cfg!(windows) && self.queue.request.is_some()) {
                emit(Display::Outside(sample.point));
            }
        }
        if matches!(
            sample.input,
            SelectionInput::OtherButtonDown | SelectionInput::Interrupted
        ) {
            self.machine = Default::default();
            self.gesture_target = None;
            return Ok(());
        }
        let Some(settings) = &self.settings else {
            selection_diag::record("gesture", "paused", sample.time);
            return Ok(());
        };
        let check = bs_platform::selection_diag::Timer::start();
        let info = bs_platform::app_info(sample.target);
        check.finish_with("window_blacklist", || match &info {
            Some(app) if app.allowed(settings) => "allowed",
            Some(_) => "blocked",
            None => "target_unavailable",
        });
        let Some(app) = info else {
            self.machine = Default::default();
            self.gesture_target = None;
            if sample.input.completes_gesture() {
                selection_diag::gesture_miss(GestureMiss::TargetUnavailable, sample.time);
            }
            if sample.input == SelectionInput::Hotkey {
                emit(Display::Notice("selection-target"));
            }
            return Ok(());
        };
        self.trigger(
            service,
            sample,
            app,
            || {
                let focused = bs_platform::foreground_sample()?.target;
                Some((focused, bs_platform::app_info(focused)?))
            },
            emit,
        )
    }
    fn trigger(
        &mut self,
        service: &Arc<AppService>,
        sample: SelectionSample,
        app: ForegroundAppInfo,
        foreground: impl FnOnce() -> Option<(SelectionTarget, ForegroundAppInfo)>,
        emit: &impl Fn(Display),
    ) -> AppResult<()> {
        let Some(settings) = &self.settings else {
            return Ok(());
        };
        let previous = self.gesture_target;
        // The Windows hook already normalizes child controls to GA_ROOT. An overlapping
        // popup can end a drag only if the window where it started still has focus.
        // A different document in the same process may have an unrelated selection.
        let origin = previous
            .filter(|start| {
                *start != sample.target
                    && start.pid != 0
                    && start.pid == sample.target.pid
                    && settings.mode == SelectionTriggerMode::HoldModifierDrag
                    && matches!(
                        sample.input,
                        SelectionInput::Up { .. } | SelectionInput::Modifier { .. }
                    )
            })
            .and_then(|start| {
                foreground().filter(|(focused, info)| *focused == start && info.allowed(settings))
            });
        let window_changed =
            previous.is_some_and(|target| target != sample.target) && origin.is_none();
        if previous != Some(sample.target) && origin.is_none() {
            self.machine = Default::default();
            self.gesture_target = Some(sample.target);
        }
        let time = sample
            .time
            .saturating_duration_since(self.origin)
            .as_millis() as u64;
        let action = match self
            .machine
            .handle(settings, &app, sample.input, sample.point, time)
        {
            Ok(Some(action)) => action,
            Ok(None) => return Ok(()),
            Err(reason) => {
                if sample.input.completes_gesture() {
                    let reason = if reason == GestureMiss::MissingStart && window_changed {
                        GestureMiss::WindowChanged
                    } else {
                        reason
                    };
                    selection_diag::gesture_miss(reason, sample.time);
                }
                return Ok(());
            }
        };
        selection_diag::record(
            "gesture",
            match settings.mode {
                SelectionTriggerMode::HoldModifierDrag => "hold_modifier_drag",
                SelectionTriggerMode::SelectThenHotkey => "select_then_hotkey",
                SelectionTriggerMode::SelectionHoverIcon => "selection_hover_icon",
                SelectionTriggerMode::DoubleCtrlC => "double_ctrl_c",
                SelectionTriggerMode::AutoOnSelect => "auto_on_select",
            },
            sample.time,
        );
        let (target, app) = origin.unwrap_or((sample.target, app));
        let req = Request {
            sample: SelectionSample {
                target,
                point: action.position,
                ..sample
            },
            app,
            direct: action.kind == ActionKind::DirectCopy,
            text: None,
            target: service
                .binding(MODULE)
                .inspect_err(|_| selection_diag::record("acquire", "settings_failed", sample.time))?
                .target_language,
            model_id: None,
        };
        if action.kind == ActionKind::Hover {
            self.queue.cancel();
            self.hover = Some(req);
            emit(Display::Hover(self.queue.generation, action.position));
        } else {
            self.hover = None;
            self.queue
                .submit(service.clone(), req, self.updates.clone());
        }
        Ok(())
    }
    pub fn update(
        &mut self,
        update: Update,
        service: &Arc<AppService>,
        emit: &impl Fn(Display),
    ) -> AppResult<()> {
        // The worker can finish just before the next press. Its result can
        // reach us before the hook resolver has delivered that press.
        #[cfg(windows)]
        if matches!(&update, Update::Acquired(id, _) | Update::Finished(id, _) | Update::WaitingForCtrl(id, true) if *id == self.queue.generation)
        {
            let focus_current = self.focus_current;
            self.retire_pending_drag(
                |sample, mode| sample.focus.is_some() && !focus_current(sample, mode),
                emit,
            );
        }
        match update {
            Update::Input(epoch, sample) if epoch == self.epoch && sample.time >= self.origin => {
                self.input(service, sample, emit)?
            }
            #[cfg(windows)]
            Update::WaitingForCtrl(id, true) if id == self.queue.generation => {
                if let Some(req) = &self.queue.request {
                    emit(Display::WaitingForCtrl(id, Some(req.sample.point)));
                }
            }
            #[cfg(windows)]
            Update::WaitingForCtrl(id, false) => emit(Display::WaitingForCtrl(id, None)),
            Update::Acquired(id, text) if id == self.queue.generation => {
                if let Some(req) = &mut self.queue.request {
                    req.text = Some(text.clone());
                    #[cfg(windows)]
                    {
                        self.popup_session = Some(self.queue.session_id);
                    }
                    emit(Display::Busy(
                        self.queue.session_id,
                        req.sample.point,
                        text,
                        req.target.clone(),
                        self.queue.trace,
                    ));
                }
            }
            Update::Finished(id, result) if id == self.queue.generation => match result {
                Ok(entry) => {
                    let trace = self.queue.trace;
                    let history_id = service.enqueue_history_traced(entry.clone(), trace);
                    emit(Display::Done(
                        self.queue.session_id,
                        TranslationOutcome {
                            entry,
                            history_id,
                            trace,
                        },
                    ));
                }
                Err(e) => {
                    let code = match e {
                        AppError::Message(code) => code,
                        AppError::Storage(
                            bs_storage::StorageError::TranslationModelUnconfirmed(_),
                        )
                        | AppError::Provider(bs_providers::ProviderError::ConfirmationRequired(
                            _,
                        )) => "selection-confirm",
                        _ => "selection-translation-failed",
                    };
                    #[cfg(windows)]
                    self.close_superseded_popup(emit);
                    let notify = self.queue.request.as_ref().is_some_and(|req| {
                        req.text.is_none()
                            && self.settings.as_ref().is_some_and(|settings| {
                                matches!(
                                    settings.mode,
                                    SelectionTriggerMode::SelectThenHotkey
                                        | SelectionTriggerMode::SelectionHoverIcon
                                )
                            })
                    });
                    #[cfg(windows)]
                    if code == "selection-copy-missed" {
                        emit(Display::WaitingForCtrl(id, None));
                        if notify {
                            emit(Display::Failed(
                                self.queue.session_id,
                                "selection-clipboard",
                                true,
                            ));
                        }
                        self.queue.cancel();
                        return Ok(());
                    }
                    #[cfg(windows)]
                    if let Some(req) = self.queue.request.as_ref()
                        && req.text.is_none()
                        && matches!(req.sample.input, SelectionInput::Up { .. })
                        && self
                            .settings
                            .as_ref()
                            .is_some_and(|s| s.mode == SelectionTriggerMode::HoldModifierDrag)
                        && matches!(
                            code,
                            "selection-empty"
                                | "selection-clipboard"
                                | "selection-release"
                                | "selection-clipboard-too-large"
                        )
                    {
                        emit(Display::DragMiss(req.sample.point, code));
                        self.queue.cancel();
                        return Ok(());
                    }
                    emit(Display::Failed(self.queue.session_id, code, notify));
                    #[cfg(windows)]
                    if self
                        .queue
                        .request
                        .as_ref()
                        .is_some_and(|req| req.text.is_none())
                    {
                        self.queue.cancel();
                    }
                }
            },
            _ => {}
        }
        Ok(())
    }
}
