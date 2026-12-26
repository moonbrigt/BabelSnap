use super::*;
use crate::capture::{frame_stats, overlay_jobs, win_text, work};
use crate::view_model::tr;

const VERIFY_EXPOSURE: u32 = WM_APP + 48;
const RECHECK_EXPOSURE_TIMER: usize = 2;

pub(super) fn message_loop(
    mut s: Editor,
    window: &NativeWindow,
    mut canvas: Canvas,
    service: Option<tokio::sync::mpsc::UnboundedSender<crate::commands::Command>>,
    mut export: impl FnMut(Action, &mut SelectionImage, Option<ReadyText>) -> Result<Export>,
) -> Result<Option<(Action, SelectionImage)>> {
    let hwnd = window.0;
    unsafe {
        SetPropW(hwnd, w!("BS.OverlayInput"), 1usize as HANDLE);
    }
    let mut jobs = service.map(overlay_jobs::Jobs::new);
    let mut frame_stats = frame_stats::FrameStats::start(s.first_frame.unwrap_or_default());
    let (early, mut activation) = match s.early.take() {
        Some(input) => {
            let Some(events) = input.finish(hwnd)? else {
                return Ok(None);
            };
            events
        }
        None => Default::default(),
    };
    let handoff = !early.is_empty();
    let mut pending = early.into_iter();
    let mut first_pointer = s.first_frame;
    let mut pointer_paint = None;
    let mut checking_exposure = false;
    let mut verify_after_paint = false;
    if let Some(trace) = s.first_frame {
        trace.step(Stage::OverlayInputReady);
    }
    s.refresh_cursor(hwnd);
    loop {
        let mut msg = MSG::default();
        let queued = pending.next();
        if let Some(event) = queued {
            if !s.current() || !activation.valid(hwnd) || deactivation_pending(hwnd) {
                s.cancel_session(hwnd);
                return Ok(None);
            }
            // Local dispatch only. Never post/replay clicks to other windows.
            msg.hwnd = hwnd;
            msg.message = event.message;
        } else if !receive_message(&mut msg, s.session_guard.is_some(), || {
            s.current() && activation.valid(hwnd)
        })? {
            s.cancel_session(hwnd);
            return Ok(None);
        }
        let revision = s.revision;
        let mut flow = Flow::Continue;
        let is_main = msg.hwnd == hwnd;
        let old_pointer = s.pointer;
        if is_main
            && matches!(
                msg.message,
                WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP | WM_LBUTTONDBLCLK
            )
        {
            if let Some(trace) = first_pointer.take() {
                trace.step(Stage::OverlayFirstPointer);
                pointer_paint = Some(trace);
            }
            s.pointer = if let Some(event) = queued {
                IntPoint::new(event.point.x - s.desktop.x, event.point.y - s.desktop.y)
            } else {
                IntPoint::new(msg.lParam as i16 as i32, (msg.lParam >> 16) as i16 as i32)
            };
        }
        match msg.message {
            overlay_jobs::READY if is_main => {
                if let Some(result) = jobs.as_mut().and_then(|j| j.take()) {
                    match result {
                        Ok(overlay_jobs::Outcome::Image(frame, review)) => {
                            let trace = review.submitted.trace;
                            s.cache_translation(frame, review);
                            trace.step(Stage::ImageDelivered);
                        }
                        Ok(overlay_jobs::Outcome::Text(text)) => {
                            flow = Flow::Recognized(text);
                        }
                        Err(error) => {
                            s.status = error;
                            s.translating = false;
                            s.waiting = false;
                        }
                    }
                }
            }
            TEXT_CHANGED
                if is_main && s.edit.as_ref().is_some_and(|e| e.0 == msg.lParam as HWND) =>
            {
                win_text::layout(&mut s, false)?;
            }
            EDIT_FOCUS_FAILED
                if is_main && s.edit.as_ref().is_some_and(|e| e.0 == msg.lParam as HWND) =>
            {
                s.status = tr(
                    s.english,
                    "无法暂停全局快捷键，请重新点击输入框",
                    "Could not pause global shortcuts. Click the text box to retry.",
                )
                .into();
            }
            WM_TIMER if is_main && msg.wParam == RECHECK_EXPOSURE_TIMER => {
                unsafe {
                    KillTimer(hwnd, RECHECK_EXPOSURE_TIMER);
                }
                canvas.verify_exposure(hwnd)?;
                continue;
            }
            VERIFY_EXPOSURE if is_main => {
                if std::mem::take(&mut checking_exposure) {
                    if next_message(hwnd) == Some(WM_LBUTTONDOWN) {
                        // Reading the old preview can stall the queued press
                        // for a refresh. Check the replacement surface once,
                        // even if the press only changes the cursor.
                        verify_after_paint = true;
                        unsafe { RedrawWindow(hwnd, null(), null_mut(), RDW_INTERNALPAINT) };
                    } else {
                        canvas.verify_exposure(hwnd)?;
                    }
                }
                continue;
            }
            WM_PAINT if is_main => {
                // The hook can hand a held drag to the window just as the
                // initial paint is posted. Keep a contiguous release (and
                // any preceding motion) ahead of that paint. Never search
                // past another button, cancellation, key or another window.
                if handoff
                    && s.first_frame.is_some()
                    && s.dragging_selection()
                    && matches!(next_message(hwnd), Some(WM_MOUSEMOVE | WM_LBUTTONUP))
                {
                    unsafe { RedrawWindow(hwnd, null(), null_mut(), RDW_INTERNALPAINT) };
                    continue;
                }
                #[cfg(test)]
                let paint_start = std::time::Instant::now();
                let exposed = if let Some(stats) = &mut frame_stats {
                    stats.measure(|| canvas.paint(hwnd, &s))?
                } else {
                    canvas.paint(hwnd, &s)?
                };
                if let Some(trace) = s.first_frame.take() {
                    trace.step(Stage::OverlayFirstPaint);
                    // A new popup can lose its initial pixels even after an
                    // immediate DC check. Recheck once after presentation,
                    // without blocking input or redrawing an intact surface.
                    unsafe {
                        SetTimer(hwnd, RECHECK_EXPOSURE_TIMER, 16, None);
                    }
                }
                if (std::mem::take(&mut verify_after_paint) || exposed) && !checking_exposure {
                    checking_exposure = unsafe { PostMessageW(hwnd, VERIFY_EXPOSURE, 0, 0) != 0 };
                    if !checking_exposure {
                        canvas.verify_exposure(hwnd)?;
                    }
                }
                if let Some(trace) = pointer_paint.take() {
                    trace.step(Stage::OverlayPointerPaint);
                }
                #[cfg(test)]
                frame_tests::after_paint(hwnd, &s, paint_start, &mut canvas);
                continue;
            }
            WM_CLOSE | REQUEST_CLOSE if is_main => return Ok(None),
            CAPTURE_DEACTIVATED if is_main && !s.editing_image() => {
                s.cancel_session(hwnd);
                return Ok(None);
            }
            WM_KEYDOWN
                if s.edit.as_ref().is_some_and(|e| {
                    e.0 == msg.hwnd
                        && msg.lParam & (1 << 30) == 0
                        && edit_command(e.0, msg.wParam as u16).is_some()
                }) =>
            {
                if s.finish_text(msg.wParam as u16 == VK_RETURN) {
                    unsafe {
                        SetFocus(hwnd);
                    }
                }
            }
            WM_KEYDOWN | WM_SYSKEYDOWN
                if is_main && (msg.message == WM_KEYDOWN || msg.wParam != VK_F4 as usize) =>
            {
                if msg.lParam & (1 << 30) != 0 || s.edit.is_some() {
                    continue;
                }
                let key = msg.wParam as u16;
                let held = |key: u16| unsafe { GetKeyState(key as i32) < 0 };
                let modifiers = bs_platform::HotkeyModifiers {
                    ctrl: held(VK_CONTROL),
                    shift: held(VK_SHIFT),
                    alt: held(VK_MENU),
                    win: held(VK_LWIN) || held(VK_RWIN),
                };
                match s.key_operation(key, modifiers) {
                    Some(OverlayOp::Button(button)) => flow = s.activate(button),
                    Some(OverlayOp::Delete) => s.delete_selected(),
                    Some(OverlayOp::Redo) => s.history(true),
                    None => continue,
                    Some(OverlayOp::PickColor) => {
                        let Some([r, g, b]) = canvas.sample(&s) else {
                            continue;
                        };
                        let value = format!("#{r:02X}{g:02X}{b:02X}");
                        s.status = match crate::ui_bridge::with_clipboard(|c| {
                            c.set_text(value.clone())
                        }) {
                            Ok(()) => {
                                format!("{} {value}", tr(s.english, "已复制色值", "Copied color"))
                            }
                            Err(_) => tr(
                                s.english,
                                "色值复制失败，请重试",
                                "Could not copy the color. Try again.",
                            )
                            .into(),
                        };
                        s.notice_until =
                            Some(std::time::Instant::now() + std::time::Duration::from_secs(2));
                        unsafe {
                            SetTimer(hwnd, 1, 2000, None);
                        }
                    }
                }
            }
            WM_MOUSEWHEEL if is_main && s.editing_image() && !s.pinned() => {
                if !s.finish_text(true) {
                    continue;
                }
                let delta = (msg.wParam >> 16) as i16 as i32;
                if unsafe { GetKeyState(VK_SHIFT as i32) } < 0 {
                    s.offset_x = (s.offset_x - delta)
                        .clamp(0, (s.image.source.bounds().width - s.screen.width).max(0));
                } else {
                    s.offset = (s.offset - delta)
                        .clamp(0, (s.image.source.bounds().height - s.screen.height).max(0));
                }
                if s.dragging_selection() {
                    s.motion();
                }
            }
            WM_TIMER if is_main && msg.wParam == 1 => {
                if s.notice_until
                    .is_some_and(|t| std::time::Instant::now() >= t)
                {
                    if !s.waiting && !s.translating {
                        s.status.clear();
                    }
                    s.notice_until = None;
                    unsafe {
                        KillTimer(hwnd, 1);
                    }
                }
            }
            WM_RBUTTONDOWN if is_main || s.edit.as_ref().is_some_and(|e| e.0 == msg.hwnd) => {
                if s.mode != Mode::Normal {
                    return Ok(None);
                } else if s.translating || s.waiting {
                    flow = Flow::Cancel;
                } else if s.edit.is_some() {
                    s.finish_text(false);
                    unsafe {
                        SetFocus(hwnd);
                    }
                } else if s.cancel_pointer() {
                    unsafe {
                        ReleaseCapture();
                    }
                } else if s.tool.take().is_some() {
                    s.selected = None;
                } else if !s.pinned() && !s.image.rect.is_empty() {
                    s.changed();
                    s.image.rect = IntRect::default();
                    s.image.document = Default::default();
                    s.selected = None;
                } else {
                    flow = Flow::Cancel;
                }
            }
            POINTER_CANCELLED | WM_CAPTURECHANGED if is_main => {
                if !s.lost_capture(hwnd) {
                    continue;
                }
            }
            WM_MOUSEMOVE if is_main => {
                s.motion();
                // Process every state transition, including threshold crossings
                // and brush points. Defer cursor/layout work only for superseded
                // motion, never across a click, release, key or cancellation.
                if (s.dragging() || s.image.rect.is_empty())
                    && next_message(hwnd) == Some(WM_MOUSEMOVE)
                {
                    continue;
                }
                if !s.dragging() && !s.image.rect.is_empty() {
                    let l = s.toolbar();
                    if l.hit(s.pointer).map(|c| c.button) == l.hit(old_pointer).map(|c| c.button) {
                        s.refresh_cursor(hwnd);
                        continue;
                    }
                }
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP if is_main => {
                flow = pointer_button(&mut s, &canvas, hwnd, msg.message)?;
            }
            _ => {
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                continue;
            }
        }
        if !s.current() {
            s.cancel_session(hwnd);
            return Ok(None);
        }
        if s.revision != revision
            && let Some(j) = &mut jobs
        {
            j.cancel();
        }
        if matches!(flow, Flow::Done(Action::Ocr))
            && let Some(review) = s.cached_review()
        {
            flow = match review.submitted.verify(s.english) {
                Ok(()) => Flow::Recognized(review.clone()),
                Err(error) => {
                    s.changed();
                    s.status = error;
                    Flow::Continue
                }
            };
        }
        match flow {
            Flow::Cancel if s.translating || s.waiting => {
                if let Some(j) = &mut jobs {
                    j.cancel();
                }
                s.translating = false;
                s.waiting = false;
                s.status.clear();
            }
            Flow::Cancel => return Ok(None),
            Flow::Recognized(text) => {
                s.export_visible(Action::Ocr, Some(text), &mut export)?;
                return Ok(Some((Action::Ocr, s.image)));
            }
            Flow::Done(Action::Translate) if s.toggle_cached_translation() => {}
            Flow::Done(Action::Translate | Action::Ocr) if jobs.is_some() => {
                let translate = matches!(flow, Flow::Done(Action::Translate));
                s.tool = None;
                s.selected = None;
                let submitted = work::Submission::default();
                let j = jobs.as_mut().expect("service available");
                match s
                    .action_frame()
                    .and_then(|f| j.start(hwnd, f, translate, s.english, submitted))
                {
                    Ok(()) => {
                        s.translating = translate;
                        s.waiting = !translate;
                        s.status = if translate {
                            tr(s.english, "正在翻译…", "Translating…")
                        } else {
                            tr(s.english, "正在识别文字…", "Recognizing text…")
                        }
                        .into();
                    }
                    Err(e) => s.status = e,
                }
            }
            Flow::Done(Action::SilentOcr)
                if deactivation_pending(hwnd)
                    || s.session_guard.is_some() && unsafe { GetForegroundWindow() } != hwnd =>
            {
                s.cancel_session(hwnd);
                return Ok(None);
            }
            Flow::Done(a) => match s.export_visible(a, None, &mut export) {
                Ok(Export::Cancelled) => {}
                Ok(Export::Done) if s.pinned() && s.crop_bounds.is_none() && a == Action::Save => {}
                Ok(Export::Done) => return Ok(Some((a, s.image))),
                Err(e) => s.status = e,
            },
            Flow::Continue => {}
        }
        // No paint can run between replayed events. Commit the batch
        // once, with the release coordinates and the final toolbar state.
        if pending.len() != 0 {
            continue;
        }
        s.refresh_cursor(hwnd);
        unsafe {
            // Win32 coalesces internal paint requests while input is queued.
            // Canvas adds the actual changed areas before BeginPaint.
            RedrawWindow(hwnd, null(), null_mut(), RDW_INTERNALPAINT);
        }
    }
}

// Mouse events buffered by the startup hook are processed before the window
// queue. Do not let them overtake a pending desktop deactivation.
fn deactivation_pending(hwnd: HWND) -> bool {
    let mut msg = MSG::default();
    unsafe {
        PeekMessageW(
            &mut msg,
            hwnd,
            CAPTURE_DEACTIVATED,
            CAPTURE_DEACTIVATED,
            PM_NOREMOVE,
        ) != 0
    }
}

/// Wake immediately for input, and re-check the controller lease even when
/// the user has stopped moving the mouse. Timeouts never trigger a repaint.
pub(super) fn receive_message(
    msg: &mut MSG,
    guarded: bool,
    mut current: impl FnMut() -> bool,
) -> Result<bool> {
    if !guarded {
        return match unsafe { GetMessageW(msg, null_mut(), 0, 0) } {
            -1 => Err("截图消息循环已中断".into()),
            n => Ok(n != 0),
        };
    }
    while current() {
        if unsafe { PeekMessageW(msg, null_mut(), 0, 0, PM_REMOVE) } != 0 {
            return Ok(msg.message != WM_QUIT && current());
        }
        if unsafe { MsgWaitForMultipleObjectsEx(0, null(), 50, QS_ALLINPUT, MWMO_INPUTAVAILABLE) }
            == WAIT_FAILED
        {
            return Err("截图消息循环已中断".into());
        }
    }
    Ok(false)
}

/// Button events can overtake WM_PAINT after any new selection, move or tool
/// change. Only the last presented layout may authorize a toolbar action.
pub(super) fn pointer_button(
    s: &mut Editor,
    canvas: &Canvas,
    hwnd: HWND,
    message: u32,
) -> Result<Flow> {
    if message == WM_LBUTTONUP && s.pressed.is_none() {
        return s.up(hwnd);
    }
    let presented = canvas
        .toolbar
        .as_ref()
        .filter(|(rect, _)| *rect == s.local_selection());
    let current = s.toolbar();
    if current.contains(s.pointer) || message == WM_LBUTTONUP {
        let visible = presented
            .and_then(|(_, layout)| layout.hit(s.pointer))
            .zip(current.hit(s.pointer))
            .is_some_and(|(old, new)| {
                old.button == new.button
                    && old.area == new.area
                    && old.label == new.label
                    && old.enabled
                    && new.enabled
            });
        if !visible {
            if s.pressed.take().is_some() {
                release_press(hwnd);
            }
            return Ok(Flow::Continue);
        }
    }
    match message {
        WM_LBUTTONUP => s.up(hwnd),
        WM_LBUTTONDBLCLK if presented.is_some() => s.double_click(hwnd),
        _ => s.press(hwnd),
    }
}

fn next_message(hwnd: HWND) -> Option<u32> {
    let mut next = MSG::default();
    unsafe {
        (PeekMessageW(&mut next, null_mut(), 0, 0, PM_NOREMOVE) != 0 && next.hwnd == hwnd)
            .then_some(next.message)
    }
}
