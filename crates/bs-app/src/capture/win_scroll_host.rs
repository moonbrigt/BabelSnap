use super::{
    coordinator::SessionGuard,
    image::{self, SelectionImage, Source},
    native::*,
    win_overlay::{self, Action},
};
use bs_capture::overlay_ui::{
    OverlayPainter, ScrollBar, ScrollButton, ScrollPreviewCache, px, scroll_hint,
};
use bs_core::{
    FrameView, IntPoint, IntRect, MAX_SCROLL_HEIGHT, ScrollError, ScrollMatchOutcome, ScrollSession,
};
use bs_platform::diagnostics::ScrollEvent;
use bs_platform::{
    CapturedFrame, PlatformBundle, ScreenCapturer, ScrollTarget, ScrollWheelError, WheelTakeover,
    compute_dim_mask_rects, cursor_position,
};
use std::{
    ptr::{null, null_mut},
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
#[path = "win_scroll_sampling.rs"]
mod sampling;
#[cfg(test)]
use sampling::SAMPLE_INTERVAL;
use sampling::{Observation, Sampling};
#[cfg(test)]
use std::sync::Arc;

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
const WHEEL_INTERVAL: Duration = Duration::from_millis(150);
const PREVIEW_INTERVAL: Duration = Duration::from_millis(33);
const MESSAGES_PER_PUMP: usize = 64;
const OBSERVATIONS_PER_PUMP: usize = 16;

pub enum Outcome {
    Cancelled,
    Notice(String),
    #[cfg(test)]
    Complete(ScrollSession),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Manual,
    Automatic { gap: bool },
    Paused,
    Unavailable,
    Interrupted,
    Bottom,
    Limit,
    NoOverlap,
    CopyFailed,
    SaveFailed,
    EditFailed,
    KeysUnavailable,
}

impl Mode {
    fn stopped(self) -> bool {
        matches!(
            self,
            Self::Limit
                | Self::Interrupted
                | Self::CopyFailed
                | Self::SaveFailed
                | Self::EditFailed
                | Self::KeysUnavailable
        )
    }
    fn partial(self) -> bool {
        self.stopped() || self == Self::NoOverlap
    }

    fn can_finish(self, confirmed: Option<(Self, u32)>, height: u32) -> bool {
        !self.partial() || confirmed == Some((self, height))
    }

    fn automatic(self) -> bool {
        matches!(self, Self::Automatic { .. })
    }

    fn toggle(&mut self) {
        *self = match self {
            Self::Automatic { gap: true } => Self::NoOverlap,
            Self::Automatic { .. } => Self::Paused,
            _ if self.partial() => *self,
            _ => Self::Automatic { gap: false },
        };
    }

    fn observe(&mut self, observed: Observation, cycle: Option<&mut WheelCycle>) {
        let same_run = !self.automatic() || cycle.is_some_and(|c| c.observe_frame(observed));
        self.accepted(observed.sample, same_run);
    }

    fn accepted(&mut self, sample: Sample, same_run: bool) {
        match sample {
            Sample::Limit => *self = Self::Limit,
            Sample::Reverse | Sample::AlreadyCaptured if same_run => match self {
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
            Err(ScrollWheelError::TargetChanged) if gap => Some(Self::NoOverlap),
            Err(ScrollWheelError::TargetChanged) => Some(Self::Paused),
            Err(ScrollWheelError::Unavailable) => None,
        }
    }

    fn hint(self, english: bool) -> &'static str {
        if english {
            return match self {
                Self::Manual => "Scroll over the content or press Space for auto-scroll",
                Self::Automatic { gap: false } => "Auto-scrolling · Space to pause",
                Self::Automatic { gap: true } => "Finding overlap · Scroll to take over",
                Self::NoOverlap => "Scroll back slightly. Only the connected part will be saved.",
                Self::Paused => "Paused. Scroll manually or press Space to resume.",
                Self::Unavailable => "Auto-scroll unavailable. Scroll manually to continue.",
                Self::Interrupted => "Capture stopped. Save the connected part or cancel.",
                Self::Bottom => "Scrolling stopped. Scroll manually or choose Done.",
                Self::Limit => "Height limit reached. Choose Save or Done.",
                Self::CopyFailed => "Copy failed. Try Done again or save the image.",
                Self::SaveFailed => "Save failed. Try another folder or choose Done.",
                Self::EditFailed => "Editor unavailable. Retry or save the captured image.",
                Self::KeysUnavailable => "Shortcuts unavailable. Use the buttons to finish.",
            };
        }
        match self {
            Self::Manual => "鼠标移到可滚动区域，滚动或按空格自动截取",
            Self::Automatic { gap: false } => "正在自动滚动 · 按空格暂停",
            Self::Automatic { gap: true } => "正在找回衔接点 · 滚动可接管",
            Self::NoOverlap => "请往回轻滚一点，当前只会保存已衔接的部分",
            Self::Paused => "自动滚动已暂停，可手动滚动",
            Self::Unavailable => "未能自动滚动，请直接手动滚动滚轮",
            Self::Interrupted => "无法继续采集，可保存已衔接的部分或取消",
            Self::Bottom => "页面已停止滚动，可手动继续或点击「完成」",
            Self::Limit => "已达长图上限，可保存或完成",
            Self::CopyFailed => "复制失败，请重试「完成」或点击「保存」",
            Self::SaveFailed => "保存失败，请改选文件夹或点击「完成」",
            Self::EditFailed => "编辑失败，可重试或保存已截图像",
            Self::KeysUnavailable => "快捷键被占用，请用工具栏保存或完成",
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Sample {
    AlreadyCaptured,
    Reverse,
    Frame(ScrollMatchOutcome),
    Limit,
    Unchanged,
}

// Counts cover the session. Percentiles cover at most the last 120 samples.
#[derive(Default)]
struct ScrollStats {
    matched: u64,
    stationary: u64,
    no_overlap: u64,
    capture_us: Vec<u64>,
    match_us: Vec<u64>,
    dxgi: bool,
    height: u32,
    compacted: u32,
}

impl ScrollStats {
    fn observe(&mut self, sample: Sample, capture_us: u64, match_us: u64, queue: usize) {
        match sample {
            Sample::Frame(ScrollMatchOutcome::NoOverlap) => {
                self.no_overlap += 1;
                ScrollEvent::NoOverlap {
                    capture_us,
                    match_us,
                    queue,
                    compacted: self.compacted,
                }
                .record();
            }
            Sample::Frame(ScrollMatchOutcome::Stationary) | Sample::Unchanged => {
                self.stationary += 1
            }
            Sample::Reverse
            | Sample::AlreadyCaptured
            | Sample::Frame(ScrollMatchOutcome::Matched { .. }) => self.matched += 1,
            Sample::Limit => return,
        }
        self.capture_us.push(capture_us);
        self.match_us.push(match_us);
        if self.capture_us.len() == 120 {
            self.summary();
        }
    }

    fn summary(&mut self) {
        if self.capture_us.is_empty() {
            return;
        }
        let percentiles = |samples: &mut Vec<u64>| {
            samples.sort_unstable();
            let values = [50, 95].map(|n| samples[(samples.len() * n).div_ceil(100) - 1]);
            samples.clear();
            values
        };
        ScrollEvent::Summary {
            dxgi: self.dxgi,
            frames: self.matched + self.stationary + self.no_overlap,
            matched: self.matched,
            stationary: self.stationary,
            no_overlap: self.no_overlap,
            compacted: self.compacted,
            capture_us: percentiles(&mut self.capture_us),
            match_us: percentiles(&mut self.match_us),
            height: self.height,
        }
        .record();
    }
}

impl Drop for ScrollStats {
    fn drop(&mut self) {
        self.summary();
    }
}

#[cfg(test)]
#[test]
fn scroll_diagnostics_batch_timings_and_flush_the_last_sample() {
    use bs_platform::diagnostics;
    // The diagnostics sink is process-wide. Do not affect other UI tests.
    const CHILD: &str = "BS_SCROLL_LOG_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = concat!(
            module_path!(),
            "::scroll_diagnostics_batch_timings_and_flush_the_last_sample"
        );
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name.split_once("::").unwrap().1])
            .env(CHILD, "1")
            .env_remove("BABELSNAP_DIAG_LOG")
            .env_remove("BABELSNAP_SELECTION_LOG")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let log = diagnostics::start(root.path()).unwrap();
    ScrollEvent::Start {
        fallback: None,
        w: 1,
        h: 1,
    }
    .record();
    diagnostics::set_developer(root.path(), true).unwrap();
    ScrollEvent::Start {
        fallback: None,
        w: 1200,
        h: 900,
    }
    .record();
    let mut stats = ScrollStats::default();
    (stats.dxgi, stats.height, stats.compacted) = (true, 1800, 2);
    for i in 1..=119 {
        stats.observe(Sample::Reverse, i, 121 - i, 0);
    }
    stats.observe(Sample::Unchanged, 120, 1, 0);
    stats.observe(Sample::Frame(ScrollMatchOutcome::NoOverlap), 7, 9, 3);
    drop(stats);
    drop(log);
    let text = std::fs::read_to_string(diagnostics::log_path(root.path())).unwrap();
    let mut records = text.lines();
    let startup = records.next().expect("diagnostic session start");
    assert!(startup.contains("stage=Diagnostics") && startup.ends_with("outcome=started"));
    let lines: Vec<_> = records.collect();
    assert_eq!(lines.len(), 4, "{text}");
    assert!(lines[0].starts_with("scroll stage=start backend=dxgi w=1200 h=900 "));
    assert!(lines[1].contains("frames=120 matched=119 stationary=1 no_overlap=0 compacted=2 capture_p50_us=60 capture_p95_us=114 match_p50_us=60 match_p95_us=114 height=1800"));
    assert!(
        lines[2]
            .starts_with("scroll stage=no_overlap capture_us=7 match_us=9 queue=3 compacted=2 ")
    );
    assert!(
        lines[3].contains(
            "stage=summary backend=dxgi frames=121 matched=119 stationary=1 no_overlap=1"
        )
    );
}

struct Hotkeys {
    hwnd: HWND,
    save_registered: bool,
}
impl Hotkeys {
    fn register(hwnd: HWND) -> Result<Self> {
        let failure = || {
            use bs_platform::diagnostics::{Stage, Trace};
            let error = std::io::Error::last_os_error();
            Trace::start().io(Stage::ScrollShortcut, &error);
        };
        if unsafe { RegisterHotKey(hwnd, ESCAPE_HOTKEY, MOD_NOREPEAT, u32::from(VK_ESCAPE)) } == 0 {
            failure();
            return Err("Esc 键已被占用，无法开始长截图".into());
        }
        let mut keys = Self {
            hwnd,
            save_registered: false,
        };
        if unsafe { RegisterHotKey(hwnd, SPACE_HOTKEY, MOD_NOREPEAT, u32::from(VK_SPACE)) } == 0 {
            failure();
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
        if !keys.save_registered {
            failure();
        }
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
    english: bool,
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
    hint_state: Option<(Mode, u32)>,
    hint_bounds: Option<IntRect>,
    preview_revision: Option<u64>,
    preview_cache: ScrollPreviewCache,
    preview_bounds: Option<IntRect>,
    confirmed_height: u32,
}

// Keep the underlying pane active even when Windows sends WM_MOUSEACTIVATE
// for a layered toolbar. MA_NOACTIVATE still delivers the button press.
unsafe extern "system" fn bar_proc(
    hwnd: HWND,
    message: u32,
    w: usize,
    l: isize,
    id: usize,
    _: usize,
) -> isize {
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    if message == WM_MOUSEACTIVATE {
        return MA_NOACTIVATE as isize;
    }
    unsafe {
        if message == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(bar_proc), id);
        }
        DefSubclassProc(hwnd, message, w, l)
    }
}

impl Layers {
    fn new(desktop: IntRect, screen: IntRect, region: IntRect, scale: f32) -> Result<Self> {
        let layout = ScrollBar::new(region, screen, scale);
        let bar = CardWindow::toolbar(layout.bounds)?;
        if unsafe {
            windows_sys::Win32::UI::Shell::SetWindowSubclass(bar.window.0, Some(bar_proc), 0, 0)
        } == 0
        {
            return Err("无法设置长截图工具栏".into());
        }
        Ok(Self {
            english: false,
            masks: masks(desktop, region, px(2., scale))?,
            hint: CardWindow::new(layout.bounds, true)?,
            preview: CardWindow::new(layout.bounds, true)?,
            bar,
            preview_cache: ScrollPreviewCache::new(region, screen, layout.bounds, scale),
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
            confirmed_height: region.height as u32,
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
    ) -> Result<bool> {
        self.render_with(mode, hover, || stitched)
    }

    fn render_with<T: std::ops::Deref<Target = ScrollSession>>(
        &mut self,
        mode: Mode,
        hover: Option<ScrollButton>,
        acquire: impl FnOnce() -> Option<T>,
    ) -> Result<bool> {
        let mut place = false;
        let bar_state = (mode.automatic(), hover);
        let blocked = mode.partial();
        if self.layout.set_auto_available(!blocked) || self.bar_state != Some(bar_state) {
            let pm = self
                .layout
                .render_localized(&mut self.painter, bar_state.0, hover, self.english)
                .ok_or("长截图控制条绘制失败")?;
            place |= self.bar.update_toolbar(self.layout.bounds, pm.data())?;
            self.bar_state = Some(bar_state);
        }
        // Automatic tick counters never change the status copy.
        let hint_changed = self.hint_state.is_none_or(|(shown, height)| {
            shown != mode || (blocked && height != self.confirmed_height)
        });
        if hint_changed {
            let partial;
            let message = if blocked {
                let label = if self.english {
                    "Captured"
                } else {
                    "已截到"
                };
                partial = format!(
                    "{label} {} px · {}",
                    self.confirmed_height,
                    mode.hint(self.english)
                );
                partial.as_str()
            } else {
                mode.hint(self.english)
            };
            let layer = scroll_hint(
                &mut self.painter,
                self.region,
                self.screen,
                self.layout.bounds,
                self.scale,
                message,
            );
            self.hint_bounds = layer.as_ref().map(|(r, _)| *r);
            if let Some((bounds, pm)) = layer {
                place |= self.hint.update(bounds, pm.data(), bounds.height)?;
            } else {
                self.hint.hide();
            }
            self.hint_state = Some((mode, self.confirmed_height));
        }
        let mut drawn = false;
        if let Some(stitched) = acquire()
            && (hint_changed || self.preview_revision != Some(stitched.content_revision()))
        {
            let revision = stitched.content_revision();
            let layer = self.preview_cache.render(
                &mut self.painter,
                &stitched,
                self.hint_bounds,
                self.english,
            );
            // Only thumbnail generation needs the session lock. Window
            // positioning and painting can run concurrently with matching.
            drop(stitched);
            drawn = true;
            self.preview_bounds = layer.as_ref().map(|(r, _)| *r);
            if let Some((bounds, pm)) = layer {
                place |= self
                    .preview
                    .update(bounds, pm.data(), px(20., self.scale))?;
            } else {
                self.preview.hide();
            }
            self.preview_revision = Some(revision);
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
        Ok(drawn)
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

fn drive_wheel(
    cycle: &mut Option<WheelCycle>,
    pointer: Option<IntPoint>,
    layers: &Layers,
    observed: Observation,
    target: Option<(ScrollTarget, &WheelTakeover)>,
    gap: bool,
    guard: SessionGuard,
) -> Mode {
    let Some((target, watch)) = target else {
        return Mode::Unavailable;
    };
    let blocked = [
        layers.layout.bounds,
        layers.hint_bounds.unwrap_or_default(),
        layers.preview_bounds.unwrap_or_default(),
    ];
    let area = wheel::target_area(layers.region, observed.viewport);
    let cycle = cycle.get_or_insert_with(|| {
        let points = wheel::targets(area, pointer, &blocked);
        if target.prefers_system_wheel() {
            WheelCycle::with_initial_method(points, wheel::Method::System)
        } else {
            WheelCycle::new(points)
        }
    });
    if !gap && observed.viewport.is_some() {
        cycle.constrain_to(area, &blocked);
    }
    loop {
        // Replaying committed rows advances the live origin without
        // growing the image. Tune the next wheel against that movement.
        match cycle.advance(Instant::now(), observed.position, area.height as u32, gap) {
            wheel::Action::Wait => return Mode::Automatic { gap },
            wheel::Action::Bottom => return Mode::Bottom,
            wheel::Action::Unavailable => return Mode::Unavailable,
            wheel::Action::Gap => return Mode::NoOverlap,
            wheel::Action::Manual => return Mode::Manual,
            wheel::Action::Wheel(point, method, delta) => {
                if !guard.is_current() {
                    return Mode::Paused;
                }
                // The first probe can predate viewport detection. Recheck
                // even a previously successful point against the latest pane.
                let allowed = |p| area.contains(p) && !blocked.iter().any(|r| r.contains(p));
                if allowed(point) {
                    let result = match method {
                        wheel::Method::Posted => watch.post_wheel(target, point, delta),
                        wheel::Method::System => match watch.park_for_wheel(target, point) {
                            Ok(true) => {
                                cycle.parked(Instant::now());
                                return Mode::Automatic { gap };
                            }
                            Ok(false) => watch.inject_parked(target, delta, allowed),
                            Err(error) => Err(error),
                        },
                    };
                    #[cfg(test)]
                    if let Err(error) = &result {
                        eprintln!("scroll dispatch {method:?} failed: {error:?}");
                    }
                    if let Some(mode) = Mode::after_wheel(result, gap) {
                        return mode;
                    }
                }
                if gap {
                    return Mode::NoOverlap;
                }
                cycle.next_method();
            }
        }
    }
}

pub(super) fn materialize(session: &ScrollSession) -> CapturedFrame {
    let mut rgba =
        Vec::with_capacity(session.width() as usize * session.total_height() as usize * 4);
    for strip in session.strips() {
        rgba.extend_from_slice(&strip.pixels_rgba);
    }
    CapturedFrame {
        width: session.width(),
        height: session.total_height(),
        rgba,
    }
}

struct BarPress {
    button: ScrollButton,
    automatic: bool,
}

fn bar_click(
    pressed: &mut Option<BarPress>,
    msg: &MSG,
    layout: &ScrollBar,
    mode: Mode,
) -> Option<ScrollButton> {
    let p = IntPoint::new(msg.lParam as i16 as i32, (msg.lParam >> 16) as i16 as i32);
    let hit = layout.hit(p);
    match msg.message {
        WM_LBUTTONDOWN => {
            *pressed = hit.map(|button| BarPress {
                button,
                automatic: mode.automatic(),
            });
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
        WM_MOUSEMOVE if pressed.as_ref().is_some_and(|p| Some(p.button) != hit) => {
            pressed.take();
            release_press(msg.hwnd);
        }
        WM_LBUTTONUP => {
            let down = pressed.take();
            if release_press(msg.hwnd)
                && let Some(down) = down
                && Some(down.button) == hit
                // A pointer takeover or Space may already have fulfilled
                // the action the button represented at mouse-down.
                && (down.button != ScrollButton::Toggle || down.automatic == mode.automatic())
            {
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

pub fn run(
    desktop: IntRect,
    region: IntRect,
    directory: &std::path::Path,
    english: bool,
    guard: SessionGuard,
) -> Result<Outcome> {
    run_session(
        desktop,
        region,
        directory,
        false,
        english,
        guard,
        |session, path| {
            let (session, result) = export_scroll(session, path, english, guard);
            result.map(Outcome::Notice).map_err(|_| Box::new(session))
        },
    )
}

fn copied(english: bool) -> String {
    crate::view_model::tr(english, "已复制长截图", "Long screenshot copied").into()
}

/// Keep ownership of the strips until the clipboard or file has accepted them.
pub(super) fn export_scroll(
    session: ScrollSession,
    path: Option<&std::path::Path>,
    english: bool,
    guard: SessionGuard,
) -> (ScrollSession, Result<String>) {
    export_with(session, path, english, guard, image::copy)
}

fn export_with(
    session: ScrollSession,
    path: Option<&std::path::Path>,
    english: bool,
    guard: SessionGuard,
    copy: impl FnOnce(&CapturedFrame) -> Result<()>,
) -> (ScrollSession, Result<String>) {
    if !guard.is_current() {
        return (session, Err("截图已关闭".into()));
    }
    if let Some(path) = path {
        let source = Source::Scroll(session);
        let mut image = SelectionImage {
            rect: source.bounds(),
            source,
            document: Default::default(),
            translated: None,
        };
        let result = write_png(path, |out| {
            if !guard.is_current() {
                return Err("截图已关闭".into());
            }
            image.write(out)?;
            guard
                .is_current()
                .then_some(())
                .ok_or_else(|| "截图已关闭".into())
        });
        let Source::Scroll(session) = image.source else {
            unreachable!()
        };
        (session, result)
    } else {
        let frame = materialize(&session);
        let result = if guard.is_current() {
            copy(&frame).map(|()| copied(english))
        } else {
            Err("截图已关闭".into())
        };
        (session, result)
    }
}

type CommitResult = std::result::Result<Outcome, Box<ScrollSession>>;

fn run_session(
    desktop: IntRect,
    region: IntRect,
    directory: &std::path::Path,
    debug: bool,
    english: bool,
    guard: SessionGuard,
    mut commit: impl FnMut(ScrollSession, Option<&std::path::Path>) -> CommitResult,
) -> Result<Outcome> {
    if !guard.is_current() {
        return Ok(Outcome::Cancelled);
    }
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
    let first_session =
        ScrollSession::new(view(&first), MAX_SCROLL_HEIGHT, debug).map_err(|e| e.to_string())?;
    drop(first);
    if !guard.is_current() {
        return Ok(Outcome::Cancelled);
    }
    let mut layers = Layers::new(desktop, screen, region, scale)?;
    layers.english = english;
    // Unregister the hook and hotkeys before waiting for an in-flight match.
    let mut sampling = None;
    let mut keys = Some(Hotkeys::register(layers.bar.window.0)?);
    let mut mode = if first_session.at_limit() {
        Mode::Limit
    } else {
        Mode::Manual
    };
    let mut latest = Observation {
        present_at: Instant::now(),
        captured_at: Instant::now(),
        final_frame: false,
        sample: Sample::Unchanged,
        height: first_session.total_height(),
        position: first_session.position(),
        viewport: None,
        revision: first_session.content_revision(),
    };
    let mut stitched = Some(first_session);
    let mut last_preview = Instant::now() - PREVIEW_INTERVAL;
    let mut cycle: Option<WheelCycle> = None;
    let mut takeover: Option<WheelTakeover> = None;
    let mut auto_pointer = None;
    let mut action = None;
    let mut confirmed = None;
    let mut pressed = None;
    layers.show_masks()?;
    if mode != Mode::Limit {
        sampling = Some(Sampling::new(
            region,
            layers.bar.window.0,
            stitched.take().expect("initial frame"),
            debug,
            guard,
        ));
    }

    loop {
        if !guard.is_current() {
            return Ok(Outcome::Cancelled);
        }
        let mut msg = MSG::default();
        let mut drained = false;
        for _ in 0..MESSAGES_PER_PUMP {
            if unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } == 0 {
                drained = true;
                break;
            }
            let is_bar = msg.hwnd == layers.bar.window.0;
            let hotkey = is_bar && msg.message == WM_HOTKEY;
            if !guard.is_current()
                || matches!(msg.message, WM_QUIT | WM_CLOSE | REQUEST_CLOSE)
                || (hotkey && msg.wParam == ESCAPE_HOTKEY as usize)
            {
                return Ok(Outcome::Cancelled);
            }
            let button = if hotkey && msg.wParam == SPACE_HOTKEY as usize {
                Some(ScrollButton::Toggle)
            } else if hotkey && msg.wParam == SAVE_HOTKEY as usize {
                Some(ScrollButton::Save)
            } else if is_bar {
                bar_click(&mut pressed, &msg, &layers.layout, mode)
            } else {
                None
            };
            match button {
                Some(ScrollButton::Cancel) => return Ok(Outcome::Cancelled),
                Some(ScrollButton::Toggle) if action.is_none() => {
                    mode.toggle();
                    cycle = None;
                    auto_pointer = cursor_position();
                    takeover = mode
                        .automatic()
                        .then(|| WheelTakeover::watch(region))
                        .flatten();
                    if mode.automatic() && takeover.is_none() {
                        mode = Mode::Unavailable;
                    }
                }
                Some(ScrollButton::Edit | ScrollButton::Save | ScrollButton::Done)
                    if action.is_none() =>
                {
                    action = button;
                    confirmed = layers.hint_state;
                    if let Some(worker) = sampling.as_ref() {
                        worker.request_finish();
                    }
                    if mode.automatic() {
                        mode.toggle();
                        takeover.take();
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
            && takeover
                .as_ref()
                .is_some_and(|watch| target.is_some_and(|t| watch.requested_for(t)))
        {
            #[cfg(test)]
            if debug {
                eprintln!("automatic scroll stopped on wheel or focus takeover");
            }
            mode = if matches!(mode, Mode::Automatic { gap: true }) {
                Mode::NoOverlap
            } else {
                Mode::Manual
            };
        }
        if mode.automatic() && takeover.as_ref().is_some_and(WheelTakeover::pointer_moved) {
            #[cfg(test)]
            if debug {
                eprintln!("automatic scroll stopped on pointer movement");
            }
            mode.toggle();
        }
        if let Some(worker) = sampling.as_ref() {
            for index in 0..OBSERVATIONS_PER_PUMP {
                let observed = match worker.next() {
                    Ok(Some(observed)) => observed,
                    Ok(None) => break,
                    Err(error) => {
                        if debug {
                            eprintln!("capture interrupted: {error}");
                        }
                        let session = sampling.take().expect("capture active").finish()?;
                        layers.confirmed_height = session.total_height();
                        stitched = Some(session);
                        mode = Mode::Interrupted;
                        action = None;
                        break;
                    }
                };
                if index + 1 == OBSERVATIONS_PER_PUMP {
                    drained = false;
                }
                latest = observed;
                layers.confirmed_height = observed.height;
                mode.observe(observed, cycle.as_mut());
                if mode == Mode::Limit || observed.final_frame {
                    stitched = Some(sampling.take().expect("capture active").finish()?);
                    break;
                }
            }
        }
        if !mode.automatic() {
            takeover.take();
            cycle = None;
        }
        if stitched.is_some()
            && let Some(button) = action.take()
        {
            if !guard.is_current() {
                return Ok(Outcome::Cancelled);
            }
            // A just-arrived final frame can expose a previously unseen gap.
            // Show the real cutoff before accepting an explicit partial export.
            if !mode.can_finish(confirmed, layers.confirmed_height) {
                if mode == Mode::NoOverlap {
                    sampling = Some(Sampling::new(
                        region,
                        layers.bar.window.0,
                        stitched.take().expect("last connected frame"),
                        debug,
                        guard,
                    ));
                }
                continue;
            }
            layers.hide();
            drop(keys.take());
            if button == ScrollButton::Edit {
                let frame = materialize(stitched.as_ref().expect("stitched frame available"));
                match win_overlay::edit_scroll(
                    frame,
                    screen,
                    directory,
                    english,
                    guard,
                    image::copy,
                ) {
                    Ok(Some((action, _))) if guard.is_current() => {
                        let notice = if action == Action::Save {
                            crate::view_model::tr(english, "已保存长截图", "Long screenshot saved")
                                .into()
                        } else {
                            copied(english)
                        };
                        return Ok(Outcome::Notice(notice));
                    }
                    Ok(_) => {}
                    Err(_) => mode = Mode::EditFailed,
                }
            } else {
                let path = if button == ScrollButton::Save {
                    match choose_png_path(layers.bar.window.0, directory) {
                        Ok(path) => path,
                        Err(_) => {
                            mode = Mode::SaveFailed;
                            None
                        }
                    }
                } else {
                    None
                };
                if guard.is_current() && (button == ScrollButton::Done || path.is_some()) {
                    match commit(
                        stitched.take().expect("stitched frame available"),
                        path.as_deref(),
                    ) {
                        Ok(outcome) => return Ok(outcome),
                        Err(session) => {
                            stitched = Some(*session);
                            mode = if button == ScrollButton::Done {
                                Mode::CopyFailed
                            } else {
                                Mode::SaveFailed
                            };
                        }
                    }
                }
            }
            if !guard.is_current() {
                return Ok(Outcome::Cancelled);
            }
            keys = Hotkeys::register(layers.bar.window.0).ok();
            if keys.is_none() {
                mode = Mode::KeysUnavailable;
            }
            layers.show_masks()?;
            if !mode.stopped() {
                unsafe { DwmFlush() };
                sampling = Some(Sampling::new(
                    region,
                    layers.bar.window.0,
                    stitched.take().expect("resume capture"),
                    debug,
                    guard,
                ));
            }
        }

        // Both prepends and appends update the revision, including manual
        // scrolls. A missed try_lock leaves this revision due for the next tick.
        let preview_due = layers.preview_revision != Some(latest.revision)
            && last_preview.elapsed() >= PREVIEW_INTERVAL;
        let hover = layers.hover();
        let render_at = Instant::now();
        let drawn = if let Some(session) = stitched.as_ref() {
            layers.render(mode, hover, Some(session))?
        } else {
            layers.render_with(mode, hover, || {
                sampling
                    .as_ref()
                    .filter(|_| preview_due)
                    .and_then(Sampling::preview)
            })?
        };
        if preview_due && drawn {
            last_preview = render_at;
            if debug {
                eprintln!(
                    "preview_us={} height={}",
                    render_at.elapsed().as_micros(),
                    latest.height
                );
            }
        }
        if mode.automatic() && latest.captured_at.elapsed() > Duration::from_secs(1) {
            #[cfg(test)]
            if debug {
                eprintln!("automatic scroll stopped on capture timeout");
            }
            mode = if matches!(mode, Mode::Automatic { gap: true }) {
                Mode::NoOverlap
            } else {
                Mode::Unavailable
            };
            takeover.take();
            cycle = None;
        }
        // Give the next batch of input and observations priority over wheels.
        // In particular a queued Finish or manual takeover must win.
        if !drained {
            continue;
        }
        if let Mode::Automatic { gap } = mode
            && guard.is_current()
            && sampling.as_ref().is_some_and(Sampling::caught_up)
            && latest.captured_at.elapsed() <= WHEEL_INTERVAL
            && let Some(watch) = takeover.as_ref()
            && target.is_none_or(|t| !watch.requested_for(t))
        {
            mode = drive_wheel(
                &mut cycle,
                auto_pointer,
                &layers,
                latest,
                target.map(|t| (t, watch)),
                gap,
                guard,
            );
            if !mode.automatic() {
                takeover.take();
                cycle = None;
                #[cfg(test)]
                if debug {
                    eprintln!("automatic scroll finished in {mode:?}");
                }
                #[cfg(test)]
                if mode == Mode::Bottom {
                    REVIEW_BOTTOM.store(true, std::sync::atomic::Ordering::Release);
                }
            }
        }
        // A pending redraw should not have to wait a full extra idle tick.
        let mut wait = 20;
        if layers.preview_revision != Some(latest.revision)
            && let Some(remaining) = PREVIEW_INTERVAL.checked_sub(last_preview.elapsed())
        {
            wait = wait.min(remaining.as_millis() as u32 + 1);
        }
        unsafe {
            MsgWaitForMultipleObjectsEx(0, null(), wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

#[cfg(test)]
static REVIEW_BOTTOM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
#[path = "win_scroll_review.rs"]
mod review;

#[cfg(test)]
#[test]
fn auto_button_keeps_target_focus_and_delivers_the_click() {
    let screen = IntRect::new(-20000, -20000, 1280, 800);
    let area = IntRect::new(-19800, -19800, 640, 360);
    let layers = Layers::new(screen, screen, area, 1.).unwrap();
    let hwnd = layers.bar.window.0;
    assert_ne!(
        unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_NOACTIVATE,
        0
    );
    assert_eq!(
        unsafe {
            SendMessageW(
                hwnd,
                WM_MOUSEACTIVATE,
                0,
                ((WM_LBUTTONDOWN as isize) << 16) | HTCLIENT as isize,
            )
        },
        MA_NOACTIVATE as isize
    );
    let y = layers.layout.bounds.height / 2;
    let x = (0..layers.layout.bounds.width)
        .find(|&x| layers.layout.hit(IntPoint::new(x, y)) == Some(ScrollButton::Toggle))
        .unwrap();
    let mut pressed = None;
    let foreground = unsafe { GetForegroundWindow() };
    for message in [WM_LBUTTONDOWN, WM_LBUTTONUP] {
        let msg = MSG {
            hwnd,
            message,
            lParam: ((y << 16) | x) as isize,
            ..Default::default()
        };
        assert_eq!(
            bar_click(&mut pressed, &msg, &layers.layout, Mode::Manual),
            (message == WM_LBUTTONUP).then_some(ScrollButton::Toggle)
        );
    }
    assert_eq!(unsafe { GetForegroundWindow() }, foreground);
}

#[cfg(test)]
#[test]
fn pause_press_does_not_restart_after_pointer_takeover_before_release() {
    let screen = IntRect::new(-20000, -20000, 1280, 800);
    let area = IntRect::new(-19800, -19800, 640, 360);
    let layers = Layers::new(screen, screen, area, 1.).unwrap();
    let layout = &layers.layout;
    let y = layout.bounds.height / 2;
    let x = (0..layout.bounds.width)
        .find(|&x| layout.hit(IntPoint::new(x, y)) == Some(ScrollButton::Toggle))
        .unwrap();
    let mut pressed = None;
    let mut click = |message, mode| {
        let msg = MSG {
            hwnd: layers.bar.window.0,
            message,
            lParam: ((y << 16) | x) as isize,
            ..Default::default()
        };
        bar_click(&mut pressed, &msg, layout, mode)
    };
    let mut mode = Mode::Automatic { gap: false };
    assert_eq!(click(WM_LBUTTONDOWN, mode), None);
    mode.toggle(); // The host observed pointer movement while the button was held.
    assert_eq!(mode, Mode::Paused);
    assert_eq!(click(WM_LBUTTONUP, mode), None);
    assert_eq!(click(WM_LBUTTONDOWN, mode), None);
    assert_eq!(click(WM_LBUTTONUP, mode), Some(ScrollButton::Toggle));
}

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
            Mode::Manual,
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

#[test]
fn manual_frames_delivered_after_auto_dispatch_cannot_authorize_recovery() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    let point = IntPoint::new(100, 100);
    for sample in [
        Sample::Frame(ScrollMatchOutcome::NoOverlap),
        Sample::Reverse,
    ] {
        let mut mode = Mode::Manual;
        mode.toggle();
        let mut cycle = WheelCycle::new(vec![point]);
        assert!(matches!(
            cycle.advance(at(100), 80, 400, false),
            wheel::Action::Wheel(_, _, -120)
        ));
        let stale = Observation {
            present_at: at(90),
            captured_at: at(110),
            sample,
            height: 480,
            position: 80,
            viewport: None,
            revision: 1,
            final_frame: false,
        };
        mode.observe(stale, Some(&mut cycle));
        mode.observe(
            Observation {
                present_at: at(420),
                captured_at: at(420),
                sample: Sample::Unchanged,
                ..stale
            },
            Some(&mut cycle),
        );
        let Mode::Automatic { gap } = mode else {
            panic!("stale manual frame interrupted automatic scroll")
        };
        assert!(!gap);
        assert!(matches!(
            cycle.advance(at(420), 80, 400, gap),
            wheel::Action::Wheel(_, _, -120)
        ));
    }
}

#[test]
fn dispatch_time_itself_counts_for_the_host_and_wheel() {
    let sent = Instant::now();
    let mut cycle = WheelCycle::new(vec![IntPoint::new(100, 100)]);
    let mut mode = Mode::Manual;
    mode.toggle();
    cycle.advance(sent, 80, 400, false);
    mode.observe(
        Observation {
            present_at: sent,
            captured_at: sent,
            sample: Sample::Frame(ScrollMatchOutcome::NoOverlap),
            height: 480,
            position: 80,
            viewport: None,
            revision: 1,
            final_frame: false,
        },
        Some(&mut cycle),
    );
    assert_eq!(mode, Mode::Automatic { gap: true });
}
