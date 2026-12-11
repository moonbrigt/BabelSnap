use super::{
    native::*,
    win_overlay::{self, Action},
};
use bs_capture::overlay_ui::{
    OverlayPainter, ScrollBar, ScrollButton, px, scroll_hint, scroll_preview,
};
use bs_core::{
    FrameView, IntPoint, IntRect, MAX_SCROLL_HEIGHT, ScrollError, ScrollMatchOutcome, ScrollSession,
};
use bs_platform::{
    CapturedFrame, PlatformBundle, ScreenCapturer, ScrollTarget, ScrollWheelError,
    compute_dim_mask_rects, cursor_position,
};
use std::{
    ptr::{null, null_mut},
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, POINT},
    Graphics::{Dwm::DwmFlush, Gdi::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
#[path = "win_scroll_wheel.rs"]
mod wheel;
use wheel::WheelCycle;

struct Panel {
    window: NativeWindow,
    area: IntRect,
    color: u32,
}
impl Panel {
    fn new(r: IntRect, color: u32, alpha: u8) -> Result<Self> {
        let window = NativeWindow::popup(r, WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT)?;
        if unsafe { SetLayeredWindowAttributes(window.0, 0, alpha, LWA_ALPHA) } == 0 {
            return Err("无法设置长截图遮罩".into());
        }
        Ok(Self {
            window,
            area: IntRect::new(0, 0, r.width, r.height),
            color,
        })
    }
    fn paint(&self) {
        let mut ps = PAINTSTRUCT::default();
        unsafe {
            let dc = BeginPaint(self.window.0, &mut ps);
            fill(dc, self.area, self.color);
            EndPaint(self.window.0, &ps);
        }
    }
}
fn masks(desktop: IntRect, r: IntRect, edge: i32) -> Result<Vec<Panel>> {
    let mut windows = Vec::new();
    for rect in compute_dim_mask_rects(desktop, r) {
        if !rect.is_empty() {
            windows.push(Panel::new(rect, 0, 128)?)
        }
    }
    let outer = IntRect::new(
        r.x - edge,
        r.y - edge,
        r.width + edge * 2,
        r.height + edge * 2,
    );
    // Clip the outer edges to the desktop without ever drawing inside the capture.
    let [red, green, blue, _] = bs_capture::overlay_ui::palette::ACCENT;
    for strip in compute_dim_mask_rects(outer.clamp_to(desktop), r) {
        if !strip.is_empty() {
            windows.push(Panel::new(
                strip,
                u32::from_le_bytes([red, green, blue, 0]),
                255,
            )?);
        }
    }
    Ok(windows)
}

const SPACE_HOTKEY: i32 = 1;
const ESCAPE_HOTKEY: i32 = 2;
const SAVE_HOTKEY: i32 = 3;
const SAMPLE_INTERVAL: Duration = Duration::from_millis(40);
const WHEEL_INTERVAL: Duration = Duration::from_millis(270);

pub enum Outcome {
    Cancelled,
    Complete(ScrollSession),
    Save(ScrollSession, std::path::PathBuf),
    Saved,
    Edited(CapturedFrame),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Manual,
    Automatic { gap: bool },
    Paused,
    Unavailable,
    Bottom,
    Limit,
    NoOverlap,
}

impl Mode {
    fn automatic(self) -> bool {
        matches!(self, Self::Automatic { .. })
    }

    fn toggle(&mut self) {
        *self = match self {
            Self::Automatic { .. } => Self::Paused,
            Self::Limit => Self::Limit,
            _ => Self::Automatic { gap: false },
        };
    }

    fn accepted(&mut self, sample: Sample, same_run: bool) {
        match sample {
            Sample::Limit => *self = Self::Limit,
            Sample::AlreadyCaptured if same_run => match self {
                Self::Automatic { gap } => *gap = false,
                Self::NoOverlap | Self::Bottom | Self::Unavailable => *self = Self::Manual,
                _ => {}
            },
            Sample::Frame(outcome) if same_run => match self {
                Self::Automatic { gap } => *gap = outcome == ScrollMatchOutcome::NoOverlap,
                _ if outcome == ScrollMatchOutcome::NoOverlap => *self = Self::NoOverlap,
                Self::NoOverlap => *self = Self::Manual,
                Self::Bottom | Self::Unavailable
                    if matches!(outcome, ScrollMatchOutcome::Matched { .. }) =>
                {
                    *self = Self::Manual
                }
                _ => {}
            },
            _ => {}
        }
    }

    fn after_wheel(result: std::result::Result<(), ScrollWheelError>, gap: bool) -> Option<Self> {
        match result {
            Ok(()) => Some(Self::Automatic { gap }),
            Err(ScrollWheelError::TargetChanged) => Some(Self::Paused),
            Err(ScrollWheelError::Unavailable) => None,
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Manual => "鼠标移到可滚动区域，滚动或按空格自动截取",
            Self::Automatic { gap: false } => "正在自动滚动 · 按空格暂停",
            Self::Automatic { gap: true } | Self::NoOverlap => {
                "滚动过快未衔接，请往回轻滚一点即可继续"
            }
            Self::Paused => "自动滚动已暂停，可手动滚动",
            Self::Unavailable => "未能自动滚动，请直接手动滚动滚轮",
            Self::Bottom => "已滚到底部，可点击「完成」「保存」或「编辑」",
            Self::Limit => "已达长图上限，可保存或完成",
        }
    }
}

#[derive(Clone, Copy)]
enum Sample {
    AlreadyCaptured,
    Frame(ScrollMatchOutcome),
    Limit,
    Unchanged,
}

struct Hotkeys {
    hwnd: HWND,
    save_registered: bool,
}
impl Hotkeys {
    fn register(hwnd: HWND) -> Result<Self> {
        if unsafe { RegisterHotKey(hwnd, ESCAPE_HOTKEY, MOD_NOREPEAT, u32::from(VK_ESCAPE)) } == 0 {
            return Err("Esc 键已被占用，无法开始长截图".into());
        }
        let mut keys = Self {
            hwnd,
            save_registered: false,
        };
        if unsafe { RegisterHotKey(hwnd, SPACE_HOTKEY, MOD_NOREPEAT, u32::from(VK_SPACE)) } == 0 {
            return Err("空格键已被占用，无法开始长截图".into());
        }
        keys.save_registered = unsafe {
            RegisterHotKey(
                hwnd,
                SAVE_HOTKEY,
                MOD_CONTROL | MOD_NOREPEAT,
                u32::from(VK_S),
            )
        } != 0;
        Ok(keys)
    }
}
impl Drop for Hotkeys {
    fn drop(&mut self) {
        unsafe {
            UnregisterHotKey(self.hwnd, ESCAPE_HOTKEY);
            UnregisterHotKey(self.hwnd, SPACE_HOTKEY);
            if self.save_registered {
                UnregisterHotKey(self.hwnd, SAVE_HOTKEY);
            }
        }
    }
}

struct Layers {
    masks: Vec<Panel>,
    hint: CardWindow,
    preview: CardWindow,
    bar: CardWindow,
    layout: ScrollBar,
    region: IntRect,
    screen: IntRect,
    scale: f32,
    painter: OverlayPainter,
    bar_state: Option<(bool, Option<ScrollButton>)>,
    hint_state: Option<Mode>,
    hint_bounds: Option<IntRect>,
    preview_revision: Option<u64>,
    preview_bounds: Option<IntRect>,
}

impl Layers {
    fn new(desktop: IntRect, screen: IntRect, region: IntRect, scale: f32) -> Result<Self> {
        let layout = ScrollBar::new(region, screen, scale);
        Ok(Self {
            masks: masks(desktop, region, px(2., scale))?,
            hint: CardWindow::new(layout.bounds, true)?,
            preview: CardWindow::new(layout.bounds, true)?,
            bar: CardWindow::toolbar(layout.bounds)?,
            layout,
            region,
            screen,
            scale,
            painter: OverlayPainter::default(),
            bar_state: None,
            hint_state: None,
            hint_bounds: None,
            preview_revision: None,
            preview_bounds: None,
        })
    }

    fn show_masks(&self) -> Result<()> {
        for panel in &self.masks {
            unsafe {
                if SetWindowPos(
                    panel.window.0,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                ) == 0
                {
                    return Err("无法显示长截图遮罩".into());
                }
                InvalidateRect(panel.window.0, null(), 0);
            }
            panel.paint();
        }
        Ok(())
    }

    fn hide(&mut self) {
        for panel in &self.masks {
            unsafe {
                ShowWindow(panel.window.0, SW_HIDE);
            }
        }
        for card in [&self.preview, &self.hint, &self.bar] {
            card.hide();
        }
        self.bar_state = None;
        self.hint_state = None;
        self.preview_revision = None;
    }

    fn render(
        &mut self,
        mode: Mode,
        hover: Option<ScrollButton>,
        stitched: Option<&ScrollSession>,
    ) -> Result<()> {
        let mut place = false;
        let bar_state = (mode.automatic(), hover);
        if self.bar_state != Some(bar_state) {
            let pm = self
                .layout
                .render(&mut self.painter, bar_state.0, hover)
                .ok_or("长截图控制条绘制失败")?;
            place |= self.bar.update_toolbar(self.layout.bounds, pm.data())?;
            self.bar_state = Some(bar_state);
        }
        // Automatic tick counters never change the status copy.
        let hint_changed = self
            .hint_state
            .is_none_or(|shown| shown.hint() != mode.hint());
        if hint_changed {
            let layer = scroll_hint(
                &mut self.painter,
                self.region,
                self.screen,
                self.layout.bounds,
                self.scale,
                mode.hint(),
            );
            self.hint_bounds = layer.as_ref().map(|(r, _)| *r);
            if let Some((bounds, pm)) = layer {
                place |= self.hint.update(bounds, pm.data(), bounds.height)?;
            } else {
                self.hint.hide();
            }
            self.hint_state = Some(mode);
        }
        if let Some(stitched) = stitched
            && (hint_changed || self.preview_revision != Some(stitched.content_revision()))
        {
            let layer = scroll_preview(
                &mut self.painter,
                stitched,
                self.region,
                self.screen,
                self.layout.bounds,
                self.hint_bounds,
                self.scale,
            );
            self.preview_bounds = layer.as_ref().map(|(r, _)| *r);
            if let Some((bounds, pm)) = layer {
                place |= self
                    .preview
                    .update(bounds, pm.data(), px(20., self.scale))?;
            } else {
                self.preview.hide();
            }
            self.preview_revision = Some(stitched.content_revision());
        } else if hint_changed {
            self.preview_revision = None;
        }
        let cards = [&self.preview, &self.hint, &self.bar];
        if place {
            for card in cards {
                card.place_on_top(self.region)?;
            }
        }
        for card in cards {
            card.refresh();
        }
        Ok(())
    }

    fn hover(&self) -> Option<ScrollButton> {
        let p = cursor_position()?;
        if !self.layout.contains_card(p)
            || unsafe { WindowFromPoint(POINT { x: p.x, y: p.y }) } != self.bar.window.0
        {
            return None;
        }
        let hover = self.layout.hit(IntPoint::new(
            p.x - self.layout.bounds.x,
            p.y - self.layout.bounds.y,
        ));
        set_cursor(
            self.bar.window.0,
            if hover.is_some() { IDC_HAND } else { IDC_ARROW },
        );
        hover
    }
}

fn view(frame: &CapturedFrame) -> FrameView<'_> {
    FrameView::rgba(frame.width, frame.height, &frame.rgba)
}

fn capture(region: IntRect) -> Result<CapturedFrame> {
    PlatformBundle
        .capture_region_rgba(region)
        .map_err(|e| e.to_string())
}

struct SampleRequest {
    session: ScrollSession,
    epoch: u64,
}

type Observation = (Instant, Sample);
type CapturedSample = Result<(Instant, Option<Arc<CapturedFrame>>)>;

struct Sampling {
    request: mpsc::Sender<SampleRequest>,
    reply: mpsc::Receiver<Result<(SampleRequest, Vec<Observation>)>>,
    stop: Option<mpsc::Sender<()>>,
}

impl Sampling {
    fn new(region: IntRect, bar: HWND) -> Result<Self> {
        let bar = bar as usize;
        let (request, jobs) = mpsc::channel::<SampleRequest>();
        let (results, reply) = mpsc::channel();
        let (stop, stopped) = mpsc::channel();
        // Keep enough intermediate frames for a wheel animation, without
        // growing memory with document height or a slow preview repaint.
        let bytes = region.width as usize * region.height as usize * 4;
        let capacity = (24_000_000 / bytes).clamp(1, 6);
        let (captured, frames) = mpsc::sync_channel::<CapturedSample>(capacity);
        std::thread::Builder::new()
            .name("scroll-capture".into())
            .spawn(move || {
                let mut last_sent = None::<Arc<CapturedFrame>>;
                loop {
                    let started = Instant::now();
                    let frame = match capture(region) {
                        Ok(frame) => frame,
                        Err(error) => {
                            let _ = captured.send(Err(error));
                            break;
                        }
                    };
                    let changed = last_sent.as_ref().is_none_or(|old| old.rgba != frame.rgba);
                    let sample = changed.then(|| Arc::new(frame));
                    match captured.try_send(Ok((started, sample.clone()))) {
                        Ok(()) if changed => last_sent = sample,
                        Err(mpsc::TrySendError::Disconnected(_)) => break,
                        _ => {}
                    }
                    let wait = SAMPLE_INTERVAL.saturating_sub(started.elapsed());
                    if stopped.recv_timeout(wait) != Err(mpsc::RecvTimeoutError::Timeout) {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        std::thread::Builder::new()
            .name("scroll-stitch".into())
            .spawn(move || {
                #[cfg(test)]
                let mut last_sample = None::<Instant>;
                while let Ok(mut job) = jobs.recv() {
                    let result = (|| {
                        let first = frames.recv().map_err(|_| "长截图采集线程已停止")?;
                        let mut observed = Vec::new();
                        for result in std::iter::once(first).chain(frames.try_iter().take(capacity))
                        {
                            let (at, frame) = result?;
                            let sample = if let Some(frame) = &frame {
                                let before = job.session.total_height();
                                match job.session.append_frame(view(frame)) {
                                    Ok(_) if job.session.at_limit() => Sample::Limit,
                                    Ok(ScrollMatchOutcome::Matched { .. })
                                        if job.session.total_height() == before =>
                                    {
                                        Sample::AlreadyCaptured
                                    }
                                    Ok(outcome) => Sample::Frame(outcome),
                                    Err(ScrollError::Limit) => Sample::Limit,
                                    Err(e) => return Err(e.to_string()),
                                }
                            } else {
                                Sample::Unchanged
                            };
                            #[cfg(test)]
                            if !job.session.debug_entries().is_empty()
                                && let Some(previous) = last_sample.replace(at)
                            {
                                eprintln!(
                                    "sample_interval_us={}",
                                    at.duration_since(previous).as_micros()
                                );
                            }
                            observed.push((at, sample));
                            if matches!(sample, Sample::Limit) {
                                break;
                            }
                        }
                        Ok((job, observed))
                    })();
                    if results.send(result).is_err() {
                        break;
                    }
                    unsafe {
                        PostMessageW(bar as HWND, WM_NULL, 0, 0);
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            request,
            reply,
            stop: Some(stop),
        })
    }
    fn stop(&mut self) {
        self.stop.take();
    }
}

fn drive_wheel(
    cycle: &mut Option<WheelCycle>,
    pointer: Option<IntPoint>,
    layers: &Layers,
    session: &ScrollSession,
    target: Option<ScrollTarget>,
    gap: bool,
) -> Mode {
    let Some(target) = target else {
        return Mode::Unavailable;
    };
    let blocked = [
        Some(layers.layout.bounds),
        layers.hint_bounds,
        layers.preview_bounds,
    ];
    let viewport = session.active_viewport();
    let cycle = cycle.get_or_insert_with(|| {
        let blocked: Vec<_> = blocked.into_iter().flatten().collect();
        WheelCycle::new(wheel::targets(layers.region, pointer, viewport, &blocked))
    });
    let height = viewport.map_or(layers.region.height, |r| r.height);
    loop {
        match cycle.advance(Instant::now(), session.total_height(), height as u32, gap) {
            wheel::Action::Wait => return Mode::Automatic { gap },
            wheel::Action::Bottom => return Mode::Bottom,
            wheel::Action::Unavailable => return Mode::Unavailable,
            wheel::Action::Gap => return Mode::NoOverlap,
            wheel::Action::Wheel(point, method, delta) => {
                if !blocked.iter().flatten().any(|r| r.contains(point)) {
                    let result = match method {
                        wheel::Method::Posted => target.post_wheel(point, delta),
                        wheel::Method::System => target.inject_wheel(point, delta),
                    };
                    if let Some(mode) = Mode::after_wheel(result, gap) {
                        return mode;
                    }
                }
                cycle.next_method();
            }
        }
    }
}

pub(super) fn materialize(session: &ScrollSession) -> CapturedFrame {
    CapturedFrame {
        width: session.width(),
        height: session.total_height(),
        rgba: session
            .strips()
            .iter()
            .flat_map(|strip| strip.pixels_rgba.iter().copied())
            .collect(),
    }
}

fn bar_click(
    pressed: &mut Option<ScrollButton>,
    msg: &MSG,
    layout: &ScrollBar,
) -> Option<ScrollButton> {
    let p = IntPoint::new(msg.lParam as i16 as i32, (msg.lParam >> 16) as i16 as i32);
    let hit = layout.hit(p);
    match msg.message {
        WM_LBUTTONDOWN => {
            *pressed = hit;
            if hit.is_some() {
                capture_press(msg.hwnd);
                unsafe {
                    TrackMouseEvent(&mut TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: msg.hwnd,
                        dwHoverTime: 0,
                    });
                }
            }
        }
        WM_MOUSEMOVE if pressed.is_some() && hit != *pressed => {
            pressed.take();
            release_press(msg.hwnd);
        }
        WM_LBUTTONUP => {
            let down = pressed.take();
            if release_press(msg.hwnd) && down == hit {
                return hit;
            }
        }
        windows_sys::Win32::UI::Controls::WM_MOUSELEAVE | WM_CANCELMODE | WM_CAPTURECHANGED => {
            pressed.take();
            release_press(msg.hwnd);
        }
        _ => {}
    }
    None
}

pub fn run(desktop: IntRect, region: IntRect, directory: &std::path::Path) -> Result<Outcome> {
    run_session(desktop, region, directory, false)
}

fn run_session(
    desktop: IntRect,
    region: IntRect,
    directory: &std::path::Path,
    debug: bool,
) -> Result<Outcome> {
    let screen = work_area(region, desktop);
    let scale = monitor_scale(POINT {
        x: region.x + region.width / 2,
        y: region.y + region.height / 2,
    });
    unsafe {
        DwmFlush();
    }
    let target = ScrollTarget::at(IntPoint::new(
        region.x + region.width / 2,
        region.y + region.height / 2,
    ));
    let first = capture(region)?;
    let mut stitched = Some(
        ScrollSession::new(view(&first), MAX_SCROLL_HEIGHT, debug).map_err(|e| e.to_string())?,
    );
    drop(first);
    let mut layers = Layers::new(desktop, screen, region, scale)?;
    let mut keys = Some(Hotkeys::register(layers.bar.window.0)?);
    let mut sampling = Sampling::new(region, layers.bar.window.0)?;
    let mut mode = if stitched.as_ref().is_some_and(ScrollSession::at_limit) {
        Mode::Limit
    } else {
        Mode::Manual
    };
    let mut last_preview = Instant::now() - WHEEL_INTERVAL;
    let mut epoch = 0;
    let mut cycle: Option<WheelCycle> = None;
    let mut auto_pointer = None;
    let mut action = None;
    let mut requested_at = Instant::now();
    let mut sampled_at = requested_at;
    let mut pressed = None;
    layers.show_masks()?;

    loop {
        let mut msg = MSG::default();
        while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != 0 {
            let is_bar = msg.hwnd == layers.bar.window.0;
            let hotkey = is_bar && msg.message == WM_HOTKEY;
            if matches!(msg.message, WM_QUIT | WM_CLOSE | REQUEST_CLOSE)
                || (hotkey && msg.wParam == ESCAPE_HOTKEY as usize)
            {
                return Ok(Outcome::Cancelled);
            }
            let button = if hotkey && msg.wParam == SPACE_HOTKEY as usize {
                Some(ScrollButton::Toggle)
            } else if hotkey && msg.wParam == SAVE_HOTKEY as usize {
                Some(ScrollButton::Save)
            } else if is_bar {
                bar_click(&mut pressed, &msg, &layers.layout)
            } else {
                None
            };
            match button {
                Some(ScrollButton::Cancel) => return Ok(Outcome::Cancelled),
                Some(ScrollButton::Toggle) if action.is_none() => {
                    mode.toggle();
                    epoch += 1;
                    cycle = None;
                    auto_pointer = cursor_position();
                }
                Some(ScrollButton::Edit | ScrollButton::Save | ScrollButton::Done)
                    if action.is_none() =>
                {
                    action = button;
                    requested_at = Instant::now();
                    if mode.automatic() {
                        mode = Mode::Paused;
                        epoch += 1;
                    }
                }
                _ if msg.message == WM_PAINT
                    && layers.masks.iter().any(|p| p.window.0 == msg.hwnd) =>
                {
                    if let Some(panel) = layers.masks.iter().find(|p| p.window.0 == msg.hwnd) {
                        panel.paint();
                    }
                }
                _ => unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                },
            }
        }
        if mode.automatic()
            && let (Some(start), Some(p)) = (auto_pointer, cursor_position())
            && region.contains(p)
            && !layers.layout.contains_card(p)
            && cycle.as_ref().map_or_else(
                || p.x.abs_diff(start.x) > 8 || p.y.abs_diff(start.y) > 8,
                |cycle| cycle.pointer_moved(Instant::now(), start, p),
            )
        {
            mode = Mode::Paused;
            epoch += 1;
        }
        match sampling.reply.try_recv() {
            Ok(result) => {
                let (job, observations) = result?;
                for (at, sample) in observations {
                    sampled_at = at;
                    if mode.automatic()
                        && job.epoch == epoch
                        && let Some(cycle) = &mut cycle
                    {
                        cycle.observe(at, sample);
                    }
                    mode.accepted(sample, job.epoch == epoch);
                }
                stitched = Some(job.session);
            }
            Err(mpsc::TryRecvError::Disconnected) => return Err("长截图采集线程已停止".into()),
            Err(mpsc::TryRecvError::Empty) => {}
        }
        if stitched.is_some()
            && (mode == Mode::Limit || sampled_at >= requested_at)
            && let Some(button) = action.take()
        {
            if button == ScrollButton::Done {
                return Ok(Outcome::Complete(
                    stitched.take().expect("stitched frame available"),
                ));
            }
            sampling.stop();
            layers.hide();
            drop(keys.take());
            let session = stitched.as_ref().expect("stitched frame available");
            if button == ScrollButton::Save {
                if let Some(path) = choose_png_path(layers.bar.window.0, directory)? {
                    return Ok(Outcome::Save(
                        stitched.take().expect("stitched frame available"),
                        path,
                    ));
                }
            } else if let Some((action, edited)) =
                win_overlay::edit_scroll(materialize(session), screen, directory)?
            {
                return Ok(if action == Action::Save {
                    Outcome::Saved
                } else {
                    Outcome::Edited(edited.materialize()?)
                });
            }
            keys = Some(Hotkeys::register(layers.bar.window.0)?);
            layers.show_masks()?;
            sampling = Sampling::new(region, layers.bar.window.0)?;
        }

        if mode == Mode::Limit {
            sampling.stop();
        }
        let preview = if last_preview.elapsed() >= Duration::from_millis(120) && stitched.is_some()
        {
            last_preview = Instant::now();
            stitched.as_ref()
        } else {
            None
        };
        layers.render(mode, layers.hover(), preview)?;
        if mode != Mode::Limit
            && let Some(session) = stitched.take()
        {
            if let Mode::Automatic { gap } = mode {
                mode = drive_wheel(&mut cycle, auto_pointer, &layers, &session, target, gap);
                if mode == Mode::Paused {
                    epoch += 1;
                    cycle = None;
                }
            }
            sampling
                .request
                .send(SampleRequest { session, epoch })
                .map_err(|_| "长截图采集线程已停止")?;
        }
        unsafe {
            MsgWaitForMultipleObjectsEx(0, null(), 40, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

#[cfg(test)]
#[path = "win_scroll_review.rs"]
mod review;

#[cfg(test)]
#[test]
fn changed_scroll_target_pauses_instead_of_trying_another_wheel() {
    assert_eq!(
        Mode::after_wheel(Err(ScrollWheelError::TargetChanged), false),
        Some(Mode::Paused)
    );
    assert_eq!(
        Mode::after_wheel(Err(ScrollWheelError::Unavailable), false),
        None
    );
}

#[cfg(test)]
#[test]
fn orphan_edit_release_is_ignored_and_only_a_matched_click_edits() {
    let screen = IntRect::new(0, 0, 900, 600);
    let region = IntRect::new(60, 60, 500, 300);
    let layers = Layers::new(screen, screen, region, 1.).unwrap();
    let layout = &layers.layout;
    let hwnd = layers.bar.window.0;
    let mut pressed = None;
    let mut event = |message, button| {
        let y = layout.bounds.height / 2;
        let x = (0..layout.bounds.width)
            .find(|x| layout.hit(IntPoint::new(*x, y)) == Some(button))
            .unwrap();
        bar_click(
            &mut pressed,
            &MSG {
                hwnd,
                message,
                lParam: ((y << 16) | x) as _,
                ..Default::default()
            },
            layout,
        )
    };
    assert_eq!(event(WM_LBUTTONUP, ScrollButton::Edit), None);
    assert_eq!(event(WM_LBUTTONDOWN, ScrollButton::Toggle), None);
    assert_eq!(event(WM_LBUTTONUP, ScrollButton::Edit), None);
    assert_eq!(event(WM_LBUTTONDOWN, ScrollButton::Edit), None);
    unsafe {
        SendMessageW(hwnd, WM_CANCELMODE, 0, 0);
    }
    assert_eq!(event(WM_LBUTTONUP, ScrollButton::Edit), None);
    assert_eq!(event(WM_LBUTTONDOWN, ScrollButton::Edit), None);
    assert_eq!(
        event(WM_LBUTTONUP, ScrollButton::Edit),
        Some(ScrollButton::Edit)
    );
}

#[cfg(test)]
pub(super) fn test_native_layer(screen: IntRect) {
    let selection = IntRect::new(100, 100, 700, 280);
    let layout = ScrollBar::new(selection, screen, 1.5);
    let card = CardWindow::toolbar(layout.bounds).unwrap();
    let pixels = layout
        .render(&mut OverlayPainter::default(), true, None)
        .unwrap();
    card.update_toolbar(layout.bounds, pixels.data()).unwrap();
    let mut affinity = 0;
    assert_ne!(
        unsafe { GetWindowDisplayAffinity(card.window.0, &mut affinity) },
        0
    );
    assert_eq!(affinity, WDA_NONE);
}
