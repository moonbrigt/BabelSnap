use crate::{CaptureError, ScrollDebugDump};
use bs_core::{
    FrameView, IntPoint, IntRect, MAX_SCROLL_HEIGHT, ScrollError, ScrollMatchOutcome, ScrollSession,
};
use bs_platform::{CapturedFrame, ScreenCapturer, ScrollInjector};
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

/// Tune the next wheel impulse from the committed advance of a whole cycle.
pub fn adjusted_wheel_delta(delta: i32, advance: u32, viewport: u32, gap: bool) -> i32 {
    let magnitude = delta.unsigned_abs();
    let (advance, viewport) = (u64::from(advance), u64::from(viewport));
    let next = if gap || advance > viewport / 2 {
        magnitude.saturating_sub(30).max(30)
    } else if advance > viewport * 2 / 5 {
        magnitude.saturating_sub(15).max(30)
    } else if advance > 0 && advance < viewport / 5 {
        magnitude
            .saturating_add(if advance < viewport * 8 / 100 { 30 } else { 15 })
            .min(480)
    } else {
        return delta;
    };
    delta.signum() * next.min(i32::MAX as u32) as i32
}

#[derive(Clone, Debug)]
pub struct AutoScrollConfig {
    pub wheel_delta: i32,
    pub settle_delay: Duration,
    pub max_frames: u32,
    pub max_height: u32,
    pub debug_dir: Option<PathBuf>,
}
impl Default for AutoScrollConfig {
    fn default() -> Self {
        Self {
            wheel_delta: -120,
            settle_delay: Duration::from_millis(300),
            max_frames: 2000,
            max_height: MAX_SCROLL_HEIGHT,
            debug_dir: None,
        }
    }
}
#[derive(Clone, Default)]
pub struct ScrollControls {
    manual_scroll: Arc<std::sync::atomic::AtomicBool>,
    pub cancellation: CancellationToken,
    manual: CancellationToken,
}
impl ScrollControls {
    pub fn set_automatic(&self, enabled: bool) {
        self.manual_scroll
            .store(!enabled, std::sync::atomic::Ordering::Release);
    }
    pub fn is_automatic(&self) -> bool {
        !self
            .manual_scroll
            .load(std::sync::atomic::Ordering::Acquire)
    }
    pub fn take_over(&self) {
        self.manual.cancel()
    }
    pub fn space_pressed(&self) {
        self.take_over()
    }
    pub fn pointer_moved(&self, point: IntPoint, region: IntRect) {
        if !region.contains(point) {
            self.take_over()
        }
    }
    fn stopped(&self) -> Option<ScrollStatus> {
        if self.cancellation.is_cancelled() {
            Some(ScrollStatus::Cancelled)
        } else if self.manual.is_cancelled() {
            Some(ScrollStatus::ManualTakeover)
        } else {
            None
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollStatus {
    Running,
    BottomReached,
    FrameLimit,
    HeightLimit,
    NoOverlap,
    ManualTakeover,
    Cancelled,
}
#[derive(Debug, Clone, Copy)]
pub struct ScrollProgress {
    pub frame_count: u32,
    pub stitched_height: u32,
    pub stationary_streak: u32,
    pub status: ScrollStatus,
}
pub struct AutoScrollResult {
    pub session: Option<ScrollSession>,
    pub progress: ScrollProgress,
    pub debug_directory: Option<PathBuf>,
}
pub struct AutoScrollDriver {
    capturer: Arc<dyn ScreenCapturer + Send + Sync>,
    injector: Arc<dyn ScrollInjector + Send + Sync>,
    region: IntRect,
    config: AutoScrollConfig,
}
impl AutoScrollDriver {
    pub fn new(
        capturer: Arc<dyn ScreenCapturer + Send + Sync>,
        injector: Arc<dyn ScrollInjector + Send + Sync>,
        region: IntRect,
        config: AutoScrollConfig,
    ) -> Self {
        Self {
            capturer,
            injector,
            region,
            config,
        }
    }
    pub async fn run(
        &self,
        controls: &ScrollControls,
        on_progress: impl FnMut(ScrollProgress),
    ) -> Result<AutoScrollResult, CaptureError> {
        use bs_platform::diagnostics::{ErrorCode, Stage, Trace};
        let trace = Trace::start();
        trace.outcome(Stage::CaptureScroll, ErrorCode::Started);
        let result = self.run_session(controls, on_progress).await;
        let outcome = match &result {
            Ok(res) if res.progress.status == ScrollStatus::Cancelled => ErrorCode::Cancelled,
            Ok(_) => ErrorCode::Ok,
            Err(CaptureError::Io(e)) => {
                trace.io(Stage::CaptureScroll, e);
                return result;
            }
            Err(CaptureError::Scroll(bs_core::ScrollError::Limit)) => ErrorCode::PayloadTooLarge,
            Err(CaptureError::Scroll(_) | CaptureError::InvalidInput) => ErrorCode::Validation,
            Err(CaptureError::Platform(_)) => ErrorCode::Unavailable,
            Err(CaptureError::WorkerStopped) => ErrorCode::Worker,
            Err(_) => ErrorCode::Failed,
        };
        trace.outcome(Stage::CaptureScroll, outcome);
        result
    }

    async fn run_session(
        &self,
        controls: &ScrollControls,
        mut on_progress: impl FnMut(ScrollProgress),
    ) -> Result<AutoScrollResult, CaptureError> {
        if self.region.is_empty() || self.config.max_frames == 0 || self.config.wheel_delta == 0 {
            return Err(CaptureError::InvalidInput);
        }
        let mut progress = ScrollProgress {
            frame_count: 0,
            stitched_height: 0,
            stationary_streak: 0,
            status: ScrollStatus::Running,
        };
        let mut session: Option<ScrollSession> = None;
        let mut dump = ScrollDebugDump::open(self.config.debug_dir.as_deref())?;
        let mut wheel_time = tokio::time::Instant::now();
        let mut wheel_baseline = None;
        let mut quiet_wheels = 0;
        let mut cycle_changed = false;
        let mut delta = self.config.wheel_delta;
        loop {
            if let Some(stop) = controls.stopped() {
                progress.status = stop;
                break;
            }
            if session.is_some() {
                let injector = self.injector.clone();
                let now = tokio::time::Instant::now();
                if controls.is_automatic() && now >= wheel_time {
                    let height = progress.stitched_height;
                    if let Some(before) = wheel_baseline {
                        let advance = height.saturating_sub(before);
                        let h = self.region.height as u32;
                        delta = adjusted_wheel_delta(
                            delta,
                            advance,
                            h,
                            progress.status == ScrollStatus::NoOverlap,
                        );
                    }
                    if cycle_changed {
                        quiet_wheels = 0;
                    }
                    wheel_baseline = Some(height);
                    cycle_changed = false;
                    wheel_time = now + self.config.settle_delay;
                    let control = controls.clone();
                    worker(move || {
                        if control.stopped().is_none() && control.is_automatic() {
                            injector.inject_wheel_delta(delta)?;
                        }
                        Ok(())
                    })
                    .await?;
                } else if !controls.is_automatic() {
                    wheel_baseline = None;
                    quiet_wheels = 0;
                }
                tokio::select! {biased;
                    _=controls.cancellation.cancelled()=>{progress.status=ScrollStatus::Cancelled;break;}
                    _=controls.manual.cancelled()=>{progress.status=ScrollStatus::ManualTakeover;break;}
                    _=tokio::time::sleep(self.config.settle_delay.min(Duration::from_millis(40)))=>{}
                }
            }
            let capturer = self.capturer.clone();
            let rect = self.region;
            let max = self.config.max_height;
            let (control, previous) = (controls.clone(), session.take());
            let (updated, debug, status, captured) = worker(move || {
                if let Some(stop) = control.stopped() {
                    return Ok((previous, dump, stop, false));
                }
                let frame = capturer.capture_region_rgba(rect)?;
                let view = checked_frame(&frame, rect)?;
                if let Some(stop) = control.stopped() {
                    return Ok((previous, dump, stop, true));
                }
                let (state, outcome, limited) = match previous {
                    None => (ScrollSession::new(view, max, dump.is_some())?, None, false),
                    Some(mut state) => {
                        let outcome = state.append_frame(view);
                        match outcome {
                            Ok(result) => (state, Some(result), false),
                            Err(ScrollError::Limit) => (state, None, true),
                            Err(e) => return Err(e.into()),
                        }
                    }
                };
                if let Some(debug) = &mut dump {
                    debug.record(
                        &frame,
                        state.total_height(),
                        state.stationary_streak(),
                        outcome,
                        limited,
                    )?;
                }
                let status = if limited || state.at_limit() {
                    ScrollStatus::HeightLimit
                } else if control.is_automatic() && outcome == Some(ScrollMatchOutcome::NoOverlap) {
                    ScrollStatus::NoOverlap
                } else {
                    ScrollStatus::Running
                };
                Ok((Some(state), dump, status, true))
            })
            .await?;
            session = updated;
            dump = debug;
            progress.frame_count += u32::from(captured);
            if let Some(s) = &session {
                progress.stitched_height = s.total_height();
                progress.stationary_streak = s.stationary_streak();
            }
            cycle_changed |= status == ScrollStatus::NoOverlap || progress.stationary_streak == 0;
            let completed_cycle =
                wheel_baseline.is_some() && tokio::time::Instant::now() >= wheel_time;
            if completed_cycle {
                if cycle_changed {
                    quiet_wheels = 0;
                } else {
                    quiet_wheels += 1;
                }
            }
            progress.status = controls.stopped().unwrap_or(
                if quiet_wheels == 3 && status == ScrollStatus::Running {
                    ScrollStatus::BottomReached
                } else if matches!(status, ScrollStatus::Running | ScrollStatus::NoOverlap)
                    && progress.frame_count >= self.config.max_frames
                {
                    ScrollStatus::FrameLimit
                } else {
                    status
                },
            );
            if !matches!(
                progress.status,
                ScrollStatus::Running | ScrollStatus::NoOverlap
            ) {
                break;
            }
            on_progress(progress);
        }
        on_progress(progress);
        let debug_directory = if let Some(debug) = dump {
            Some(worker(move || debug.finish()).await?)
        } else {
            None
        };
        Ok(AutoScrollResult {
            session,
            progress,
            debug_directory,
        })
    }
}
fn checked_frame(frame: &CapturedFrame, rect: IntRect) -> Result<FrameView<'_>, CaptureError> {
    let view = FrameView::rgba(frame.width, frame.height, &frame.rgba);
    if frame.width != rect.width as u32
        || frame.height != rect.height as u32
        || !view.is_valid()
        || frame.rgba.len() != view.stride * frame.height as usize
    {
        return Err(CaptureError::InvalidInput);
    }
    Ok(view)
}
async fn worker<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, CaptureError> + Send + 'static,
) -> Result<T, CaptureError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| CaptureError::WorkerStopped)?
}
