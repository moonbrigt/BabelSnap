//! The stitcher consumes the capture queue directly. The UI reads only progress
//! events and opportunistically draws a preview when the stitcher is idle.
use super::{
    CapturedFrame, HWND, IntRect, PlatformBundle, PostMessageW, Result, Sample, ScrollError,
    ScrollMatchOutcome, ScrollSession, SessionGuard, WM_NULL,
};
use bs_platform::StreamCaptureFrame;
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, MutexGuard, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub(super) const SAMPLE_INTERVAL: Duration = Duration::from_millis(16);
const BUFFER_BYTES: usize = 48_000_000;

struct Frame {
    present_at: Instant,
    captured_at: Instant,
    capture_us: u64,
    dxgi: bool,
    pixels: Option<Arc<CapturedFrame>>,
    final_frame: bool,
}

struct Inbox {
    frames: VecDeque<Frame>,
    capacity: usize,
    closed: bool,
    finishing: Option<Instant>,
    terminal: Option<Frame>,
    compacted: u32,
    coalesced: u32,
}
impl Inbox {
    fn new(frame_bytes: usize) -> Self {
        Self {
            frames: VecDeque::new(),
            capacity: (BUFFER_BYTES / frame_bytes.max(1)).clamp(1, 12),
            closed: false,
            finishing: None,
            terminal: None,
            compacted: 0,
            coalesced: 0,
        }
    }

    fn begin(&self) -> Option<Frame> {
        // Serialize the start of a capture with the UI's request. A frame
        // already in flight can never acknowledge a later Finish action.
        (!self.closed && self.terminal.is_none()).then(|| Frame {
            present_at: Instant::now(),
            captured_at: Instant::now(),
            capture_us: 0,
            dxgi: false,
            pixels: None,
            final_frame: self.finishing.is_some(),
        })
    }

    fn full_of_changes(&self) -> bool {
        self.frames.len() == self.capacity && self.frames.back().is_some_and(|f| f.pixels.is_some())
    }

    fn empty(&self) -> bool {
        self.frames.is_empty() && self.terminal.is_none()
    }

    fn enqueue(&mut self, frame: Frame) {
        if self.closed || self.terminal.is_some() {
            return;
        }
        if frame.final_frame {
            // Move the producer's last in-flight frame out of the compaction
            // path. No more captures follow it, even when the pixels are idle.
            self.terminal = Some(frame);
            return;
        }
        // Never displace motion with an idle tick. Preserve the timestamp of
        // an actual changed frame so a wheel can't claim pre-dispatch motion.
        if self.frames.back().is_some_and(|f| f.pixels.is_none()) {
            self.frames.pop_back();
            self.coalesced += 1;
        }
        if self.frames.len() == self.capacity {
            if frame.pixels.is_none() {
                self.coalesced += 1;
                return;
            }
            // Thin the closest pair, retaining the earliest bridge to the
            // in-flight match and the most recent screen under sustained load.
            let index = (1..self.frames.len())
                .min_by_key(|&i| {
                    let end = self
                        .frames
                        .get(i + 1)
                        .map_or(frame.captured_at, |f| f.captured_at);
                    end.saturating_duration_since(self.frames[i - 1].captured_at)
                })
                .unwrap_or(0);
            self.frames.remove(index);
            self.compacted += 1;
        }
        self.frames.push_back(frame);
    }
}

struct Queue {
    inbox: Mutex<Inbox>,
    ready: Condvar,
}
impl Queue {
    fn new(region: IntRect) -> Self {
        // An oversized frame may occupy the queue alone. Overflow must
        // never wrap around to a small size and admit a burst of giant frames.
        let bytes = (region.width as usize)
            .checked_mul(region.height as usize)
            .and_then(|n| n.checked_mul(4))
            .unwrap_or(usize::MAX);
        Self {
            inbox: Mutex::new(Inbox::new(bytes)),
            ready: Condvar::new(),
        }
    }

    fn close(&self) {
        self.inbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .closed = true;
        self.ready.notify_all();
    }

    fn request_finish(&self) {
        self.inbox
            .lock()
            .expect("capture queue")
            .finishing
            .get_or_insert_with(Instant::now);
        self.ready.notify_all();
    }

    fn pace(&self, started: Instant, interval: Duration) {
        if let Some(remaining) = interval.checked_sub(started.elapsed()) {
            let inbox = self.inbox.lock().expect("capture queue");
            drop(
                self.ready
                    .wait_timeout_while(inbox, remaining, |q| !q.closed && q.finishing.is_none())
                    .expect("capture queue"),
            );
        }
    }

    // On Finish the producer keeps its in-flight bridge and takes the cutoff
    // immediately. Neither a full queue nor compaction may discard that bridge.
    fn submit(&self, frame: Frame) -> Option<Frame> {
        let mut inbox = self.inbox.lock().expect("capture queue");
        if frame.pixels.is_some() {
            let full = |q: &mut Inbox| !q.closed && q.finishing.is_none() && q.full_of_changes();
            inbox = if inbox.capacity <= 2 {
                self.ready.wait_while(inbox, full).expect("capture queue")
            } else {
                self.ready
                    .wait_timeout_while(inbox, SAMPLE_INTERVAL, full)
                    .expect("capture queue")
                    .0
            };
            if !inbox.closed && inbox.finishing.is_some() && inbox.full_of_changes() {
                return Some(frame);
            }
        }
        inbox.enqueue(frame);
        self.ready.notify_one();
        None
    }

    fn submit_cutoff(&self, bridge: Option<Frame>, last: Frame) {
        // Only delivery can block now. Charge both pixel buffers to the same
        // queue budget and retain the terminal marker even for a duplicate.
        for frame in bridge.into_iter().chain([last]) {
            let inbox = self.inbox.lock().expect("capture queue");
            let mut inbox = self
                .ready
                .wait_while(inbox, |q| {
                    !q.closed && frame.pixels.is_some() && q.full_of_changes()
                })
                .expect("capture queue");
            if inbox.closed {
                return;
            }
            inbox.enqueue(frame);
            self.ready.notify_one();
        }
    }

    fn recv(&self) -> Option<Frame> {
        let inbox = self.inbox.lock().expect("capture queue");
        let mut inbox = self
            .ready
            .wait_while(inbox, |inbox| !inbox.closed && inbox.empty())
            .expect("capture queue");
        if inbox.closed {
            return None;
        }
        let frame = inbox.frames.pop_front().or_else(|| inbox.terminal.take())?;
        if frame.final_frame {
            inbox.closed = true;
        }
        self.ready.notify_one();
        Some(frame)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Observation {
    pub present_at: Instant,
    pub captured_at: Instant,
    pub final_frame: bool,
    pub sample: Sample,
    pub height: u32,
    pub position: u32,
    pub viewport: Option<IntRect>,
    pub revision: u64,
}

type Events = mpsc::SyncSender<Result<Observation>>;

struct WorkerExit(Option<Arc<Queue>>);
impl Drop for WorkerExit {
    fn drop(&mut self) {
        // A worker failure must also release a peer waiting for the next frame.
        if let Some(queue) = &self.0 {
            queue.close();
        }
    }
}

fn start_worker(
    name: &str,
    queue: &Arc<Queue>,
    events: &Events,
    task: impl FnOnce() -> Result<()> + Send + 'static,
) -> Result<JoinHandle<()>> {
    let events = events.clone();
    let queue = queue.clone();
    thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let mut on_failure = WorkerExit(Some(queue));
            if let Err(error) = task() {
                let _ = events.send(Err(error));
            } else {
                // Normal producer completion leaves the final frame readable.
                on_failure.0 = None;
            }
        })
        .map_err(|e| e.to_string())
}

fn wait_ms(idle: u32, final_frame: bool) -> u32 {
    if final_frame {
        0
    } else if idle > 12 {
        25
    } else {
        SAMPLE_INTERVAL.as_millis() as u32
    }
}

fn produce(region: IntRect, queue: &Queue, debug: bool, guard: SessionGuard) -> Result<()> {
    let mut capture = PlatformBundle
        .stream_region_capturer(region)
        .map_err(|e| e.to_string())?;
    let log_start = |fallback| {
        super::ScrollEvent::Start {
            fallback,
            w: region.width,
            h: region.height,
        }
        .record()
    };
    log_start(capture.fallback_reason());
    let cancelled = || !guard.is_current() || queue.inbox.lock().expect("capture queue").closed;
    produce_frames(queue, debug, guard, |timeout, final_frame| {
        let was_dxgi = capture.fallback_reason().is_none();
        let result = if final_frame {
            capture.capture_final_frame(cancelled)
        } else {
            capture.next_frame_cancellable(timeout, cancelled)
        };
        if was_dxgi && let Some(reason) = capture.fallback_reason() {
            log_start(Some(reason));
        }
        let result = result.map_err(|e| e.to_string())?;
        Ok((result, capture.present_at(), capture.backend_name()))
    })
}

fn produce_frames(
    queue: &Queue,
    debug: bool,
    guard: SessionGuard,
    mut capture: impl FnMut(u32, bool) -> Result<(StreamCaptureFrame, Instant, &'static str)>,
) -> Result<()> {
    let mut idle = 0u32;
    let mut previous = None;
    let mut bridge = None;
    loop {
        let Some(mut pending) = queue.inbox.lock().expect("capture queue").begin() else {
            return Ok(());
        };
        if !guard.is_current() {
            queue.close();
            return Ok(());
        }
        let started = Instant::now();
        let timeout = wait_ms(idle, pending.final_frame);
        let (sample, present_at, backend) = capture(timeout, pending.final_frame)?;
        pending.captured_at = Instant::now();
        pending.capture_us = pending.captured_at.duration_since(started).as_micros() as u64;
        pending.dxgi = backend == "dxgi";
        pending.present_at = present_at;
        match sample {
            StreamCaptureFrame::Changed(frame) => {
                idle = 0;
                pending.pixels = Some(frame);
            }
            StreamCaptureFrame::Unchanged => idle = idle.saturating_add(1),
        }
        if pending.final_frame {
            queue.submit_cutoff(bridge, pending);
            return Ok(());
        }
        let changed = pending.pixels.is_some();
        bridge = queue.submit(pending);
        if debug && let Some(last) = previous.replace(started) {
            let inbox = queue.inbox.lock().expect("capture queue");
            eprintln!(
                "backend={backend} sample_interval_us={} capture_us={} queue={}/{} compacted={} coalesced={} changed={changed}",
                started.duration_since(last).as_micros(),
                started.elapsed().as_micros(),
                inbox.frames.len(),
                inbox.capacity,
                inbox.compacted,
                inbox.coalesced,
            );
        }
        // Acquisition time counts toward the interval. Cursor-only wakes and
        // off-region animations can otherwise bypass the entire DXGI timeout.
        if !changed {
            queue.pace(started, Duration::from_millis(timeout.into()));
        } else if backend == "gdi" {
            // Cancellable GDI reads use zero timeout even during motion.
            queue.pace(started, SAMPLE_INTERVAL);
        }
    }
}

struct SharedCapture(Arc<CapturedFrame>);
impl AsRef<[u8]> for SharedCapture {
    fn as_ref(&self) -> &[u8] {
        &self.0.rgba
    }
}

fn append(session: &mut ScrollSession, frame: &Frame) -> Result<Sample> {
    let Some(frame) = frame.pixels.as_ref() else {
        return Ok(Sample::Unchanged);
    };
    let before = session.total_height();
    let position = session.position();
    match session.append_shared_rgba(
        frame.width,
        frame.height,
        Arc::new(SharedCapture(frame.clone())),
    ) {
        Ok(_) if session.at_limit() => Ok(Sample::Limit),
        // Recovery seams are relative to a historical anchor. Compare with
        // the last live view, including prepends that rebase both origins to 0.
        Ok(_)
            if session.position() < position
                || (session.total_height() > before && session.last_growth_at_head()) =>
        {
            Ok(Sample::Reverse)
        }
        Ok(outcome)
            if session.total_height() == before
                && (session.position() != position
                    || matches!(outcome, ScrollMatchOutcome::Matched { .. })) =>
        {
            Ok(Sample::AlreadyCaptured)
        }
        Ok(outcome) => Ok(Sample::Frame(outcome)),
        Err(ScrollError::Limit) => Ok(Sample::Limit),
        Err(e) => Err(e.to_string()),
    }
}

fn consume(
    queue: &Queue,
    session: &Mutex<ScrollSession>,
    results: &Events,
    bar: usize,
    debug: bool,
) -> Result<()> {
    let mut stats = super::ScrollStats::default();
    while let Some(frame) = queue.recv() {
        let mut state = session.lock().map_err(|_| "长截图拼接线程已停止")?;
        let tick = Instant::now();
        let sample = append(&mut state, &frame)?;
        let match_us = tick.elapsed().as_micros() as u64;
        let observation = Observation {
            present_at: frame.present_at,
            captured_at: frame.captured_at,
            final_frame: frame.final_frame,
            sample,
            height: state.total_height(),
            position: state.position(),
            viewport: state.active_viewport(),
            revision: state.content_revision(),
        };
        drop(state);
        if bs_platform::diagnostics::enabled() {
            let inbox = queue.inbox.lock().expect("capture queue");
            stats.compacted = inbox.compacted;
            let depth = inbox.frames.len();
            drop(inbox);
            stats.dxgi = frame.dxgi;
            stats.height = observation.height;
            stats.observe(sample, frame.capture_us, match_us, depth);
        }
        if debug && frame.pixels.is_some() {
            eprintln!(
                "match_us={} age_us={} height={} result={sample:?}",
                match_us,
                frame.captured_at.elapsed().as_micros(),
                observation.height
            );
        }
        if results.send(Ok(observation)).is_err() {
            return Ok(());
        }
        // The UI also wakes on its short timer. Idle liveness ticks need no
        // separate window message, even if the cursor moves continuously.
        if frame.pixels.is_some() || frame.final_frame {
            unsafe { PostMessageW(bar as HWND, WM_NULL, 0, 0) };
        }
        if matches!(sample, Sample::Limit) {
            queue.close();
            break;
        }
    }
    Ok(())
}

pub(super) struct Sampling {
    session: Option<Arc<Mutex<ScrollSession>>>,
    queue: Arc<Queue>,
    replies: Option<mpsc::Receiver<Result<Observation>>>,
    workers: Vec<JoinHandle<()>>,
}
impl Sampling {
    pub fn new(
        region: IntRect,
        bar: HWND,
        state: ScrollSession,
        debug: bool,
        guard: SessionGuard,
    ) -> Self {
        let bar = bar as usize;
        let queue = Arc::new(Queue::new(region));
        let session = Arc::new(Mutex::new(state));
        let (events, replies) = mpsc::sync_channel(16);
        let mut sampling = Self {
            session: Some(session.clone()),
            queue: queue.clone(),
            replies: Some(replies),
            workers: Vec::new(),
        };
        let capture = queue.clone();
        let producer = start_worker("scroll-capture", &queue, &events, move || {
            produce(region, &capture, debug, guard)
        });
        if !sampling.attach(producer, &events) {
            return sampling;
        }
        let stitch = queue.clone();
        let results = events.clone();
        let consumer = start_worker("scroll-stitch", &queue, &events, move || {
            consume(&stitch, &session, &results, bar, debug)
        });
        sampling.attach(consumer, &events);
        sampling
    }

    fn attach(&mut self, worker: Result<JoinHandle<()>>, events: &Events) -> bool {
        match worker {
            Ok(worker) => {
                self.workers.push(worker);
                true
            }
            Err(error) => {
                // Use the same interruption path as a failed capture so that
                // finish() joins any peer and returns the user's stitched image.
                self.queue.close();
                let _ = events.send(Err(error));
                false
            }
        }
    }

    pub fn next(&self) -> Result<Option<Observation>> {
        match self.replies.as_ref().expect("running").try_recv() {
            Ok(result) => result.map(Some),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Err("长截图采集线程已停止".into()),
        }
    }

    pub fn preview(&self) -> Option<MutexGuard<'_, ScrollSession>> {
        // At high refresh rates the queue need never be empty. Take the
        // latest committed image between matches without waiting on either.
        self.session.as_ref()?.try_lock().ok()
    }

    pub fn caught_up(&self) -> bool {
        self.queue.inbox.try_lock().is_ok_and(|q| q.empty())
            && self.session.as_ref().is_some_and(|s| s.try_lock().is_ok())
    }

    pub fn request_finish(&self) {
        self.queue.request_finish();
    }

    fn stop(&mut self) -> bool {
        self.queue.close();
        self.replies.take();
        let mut clean = true;
        for worker in self.workers.drain(..) {
            clean &= worker.join().is_ok();
        }
        clean
    }

    pub fn finish(mut self) -> Result<ScrollSession> {
        if !self.stop() {
            return Err("长截图采集线程已停止".into());
        }
        Arc::into_inner(self.session.take().expect("running"))
            .and_then(|state| state.into_inner().ok())
            .ok_or_else(|| "无法取回已拼接的长截图".into())
    }
}
impl Drop for Sampling {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::super::view;
    use super::*;

    #[test]
    fn historical_stationary_frames_report_motion_in_both_directions() {
        let page: Vec<_> = (0..500u32)
            .flat_map(|y| {
                (0..80u32).flat_map(move |x| {
                    let n = y.wrapping_mul(0x9e37_79b9) ^ x.wrapping_mul(0x85eb_ca6b);
                    if (75..100).contains(&y) {
                        [255; 4]
                    } else {
                        [n as u8, (n >> 8) as u8, (n >> 16) as u8, 255]
                    }
                })
            })
            .collect();
        let mut state =
            ScrollSession::new(bs_core::FrameView::rgba(80, 100, &page), 900, false).unwrap();
        let mut sample = |y: usize| {
            append(
                &mut state,
                &Frame {
                    present_at: Instant::now(),
                    captured_at: Instant::now(),
                    capture_us: 0,
                    dxgi: false,
                    pixels: Some(Arc::new(CapturedFrame {
                        width: 80,
                        height: 100,
                        rgba: page[y * 320..(y + 100) * 320].to_vec(),
                    })),
                    final_frame: false,
                },
            )
            .unwrap()
        };
        for y in (50..=400).step_by(50) {
            assert!(matches!(
                sample(y),
                Sample::Frame(ScrollMatchOutcome::Matched { .. })
            ));
        }
        assert!(matches!(sample(0), Sample::Reverse));
        assert!(matches!(sample(75), Sample::AlreadyCaptured));
        assert!(matches!(sample(0), Sample::Reverse));
        assert!(matches!(
            sample(0),
            Sample::Frame(ScrollMatchOutcome::Stationary)
        ));
        assert_eq!(state.stationary_streak(), 1);
    }

    #[test]
    fn manual_up_then_manual_or_automatic_down_traverses_and_extends_both_ends() {
        use super::super::{
            IntPoint, Mode, OverlayPainter, ScrollPreviewCache, WHEEL_INTERVAL, WheelCycle,
            wheel::Action,
        };
        let page: Vec<_> = (0..1700u32)
            .flat_map(|y| {
                (0..160u32).flat_map(move |x| {
                    let n = y.wrapping_mul(0x9e3779b9) ^ x.wrapping_mul(0x85ebca6b);
                    [n as u8, (n >> 8) as u8, (n >> 16) as u8, 255]
                })
            })
            .collect();
        let frame = |y: usize| Frame {
            present_at: Instant::now(),
            captured_at: Instant::now(),
            capture_us: 0,
            dxgi: false,
            final_frame: false,
            pixels: Some(Arc::new(CapturedFrame {
                width: 160,
                height: 160,
                rgba: page[y * 640..(y + 160) * 640].to_vec(),
            })),
        };
        for auto in [false, true] {
            let mut state =
                ScrollSession::new(view(frame(960).pixels.as_ref().unwrap()), 2000, false).unwrap();
            let mut mode = Mode::Bottom;
            let mut painter = OverlayPainter::default();
            let cache = || {
                ScrollPreviewCache::new(
                    IntRect::new(300, 200, 160, 160),
                    IntRect::new(0, 0, 1280, 720),
                    IntRect::new(256, 372, 240, 48),
                    1.,
                )
            };
            let mut preview = cache();
            let mut check = |state: &ScrollSession| {
                let (_, image) = preview.render(&mut painter, state, None, false).unwrap();
                let (_, fresh) = cache().render(&mut painter, state, None, false).unwrap();
                assert!(image.data() == fresh.data());
            };
            for y in (160..960).step_by(80).rev() {
                let sample = append(&mut state, &frame(y)).unwrap();
                assert!(matches!(sample, Sample::Reverse));
                mode.accepted(sample, true);
                assert_eq!(mode, Mode::Manual);
            }
            check(&state);
            let mut now = Instant::now();
            let mut cycle = WheelCycle::new(vec![IntPoint::new(60, 60)]);
            if auto {
                mode.toggle();
            }
            for y in (240..=1200).step_by(80) {
                if auto {
                    assert!(
                        matches!(cycle.advance(now,state.position(),160,false),Action::Wheel(_,_,d) if d<0)
                    );
                }
                let sample = append(&mut state, &frame(y)).unwrap();
                if y <= 960 {
                    assert!(matches!(sample, Sample::AlreadyCaptured));
                } else {
                    assert!(matches!(
                        sample,
                        Sample::Frame(ScrollMatchOutcome::Matched { .. })
                    ));
                }
                if auto {
                    cycle.observe(now + Duration::from_millis(10), sample);
                    cycle.observe(now + WHEEL_INTERVAL, Sample::Unchanged);
                }
                mode.accepted(sample, true);
                assert_eq!(
                    mode,
                    if auto {
                        Mode::Automatic { gap: false }
                    } else {
                        Mode::Manual
                    }
                );
                now += WHEEL_INTERVAL;
            }
            assert!(!state.last_growth_at_head());
            check(&state);
            if auto {
                mode.toggle();
            }
            for y in [560, 160, 80] {
                let sample = append(&mut state, &frame(y)).unwrap();
                assert!(matches!(sample, Sample::Reverse));
                mode.accepted(sample, true);
                assert!(!mode.partial());
            }
            assert!(state.last_growth_at_head());
            check(&state);
            assert!(
                state
                    .strips()
                    .iter()
                    .flat_map(|s| s.pixels_rgba.iter())
                    .eq(&page[80 * 640..1360 * 640])
            );
        }
    }

    #[test]
    fn upward_growth_reports_progress_but_hands_automatic_wheels_to_manual() {
        use super::super::{IntPoint, Mode, WheelCycle, wheel::Action};
        let page: Vec<_> = (0..240u8)
            .flat_map(|y| {
                (0..96u8).flat_map(move |x| [y, x.wrapping_mul(47) ^ y, y.wrapping_mul(39), 255])
            })
            .collect();
        let frame = |y: usize| Frame {
            present_at: Instant::now(),
            captured_at: Instant::now(),
            capture_us: 0,
            dxgi: false,
            pixels: Some(Arc::new(CapturedFrame {
                width: 96,
                height: 80,
                rgba: page[y * 384..(y + 80) * 384].to_vec(),
            })),
            final_frame: false,
        };
        let mut state =
            ScrollSession::new(view(frame(48).pixels.as_ref().unwrap()), 300, false).unwrap();
        let mut wheel = WheelCycle::new(vec![IntPoint::new(40, 40)]);
        assert!(matches!(
            wheel.advance(Instant::now(), 80, 80, false),
            Action::Wheel(..)
        ));
        let up = frame(0);
        let sample = append(&mut state, &up).unwrap();
        assert!(matches!(sample, Sample::Reverse));
        assert_eq!((state.total_height(), state.content_revision()), (128, 1));
        for mut mode in [
            Mode::Manual,
            Mode::NoOverlap,
            Mode::Bottom,
            Mode::Unavailable,
        ] {
            mode.accepted(sample, true);
            assert_eq!(mode, Mode::Manual);
        }
        let mut mode = Mode::Automatic { gap: true };
        mode.accepted(sample, true);
        assert_eq!(mode, Mode::Automatic { gap: false });
        wheel.observe(up.present_at, sample);
        assert_eq!(
            wheel.advance(Instant::now(), 128, 80, false),
            Action::Manual
        );
        for y in [48, 96, 144] {
            append(&mut state, &frame(y)).unwrap();
        }
        // The head anchor sees +12, but the user moved up from 144.
        assert!(matches!(
            append(&mut state, &frame(12)),
            Ok(Sample::Reverse)
        ));
        assert_eq!(state.position(), 12);
    }

    #[test]
    fn either_spawn_failure_preserves_every_row_and_releases_the_other_worker() {
        let pixels = (0..88)
            .flat_map(|y| (0..64).flat_map(move |x| [y, 2 * y, 100 * (x / 4 % 2), 255]))
            .collect::<Vec<_>>();
        for started in [false, true] {
            let frame = |top: usize| bs_core::FrameView::rgba(64, 64, &pixels[top * 64 * 4..]);
            let mut state = ScrollSession::new(frame(0), 256, false).unwrap();
            state.append_frame(frame(24)).unwrap();
            assert_eq!(state.total_height(), 88);
            let queue = Arc::new(Queue::new(IntRect::new(0, 0, 64, 64)));
            let (events, replies) = mpsc::sync_channel(16);
            let mut sampling = Sampling {
                session: Some(Arc::new(Mutex::new(state))),
                queue: queue.clone(),
                replies: Some(replies),
                workers: Vec::new(),
            };
            if started {
                let peer = queue.clone();
                let worker = start_worker("test-scroll-peer", &queue, &events, move || {
                    assert!(peer.recv().is_none());
                    Ok(())
                });
                assert!(sampling.attach(worker, &events));
            }
            assert!(!sampling.attach(Err("spawn failed".into()), &events));
            assert!(matches!(sampling.next(), Err(e) if e == "spawn failed"));
            let state = sampling.finish().unwrap();
            assert_eq!(Arc::strong_count(&queue), 1);
            assert!(
                state
                    .strips()
                    .iter()
                    .flat_map(|s| &s.pixels_rgba)
                    .eq(&pixels)
            );
        }
    }

    #[test]
    fn cutoff_accepts_the_first_frame_after_the_action_and_blocks_later_frames() {
        let queue = Queue::new(IntRect::new(0, 0, 8, 8));
        let start = Instant::now();
        let mut inbox = queue.inbox.lock().unwrap();
        let frame = CapturedFrame {
            width: 1,
            height: 1,
            rgba: vec![0; 4],
        };
        for i in 0..3 {
            inbox.enqueue(Frame {
                present_at: start + SAMPLE_INTERVAL * i,
                captured_at: start + SAMPLE_INTERVAL * i,
                capture_us: 0,
                dxgi: false,
                final_frame: i >= 1,
                pixels: Some(Arc::new(frame.clone())),
            });
        }
        drop(inbox);
        assert_eq!(queue.recv().unwrap().captured_at, start);
        assert_eq!(queue.recv().unwrap().captured_at, start + SAMPLE_INTERVAL);
        assert!(queue.recv().is_none());
    }

    #[test]
    fn an_unchanged_cutoff_is_never_replaced_by_a_later_change() {
        let queue = Queue::new(IntRect::new(0, 0, 8, 8));
        let start = Instant::now();
        let mut inbox = queue.inbox.lock().unwrap();
        inbox.finishing = Some(Instant::now());
        inbox.enqueue(Frame {
            present_at: start,
            captured_at: start,
            capture_us: 0,
            dxgi: false,
            pixels: None,
            final_frame: true,
        });
        inbox.enqueue(Frame {
            present_at: start + SAMPLE_INTERVAL,
            captured_at: start + SAMPLE_INTERVAL,
            capture_us: 0,
            dxgi: false,
            final_frame: true,
            pixels: Some(Arc::new(CapturedFrame {
                width: 1,
                height: 1,
                rgba: vec![0; 4],
            })),
        });
        drop(inbox);
        let final_frame = queue.recv().unwrap();
        assert_eq!(final_frame.captured_at, start);
        assert!(final_frame.pixels.is_none());
        assert!(queue.recv().is_none());
    }

    #[test]
    fn active_idle_and_final_deadlines_do_not_depend_on_queue_depth() {
        assert_eq!(wait_ms(0, false), 16);
        assert_eq!(wait_ms(13, false), 25);
        assert_eq!(wait_ms(0, true), 0);
        assert_eq!(wait_ms(u32::MAX, true), 0);
    }

    #[test]
    fn twelve_fast_changes_keep_all_bridges_in_order_before_the_cutoff() {
        let mut inbox = Inbox::new(640 * 800 * 4);
        assert_eq!(inbox.capacity, 12);
        let start = Instant::now();
        for i in 0..12 {
            let mut frame = inbox.begin().unwrap();
            frame.captured_at = start + Duration::from_millis(i * 8);
            frame.pixels = Some(Arc::new(CapturedFrame {
                width: 1,
                height: 1,
                rgba: vec![i as u8; 4],
            }));
            inbox.enqueue(frame);
        }
        inbox.finishing = Some(Instant::now());
        inbox.enqueue(inbox.begin().unwrap());
        assert_eq!(inbox.compacted, 0);
        assert!(inbox.terminal.unwrap().final_frame);
        assert!(
            inbox
                .frames
                .into_iter()
                .map(|f| f.pixels.unwrap().rgba[0])
                .eq(0..12)
        );
    }

    #[test]
    fn burst_keeps_both_bridges_in_a_two_slot_queue() {
        let queue = Arc::new(Queue::new(IntRect::new(0, 0, 3000, 1800)));
        let page = (0..224u8)
            .flat_map(|y| {
                (0..96u8).flat_map(move |x| [y, x.wrapping_mul(47) ^ y, y.wrapping_mul(39), 255])
            })
            .collect::<Vec<_>>();
        let mut state =
            ScrollSession::new(bs_core::FrameView::rgba(96, 80, &page), 256, false).unwrap();
        let frame = |top: usize| Frame {
            present_at: Instant::now(),
            captured_at: Instant::now(),
            capture_us: 0,
            dxgi: false,
            pixels: Some(Arc::new(CapturedFrame {
                width: 96,
                height: 80,
                rgba: page[top * 384..(top + 80) * 384].to_vec(),
            })),
            final_frame: false,
        };
        drop(queue.submit(frame(48)));
        drop(queue.submit(frame(96)));
        let latest = frame(144);
        let producer = queue.clone();
        let worker = thread::spawn(move || {
            drop(producer.submit(latest));
            drop(producer.submit(Frame {
                present_at: Instant::now(),
                captured_at: Instant::now(),
                capture_us: 0,
                dxgi: false,
                pixels: None,
                final_frame: true,
            }));
        });
        for height in [128, 176, 224] {
            let bridge = queue.recv().unwrap();
            assert!(matches!(
                append(&mut state, &bridge).unwrap(),
                Sample::Frame(ScrollMatchOutcome::Matched { shift_px: 48, .. })
            ));
            assert_eq!(state.total_height(), height);
        }
        assert!(queue.recv().unwrap().final_frame);
        worker.join().unwrap();
        assert!(state.strips().iter().flat_map(|s| &s.pixels_rgba).eq(&page));
    }

    #[test]
    fn a_full_queue_drains_the_old_bridge_before_the_last_capture_after_a_clean_worker_exit() {
        let queue = Arc::new(Queue::new(IntRect::new(0, 0, 3000, 1800)));
        let (events, _) = mpsc::sync_channel(1);
        let capture = queue.clone();
        let producer = start_worker("full-queue", &queue, &events, move || {
            let mut inbox = capture.inbox.lock().unwrap();
            assert_eq!(inbox.capacity, 2);
            let mut first = inbox.begin().unwrap();
            first.pixels = Some(Arc::new(CapturedFrame {
                width: 1,
                height: 1,
                rgba: vec![5; 4],
            }));
            inbox.enqueue(first);
            let mut in_flight = inbox.begin().unwrap();
            inbox.finishing = Some(Instant::now());
            in_flight.pixels = Some(Arc::new(CapturedFrame {
                width: 1,
                height: 1,
                rgba: vec![7; 4],
            }));
            inbox.enqueue(in_flight);
            let mut last = inbox.begin().unwrap();
            last.pixels = Some(Arc::new(CapturedFrame {
                width: 1,
                height: 1,
                rgba: vec![9; 4],
            }));
            inbox.enqueue(last);
            assert!(inbox.begin().is_none());
            assert_eq!(inbox.compacted, 0);
            Ok(())
        })
        .unwrap();
        producer.join().unwrap();
        assert_eq!(queue.recv().unwrap().pixels.unwrap().rgba[0], 5);
        let bridge = queue.recv().unwrap();
        assert!(!bridge.final_frame);
        assert_eq!(bridge.pixels.unwrap().rgba[0], 7);
        let last = queue.recv().unwrap();
        assert!(last.final_frame);
        assert_eq!(last.pixels.unwrap().rgba[0], 9);
        assert!(queue.recv().is_none());
    }

    #[test]
    fn cancellation_discards_even_a_buffered_final_frame() {
        let queue = Queue::new(IntRect::new(0, 0, 8, 8));
        let mut inbox = queue.inbox.lock().unwrap();
        inbox.finishing = Some(Instant::now());
        let frame = inbox.begin().unwrap();
        inbox.enqueue(frame);
        drop(inbox);
        queue.close();
        assert!(queue.recv().is_none());
    }

    #[test]
    fn a_capture_error_releases_a_waiting_stitcher() {
        let queue = Arc::new(Queue::new(IntRect::new(0, 0, 8, 8)));
        let (events, results) = mpsc::sync_channel(1);
        let handle = start_worker("closed-capture", &queue, &events, || {
            Err("capture unavailable".into())
        })
        .unwrap();
        assert!(
            results
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .is_err()
        );
        handle.join().unwrap();
        assert!(queue.recv().is_none());
    }

    #[test]
    fn rgba_budget_fits_1080p_and_allows_just_one_4k_or_8k_frame() {
        for (w, h, bytes, capacity) in [
            (1920, 1080, 8_294_400, 5),
            (3840, 2160, 33_177_600, 1),
            (7680, 4320, 132_710_400, 1),
        ] {
            let queue = Queue::new(IntRect::new(0, 0, w, h));
            let actual = queue.inbox.lock().unwrap().capacity;
            assert_eq!(actual, capacity);
            assert!(actual * bytes <= BUFFER_BYTES.max(bytes));
            assert!((actual + 1) * bytes > BUFFER_BYTES);
        }
        let huge = Queue::new(IntRect::new(0, 0, i32::MAX, i32::MAX));
        assert_eq!(huge.inbox.lock().unwrap().capacity, 1);
    }

    #[test]
    fn finish_wakes_a_blocked_producer_before_the_page_changes_and_preserves_bridges() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let queue = Arc::new(Queue::new(IntRect::new(0, 0, 3840, 2160)));
        let page = Arc::new(
            (0..272u32)
                .flat_map(|y| {
                    (0..96u8).flat_map(move |x| {
                        let n = y as u8;
                        [n, x.wrapping_mul(47) ^ n, n.wrapping_mul(39), 255]
                    })
                })
                .collect::<Vec<_>>(),
        );
        let mut state =
            ScrollSession::new(bs_core::FrameView::rgba(96, 80, &page), 320, false).unwrap();
        let screen = Arc::new(AtomicUsize::new(144));
        let (reads, observed) = mpsc::channel();
        let producer = queue.clone();
        let pixels = page.clone();
        let offset = screen.clone();
        let worker = thread::spawn(move || {
            let mut positions = [48, 96].into_iter();
            produce_frames(
                &producer,
                false,
                SessionGuard::default(),
                |timeout, last| {
                    let top = positions.next().unwrap_or_else(|| offset.load(SeqCst));
                    let frame = Arc::new(CapturedFrame {
                        width: 96,
                        height: 80,
                        rgba: pixels[top * 384..(top + 80) * 384].to_vec(),
                    });
                    reads.send((top, timeout, last)).unwrap();
                    Ok((StreamCaptureFrame::Changed(frame), Instant::now(), "dxgi"))
                },
            )
        });
        let read = || observed.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(read(), (48, 16, false));
        assert_eq!(read(), (96, 16, false));
        // Withhold the only slot. No third read is possible before Finish.
        assert_eq!(
            observed.recv_timeout(Duration::from_millis(40)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        queue.request_finish();
        assert_eq!(read(), (144, 0, true));
        screen.store(192, SeqCst);
        {
            let inbox = queue.inbox.lock().unwrap();
            assert_eq!((inbox.frames.len(), inbox.compacted), (1, 0));
            assert!(inbox.terminal.is_none());
        }
        for height in [128, 176, 224] {
            let frame = queue.recv().unwrap();
            assert_eq!(frame.final_frame, height == 224);
            append(&mut state, &frame).unwrap();
            assert_eq!(state.total_height(), height);
        }
        worker.join().unwrap().unwrap();
        assert!(queue.recv().is_none());
        assert!(observed.try_recv().is_err());
        assert_eq!(super::super::materialize(&state).rgba, page[..224 * 384]);
    }

    #[test]
    fn immediate_idle_wakes_are_paced_and_finish_bypasses_the_wait() {
        let queue = Queue::new(IntRect::new(0, 0, 40, 40));
        let mut ticks = Vec::new();
        produce_frames(
            &queue,
            false,
            SessionGuard::default(),
            |timeout, final_frame| {
                ticks.push(Instant::now());
                if ticks.len() == 6 {
                    queue.request_finish();
                }
                assert_eq!(final_frame, ticks.len() == 7);
                if final_frame {
                    assert_eq!(timeout, 0);
                }
                Ok((StreamCaptureFrame::Unchanged, Instant::now(), "dxgi"))
            },
        )
        .unwrap();
        assert_eq!(ticks.len(), 7);
        assert!(ticks[5].duration_since(ticks[0]) >= Duration::from_millis(75));
        assert_eq!(queue.inbox.lock().unwrap().coalesced, 5);
        assert!(!queue.recv().unwrap().final_frame);
        assert!(queue.recv().unwrap().final_frame);
    }

    #[test]
    fn changed_gdi_frames_are_paced_until_finish_requests_an_immediate_capture() {
        let queue = Queue::new(IntRect::new(0, 0, 40, 40));
        let mut ticks = Vec::new();
        produce_frames(
            &queue,
            false,
            SessionGuard::default(),
            |timeout, final_frame| {
                ticks.push(Instant::now());
                if ticks.len() == 4 {
                    queue.request_finish();
                }
                assert_eq!(final_frame, ticks.len() == 5);
                assert_eq!(timeout, if final_frame { 0 } else { 16 });
                let frame = Arc::new(CapturedFrame {
                    width: 1,
                    height: 1,
                    rgba: vec![ticks.len() as u8; 4],
                });
                Ok((StreamCaptureFrame::Changed(frame), Instant::now(), "gdi"))
            },
        )
        .unwrap();
        assert_eq!(ticks.len(), 5);
        assert!(ticks[3] - ticks[0] >= Duration::from_millis(45));
        assert!(queue.inbox.lock().unwrap().terminal.is_some());
    }

    #[test]
    fn frame_budget_keeps_a_bridge_and_latest_without_duplicate_occupancy() {
        let mut queue = Inbox::new(8_000_000);
        assert_eq!(queue.capacity, 6);
        let start = Instant::now();
        let pixel = CapturedFrame {
            width: 1,
            height: 1,
            rgba: vec![0; 4],
        };
        for i in 1..=12 {
            queue.enqueue(Frame {
                present_at: start + SAMPLE_INTERVAL * i,
                captured_at: start + SAMPLE_INTERVAL * i,
                capture_us: 0,
                dxgi: false,
                final_frame: false,
                pixels: Some(Arc::new(pixel.clone())),
            });
            queue.enqueue(Frame {
                present_at: start + SAMPLE_INTERVAL * i,
                captured_at: start + SAMPLE_INTERVAL * i,
                capture_us: 0,
                dxgi: false,
                final_frame: false,
                pixels: None,
            });
            assert!(queue.frames.len() <= queue.capacity);
        }
        let times: Vec<_> = queue
            .frames
            .iter()
            .map(|f| f.captured_at.duration_since(start))
            .collect();
        assert_eq!(times.first(), Some(&SAMPLE_INTERVAL));
        assert_eq!(times.last(), Some(&(SAMPLE_INTERVAL * 12)));
        assert!(times.windows(2).all(|w| w[1] - w[0] <= SAMPLE_INTERVAL * 6));
        assert_eq!((queue.compacted, queue.coalesced), (6, 12));
        assert_eq!(Inbox::new(33_177_600).capacity, 1);
    }
}
