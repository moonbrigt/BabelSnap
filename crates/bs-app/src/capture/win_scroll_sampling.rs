//! The stitcher consumes the capture queue directly. The UI reads only progress
//! events and opportunistically draws a preview when the stitcher is idle.
use super::{
    CapturedFrame, HWND, IntRect, PlatformBundle, PostMessageW, Result, Sample, ScrollError,
    ScrollMatchOutcome, ScrollSession, SessionGuard, WM_NULL, view,
};
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, MutexGuard, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub(super) const SAMPLE_INTERVAL: Duration = Duration::from_millis(16);
const BUFFER_BYTES: usize = 32_000_000;

struct Frame {
    at: Instant,
    pixels: Option<Arc<CapturedFrame>>,
    final_frame: bool,
}

struct Inbox {
    frames: VecDeque<Frame>,
    capacity: usize,
    closed: bool,
    finishing: bool,
    terminal: Option<Frame>,
    compacted: u32,
    coalesced: u32,
}
impl Inbox {
    fn new(frame_bytes: usize) -> Self {
        Self {
            frames: VecDeque::new(),
            capacity: (BUFFER_BYTES / frame_bytes.max(1)).clamp(1, 8),
            closed: false,
            finishing: false,
            terminal: None,
            compacted: 0,
            coalesced: 0,
        }
    }

    fn begin(&self) -> Option<Frame> {
        // Serialize the start of a capture with the UI's request. A frame
        // already in flight can never acknowledge a later Finish action.
        (!self.closed && self.terminal.is_none()).then(|| Frame {
            at: Instant::now(),
            pixels: None,
            final_frame: self.finishing,
        })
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
                    let end = self.frames.get(i + 1).map_or(frame.at, |f| f.at);
                    end.saturating_duration_since(self.frames[i - 1].at)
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
        let bytes = region.width as usize * region.height as usize * 4;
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

    // The producer already owns this capture. Keep it in flight until the
    // stitcher takes a bridge, without allocating another frame. A one- or
    // two-slot queue has no interior frame that can safely be thinned.
    fn submit(&self, frame: Frame) -> MutexGuard<'_, Inbox> {
        let mut inbox = self.inbox.lock().expect("capture queue");
        if !frame.final_frame && frame.pixels.is_some() {
            let full = |q: &mut Inbox| {
                !q.closed
                    && q.frames.len() == q.capacity
                    && q.frames.back().is_some_and(|f| f.pixels.is_some())
            };
            inbox = if inbox.capacity <= 2 {
                self.ready.wait_while(inbox, full).expect("capture queue")
            } else {
                // Absorb a brief scheduling stall before compacting a burst.
                self.ready
                    .wait_timeout_while(inbox, SAMPLE_INTERVAL, full)
                    .expect("capture queue")
                    .0
            };
        }
        inbox.enqueue(frame);
        self.ready.notify_one();
        inbox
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
    pub at: Instant,
    pub final_frame: bool,
    pub sample: Sample,
    pub height: u32,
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

fn interval(idle: u32, queued: usize) -> Duration {
    if idle > 60 {
        Duration::from_millis(25)
    } else if idle > 12 {
        Duration::from_millis(22)
    } else if queued >= 3 {
        Duration::from_millis(20)
    } else {
        SAMPLE_INTERVAL
    }
}

fn produce(region: IntRect, queue: &Queue, debug: bool, guard: SessionGuard) -> Result<()> {
    let mut capture = PlatformBundle
        .region_capturer(region)
        .map_err(|e| e.to_string())?;
    let mut last = None::<Arc<CapturedFrame>>;
    let mut idle = 0u32;
    let mut previous = None;
    loop {
        let Some(mut pending) = queue.inbox.lock().expect("capture queue").begin() else {
            return Ok(());
        };
        if !guard.is_current() {
            queue.close();
            return Ok(());
        }
        let at = pending.at;
        let final_frame = pending.final_frame;
        let frame = capture().map_err(|e| e.to_string())?;
        let changed = last.as_ref().is_none_or(|p| p.rgba != frame.rgba);
        pending.pixels = if changed {
            idle = 0;
            last = Some(Arc::new(frame));
            last.clone()
        } else {
            idle = idle.saturating_add(1);
            None
        };
        let inbox = queue.submit(pending);
        if inbox.closed {
            return Ok(());
        }
        let depth = inbox.frames.len();
        if debug && let Some(started) = previous.replace(at) {
            eprintln!(
                "sample_interval_us={} capture_us={} queue={depth}/{} compacted={} coalesced={} changed={changed}",
                at.duration_since(started).as_micros(),
                at.elapsed().as_micros(),
                inbox.capacity,
                inbox.compacted,
                inbox.coalesced,
            );
        }
        drop(inbox);
        if final_frame {
            return Ok(());
        }
        let wait = interval(idle, depth).saturating_sub(at.elapsed());
        // On Windows a short channel timeout can round up to an entire
        // scheduler tick. Rust sleep uses a precise timer without changing
        // system timer resolution. Recheck cancellation before every capture.
        if !wait.is_zero() {
            thread::sleep(wait);
        }
    }
}

fn append(session: &mut ScrollSession, frame: &Frame) -> Result<Sample> {
    let Some(frame) = frame.pixels.as_ref() else {
        return Ok(Sample::Unchanged);
    };
    let before = session.total_height();
    let position = session.position();
    match session.append_frame(view(frame)) {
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
    while let Some(frame) = queue.recv() {
        let tick = Instant::now();
        let mut state = session.lock().map_err(|_| "长截图拼接线程已停止")?;
        let sample = append(&mut state, &frame)?;
        let observation = Observation {
            at: frame.at,
            final_frame: frame.final_frame,
            sample,
            height: state.total_height(),
            viewport: state.active_viewport(),
            revision: state.content_revision(),
        };
        drop(state);
        if debug && frame.pixels.is_some() {
            eprintln!(
                "match_us={} age_us={} height={} result={sample:?}",
                tick.elapsed().as_micros(),
                frame.at.elapsed().as_micros(),
                observation.height
            );
        }
        if results.send(Ok(observation)).is_err() {
            return Ok(());
        }
        unsafe { PostMessageW(bar as HWND, WM_NULL, 0, 0) };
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
        if !self.queue.inbox.try_lock().ok()?.empty() {
            return None;
        }
        self.session.as_ref()?.try_lock().ok()
    }

    pub fn caught_up(&self) -> bool {
        self.queue.inbox.try_lock().is_ok_and(|q| q.empty())
            && self.session.as_ref().is_some_and(|s| s.try_lock().is_ok())
    }

    pub fn request_finish(&self) {
        self.queue.inbox.lock().expect("capture queue").finishing = true;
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
                    at: Instant::now(),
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
    fn upward_growth_reports_progress_but_hands_automatic_wheels_to_manual() {
        use super::super::{IntPoint, Mode, WheelCycle, wheel::Action};
        let page: Vec<_> = (0..240u8)
            .flat_map(|y| {
                (0..96u8).flat_map(move |x| [y, x.wrapping_mul(47) ^ y, y.wrapping_mul(39), 255])
            })
            .collect();
        let frame = |y: usize| Frame {
            at: Instant::now(),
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
        wheel.observe(up.at, sample);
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
        let frame = Arc::new(CapturedFrame {
            width: 1,
            height: 1,
            rgba: vec![0; 4],
        });
        for i in 0..3 {
            inbox.enqueue(Frame {
                at: start + SAMPLE_INTERVAL * i,
                final_frame: i >= 1,
                pixels: Some(frame.clone()),
            });
        }
        drop(inbox);
        assert_eq!(queue.recv().unwrap().at, start);
        assert_eq!(queue.recv().unwrap().at, start + SAMPLE_INTERVAL);
        assert!(queue.recv().is_none());
    }

    #[test]
    fn an_unchanged_cutoff_is_never_replaced_by_a_later_change() {
        let queue = Queue::new(IntRect::new(0, 0, 8, 8));
        let start = Instant::now();
        let mut inbox = queue.inbox.lock().unwrap();
        inbox.finishing = true;
        inbox.enqueue(Frame {
            at: start,
            pixels: None,
            final_frame: true,
        });
        inbox.enqueue(Frame {
            at: start + SAMPLE_INTERVAL,
            final_frame: true,
            pixels: Some(Arc::new(CapturedFrame {
                width: 1,
                height: 1,
                rgba: vec![0; 4],
            })),
        });
        drop(inbox);
        let final_frame = queue.recv().unwrap();
        assert_eq!(final_frame.at, start);
        assert!(final_frame.pixels.is_none());
        assert!(queue.recv().is_none());
    }

    #[test]
    fn burst_keeps_the_only_bridge_even_with_one_queue_slot() {
        let queue = Arc::new(Queue::new(IntRect::new(0, 0, 3840, 2160)));
        let page = (0..176u8)
            .flat_map(|y| {
                (0..96u8).flat_map(move |x| [y, x.wrapping_mul(47) ^ y, y.wrapping_mul(39), 255])
            })
            .collect::<Vec<_>>();
        let mut state =
            ScrollSession::new(bs_core::FrameView::rgba(96, 80, &page), 256, false).unwrap();
        let frame = |top: usize| Frame {
            at: Instant::now(),
            pixels: Some(Arc::new(CapturedFrame {
                width: 96,
                height: 80,
                rgba: page[top * 384..(top + 80) * 384].to_vec(),
            })),
            final_frame: false,
        };
        drop(queue.submit(frame(48)));
        let latest = frame(96);
        let producer = queue.clone();
        let worker = thread::spawn(move || {
            drop(producer.submit(latest));
            drop(producer.submit(Frame {
                at: Instant::now(),
                pixels: None,
                final_frame: true,
            }));
        });
        for height in [128, 176] {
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
        let queue = Arc::new(Queue::new(IntRect::new(0, 0, 3840, 2160)));
        let (events, _) = mpsc::sync_channel(1);
        let capture = queue.clone();
        let producer = start_worker("full-queue", &queue, &events, move || {
            let mut inbox = capture.inbox.lock().unwrap();
            assert_eq!(inbox.capacity, 1);
            let mut in_flight = inbox.begin().unwrap();
            inbox.finishing = true;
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
        inbox.finishing = true;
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
    fn frame_budget_keeps_a_bridge_and_latest_without_duplicate_occupancy() {
        let mut queue = Inbox::new(8_000_000);
        assert_eq!(queue.capacity, 4);
        let start = Instant::now();
        let pixel = Arc::new(CapturedFrame {
            width: 1,
            height: 1,
            rgba: vec![0; 4],
        });
        for i in 1..=12 {
            queue.enqueue(Frame {
                at: start + SAMPLE_INTERVAL * i,
                final_frame: false,
                pixels: Some(pixel.clone()),
            });
            queue.enqueue(Frame {
                at: start + SAMPLE_INTERVAL * i,
                final_frame: false,
                pixels: None,
            });
            assert!(queue.frames.len() <= queue.capacity);
        }
        let times: Vec<_> = queue
            .frames
            .iter()
            .map(|f| f.at.duration_since(start))
            .collect();
        assert_eq!(times.first(), Some(&SAMPLE_INTERVAL));
        assert_eq!(times.last(), Some(&(SAMPLE_INTERVAL * 12)));
        assert!(times.windows(2).all(|w| w[1] - w[0] <= SAMPLE_INTERVAL * 6));
        assert_eq!((queue.compacted, queue.coalesced), (8, 12));
        assert_eq!(Inbox::new(33_177_600).capacity, 1);
    }
}
